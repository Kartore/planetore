---
title: プラグイン
description: バイナリに組み込む Rust プラグインと、実行時に読み込む WASM プラグインで Planetore を拡張します。
---

プラグインは3つのレベルで使えます。

1. **スキーマ YAML** — ほとんどのレイヤーはこれで書けます。
2. **Rust プラグイン** — `planetore_core::Plugin` トレイトを実装し、CLI に組み込まれます。[crates/cli/src/main.rs](https://github.com/Kartore/planetore/blob/main/crates/cli/src/main.rs) の `make_plugin` に登録します。リレーションの前処理、フィーチャー生成、ソース終了時、パッチ、レイヤー後処理、タイル後処理、形態素解析のフックがあります。[examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) を参照してください。
3. **WASM プラグイン** — `wasm32-unknown-unknown` 向けのモジュールを [wasmi](https://github.com/wasmi-labs/wasmi) で実行します。Planetore をビルドし直さずに差し替えられ、どの言語でも書けます。フィーチャー生成と、任意でレイヤー・タイルの後処理を担当し、Planetore と JSON をやり取りします。プロトコルは [crates/wasm/src/lib.rs](https://github.com/Kartore/planetore/blob/main/crates/wasm/src/lib.rs)、Rust の例は [examples/wasm-plugin](https://github.com/Kartore/planetore/tree/main/examples/wasm-plugin) にあります。

```yaml
plugins:
  - name: openmaptiles                  # Rust プラグイン
    sources: [natural_earth, water_polygons, osm]
  - name: roads                         # WASM プラグイン
    wasm: plugins/roads.wasm
    sources: [osm]
    keys: [highway]
    layers:
      - {id: roads, min_zoom: 4, max_zoom: 14}
```

CLI を `--no-default-features` でビルドすると、WASM プラグインとオブジェクトストレージ出力が除かれます。

## Rust プラグイン

Rust プラグインは `planetore_core::Plugin` を実装します。主なフックは次のとおりです。

| フック | 役割 |
|---|---|
| `wants_relations`, `preprocess_relation` | リレーションの前処理（OSM の1パス目） |
| `source_min_zoom` | そのソースがフィーチャーを出力する最小ズーム（端のタイル用に `--bounds` の読み込み範囲を広げる） |
| `process_feature` | 入力フィーチャーからフィーチャーを出力 |
| `finish_source` | ソースを読み終えた後にフィーチャーを出力 |
| `finish_all` | 全ソースを読み終えた後にフィーチャーを出力 |
| `patch_targets`, `patch_checks`, `patch_keep`, `patch_touches`, `patch_tile` | パッチ |
| `postprocess_layer`, `postprocess_tile` | レイヤー / タイルの後処理 |
| `fill_tiles_ignore_position` | 全面が矩形のタイル（海など）で1つの後処理結果を再利用できるようにする |
| `tokenizer` | `segmenter: {engine: NAME}` の形態素解析器 |
| `explain` | `build --explain` の説明出力 |

スキーマの `plugins:` に書いた設定はプラグインの設定として渡されます（`name` と `sources` は共通）。OpenMapTiles プラグインのサンプルがリファレンス実装で、README に全設定が載っています。

## WASM プラグイン

WASM モジュールはインポートを持たず、`memory` と次の関数をエクスポートします。

| エクスポート | 必須 | 役割 |
|---|---|---|
| `planetore_alloc(len: i32) -> i32` | 必須 | ホストが `len` バイトの入力（UTF-8 JSON）を書き込むバッファーを返す |
| `planetore_process(ptr: i32, len: i32) -> i64` | 必須 | 入力フィーチャー1つを受け取り、出力フィーチャーの配列を返す（無ければ 0） |
| `planetore_init(ptr: i32, len: i32)` | 任意 | インスタンスごとに1回、`config` の JSON を受け取る |
| `planetore_postprocess(ptr: i32, len: i32) -> i64` | 任意 | このモジュールが担当する1レイヤーについて、1タイル分のフィーチャーを後処理する |
| `planetore_postprocess_tile(ptr: i32, len: i32) -> i64` | 任意 | モジュールのレイヤーをまたいで1タイルを後処理する |

返すバッファーは `(ptr << 32) | len` で表し、0 は出力なしを意味します。返したメモリは次にモジュールを呼ぶまで変更してはいけません。

### フィーチャー生成

入力：

```json
{
  "source": "osm", "source_layer": null, "kind": "way", "id": 123,
  "geometry": ["line"], "tags": {"highway": "primary", "name": "Route 5"}
}
```

`kind` は `node` / `way` / `relation` / `other`、`geometry` はそのフィーチャーがなりうる形（`point` / `line` / `polygon`）のリストです。

出力（`layer` と `geometry` 以外は任意）：

```json
[{
  "layer": "roads", "geometry": "line", "min_zoom": 6, "max_zoom": 14,
  "sort_key": 3, "attrs": {"class": "primary", "lanes": 2},
  "buffer": 4, "min_size": 1, "tolerance": 0.1
}]
```

`geometry` はスキーマのルールと同じ値を使えます：`point` / `line` / `polygon` / `label_point` / `centroid` / `centroid_if_convex` / `innermost_point`。配列の代わりに単一のフィーチャーオブジェクトを返すこともできます。`min_zoom` のデフォルトは 0、`max_zoom` は 14 です。

### レイヤー後処理

入力：

```json
{
  "tile": {"z": 14, "x": 14552, "y": 6141}, "layer": "roads", "extent": 4096,
  "features": [
    {"id": 1232, "sort_key": 3, "attrs": {"class": "primary"},
     "geometry": {"type": "line", "coordinates": [[[0, 0], [10, 20]]]}}
  ]
}
```

座標は整数のタイル座標です（左上が 0、右下が `extent`。バッファーは負または `extent` 超）。`coordinates` は `point` なら点の配列、`line` なら線（点配列）の配列、`polygon` ならポリゴン（リング配列、外周が先頭）の配列です。同じ形のフィーチャーの配列（または `{"features": [...]}`）を返すと、配列順に描画されます（`id` と `sort_key` のデフォルトは 0）。不正な出力はそのタイルのそのレイヤーを変更せず、警告をログに出します。

### タイル後処理

すべてのレイヤー後処理の後、モジュールの空でないレイヤーが1タイル分まとめて渡されます。レイヤーをまたぐ処理（道路名と重なる POI ラベルを消すなど）に使えます。

```json
{
  "tile": {"z": 14, "x": 14552, "y": 6141}, "extent": 4096,
  "layers": [
    {"name": "roads", "features": []},
    {"name": "labels", "features": []}
  ]
}
```

`{"layers": [...]}`（またはレイヤーの配列）を返すと、挙げたレイヤーのフィーチャーが置き換わります。空配列を返すとそのレイヤーを空にでき、入力に含まれていなかったこのモジュールのレイヤーに出力を追加することもできます。挙げなかったレイヤーは変わりません。

### スキーマ設定

```yaml
plugins:
  - name: roads
    wasm: plugins/roads.wasm      # スキーマファイルからの相対パス
    sources: [osm]                # このソースのフィーチャーだけ（省略時はすべて）
    keys: [highway]               # いずれかのタグがあるフィーチャーだけ（省略時はすべて）
    # keys: {highway: [motorway, trunk], railway: true}
    layers:                       # モジュールが書き込むレイヤー
      - {id: roads, min_zoom: 4, max_zoom: 14}
    exclude_layers: []            # ビルドしないレイヤー
    config: {min_zoom: 4}         # planetore_init に JSON で渡す（任意）
```

スキーマリファレンスの [Plugins](/ja/reference/schema/#plugins) も参照してください。
