---
title: コマンド
description: planetore コマンドラインの概要と、自動生成された CLI リファレンスへのリンク。
---

Planetore はサブコマンドを持つ1つのコマンドです。すべてのオプションは `planetore <command> --help` で確認できます。[CLIリファレンス](/ja/reference/cli/) には、コマンドとオプションごとのページが自動生成されています。

## コマンド一覧

| コマンド | 内容 |
|---|---|
| `build` | スキーマからタイルをビルドする |
| `tile` | スキーマなしでベクターファイルを直接タイル化する（tippecanoe に近い） |
| `inspect` | 概要、レイヤー別・ズーム別の統計、サイズが大きいタイルの一覧、属性値、1タイルのフィーチャーを表示する。`https://` の PMTiles URL にも対応（range リクエスト） |
| `serve` | PMTiles / MBTiles をローカルで配信し、MapLibre で表示する。スタイルの有無を問わない。ファイルが変わると再読み込みする |
| `compare` | 2つのタイルセットをレイヤー・ズーム別、または1タイルのフィーチャー単位で比較する |
| `check` | ビルドせずにスキーマを検証し、ソース・レイヤー・属性を一覧する |
| `check-style` | MapLibre スタイルが使うソースレイヤー・属性・値がタイルに存在するか確認する |
| `validate` | タイルが MVT 仕様に従っているか確認する（リングの向き、自己交差など） |
| `merge` | 別々のマシンでビルドした `build --part K/N` のパートファイルを結合する |
| `join` | 複数のタイルセットのレイヤーを1つに統合する（tippecanoe の `tile-join` に近い） |
| `prune` | スタイルが使わないレイヤーと属性をタイルから取り除く |
| `extract` | 指定した範囲とズーム帯のタイルを切り出す |
| `convert` | PMTiles、MBTiles、`{z}/{x}/{y}.pbf` ディレクトリ間を変換する |
| `readings`, `wikidata`, `dict` | 日本語テキスト機能のための読み、Wikidata の名称翻訳、辞書を準備する |
| `json-schema` | スキーマ形式の JSON Schema を出力する（エディターの補完用） |
| `completions` | シェル補完スクリプトを出力する |

## `build` の主なオプション

- `--bounds west,south,east,north` または `--polygon FILE` で出力範囲を制限する
- `--minzoom` / `--maxzoom`、`--only-layers` / `--exclude-layers` でビルド対象を絞る
- `--tile-type mlt` で MVT の代わりに MapLibre Tiles を書き出す
- `--max-tile-size` と `--max-tile-features` で、対象レイヤー（`coalesce_as_needed` / `drop_as_needed`）のフィーチャーを結合・間引きしてタイルを小さく保つ
- `--part K/N` で N 個のパートのうち1つをビルドし、`merge` で結合する
- `--explain w123` で、あるフィーチャーがどのルールでどのレイヤー・ズーム・属性になったか表示する
- `--watch` でスキーマや入力が変わったら再ビルドする（`serve` と一緒に使う）
- `-o s3://bucket/key.pmtiles` や `gs://bucket/key.pmtiles` でオブジェクトストレージに直接出力できる

## 使用例

```bash
# スキーマからビルド（不足している入力はダウンロード）
planetore build examples/minimal/schema.yaml --download -o roads.pmtiles

# 2台のマシンでパートをビルドして結合
planetore build schema.yaml -o part1.pmtiles --part 1/2
planetore build schema.yaml -o part2.pmtiles --part 2/2
planetore merge part1.pmtiles part2.pmtiles -o out.pmtiles

# 1つのタイルを確認
planetore inspect out.pmtiles --tile 14/14552/5961

# MBTiles に変換
planetore convert out.pmtiles out.mbtiles

# ビルドせずにスキーマを検証
planetore check schema.yaml

# エディター補完用の JSON Schema を出力
planetore json-schema -o planetore.schema.json
```

## コマンドリファレンス

- [CLI 概要](/ja/reference/cli/)
- [`build`](/ja/reference/cli/build/)
- [`tile`](/ja/reference/cli/tile/)
- [`inspect`](/ja/reference/cli/inspect/)
- [`serve`](/ja/reference/cli/serve/)
- [`compare`](/ja/reference/cli/compare/)
- [`check`](/ja/reference/cli/check/)
- [`check-style`](/ja/reference/cli/check-style/)
- [`validate`](/ja/reference/cli/validate/)
- [`merge`](/ja/reference/cli/merge/)
- [`join`](/ja/reference/cli/join/)
- [`prune`](/ja/reference/cli/prune/)
- [`extract`](/ja/reference/cli/extract/)
- [`convert`](/ja/reference/cli/convert/)
- [`readings`](/ja/reference/cli/readings/)
- [`wikidata`](/ja/reference/cli/wikidata/)
- [`dict`](/ja/reference/cli/dict/)
- [`json-schema`](/ja/reference/cli/json-schema/)
- [`completions`](/ja/reference/cli/completions/)
