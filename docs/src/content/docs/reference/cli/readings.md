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
| `-o, --output <OUTPUT>` | Output TSV (name, reading, count) |
| `--source <NAME=PATH>` | Override schema source paths (same as build) |
| `--arg <NAME=VALUE>` | Values for schema arguments (`args:`) (same as build) |
| `--name-tag <NAME_TAGS>` | Name tags, searched in this order (default name:ja, name) |
| `--reading-tag <READING_TAGS>` | Reading tags, searched in this order (default name:ja-Hira, name:ja-Kana, name:ja_kana) |
| `-h, --help` | Print help |
