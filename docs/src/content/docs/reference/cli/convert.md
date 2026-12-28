---
title: "planetore convert"
description: "Convert between PMTiles, MBTiles and `{z}/{x}/{y}.pbf` directories (format from the output extension)"
---

Convert between PMTiles, MBTiles and `{z}/{x}/{y}.pbf` directories (format from the output extension)

## Usage

```sh
planetore convert [OPTIONS] <INPUT> <OUTPUT>
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUT>` | PMTiles or MBTiles (detected from contents), or a `{z}/{x}/{y}.pbf` directory |
| `<OUTPUT>` | Output (MBTiles if the extension is `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`, otherwise PMTiles; `s3://` and `gs://` URLs also work) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as input for PMTiles, otherwise gzip |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tile-type <mvt\|mlt>` | Tile format (`mvt` / `mlt`). Default: same as input. `mlt` converts MVT tiles to MapLibre Tile (`mvt` converts MLT back to MVT) |
| `-h, --help` | Print help |
