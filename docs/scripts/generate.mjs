#!/usr/bin/env node
// Regenerates the CLI and schema reference pages and the sidebar navigation that links to them.
//
// Sources of truth:
//   - CLI reference: `planetore --help` and each subcommand's help
//   - Schema reference: `planetore json-schema`

import { execFileSync } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { generateCliReference, resolvePlanetore } from './generate-cli.mjs';
import { generateSchemaReference } from './generate-schema.mjs';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));

const bin = resolvePlanetore();
const schemaJson = execFileSync(bin, ['json-schema'], {
  encoding: 'utf8',
  maxBuffer: 32 * 1024 * 1024,
});
const schema = JSON.parse(schemaJson);

const cli = generateCliReference(bin);
const schemaNav = generateSchemaReference(schema);

const generatedDir = join(docsRoot, 'src/generated');
mkdirSync(generatedDir, { recursive: true });
writeFileSync(
  join(generatedDir, 'navigation.json'),
  `${JSON.stringify({ cli, schema: schemaNav }, null, 2)}\n`,
);

console.log('Wrote src/generated/navigation.json');
