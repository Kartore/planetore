---
title: "planetore merge"
description: "Merge part files made with `build --part` into one PMTiles"
---

Merge part files made with `build --part` into one PMTiles

## Usage

```sh
planetore merge [OPTIONS] --output <OUTPUT> <INPUTS>...
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUTS>...` | Part files |

## Options

| Option | Description |
|---|---|
| `-o, --output <OUTPUT>` | Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`; `s3://` and `gs://` URLs also work) |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as the part files |
| `-h, --help` | Print help |
