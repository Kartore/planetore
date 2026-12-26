#!/usr/bin/env node
// Creates a new documentation page from templates/page.md.
//
//   npm run new -- guides/my-page "My page" "One-sentence description"

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));
const contentRoot = join(docsRoot, 'src/content/docs');

const [rawPath, title, description = 'One-sentence summary of this page.'] = process.argv.slice(2);
if (!rawPath || !title) {
  console.error('Usage: npm run new -- <path> "<title>" ["<description>"]');
  console.error('Example: npm run new -- guides/joins "Joins" "Look up attributes from external tables."');
  process.exit(1);
}

const withExt = rawPath.endsWith('.md') || rawPath.endsWith('.mdx') ? rawPath : `${rawPath}.md`;
const target = resolve(contentRoot, withExt);
if (!target.startsWith(contentRoot)) {
  console.error('The page path must stay inside src/content/docs/.');
  process.exit(1);
}
if (existsSync(target)) {
  console.error(`Page already exists: ${relative(docsRoot, target)}`);
  process.exit(1);
}

const template = readFileSync(join(docsRoot, 'templates/page.md'), 'utf8');
const content = template
  .replaceAll('{{title}}', title.replaceAll('"', '\\"'))
  .replaceAll('{{description}}', description.replaceAll('"', '\\"'));

mkdirSync(dirname(target), { recursive: true });
writeFileSync(target, content);
console.log(`Created ${relative(docsRoot, target)}`);
console.log('Add it to the sidebar in astro.config.mjs if it is a hand-written page.');
