---
title: "planetore json-schema"
description: "スキーマ形式の JSON Schema を出力する（エディターの補完と検証用）"
---

スキーマ形式の JSON Schema を出力する（エディターの補完と検証用）

## 使い方

```sh
planetore json-schema [OPTIONS]
```

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力ファイル（省略時は標準出力） |
| `-h, --help` | ヘルプを表示する |
