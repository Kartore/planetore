---
title: Schema guide
description: How to write a Planetore schema in YAML — sources, layers, feature rules, conditions, attributes, joins, relations, patches and post-processing.
---

A schema lists the sources and the layers made from them. Schemas can be written in YAML, JSON, JSONC or JSON5. `planetore json-schema` prints the JSON Schema of the format for completion and validation in editors (also in the repository as `planetore.schema.json`), and `planetore check` validates a schema without building it.

The [Schema reference](/reference/schema/) lists every key, type, default and description.

## A complete example

```yaml
name: planetore minimal
attribution: '&copy; OpenStreetMap contributors'
minzoom: 0
maxzoom: 14
sources:
  osm:
    type: osm                            # optional; guessed from the file extension
    path: data/hokkaido-latest.osm.pbf   # relative to the schema file
    url: https://download.geofabrik.de/asia/japan/hokkaido-latest.osm.pbf  # used by --download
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

## Top-level keys

| Key | Purpose |
|---|---|
| `name`, `description`, `attribution` | Tileset metadata. `attribution` is HTML shown on the map. |
| `minzoom`, `maxzoom` | Zoom range of the tileset. |
| `sources` | Inputs, by name. See [Sources](#sources). |
| `layers` | Layers and their feature rules. See [Layers and feature rules](#layers-and-feature-rules). |
| `joins` | Tables looked up by key with `join()` / `within()` / `near()` / `intersects()`. See [Joins](#joins). |
| `relations` | OSM relation values passed to members. See [Relations](#relations). |
| `collect` | Tables aggregated while reading. See [Collect and defer](#collect-and-defer). |
| `defs` | Named expressions, substituted into `${...}` expressions. |
| `args` | Schema arguments with defaults, overridden by `build --arg NAME=VALUE`. |
| `extends`, `remove_layers` | Build on another schema. See [Reuse](#reuse-args-defs-and-extends). |
| `output` | Output path, bounds, tile type/compression and size limits. See [Output settings](/reference/schema/output/). |
| `plugins` | Built-in Rust plugins and WASM plugins. See [Plugins](/guides/plugins/). |
| `patches` | Remove or clip features under a mask and insert replacements. See [Patches](#patches). |
| `segmenter`, `wikidata` | Japanese text processing and Wikidata name translations. See [Japanese text](/guides/japanese-text/). |

## Sources

Every source has a name, a `path` (relative to the schema file) and optionally a `type`. The type is inferred from the extension when omitted.

Supported formats: OSM PBF and OSM XML, GeoJSON (also newline-delimited) and TopoJSON, FlatGeobuf, GeoPackage, Shapefile, CSV, GeoParquet, GML, KML/KMZ and GPX. Zip archives can be read directly.

```yaml
sources:
  osm: {type: osm, path: data/hokkaido-latest.osm.pbf, url: https://download.geofabrik.de/asia/japan/hokkaido-latest.osm.pbf}
  areas: {path: data/areas.geojson}
  stats: {path: data/stats.csv}
  points: {path: data/points.csv, delimiter: ";", lon: lon, lat: lat}
  natural_earth: {path: "data/natural_earth/*.shp", optional: true}
```

Common fields:

| Field | Meaning |
|---|---|
| `type` | `osm` / `geojson` / `flatgeobuf` / `geopackage` / `shapefile` / `csv` / `geoparquet` / `gml` / `kml` / `gpx`. Inferred from the extension if omitted. |
| `path` | File path. `*` / `?` in the last component reads all matching files (external data only). |
| `url` | When the file is missing, `build --download` fetches it from here into `path`. A zip URL with a non-zip `path` is extracted so the file of the same name lands at `path`. If `path` is a pattern like `*.shp`, list URLs; each zip is extracted into `path`'s directory. |
| `optional` | Continue without reading if the file is missing. |
| `files` | When `path` is a zip, which files inside to read (paths in the zip; `*` also matches `/`). All readable files if omitted. |

External sources also accept format-specific options:

| Option | Formats | Meaning |
|---|---|---|
| `layer` | GeoPackage, TopoJSON (GeoJSON) | Table / object name |
| `crs` | all | Input CRS (used when the file does not declare one, and overrides one if it does) |
| `lon`, `lat` | CSV, GeoJSON, GeoParquet | Columns to make a point from |
| `geometry` | CSV | Column with WKT / EWKT or hex WKB / EWKB |
| `delimiter` | CSV | One-character ASCII delimiter |
| `id` | all | Integer column used as feature ID |
| `encoding` | Shapefile, CSV, GML, KML | Attribute encoding |
| `codelists` | GML | `label` (default), `code` or `both` |
| `read_bounds` | all | `tiles` (default: include features in edge tiles touching the output bounds) or `strict` (only features intersecting the output bounds' bbox) |

OSM sources (`type: osm`) accept:

| Option | Meaning |
|---|---|
| `node_store` | How node coordinates are stored: `auto` (default), `packed`, `sorted` or `sparse` |
| `multipolygons` | Assemble OSM multipolygon relations (default `true`) |

For multi-file sources (Shapefiles, a `*.shp` pattern), `$source_layer` is the file name without the extension. See [Source (`SourceDef`)](/reference/schema/sources/#sourcedef).

## Layers and feature rules

A layer has an `id` and a list of `features` rules. Each rule turns matching features of one or more sources into features of that layer.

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

### Geometry

`geometry` selects the output geometry:

| Value | Output |
|---|---|
| `point`, `line`, `polygon` | That geometry from the input |
| `label_point` | A point inside the polygon / on the line, suitable for a label |
| `centroid` | Centroid of the geometry |
| `centroid_if_convex` | Centroid for convex polygons, otherwise `label_point` |
| `innermost_point` | Point inside a polygon farthest from its edges (polylabel; `label_point` for non-polygons) |

`geometry_from: {join: table, on: key, else: label_point}` looks up the geometry from a `geometry: true` join table instead (`else` is `label_point` or `skip`, default `skip`).

### Conditions

`include_when` and `exclude_when` decide which features a rule handles. A condition can be:

- a map of tag → expected value: every key must match (AND)
- a list of conditions: any item can match (OR)
- `true` / `false` as a tag value: tag present / absent
- `any_of`, `all_of`, `not`
- a `${...}` expression (see the [Expressions guide](/guides/expressions/))

```yaml
include_when:
  highway: [motorway, trunk, primary]   # tag value is one of these
  not: {area: "yes"}                    # nested condition
exclude_when:
  - {highway: construction}             # any of these excludes
  - "${num(layer) < 0}"
```

### Zooms, order and simplification

`min_zoom`, `max_zoom` and `sort_key` accept a number, an expression or a `match`:

```yaml
min_zoom:
  match:
    - {when: {highway: motorway}, value: 5}
    - {when: {highway: primary}, value: 7}
  default: 10
```

Other rule fields:

| Field | Meaning |
|---|---|
| `id` | Tile feature ID (non-negative integer; expression or `{tag: ..., type: integer}`). Default: source ID × 10 + kind. |
| `buffer` | Buffer outside the tile in pixels (zoom table allowed). |
| `min_pixel_size` | Drop lines / polygons smaller than this many pixels (zoom table / expression allowed). |
| `keep_small` | Keep small features as segments/squares with probability proportional to size instead of dropping them. |
| `simplify_tolerance`, `simplify_at_max_zoom`, `simplify_outward_only` | Simplification settings. |
| `bbox` | Clip features to `[west, south, east, north]`. |
| `num_points_attr` | Store the vertex count after simplification in this attribute. |
| `names` | Generate `name:xx` attributes (`openmaptiles` preset or `{languages, min_zoom, name, from_relation, transliterate}`). |
| `all_attributes` | Output all source attributes (`true` or `{include, exclude, types}`). |
| `defer` | Evaluate after all sources are read (for rules using collect tables). |
| `for_each_relation` | Emit one feature per relation of this definition the feature belongs to. |

See [Feature rule (`RawRule`)](/reference/schema/layers/#rawrule) for every field.

### Attributes and values

Attributes are name → value. A value can be a constant, `{tag: key}`, `coalesce`, `match`, `join`, `{value: ..., min_zoom: ...}` or a `${...}` expression, optionally with `type` (`string` / `integer` (`int`) / `number` (`double`) / `boolean` (`bool`)) and `min_zoom`:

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

- **Constants** are written as scalars.
- **`{tag: key}`** reads a tag / attribute; `type` converts it.
- **`coalesce`** takes the first non-empty value.
- **`match`** evaluates `when` conditions in order and returns the matching `value`, or `default`.
- **`join`** looks up a column in a join table (`on` is a tag or expression; `field` is the column).
- **`${...}`** evaluates an expression. See the [Expressions guide](/guides/expressions/).
- **`all_attributes: true`** keeps every attribute of the source. Use `{include: [...], exclude: [...]}` to filter names (`*` and `?` wildcards) and `types` to set attribute types.

## Joins

A join loads a source into a lookup table by key. Use it with `{join: ...}` in attributes, `join()` / `within()` / `near()` / `intersects()` in expressions, or `geometry_from` on a rule.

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

| Field | Meaning |
|---|---|
| `source` | Source name |
| `key` | Column to index by |
| `geometry` | Also read geometries (required for `within()` / `near()` / `intersects()` / `geometry_from`) |
| `layer` | For multi-file sources, the file to read (name without extension) |

## Relations

`relations` collects OSM relation values and passes them to members. Read them with `rel_count`, `rel_min`, `rel_max`, `rel_first`, `rel_any`, `rel_list` and `rel_get`.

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

| Field | Meaning |
|---|---|
| `when` | Relation condition (same syntax as `include_when`) |
| `members` | Member types (`node`, `way`, `relation`; all when omitted) |
| `roles` | Member roles (all when omitted; no role is `""`) |
| `values` | Values to keep (name → value). `$id` is the relation ID |
| `sort_by` | Name of the value that orders `rel_first` / `rel_list` / `rel_get` |
| `name_tags` | Keep the name tags (used by `names.from_relation`) |

Use `for_each_relation: <definition>` on a rule to emit one feature per relation the feature belongs to.

## Collect and defer

`collect` builds a table while reading sources. Rules and layer filters can read it with `agg()` (and `side()` for `reduce: rings`). Mark a rule with `defer` so it is evaluated after all sources are read.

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

When a feature rule itself calls `agg()` or `side()` (for example in `include_when`, `min_zoom` or `attributes`), mark the rule with `defer: true` (or a condition) so it is evaluated after all sources are read and collected. Tile-stage `filter:` expressions run after reading, so they can call `agg()` directly using a temporary attribute (such as `_rel`, whose `_` prefix omits it from the output tiles).

| Field | Meaning |
|---|---|
| `source` | Source(s) to collect from |
| `when` | Condition for features to collect |
| `each` | How keys are chosen: `vertices`, `relations` or `overlaps` |
| `key` | Key expression (when `each` is omitted) |
| `keys_from` | `each: vertices`: keys from another source (e.g. coordinates of point features) |
| `relation` | `each: relations`: relation definition to use |
| `join` | `each: overlaps`: table to compare against (a join with `geometry: true`) |
| `match` | `each: overlaps`: only compare rows whose column matches |
| `value` | Value to collect (features with null are skipped; `1` when omitted) |
| `by` | Value compared by `min_by` / `max_by` / `representative` |
| `reduce` | `max`, `min`, `sum`, `count`, `first`, `last`, `min_by`, `max_by`, `representative`, `rings` |

## Reuse: args, defs and extends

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

- `${args.NAME}` in strings is replaced with the argument value; override with `planetore build --arg NAME=VALUE`.
- `defs.NAME` in expressions is replaced with `(expression)`.
- `extends` merges a base schema (or a list, in order). Layers with the same `id` and plugins / patches with the same `name` replace the base in place; new ones are appended. `sources`, `joins`, `relations`, `collect`, `args` and `defs` are replaced per name, `output` per field; other keys replace the base's. Use `remove_layers` to drop base layers.

## Patches

Patches remove or clip features of chosen sources inside a mask polygon, and can insert replacement features from other files in their place.

```yaml
patches:
  - name: boundaries
    targets: [natural_earth, osm]
    mask: data/mask.geojson
    mode: clip            # clip (default): keep the parts outside the mask; drop: delete the whole feature
    layers: [boundary]    # optional: only these layers
    insert: data/replacements/*.geojson
```

- `mode: clip` keeps the parts outside the mask.
- `mode: drop` deletes the whole feature, from every tile and zoom, if any part of it meets the mask.
- `insert` adds features from those files as ordinary features of the source named `name`; layer rules and plugins pick them up like any other source feature.

See [Patch (`RawPatch`)](/reference/schema/sources/#rawpatch).

## Post-processing

Layer-level post-processing runs on tiles after feature generation:

| Key | What it does |
|---|---|
| `merge_lines`, `merge_polygons` | Merge lines / polygons with identical attributes; supports length/area thresholds, tolerance, aggregation, `group_by`, `unless`, `directed`, `join`, `snap`, `nearby`, ... |
| `merge_multi` | Merge points / lines / polygons into multi-features without changing shapes |
| `label_grid` | Thin point labels with a grid, optionally setting ranks |
| `cluster` | Cluster nearby points and store the count in an attribute |
| `drop_rate` | Thin points (optionally lines / polygons) at low zooms, like tippecanoe's `--drop-rate` |
| `point_density` | Store the number of nearby points in an attribute |
| `shared_borders`, `shared_nodes` | Simplify shared polygon borders / line nodes consistently |
| `dedupe` | Remove duplicates within a tile |
| `limit` | Limit the number of features per tile or grid region |
| `remove_filled` | Remove polygons covering the whole tile |
| `coalesce_as_needed`, `drop_as_needed` | Merge or thin features when a tile exceeds size / feature limits |
| `simplify_algorithm` | `douglas_peucker` (default) or `visvalingam` |
| `tile_attributes` | Attributes computed at the tile stage (values varying with `$zoom`, aggregates after merging) |
| `order_by` | Reorder features in a tile (draw order) |
| `output_attributes` | Remove attributes not listed (`*` / `?` wildcards allowed) |
| `filter` | Condition for keeping features at the tile stage |
| `max_size`, `extent`, `gamma`, `zoom_element`, `clip` | Other tile-stage settings |

The [Merging and post-processing reference](/reference/schema/postprocessing/) lists all options. The OpenMapTiles examples in [Examples](/guides/examples/) use most of these in practice.

## Output settings

Defaults for `planetore build` options can be written in the schema under `output`:

```yaml
output:
  path: data/out.pmtiles  # .mbtiles, trailing '/' for a directory, or s3:// / gs://
  bounds: [139.3, 41.3, 146.0, 45.6]  # or "west,south,east,north" / "world"
  tile_type: mvt          # or mlt
  tile_compression: gzip  # or none
  max_tile_size: 500
  max_tile_features: 200000
  fail_on_oversize: false
  tilestats: true
```

Command-line options take precedence. See [Output settings](/reference/schema/output/).

## Validation and editor support

```bash
planetore check schema.yaml            # list sources, layers, attributes and problems
planetore check schema.yaml --json     # the same as JSON
planetore json-schema -o planetore.schema.json
```

Add the schema URL to the top of a YAML file for completion in editors that support YAML Language Server:

```yaml
# yaml-language-server: $schema=../../planetore.schema.json
```
