#!/usr/bin/env node
// Generates AI-friendly Markdown output into dist/ after `astro build`:
//   - /<page>.md for every page (e.g. /getting-started.md, /reference/cli/build.md)
//   - /llms.txt and /llms-full.txt (English)
//   - /ja/llms.txt and /ja/llms-full.txt (Japanese)
//
// The source of truth is the Markdown/MDX under src/content/docs/. Frontmatter is converted to a
// Markdown H1 and blockquote description, MDX landing-page components become plain Markdown, and
// internal page links are rewritten to their .md counterparts.

import {
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));
const contentRoot = join(docsRoot, 'src/content/docs');
const distDir = join(docsRoot, 'dist');
const site = (process.env.SITE_URL ?? 'https://planetore-docs.workers.dev').replace(/\/+$/, '');

if (!existsSync(distDir)) {
  console.error('dist/ not found. Run `npm run build` (astro build) first.');
  process.exit(1);
}

function toPosix(path) {
  return path.split(sep).join('/');
}

function listFiles(dir, base = dir) {
  const out = [];
  for (const name of readdirSync(dir).sort()) {
    if (name.startsWith('_')) continue;
    const full = join(dir, name);
    if (statSync(full).isDirectory()) {
      out.push(...listFiles(full, base));
    } else if (name.endsWith('.md') || name.endsWith('.mdx')) {
      out.push(toPosix(relative(base, full)));
    }
  }
  return out;
}

function parseFrontmatter(source) {
  const match = source.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n?/);
  if (!match) return { data: {}, body: source };
  const data = {};
  for (const line of match[1].split(/\r?\n/)) {
    const kv = line.match(/^([A-Za-z0-9_]+):\s*(.*)$/);
    if (!kv) continue;
    let value = kv[2].trim();
    if (
      (value.startsWith('"') && value.endsWith('"')) ||
      (value.startsWith("'") && value.endsWith("'"))
    ) {
      try {
        value = JSON.parse(value);
      } catch {
        value = value.slice(1, -1);
      }
    }
    data[kv[1]] = value;
  }
  return { data, body: source.slice(match[0].length) };
}

function parseAttrs(text) {
  const attrs = {};
  for (const match of text.matchAll(/([A-Za-z0-9_]+)="([^"]*)"/g)) {
    attrs[match[1]] = match[2];
  }
  return attrs;
}

function cleanMdx(body) {
  let out = body.replace(/^import .*$/gm, '');
  out = out.replace(/<LinkCard\s+([\s\S]*?)\/>/g, (_, raw) => {
    const attrs = parseAttrs(raw);
    const title = attrs.title ?? attrs.href ?? 'Link';
    const href = attrs.href ?? '#';
    return `- [${title}](${href})${attrs.description ? `: ${attrs.description}` : ''}`;
  });
  out = out.replace(/<Card\s+([^>]*)>([\s\S]*?)<\/Card>/g, (_, raw, content) => {
    const attrs = parseAttrs(raw);
    return `### ${attrs.title ?? 'Card'}\n\n${content.trim()}`;
  });
  out = out.replace(/<\/?CardGrid>/g, '');
  out = out.replace(/^[ \t]+(?=(?:[-*+] |#{1,6} ))/gm, '');
  out = out.replace(/([^\n])\n(#{1,6} )/g, '$1\n\n$2');
  return out.replace(/\n{3,}/g, '\n\n').trim();
}

const pages = listFiles(contentRoot).map((rel) => {
  const source = readFileSync(join(contentRoot, rel), 'utf8');
  const { data, body } = parseFrontmatter(source);
  const noExt = rel.replace(/\.mdx?$/, '');
  const route =
    noExt === 'index'
      ? '/'
      : noExt.endsWith('/index')
        ? `/${noExt.slice(0, -'/index'.length)}/`
        : `/${noExt}/`;
  const mdPath = route === '/' ? '/index.md' : `${route.slice(0, -1)}.md`;
  const title = data.title || basename(rel).replace(/\.mdx?$/, '');
  const description = data.description || '';
  return {
    rel,
    route,
    mdPath,
    title,
    description,
    body: cleanMdx(body),
  };
});

const routeToMd = new Map();
for (const page of pages) {
  routeToMd.set(page.route, page.mdPath);
  if (page.route !== '/') routeToMd.set(page.route.slice(0, -1), page.mdPath);
}

function rewriteLinks(body) {
  // Local images live in docs/images and are copied to /images/ in dist.
  let out = body.replace(/!\[([^\]]*)\]\(([^)\s]+)(\s+"[^"]*")?\)/g, (full, alt, url, title = '') => {
    if (/^[a-z][a-z0-9+.-]*:/i.test(url) || url.startsWith('/')) return full;
    if (!url.includes('images/')) return full;
    return `![${alt}](/images/${basename(url)})${title}`;
  });
  // Internal documentation links point to the Markdown counterpart.
  out = out.replace(/\]\((\/[^)\s]*)\)/g, (full, url) => {
    const match = url.match(/^([^?#]*)([?#].*)?$/);
    if (!match) return full;
    const path = match[1];
    const suffix = match[2] ?? '';
    if (!path) return full;
    const target = routeToMd.get(path) ?? routeToMd.get(path.endsWith('/') ? path : `${path}/`);
    return target ? `](${target}${suffix})` : full;
  });
  return out;
}

function markdownFor(page) {
  const header = `# ${page.title}\n\n${page.description ? `> ${page.description}\n\n` : ''}`;
  return `${header}${rewriteLinks(page.body).trim()}\n`;
}

for (const page of pages) {
  const outPath = join(distDir, page.mdPath.replace(/^\//, ''));
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, markdownFor(page));
}

const imagesDir = join(docsRoot, 'images');
if (existsSync(imagesDir)) {
  cpSync(imagesDir, join(distDir, 'images'), { recursive: true });
}

const order = new Map([
  ['index.mdx', 0],
  ['getting-started.md', 1],
  ['performance.md', 2],
  ['guides/commands.md', 3],
  ['guides/schema.md', 4],
  ['guides/expressions.md', 5],
  ['guides/plugins.md', 6],
  ['guides/japanese-text.md', 7],
  ['guides/examples.md', 8],
  ['guides/development.md', 9],
  ['reference/cli/index.md', 10],
  ['reference/schema/index.md', 20],
  ['contributing/docs.md', 30],
]);

function strippedRel(page) {
  return page.rel.replace(/^ja\//, '');
}

function sortRank(page) {
  const rel = strippedRel(page);
  if (order.has(rel)) return order.get(rel);
  if (rel.startsWith('reference/cli/')) return 11;
  if (rel.startsWith('reference/schema/')) return 21;
  return 40;
}

function sortPages(list) {
  return [...list].sort((a, b) => sortRank(a) - sortRank(b) || a.rel.localeCompare(b.rel));
}

function sectionOf(page) {
  const rel = strippedRel(page);
  if (rel === 'index.mdx' || rel === 'getting-started.md' || rel === 'performance.md') return 'start';
  if (rel.startsWith('guides/')) return 'guides';
  if (rel.startsWith('reference/cli/')) return 'cli';
  if (rel.startsWith('reference/schema/')) return 'schema';
  if (rel.startsWith('contributing/')) return 'contributing';
  return 'other';
}

const sections = {
  en: [
    ['start', 'Start here'],
    ['guides', 'Guides'],
    ['cli', 'CLI reference'],
    ['schema', 'Schema reference'],
    ['contributing', 'Contributing'],
    ['other', 'Other'],
  ],
  ja: [
    ['start', 'はじめに'],
    ['guides', 'ガイド'],
    ['cli', 'CLI リファレンス'],
    ['schema', 'スキーマリファレンス'],
    ['contributing', 'コントリビュート'],
    ['other', 'その他'],
  ],
};

function abs(path) {
  return `${site}${path}`;
}

function writeLlmsIndex(locale) {
  const isJa = locale === 'ja';
  const docs = sortPages(pages.filter((page) => page.rel.startsWith('ja/') === isJa));
  const lines = [
    '# Planetore',
    '',
    isJa
      ? '> Rustで書かれたベクタータイル生成ツール。YAMLで書いたスキーマに従って、OpenStreetMapなどの地理データからPMTilesやMBTilesを生成します。'
      : '> A vector tile generator written in Rust. Build PMTiles or MBTiles from OpenStreetMap and other geodata using a schema written in YAML.',
    '',
  ];
  for (const [key, label] of sections[locale]) {
    const group = docs.filter((page) => sectionOf(page) === key);
    if (group.length === 0) continue;
    lines.push(`## ${label}`, '');
    for (const page of group) {
      const desc = page.description.replace(/\s+/g, ' ').trim();
      lines.push(`- [${page.title}](${abs(page.mdPath)})${desc ? `: ${desc}` : ''}`);
    }
    lines.push('');
  }
  if (isJa) {
    lines.push('## English', '', `- [English documentation](${abs('/llms.txt')}): English guides and reference`, '');
  } else {
    lines.push(
      '## Japanese',
      '',
      `- [日本語ドキュメント](${abs('/ja/llms.txt')}): 日本語のガイドとリファレンス`,
      '',
    );
  }
  lines.push(
    `## ${isJa ? '全文' : 'Full text'}`,
    '',
    `- [${isJa ? '全ドキュメントを1つのMarkdownにまとめたもの' : 'All documentation in one Markdown file'}](${abs(isJa ? '/ja/llms-full.txt' : '/llms-full.txt')})`,
    '',
  );
  const outPath = join(distDir, isJa ? 'ja/llms.txt' : 'llms.txt');
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, `${lines.join('\n').trimEnd()}\n`);
}

function writeLlmsFull(locale) {
  const isJa = locale === 'ja';
  const docs = sortPages(pages.filter((page) => page.rel.startsWith('ja/') === isJa));
  const content = docs
    .map((page) => markdownFor(page).trim())
    .join('\n\n---\n\n');
  const outPath = join(distDir, isJa ? 'ja/llms-full.txt' : 'llms-full.txt');
  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, `${content}\n`);
}

writeLlmsIndex('en');
writeLlmsIndex('ja');
writeLlmsFull('en');
writeLlmsFull('ja');

console.log(
  `Markdown: ${pages.length} pages (.md), llms.txt / llms-full.txt (en + ja), images copied`,
);
