---
title: "planetore merge"
description: "`build --part` で作ったパートファイルを1つの PMTiles に結合する"
---

`build --part` で作ったパートファイルを1つの PMTiles に結合する

## 使い方

```sh
planetore merge [OPTIONS] --output <OUTPUT> <INPUTS>...
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUTS>...` | パートファイル |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力 PMTiles（拡張子が `.mbtiles` なら MBTiles、末尾が `/` なら `{z}/{x}/{y}.pbf` ディレクトリ。`s3://` と `gs://` の URL も可） |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`）。デフォルト：パートファイルと同じ |
| `-h, --help` | ヘルプを表示する |
