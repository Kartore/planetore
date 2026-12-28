---
title: "planetore build"
description: "Build PMTiles according to a schema"
---

Build PMTiles according to a schema

## Usage

```sh
planetore build [OPTIONS] <SCHEMA>
```

## Arguments

| Argument | Description |
|---|---|
| `<SCHEMA>` | Schema (YAML / JSON / JSONC / JSON5, by extension). `-` reads stdin (JSON or YAML detected from contents; relative source paths resolve from the current directory) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`; `s3://` and `gs://` URLs also work). Default: the schema's `output: {path: ...}` |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--source <NAME=PATH>` | Override a source path (e.g. --source osm=data/hokkaido.osm.pbf) |
| `--arg <NAME=VALUE>` | Value for a schema argument (`args:`) (e.g. --arg area=kyushu) |
| `--area <NAME>` | Use a Geofabrik extract as the schema's OSM source (`hokkaido`, `japan`, `monaco`, ...; `planet` for the whole planet). Downloads `NAME-latest.osm.pbf` into the source's directory if missing (Planetiler's `--area`) |
| `--download` | Download missing source files from the schema's `url` [env: PLANETORE_DOWNLOAD=] |
| `--download-only` | Download missing source files (and dictionary) and exit without building (for a separate fetch step in a container) [env: PLANETORE_DOWNLOAD_ONLY=] |
| `--offline` | Never use the network: fail if a source file is missing or a source is a URL (for air-gapped containers; cannot be combined with --download) [env: PLANETORE_OFFLINE=] |
| `--dry-run` | Validate the schema and inputs, report what would be built (sources, layers, zooms, missing files, estimated disk use) and exit without downloading or writing tiles [env: PLANETORE_DRY_RUN=] |
| `--omit-empty-layers` | Omit layers with no features from the metadata (vector_layers), as Planetiler does (`tile` always does this) |
| `--wikidata <FILE>` | Wikidata name translations (made by `planetore wikidata`; Planetiler's `wikidata_names.json` also works). Fills `name:xx` missing from tags using translations of the OSM `wikidata` tag (name_en etc. are unchanged) |
| `--tmp-dir <TMP_DIR>` | Directory for temporary files (local NVMe recommended) [env: PLANETORE_TMP_DIR=] [default: system temporary directory] |
| `--sort-chunk-size <SORT_CHUNK_SIZE>` | Size of one external sort chunk (e.g. 512M, 2G, 1.5GiB). About twice this is held in memory (three times while the memory has room for many more). `auto` uses 1/8 of free memory (64M to 1G) [env: PLANETORE_SORT_CHUNK_SIZE=] [default: auto] |
| `--sort-memory <SORT_MEMORY>` | Sorted chunks kept in memory instead of temporary files, in all (e.g. 8G; 0 writes every chunk to a file). `auto` keeps each chunk while the available memory, less the node store's page cache and an eighth of all memory, has room for it (where the available memory is unknown, as on macOS, up to a quarter of all memory) [env: PLANETORE_SORT_MEMORY=] [default: auto] |
| `--encode-memory <ENCODE_MEMORY>` | Records of tile batches read ahead of writing, in all (e.g. 4G). Tiles are written in order, so more lets threads run further past a slow tile, holding more in memory. `auto` is 16 MiB per thread, at least 256 MiB [env: PLANETORE_ENCODE_MEMORY=] [default: auto] |
| `--threads <THREADS>` | Number of threads (default: number of CPUs) [env: PLANETORE_THREADS=] |
| `--node-store <NODE_STORE>` | How node coordinates are stored (auto / packed / sorted / sparse) [default: auto] |
| `--minzoom <MINZOOM>` | Override the minimum zoom |
| `--maxzoom <MAXZOOM>` | Override the maximum zoom |
| `--bounds <BOUNDS>` | Output bounds (lon/lat west,south,east,north; e.g. --bounds 139.5,35.5,140.0,35.9). Default: the schema's `output: {bounds: ...}`, else the OSM PBF header bounds, else the extent of all features. `world` for the whole world [env: PLANETORE_BOUNDS=] [alias: --bbox] |
| `--polygon <FILE>` | Only emit tiles touching this polygon (Osmosis .poly or a vector file such as GeoJSON). For a Geofabrik extract, pass the .poly of the same name to skip tiles outside the extract |
| `--part <PART>` | Build only part K (from 1) of N (e.g. --part 2/4). Tiles of each zoom are split in Hilbert order into blocks the size of one z10 tile, dealt out to parts in turn. Merge the part files with `planetore merge` |
| `--explain <IDS>` | Featurize only these features and show which rule or plugin emitted them to which layer, at which zooms and with which attributes (`w123` / `way/123` / `n1` / `r5`, or `123` for any type; comma-separated or repeatable). The output tiles contain only these features |
| `--stats-json <STATS_JSON>` | Also write the final statistics as JSON |
| `--only-layers <LAYERS>` | Build only these layers (comma-separated; for tuning a schema) |
| `--exclude-layers <LAYERS>` | Skip these layers (comma-separated) |
| `--progress-interval <SECS>` | Progress log interval in seconds; 0 disables it [default: 10] |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`; default gzip or the schema's `output: {tile_compression: ...}`). `none` is for hosts that cannot set `Content-Encoding` (MBTiles is gzip only) |
| `--tile-type <mvt\|mlt>` | Tile format (`mvt` / `mlt`; default mvt or the schema's `output: {tile_type: ...}`). `mlt` is MapLibre Tile (read by MapLibre GL JS 5.12+ with `"encoding": "mlt"` on the source). Tiles are encoded as MVT first, then converted |
| `--max-tile-size <KIB>` | Maximum tile size (KiB after compression; default 500 or the schema's `output: {max_tile_size: ...}`). Larger tiles are fitted by merging `coalesce_as_needed` layers and thinning `drop_as_needed` layers (not at max zoom for thinning) |
| `--max-tile-features <N>` | Maximum features per tile (default unlimited or the schema's `output: {max_tile_features: ...}`). Tiles over it are handled as for the size limit: features of `coalesce_as_needed` layers are merged and those of `drop_as_needed` layers thinned |
| `--fail-on-oversize` | Fail if a tile is still over the limit (size or feature count) after coalescing and thinning (default: write it and warn; schema `output: {fail_on_oversize: true}`) |
| `--tilestats` | Add `tilestats` to the metadata (Mapbox tilestats format: per-layer feature counts, geometry, attribute value samples and ranges). Counts features of max-zoom tiles (schema `output: {tilestats: true}`) |
| `--tilestats-attributes-limit <N>` | Number of attributes in tilestats (default 1000; implies `--tilestats`; tippecanoe's `--tile-stats-attributes-limit`) |
| `--tilestats-sample-values-limit <N>` | Number of distinct values counted in tilestats (default 1000; `count` saturates here; `--tile-stats-sample-values-limit`) |
| `--tilestats-values-limit <N>` | Number of sample values in tilestats (default 100; `--tile-stats-values-limit`) |
| `--watch` | After building, watch the schema (and files under its directory) and source files, and rebuild on every change (Ctrl-C to stop). With `planetore serve`, the map shows the new tiles after each save |
| `--incremental` | Skip building when the schema, every input file and every option that affects the output are unchanged since the previous build (state in the manifest file, `<output>.manifest.json` by default). When something changed, the changed inputs are logged before rebuilding |
| `--manifest <FILE>` | Write a build manifest (input fingerprints, options, output and statistics) to this file. Implied by `--incremental`; defaults to `<output>.manifest.json` |
| `--verify-inputs` | Re-hash every input when checking an incremental build, even if its size and modification time match the manifest (for volumes or archives whose mtimes are not reliable) [env: PLANETORE_VERIFY_INPUTS=] |
| `-h, --help` | Print help |
