---
title: "planetore tile"
description: "スキーマを書かずにベクターファイル（GeoJSON、TopoJSON、FlatGeobuf、GeoPackage、Shapefile、GeoParquet、KML、GPX、OSM など）を直接タイル化する。すべての属性を残す"
---

スキーマを書かずにベクターファイル（GeoJSON、TopoJSON、FlatGeobuf、GeoPackage、Shapefile、GeoParquet、KML、GPX、OSM など）を直接タイル化する。すべての属性を残す

## 使い方

```sh
planetore tile [OPTIONS] [FILES]...
```

## 引数

| 引数 | 説明 |
|---|---|
| `[FILES]...` | 入力ファイル（1ファイル1レイヤーで、ファイル名のレイヤーになる）。`-` は標準入力から GeoJSON（FeatureCollection または1行1フィーチャー。`ogr2ogr -f GeoJSONSeq /vsistdout/ ...` などからパイプ）を読み、`stdin` という名前のレイヤーに入れる |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-L, --named-layer <NAME:FILE>` | レイヤー名を明示したファイル（`NAME:FILE`。繰り返し可。同じ名前のファイルは1つのレイヤーを共有する。tippecanoe の `-L`） |
| `-o, --output <OUTPUT>` | 出力 PMTiles（拡張子が `.mbtiles` なら MBTiles、末尾が `/` なら `{z}/{x}/{y}.pbf` ディレクトリ。`s3://` と `gs://` の URL も可）。`--print-schema` または `--save-schema` では不要 |
| `-l, --layer <LAYER>` | 全ファイルをこの名前の1つのレイヤーに入れる（tippecanoe の `-l`） |
| `-n, --name <NAME>` | タイルセット名（デフォルト：レイヤー名または最初のファイル名。tippecanoe の `-n`） |
| `-A, --attribution <ATTRIBUTION>` | メタデータの attribution（tippecanoe の `-A`） |
| `-Z, --minzoom <MINZOOM>` | 最小ズーム（tippecanoe の `-Z`） [default: 0] |
| `-z, --maxzoom <ZOOM\|g>` | 最大ズーム。`g` はフィーチャーの間隔から推測する（tippecanoe の `-z` と `-zg`。`g` はファイルをもう一度読む） [default: 14] |
| `--bounds <BOUNDS>` | 出力範囲（経緯度 west,south,east,north）。デフォルト：地球全体（タイルはフィーチャーがある場所にだけ作られる） [alias: --bbox] |
| `--tmp-dir <TMP_DIR>` | 一時ファイルのディレクトリ [env: PLANETORE_TMP_DIR=] [default: システムの一時ディレクトリ] |
| `--threads <THREADS>` | スレッド数（デフォルト：CPU 数） [env: PLANETORE_THREADS=] |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`） [default: gzip] |
| `--tile-type <mvt\|mlt>` | タイル形式（`mvt` / `mlt`）。`mlt` は MapLibre Tile（MapLibre GL JS 5.12 以降） [default: mvt] |
| `--progress-interval <SECS>` | 進捗ログの間隔（秒）。0 で無効 [default: 10] |
| `--max-tile-size <KIB>` | 最大タイルサイズ（圧縮後の KiB）。大きいタイルは収まるように間引く（最大ズームでは行わない） [default: 500] |
| `--keep-all` | サイズ超過のタイルでもフィーチャーを間引かない |
| `--keep-small` | 256 px タイル上で1 px 未満の線やポリゴンを捨てる代わりに、長さ・面積に比例した確率で1 px の線分・正方形として残す（合計の長さ・面積はほぼ保たれ、建物のような小さいフィーチャーの分布が低ズームでも見える。tippecanoe の tiny polygon reduction。スキーマ `keep_small: true`） |
| `--detect-shared-borders` | 隣り合うポリゴンを揃った共有境界に沿って簡略化する（隙間や重なりを作らない。tippecanoe の `--detect-shared-borders`。スキーマのレイヤー `shared_borders`） |
| `--point-density` | 各点から半径 16 px 以内の点の数（自身を含む）を属性 `point_density` に保存する（tippecanoe の `--calculate-feature-density`。レイヤーの `point_density`） |
| `--visvalingam` | Douglas-Peucker の代わりに Visvalingam-Whyatt で簡略化する（隣接点との三角形の面積が許容誤差の2乗未満の点を除く。tippecanoe の `--visvalingam`。レイヤーの `simplify_algorithm: visvalingam`） |
| `--simplify-only-low-zooms` | 最大ズームでは簡略化しない（tippecanoe の `--simplify-only-low-zooms`。ルールの `simplify_at_max_zoom: 0`） |
| `--no-simplification-of-shared-nodes` | 他の線と共有する点（交差点など）を保ったまま線を簡略化する（tippecanoe の `--no-simplification-of-shared-nodes`。レイヤーの `shared_nodes`） |
| `--no-clipping` | フィーチャーをクリップせず、接するすべてのタイルに全体を出力する（tippecanoe の `--no-clipping`。レイヤーの `clip: false`） |
| `--no-duplication` | フィーチャーをクリップせず、ズームごとに最初の頂点を含むタイルにだけ出力する（tippecanoe の `--no-duplication`。レイヤーの `clip: single_tile`） |
| `-g, --gamma <GAMMA>` | 1 px 以内に集まった点を、クラスタの点数 n に対して n^(1/GAMMA) に減らす（最大ズームでは行わない。tippecanoe の `-g`。レイヤーの `gamma`） |
| `--retain-points-multiplier <N>` | `--drop-rate` で、各ズームでこの倍数の点を残し、1倍の割合で残る点に `retain_points_multiplier_first: true` を付ける（スタイルで `["has", "retain_points_multiplier_first"]` で絞ると 1 倍の見た目になる。tippecanoe の `--retain-points-multiplier`。スキーマ `drop_rate.retain_multiplier`） |
| `--order-by <ATTR>` | タイル内のフィーチャーをこの属性の昇順で並べる（描画順。`ATTR:desc` で降順。繰り返し可で前のキーが優先。数値は数値順、文字列は辞書順、値が無いものは最後。tippecanoe の `--order-by`。レイヤーの `order_by`） |
| `--order-descending-by <ATTR>` | タイル内のフィーチャーをこの属性の降順で並べる（`--order-by` のキーの後に比較。tippecanoe の `--order-descending-by`） |
| `--order-smallest-first` | タイル内のフィーチャーを小さい順に並べる（線は長さ、ポリゴンは面積。属性キーの後。tippecanoe の `--order-smallest-first`） |
| `--order-largest-first` | タイル内のフィーチャーを大きい順に並べる（tippecanoe の `--order-largest-first`） |
| `--max-tile-features <N>` | 1タイルあたりの最大フィーチャー数（tippecanoe の `--maximum-tile-features`。デフォルトは無制限）。超えたタイルはサイズ上限と同様に結合・間引きする |
| `--coalesce-as-needed` | タイルが上限を超えたとき、間引く前に同じ属性のフィーチャーを1つのマルチフィーチャーに結合する（ジオメトリは不変。最大ズームでも行う。レイヤーの `coalesce_as_needed: true`） |
| `--drop-densest-as-needed` | タイルが上限を超えたとき、密な地域から点・線・ポリゴンを間引く（デフォルト：点は密な地域から、線とポリゴンは小さいものから。レイヤーの `drop_as_needed: densest`） |
| `--drop-fraction-as-needed` | タイルが上限を超えたとき、場所に関係なく一定割合を均等に間引く（`drop_as_needed: fraction`） |
| `--drop-smallest-as-needed` | タイルが上限を超えたとき、最も短い線と最も小さいポリゴンから間引く（点は割合で。`drop_as_needed: smallest`） |
| `--coalesce-densest-as-needed` | タイルが上限を超えたとき、密な地域のフィーチャーを捨てる代わりに、近くに残すフィーチャーのジオメトリに結合する（属性は残す側のもの。レイヤーの `coalesce_as_needed: densest`） |
| `--coalesce-fraction-as-needed` | `--coalesce-densest-as-needed` と同様だが、フィーチャーの固定割合を結合する（`coalesce_as_needed: fraction`） |
| `--coalesce-smallest-as-needed` | `--coalesce-densest-as-needed` と同様だが、最も短い線と最も小さいポリゴンから結合する（`coalesce_as_needed: smallest`） |
| `--fail-on-oversize` | 結合・間引きの後もタイルが上限を超えていれば失敗する（デフォルトは書き出して警告） |
| `--extend-zooms-if-still-dropping` | 最大ズームのタイルが上限を超えていれば、最大ズームを1ずつ上げて再ビルドする（z20 まで。tippecanoe の `--extend-zooms-if-still-dropping`） |
| `--tilestats` | メタデータに `tilestats` を追加する（レイヤーごとのフィーチャー数、ジオメトリ、属性値のサンプルと範囲。tippecanoe と同じ形式） |
| `--tilestats-attributes-limit <N>` | tilestats に入れる属性数（デフォルト 1000。`--tilestats` を含意する） |
| `--tilestats-sample-values-limit <N>` | tilestats で数える異なる値の数（デフォルト 1000） |
| `--tilestats-values-limit <N>` | tilestats のサンプル値の数（デフォルト 100） |
| `--crs <CRS>` | 入力 CRS（`EPSG:6677`、proj4 文字列など）。ファイルに CRS が無いときに使い、ある場合は上書きする |
| `--cluster <PX>` | 近くの点を1つにまとめる距離（256 px タイル上の px）。数は `point_count` に入る。最大ズームでは適用しない |
| `--accumulate-attribute <NAME:OP>` | `--cluster` でまとめた点の値を集計する方法（`NAME:OP`、OP は `sum` / `mean` / `min` / `max` / `comma`。カンマ区切りまたは繰り返し可。tippecanoe の `--accumulate-attribute`） |
| `-r, --drop-rate <RATE>` | 低ズームで点を間引く：`--base-zoom` 未満の各ズームで点の `1 / RATE` を残す（tippecanoe の `-r`。tippecanoe のデフォルトは 2.5、planetore は指定しない限り間引かない） |
| `-B, --base-zoom <ZOOM>` | `--drop-rate` で、このズーム以上はすべての点を残す（デフォルト：最大ズーム。tippecanoe の `-B`） |
| `--layer-from-attribute <ATTR>` | フィーチャーをこの属性の値の名前のレイヤーに入れる（値が無いフィーチャーは通常のレイヤーへ。OSM は分割しない）。`tippecanoe.layer` は GeoJSON のフィーチャーごとの `{"tippecanoe": {"layer": ...}}` を読む |
| `--generate-ids` | ファイル内のインデックス（または GeoJSON の `id`）とファイル番号から外部フィーチャーの ID を作る。デフォルトの ID はファイル内インデックスで、`-l` などで複数ファイルを1レイヤーにまとめると衝突する（MapLibre の feature-state はレイヤーごとに ID を区別する。tippecanoe の `--generate-ids`） |
| `--drop-lines` | `--drop-rate` で線も間引く（間引きの位置判定には bbox の中心を使う。tippecanoe の `--drop-lines`） |
| `--drop-polygons` | `--drop-rate` でポリゴンも間引く（tippecanoe の `--drop-polygons`） |
| `-S, --simplification <PX>` | 線とポリゴンの簡略化の許容誤差（256 px タイル上の px。デフォルト 0.1、最大ズームでは最大 0.0625）。0 で簡略化しない（tippecanoe の `-S`） |
| `-b, --buffer <PX>` | タイル外に保持するバッファー（256 px タイル上の px。デフォルト 4。tippecanoe の `-b` はデフォルト 5） |
| `-y, --include <ATTRS>` | 残す属性（カンマ区切り、`*` と `?` のワイルドカード可。省略時はすべて） |
| `-x, --exclude <ATTRS>` | 除く属性（カンマ区切り、`*` と `?` のワイルドカード可） |
| `-T, --attribute-type <NAME:TYPE>` | 属性の型を設定する（`NAME:TYPE`、TYPE は `string` / `int` / `float` / `bool`。カンマ区切りまたは繰り返し可。NAME に `*` と `?` のワイルドカード可）。変換できない値は捨てる（tippecanoe の `-T`） |
| `--id-attribute <NAME>` | この属性の値をフィーチャーIDに使う（`"123"` のような文字列も含む整数風の値のみ）。それ以外はソースIDを使う（tippecanoe の `--use-attribute-for-id`） |
| `--where <EXPR>` | この式が真になるフィーチャーだけを出力する（スキーマの `${...}` 式。例：`rank <= 3`、`kind == 'park' and has(name)`。tippecanoe の `-j`） |
| `--print-schema` | タイルをビルドせず、組み立てたスキーマ（YAML）を出力する。編集して `planetore build` に渡す出発点として使う。ファイルパスはカレントディレクトリからの相対パス（スキーマをそこに保存する前提） |
| `--save-schema <FILE>` | 組み立てたスキーマ（YAML）をこのファイルに書き出す。ファイルパスはその場所からの相対パス。`-o` を指定すればタイルもビルドする |
| `-h, --help` | ヘルプを表示する |
