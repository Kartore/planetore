---
title: "planetore join"
description: "別々に作ったタイルセットの、同じ座標のタイルのレイヤーを並べて統合する（tippecanoe の tile-join と同様）。同じ名前のレイヤーは後のファイルが優先される"
---

別々に作ったタイルセットの、同じ座標のタイルのレイヤーを並べて統合する（tippecanoe の tile-join と同様）。同じ名前のレイヤーは後のファイルが優先される

## 使い方

```sh
planetore join [OPTIONS] --output <OUTPUT> <INPUTS>...
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUTS>...` | 結合するタイルセット（PMTiles / MBTiles / `{z}/{x}/{y}.pbf` ディレクトリ）。同じ名前のレイヤーは後のファイルが優先され、前のファイルのレイヤーは全タイルから除かれる（`--merge-layers` で結合）。入力が1つならレイヤーの名前変更とフィルターだけを行う |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力（`.mbtiles` なら MBTiles、`/` で終わればディレクトリ） |
| `--exclude-layers <LAYERS>` | これらのレイヤーを除く（カンマ区切り。`--rename` 後の名前） |
| `--layers <LAYERS>` | これらのレイヤーだけを残す（カンマ区切り。`--rename` 後の名前） |
| `--rename <OLD:NEW>` | レイヤー名を変更する（`OLD:NEW`。カンマ区切りまたは繰り返し可）。同じ名前に変更したレイヤーは1つに結合される |
| `--merge-layers` | 同じ名前のレイヤーのフィーチャーを置き換えずに1つのレイヤーへ結合する（前のファイルのフィーチャーが先） |
| `--include-attrs <ATTRS>` | これらの属性だけを残す（カンマ区切り。全レイヤーが対象） |
| `--exclude-attrs <ATTRS>` | これらの属性を除く（カンマ区切り。全レイヤーが対象） |
| `--min-zoom <Z>` | このズームより下のタイルを書き出さない |
| `--max-zoom <Z>` | このズームより上のタイルを書き出さない |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`）。デフォルト：最初のファイルと同じ |
| `-h, --help` | ヘルプを表示する |
