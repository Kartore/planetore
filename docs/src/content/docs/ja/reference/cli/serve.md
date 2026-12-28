---
title: "planetore serve"
description: "ローカルの HTTP サーバーから PMTiles / MBTiles を配信し、ブラウザー（MapLibre）で表示する"
---

ローカルの HTTP サーバーから PMTiles / MBTiles を配信し、ブラウザー（MapLibre）で表示する

## 使い方

```sh
planetore serve [OPTIONS] <FILE>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<FILE>` | PMTiles、MBTiles、または `{z}/{x}/{y}.pbf` ディレクトリ（再ビルド後は次のリクエストで開き直す）。`https://...` の PMTiles URL はタイルごとの range リクエストで配信する |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--port <PORT>` | 待ち受けるポート（0 で空きポートを選ぶ） [default: 8080] |
| `--bind <BIND>` | 待ち受けるアドレス [default: 127.0.0.1] |
| `--style <STYLE>` | 使うスタイル（JSON、`https://...` の URL も可）。ベクターソースはこのサーバーを向くようにする。省略時はレイヤーごとに色を分けたスタイルを生成する |
| `--style-source <STYLE_SOURCE>` | `--style` のうちこのサーバーを向けるベクターソース（カンマ区切り。省略時はすべて） |
| `--compare <FILE>` | 比較用に並べて表示する別のタイルセット（移動が同期され、クリックで両方の属性を表示）。配信中の PMTiles URL も使える（再ビルドとの比較用） |
| `-h, --help` | ヘルプを表示する |
