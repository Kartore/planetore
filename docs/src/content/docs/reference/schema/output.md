---
title: "Output settings"
description: "Output path, bounds, tile format and compression, size limits and tilestats."
---

Output path, bounds, tile format and compression, size limits and tilestats. Generated from `planetore.schema.json`; see the [Schema guide](/guides/schema/) for examples.

<a id="rawoutput"></a>

## Output settings (`RawOutput`)

Output settings (defaults for `planetore build` options; options given take precedence)

| Name | Type | Default | Description |
|---|---|---|---|
| `bounds` | [RawBounds](/reference/schema/output/#rawbounds) or null | — | Area to output: `[west, south, east, north]` in degrees or `"west,south,east,north"`; `world` (or `planet`) for the whole world. Defaults to the bounds in the OSM PBF header |
| `fail_on_oversize` | boolean or null | `null` | Fail if a tile still exceeds a limit (size or feature count) after coalescing and dropping (default false: warn) |
| `max_tile_features` | integer or null | `null` | Max features per tile (unlimited by default). Tiles over it are reduced as for the size limit: `coalesce_as_needed` layers are merged and `drop_as_needed` layers are thinned |
| `max_tile_size` | integer or null | `null` | Max tile size (KiB after compression, default 500). Larger tiles are reduced by merging `coalesce_as_needed` layers and thinning `drop_as_needed` layers (not at max zoom for thinning) |
| `path` | string or null | `null` | Output file, relative to the schema file, or an `s3://` / `gs://` URL. As with `-o`, a `.mbtiles` extension writes MBTiles and a trailing `/` writes a `{z}/{x}/{y}` directory |
| `tile_compression` | [RawTileCompression](/reference/schema/output/#rawtilecompression) or null | — | Tile compression (`gzip` / `none`, default `gzip`) |
| `tile_type` | [RawTileType](/reference/schema/output/#rawtiletype) or null | — | Tile format (`mvt` / `mlt`, default `mvt`) |
| `tilestats` | [RawTilestats](/reference/schema/output/#rawtilestats) or null | — | Write `tilestats` into the metadata (Mapbox tilestats format: per-layer feature count, geometry, attribute value samples and ranges; default false). Counts features at max zoom |

<a id="rawbounds"></a>

## Bounds (`RawBounds`)

**Type:** array of number or string

<a id="rawclip"></a>

## `clip` (`RawClip`)

Whether to clip to tiles

**Type:** boolean or [RawClipMode](/reference/schema/output/#rawclipmode)

<a id="rawclipmode"></a>

## Clip mode (`RawClipMode`)

**Type:** `single_tile`

<a id="rawtilecompression"></a>

## Tile compression (`RawTileCompression`)

**Type:** `gzip` / `none`

<a id="rawtiletype"></a>

## Tile type (`RawTileType`)

**Type:** `mvt` / `mlt`

<a id="rawtilestats"></a>

## `tilestats` (`RawTilestats`)

`tilestats`: `true` or limits

**Type:** boolean or [RawTilestatsLimits](/reference/schema/output/#rawtilestatslimits)

<a id="rawtilestatslimits"></a>

## Tilestats limits (`RawTilestatsLimits`)

| Name | Type | Default | Description |
|---|---|---|---|
| `attributes_limit` | integer or null | `null` | Number of attributes listed (default 1000; tippecanoe `--tile-stats-attributes-limit`) |
| `sample_values_limit` | integer or null | `null` | Number of distinct values counted (default 1000; `count` caps here; `--tile-stats-sample-values-limit`) |
| `values_limit` | integer or null | `null` | Number of sample values listed (default 100; `--tile-stats-values-limit`) |

<a id="rawwikidata"></a>

## `wikidata` (`RawWikidata`)

`wikidata: data/wikidata_names.json` or `{path: ..., optional: true}`

**Type:** string or [RawWikidataFull](/reference/schema/output/#rawwikidatafull)

<a id="rawwikidatafull"></a>

## Wikidata settings (`RawWikidataFull`)

| Name | Type | Default | Description |
|---|---|---|---|
| `optional` | boolean | `false` | If the file is missing, warn and continue without translations |
| `path` *(required)* | string | — | Translation file (relative to the schema) |
