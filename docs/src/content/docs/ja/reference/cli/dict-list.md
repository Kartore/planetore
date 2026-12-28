---
title: "planetore dict list"
description: "ダウンロードできる辞書を一覧する"
---

ダウンロードできる辞書を一覧する

## 使い方

```sh
planetore dict list
```

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | ヘルプを表示する |
