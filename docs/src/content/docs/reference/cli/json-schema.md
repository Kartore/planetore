---
title: "planetore json-schema"
description: "Print the JSON Schema of the schema (for editor completion and validation)"
---

Print the JSON Schema of the schema (for editor completion and validation)

## Usage

```sh
planetore json-schema [OPTIONS]
```

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `-o, --output <OUTPUT>` | Output file (stdout if omitted) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | Print help |
