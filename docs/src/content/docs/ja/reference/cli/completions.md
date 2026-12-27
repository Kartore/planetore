---
title: "planetore completions"
description: "シェル補完スクリプトを出力する（例：`planetore completions bash > ~/.local/share/bash-completion/completions/planetore`）"
---

シェル補完スクリプトを出力する（例：`planetore completions bash > ~/.local/share/bash-completion/completions/planetore`）

## 使い方

```sh
planetore completions <SHELL>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<SHELL>` | シェル（bash / zsh / fish / elvish / powershell） [取りうる値: bash, elvish, fish, powershell, zsh] |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | ヘルプを表示する |
