---
title: "planetore validate"
description: "Check that output tiles follow the MVT spec (decoding, ring winding, short lines and rings, self-intersections, ...)"
---

Check that output tiles follow the MVT spec (decoding, ring winding, short lines and rings, self-intersections, ...)

## Usage

```sh
planetore validate [OPTIONS] <FILE>
```

## Arguments

| Argument | Description |
|---|---|
| `<FILE>` | PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--zoom <ZOOM>` | Zooms to check (`14`, `10..14` or `10-14`) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--self-intersections` | Also check that polygon ring edges do not intersect (slow) |
| `--json` | Print the result as JSON (exit code is still 1 on errors) |
| `-h, --help` | Print help |
