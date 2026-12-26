#!/usr/bin/env node
// Detects drift between English pages and their Japanese translations.
//
// Each English page under src/content/docs/ has a Japanese counterpart at the same path under
// src/content/docs/ja/. This includes both hand-written pages and the generated English
// reference pages (reference/cli/, reference/schema/), whose Japanese Markdown is edited by hand.
// translations.lock.json records the SHA-256 of the English source when the Japanese translation
// was last updated. If the English page changes without updating the Japanese page and the
// lockfile, this check fails.
//
//   npm run check:i18n     verify translations are up to date
//   npm run i18n:update    record the current English pages as translated

import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));
const contentRoot = join(docsRoot, 'src/content/docs');
const jaRoot = join(contentRoot, 'ja');
const lockPath = join(docsRoot, 'translations.lock.json');
const update = process.argv.includes('--update');

function toPosix(path) {
  return path.split(sep).join('/');
}

function listPages(root, base = root, skip = () => false) {
  const out = [];
  if (!existsSync(root)) return out;
  for (const name of readdirSync(root).sort()) {
    if (name.startsWith('_')) continue;
    const full = join(root, name);
    const rel = toPosix(relative(base, full));
    if (statSync(full).isDirectory()) {
      if (skip(`${rel}/`)) continue;
      out.push(...listPages(full, base, skip));
    } else if (name.endsWith('.md') || name.endsWith('.mdx')) {
      out.push(rel);
    }
  }
  return out;
}

function hashPage(path) {
  const content = readFileSync(path, 'utf8').replace(/\r\n/g, '\n');
  return `sha256:${createHash('sha256').update(content).digest('hex')}`;
}

function readLock() {
  if (!existsSync(lockPath)) return { version: 1, translations: {} };
  const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
  if (lock.version !== 1 || typeof lock.translations !== 'object') {
    throw new Error(`${relative(docsRoot, lockPath)} has an unsupported format`);
  }
  return lock;
}

const englishPages = listPages(contentRoot, contentRoot, (dir) => dir === 'ja/');
const japanesePages = new Set(listPages(jaRoot));
const lock = readLock();
const nextTranslations = {};
const stale = [];
const missing = [];
const orphans = [];

for (const rel of englishPages) {
  const jaRel = `ja/${rel}`;
  const englishPath = join(contentRoot, rel);
  const japanesePath = join(jaRoot, rel);
  if (!existsSync(japanesePath)) {
    missing.push(rel);
    continue;
  }
  japanesePages.delete(rel);
  const sourceHash = hashPage(englishPath);
  nextTranslations[rel] = { ja: jaRel, sourceHash };
  const recorded = lock.translations[rel];
  if (!recorded || recorded.ja !== jaRel || recorded.sourceHash !== sourceHash) {
    stale.push({ rel, reason: recorded ? 'English source changed' : 'not recorded in lockfile' });
  }
}

for (const rel of japanesePages) orphans.push(rel);

for (const rel of Object.keys(lock.translations)) {
  if (!(rel in nextTranslations) && !missing.includes(rel)) {
    // Entry for a removed page or a page without a Japanese translation; removed on update.
    stale.push({ rel, reason: 'no longer has a Japanese translation' });
  }
}

if (update) {
  const sorted = Object.fromEntries(
    Object.entries(nextTranslations).sort(([a], [b]) => a.localeCompare(b)),
  );
  writeFileSync(lockPath, `${JSON.stringify({ version: 1, translations: sorted }, null, 2)}\n`);
  console.log(`Updated ${relative(docsRoot, lockPath)} (${Object.keys(sorted).length} translations)`);
}

const problems = stale.length + missing.length + orphans.length;
if (update) {
  // Missing translations and orphaned Japanese pages are still errors after an update.
  const remaining = missing.length + orphans.length;
  if (remaining > 0) printReport([], missing, orphans);
  else console.log(`All ${englishPages.length} English pages have a recorded Japanese translation.`);
  process.exit(remaining > 0 ? 1 : 0);
}

if (problems === 0) {
  console.log(
    `Translations are up to date (${englishPages.length} Japanese translations match their English source).`,
  );
  process.exit(0);
}

printReport(stale, missing, orphans);
console.log('');
console.log('To fix:');
console.log('  1. Update the Japanese page(s) under src/content/docs/ja/.');
console.log('  2. Run `npm run i18n:update` to record the new English source hash.');
console.log('     (or edit translations.lock.json by hand)');
process.exit(1);

function printReport(stale, missing, orphans) {
  if (stale.length > 0) {
    console.log(`Drift detected (${stale.length}):`);
    for (const { rel, reason } of stale) {
      console.log(`  - ${rel}: ${reason}; update src/content/docs/ja/${rel}`);
    }
  }
  if (missing.length > 0) {
    console.log(`Missing Japanese translations (${missing.length}):`);
    for (const rel of missing) {
      console.log(`  - ${rel}: expected src/content/docs/ja/${rel}`);
    }
  }
  if (orphans.length > 0) {
    console.log(`Japanese pages without an English source (${orphans.length}):`);
    for (const rel of orphans) {
      console.log(`  - ja/${rel}: no src/content/docs/${rel}`);
    }
  }
}
