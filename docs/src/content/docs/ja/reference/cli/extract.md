---
title: "planetore extract"
description: "範囲（矩形またはポリゴン）とズームでタイルセットの一部を切り出す（タイルの中身は変えない）"
---

範囲（矩形またはポリゴン）とズームでタイルセットの一部を切り出す（タイルの中身は変えない）

## 使い方

```sh
planetore extract [OPTIONS] --output <OUTPUT> <INPUT>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUT>` | 入力タイル（PMTiles / MBTiles / `{z}/{x}/{y}.pbf` ディレクトリ） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力（`.mbtiles` なら MBTiles、`/` で終わればディレクトリ） |
| `--bounds <BOUNDS>` | 経緯度の範囲 `west,south,east,north`。これに接するタイルを残す（`--bbox` も可） [alias: --bbox] |
| `--polygon <POLYGON>` | このポリゴンに接するタイルだけを残す（Osmosis の `.poly`、GeoJSON ポリゴンなど） |
| `--zoom <ZOOM>` | 残すズーム（`10`、`0..12` または `0-12`） |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`）。デフォルト：入力と同じ |
| `-h, --help` | ヘルプを表示する |
