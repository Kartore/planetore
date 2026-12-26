---
title: "出力設定"
description: "出力パス、範囲、タイル形式と圧縮、サイズ上限、tilestats。"
---

出力パス、範囲、タイル形式と圧縮、サイズ上限、tilestats。 `planetore.schema.json` から生成。例は[スキーマガイド](/ja/guides/schema/)を参照。

<a id="rawoutput"></a>

## 出力設定 (`RawOutput`)

出力設定（`planetore build` オプションのデフォルト。指定したオプションが優先される）

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `bounds` | [RawBounds](/ja/reference/schema/output/#rawbounds) または null | — | 出力範囲：度で `[west, south, east, north]` または `"west,south,east,north"`、`world`（または `planet`）で地球全体。デフォルトは OSM PBF ヘッダーの範囲 |
| `fail_on_oversize` | boolean または null | `null` | 結合・間引きの後もタイルが上限（サイズまたはフィーチャー数）を超えていれば失敗する（デフォルト false：警告） |
| `max_tile_features` | integer または null | `null` | 1タイルあたりの最大フィーチャー数（デフォルトは無制限）。超えたタイルはサイズ上限と同様に、`coalesce_as_needed` レイヤーを結合し、`drop_as_needed` レイヤーを間引く |
| `max_tile_size` | integer または null | `null` | 最大タイルサイズ（圧縮後の KiB、デフォルト 500）。大きいタイルは `coalesce_as_needed` レイヤーの結合と `drop_as_needed` レイヤーの間引きで収める（間引きは最大ズームでは行わない） |
| `path` | string または null | `null` | 出力ファイル（スキーマファイルからの相対パス、または `s3://` / `gs://` の URL）。`-o` と同様、`.mbtiles` 拡張子なら MBTiles、末尾が `/` なら `{z}/{x}/{y}` ディレクトリに書く |
| `tile_compression` | [RawTileCompression](/ja/reference/schema/output/#rawtilecompression) または null | — | タイル圧縮（`gzip` / `none`、デフォルト `gzip`） |
| `tile_type` | [RawTileType](/ja/reference/schema/output/#rawtiletype) または null | — | タイル形式（`mvt` / `mlt`、デフォルト `mvt`） |
| `tilestats` | [RawTilestats](/ja/reference/schema/output/#rawtilestats) または null | — | メタデータに `tilestats` を書く（Mapbox tilestats 形式：レイヤーごとのフィーチャー数、ジオメトリ、属性値のサンプルと範囲。デフォルト false）。最大ズームのフィーチャーを数える |

<a id="rawbounds"></a>

## 範囲 (`RawBounds`)

**型:** number の配列 または string

<a id="rawclip"></a>

## `clip` (`RawClip`)

タイルにクリップするかどうか

**型:** boolean または [RawClipMode](/ja/reference/schema/output/#rawclipmode)

<a id="rawclipmode"></a>

## クリップのモード (`RawClipMode`)

**型:** `single_tile`

<a id="rawtilecompression"></a>

## タイル圧縮 (`RawTileCompression`)

**型:** `gzip` / `none`

<a id="rawtiletype"></a>

## タイル形式 (`RawTileType`)

**型:** `mvt` / `mlt`

<a id="rawtilestats"></a>

## `tilestats` (`RawTilestats`)

`tilestats`：`true` または上限設定

**型:** boolean または [RawTilestatsLimits](/ja/reference/schema/output/#rawtilestatslimits)

<a id="rawtilestatslimits"></a>

## tilestats の上限 (`RawTilestatsLimits`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `attributes_limit` | integer または null | `null` | 一覧する属性の数（デフォルト 1000。tippecanoe の `--tile-stats-attributes-limit`） |
| `sample_values_limit` | integer または null | `null` | 数える異なる値の数（デフォルト 1000。`count` はここで頭打ち。`--tile-stats-sample-values-limit`） |
| `values_limit` | integer または null | `null` | 一覧するサンプル値の数（デフォルト 100。`--tile-stats-values-limit`） |

<a id="rawwikidata"></a>

## `wikidata` (`RawWikidata`)

`wikidata: data/wikidata_names.json` または `{path: ..., optional: true}`

**型:** string または [RawWikidataFull](/ja/reference/schema/output/#rawwikidatafull)

<a id="rawwikidatafull"></a>

## Wikidata の設定 (`RawWikidataFull`)

| 名前 | 型 | デフォルト | 説明 |
|---|---|---|---|
| `optional` | boolean | `false` | ファイルが無いとき、警告を出して翻訳なしで続ける |
| `path` *(必須)* | string | — | 翻訳ファイル（スキーマからの相対パス） |
