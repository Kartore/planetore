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
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`; `s3://` and `gs://` URLs also work) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as the part files |
| `-h, --help` | Print help |
