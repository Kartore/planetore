---
title: "planetore readings"
description: "OSM PBF から名前と人手による読み（name:ja-Hira など）のペアを抽出する（スキーマの `segmenter: {readings: [...]}` に渡す。ローマ字化と改行候補に人手の読みを使う）"
---

OSM PBF から名前と人手による読み（name:ja-Hira など）のペアを抽出する（スキーマの `segmenter: {readings: [...]}` に渡す。ローマ字化と改行候補に人手の読みを使う）

## 使い方

```sh
planetore readings [OPTIONS] <INPUTS>...
```

## 引数

| 引数 | 説明 |
|---|---|
| `<INPUTS>...` | OSM PBF またはスキーマ。スキーマならその OSM PBF を読み、`-o` が無ければスキーマの `segmenter: {readings: [...]}` の最初のファイルに出力する |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力 TSV（name、reading、count） |
| `--source <NAME=PATH>` | スキーマのソースパスを上書きする（build と同じ） |
| `--arg <NAME=VALUE>` | スキーマ引数（`args:`）の値（build と同じ） |
| `--name-tag <NAME_TAGS>` | 名前のタグ（この順に検索。デフォルト name:ja, name） |
| `--reading-tag <READING_TAGS>` | 読みのタグ（この順に検索。デフォルト name:ja-Hira, name:ja-Kana, name:ja_kana） |
| `-h, --help` | ヘルプを表示する |
