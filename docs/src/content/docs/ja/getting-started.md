---
title: はじめる
description: Planetore をインストールし、最小構成のサンプルをビルドしてブラウザーで表示します。
---

Planetore は単一の `planetore` バイナリで動作します。このページでは最小構成のサンプル（OpenStreetMap の道路だけを入れた `roads` レイヤー）をビルドし、ブラウザーで表示します。

## インストール

ビルド済みバイナリは [GitHub Releases](https://github.com/Kartore/planetore/releases) にあります。Linux（x86_64 / aarch64、glibc 2.28 以降。Ubuntu 20.04、Debian 10、RHEL 8 など）と macOS（Apple silicon）向けです。各アーカイブには `planetore` バイナリとライセンスファイルが入っています。

ソースからビルドする場合は、[rustup](https://rustup.rs) で Rust をインストールします。ツールチェーンのバージョンは `rust-toolchain.toml` に固定されているので、リポジトリ内で `cargo` を実行すると自動でインストールされます。

```bash
cargo build --release
```

## 最小構成のサンプルをビルドする

Geofabrik の抽出データから最小構成のサンプル（`roads` レイヤー1つ）をビルドします。`--download` を付けると、スキーマに書かれた `url` から不足している入力をダウンロードします。

```bash
planetore build examples/minimal/schema.yaml --download -o roads.pmtiles
```

別の PBF を使う場合は `--source` で指定するか、`--area` で Geofabrik の抽出データを名前で指定します。

```bash
planetore build examples/minimal/schema.yaml -o roads.pmtiles --source osm=monaco-latest.osm.pbf
planetore build examples/minimal/schema.yaml -o roads.pmtiles --area monaco
```

## 結果を表示する

ブラウザー（MapLibre）で結果を表示し、中身を確認します。

```bash
planetore serve roads.pmtiles
planetore inspect roads.pmtiles --layers
```

`planetore serve` はローカルの Web サーバーと MapLibre ビューアーを起動し、タイルファイルが変わると再読み込みします。単体の [examples/minimal/index.html](https://github.com/Kartore/planetore/blob/main/examples/minimal/index.html) ページを開くか、[pmtiles.io](https://pmtiles.io) にファイルをドロップして表示することもできます。

![ズーム6の北海道](../../../../images/minimal-z6.jpg)

## スキーマなしでファイルをタイル化する

スキーマを書かずにファイルをタイル化することもできます。各ファイルが1つのレイヤーになり、すべての属性がそのまま残ります。

```bash
planetore tile parks.geojson stations.fgb -o out.pmtiles --maxzoom 14
```

一時ファイルの置き場所は `--tmp-dir` で指定します。デフォルトはシステムの一時ディレクトリです。

## 次のステップ

- [コマンド](/ja/guides/commands/) — 各コマンドの役割と `build` の主なオプション
- [スキーマガイド](/ja/guides/schema/) — 自分のスキーマを書く
- [サンプル](/ja/guides/examples/) — minimal、OpenMapTiles のスキーマとプラグイン
- [CLIリファレンス](/ja/reference/cli/) — すべてのコマンドとオプション
