---
title: "planetore inspect"
description: "PMTiles ファイルの内容を表示する"
---

PMTiles ファイルの内容を表示する

## 使い方

```sh
planetore inspect [OPTIONS] <FILE>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<FILE>` | PMTiles、MBTiles、または `{z}/{x}/{y}.pbf` ディレクトリ。`https://...` の PMTiles URL では必要な範囲だけを読む（概要と `--tile`） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--tile <TILE>` | このタイルのフィーチャーを JSON で表示する（`z/x/y`、またはその点を含むタイルを `14/139.767,35.681` のように `z/lon,lat` で指定） |
| `--geojson` | `--tile` のフィーチャーをタイル座標ではなく経緯度の GeoJSON（FeatureCollection）で出力する（QGIS などに重ねる用）。`--tile` が無ければ `--zoom`（デフォルトは最大ズーム）の全タイルのフィーチャーを GeoJSONSeq で出力する（属性 `_tile` に `z/x/y`。バッファーは隣接タイルと重なる） |
| `--layer <LAYER>` | `--tile` / `--attributes` で表示するレイヤー（カンマ区切り） |
| `--attributes` | レイヤーの属性ごとに、型・フィーチャー数・異なる値の数・数値の範囲・頻出値を表示する（スタイル作成用）。ズームは `--zoom`（デフォルトは最大ズーム） |
| `--layers` | レイヤー・ズームごとに、タイル数・フィーチャー数・頂点数・線の長さ・ポリゴン面積（px）・バイト数を表示する |
| `--largest <N>` | 圧縮後のサイズが大きい N 個のタイルをレイヤー別バイト数付きで一覧する |
| `--zoom <ZOOM>` | `--tile` なしの `--layers` / `--largest` / `--attributes` / `--geojson` のズーム（`10`、`6..10` または `6-10`） |
| `--json` | 概要、`--layers`、`--largest`、`--attributes` を JSON で出力する（スクリプト用。`--attributes` の頻出値は最大20個） |
| `-h, --help` | ヘルプを表示する |
