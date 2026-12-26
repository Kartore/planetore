---
title: "レイヤーとフィーチャールール"
description: "レイヤー、フィーチャールール、属性、並び順、上限、タイル段階の設定。"
---

レイヤー、フィーチャールール、属性、並び順、上限、タイル段階の設定。 `planetore.schema.json` から生成。例は[スキーマガイド](/ja/guides/schema/)を参照。

<a id="rawlayer"></a>

## レイヤー (`RawLayer`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `clip` | [RawClip](/ja/reference/schema/output/#rawclip) または null | — | フィーチャーをタイルにクリップする（デフォルト `true`）。`false` は接するすべてのタイルに全体を書く（tippecanoe の `--no-clipping`）。`single_tile` はズームごとに最初の頂点を含むタイルにだけクリップせずに書く（tippecanoe の `--no-duplication`）。大きいフィーチャーは各タイルに全体が入るのでタイルが大きくなる |
| `cluster` | [RawCluster](/ja/reference/schema/postprocessing/#rawcluster) または null | — | 近くの点を1つにまとめ、数を属性に保存する（tippecanoe の `--cluster-distance`） |
| `coalesce_as_needed` | [RawAsNeeded](/ja/reference/schema/layers/#rawasneeded) | — | タイルが上限（サイズまたはフィーチャー数）を超えたときに結合する。`true` は同じ属性・並び順のフィーチャーを1つのマルチフィーチャーにまとめてから捨てる（形は不変。最大ズームでも行う。結合後の ID は最初のフィーチャーの ID の種別桁を 0 にしたもの）。`densest` / `fraction` / `smallest` は `drop_as_needed` と同じようにフィーチャーを選ぶが、捨てる代わりに近くに残すフィーチャーの形に追加する（属性は残す側のもの。最大ズームでは行わない。tippecanoe の `--coalesce-*-as-needed`） |
| `dedupe` | [RawDedupe](/ja/reference/schema/layers/#rawdedupe) または null | — | タイル内で値が同じ重複フィーチャーを除く |
| `description` | string | `""` | レイヤーの説明（`vector_layers` メタデータに書かれる） |
| `drop_as_needed` | [RawAsNeeded](/ja/reference/schema/layers/#rawasneeded) | — | タイルが上限（`build --max-tile-size`、デフォルト 500 KiB）を超えたときにこのレイヤーのフィーチャーを間引く（最大ズームでは行わない）。`true` は密な地域の点、短い線、小さいポリゴンから捨てる。ほかに `densest`（すべて密な地域から）、`fraction`（全体で均等な割合）、`smallest`（最も小さい線 / ポリゴンから、点は割合で）。tippecanoe の `--drop-*-as-needed` |
| `drop_rate` | [RawDropRate](/ja/reference/schema/postprocessing/#rawdroprate) または null | — | 低ズームで点を間引く（tippecanoe の `--drop-rate` / `--base-zoom`）。`base_zoom` 未満の各ズームで点の `1 / rate` を残す |
| `extent` | integer または null | `null` | MVT レイヤーの extent（256 から 8192 までの2のべき乗、デフォルト 4096。小さい値は座標を粗くしてタイルを小さくする） |
| `features` *(必須)* | [RawRule](/ja/reference/schema/layers/#rawrule) の配列 | — | このレイヤーにフィーチャーを出力するフィーチャールール |
| `filter` | [RawTileFilters](/ja/reference/schema/layers/#rawtilefilters) または null | — | タイル段階でフィーチャーを残す条件（後処理の最初に適用） |
| `gamma` | number または null | `null` | 1ピクセル以内に集まった点を、クラスタの点数 n に対して n^(1/gamma) に減らす（最大ズームでは行わない。tippecanoe の `-g` / `--gamma`。2なら100点のクラスタが10になる） |
| `id` *(必須)* | string | — | 出力タイルでのレイヤー名 |
| `label_grid` | [RawLabelGrid](/ja/reference/schema/layers/#rawlabelgrid) または null | — | グリッドで点ラベルを間引き、任意で順位を付ける |
| `limit` | [RawLimit](/ja/reference/schema/layers/#rawlimit) の配列 | — | フィーチャー数を制限する（属性順で1タイルあたり N 個、またはタイルのグリッドセルごとに1個） |
| `max_size` | number または null | `null` | タイル内のこのレイヤーの最大サイズ（KiB、非圧縮 MVT）。超えた分は順序の後ろのフィーチャーから捨てる |
| `max_zoom` | integer または null | `null` | `vector_layers` に書く最大ズーム（デフォルトはルールから導出） |
| `merge_lines` | [RawMerge](/ja/reference/schema/postprocessing/#rawmerge) または null | — | タイル内で同じ属性の線フィーチャーを結合する |
| `merge_multi` | [RawMergeMulti](/ja/reference/schema/postprocessing/#rawmergemulti) または null | — | 同じ属性の点 / 線 / ポリゴンを形を変えずに1つのマルチフィーチャーに結合する |
| `merge_polygons` | [RawMerge](/ja/reference/schema/postprocessing/#rawmerge) または null | — | タイル内で同じ属性のポリゴンフィーチャーを結合する |
| `min_zoom` | integer または null | `null` | `vector_layers` に書く最小ズーム（デフォルトはルールから導出） |
| `order_by` | [RawOrderKey](/ja/reference/schema/layers/#raworderkey) の配列 | — | 後処理の最後にタイル内のフィーチャーの順序（描画順）を並べ替える（デフォルトは `sort_key` 順）。属性名のリスト（昇順）、`{attribute: name, descending: true}`、またはサイズ `{size: true}`（線は長さ、ポリゴンは面積。`descending: true` で大きい順）。同値なら次のキー、最後は `sort_key` 順（tippecanoe の `--order-by` / `--order-descending-by` / `--order-smallest-first` / `--order-largest-first`） |
| `output_attributes` | string の配列 または null | `null` | 出力する属性名（`*` と `?` のワイルドカード可）。それ以外は後処理の最後に除かれる |
| `point_density` | [RawPointDensity](/ja/reference/schema/postprocessing/#rawpointdensity) または null | — | 各点の近くにある点の数（自身を含む）を保存する（tippecanoe の `--calculate-feature-density` と同様）。`true`（属性 `point_density`、半径16ピクセル）または `{attribute, radius, min_zoom, max_zoom}` |
| `remove_filled` | [RawRemoveFilled](/ja/reference/schema/layers/#rawremovefilled) または null | — | タイル全体を覆うポリゴンを除く（`true`、または属性と `$zoom` で評価する `${...}`） |
| `shared_borders` | [RawSharedBorders](/ja/reference/schema/postprocessing/#rawsharedborders) または null | — | 共有ポリゴン境界を一貫して簡略化する（tippecanoe の `--detect-shared-borders`）。タイル分割時にはポリゴンを簡略化せず、タイル段階で2つ以上のポリゴンが接する点を保ち、その間の境界を同じように簡略化する（隣同士に隙間も重なりも作らない）。`true` または `{tolerance: pixels}` |
| `shared_nodes` | [RawSharedBorders](/ja/reference/schema/postprocessing/#rawsharedborders) または null | — | 他の線と共有する点（交差点など）を保ったまま線を簡略化する（tippecanoe の `--no-simplification-of-shared-nodes`）。タイル分割時には線を簡略化せず、タイル段階で2回以上現れる点と端点を保ち、残りを簡略化する。`true` または `{tolerance: pixels, at_max_zoom: pixels}` |
| `simplify_algorithm` | [RawSimplifyAlgorithm](/ja/reference/schema/postprocessing/#rawsimplifyalgorithm) または null | — | 簡略化の方法（`douglas_peucker` / `visvalingam`。デフォルトは Planetiler と同じ `douglas_peucker`）。`visvalingam` は隣接点との三角形の面積が許容誤差の2乗未満の点を除く（tippecanoe の `--visvalingam`） |
| `tile_attributes` | [RawTileAttributes](/ja/reference/schema/layers/#rawtileattributes) または null | — | タイル段階で計算する属性（`$zoom` で変わる値、マージ後の集計） |
| `zoom_element` | string の配列 | `[]` | 値がズームごとの配列（JSON 配列文字列）である属性。ズーム z は要素 z（無ければ最後）を使う |

<a id="rawrule"></a>

## フィーチャールール (`RawRule`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `all_attributes` | [RawAllAttributes](/ja/reference/schema/layers/#rawallattributes) | — | ソースの全属性（タグ）をそのまま出力する。数値や真偽値として解釈できる値は数値・真偽値になる。`attributes` の名前はその定義だけを使う。`{include: [...], exclude: [...]}` で名前を絞れる（`*` と `?` のワイルドカード） |
| `attributes` | オブジェクト | `{}` | 属性（名前 -> 値：定数、{tag}、`${...}`、match / coalesce / join、{value, min_zoom}） |
| `bbox` | number の配列 または null | `null` | フィーチャーをこの範囲に切り取る（度で `[west, south, east, north]`） |
| `buffer` | 任意 | `null` | タイル外側のバッファー（ピクセル。ズームテーブル可） |
| `defer` | 任意 | `null` | 全ソースを読み終えてから評価する（true または条件。`agg` / `side` で collect テーブルを読むルール用） |
| `exclude_when` | 任意 | `null` | 除外条件 |
| `for_each_relation` | string または null | `null` | フィーチャーが属するこの定義のリレーションごとに1フィーチャーを出力する（rel_ 関数はそのリレーションだけを見る） |
| `geometry` *(必須)* | `point` / `line` / `polygon` / `label_point` / `centroid` / `centroid_if_convex` / `innermost_point` | — | 出力ジオメトリ |
| `geometry_from` | 任意 | `null` | 結合テーブル（`geometry: true`）からジオメトリを引く：`{join, on, else: label_point \| skip}`（デフォルト `skip`） |
| `id` | 任意 | `null` | タイルのフィーチャーID（非負整数。式や `{tag: code, type: integer}` も可）。省略または空なら `source ID × 10 + kind`（OSM：node 1 / way 2 / relation 3、それ以外 0） |
| `include_when` | 任意 | `null` | 条件（タグのマップ、リストは「いずれか」、`${...}`、all_of / any_of / not） |
| `keep_small` | boolean | `false` | `min_pixel_size` 未満の線 / ポリゴンを捨てる代わりに、長さ / 面積に比例した確率で、`min_pixel_size` の長さの線分または `min_pixel_size` の正方形として残す（合計の長さ / 面積はほぼ保たれ、小さいフィーチャーの分布が低ズームでも見える。tippecanoe の tiny polygon reduction と同様）。デフォルト false（捨てる） |
| `max_zoom` | 任意 | `null` | 最大ズーム（数値、式、match） |
| `min_pixel_size` | 任意 | `null` | これより小さい線 / ポリゴンを捨てる（ピクセル。ズームテーブル可。値に `${...}` も可） |
| `min_zoom` | 任意 | `null` | 最小ズーム（数値、式、match） |
| `names` | 任意 | `null` | 名前の属性（`openmaptiles` または {preset, languages, min_zoom, name, from_relation, transliterate}） |
| `num_points_attr` | string または null | `null` | 簡略化後の頂点数を保存する属性（通常は `_` の一時属性。後処理で使う） |
| `simplify_at_max_zoom` | number または null | `null` | 最大ズームでの簡略化の許容誤差（ピクセル。デフォルトは `simplify_tolerance` と 0.0625 の小さい方）。`0` で最大ズームの簡略化を無効にする（tippecanoe の `--simplify-only-low-zooms`） |
| `simplify_outward_only` | boolean | `false` | ポリゴンを外側にだけ簡略化する（隣同士に隙間を作らず、少し重なる） |
| `simplify_tolerance` | 任意 | `null` | 簡略化の許容誤差（ピクセル。ズームテーブル可。値に `${...}` も可） |
| `sort_key` | 任意 | `null` | 描画順（小さい順） |
| `source` *(必須)* | [OneOrMany](/ja/reference/schema/sources/#oneormany) | — | ソース名（1つまたはリスト） |

<a id="rawallattributes"></a>

## `all_attributes` (`RawAllAttributes`)

`all_attributes`：`true` または残す名前のフィルター

**型:** boolean または [RawAllAttributesFilter](/ja/reference/schema/layers/#rawallattributesfilter)

<a id="rawallattributesfilter"></a>

## `all_attributes` フィルター (`RawAllAttributesFilter`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `exclude` | string の配列 | `[]` | 除く名前 |
| `include` | string の配列 | `[]` | 残す名前（省略時はすべて） |
| `types` | string のマップ | `{}` | 属性の型（名前 -> `string` / `int` / `float` / `bool`。名前に `*` と `?` のワイルドカード可）。省略時は値から推測する。変換できない属性（例：`int` としての `abc`）は出力しない |

<a id="rawasneeded"></a>

## `drop_as_needed` / `coalesce_as_needed` (`RawAsNeeded`)

`drop_as_needed` / `coalesce_as_needed`：`true` / `false` または戦略

**型:** boolean または [RawThin](/ja/reference/schema/layers/#rawthin)

<a id="rawthin"></a>

## 間引きの戦略 (`RawThin`)

**型:** `densest` / `fraction` / `smallest`

<a id="raworderkey"></a>

## `order_by` キー (`RawOrderKey`)

並び順のキー

**型:** string または [RawOrderKeyWith](/ja/reference/schema/layers/#raworderkeywith)

<a id="raworderkeywith"></a>

## `order_by` キーの設定 (`RawOrderKeyWith`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `attribute` | string または null | `null` | 属性値で並べる（数値は数値順、文字列は辞書順、数値が先。値が無いフィーチャーは最後） |
| `descending` | boolean | `false` | 降順 |
| `size` | boolean | `false` | サイズで並べる（線は長さ、ポリゴンは面積、点は 0） |

<a id="rawtilefilters"></a>

## タイルフィルター (`RawTileFilters`)

**型:** [RawTileFilter](/ja/reference/schema/layers/#rawtilefilter) または [RawTileFilter](/ja/reference/schema/layers/#rawtilefilter) の配列

<a id="rawtilefilter"></a>

## タイルフィルター (`RawTileFilter`)

タイル段階でフィーチャーを残す条件

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `after_merge` | boolean | `false` | 線 / ポリゴンのマージ後（およびマルチフィーチャーへのマージ後）に適用する。デフォルトは後処理の最初 |
| `keep` *(必須)* | string | — | 属性名（真のとき残す）または属性と `$zoom` で評価する `${...}` |
| `max_zoom` | integer または null | `null` |  |
| `min_zoom` | integer | `0` |  |

<a id="rawtileattributes"></a>

## タイル属性 (`RawTileAttributes`)

タイル段階で計算する属性（`tile_attributes`）：名前 -> `${...}`（属性、`$zoom`、`$id` で評価）または値。null は属性を削除する。名前 `$id` はフィーチャーIDを設定する（null は ID を書かない）

**型:** オブジェクト または [RawTileAttributeSet](/ja/reference/schema/layers/#rawtileattributeset) の配列

<a id="rawtileattributeset"></a>

## タイル属性のセット (`RawTileAttributeSet`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `before_merge` | boolean | `false` | 線 / ポリゴンのマージ前に計算する（デフォルトはマージ後） |
| `max_zoom` | integer または null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `set` *(必須)* | オブジェクト | — |  |

<a id="rawgroupby"></a>

## `group_by` (`RawGroupBy`)

`group_by`：`${...}` または属性名のリスト

**型:** string または string の配列

<a id="rawlimit"></a>

## フィーチャー数の上限 (`RawLimit`)

フィーチャー数の上限

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `by` *(必須)* | string | — | 並び順に使う属性（値が無いフィーチャーは最後） |
| `count` | integer または null | `null` | タイル（とバッファー）内で残す数 |
| `max_zoom` | integer または null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `order` | string または null | `null` | lowest（小さいものから残す。デフォルト）または highest |
| `regions` | number または null | `null` | タイルを分割する領域の数（1、4、16、...、16384。最も近い4のべき乗に丸める）。領域ごとに1フィーチャーを残す |
| `where` | string または null | `null` | 制限するフィーチャー（属性名または `${...}`。省略時はすべて）。それ以外のフィーチャーは残す |

<a id="rawdedupe"></a>

## 重複の除去 (`RawDedupe`)

タイル内の重複を除く

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `by` *(必須)* | string | — | この属性（通常は `_` の一時属性）の値が同じフィーチャーのうち、順序で最初のものを残す |
| `max_zoom` | integer または null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `prefer` | string または null | `null` | この属性が真のフィーチャーを優先する（残したフィーチャーが偽なら置き換える） |

<a id="rawremovefilled"></a>

## `remove_filled` (`RawRemoveFilled`)

**型:** boolean または string

<a id="rawlabelgrid"></a>

## ラベルグリッド (`RawLabelGrid`)

ラベルの間引き（点フィーチャー）

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `keep_within` | number または null | `null` | 順位付けの後、タイルの外側でこれより遠い点（ピクセル）を取り除く |
| `limit` | 任意 | `null` | セルあたりの最大フィーチャー数（0 で無制限）。ズームテーブル可 |
| `limit_only_if` | string または null | `null` | この属性が真のフィーチャーだけを上限で捨てる（それ以外も数には入る） |
| `max_zoom` | integer または null | `null` | このズームまで間引く（デフォルトは最大ズームの1つ下） |
| `only_if` | string または null | `null` | この属性（通常は `_` の一時属性）が真のフィーチャーだけをグリッドに入れる。それ以外はグリッドなしの1グループとして数える |
| `rank` | string または null | `null` | セル内の順位を入れる属性（1から）。順位は全ズームで設定される |
| `rank_points_only` | boolean | `false` | 点にだけ順位を付ける（only_if があればそれが真の場所だけ） |
| `rank_start` | integer または null | `null` | 最初の順位（デフォルト 1） |
| `size` *(必須)* | number | — | グリッドのセルサイズ（ピクセル） |
