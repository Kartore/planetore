---
title: "planetore validate"
description: "出力タイルが MVT 仕様に従っているか確認する（デコード、リングの向き、短い線やリング、自己交差など）"
---

出力タイルが MVT 仕様に従っているか確認する（デコード、リングの向き、短い線やリング、自己交差など）

## 使い方

```sh
planetore validate [OPTIONS] <FILE>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<FILE>` | PMTiles / MBTiles / `{z}/{x}/{y}.pbf` ディレクトリ |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--zoom <ZOOM>` | 確認するズーム（`14`、`10..14` または `10-14`） |
| `--self-intersections` | ポリゴンのリングの辺が交差していないかも確認する（遅い） |
| `--json` | 結果を JSON で出力する（エラーがあれば終了コードは 1 のまま） |
| `-h, --help` | ヘルプを表示する |
