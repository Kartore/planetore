---
title: "planetore readings"
description: "Extract pairs of names and human-entered readings (name:ja-Hira etc.) from an OSM PBF (passed to the schema's `segmenter: {readings: [...]}`, romanization and line-break candidates use the human readings)"
---

Extract pairs of names and human-entered readings (name:ja-Hira etc.) from an OSM PBF (passed to the schema's `segmenter: {readings: [...]}`, romanization and line-break candidates use the human readings)

## Usage

```sh
planetore readings [OPTIONS] <INPUTS>...
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUTS>...` | OSM PBF or schema. For a schema, its OSM PBF is read, and without `-o` the output goes to the first file of the schema's `segmenter: {readings: [...]}` |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output TSV (name, reading, count) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--source <NAME=PATH>` | Override schema source paths (same as build) |
| `--arg <NAME=VALUE>` | Values for schema arguments (`args:`) (same as build) |
| `--name-tag <NAME_TAGS>` | Name tags, searched in this order (default name:ja, name) |
| `--reading-tag <READING_TAGS>` | Reading tags, searched in this order (default name:ja-Hira, name:ja-Kana, name:ja_kana) |
| `-h, --help` | Print help |
