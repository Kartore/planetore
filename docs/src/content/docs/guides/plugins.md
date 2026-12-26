---
title: Plugins
description: Extend Planetore with Rust plugins compiled into the binary or WASM plugins loaded at run time.
---

Plugins can be used at three levels:

1. **Schema YAML** covers most layers.
2. **Rust plugins** implement the `planetore_core::Plugin` trait and are compiled into the CLI. They are registered in `make_plugin` in [crates/cli/src/main.rs](https://github.com/Kartore/planetore/blob/main/crates/cli/src/main.rs). The trait has hooks for relation preprocessing, feature generation, the end of a source, patches, layer post-processing, tile post-processing and morphological analyzers. See [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin).
3. **WASM plugins** are `wasm32-unknown-unknown` modules run with [wasmi](https://github.com/wasmi-labs/wasmi). They can be swapped without rebuilding Planetore and can be written in any language. They handle feature generation and, optionally, layer and tile post-processing, exchanging JSON with Planetore. The protocol is described in [crates/wasm/src/lib.rs](https://github.com/Kartore/planetore/blob/main/crates/wasm/src/lib.rs), and an example written in Rust is in [examples/wasm-plugin](https://github.com/Kartore/planetore/tree/main/examples/wasm-plugin).

```yaml
plugins:
  - name: openmaptiles                  # a Rust plugin
    sources: [natural_earth, water_polygons, osm]
  - name: roads                         # a WASM plugin
    wasm: plugins/roads.wasm
    sources: [osm]
    keys: [highway]
    layers:
      - {id: roads, min_zoom: 4, max_zoom: 14}
```

Building the CLI with `--no-default-features` leaves out WASM plugins and object storage outputs.

## Rust plugins

A Rust plugin implements `planetore_core::Plugin`. The main hooks are:

| Hook | Purpose |
|---|---|
| `wants_relations`, `preprocess_relation` | Relation preprocessing (OSM first pass) |
| `source_min_zoom` | Lowest zoom a source emits features at (expands `--bounds` read area for edge tiles) |
| `process_feature` | Emit features from an input feature |
| `finish_source` | Emit features after a source has been fully read |
| `finish_all` | Emit features after all sources are read |
| `patch_targets`, `patch_checks`, `patch_keep`, `patch_touches`, `patch_tile` | Patches |
| `postprocess_layer`, `postprocess_tile` | Layer / tile post-processing |
| `fill_tiles_ignore_position` | Allow filled rectangle tiles (e.g. ocean) to reuse one post-processed result |
| `tokenizer` | Morphological analyzer for `segmenter: {engine: NAME}` |
| `explain` | Explain output for `build --explain` |

Settings written under `plugins:` in the schema are passed to the plugin as its config (`name` and `sources` are common). The OpenMapTiles plugin example is the reference implementation; its README documents every setting.

## WASM plugins

WASM modules have no imports and export `memory` plus:

| Export | Required | Purpose |
|---|---|---|
| `planetore_alloc(len: i32) -> i32` | yes | Return a buffer where the host writes `len` bytes of input |
| `planetore_process(ptr: i32, len: i32) -> i64` | yes | Take one input feature (UTF-8 JSON) and return an array of output features, or 0 for none |
| `planetore_init(ptr: i32, len: i32)` | no | Receive the `config` JSON once per instance |
| `planetore_postprocess(ptr: i32, len: i32) -> i64` | no | Layer post-processing for one module layer in one tile |
| `planetore_postprocess_tile(ptr: i32, len: i32) -> i64` | no | Tile post-processing across the module's layers |

A returned buffer is encoded as `(ptr << 32) | len`; 0 means no output. The returned memory must stay unchanged until the next call into the module.

### Feature generation

Input:

```json
{
  "source": "osm", "source_layer": null, "kind": "way", "id": 123,
  "geometry": ["line"], "tags": {"highway": "primary", "name": "Route 5"}
}
```

`kind` is `node` / `way` / `relation` / `other`; `geometry` lists the shapes the feature can become (`point` / `line` / `polygon`).

Output (everything except `layer` and `geometry` is optional):

```json
[{
  "layer": "roads", "geometry": "line", "min_zoom": 6, "max_zoom": 14,
  "sort_key": 3, "attrs": {"class": "primary", "lanes": 2},
  "buffer": 4, "min_size": 1, "tolerance": 0.1
}]
```

`geometry` accepts the same values as schema rules: `point` / `line` / `polygon` / `label_point` / `centroid` / `centroid_if_convex` / `innermost_point`. A single feature object may also be returned instead of an array; `min_zoom` defaults to 0 and `max_zoom` to 14.

### Layer post-processing

Input:

```json
{
  "tile": {"z": 14, "x": 14552, "y": 6141}, "layer": "roads", "extent": 4096,
  "features": [
    {"id": 1232, "sort_key": 3, "attrs": {"class": "primary"},
     "geometry": {"type": "line", "coordinates": [[[0, 0], [10, 20]]]}}
  ]
}
```

Coordinates are integer tile coordinates (0 at top-left, `extent` at bottom-right; the buffer is negative or beyond `extent`). `coordinates` is an array of points for `point`, of lines (point arrays) for `line`, and of polygons (ring arrays, exterior first) for `polygon`. Return an array of features of the same form (or `{"features": [...]}`), drawn in array order (`id` and `sort_key` default to 0). Invalid output leaves that layer of that tile unchanged and logs a warning.

### Tile post-processing

After all layer post-processing, the module's non-empty layers of one tile are passed together, for work across layers (e.g. dropping POI labels that overlap road names):

```json
{
  "tile": {"z": 14, "x": 14552, "y": 6141}, "extent": 4096,
  "layers": [
    {"name": "roads", "features": []},
    {"name": "labels", "features": []}
  ]
}
```

Return `{"layers": [...]}` (or an array of layers) to replace the features of the listed layers; an empty array clears a layer, and you can also output features for a module layer that was empty and absent from the input. Unlisted layers are unchanged.

### Schema settings

```yaml
plugins:
  - name: roads
    wasm: plugins/roads.wasm      # relative to the schema file
    sources: [osm]                # only features from these sources (all if omitted)
    keys: [highway]               # only features with any of these tags (all if omitted)
    # keys: {highway: [motorway, trunk], railway: true}
    layers:                       # layers the module writes to
      - {id: roads, min_zoom: 4, max_zoom: 14}
    exclude_layers: []            # layers not built
    config: {min_zoom: 4}         # passed as JSON to planetore_init (optional)
```

See the schema reference for [Plugins](/reference/schema/#plugins).
