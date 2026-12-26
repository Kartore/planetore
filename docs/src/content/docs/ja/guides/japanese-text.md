---
title: 日本語テキスト
description: 日本語ラベルを単語境界で分割し、OSM から読みを学習し、ローマ字化し、Wikidata から名称を翻訳します。
---

Planetore は日本語ラベル向けの機能を備えています。MapLibre 用の改行候補、OSM の人手による読み、`name:latin` へのローマ字化です。

## セグメンター

`segmenter:` はラベルの単語境界に改行の機会（U+200B）を挿入します。MapLibre はこの位置で折り返します。

```yaml
segmenter:
  dictionary: data/sudachi/system.dic   # SudachiDict V1（sudachidict_core wheel 内）
  download: sudachidict-core            # 無ければ build --download が取得
  optional: true                        # 辞書が無ければ分割せずに続ける
  layers: [place, poi]                  # 省略時は全レイヤー
  attributes: [name, "name:ja"]         # 省略時は segment() 式だけ
```

| フィールド | 意味 |
|---|---|
| `engine` | `sudachi`（デフォルト）、`lindera`（`lindera` フィーチャー付きビルド）、または Rust プラグインが提供する名前 |
| `dictionary` | スキーマからの相対パスの辞書。Sudachi は SudachiDict V1 の `system.dic`、Lindera は展開した Lindera 辞書リリースのディレクトリ |
| `config` | 設定ファイル（Sudachi の `sudachi.json`。`userDict` など。プラグインエンジンにも渡される） |
| `download` | 辞書が無いとき `build --download` が `dictionary` に取得する辞書：`sudachidict-core`、`lindera-ipadic`、`lindera-unidic`、`lindera-sudachidict`、`lindera-ipadic-neologd` |
| `optional` | 辞書ファイルが無いとき、警告を出して分割せずに続ける |
| `min_chars` | この文字数より短い分割片を作らない（デフォルト 2） |
| `layers` | `attributes` を分割するレイヤー（省略時は全レイヤー） |
| `attributes` | 分割の対象にする属性名（`names` や `attributes` で出力される属性）。省略時は `segment()` 式を使った箇所だけ分割する |
| `readings` | 名前と人手による読みの TSV ファイル（後述） |
| `romanize` | ローマ字化の設定（後述） |

辞書はこのリポジトリに含まれていません。`planetore dict download` で取得します。

```bash
planetore dict download sudachidict-core examples/openmaptiles-schema/data/sudachi/system.dic
```

式 `segment(text)` で値を明示的に分割することもできます。

## 読み（readings）

`readings` は OSM の `name:ja-Hira`、`name:ja-Kana`、`name:ja_kana` などにある、名前と人手による読みのペアです。単語ごとに学習して Sudachi に追加し、名前が完全一致する場合はその読みを使います。改行位置とローマ字化に使う読みの両方が改善されます。

```bash
planetore readings examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-schema/data/readings.tsv
```

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
```

TSV は1行に `name<TAB>reading[<TAB>count]`、`#` で始まる行は無視されます。`planetore readings` は OSM PBF かスキーマを受け取ります（スキーマの場合はその OSM PBF を読み、`-o` が無ければスキーマの `segmenter: {readings: [...]}` の最初のファイルに出力します）。検索するタグは `--name-tag` / `--reading-tag` で変えられます。

## ローマ字化

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
  romanize:
    long_vowels: macron     # macron（Ōdōri）/ double（Oodoori）/ omit（Odori）
    spelling: modern        # modern（kanpai, icchi）/ traditional（Shimbashi, Kutchan）
```

| フィールド | 意味 |
|---|---|
| `long_vowels` | `macron`（デフォルト。ā ū ē ō）、`double`（母音の繰り返し：oo、ou）、`omit`（Tokyo） |
| `spelling` | `modern`（デフォルト。b/m/p の前の n と ch の前の c：kanpai、icchi）または `traditional`（伝統的なヘボン式：Shimbashi、Kutchan） |
| `from` | ローマ字化する名前タグ（順に検索）。デフォルト `[name:ja, name]` |
| `reading_tags` | 人手による読みのタグ。デフォルト `[name:ja-Hira, name:ja-Kana, name:ja_kana]` |
| `names` | 他のラテン文字名が無いとき、`name:latin`（`name:en` と `int_name` が無ければ `name_int` も）をローマ字で埋める（デフォルト `true`）。`false` にすると自動設定を行わず、`romanize()` 式でのみローマ字化する |
| `layers` | 名前を埋めるレイヤー。デフォルトはセグメンターの `layers` |

式 `romanize(name[, reading])` で値を明示的にローマ字化することもできます。

## Wikidata の名称翻訳

`planetore wikidata` は OSM の `wikidata` タグに対する名称翻訳を Wikidata から取得し、Planetiler の `wikidata_names.json` 形式で書き出します。

```bash
planetore wikidata examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-plugin/data/wikidata_names.json
planetore build schema.yaml --wikidata examples/openmaptiles-plugin/data/wikidata_names.json
```

スキーマの `wikidata:` でファイルパスを指定し、省略可能にもできます。

```yaml
wikidata: data/wikidata_names.json
# または
wikidata: {path: data/wikidata_names.json, optional: true}
```

翻訳はフィーチャーの `wikidata` タグを使って、足りない `name:xx` 属性を埋めます（`name_en` などは変わりません）。`build --wikidata FILE` が優先されます。`planetore wikidata` はスキーマも入力に取れます（その OSM PBF を読み、`-o` 省略時はスキーマの `wikidata:` ファイルに書き出します）。出力ファイルが既にある場合は、未取得の QID（または `--max-age` より古いエントリ）だけを取得します。式では `wikidata_name('ja')` で翻訳名を直接読めます。
