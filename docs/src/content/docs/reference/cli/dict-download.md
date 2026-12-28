---
title: "planetore dict download"
description: "Download a dictionary, check its SHA-256 and unpack it"
---

Download a dictionary, check its SHA-256 and unpack it

## Usage

```sh
planetore dict download [OPTIONS] <NAME> <PATH>
```

## Arguments

| Argument | Description |
|---|---|
| `<NAME>` | [possible values: sudachidict-core, lindera-ipadic, lindera-unidic, lindera-sudachidict, lindera-ipadic-neologd] |
| `<PATH>` | Where to put it, as the schema's `segmenter: {dictionary: ...}` names it: the system.dic file for Sudachi, the directory for Lindera |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | Print help |
