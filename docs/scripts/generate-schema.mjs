// Generates the English schema reference pages from the JSON Schema printed by
// `planetore json-schema` (the same JSON as planetore.schema.json). Descriptions, types and
// defaults all come from the Rust doc comments on the schema structs, so the reference stays in
// sync with the implementation. Japanese pages live under src/content/docs/ja/reference/schema/
// and are edited by hand; `npm run check:i18n` detects when the English source changed.

import { mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const docsRoot = fileURLToPath(new URL('..', import.meta.url));

const pages = [
  {
    slug: 'index',
    file: 'index.md',
    title: 'Schema reference',
    titleJa: 'スキーマリファレンス',
    description: 'Top-level keys, arguments, reusable definitions and plugins.',
    defs: [],
  },
  {
    slug: 'sources',
    file: 'sources.md',
    title: 'Sources, joins and patches',
    titleJa: 'ソース・結合・パッチ',
    description: 'Input sources, lookup tables, relations, collect tables and patches.',
    defs: ['SourceDef', 'RawJoin', 'RawPatch', 'PatchMode', 'Patterns', 'OneOrMany'],
  },
  {
    slug: 'layers',
    file: 'layers.md',
    title: 'Layers and feature rules',
    titleJa: 'レイヤーとフィーチャールール',
    description: 'Layers, feature rules, attributes, ordering, limits and tile-stage settings.',
    defs: [
      'RawLayer',
      'RawRule',
      'RawAllAttributes',
      'RawAllAttributesFilter',
      'RawAsNeeded',
      'RawThin',
      'RawOrderKey',
      'RawOrderKeyWith',
      'RawTileFilters',
      'RawTileFilter',
      'RawTileAttributes',
      'RawTileAttributeSet',
      'RawGroupBy',
      'RawLimit',
      'RawDedupe',
      'RawRemoveFilled',
      'RawLabelGrid',
    ],
  },
  {
    slug: 'postprocessing',
    file: 'postprocessing.md',
    title: 'Merging and post-processing',
    titleJa: 'マージと後処理',
    description: 'Line and polygon merging, clustering, thinning, density and shared borders.',
    defs: [
      'RawMerge',
      'RawMergeMulti',
      'RawCluster',
      'RawDropRate',
      'RawPointDensity',
      'RawPointDensityWith',
      'RawSharedBorders',
      'RawSharedBordersWith',
      'RawSimplifyAlgorithm',
    ],
  },
  {
    slug: 'text',
    file: 'text.md',
    title: 'Japanese text and romanization',
    titleJa: '日本語テキストとローマ字化',
    description: 'Morphological segmentation, readings and romanization settings.',
    defs: ['RawSegmenter', 'RawRomanize'],
  },
  {
    slug: 'output',
    file: 'output.md',
    title: 'Output settings',
    titleJa: '出力設定',
    description: 'Output path, bounds, tile format and compression, size limits and tilestats.',
    defs: [
      'RawOutput',
      'RawBounds',
      'RawClip',
      'RawClipMode',
      'RawTileCompression',
      'RawTileType',
      'RawTilestats',
      'RawTilestatsLimits',
      'RawWikidata',
      'RawWikidataFull',
    ],
  },
];

const defTitles = {
  OneOrMany: 'One or many (`OneOrMany`)',
  PatchMode: 'Patch mode (`PatchMode`)',
  Patterns: 'Patterns (`Patterns`)',
  RawAllAttributes: '`all_attributes` (`RawAllAttributes`)',
  RawAllAttributesFilter: '`all_attributes` filter (`RawAllAttributesFilter`)',
  RawAsNeeded: '`drop_as_needed` / `coalesce_as_needed` (`RawAsNeeded`)',
  RawBounds: 'Bounds (`RawBounds`)',
  RawClip: '`clip` (`RawClip`)',
  RawClipMode: 'Clip mode (`RawClipMode`)',
  RawCluster: 'Point clustering (`RawCluster`)',
  RawDedupe: 'Dedupe (`RawDedupe`)',
  RawDropRate: 'Point thinning by zoom (`RawDropRate`)',
  RawGroupBy: '`group_by` (`RawGroupBy`)',
  RawJoin: 'Join table (`RawJoin`)',
  RawLabelGrid: 'Label grid (`RawLabelGrid`)',
  RawLayer: 'Layer (`RawLayer`)',
  RawLimit: 'Feature limit (`RawLimit`)',
  RawMerge: 'Line and polygon merge (`RawMerge`)',
  RawMergeMulti: 'Multi-feature merge (`RawMergeMulti`)',
  RawOrderKey: '`order_by` key (`RawOrderKey`)',
  RawOrderKeyWith: '`order_by` key settings (`RawOrderKeyWith`)',
  RawOutput: 'Output settings (`RawOutput`)',
  RawPatch: 'Patch (`RawPatch`)',
  RawPointDensity: '`point_density` (`RawPointDensity`)',
  RawPointDensityWith: 'Point density settings (`RawPointDensityWith`)',
  RawRemoveFilled: '`remove_filled` (`RawRemoveFilled`)',
  RawRomanize: 'Romanization (`RawRomanize`)',
  RawRule: 'Feature rule (`RawRule`)',
  RawSegmenter: 'Segmenter (`RawSegmenter`)',
  RawSharedBorders: '`shared_borders` / `shared_nodes` (`RawSharedBorders`)',
  RawSharedBordersWith: 'Shared borders settings (`RawSharedBordersWith`)',
  RawSimplifyAlgorithm: 'Simplification algorithm (`RawSimplifyAlgorithm`)',
  RawThin: 'Thinning strategy (`RawThin`)',
  RawTileAttributeSet: 'Tile attribute set (`RawTileAttributeSet`)',
  RawTileAttributes: 'Tile attributes (`RawTileAttributes`)',
  RawTileCompression: 'Tile compression (`RawTileCompression`)',
  RawTileFilter: 'Tile filter (`RawTileFilter`)',
  RawTileFilters: 'Tile filters (`RawTileFilters`)',
  RawTileType: 'Tile type (`RawTileType`)',
  RawTilestats: '`tilestats` (`RawTilestats`)',
  RawTilestatsLimits: 'Tilestats limits (`RawTilestatsLimits`)',
  RawWikidata: '`wikidata` (`RawWikidata`)',
  RawWikidataFull: 'Wikidata settings (`RawWikidataFull`)',
  SourceDef: 'Source (`SourceDef`)',
};

const pageForDef = new Map();
for (const page of pages) {
  for (const def of page.defs) pageForDef.set(def, page);
}

function anchorFor(name) {
  return name.toLowerCase();
}

function defLink(name) {
  const page = pageForDef.get(name);
  if (!page) throw new Error(`Schema definition ${name} is not assigned to a reference page`);
  return `[${name}](/reference/schema/${page.slug}/#${anchorFor(name)})`;
}

function formatType(schema) {
  if (!schema) return '—';
  if (schema.$ref) return defLink(schema.$ref.split('/').pop());
  if (schema.anyOf) return schema.anyOf.map(formatType).join(' or ');
  if (schema.oneOf) return schema.oneOf.map(formatType).join(' or ');
  if (schema.enum) {
    return schema.enum.map((value) => `\`${value}\``).join(' / ');
  }
  if ('const' in schema) return `\`${schema.const}\``;
  const arrayType = () => {
    const item = schema.items ? formatType(schema.items) : 'any';
    return `array of ${item}`;
  };
  const objectType = () => {
    const extra = schema.additionalProperties;
    if (extra && typeof extra === 'object') return `map of ${formatType(extra)}`;
    return 'object';
  };
  if (Array.isArray(schema.type)) {
    return schema.type
      .map((type) => {
        if (type === 'array') return arrayType();
        if (type === 'object') return objectType();
        return type;
      })
      .join(' or ');
  }
  if (schema.type === 'array') return arrayType();
  if (schema.type === 'object') return objectType();
  return schema.type ?? 'any';
}

function formatDefault(schema) {
  if (!('default' in schema)) return '—';
  const value = schema.default;
  if (value === null) return '`null`';
  if (typeof value === 'string') return value === '' ? '`""`' : `\`${value}\``;
  if (typeof value === 'object') return `\`${JSON.stringify(value)}\``;
  return `\`${String(value)}\``;
}

function mdCell(text) {
  return String(text ?? '')
    .replace(/\r?\n+/g, ' ')
    .replace(/\|/g, '\\|')
    .trim();
}

function propertyTable(schema, { includeDefault = true } = {}) {
  const properties = schema.properties ?? {};
  const required = new Set(schema.required ?? []);
  const rows = Object.entries(properties).map(([name, prop]) => {
    const requiredMark = required.has(name) ? ' *(required)*' : '';
    const type = mdCell(formatType(prop));
    const def = includeDefault ? mdCell(formatDefault(prop)) : '';
    const desc = mdCell(prop.description ?? '');
    return includeDefault
      ? `| \`${name}\`${requiredMark} | ${type} | ${def} | ${desc} |`
      : `| \`${name}\`${requiredMark} | ${type} | ${desc} |`;
  });
  const header = includeDefault
    ? ['| Name | Type | Default | Description |', '|---|---|---|---|']
    : ['| Name | Type | Description |', '|---|---|---|'];
  return [...header, ...rows].join('\n');
}

function definitionSection(name, schema) {
  const title = defTitles[name] ?? name;
  const out = [`<a id="${anchorFor(name)}"></a>`, '', `## ${title}`, ''];
  if (schema.description) {
    out.push(schema.description.trim(), '');
  }
  if (schema.properties) {
    out.push(propertyTable(schema), '');
  } else {
    out.push(`**Type:** ${formatType(schema)}`, '');
  }
  return out.join('\n');
}

function inlineSection(anchor, title, schema, description) {
  const out = [`<a id="${anchor}"></a>`, '', `## ${title}`, ''];
  if (description) out.push(description.trim(), '');
  out.push(propertyTable(schema), '');
  return out.join('\n');
}

const topLevelTypes = {
  layers: () => 'array of ' + defLink('RawLayer'),
  sources: () => 'map of ' + defLink('SourceDef'),
  joins: () => 'map of ' + defLink('RawJoin'),
  relations: () => '[map of relation definitions](/reference/schema/sources/#relations)',
  collect: () => '[map of collect definitions](/reference/schema/sources/#collect)',
  plugins: () => '[array of plugin settings](/reference/schema/#plugins)',
  patches: () => 'array of ' + defLink('RawPatch'),
  segmenter: () => defLink('RawSegmenter') + ' or null',
  output: () => defLink('RawOutput') + ' or null',
  wikidata: () => defLink('RawWikidata') + ' or null',
  extends: () => defLink('OneOrMany') + ' or null',
  remove_layers: () => 'array of `string`',
  args: () => 'map of defaults and descriptions',
  defs: () => 'map of expressions',
};

const topLevelDescriptions = {
  name: 'Tileset name (PMTiles metadata).',
  description: 'Tileset description (PMTiles metadata).',
  minzoom: 'Minimum zoom of the tileset (default `0`).',
  maxzoom: 'Maximum zoom of the tileset (default `14`).',
  layers: 'Layers and their feature rules. See the [Layers guide](/guides/schema/#layers-and-feature-rules).',
};

function generateIndex(schema) {
  const props = schema.properties;
  const out = [
    '---',
    'title: Schema reference',
    'description: Top-level keys, arguments, reusable definitions and plugins of the Planetore schema.',
    '---',
    '',
    'This reference is generated from `planetore.schema.json` (printed by `planetore json-schema`). ' +
      'It lists every key of the schema format with its type, default and description. For a ' +
      'narrative introduction and examples, see the [Schema guide](/guides/schema/).',
    '',
    '## Top-level keys',
    '',
    '| Key | Type | Description |',
    '|---|---|---|',
  ];
  for (const [name, prop] of Object.entries(props)) {
    const type = topLevelTypes[name] ? topLevelTypes[name]() : formatType(prop);
    const description = prop.description || topLevelDescriptions[name] || '';
    out.push(`| \`${name}\` | ${mdCell(type)} | ${mdCell(description)} |`);
  }
  out.push('', '## Sections', '');
  for (const page of pages.slice(1)) {
    out.push(`- [${page.title}](/reference/schema/${page.slug}/) — ${page.description}`);
  }
  out.push('');

  const plugins = props.plugins?.items;
  if (plugins?.properties) {
    out.push(
      inlineSection(
        'plugins',
        'Plugins',
        plugins,
        (props.plugins.description ? `${props.plugins.description}. ` : '') +
          'Built-in Rust plugins take their own settings under `plugins:`; WASM plugins are ' +
          'identified by `wasm:`. See the [Plugins guide](/guides/plugins/).',
      ),
    );
  }
  return out.join('\n');
}

function generatePage(schema, page) {
  if (page.slug === 'index') return generateIndex(schema);

  const out = [
    '---',
    `title: ${JSON.stringify(page.title)}`,
    `description: ${JSON.stringify(page.description)}`,
    '---',
    '',
    `${page.description} Generated from \`planetore.schema.json\`; see the ` +
      '[Schema guide](/guides/schema/) for examples.',
    '',
  ];

  for (const name of page.defs) {
    const def = schema.$defs[name];
    if (!def) throw new Error(`Missing definition $defs/${name} in planetore.schema.json`);
    out.push(definitionSection(name, def));
  }

  if (page.slug === 'sources') {
    const relations = schema.properties.relations?.additionalProperties;
    if (relations?.properties) {
      out.push(
        inlineSection(
          'relations',
          'Relations',
          relations,
          `${schema.properties.relations.description}. See the ` +
            '[Expressions guide](/guides/expressions/#relations-and-collect-tables) for the `rel_*` functions.',
        ),
      );
    }
    const collect = schema.properties.collect?.additionalProperties;
    if (collect?.properties) {
      out.push(
        inlineSection(
          'collect',
          'Collect tables',
          collect,
          `${schema.properties.collect.description.replace(/\s+/g, ' ')}. See the ` +
            '[Schema guide](/guides/schema/#collect-and-defer) for an example.',
        ),
      );
    }
  }

  return out.join('\n').replace(/\n{3,}/g, '\n\n').trimEnd() + '\n';
}

export function generateSchemaReference(schema) {
  const known = new Set(Object.keys(schema.$defs ?? {}));
  const assigned = new Set(pages.flatMap((page) => page.defs));
  for (const name of known) {
    if (!assigned.has(name)) throw new Error(`Schema definition ${name} is not assigned to a page`);
  }
  for (const name of assigned) {
    if (!known.has(name)) throw new Error(`Schema definition ${name} does not exist`);
  }

  const outDir = join(docsRoot, 'src/content/docs/reference/schema');
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });

  for (const page of pages) {
    writeFileSync(join(outDir, page.file), generatePage(schema, page));
  }
  console.log(`Schema reference: ${pages.length} pages from planetore json-schema`);

  return pages.map((page) => ({
    label: page.slug === 'index' ? 'Overview' : page.title,
    translations: { ja: page.slug === 'index' ? '概要' : page.titleJa },
    slug: `reference/schema${page.slug === 'index' ? '' : `/${page.slug}`}`,
  }));
}
