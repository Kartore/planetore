---
title: Examples
description: Example schemas, plugins and viewers included in the repository.
---

| Example | |
|---|---|
| [examples/minimal](https://github.com/Kartore/planetore/tree/main/examples/minimal) | One `roads` layer from OSM, and a MapLibre viewer page |
| [examples/openmaptiles-schema](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-schema) | OpenMapTiles 3.x (16 layers), written in schema YAML only |
| [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) | OpenMapTiles 3.x (16 layers) as a Rust plugin, ported from planetiler-openmaptiles |
| [examples/wasm-plugin](https://github.com/Kartore/planetore/tree/main/examples/wasm-plugin) | A WASM plugin for roads (feature generation and post-processing) |

Both OpenMapTiles examples download their other inputs with `--download`: Natural Earth, the water polygons, the lake centerlines and, for the schema-only example, the Sudachi dictionary. Maps that use their tiles must credit "© OpenMapTiles" and "© OpenStreetMap contributors". The schemas already put this credit in the tileset's attribution.

## minimal

The smallest schema: OSM roads (`highway=*`) in a single `roads` layer.

```bash
planetore build examples/minimal/schema.yaml --download -o examples/minimal/data/minimal.pmtiles
```

- `--download` fetches the Hokkaido extract from Geofabrik (the schema's `url`) into `examples/minimal/data/` if it is missing
- Use `--source osm=PATH` to read another PBF
- Look inside: `planetore inspect examples/minimal/data/minimal.pmtiles` (add `--tile 14/14625/6016` to print the features of one tile as JSON)
- View it: `planetore serve examples/minimal/data/minimal.pmtiles`

`examples/minimal/index.html` is a standalone viewer page (MapLibre GL JS 5 and pmtiles 4 from unpkg). It shows `data/minimal.pmtiles` by default; use `?file=data/other.pmtiles` to show another file. Click a road to see its attributes, and the view is kept in the URL as `#zoom/lat/lon`.

![Hokkaido, z6](../../../../images/minimal-z6.jpg)

The `roads` layer (lines):

| Attribute | Type | Content | Zooms |
|---|---|---|---|
| `class` | String | value of `highway` | all |
| `name` | String | `name:ja`, else `name` | 12 and above |
| `ref` | String | route number | all |
| `oneway` | Boolean | one-way road | 14 |
| `layer` | Number | `layer` tag | all |
| `brunnel` | String | `bridge` / `tunnel` | all |

The first zoom of each road class is set by `min_zoom` in `schema.yaml` (motorways and trunk roads from 5, primary roads from 7, ...).

## openmaptiles-schema

OpenMapTiles (OMT) compatible tiles made with a schema YAML only ([openmaptiles.yaml](https://github.com/Kartore/planetore/blob/main/examples/openmaptiles-schema/openmaptiles.yaml)), without plugins. All 16 layers of OMT 3.x are produced using schema features only: expressions, relations, joins, label thinning, line and polygon merging, and so on. [examples/openmaptiles-plugin](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin) makes the same layers with a Rust plugin.

```bash
planetore build examples/openmaptiles-schema/openmaptiles.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-schema/data/openmaptiles.pmtiles
```

- The inputs are the 22 Natural Earth tables (Shapefile zips, extracted), the water polygons (osmdata.openstreetmap.de, a zip of about 900 MB, extracted), the lake centerlines (GeoParquet distributed by Planetiler, about 70 MB) and the Sudachi dictionary for label line breaks (a PyPI wheel, 77 MB)
- The water polygons cover the whole world. With a regional PBF, limit the area with `--bounds`, or ocean tiles are made for the whole world
- The lake centerlines are optional (`optional: true`). Without them, lake names are placed as points instead of along lines
- To drop layers or change attributes, write your own schema that builds on this one with `extends`

When the Sudachi dictionary is present, the names of point labels (place / poi / water_name / mountain_peak / aerodrome_label / park) get line-break hints (U+200B) at word boundaries (`segmenter` in the schema). To fetch only the dictionary:

```bash
planetore dict download sudachidict-core examples/openmaptiles-schema/data/sudachi/system.dic
```

`readings` for `segmenter` are made with:

```bash
planetore readings examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-schema/data/readings.tsv
```

Romanization (`romanize`) is commented out in the schema. When enabled, it puts romanized Japanese names in `name:latin` and `name_int` where there is no English name.

### Comparison with the plugin version

Without the Sudachi dictionary, this schema produces the same 16 layers and features as the [plugin version](https://github.com/Kartore/planetore/tree/main/examples/openmaptiles-plugin), apart from attribute ordering. The `openmaptiles_yaml_matches_plugin` test in `crates/cli/tests/golden.rs` checks that every tile matches on the Sapporo Station fixture (`tests/fixtures/sapporo.osm.pbf`).

What the plugin does after reading OSM is expressed using the schema's `collect` (tables gathered while reading), `defer` (rules evaluated after reading) and layer `filter`:

| Layer | Processing | YAML version |
|---|---|---|
| boundary | the countries on each side of a border (`adm0_l` / `adm0_r`) | polygons made by joining the ways of country relations (`reduce: rings`), looked up with `side` |
| transportation_name | the class of a motorway junction is the highest class of the roads through its node | highest class per road vertex coordinate (`each: vertices`), looked up by the junction's `$coord` |
| waterway | rivers at z6–8 are chosen by the total length of the relation's members | total length per relation (`each: relations`, `reduce: sum`), compared in the layer `filter` |
| water | Natural Earth lakes get the ID of the overlapping OSM lake | overlapping OSM lakes from the lake table (`each: overlaps`, `reduce: max_by`) |
| poi | one stop of each group of the same stop is chosen as the representative and gets `agg_stop` | representative per group (`reduce: representative`) |

Known limitation: the road networks of the UK and Ireland (`gb-*` / `ie-*`) in `transportation` and `transportation_name` are not included in the YAML version (only North American road networks are).

## openmaptiles-plugin

A Rust plugin (`planetore-openmaptiles`) that makes OpenMapTiles (OMT) compatible tiles, and the schema that uses it. It produces all 16 layers of OMT 3.x, and existing OMT styles work with the output unchanged.

- `aeroway` is simple, so it is written in the schema YAML (`schema.yaml`)
- The other 15 layers are written in the plugin (`src/layers/`, one file per layer), ported from `layers/*.java` of `openmaptiles/planetiler-openmaptiles`
- `examples/openmaptiles-schema` makes the same 16 layers with schema YAML only

```bash
planetore build examples/openmaptiles-plugin/schema.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-plugin/data/openmaptiles.pmtiles
```

To view the tiles with a style:

```bash
planetore serve examples/openmaptiles-plugin/data/openmaptiles.pmtiles --style style.json
```

### Plugin settings

Write them under `plugins:` in the schema.

```yaml
plugins:
  - name: openmaptiles
    sources: [natural_earth, water_polygons, lake_centerlines, osm]  # read in this order
    # layers: [water, transportation]       # layers to produce (default: all)
    # exclude_layers: [housenumber]          # layers to leave out
    # languages: [en, ja, ja-Latn]           # languages of name:xx (default: OMT's list)
    # source_roles: {osm: osm, ...}          # map custom source names to plugin roles
    # building_merge_z13: true               # the rest have the same names and defaults as planetiler-openmaptiles
```

| Setting | Default | Meaning |
|---|---|---|
| `building_merge_z13` | `true` | Merge neighbouring buildings at z13 (`false` is faster, keeping z13 buildings detailed) |
| `building_hide_outlines_with_parts` | `false` | Set `hide_3d: true` on building outlines mostly covered (more than 50%) by `building:part`s |
| `boundary_country_names` | `true` | Add `adm0_l` / `adm0_r` (the countries on the left and right) to country borders |
| `boundary_osm_only` | `false` | Take country borders and boundaries of admin_level 4 and below from OSM at low zooms too (from z0), without Natural Earth |
| `transportation_z13_paths` | `false` | Show minor paths (path, track, ...) from z13 whether they have a name or not |
| `transportation_name_brunnel` | `false` | Add `brunnel` to transportation_name (not on lines shorter than 3 pixels; lines merge less) |
| `transportation_name_size_for_shield` | `false` | Keep lines with a `ref` if they are at least 6 pixels long, whatever the length of the name (for styles with route shields) |
| `transportation_name_limit_merge` | `false` | Do not merge lines of different route relations (such as the two directions of a road), or ramps with other lines |
| `transportation_name_minor_refs` | `false` | Without a `ref`, also use the `ref` of route relations whose network is unknown |
| `transliterate` | `false` | Without a Latin name, transliterate Cyrillic, Greek, Hangul and other scripts into `name:latin` and `name_int` (Planetiler's `--transliterate`) |

- Natural Earth tables are named by their file names without the extension (`ne_10m_lakes` and so on)
- Sources are read in the order of `sources`. Natural Earth lakes are read before OSM lakes and matched by name and position

### Differences from Planetiler

- **Deterministic ordering**: in Planetiler, features with the same `sort_key` and route relations of the same rank follow parallel read order. Planetore orders them by ID so builds are deterministic, which can swap `poi` ranks among ties or change tie-breaking for overlapping route relations.
- **One-way roads** (`transportation` at z12–13): Planetiler does not merge one-way roads. Planetore merges them where direction is preserved (one line ends where another starts with no other incident lines), keeping total length while reducing feature count.
- **Polygon merging** (`landuse` at z12 and below, `building` at z13): nearby polygons are buffered, unioned and shrunk back as in Planetiler, then simplified with a 0.1-pixel tolerance.
- **Wikidata translations**: Planetiler's `--fetch-wikidata` / `--use-wikidata` correspond to `planetore wikidata` and `build --wikidata FILE`. The `wikidata_names.json` format is compatible. Both are off by default.
- **Transliteration** (`transliterate: true`): Planetiler uses ICU's `Any-Latin`. Planetore transliterates Cyrillic, Greek, Hangul, Georgian and Armenian with map-friendly romanization systems and leaves Japanese names unchanged (the schema version can romanize Japanese with `romanize`). Both are off by default.

## wasm-plugin

`examples/wasm-plugin` is a WASM plugin that emits OSM roads into the `roads` layer and keeps `name` only on the longest line with that name in a tile (layer post-processing).

```bash
cd examples/wasm-plugin
cargo build --release --target wasm32-unknown-unknown
```

The built module is `target/wasm32-unknown-unknown/release/planetore_wasm_example.wasm`. See [Plugins](/guides/plugins/#wasm-plugins) for the protocol and schema settings.
