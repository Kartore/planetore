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
| `--source <NAME=PATH>` | Override source paths (same as build) |
| `--arg <NAME=VALUE>` | Values for schema arguments (`args:`) (same as build) |
| `--json` | Print the result (sources, layers and attribute types, warnings, problems) as JSON (exit code is still 1 on problems) |
| `-h, --help` | Print help |
