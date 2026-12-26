---
title: スキーマガイド
description: Planetore のスキーマを YAML で書く方法 — ソース、レイヤー、フィーチャールール、条件、属性、結合、リレーション、パッチ、後処理。
---

スキーマには、入力ソースとそこから作るレイヤーを書きます。YAML、JSON、JSONC、JSON5 で書けます。`planetore json-schema` はエディターでの補完・検証用にスキーマ形式の JSON Schema を出力します（リポジトリにも `planetore.schema.json` としてあります）。`planetore check` でビルドせずにスキーマを検証できます。

キー・型・デフォルト値・説明の一覧は [スキーマリファレンス](/ja/reference/schema/) にあります。

## 全体の例

```yaml
name: planetore minimal
attribution: '&copy; OpenStreetMap contributors'
minzoom: 0
maxzoom: 14
sources:
  osm:
    type: osm                            # 省略可。拡張子から推測される
    path: data/hokkaido-latest.osm.pbf   # スキーマファイルからの相対パス
    url: https://download.geofabrik.de/asia/japan/hokkaido-latest.osm.pbf  # --download で使う
layers:
  - id: roads
    features:
      - source: osm
        geometry: line                   # point / line / polygon / label_point / centroid / innermost_point / ...
        include_when: {highway: [motorway, trunk, primary]}
        exclude_when: {area: "yes"}
        min_zoom:
          match:
            - {when: {highway: motorway}, value: 5}
          default: 8
        attributes:
          class: {tag: highway}
          name: {coalesce: [{tag: "name:en"}, {tag: name}], min_zoom: 12}
          oneway: {tag: oneway, type: boolean}
```

## トップレベルのキー

| キー | 役割 |
|---|---|
| `name`, `description`, `attribution` | タイルセットのメタデータ。`attribution` は地図に表示する HTML。 |
| `minzoom`, `maxzoom` | タイルセットのズーム範囲。 |
| `sources` | 名前付きの入力ソース。[ソース](#ソース)を参照。 |
| `layers` | レイヤーとフィーチャールール。[レイヤーとフィーチャールール](#レイヤーとフィーチャールール)を参照。 |
| `joins` | `join()` / `within()` / `near()` / `intersects()` で引くキー付きテーブル。[結合](#結合)を参照。 |
| `relations` | メンバーに渡す OSM リレーションの値。[リレーション](#リレーション)を参照。 |
| `collect` | 読み込み中に集計するテーブル。[collect と defer](#collect-と-defer)を参照。 |
| `defs` | 名前付きの式。`${...}` 式の中で展開される。 |
| `args` | デフォルト値付きのスキーマ引数。`build --arg NAME=VALUE` で上書きする。 |
| `extends`, `remove_layers` | 別のスキーマを土台にする。[再利用](#再利用-args-defs-extends)を参照。 |
| `output` | 出力パス、範囲、タイル形式・圧縮、サイズ上限。[出力設定](/ja/reference/schema/output/)を参照。 |
| `plugins` | 組み込み Rust プラグインと WASM プラグイン。[プラグイン](/ja/guides/plugins/)を参照。 |
| `patches` | マスク範囲内のフィーチャーを削除・切り取り、置き換えを挿入する。[パッチ](#パッチ)を参照。 |
| `segmenter`, `wikidata` | 日本語テキスト処理と Wikidata の名称翻訳。[日本語テキスト](/ja/guides/japanese-text/)を参照。 |

## ソース

各ソースには名前、`path`（スキーマファイルからの相対パス）、必要なら `type` を書きます。`type` を省略すると拡張子から推測されます。

対応形式：OSM PBF と OSM XML、GeoJSON（改行区切りも可）と TopoJSON、FlatGeobuf、GeoPackage、Shapefile、CSV、GeoParquet、GML、KML/KMZ、GPX。Zip アーカイブも直接読めます。

```yaml
sources:
  osm: {type: osm, path: data/hokkaido-latest.osm.pbf, url: https://download.geofabrik.de/asia/japan/hokkaido-latest.osm.pbf}
  areas: {path: data/areas.geojson}
  stats: {path: data/stats.csv}
  points: {path: data/points.csv, delimiter: ";", lon: lon, lat: lat}
  natural_earth: {path: "data/natural_earth/*.shp", optional: true}
```

共通フィールド：

| フィールド | 意味 |
|---|---|
| `type` | `osm` / `geojson` / `flatgeobuf` / `geopackage` / `shapefile` / `csv` / `geoparquet` / `gml` / `kml` / `gpx`。省略時は拡張子から推測。 |
| `path` | ファイルパス。最後の要素に `*` / `?` があると、一致する全ファイルを読む（外部データのみ）。 |
| `url` | ファイルが無いとき、`build --download` がここから `path` にダウンロードする。URL が zip で `path` が zip 以外のファイルなら展開し、同じファイル名のものを取り出して `path` に配置する。`path` が `*.shp` のようなパターンなら URL を列挙し、各 zip を `path` のディレクトリに展開する。 |
| `optional` | ファイルが無くてもエラーにせず、読まずに続ける。 |
| `files` | `path` が zip のとき、中から読むファイル（zip 内のパス。`*` は `/` にも一致）。省略時は対応形式の全ファイルを読む。 |

外部ソースには形式ごとのオプションもあります。

| オプション | 対象形式 | 意味 |
|---|---|---|
| `layer` | GeoPackage, TopoJSON (GeoJSON) | テーブル / オブジェクト名 |
| `crs` | すべて | 入力 CRS（ファイルに CRS が無いときに使い、宣言されている場合も上書きする） |
| `lon`, `lat` | CSV, GeoJSON, GeoParquet | 点にする列 |
| `geometry` | CSV | WKT / EWKT または16進 WKB / EWKB の列 |
| `delimiter` | CSV | 1文字の ASCII 区切り文字 |
| `id` | すべて | フィーチャーIDに使う整数列 |
| `encoding` | Shapefile, CSV, GML, KML | 属性の文字コード |
| `codelists` | GML | `label`（デフォルト）、`code`、`both` |
| `read_bounds` | すべて | `tiles`（デフォルト：出力範囲に接する端のタイルまで読む）または `strict`（出力範囲の bbox と交差するフィーチャーだけを読む） |

OSM ソース（`type: osm`）では次のオプションが使えます。

| オプション | 意味 |
|---|---|
| `node_store` | ノード座標の保存方法：`auto`（デフォルト）、`packed`、`sorted`、`sparse` |
| `multipolygons` | OSM マルチポリゴンリレーションを組み立てる（デフォルト `true`） |

複数ファイルのソース（Shapefile、`*.shp` パターン）では、`$source_layer` は拡張子を除いたファイル名です。[Source (`SourceDef`)](/ja/reference/schema/sources/#sourcedef) を参照してください。

## レイヤーとフィーチャールール

レイヤーは `id` と `features` ルールのリストを持ちます。各ルールは、1つ以上のソースの一致するフィーチャーをそのレイヤーのフィーチャーに変換します。

```yaml
layers:
  - id: roads
    description: Roads
    features:
      - source: [osm, areas]
        geometry: line
        include_when: {highway: [primary, secondary]}
        exclude_when: {area: "yes"}
        min_zoom: 8
        max_zoom: 14
        sort_key: {tag: rank, type: integer}
        attributes:
          class: {tag: highway}
          name: {tag: name, min_zoom: 12}
```

### ジオメトリ

`geometry` で出力ジオメトリを選びます。

| 値 | 出力 |
|---|---|
| `point`, `line`, `polygon` | 入力のそのジオメトリ |
| `label_point` | ポリゴン内・線上のラベル向けの点 |
| `centroid` | ジオメトリの重心 |
| `centroid_if_convex` | 凸ポリゴンなら重心、そうでなければ `label_point` |
| `innermost_point` | ポリゴン内部で辺から最も遠い点（polylabel。ポリゴン以外は `label_point`） |

`geometry_from: {join: table, on: key, else: label_point}` と書くと、`geometry: true` の結合テーブルからジオメトリを引きます（`else` は `label_point` または `skip`、デフォルト `skip`）。

### 条件

`include_when` と `exclude_when` はルールが扱うフィーチャーを決めます。条件は次のように書けます。

- タグ → 期待値のマップ：すべてのキーが一致（AND）
- 条件のリスト：どれかが一致（OR）
- タグの値に `true` / `false` を指定：そのタグが存在する / 存在しない
- `any_of`、`all_of`、`not`
- `${...}` 式（[式ガイド](/ja/guides/expressions/)を参照）

```yaml
include_when:
  highway: [motorway, trunk, primary]   # タグ値がこのいずれか
  not: {area: "yes"}                    # 入れ子の条件
exclude_when:
  - {highway: construction}             # いずれかに一致したら除外
  - "${num(layer) < 0}"
```

### ズーム・描画順・簡略化

`min_zoom`、`max_zoom`、`sort_key` は数値、式、`match` を受け付けます。

```yaml
min_zoom:
  match:
    - {when: {highway: motorway}, value: 5}
    - {when: {highway: primary}, value: 7}
  default: 10
```

その他のルールのフィールド：

| フィールド | 意味 |
|---|---|
| `id` | タイルのフィーチャーID（非負整数。式や `{tag: ..., type: integer}` も可）。デフォルトはソースID × 10 + 種別。 |
| `buffer` | タイル外側のバッファー（ピクセル。ズームテーブル可）。 |
| `min_pixel_size` | 指定したピクセル数より小さい線 / ポリゴンを捨てる（ズームテーブル・式可）。 |
| `keep_small` | `min_pixel_size` 未満の小さい線・ポリゴンを捨てる代わりに、長さや面積に比例した確率で残し、小さい線分・正方形として描く。 |
| `simplify_tolerance`, `simplify_at_max_zoom`, `simplify_outward_only` | 簡略化の設定。 |
| `bbox` | フィーチャーを `[west, south, east, north]` に切り取る。 |
| `num_points_attr` | 簡略化後の頂点数をこの属性に保存する。 |
| `names` | `name:xx` 属性を生成する（`openmaptiles` プリセット、または `{languages, min_zoom, name, from_relation, transliterate}`）。 |
| `all_attributes` | ソースの全属性を出力する（`true` または `{include, exclude, types}`）。 |
| `defer` | 全ソースを読み終えてから評価する（collect テーブルを使うルール用）。 |
| `for_each_relation` | フィーチャーが属するこの定義のリレーションごとに1フィーチャーを出力する。 |

すべてのフィールドは [Feature rule (`RawRule`)](/ja/reference/schema/layers/#rawrule) にあります。

### 属性と値

`attributes` は「属性名 → 値」のマッピングで書きます。値には定数、`{tag: key}`、`coalesce`、`match`、`join`、`{value: ..., min_zoom: ...}`、`${...}` 式が書け、`type`（`string` / `integer` (`int`) / `number` (`double`) / `boolean` (`bool`)）と `min_zoom` を付けられます。

```yaml
attributes:
  class: {tag: highway}
  name:
    coalesce: [{tag: "name:en"}, {tag: name}]
    min_zoom: 12
  oneway: {tag: oneway, type: boolean}
  brunnel:
    match:
      - when: {bridge: true, not: {bridge: "no"}}
        value: bridge
      - when: {tunnel: true, not: {tunnel: "no"}}
        value: tunnel
  population: {join: stats, on: code, field: population, type: integer}
  label: "${coalesce(name, ref)}"
```

- **定数** は文字列・数値・真偽値などの単一の値でそのまま書きます。
- **`{tag: key}`** はタグ / 属性を読みます。`type` で変換します。
- **`coalesce`** は最初の空でない値を返します。
- **`match`** は `when` 条件を順に評価し、一致した `value` か `default` を返します。
- **`join`** は結合テーブルの列を引きます（`on` はタグまたは式、`field` は列名）。
- **`${...}`** は式を評価します。[式ガイド](/ja/guides/expressions/)を参照。
- **`all_attributes: true`** はソースの全属性を残します。`{include: [...], exclude: [...]}` で名前を絞り（`*` / `?` ワイルドカード）、`types` で属性の型を指定できます。

## 結合

結合（join）はソースをキーで引けるテーブルとして読み込みます。属性の `{join: ...}`、式の `join()` / `within()` / `near()` / `intersects()`、ルールの `geometry_from` で使えます。

```yaml
joins:
  stats: {source: stats, key: code}
  countries: {source: natural_earth, layer: ne_10m_admin_0_countries, key: NAME, geometry: true}

layers:
  - id: city
    features:
      - source: cities
        geometry: point
        attributes:
          population: {join: stats, on: {tag: code}, field: population, type: integer}
          country: "${within('countries', 'ISO_A2')}"
```

| フィールド | 意味 |
|---|---|
| `source` | ソース名 |
| `key` | インデックスにする列 |
| `geometry` | ジオメトリも読む（`within()` / `near()` / `intersects()` / `geometry_from` に必要） |
| `layer` | 複数ファイルのソースでは読むファイル（拡張子なしの名前） |

## リレーション

`relations` は OSM リレーションの値を集めてメンバーに渡します。`rel_count`、`rel_min`、`rel_max`、`rel_first`、`rel_any`、`rel_list`、`rel_get` で読みます。

```yaml
relations:
  route:
    when: {type: route, route: bus}
    members: [way]
    roles: [""]
    values:
      ref: {tag: ref}
      name: {tag: name}
      network: {tag: network}
    sort_by: network

layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: "${rel_count('route') > 0}"
        attributes:
          ref: "${rel_first('route', 'ref')}"
```

| フィールド | 意味 |
|---|---|
| `when` | リレーションの条件（`include_when` と同じ書き方） |
| `members` | メンバーの種別（`node`、`way`、`relation`。省略時はすべて） |
| `roles` | メンバーの role（省略時はすべて。role なしは `""`） |
| `values` | 残す値（名前 → 値）。`$id` はリレーションID |
| `sort_by` | `rel_first` / `rel_list` / `rel_get` の並び順にする値の名前 |
| `name_tags` | リレーションの `name` / `name:*` / `int_name` タグを保持する（`names.from_relation` で使用） |

ルールに `for_each_relation: <定義名>` を付けると、フィーチャーが属するリレーションごとに1フィーチャーを出力します。

## collect と defer

`collect` はソースを読みながらテーブルを作ります。ルールやレイヤーのフィルターから `agg()`（`reduce: rings` なら `side()`）で読みます。ルールに `defer` を付けると、全ソースを読み終えてから評価されます。

```yaml
collect:
  river_length:
    source: osm
    when: {waterway: river}
    each: relations
    relation: river
    value: "${$length}"
    reduce: sum

layers:
  - id: waterway
    filter:
      - keep: "${agg('river_length', _rel) > 10000}"
    features:
      - source: osm
        geometry: line
        include_when: {waterway: river}
        attributes:
          _rel: "${rel_first('river', '$id')}"
```

フィーチャールール自身（`include_when`、`min_zoom`、`attributes` など）で `agg()` や `side()` を呼ぶ場合は、全ソースの読み込みと集計が終わってから評価されるよう、ルールに `defer: true`（または条件）を付けます。タイル段階の `filter:` 式は読み込み後に実行されるため、一時属性（先頭に `_` を付けると出力タイルから省かれる `_rel` など）を使って `agg()` を直接呼べます。

| フィールド | 意味 |
|---|---|
| `source` | 集計元のソース |
| `when` | 集計するフィーチャーの条件 |
| `each` | キーの決め方：`vertices`、`relations`、`overlaps` |
| `key` | キーの式（`each` を省略したとき） |
| `keys_from` | `each: vertices` 用：集計対象にするキーをあらかじめ別ソースから集める定義（点フィーチャーの座標など） |
| `relation` | `each: relations` 用：使うリレーション定義 |
| `join` | `each: overlaps` 用：比較するテーブル（`geometry: true` の結合） |
| `match` | `each: overlaps` 用：指定した列の値が一致する行がある場合、その行だけを比較対象にする |
| `value` | 集計する値（null のフィーチャーは飛ばす。省略時は `1`） |
| `by` | `min_by` / `max_by` / `representative` が比べる値 |
| `reduce` | `max`、`min`、`sum`、`count`、`first`、`last`、`min_by`、`max_by`、`representative`、`rings` |

## 再利用: args, defs, extends

```yaml
args:
  area: hokkaido
  maxzoom: {default: 14, description: Maximum zoom}

defs:
  major_road: "in(highway, 'motorway', 'trunk', 'primary')"
  area_zoom: "if(args.maxzoom >= 14, 10, 12)"

sources:
  osm: {path: "data/${args.area}-latest.osm.pbf"}

extends: ../openmaptiles-schema/openmaptiles.yaml
remove_layers: [housenumber]

layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: "${defs.major_road}"
        min_zoom: "${defs.area_zoom}"
        attributes:
          class: {tag: highway}
```

- 文字列中の `${args.NAME}` は引数の値に置き換わります。`planetore build --arg NAME=VALUE` で上書きできます。
- 式中の `defs.NAME` は `(式)` に置き換わります。
- `extends` はベーススキーマ（リストなら順に）をマージします。同じ `id` のレイヤー、同じ `name` のプラグイン / パッチはその場で置き換わり、新しいものは末尾に追加されます。`sources`、`joins`、`relations`、`collect`、`args`、`defs` は名前ごとに置き換わり、`output` はフィールドごとに置き換わります。それ以外のキーはベースの値を置き換えます。ベースのレイヤーを消すには `remove_layers` を使います。

## パッチ

パッチは、選んだソースのフィーチャーをマスクポリゴン内で削除または切り抜き、代わりに別ファイルのフィーチャーを挿入できます。

```yaml
patches:
  - name: boundaries
    targets: [natural_earth, osm]
    mask: data/mask.geojson
    mode: clip            # clip（デフォルト）: マスク外を残す。drop: フィーチャー全体を削除
    layers: [boundary]    # 省略可: これらのレイヤーだけ対象
    insert: data/replacements/*.geojson
```

- `mode: clip` はマスクの外側の部分を残します。
- `mode: drop` はフィーチャーの一部でもマスクに接したら、全タイル・全ズームからフィーチャー全体を削除します。
- `insert` はそのファイルのフィーチャーを、`name` のソースの通常のフィーチャーとして追加します。レイヤールールやプラグインは他のソースと同じように扱います。

[Patch (`RawPatch`)](/ja/reference/schema/sources/#rawpatch) を参照してください。

## 後処理

レイヤーごとの後処理は、フィーチャー生成後にタイル単位で実行されます。

| キー | 内容 |
|---|---|
| `merge_lines`, `merge_polygons` | 同じ属性の線 / ポリゴンをマージする。長さ・面積のしきい値、簡略化の許容誤差、属性の集計、`group_by`、`unless`、`directed`、`join`、`snap`、`nearby` などに対応 |
| `merge_multi` | 点 / 線 / ポリゴンを形を変えずにマルチフィーチャーにまとめる |
| `label_grid` | グリッドで点ラベルを間引き、ランクを付けられる |
| `cluster` | 近い点をクラスタ化し、数を属性に保存する |
| `drop_rate` | 低ズームで点（必要なら線 / ポリゴンも）を間引く。tippecanoe の `--drop-rate` に相当 |
| `point_density` | 近くにある点の数を属性に保存する |
| `shared_borders`, `shared_nodes` | 共有するポリゴン境界 / 線のノードを一貫して簡略化する |
| `dedupe` | タイル内の重複を除く |
| `limit` | タイルまたはグリッド領域ごとにフィーチャー数を制限する |
| `remove_filled` | タイル全体を覆うポリゴンを除く |
| `coalesce_as_needed`, `drop_as_needed` | タイルがサイズ / フィーチャー数上限を超えたらマージまたは間引きする |
| `simplify_algorithm` | `douglas_peucker`（デフォルト）または `visvalingam` |
| `tile_attributes` | タイル段階で計算する属性（`$zoom` で変わる値、マージ後の集計） |
| `order_by` | タイル内のフィーチャーの順序（描画順）を並べ替える |
| `output_attributes` | 指定した属性以外を除く（`*` / `?` ワイルドカード可） |
| `filter` | タイル段階でフィーチャーを残す条件 |
| `max_size`, `extent`, `gamma`, `zoom_element`, `clip` | その他のタイル段階の設定 |

すべてのオプションは [マージと後処理リファレンス](/ja/reference/schema/postprocessing/) にあります。[サンプル](/ja/guides/examples/) の OpenMapTiles では、これらのほとんどを実際に使っています。

## 出力設定

`planetore build` オプションのデフォルトをスキーマの `output` に書けます。

```yaml
output:
  path: data/out.pmtiles  # .mbtiles、末尾 / でディレクトリ、または s3:// / gs://
  bounds: [139.3, 41.3, 146.0, 45.6]  # または "west,south,east,north" / "world"
  tile_type: mvt          # または mlt
  tile_compression: gzip  # または none
  max_tile_size: 500
  max_tile_features: 200000
  fail_on_oversize: false
  tilestats: true
```

コマンドラインのオプションが優先されます。[出力設定](/ja/reference/schema/output/) を参照してください。

## 検証とエディターサポート

```bash
planetore check schema.yaml            # ソース・レイヤー・属性・問題を一覧
planetore check schema.yaml --json     # 同じ内容を JSON で
planetore json-schema -o planetore.schema.json
```

YAML Language Server に対応したエディターで補完を使うには、YAML の先頭にスキーマの URL を書きます。

```yaml
# yaml-language-server: $schema=../../planetore.schema.json
```
