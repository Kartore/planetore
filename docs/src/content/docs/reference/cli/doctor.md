---
title: "planetore doctor"
description: "Check the runtime environment (CPU, memory / cgroup limits, temp and output directories, free space) for running in a container"
---

Check the runtime environment (CPU, memory / cgroup limits, temp and output directories, free space) for running in a container

## Usage

```sh
planetore doctor [OPTIONS]
```

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--tmp-dir <TMP_DIR>` | Directory for temporary files (default: --tmp-dir / PLANETORE_TMP_DIR / system temp) [env: PLANETORE_TMP_DIR=] [default: system temporary directory] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--output-dir <OUTPUT_DIR>` | Directory where outputs will be written (default: current directory) |
| `--json` | Print the result as JSON |
| `-h, --help` | Print help |
