---
title: "ソース・結合・パッチ"
description: "入力ソース、参照テーブル、リレーション、collect テーブル、パッチ。"
---

入力ソース、参照テーブル、リレーション、collect テーブル、パッチ。 `planetore.schema.json` から生成。例は[スキーマガイド](/ja/guides/schema/)を参照。

<a id="sourcedef"></a>

## ソース (`SourceDef`)

入力ソースの定義。形式ごとの追加オプションは同じオブジェクト内にそのまま記述します（内部的には `options` として扱われます）。

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `files` | [Patterns](/ja/reference/schema/sources/#patterns) または null | — | `path` が zip のとき、中から読むファイル（zip 内のパス。`*` は `/` にも一致。例：`*/UTF-8/*_RailroadSection.geojson`。リストはどれかに一致）。省略時は読める全ファイル |
| `optional` | boolean | `false` | ファイルが無ければ読まずに続ける |
| `path` *(必須)* | string | — | パス。最後の要素の `*` / `?` は一致する全ファイルを読む（外部データのみ） |
| `type` | string または null | `null` | osm / geojson / flatgeobuf / geopackage / shapefile / csv / geoparquet / gml / kml / gpx。省略時は拡張子から推測 |
| `url` | [Patterns](/ja/reference/schema/sources/#patterns) または null | — | ファイルが無いとき、`build --download` がここから `path` に取得する（http / https）。zip の URL で `path` が zip でなければ展開し、同じ名前のファイルを `path` に置く。`path` が `*.shp` のようなパターンなら URL を列挙し、各 zip を `path` のディレクトリに展開する（`ne_10m_lakes.shp` が無ければ `ne_10m_lakes.zip` を取得） |

<a id="rawjoin"></a>

## 結合テーブル (`RawJoin`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `geometry` | boolean | `false` | ジオメトリも読む（`within()` / `near()` / `intersects()`、collect の `each: overlaps`、ルールの `geometry_from` に必要） |
| `key` *(必須)* | string | — | 参照キーとして使う列 |
| `layer` | string または null | `null` | 複数ファイルのソースでは読むファイル（拡張子なしの名前。`$source_layer` と同じ） |
| `source` *(必須)* | string | — | テーブルの読み込み元のソース名（`sources:` で定義した名前） |

<a id="rawpatch"></a>

## パッチ (`RawPatch`)

`patches:` の1エントリ

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `insert` | [Patterns](/ja/reference/schema/sources/#patterns) または null | — | フィーチャーを `name` のソースの通常のフィーチャーとして追加するファイル（最後の要素に `*` / `?` 可。すべてのファイルは同じ形式であること） |
| `layers` | string の配列 または null | `null` | これらのレイヤーのフィーチャーだけを対象にする（省略時は全レイヤー） |
| `mask` *(必須)* | string | — | マスクポリゴンのファイル（GeoJSON / GeoPackage / FlatGeobuf など。最後の要素の `*` / `?` は一致する全ファイルを読む）。点と線は無視される |
| `mode` | [PatchMode](/ja/reference/schema/sources/#patchmode) | — | `clip`（デフォルト）：マスクの外側の部分を残す。`drop`：フィーチャーの一部でもマスクに接したら、全タイル・全ズームからフィーチャー全体を削除する |
| `name` *(必須)* | string | — | パッチの名前。`insert` がある場合、挿入するファイルを読むソースの名前にもなる（レイヤールールやプラグインはこの名前でフィーチャーを扱う） |
| `targets` *(必須)* | string の配列 | — | マスクの下でフィーチャーを削除・切り取るソース |

<a id="patchmode"></a>

## パッチのモード (`PatchMode`)

マスクに接する対象フィーチャーにパッチが行うこと

**型:** `clip` または `drop`

<a id="patterns"></a>

## パターン (`Patterns`)

1つの値またはリストで書くパターン

**型:** string または string の配列

<a id="oneormany"></a>

## 1つまたは複数 (`OneOrMany`)

**型:** string または string の配列

<a id="relations"></a>

## リレーション

OSM リレーションの値をメンバーに渡す（名前 -> 定義）。rel_ 関数で読む。[式ガイド](/ja/guides/expressions/#リレーションと-collect-テーブル)で `rel_*` 関数を参照。

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `members` | `node` / `way` / `relation` または `node` / `way` / `relation` の配列 | — | メンバーの種別（省略時はすべて） |
| `name_tags` | boolean | — | name タグを残す（ルールの names.from_relation で使う） |
| `roles` | string または string の配列 | — | メンバーの role（省略時はすべて。role なしは `""`） |
| `sort_by` | string または string の配列 | — | rel_first / rel_list / rel_get の並び順にする値の名前（昇順、同値は ID 順）。リストなら前の名前が等しいときに次の名前で比べる |
| `values` | オブジェクト | — | 残す値（名前 -> 値）。rel_min('definition', 'value') などで読む。`$id` はリレーションID |
| `when` | 任意 | — | リレーションの条件（ルールの include_when と同じ書き方） |

<a id="collect"></a>

## collect テーブル

読み込み中に集計するテーブル（名前 -> 定義）。defer ルールとレイヤーの filter で agg / side で読む。例は[スキーマガイド](/ja/guides/schema/#collect-と-defer)を参照。

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `by` | 任意 | — | min_by / max_by / representative が比べる値 |
| `each` | `vertices` / `relations` / `overlaps` | — | キーの決め方（省略時は key の式） |
| `join` | string または string の配列 | — | each: overlaps はこのテーブルと比較する（`geometry: true` の結合） |
| `key` | 任意 | — | キーの式（each を省略したとき） |
| `keys_from` | オブジェクト | — | each: vertices はこれらのキーを集める（点フィーチャーの座標など） |
| `match` | オブジェクト | — | each: overlaps は、列が一致する行があればその行だけと比較する |
| `reduce` *(必須)* | `max` / `min` / `sum` / `count` / `first` / `last` / `min_by` / `max_by` / `representative` / `rings` | — | 集計方法 |
| `relation` | string | — | each: relations はこのリレーション定義を使う |
| `source` *(必須)* | string または string の配列 | — | 集計するソース |
| `value` | 任意 | — | 集計する値（null のフィーチャーは飛ばす。省略時は 1） |
| `when` | 任意 | — | 集計するフィーチャーの条件 |
