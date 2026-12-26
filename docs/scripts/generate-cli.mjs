// Generates the English CLI reference pages from `planetore --help`.
//
// The command tree, descriptions, arguments and options all come from clap, so the reference
// stays in sync with the binary. Japanese pages live under src/content/docs/ja/reference/cli/ and
// are edited by hand; `npm run check:i18n` detects when the English source changed. The output is
// committed to the repository so the site can be built without a Rust toolchain (e.g. by
// Cloudflare Workers Builds); run `npm run generate` after changing the CLI.

import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));
const repoRoot = fileURLToPath(new URL('../..', import.meta.url));

function newestBinary(candidates) {
  let best = null;
  for (const candidate of candidates) {
    if (!existsSync(candidate)) continue;
    const mtime = statSync(candidate).mtimeMs;
    if (!best || mtime > best.mtime) best = { path: candidate, mtime };
  }
  return best?.path ?? null;
}

export function resolvePlanetore() {
  if (process.env.PLANETORE_BIN) {
    const bin = process.env.PLANETORE_BIN;
    if (!existsSync(bin)) {
      throw new Error(`PLANETORE_BIN does not exist: ${bin}`);
    }
    return bin;
  }
  const existing = newestBinary([
    join(repoRoot, 'target/release/planetore'),
    join(repoRoot, 'target/debug/planetore'),
  ]);
  if (existing) return existing;

  console.log('planetore binary not found; building it with cargo...');
  execFileSync('cargo', ['build', '--quiet', '-p', 'planetore-cli'], {
    cwd: repoRoot,
    stdio: ['ignore', 'ignore', 'inherit'],
  });
  return join(repoRoot, 'target/debug/planetore');
}

function runHelp(bin, pathParts) {
  return execFileSync(bin, [...pathParts, '--help'], {
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
    env: { ...process.env, NO_COLOR: '1', CLICOLOR: '0' },
  });
}

/**
 * Parse clap's long help output into description, usage and entry lists.
 * Clap prints entries at indentation 2-6 (depending on whether a short flag exists) and wraps
 * continuation lines at a deeper indentation.
 */
export function parseHelp(text) {
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  let i = 0;
  const descriptionLines = [];
  while (i < lines.length && lines[i].trim() !== '') {
    descriptionLines.push(lines[i].trim());
    i += 1;
  }

  const result = {
    description: descriptionLines.join(' '),
    usage: '',
    arguments: [],
    options: [],
    commands: [],
  };

  let section = null;
  let current = null;
  const lists = { arguments: result.arguments, options: result.options, commands: result.commands };

  for (; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.trim() === '') {
      continue;
    }

    const usage = line.match(/^Usage:\s*(.*)$/);
    if (usage) {
      result.usage = usage[1].trim();
      section = null;
      continue;
    }
    const heading = line.match(/^(Arguments|Options|Commands):\s*$/);
    if (heading) {
      section = heading[1].toLowerCase();
      current = null;
      continue;
    }
    if (!section) continue;

    const indent = line.length - line.trimStart().length;
    const trimmed = line.trim();

    if (indent <= 6) {
      // A new entry. Split "spec  description" on two or more spaces.
      const split = trimmed.match(/^(.+?)\s{2,}(.*)$/);
      const spec = (split ? split[1] : trimmed).trim();
      const desc = (split ? split[2] : '').trim();
      current = section === 'commands' ? { name: spec, description: desc } : { spec, description: desc };
      lists[section].push(current);
    } else if (current) {
      // Continuation line of the current description.
      current.description = current.description ? `${current.description} ${trimmed}` : trimmed;
    }
  }

  return result;
}

export function collectCommand(bin, pathParts) {
  const parsed = parseHelp(runHelp(bin, pathParts));
  const node = {
    path: pathParts,
    description: parsed.description,
    usage: parsed.usage,
    arguments: parsed.arguments,
    options: parsed.options,
    children: [],
  };
  for (const command of parsed.commands) {
    if (command.name === 'help') continue;
    node.children.push(collectCommand(bin, [...pathParts, command.name]));
  }
  return node;
}

function slugFor(pathParts) {
  return pathParts.join('-');
}

function sanitizeDescription(text) {
  // `--tmp-dir` prints the current machine's temp directory as its default; keep the docs portable.
  return String(text ?? '').replace(
    /\[default: [^\]]*(?:\/var\/folders\/|\/tmp\/|\\AppData\\|TemporaryItems)[^\]]*\]/g,
    '[default: system temporary directory]',
  );
}

function mdCell(text) {
  return sanitizeDescription(text)
    .replace(/\r?\n+/g, ' ')
    .replace(/\|/g, '\\|')
    .trim();
}

function codeCell(spec) {
  return `\`${sanitizeDescription(spec).replace(/\|/g, '\\|').replace(/`/g, '\\`')}\``;
}

function commandTable(children) {
  const rows = children.map((child) => {
    const slug = slugFor(child.path);
    const name = child.path.join(' ');
    return `| [\`${name}\`](/reference/cli/${slug}/) | ${mdCell(child.description)} |`;
  });
  return ['| Command | Description |', '|---|---|', ...rows].join('\n');
}

function optionsTable(options) {
  const out = ['| Option | Description |', '|---|---|'];
  for (const option of options) {
    out.push(`| ${codeCell(option.spec)} | ${mdCell(option.description)} |`);
  }
  return out.join('\n');
}

function pageContent(node) {
  const title = `planetore ${node.path.join(' ')}`;
  const description = sanitizeDescription(node.description);
  const out = [
    '---',
    `title: ${JSON.stringify(title)}`,
    `description: ${JSON.stringify(description)}`,
    '---',
    '',
    description,
    '',
    '## Usage',
    '',
    '```sh',
    node.usage,
    '```',
  ];

  if (node.arguments.length > 0) {
    out.push('', '## Arguments', '', '| Argument | Description |', '|---|---|');
    for (const arg of node.arguments) {
      out.push(`| ${codeCell(arg.spec)} | ${mdCell(arg.description)} |`);
    }
  }

  if (node.children.length > 0) {
    out.push('', '## Subcommands', '', commandTable(node.children));
  }

  if (node.options.length > 0) {
    out.push('', '## Options', '', optionsTable(node.options));
  }

  return `${out.join('\n')}\n`;
}

function indexContent(root) {
  const out = [
    '---',
    'title: CLI reference',
    'description: Every planetore command and option, generated from the CLI help.',
    '---',
    '',
    sanitizeDescription(root.description),
    '',
    'This reference is generated from `planetore --help` and the help of each subcommand. ' +
      'Run `npm run generate` in `docs/` after changing the CLI.',
    '',
    '## Usage',
    '',
    '```sh',
    root.usage,
    '```',
    '',
    '## Commands',
    '',
    commandTable(root.children),
  ];
  if (root.options.length > 0) {
    out.push('', '## Options', '', optionsTable(root.options));
  }
  out.push(
    '',
    'Run `planetore <command> --help` in your terminal for the same information, or see the ' +
      'generated pages in the sidebar.',
  );
  return `${out.join('\n')}\n`;
}

function sidebarItems(node, depth = 0) {
  return node.children.map((child) => {
    const label = child.path.at(-1);
    if (child.children.length > 0) {
      return { label, items: sidebarItems(child, depth + 1) };
    }
    return {
      label: depth === 0 ? child.path.join(' ') : label,
      slug: `reference/cli/${slugFor(child.path)}`,
    };
  });
}

export function generateCliReference(bin = resolvePlanetore()) {
  const version = execFileSync(bin, ['--version'], { encoding: 'utf8' }).trim();
  const root = collectCommand(bin, []);

  const outDir = join(docsRoot, 'src/content/docs/reference/cli');
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });

  writeFileSync(join(outDir, 'index.md'), indexContent(root));

  const writeTree = (node) => {
    if (node.path.length > 0) {
      writeFileSync(join(outDir, `${slugFor(node.path)}.md`), pageContent(node));
    }
    for (const child of node.children) writeTree(child);
  };
  writeTree(root);

  const pages = readdirSync(outDir).length;
  console.log(`CLI reference: ${pages} pages from ${bin} (${version})`);

  return [
    { label: 'Overview', translations: { ja: '概要' }, slug: 'reference/cli' },
    ...sidebarItems(root),
  ];
}
