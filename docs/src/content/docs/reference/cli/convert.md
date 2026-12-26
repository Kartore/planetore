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
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as input for PMTiles, otherwise gzip |
| `--tile-type <mvt\|mlt>` | Tile format (`mvt` / `mlt`). Default: same as input. `mlt` converts MVT tiles to MapLibre Tile (`mvt` converts MLT back to MVT) |
| `-h, --help` | Print help |
