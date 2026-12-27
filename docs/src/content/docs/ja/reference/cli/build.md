---
title: "planetore build"
description: "スキーマに従って PMTiles をビルドする"
---

スキーマに従って PMTiles をビルドする

## 使い方

```sh
planetore build [OPTIONS] <SCHEMA>
```

## 引数

| 引数 | 説明 |
|---|---|
| `<SCHEMA>` | スキーマ（拡張子で YAML / JSON / JSONC / JSON5 を判定）。`-` は標準入力から読む（JSON か YAML を内容から判定。相対ソースパスはカレントディレクトリ基準） |

## オプション

| オプション | 説明 |
|---|---|
| `--log-level <LEVEL>` | ログレベル（error / warn / info / debug / trace）。デフォルト：RUST_LOG、無ければ info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | ログ形式：plain（人間向け）または json（コンテナのログ収集向けに1行1 JSON オブジェクト） [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | 出力 PMTiles（拡張子が `.mbtiles` なら MBTiles、末尾が `/` なら `{z}/{x}/{y}.pbf` ディレクトリ。`s3://` と `gs://` の URL も可）。デフォルト：スキーマの `output: {path: ...}` |
| `--source <NAME=PATH>` | ソースパスを上書きする（例：--source osm=data/hokkaido.osm.pbf） |
| `--arg <NAME=VALUE>` | スキーマ引数（`args:`）の値（例：--arg area=kyushu） |
| `--area <NAME>` | Geofabrik の抽出データをスキーマの OSM ソースに使う（`hokkaido`、`japan`、`monaco` など。`planet` で地球全体）。無ければ `NAME-latest.osm.pbf` をソースのディレクトリにダウンロードする（Planetiler の `--area`） |
| `--download` | スキーマの `url` から不足しているソースファイルをダウンロードする [env: PLANETORE_DOWNLOAD=] |
| `--omit-empty-layers` | フィーチャーの無いレイヤーをメタデータ（vector_layers）から省く（Planetiler と同様。`tile` は常にこれを行う） |
| `--wikidata <FILE>` | Wikidata の名称翻訳（`planetore wikidata` が作る。Planetiler の `wikidata_names.json` も可）。OSM の `wikidata` タグの翻訳を使って、タグに無い `name:xx` を埋める（name_en などは変わらない） |
| `--tmp-dir <TMP_DIR>` | 一時ファイルのディレクトリ（ローカル NVMe 推奨） [env: PLANETORE_TMP_DIR=] [default: システムの一時ディレクトリ] |
| `--sort-chunk-size <SORT_CHUNK_SIZE>` | 外部ソートのチャンク1つのサイズ（例：512M、2G、1.5GiB）。メモリにはこの約2倍が載る（メモリに余裕があれば3倍）。`auto` は空きメモリの 1/8（64M〜1G） [env: PLANETORE_SORT_CHUNK_SIZE=] [default: auto] |
| `--sort-memory <SORT_MEMORY>` | ソート済みチャンクを一時ファイルではなくメモリに保持する量（例：8G。0 ですべてのチャンクをファイルに書く）。`auto` は、利用可能なメモリからノードストアのページキャッシュと全メモリの 1/8 を引いた分に収まる間、各チャンクを保持する（macOS など利用可能メモリが不明な場合は全メモリの 1/4 まで） [env: PLANETORE_SORT_MEMORY=] [default: auto] |
| `--encode-memory <ENCODE_MEMORY>` | 書き込み前に先読みするタイルバッチのレコード量の上限（例：4G）。タイルは順に書かれるので、多くすると遅いタイルを越えてスレッドが先へ進めるが、メモリに多く載る。`auto` はスレッドあたり 16 MiB、最低 256 MiB [env: PLANETORE_ENCODE_MEMORY=] [default: auto] |
| `--threads <THREADS>` | スレッド数（デフォルト：CPU 数） [env: PLANETORE_THREADS=] |
| `--node-store <NODE_STORE>` | ノード座標の保存方法（auto / packed / sorted / sparse） [default: auto] |
| `--minzoom <MINZOOM>` | 最小ズームを上書きする |
| `--maxzoom <MAXZOOM>` | 最大ズームを上書きする |
| `--bounds <BOUNDS>` | 出力範囲（経緯度 west,south,east,north。例：--bounds 139.5,35.5,140.0,35.9）。デフォルト：スキーマの `output: {bounds: ...}`、無ければ OSM PBF ヘッダーの範囲、無ければ全フィーチャーの範囲。`world` で地球全体 [env: PLANETORE_BOUNDS=] [alias: --bbox] |
| `--polygon <FILE>` | このポリゴンに接するタイルだけを出力する（Osmosis の .poly または GeoJSON などのベクターファイル）。Geofabrik の抽出データでは、同じ名前の .poly を渡すと抽出範囲外のタイルを飛ばせる |
| `--part <PART>` | N 個のうち K 番目（1始まり）のパートだけをビルドする（例：--part 2/4）。各ズームのタイルを Hilbert 順で z10 タイル1つ分のブロックに分割し、パートに順番に割り当てる。パートファイルは `planetore merge` で結合する |
| `--explain <IDS>` | 指定したフィーチャーだけを処理し、どのルールまたはプラグインがどのレイヤー・ズーム・属性で出力したか表示する（`w123` / `way/123` / `n1` / `r5`、任意の種別なら `123`。カンマ区切りまたは繰り返し指定）。出力タイルにはこれらのフィーチャーだけが入る |
| `--stats-json <STATS_JSON>` | 最終統計を JSON としても書き出す |
| `--only-layers <LAYERS>` | これらのレイヤーだけをビルドする（カンマ区切り。スキーマの調整用） |
| `--exclude-layers <LAYERS>` | これらのレイヤーを飛ばす（カンマ区切り） |
| `--progress-interval <SECS>` | 進捗ログの間隔（秒）。0 で無効 [default: 10] |
| `--tile-compression <gzip\|none>` | タイル圧縮（`gzip` / `none`。デフォルトは gzip またはスキーマの `output: {tile_compression: ...}`）。`none` は `Content-Encoding` を設定できないホスト用（MBTiles は gzip のみ） |
| `--tile-type <mvt\|mlt>` | タイル形式（`mvt` / `mlt`。デフォルトは mvt またはスキーマの `output: {tile_type: ...}`）。`mlt` は MapLibre Tile（ソースに `"encoding": "mlt"` を付けた MapLibre GL JS 5.12+ で読める）。タイルはまず MVT としてエンコードし、その後変換する |
| `--max-tile-size <KIB>` | 最大タイルサイズ（圧縮後の KiB。デフォルトは 500 またはスキーマの `output: {max_tile_size: ...}`）。大きいタイルは `coalesce_as_needed` レイヤーの結合と `drop_as_needed` レイヤーの間引きで収める（間引きは最大ズームでは行わない） |
| `--max-tile-features <N>` | 1タイルあたりの最大フィーチャー数（デフォルトは無制限、またはスキーマの `output: {max_tile_features: ...}`）。超えたタイルはサイズ上限と同様に、`coalesce_as_needed` レイヤーを結合し、`drop_as_needed` レイヤーを間引く |
| `--fail-on-oversize` | 結合・間引きの後もタイルが上限（サイズまたはフィーチャー数）を超えていれば失敗する（デフォルトは書き出して警告。スキーマ `output: {fail_on_oversize: true}`） |
| `--tilestats` | メタデータに `tilestats` を追加する（Mapbox tilestats 形式：レイヤーごとのフィーチャー数、ジオメトリ、属性値のサンプルと範囲）。最大ズームのタイルのフィーチャーを数える（スキーマ `output: {tilestats: true}`） |
| `--tilestats-attributes-limit <N>` | tilestats に入れる属性数（デフォルト 1000。`--tilestats` を含意する。tippecanoe の `--tile-stats-attributes-limit`） |
| `--tilestats-sample-values-limit <N>` | tilestats で数える異なる値の数（デフォルト 1000。`count` はここで飽和する。`--tile-stats-sample-values-limit`） |
| `--tilestats-values-limit <N>` | tilestats のサンプル値の数（デフォルト 100。`--tile-stats-values-limit`） |
| `--watch` | ビルド後、スキーマ（およびそのディレクトリ内のファイル）とソースファイルを監視し、変更のたびに再ビルドする（Ctrl-C で停止）。`planetore serve` と併用すると、保存のたびに地図へ新しいタイルが表示される |
| `--download-only` | 不足しているソースファイル（と辞書）をダウンロードしてビルドせず終了する（コンテナで取得処理を分ける場合用） [env: PLANETORE_DOWNLOAD_ONLY=] |
| `--offline` | ネットワークを使わない：ソースファイルが無い場合やソースが URL の場合は失敗する（エアギャップ向け。--download とは併用不可） [env: PLANETORE_OFFLINE=] |
| `--dry-run` | スキーマと入力を検証し、何をビルドするか（ソース、レイヤー、ズーム、不足ファイル、推定ディスク使用量）を表示して終了する。ダウンロードやタイルの書き込みはしない [env: PLANETORE_DRY_RUN=] |
| `--incremental` | スキーマ、すべての入力ファイル、出力に影響するすべてのオプションが前回のビルドから変わっていなければビルドを省略する（状態はデフォルトでマニフェストファイル `<output>.manifest.json` に保存）。変更がある場合は、再ビルド前に変更された入力をログに出す |
| `--manifest <FILE>` | ビルドマニフェスト（入力のフィンガープリント、オプション、出力、統計）をこのファイルに書き出す。`--incremental` で暗黙に有効になり、デフォルトは `<output>.manifest.json` |
| `--verify-inputs` | インクリメンタルビルドの確認時に、サイズと更新時刻がマニフェストと一致してもすべての入力を再ハッシュする（mtime が信頼できないボリュームやアーカイブ用） [env: PLANETORE_VERIFY_INPUTS=] |
| `-h, --help` | ヘルプを表示する |
