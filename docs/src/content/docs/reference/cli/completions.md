---
title: "planetore completions"
description: "Print a shell completion script (e.g. `planetore completions bash > ~/.local/share/bash-completion/completions/planetore`)"
---

Print a shell completion script (e.g. `planetore completions bash > ~/.local/share/bash-completion/completions/planetore`)

## Usage

```sh
planetore completions [OPTIONS] <SHELL>
```

## Arguments

| Argument | Description |
|---|---|
| `<SHELL>` | Shell (bash / zsh / fish / elvish / powershell) [possible values: bash, elvish, fish, powershell, zsh] |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | Print help |
