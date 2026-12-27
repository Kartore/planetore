---
title: "planetore join"
description: "Join separately built tilesets by putting the layers of same-coordinate tiles side by side (like tippecanoe's tile-join). For layers with the same name, the later file wins"
---

Join separately built tilesets by putting the layers of same-coordinate tiles side by side (like tippecanoe's tile-join). For layers with the same name, the later file wins

## Usage

```sh
planetore join [OPTIONS] --output <OUTPUT> <INPUTS>...
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUTS>...` | Tilesets to join (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory). For layers with the same name the later one wins and the earlier one is removed from every tile (merged with `--merge-layers`). With a single input, only renames and filters layers |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output (MBTiles for `.mbtiles`, a directory if it ends with `/`) |
| `--exclude-layers <LAYERS>` | Remove these layers (comma-separated; names after `--rename`) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--layers <LAYERS>` | Keep only these layers (comma-separated; names after `--rename`) |
| `--rename <OLD:NEW>` | Rename layers (`OLD:NEW`; comma-separated or repeatable). Layers renamed to the same name are merged into one |
| `--merge-layers` | Merge features of same-named layers into one layer instead of replacing (earlier file's features first) |
| `--include-attrs <ATTRS>` | Keep only these attributes (comma-separated; in every layer) |
| `--exclude-attrs <ATTRS>` | Remove these attributes (comma-separated; in every layer) |
| `--min-zoom <Z>` | Do not write tiles below this zoom |
| `--max-zoom <Z>` | Do not write tiles above this zoom |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as the first file |
| `-h, --help` | Print help |
