---
title: "planetore compare"
description: "Compare two PMTiles per layer and zoom (feature count, line length, polygon area, bytes)"
---

Compare two PMTiles per layer and zoom (feature count, line length, polygon area, bytes)

## Usage

```sh
planetore compare [OPTIONS] <A> <B>
```

## Arguments

| Argument | Description |
|---|---|
| `<A>` | Base of the comparison (left): PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory (with `--tile`, an `https://...` PMTiles URL also works) |
| `<B>` | Target of the comparison (right) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--zoom <ZOOM>` | Only these zooms (`10`, `6..10` or `6-10`) |
| `--all` | Also print rows with equal values |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tiles` | Decode tiles and compare their contents (layers sorted by name, attributes by key), counting tiles that differ |
| `--tile <TILE>` | Compare the features of this tile and print those only on one side (`z/x/y` or `z/lon,lat`) |
| `--layer <LAYER>` | Layers compared with `--tile` (comma-separated) |
| `--by-id` | Pair the differing features of `--tile` by ID, count them per combination of differing attributes (and geometry) and show examples (features only on one side get just a count and examples). For surveying differences between two tools or versions |
| `--examples <EXAMPLES>` | Number of examples per kind of difference for `--by-id` [default: 3] |
| `--json` | Print the layer table (and `--tiles` result) as JSON |
| `-h, --help` | Print help |
