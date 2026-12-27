---
title: "planetore check-style"
description: "スタイル（MapLibre JSON）が使うソースレイヤー・属性・値が出力タイルに存在するか確認する"
---

スタイル（MapLibre JSON）が使うソースレイヤー・属性・値が出力タイルに存在するか確認する

## 使い方

```sh
planetore check-style [OPTIONS] <STYLE> <TILES>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<STYLE>` | スタイル（JSON、`https://...` の URL も可） |
| `<TILES>` | 出力タイル（PMTiles、MBTiles、`{z}/{x}/{y}.pbf` ディレクトリ）。`https://...` の PMTiles URL ではメタデータだけを range リクエストで読む（`--values` は使えない） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--source <NAME>` | 確認するスタイルのベクターソース（繰り返し可。省略時はすべてのベクターソース） |
| `--values` | フィルターや `match` で比較される値がタイルに1回以上現れるかも確認する（タイルを読む） |
| `--zoom <ZOOM>` | `--values` が読むズーム（`10`、`6..14` または `6-14`） |
| `--json` | 結果を JSON で出力する（不足があれば終了コードは 1 のまま） |
| `-h, --help` | ヘルプを表示する |
