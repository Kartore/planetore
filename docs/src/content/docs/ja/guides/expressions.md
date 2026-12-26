---
title: 式（Expressions）
description: フィルター、属性値、ズームルール、タイル段階の設定に使う ${...} 式言語。
---

式は `${...}` で始まる文字列として書き、条件（`include_when`、`exclude_when`、`when`、`defer`、`filter`）、`min_zoom` / `max_zoom` / `sort_key`、属性値、`group_by`、`unless`、タイル属性などに使えます。

```yaml
include_when: "${num(admin_level) <= 4 and not has(maritime)}"
min_zoom: "${if(population > 100000, 8, 10)}"
attributes:
  ele_ft: "${round(meters(ele) * 3.2808399)}"
```

式の中では `defs.NAME`（名前付きの式）と `args.NAME`（スキーマ引数）も使えます。[再利用](/ja/guides/schema/#再利用-args-defs-extends)を参照してください。

## 値と変数

- **名前** はタグの値（文字列）です。`:` と `.` は `name:en` のように名前に使えます。`-` などを含むタグは `tag('ISO3166-1')` と書きます。
- **文字列** はシングルクォートかダブルクォートで囲みます。数値、`true`、`false`、`null` はリテラルです。
- **変数**（`$` で始まる名前）はフィーチャーのプロパティです。

| 変数 | 値 |
|---|---|
| `$id` | 元のフィーチャーID |
| `$kind` | `node` / `way` / `relation` / 空 |
| `$source` | ソース名 |
| `$source_layer` | ソースのレイヤー名（複数ファイルのソースでは拡張子なしのファイル名） |
| `$area` | ポリゴンの面積（平方メートル、緯度補正あり） |
| `$world_area` | ポリゴンの面積（赤道基準の Web Mercator 平方メートル、緯度補正なし） |
| `$length` | 線の長さ（メートル、緯度補正あり） |
| `$world_length` | 線の長さ（赤道基準の Web Mercator メートル、緯度補正なし） |
| `$zoom` | タイルズーム（タイル段階の式） |
| `$coord` | 点の座標キー（`collect` の `each: vertices` 用） |
| `$overlap_area` | `collect` の `each: overlaps` で集計するときの重なり面積（赤道基準の Web Mercator 平方メートル、`$world_area` と同じ単位） |
| `$closed` | 閉じている（ポリゴンとして扱える）かどうか |

値は文字列、数値、真偽値、`null` です。存在しないタグ、変換の失敗、0での除算は `null` になります。

## 演算子と真偽値

| 演算子 | 意味 |
|---|---|
| `+ - * / %` | 算術演算（および単項 `-`）。文字列は数値として解釈できれば数値として使われ、そうでなければ `null`。 |
| `< <= > >=` | 数値の比較。 |
| `== !=` | 両辺が数値として解釈できれば数値として、そうでなければ文字列として比較（`null == null` は真）。 |
| `and` / `or` / `not` | 論理演算子（`&&` / `||` / `!` も可）。 |
| `( ... )` | グループ化。 |

`null`、`false`、`0`、空文字列は偽で、それ以外は真です。

## 関数

### タグと型

| 関数 | 説明 |
|---|---|
| `tag('key')` | タグ `key` の値（`-` などを含む名前に使う） |
| `has(x)` | `x` が存在し空でなければ真 |
| `coalesce(a, b, ...)` | 最初の null でも空文字列でもない値 |
| `if(cond, then[, else])` | 条件付きの値 |
| `num(x)` | 数値に変換（解釈できなければ null） |
| `int(x)` | 整数に変換 |
| `str(x)` | 文字列に変換 |
| `bool(x)` | 真偽値に変換（`""`、`"0"`、`"false"`、`"no"` は偽） |
| `typeof(x)` | `string`、`number`、`boolean`、`null` |
| `meters(x)` | 単位付きの長さ（`m`、`km`、`mi`、`ft`、`nmi`、または `6'2"` のようなフィート・インチ表記）をメートルに変換 |
| `leading_int(x)` | 文字列の先頭の整数。例：`leading_int("A12")` は null、`leading_int("12a")` は 12 |
| `hash(x)` | 文字列の53ビット FNV-1a ハッシュ（JavaScript の数値で正確に表せる） |

### 数学

| 関数 | 説明 |
|---|---|
| `round(x)`, `floor(x)`, `ceil(x)`, `abs(x)` | 丸めと絶対値 |
| `min(a, b, ...)`, `max(a, b, ...)` | 数値引数の最小 / 最大 |
| `clamp(x, lo, hi)` | `x` を `[lo, hi]` に収める |
| `sqrt(x)`, `pow(x, y)`, `log(x)`, `ln(x)`, `log10(x)`, `log2(x)`, `exp(x)` | 累乗・平方根・対数（`log` と `ln` はどちらも自然対数） |
| `sin(x)`, `cos(x)`, `tan(x)`, `asin(x)`, `acos(x)`, `atan(x)`, `atan2(y, x)` | 三角関数 |
| `pi()`, `e()` | 定数 |

### 文字列

| 関数 | 説明 |
|---|---|
| `lower(s)`, `upper(s)` | 大文字・小文字の変換 |
| `trim(s)` | 前後の空白を除く |
| `concat(a, b, ...)` | 値を文字列として連結 |
| `replace(s, from, to)` | すべての出現を置換 |
| `starts_with(s, prefix)`, `ends_with(s, suffix)`, `contains(s, sub)` | 文字列の判定 |
| `len(s)` | 文字数（Unicode コードポイント） |
| `utf16_len(s)` | UTF-16 コードユニット数（Java の `String.length()` と同じ） |
| `in(x, a, b, ...)` | `x` が `a, b, ...` のいずれかと等しければ真（文字列として比較） |
| `split(s, sep, i)` | `s` を `sep` で分割した `i` 番目（前後の空白を除く。無ければ null） |
| `index_of(s, sub)` | `sub` の文字位置、無ければ `-1` |
| `slice(s, start[, end])` | 文字位置で部分文字列を切り出す。負の値は末尾から |
| `regex(s, 'pattern')` | 最初の一致、またはキャプチャグループがあればその1番目。一致しなければ null |

### ジオメトリ・ズーム・補間

| 関数 | 説明 |
|---|---|
| `size_zoom(px)` | 256ピクセルタイル上でフィーチャーの計測サイズ（線の長さ、ポリゴンは面積の平方根）が `px` ピクセル以上になる最小ズーム |
| `interpolate(x, x0, y0, x1, y1, ...)` | 区間の間を線形補間 |
| `interpolate_exp(base, x, x0, y0, x1, y1, ...)` | 区間の間を指数補間 |
| `step(x, y0, x1, y1, ...)` | `x < x1` なら `y0`、それ以外は `x` 以下のしきい値のうち最後のものに対応する値（MapLibre の `step` と同じ） |

### 文字種と名称

| 関数 | 説明 |
|---|---|
| `is_latin(s)` | ラテン文字だけなら真 |
| `remove_latin(s)` | ラテン文字を除く |
| `strip_accents(s)` | ダイアクリティカルマークを除く |
| `transliterate(s)` | キリル文字、ギリシャ文字、ハングル、ジョージア文字、アルメニア文字をラテン文字に転写 |
| `wikidata_name(lang)` | フィーチャーの `wikidata` タグから Wikidata 翻訳ファイルの `lang` の名称を引く |

### 日本語テキスト

スキーマに `segmenter:` が必要です。[日本語テキスト](/ja/guides/japanese-text/)を参照してください。

| 関数 | 説明 |
|---|---|
| `segment(s)` | 単語の境界に改行の機会（U+200B）を挿入 |
| `romanize(name[, reading])` | 日本語名をローマ字化（かな読みを任意で指定） |

### 結合

結合テーブルは `joins:` で定義します。テーブルと列を取る関数のうち、ジオメトリを使うものは結合に `geometry: true` が必要です。

| 関数 | 説明 |
|---|---|
| `join('table', key, 'column')` | `key` に対応する列の値 |
| `within('table', 'column')` | フィーチャーの点を含む最初のポリゴンの列の値 |
| `intersects('table', 'column'[, meters])` | フィーチャーの頂点が内側にある、または境界から `meters` 以内にある最初のポリゴンの列の値 |
| `near('table', meters, 'column'[, 'compare column', value, ...])` | フィーチャーの点から `meters` 以内にある行のうち、指定した比較列のいずれかが値と一致する（大文字小文字を無視）最初の行の列の値（比較列を省略した場合は `meters` 以内の最初の行） |

### リレーションと collect テーブル

リレーション定義は `relations:`、collect テーブルは `collect:` に書きます。定義名と値の名前は引用符付きの文字列です。

| 関数 | 説明 |
|---|---|
| `rel_count('def'[, 'condition value'])` | フィーチャーが属するこの定義のリレーション数（第2引数で指定した値が真のリレーションだけ数えることも可） |
| `rel_min('def', 'value'[, 'condition'])` | リレーション全体の数値の最小 |
| `rel_max('def', 'value'[, 'condition'])` | 数値の最大 |
| `rel_first('def', 'value'[, 'condition'])` | 最初のリレーションの値（`sort_by` 順） |
| `rel_any('def', 'value'[, 'condition'])` | いずれかのリレーションの値が真なら真 |
| `rel_list('def', 'value', 'separator'[, 'condition'])` | 重複を除いた空でない値を区切り文字で連結 |
| `rel_get('def', 'value', index[, 'condition'])` | 重複を除いた空でない値のうち `index` 番目（0始まり） |
| `agg('collect', key)` | collect テーブルの値 |
| `side('collect', 'left' \| 'right'[, meters])` | `each: relations`・`reduce: rings` の collect から、線の左または右にあるポリゴンの値（オフセット距離 `meters` のデフォルトは 10） |
