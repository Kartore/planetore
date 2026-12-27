---
title: "planetore prune"
description: "スタイルが使わないレイヤーと属性をタイルから取り除く（ジオメトリは変えない）"
---

スタイルが使わないレイヤーと属性をタイルから取り除く（ジオメトリは変えない）

## 使い方

```sh
planetore prune [OPTIONS] --output <OUTPUT> --style <STYLE> <INPUT>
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
| `--style <STYLE>` | 残すものを決めるスタイル（JSON、`https://...` の URL も可）。そのレイヤーが使うソースレイヤーと属性だけを残し、minzoom/maxzoom の外のタイルからレイヤーを除く |
| `--source <NAME>` | このタイルを使うスタイルのベクターソース（繰り返し可。省略時はすべてのベクターソース） |
| `--keep-fields` | 属性を残す（レイヤーとズームによる削除のみ） |
| `--all-zooms` | ズームによる削除を行わない |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`）。デフォルト：入力と同じ |
| `-h, --help` | ヘルプを表示する |
