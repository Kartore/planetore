---
title: "マージと後処理"
description: "線とポリゴンのマージ、クラスタ化、間引き、密度、共有境界。"
---

線とポリゴンのマージ、クラスタ化、間引き、密度、共有境界。 `planetore.schema.json` から生成。例は[スキーマガイド](/ja/guides/schema/)を参照。

<a id="rawmerge"></a>

## 線とポリゴンのマージ (`RawMerge`)

線 / ポリゴンのマージ設定（長さはピクセル、面積は平方ピクセル、256ピクセルタイル上）

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `aggregate` | string のマップ | `{}` | マージしたフィーチャーの属性値の計算方法（属性 -> sum / product / min / max / mean / comma / concat / arbitrary / arbitrary_non_null）。タイル内でマージされるグループごとに計算する |
| `directed` | string または null | `null` | 線：この属性（または `${...}`）が真の線（一方通行道路など）を有向にする。同じ属性で同じ向きに続く線（ある線の終点が次の始点で、終わる線と始まる線がそれぞれちょうど1本の場所）だけを結合する。結合した線は、後の無向マージで他の線と結合しない |
| `drop_short` | string または null | `null` | 線：どの短い線を捨てるか。dead_ends（デフォルト。行き止まりと孤立した線）または all（接続していても捨てる。ラベル付きの線では、4叉路ではまっすぐな2組を結合し、3叉路では何も結合しない） |
| `group_by` | [RawGroupBy](/ja/reference/schema/layers/#rawgroupby) または null | — | マージグループをさらに分ける値（`${...}`。属性と `$zoom` で評価）。属性名のリストなら、その値が同じフィーチャーをまとめ、他の属性を除く（`aggregate` にあるものと `_` で始まるものを除く） |
| `ignore_attrs` | string の配列 | `[]` | unless / group_by を評価した後、マージ前に除く属性（グループを分けない。例：num_points_attr の属性） |
| `ignore_sort_key` | boolean | `false` | sort_key が違っても、同じ属性のフィーチャーを結合する |
| `join` | string または null | `null` | 線（drop_short: all）：端の結合方法。collapsed（デフォルト。4叉路ではまっすぐな2組を結合し、snap 以内の端も結合する）、simple（2つの端だけが接する場所でのみ結合し、簡略化後に長さを測る。JTS LineMerger）、loop（小さいループを1本の線にまとめ、突起を落とし、交差点でまっすぐな続きを結合する。Planetiler の現在の FeatureMerge.mergeLineStrings と同じ） |
| `max_zoom` | integer または null | `null` | マージする最大ズーム（デフォルト：スキーマの最大ズームの1つ下） |
| `min_area` | 任意 | `null` | ポリゴン：これより小さいポリゴンを捨てる（平方ピクセル。ズームテーブル可） |
| `min_features` | integer | `0` | タイルのレイヤーのフィーチャー数がこれ未満なら何もしない |
| `min_hole_area` | 任意 | `null` | ポリゴン：これより小さい内側の穴を捨てる（平方ピクセル。ズームテーブル可） |
| `min_length` | 任意 | `null` | 線：これより短い線を捨てる（ピクセル。ズームテーブル可。`drop_short: all` では `${...}` も可） |
| `min_zoom` | integer | `0` | マージする最小ズーム（デフォルト 0） |
| `nearby` | 任意 | `null` | ポリゴン：これより近いポリゴン（ピクセル）をバッファー・結合・逆バッファーでつなぐ |
| `snap` | 任意 | `null` | 線（drop_short: all）：これより近い端（ピクセル）も結合する。ズームテーブル可 |
| `tolerance` | 任意 | `null` | マージ後の簡略化の許容誤差（ピクセル。ズームテーブル可） |
| `trim_buffer` | number または null | `null` | 線（drop_short: all）：結合後、タイルの外側でこれより遠い部分（ピクセル）を除く |
| `unless` | string または null | `null` | この属性（通常は `_` の一時属性）が真のフィーチャーはマージせずそのまま残す（先に置く）。`${...}` はフィーチャーの属性と `$zoom` で評価する |

<a id="rawmergemulti"></a>

## マルチフィーチャーへのマージ (`RawMergeMulti`)

マルチフィーチャーに結合する

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `aggregate` | string のマップ | `{}` | マージしたフィーチャーの属性値の計算方法（merge_lines の `aggregate` と同じ） |
| `group_by` | string の配列 または null | `null` | これらの属性の値が同じフィーチャーを結合し、他の属性を除く（`aggregate` にあるものを除く） |
| `max_zoom` | integer または null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `unless` | string または null | `null` | この属性（通常は `_` の一時属性）が真のフィーチャーはマージせず、そのまま残す（`${...}` も可） |

<a id="rawcluster"></a>

## 点のクラスタ化 (`RawCluster`)

点のクラスタ化

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `aggregate` | string のマップ | `{}` | 属性 -> 集計方法（sum / product / min / max / mean / comma / concat / arbitrary / arbitrary_non_null） |
| `comma` | string の配列 | `[]` | クラスタ化した点の異なる値をカンマで連結して設定する属性 |
| `count` | string または null | `null` | クラスタの数を入れる属性（デフォルト `point_count`。単独の点には付けない） |
| `distance` *(必須)* | number | — | クラスタ化の距離（256ピクセルタイル上のピクセル） |
| `max` | string の配列 | `[]` | クラスタ化した点全体の最大値にする数値属性 |
| `max_zoom` | integer または null | `null` | このズームまでクラスタ化する（デフォルトは最大ズームの1つ下） |
| `mean` | string の配列 | `[]` | クラスタ化した点全体の平均値にする数値属性 |
| `min` | string の配列 | `[]` | クラスタ化した点全体の最小値にする数値属性 |
| `min_zoom` | integer | `0` |  |
| `sum` | string の配列 | `[]` | クラスタ化した点全体の合計値にする数値属性 |

<a id="rawdroprate"></a>

## ズームごとの点の間引き (`RawDropRate`)

低ズームでの点の間引きの設定

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `base_zoom` | integer または null | `null` | このズーム以上はすべての点を残す（デフォルト：スキーマの最大ズーム） |
| `lines` | boolean | `false` | 線も間引く（間引きの位置判定には bbox の中心を使う。tippecanoe の `--drop-lines`）。デフォルトは点だけ |
| `polygons` | boolean | `false` | ポリゴンも間引く（tippecanoe の `--drop-polygons`） |
| `rate` *(必須)* | number | — | 低ズームごとに残す点の割合の逆数（tippecanoe のデフォルトは 2.5） |
| `retain_multiplier` | number または null | `null` | `rate` が各ズームで残す点のこの倍数を残し、`rate` で残る点に `retain_points_multiplier_first: true` を付ける（スタイルで `["has", "retain_points_multiplier_first"]` で絞ると `rate` の見た目になる。tippecanoe の `--retain-points-multiplier`、デフォルト 1） |

<a id="rawpointdensity"></a>

## `point_density` (`RawPointDensity`)

点密度の設定

**型:** boolean または [RawPointDensityWith](/ja/reference/schema/postprocessing/#rawpointdensitywith)

<a id="rawpointdensitywith"></a>

## 点密度の設定 (`RawPointDensityWith`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `attribute` | string または null | `null` | 数を保存する属性（デフォルト `point_density`） |
| `max_zoom` | integer または null | `null` | このズームまで保存する（デフォルトは最大ズーム） |
| `min_zoom` | integer | `0` |  |
| `radius` | number または null | `null` | 数える半径（256ピクセルタイル上のピクセル、デフォルト 16）。レイヤーのバッファー以下ならタイルの端をまたいでも値が一致する |

<a id="rawsharedborders"></a>

## `shared_borders` / `shared_nodes` (`RawSharedBorders`)

共有ポリゴン境界または線の共有ノードの簡略化の設定

**型:** boolean または [RawSharedBordersWith](/ja/reference/schema/postprocessing/#rawsharedborderswith)

<a id="rawsharedborderswith"></a>

## 共有境界の設定 (`RawSharedBordersWith`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `at_max_zoom` | number または null | `null` | 最大ズームでの許容誤差（ピクセル。デフォルトは `tolerance`、それも省略なら 0.0625。0 で簡略化を無効にする） |
| `tolerance` | 任意 | `null` | 簡略化の許容誤差（ピクセル。ズームテーブル可）。デフォルト 0.1（最大ズームでは 0.0625、ルールのデフォルトと同じ） |

<a id="rawsimplifyalgorithm"></a>

## 簡略化アルゴリズム (`RawSimplifyAlgorithm`)

簡略化の方法

**型:** `douglas_peucker` / `visvalingam`
