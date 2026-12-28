---
title: "planetore dict"
description: "Download a dictionary for the schema's `segmenter:` (`build --download` does this for a schema with `segmenter: {download: NAME}`), or list them"
---

Download a dictionary for the schema's `segmenter:` (`build --download` does this for a schema with `segmenter: {download: NAME}`), or list them

## Usage

```sh
planetore dict [OPTIONS] <COMMAND>
```

## Subcommands

| Command | Description |
|---|---|
| [`dict list`](/reference/cli/dict-list/) | List the dictionaries that can be downloaded |
| [`dict download`](/reference/cli/dict-download/) | Download a dictionary, check its SHA-256 and unpack it |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | Print help |
