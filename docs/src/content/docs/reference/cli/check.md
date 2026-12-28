---
title: "planetore check"
description: "Validate a schema and list its sources, layers, attributes etc. (builds no tiles)"
---

Validate a schema and list its sources, layers, attributes etc. (builds no tiles)

## Usage

```sh
planetore check [OPTIONS] <SCHEMA>
```

## Arguments

| Argument | Description |
|---|---|
| `<SCHEMA>` | Schema (same as build; `-` reads stdin) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--source <NAME=PATH>` | Override source paths (same as build) |
| `--arg <NAME=VALUE>` | Values for schema arguments (`args:`) (same as build) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--json` | Print the result (sources, layers and attribute types, warnings, problems) as JSON (exit code is still 1 on problems) |
| `-h, --help` | Print help |
