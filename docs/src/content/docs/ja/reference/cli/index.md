---
title: CLI リファレンス
description: "すべての planetore コマンドとオプション（CLI ヘルプから自動生成）。"
---

スキーマに従って OSM PBF と外部データから PMTiles をビルドする

このリファレンスは `planetore --help` と各サブコマンドのヘルプから生成されています。CLI を変更したら `docs/` で `npm run generate` を実行してください。

## 使い方

```sh
planetore [OPTIONS] <COMMAND>
```

## コマンド

| コマンド | 説明 |
|---|---|
| [`build`](/ja/reference/cli/build/) | スキーマに従って PMTiles をビルドする |
| [`tile`](/ja/reference/cli/tile/) | スキーマを書かずにベクターファイル（GeoJSON、TopoJSON、FlatGeobuf、GeoPackage、Shapefile、GeoParquet、KML、GPX、OSM など）を直接タイル化する。すべての属性を残す |
| [`inspect`](/ja/reference/cli/inspect/) | PMTiles ファイルの内容を表示する |
| [`compare`](/ja/reference/cli/compare/) | 2つの PMTiles をレイヤー・ズームごとに比較する（フィーチャー数、線の長さ、ポリゴン面積、バイト数） |
| [`merge`](/ja/reference/cli/merge/) | `build --part` で作ったパートファイルを1つの PMTiles に結合する |
| [`join`](/ja/reference/cli/join/) | 別々に作ったタイルセットの、同じ座標のタイルのレイヤーを並べて結合する（tippecanoe の tile-join と同様）。同じ名前のレイヤーは後のファイルが勝つ |
| [`convert`](/ja/reference/cli/convert/) | PMTiles、MBTiles、`{z}/{x}/{y}.pbf` ディレクトリ間を変換する（出力の拡張子で形式を判定） |
| [`check`](/ja/reference/cli/check/) | スキーマを検証し、ソース・レイヤー・属性などを一覧する（タイルは作らない） |
| [`check-style`](/ja/reference/cli/check-style/) | スタイル（MapLibre JSON）が使うソースレイヤー・属性・値が出力タイルに存在するか確認する |
| [`validate`](/ja/reference/cli/validate/) | 出力タイルが MVT 仕様に従っているか確認する（デコード、リングの向き、短い線やリング、自己交差など） |
| [`prune`](/ja/reference/cli/prune/) | スタイルが使わないレイヤーと属性をタイルから取り除く（ジオメトリは変えない） |
| [`extract`](/ja/reference/cli/extract/) | 範囲（矩形またはポリゴン）とズームでタイルセットの一部を切り出す（タイルの中身は変えない） |
| [`json-schema`](/ja/reference/cli/json-schema/) | スキーマ形式の JSON Schema を出力する（エディターの補完と検証用） |
| [`readings`](/ja/reference/cli/readings/) | OSM PBF から名前と人手による読み（name:ja-Hira など）のペアを抽出する（スキーマの `segmenter: {readings: [...]}` に渡す。ローマ字化と改行候補に人手の読みを使う） |
| [`wikidata`](/ja/reference/cli/wikidata/) | OSM の `wikidata` タグに対する名称翻訳を Wikidata から取得し、`build --wikidata` が読むファイルを書き出す（Planetiler の `wikidata_names.json` と同じ形式） |
| [`dict`](/ja/reference/cli/dict/) | スキーマの `segmenter:` 用の辞書をダウンロードする（`segmenter: {download: NAME}` のスキーマでは `build --download` が行う）、または一覧する |
| [`serve`](/ja/reference/cli/serve/) | ローカルの HTTP サーバーから PMTiles / MBTiles を配信し、ブラウザー（MapLibre）で表示する |
| [`completions`](/ja/reference/cli/completions/) | シェル補完スクリプトを出力する（例：`planetore completions bash > ~/.local/share/bash-completion/completions/planetore`） |
| [`doctor`](/ja/reference/cli/doctor/) | コンテナ実行向けに実行環境（CPU、メモリ / cgroup 制限、一時・出力ディレクトリ、空き容量）を確認する |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | ヘルプを表示する |
| `-V, --version` | バージョンを表示する |

同じ情報はターミナルで `planetore <command> --help` でも確認できます。サイドバーの生成ページも参照してください。
