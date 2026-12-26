---
title: パフォーマンス
description: 地球全体のビルドを Planetiler と比較した結果。
---

OpenMapTiles のレイヤーで地球全体をビルドすると、Planetore は Planetiler の約4.6倍速く、CPU時間は約5分の1でした。

| | Planetore 0.1.2 | Planetiler 0.11.2 |
|---|---|---|
| 時間 | **5m57s** | 27m11s – 28m08s |
| CPU時間 | 5h16m – 5h17m | 25h04m – 25h44m |
| ピークメモリ（RSS） | 417 – 418 GiB | 330 – 364 GiB |
| ディスク読み込み | 97 GB | 363 – 421 GB |
| ディスク書き込み | 165 – 166 GB | 670 – 675 GB |
| 出力（PMTiles、z0–14） | 85.4 GB | 85.2 GB |
| 実行回数 | 2 | 4 |

2026年12月に AWS r8gd.16xlarge（Graviton4、64 vCPU、メモリ512 GiB、ローカルNVMe SSD 2台をRAID 0）で、`planet-261214.osm.pbf`（96 GB）を使って計測しました。

- **設定**: Planetore は [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) をデフォルトオプションで実行し、Planetiler は OpenMapTiles プロファイルを [planet guide](https://github.com/onthegomap/planetiler/blob/v0.11.2/PLANET.md) のインメモリ設定（`--storage=ram --nodemap-type=array`）、ヒープをメモリの半分（`-Xmx247g`）で実行しました。どちらも z13 で建物をマージし（デフォルト）、Wikidata 名は使っていません。時間にダウンロードは含まれず、各実行前にページキャッシュを破棄しました。
- **メモリ**: Planetore は空きがある限りソート済みデータをメモリに保持するため、この規模のマシンではメモリを多く使います。`--sort-memory` で制限できます。小さいマシンでは比較していません。
- **出力**: タイルセットは完全に同一ではありませんが、サイズとタイル数（2億7630万と2億7640万）は近いです。[Planetiler との違い](/ja/guides/examples/#planetiler-との違い)を参照してください。
- **チューニング**: タイルを先読みして書き込む `--encode-memory 4G` を付けると 5m25s でした（1回の実行）。

同じ比較を EC2 で行うスクリプトは [scripts/bench](https://github.com/Kartore/planetore/tree/main/scripts/bench) にあります。

## 便利なビルドオプション

| オプション | 効果 |
|---|---|
| `--tmp-dir DIR` | 一時ファイルのディレクトリ（高速なローカルディスクを推奨） |
| `--sort-chunk-size SIZE` | 外部ソートのチャンク1つのサイズ。メモリにはこの約2倍が載ります |
| `--sort-memory SIZE` | ソート済みチャンクを一時ファイルではなくメモリに保持する量 |
| `--encode-memory SIZE` | 書き込み前に先読みするタイルバッチのレコード量（デフォルト：スレッドあたり 16 MiB、最低 256 MiB） |
| `--threads N` | スレッド数（デフォルトは CPU 数） |
| `--node-store MODE` | ノード座標の保存方法（`auto` / `packed` / `sorted` / `sparse`） |
| `--part K/N` + `merge` | 別々のマシンでパートをビルドし、後で結合する |
| `--progress-interval SECS` | 進捗ログの間隔。`0` で無効 |
| `--stats-json FILE` | 最終統計を JSON としても書き出す |

すべてのオプションは [build コマンドのリファレンス](/ja/reference/cli/build/) にあります。
