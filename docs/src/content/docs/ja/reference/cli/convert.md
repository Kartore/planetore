---
title: "planetore convert"
description: "PMTiles、MBTiles、`{z}/{x}/{y}.pbf` ディレクトリ間を変換する（出力の拡張子で形式を判定）"
---

PMTiles、MBTiles、`{z}/{x}/{y}.pbf` ディレクトリ間を変換する（出力の拡張子で形式を判定）

## 使い方

```sh
planetore convert [OPTIONS] <INPUT> <OUTPUT>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUT>` | PMTiles または MBTiles（内容から判定）、または `{z}/{x}/{y}.pbf` ディレクトリ |
| `<OUTPUT>` | 出力（拡張子が `.mbtiles` なら MBTiles、末尾が `/` なら `{z}/{x}/{y}.pbf` ディレクトリ、それ以外は PMTiles。`s3://` と `gs://` の URL も可） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`）。デフォルト：PMTiles なら入力と同じ、それ以外は gzip |
| `--tile-type <mvt\|mlt>` | タイル形式（`mvt` / `mlt`）。デフォルト：入力と同じ。`mlt` は MVT タイルを MapLibre Tile に変換する（`mvt` は MLT を MVT に戻す） |
| `-h, --help` | ヘルプを表示する |
