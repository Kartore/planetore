---
title: "スキーマリファレンス"
description: "Planetore スキーマのトップレベルのキー、引数、再利用可能な定義、プラグイン。"
---

このリファレンスは `planetore json-schema` が出力する `planetore.schema.json` から生成されています。スキーマ形式のすべてのキーを型・デフォルト値・説明付きで一覧します。文章での説明と例は[スキーマガイド](/ja/guides/schema/)を参照してください。

## トップレベルのキー

| キー | 型 | 説明 |
|---|---|---|
| `$schema` | string または null | この JSON Schema の場所（JSON でのエディター補完用。読み込み時は無視される） |
| `args` | デフォルトと説明のマップ | スキーマ引数（名前 -> デフォルト、または {default, description}）。文字列中の `${args.NAME}` は値に置き換わる。`planetore build --arg NAME=VALUE` で上書きする |
| `attribution` | string | 地図に表示する attribution（HTML） |
| `collect` | [collect 定義のマップ](/ja/reference/schema/sources/#collect) | 読み込み中に集計するテーブル（名前 -> 定義）。defer ルールとレイヤーの filter で agg / side で読む |
| `defs` | 式のマップ | 名前付きの式（名前 -> 式）。式中の `defs.NAME` は `(expr)` に置き換わる。式は互いを参照でき、`args.NAME` も使える |
| `description` | string | タイルセットの説明（PMTiles メタデータ）。 |
| `extends` | [OneOrMany](/ja/reference/schema/sources/#oneormany) または null | ベーススキーマ（このファイルからの相対パス。リストは順にマージする）。同じ `id` の `layers`、同じ `name` の `plugins` / `patches` はその場でベースを置き換え、新しいものは末尾に追加する。`sources`、`joins`、`relations`、`collect`、`args`、`defs` は名前ごとに、`output` はフィールドごとに置き換わる。それ以外のキーはベースの値を置き換える |
| `joins` | [RawJoin](/ja/reference/schema/sources/#rawjoin) のマップ | キーで引くテーブル（名前 -> 定義）。式の join / within / near / intersects、collect の `each: overlaps`、ルールの geometry_from で使う |
| `layers` | [RawLayer](/ja/reference/schema/layers/#rawlayer) の配列 | レイヤーとフィーチャールール。[レイヤーガイド](/ja/guides/schema/#レイヤーとフィーチャールール)を参照。 |
| `maxzoom` | integer | タイルセットの最大ズーム（デフォルト `14`）。 |
| `minzoom` | integer | タイルセットの最小ズーム（デフォルト `0`）。 |
| `name` | string | タイルセット名（PMTiles メタデータ） |
| `output` | [RawOutput](/ja/reference/schema/output/#rawoutput) または null | 出力設定（ファイル、範囲、タイル形式と圧縮、サイズ・フィーチャー数上限、tilestats）。`planetore build` の `-o`、`--bounds`、`--tile-type`、`--tile-compression`、`--max-tile-size`、`--max-tile-features`、`--fail-on-oversize`、`--tilestats` のデフォルト（指定したオプションが優先される） |
| `patches` | [RawPatch](/ja/reference/schema/sources/#rawpatch) の配列 | パッチ：タイル化の後に、マスクポリゴンに接する一部ソースのフィーチャーを削除・切り取り、他のファイルのフィーチャーを追加する（順に適用） |
| `plugins` | [プラグイン設定の配列](/ja/reference/schema/#plugins) | 組み込み Rust プラグインと WASM プラグイン（`wasm:` のあるエントリ） |
| `relations` | [リレーション定義のマップ](/ja/reference/schema/sources/#relations) | OSM リレーションの値をメンバーに渡す（名前 -> 定義）。rel_ 関数で読む |
| `remove_layers` | `string` の配列 | `extends` のベーススキーマから除くレイヤー |
| `segmenter` | [RawSegmenter](/ja/reference/schema/text/#rawsegmenter) または null | ラベルの単語境界に改行の候補（U+200B）を挿入する形態素解析。`segment()` 式と、`layers` / `attributes` で選んだ属性に適用される |
| `sources` | [SourceDef](/ja/reference/schema/sources/#sourcedef) のマップ | 入力（名前 -> 定義） |
| `wikidata` | [RawWikidata](/ja/reference/schema/output/#rawwikidata) または null | Wikidata の名称翻訳ファイル（`planetore wikidata` が作る。スキーマからの相対パス）。OSM の `wikidata` タグの翻訳を使って、タグに無い `name:xx` を埋める。`build --wikidata` が優先される |

## セクション

- [ソース・結合・パッチ](/ja/reference/schema/sources/) — 入力ソース、参照テーブル、リレーション、collect テーブル、パッチ。
- [レイヤーとフィーチャールール](/ja/reference/schema/layers/) — レイヤー、フィーチャールール、属性、並び順、上限、タイル段階の設定。
- [マージと後処理](/ja/reference/schema/postprocessing/) — 線とポリゴンのマージ、クラスタ化、間引き、密度、共有境界。
- [日本語テキストとローマ字化](/ja/reference/schema/text/) — 形態素解析、読み、ローマ字化の設定。
- [出力設定](/ja/reference/schema/output/) — 出力パス、範囲、タイル形式と圧縮、サイズ上限、tilestats。

<a id="plugins"></a>

## プラグイン

組み込み Rust プラグインと WASM プラグイン（`wasm:` のあるエントリ）。組み込み Rust プラグインは `plugins:` に固有の設定を書き、WASM プラグインは `wasm:` で識別します。[プラグインガイド](/ja/guides/plugins/)を参照。

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `config` | 任意 | — | WASM：モジュールの planetore_init に JSON で渡す設定 |
| `exclude_layers` | string の配列 | — | ビルドしないレイヤー |
| `keys` | string の配列 または `true` または string または string の配列 のマップ | — | WASM：これらのタグを持つフィーチャーだけをモジュールに渡す。タグ名のリスト、またはタグ名 -> 値（true は任意の値に一致） |
| `layers` | string または オブジェクト の配列 | — | WASM：モジュールがフィーチャーを出力するレイヤー（名前、または {id, min_zoom, max_zoom, description}） |
| `name` *(必須)* | string | — | プラグイン名（組み込み：openmaptiles） |
| `sources` | string の配列 | — | プラグインが読むソース（この順） |
| `wasm` | string | — | WASM プラグインモジュール（スキーマファイルからの相対パス）。設定すると WASM プラグインになる |
