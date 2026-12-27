---
title: "planetore check-style"
description: "Check that the source-layers, attributes and values a style (MapLibre JSON) uses exist in the output tiles"
---

Check that the source-layers, attributes and values a style (MapLibre JSON) uses exist in the output tiles

## Usage

```sh
planetore check-style [OPTIONS] <STYLE> <TILES>
```

## Arguments

| Argument | Description |
|---|---|
| `<STYLE>` | Style (JSON, may be an `https://...` URL) |
| `<TILES>` | Output tiles (PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory). For an `https://...` PMTiles URL only the metadata is read via range requests (`--values` is unavailable) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--source <NAME>` | Vector source of the style to check (repeatable; all vector sources if omitted) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--values` | Also check that values compared in filters and `match` occur at least once in the tiles (reads the tiles) |
| `--zoom <ZOOM>` | Zooms read by `--values` (`10`, `6..14` or `6-14`) |
| `--json` | Print the result as JSON (exit code is still 1 if something is missing) |
| `-h, --help` | Print help |
