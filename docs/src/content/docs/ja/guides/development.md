---
title: 開発
description: Planetore のビルド、テスト、開発の進め方。
---

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- CI（[.github/workflows/ci.yml](https://github.com/Kartore/planetore/blob/main/.github/workflows/ci.yml)）は同じチェックに加え、デフォルトフィーチャーなし、`lindera` フィーチャー付き、WASM プラグインのサンプルのビルドも実行します。
- ゴールデンテスト（`crates/cli/tests/golden.rs`）は `tests/fixtures/` のフィクスチャーからタイルをビルドし、`tests/snapshots/` と比較します。意図した変更の後はスナップショットを更新します。

  ```bash
  UPDATE_SNAPSHOTS=1 cargo test -p planetore-cli --test golden
  ```

- フィクスチャーの作り方は [tests/fixtures/README.md](https://github.com/Kartore/planetore/blob/main/tests/fixtures/README.md) にあります。

## ワークスペース構成

```text
crates/
  core/      planetore-core     パイプライン、外部ソート、MVT / MLT / PMTiles / MBTiles、プラグイン trait、マージ
  schema/    planetore-schema   スキーマ YAML → 内部表現、タグインデックス、スキーマプラグイン
  sources/   planetore-sources  OSM PBF / XML（ノードストア、マルチポリゴン）と外部形式
  text/      planetore-text     ラベルテキスト：日本語の単語境界、ローマ字化
  wasm/      planetore-wasm     WASM プラグイン（wasmi）
  patch/     planetore-patch    パッチ（マスク内のフィーチャーを削除・切り取り）
  cloud/     planetore-cloud    S3 / GCS 出力（object_store）
  cli/       planetore-cli      planetore コマンド
examples/
  minimal/              道路レイヤー1つ
  openmaptiles-schema/  スキーマ YAML の OpenMapTiles
  openmaptiles-plugin/  Rust プラグインの OpenMapTiles（planetore-openmaptiles）
  wasm-plugin/          WASM プラグイン（ワークスペース外）
scripts/                フィクスチャー生成、リリースアーカイブ、THIRD-PARTY-LICENSES.txt 生成
  bench/                EC2 での Planetiler との地球全体ベンチマーク
docs/                   この Starlight ドキュメントサイト
```

## ドキュメント

ドキュメントサイトは `docs/` にあり、Astro Starlight でビルドします。ページの編集、CLI・スキーマリファレンスの再生成、Cloudflare Workers へのデプロイは [ドキュメントへの貢献](/ja/contributing/docs/) を参照してください。ルートの README は短い概要で、サイトにはガイド、サンプル、すべてのコマンドとスキーマキーの自動生成リファレンスがあります。

## ライセンスとクレジット

Planetore は [Apache License 2.0](https://github.com/Kartore/planetore/blob/main/LICENSE) でライセンスされています。一部のファイルは独自のライセンスを持つ第三者作品から派生しています。[NOTICE](https://github.com/Kartore/planetore/blob/main/NOTICE) にどのファイルかが書かれ、ライセンス文は [LICENSES/](https://github.com/Kartore/planetore/tree/main/LICENSES/) にあります。バイナリにコンパイルされる Rust クレートのライセンスは `THIRD-PARTY-LICENSES.txt` にまとめ、[scripts/third-party-licenses.sh](https://github.com/Kartore/planetore/blob/main/scripts/third-party-licenses.sh) がバイナリ配布用に生成します。

- 設計は [Planetiler](https://github.com/onthegomap/planetiler)（Apache-2.0）に従っています。線のマージ（LoopLineMerger、FeatureMerge）はそこから移植しました。
- OpenMapTiles のサンプルは [planetiler-openmaptiles](https://github.com/openmaptiles/planetiler-openmaptiles)（BSD 3-Clause）の移植で、[OpenMapTiles](https://github.com/openmaptiles/openmaptiles) スキーマ（CC-BY 4.0）を使っています。
- テストフィクスチャーとスクリーンショットの地図データ：© OpenStreetMap contributors、[ODbL](https://www.openstreetmap.org/copyright)。
- 日本語の単語境界：[sudachi.rs](https://github.com/WorksApplications/sudachi.rs) と [SudachiDict](https://github.com/WorksApplications/SudachiDict)（Apache-2.0、© Works Applications Co., Ltd.）。辞書はリポジトリに含まれず、使う人がダウンロードします。任意の `lindera` フィーチャーは [Lindera](https://github.com/lindera/lindera)（MIT）を使います。
