---
title: "planetore compare"
description: "2つの PMTiles をレイヤー・ズームごとに比較する（フィーチャー数、線の長さ、ポリゴン面積、バイト数）"
---

2つの PMTiles をレイヤー・ズームごとに比較する（フィーチャー数、線の長さ、ポリゴン面積、バイト数）

## 使い方

```sh
planetore compare [OPTIONS] <A> <B>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<A>` | 比較元（左）：PMTiles、MBTiles、または `{z}/{x}/{y}.pbf` ディレクトリ（`--tile` では `https://...` の PMTiles URL も可） |
| `<B>` | 比較先（右） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--zoom <ZOOM>` | 指定したズームだけを比較する（`10`、`6..10` または `6-10`） |
| `--all` | 値が等しい行も出力する |
| `--tiles` | タイルをデコードして内容を比較し（レイヤーは名前順、属性はキー順）、異なるタイルを数える |
| `--tile <TILE>` | このタイルのフィーチャーを比較し、片方にしかないものを出力する（`z/x/y` または `z/lon,lat`） |
| `--layer <LAYER>` | `--tile` で比較するレイヤー（カンマ区切り） |
| `--by-id` | `--tile` の異なるフィーチャーを ID で対応付け、異なる属性（とジオメトリ）の組み合わせごとに数え、例を表示する（片方にしかないフィーチャーは数と例だけ）。2つのツールやバージョン間の違いを調べる用途向け |
| `--examples <EXAMPLES>` | `--by-id` で種類ごとに示す差分の例の数 [default: 3] |
| `--json` | レイヤーの表（と `--tiles` の結果）を JSON で出力する |
| `-h, --help` | ヘルプを表示する |
