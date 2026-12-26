---
title: Schema reference
description: Top-level keys, arguments, reusable definitions and plugins of the Planetore schema.
---

This reference is generated from `planetore.schema.json` (printed by `planetore json-schema`). It lists every key of the schema format with its type, default and description. For a narrative introduction and examples, see the [Schema guide](/guides/schema/).

## Top-level keys

| Key | Type | Description |
|---|---|---|
| `$schema` | string or null | Location of this JSON Schema (for editor completion in JSON; ignored when loading) |
| `args` | map of defaults and descriptions | Schema arguments (name -> default, or {default, description}). `${args.NAME}` in strings is replaced with the value; override with `planetore build --arg NAME=VALUE` |
| `attribution` | string | Attribution shown on the map (HTML) |
| `collect` | [map of collect definitions](/reference/schema/sources/#collect) | Tables aggregated while reading (name -> definition); read with agg / side in defer rules and layer filters |
| `defs` | map of expressions | Named expressions (name -> expression). `defs.NAME` in expressions is replaced with `(expr)`. Expressions may reference each other and use `args.NAME` |
| `description` | string | Tileset description (PMTiles metadata). |
| `extends` | [OneOrMany](/reference/schema/sources/#oneormany) or null | Base schemas (relative to this file; a list is merged in order). `layers` with the same `id` and `plugins` / `patches` with the same `name` replace the base in place, new ones are appended. `sources`, `joins`, `relations`, `collect`, `args` and `defs` are replaced per name, `output` per field; other keys replace the base's |
| `joins` | map of [RawJoin](/reference/schema/sources/#rawjoin) | Tables looked up by key (name -> definition), for the expression functions join / within / near / intersects, collect's `each: overlaps` and the rule's geometry_from |
| `layers` | array of [RawLayer](/reference/schema/layers/#rawlayer) | Layers and their feature rules. See the [Layers guide](/guides/schema/#layers-and-feature-rules). |
| `maxzoom` | integer | Maximum zoom of the tileset (default `14`). |
| `minzoom` | integer | Minimum zoom of the tileset (default `0`). |
| `name` | string | Tileset name (PMTiles metadata) |
| `output` | [RawOutput](/reference/schema/output/#rawoutput) or null | Output settings (file, bounds, tile format and compression, size / feature limits, tilestats). Defaults for `planetore build` `-o`, `--bounds`, `--tile-type`, `--tile-compression`, `--max-tile-size`, `--max-tile-features`, `--fail-on-oversize` and `--tilestats` (options given take precedence) |
| `patches` | array of [RawPatch](/reference/schema/sources/#rawpatch) | Patches: after tiling, delete or cut features of some sources where they meet a mask polygon, and add features from other files (applied in order) |
| `plugins` | [array of plugin settings](/reference/schema/#plugins) | Built-in Rust plugins and WASM plugins (entries with `wasm:`) |
| `relations` | [map of relation definitions](/reference/schema/sources/#relations) | Pass OSM relation values to their members (name -> definition); read with rel_ functions |
| `remove_layers` | array of `string` | Layers to remove from the `extends` base schemas |
| `segmenter` | [RawSegmenter](/reference/schema/text/#rawsegmenter) or null | Morphological analyzer that inserts line-break hints (U+200B) at word boundaries in labels. Applies to the expression `segment()` and to the attributes chosen by `layers` / `attributes` |
| `sources` | map of [SourceDef](/reference/schema/sources/#sourcedef) | Inputs (name -> definition) |
| `wikidata` | [RawWikidata](/reference/schema/output/#rawwikidata) or null | Wikidata name translation file (made by `planetore wikidata`, relative to the schema). Fills `name:xx` missing from tags using translations of the OSM `wikidata` tag. `build --wikidata` takes precedence |

## Sections

- [Sources, joins and patches](/reference/schema/sources/) — Input sources, lookup tables, relations, collect tables and patches.
- [Layers and feature rules](/reference/schema/layers/) — Layers, feature rules, attributes, ordering, limits and tile-stage settings.
- [Merging and post-processing](/reference/schema/postprocessing/) — Line and polygon merging, clustering, thinning, density and shared borders.
- [Japanese text and romanization](/reference/schema/text/) — Morphological segmentation, readings and romanization settings.
- [Output settings](/reference/schema/output/) — Output path, bounds, tile format and compression, size limits and tilestats.

<a id="plugins"></a>

## Plugins

Built-in Rust plugins and WASM plugins (entries with `wasm:`). Built-in Rust plugins take their own settings under `plugins:`; WASM plugins are identified by `wasm:`. See the [Plugins guide](/guides/plugins/).

| Name | Type | Default | Description |
|---|---|---|---|
| `config` | any | — | WASM: settings passed as JSON to the module's planetore_init |
| `exclude_layers` | array of string | — | Layers not to build |
| `keys` | array of string or map of `true` or string or array of string | — | WASM: pass only features with these tags to the module. A list of tag names, or tag name -> value (true matches any value) |
| `layers` | array of string or object | — | WASM: layers the module emits features into (a name or {id, min_zoom, max_zoom, description}) |
| `name` *(required)* | string | — | Plugin name (built-in: openmaptiles) |
| `sources` | array of string | — | Sources the plugin reads (in this order) |
| `wasm` | string | — | WASM plugin module (path relative to the schema file). Setting it makes this a WASM plugin |
