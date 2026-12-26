---
title: "日本語テキストとローマ字化"
description: "形態素解析、読み、ローマ字化の設定。"
---

形態素解析、読み、ローマ字化の設定。 `planetore.schema.json` から生成。例は[スキーマガイド](/ja/guides/schema/)を参照。

<a id="rawsegmenter"></a>

## セグメンター (`RawSegmenter`)

形態素解析の設定

```yaml
segmenter:
  dictionary: data/sudachi/system.dic   # SudachiDict V1（sudachidict_core wheel 内）
  download: sudachidict-core            # 無ければ build --download が取得
  optional: true                        # 辞書が無ければ分割せずに続ける
  layers: [place, poi]                  # 省略時は全レイヤー
  attributes: [name, "name:ja"]         # 省略時は segment() 式だけ
```

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `attributes` | string の配列 | `[]` | 分割する属性（names や attributes で設定した名前。例：[name, "name:ja"]）。省略時は `segment()` 式だけ |
| `config` | string または null | `null` | 設定ファイル。sudachi：sudachi.json（ユーザー辞書の userDict など。省略時は Sudachi のデフォルト）。プラグインエンジン：プラグインに渡される |
| `dictionary` | string または null | `null` | 辞書（スキーマからの相対パス）。sudachi：SudachiDict V1 の system.dic。lindera：展開した Lindera 辞書リリースのディレクトリ（IPADIC、UniDic など）。プラグインエンジン：プラグインに渡される |
| `download` | string または null | `null` | 辞書が無いとき `build --download` が `dictionary` に取得する辞書（`planetore dict download NAME PATH` でも取得）：sudachidict-core（engine sudachi）、lindera-ipadic、lindera-unidic、lindera-sudachidict、lindera-ipadic-neologd（engine lindera） |
| `engine` | string または null | `null` | 形態素解析：sudachi（デフォルト）、lindera（`lindera` フィーチャー付きビルドの planetore）、または Rust プラグインが提供する名前（`tokenizer` フック） |
| `layers` | string の配列 または null | `null` | `attributes` を分割するレイヤー。省略時は全レイヤー |
| `min_chars` | integer または null | `null` | これより短い断片を作らない（文字数）。デフォルト 2 |
| `optional` | boolean | `false` | 辞書ファイルが無いとき、警告を出して分割せずに続ける |
| `readings` | string の配列 | `[]` | 名前と人手による読みの TSV（`planetore readings` が OSM PBF から作る。1行に `name<TAB>reading[<TAB>count]`、`#` で始まる行は無視）。単語ごとの読みを学習して Sudachi に追加し、名前が完全一致すればその読みを使う。ファイルが無ければ警告 |
| `romanize` | [RawRomanize](/ja/reference/schema/text/#rawromanize) または null | — | 日本語名をローマ字化する（`romanize()` 式と、名前の name:latin / name_int） |

<a id="rawromanize"></a>

## ローマ字化 (`RawRomanize`)

ローマ字化の設定

```yaml
segmenter:
  dictionary: data/sudachi/system.dic
  readings: [data/readings.tsv]
  romanize:
    long_vowels: macron     # macron（Ōdōri）/ double（Oodoori）/ omit（Odori）
    spelling: modern        # modern（kanpai, icchi）/ traditional（Shimbashi, Kutchan）
```

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `from` | string の配列 または null | `null` | ローマ字化する名前タグ（順に検索）。デフォルト [name:ja, name] |
| `layers` | string の配列 または null | `null` | 名前を埋めるレイヤー。デフォルトはセグメンターの `layers` |
| `long_vowels` | string または null | `null` | 長音：macron（デフォルト。ā ū ē ō。2025年内閣告示のローマ字の基本形）/ double（母音の繰り返し：oo、ou。告示でも認められる）/ omit（Tokyo。道路標識で一般的） |
| `names` | boolean または null | `null` | 他のラテン文字名が無いとき、`name:latin`（`name:en` と `int_name` が無ければ `name_int` も）をローマ字で埋める。デフォルト true。false なら `romanize()` 式だけに制限する |
| `reading_tags` | string の配列 または null | `null` | 人手による読みのタグ（順に検索）。デフォルト [name:ja-Hira, name:ja-Kana, name:ja_kana] |
| `spelling` | string または null | `null` | 綴り：modern（デフォルト。告示に従い b/m/p の前の n と ch の前の c：kanpai、icchi）/ traditional（伝統的なヘボン式：Shimbashi、Kutchan。パスポート、道路標識、駅名） |
