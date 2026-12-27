---
title: "planetore check"
description: "スキーマを検証し、ソース・レイヤー・属性などを一覧する（タイルは作らない）"
---

スキーマを検証し、ソース・レイヤー・属性などを一覧する（タイルは作らない）

## 使い方

```sh
planetore check [OPTIONS] <SCHEMA>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<SCHEMA>` | スキーマ（build と同じ。`-` は標準入力から読む） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--source <NAME=PATH>` | ソースパスを上書きする（build と同じ） |
| `--arg <NAME=VALUE>` | スキーマ引数（`args:`）の値（build と同じ） |
| `--json` | 結果（ソース、レイヤー、属性の型、警告、問題）を JSON で出力する（問題があれば終了コードは 1 のまま） |
| `-h, --help` | ヘルプを表示する |
