---
title: "planetore tile"
description: "Tile vector files (GeoJSON, TopoJSON, FlatGeobuf, GeoPackage, Shapefile, GeoParquet, KML, GPX, OSM, ...) directly without writing a schema. All attributes are kept"
---

Tile vector files (GeoJSON, TopoJSON, FlatGeobuf, GeoPackage, Shapefile, GeoParquet, KML, GPX, OSM, ...) directly without writing a schema. All attributes are kept

## Usage

```sh
planetore tile [OPTIONS] [FILES]...
```

## Arguments

| Argument | Description |
|---|---|
| `[FILES]...` | Input files (one layer per file, named after the file). `-` reads GeoJSON from stdin (FeatureCollection or one feature per line, e.g. piped from `ogr2ogr -f GeoJSONSeq /vsistdout/ ...`) into a layer named `stdin` |

## Options

| Option | Description |
|---|---|
| `-L, --named-layer <NAME:FILE>` | File with an explicit layer name (`NAME:FILE`; repeatable; files with the same name share one layer; tippecanoe's `-L`) |
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-o, --output <OUTPUT>` | Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`; `s3://` and `gs://` URLs also work). Not needed with `--print-schema` or `--save-schema` |
| `-l, --layer <LAYER>` | Put all files into one layer with this name (tippecanoe's `-l`) |
| `-n, --name <NAME>` | Tileset name (default: the layer name or the first file's name; tippecanoe's `-n`) |
| `-A, --attribution <ATTRIBUTION>` | Attribution in the metadata (tippecanoe's `-A`) |
| `-Z, --minzoom <MINZOOM>` | Minimum zoom (tippecanoe's `-Z`) [default: 0] |
| `-z, --maxzoom <ZOOM\|g>` | Maximum zoom. `g` guesses it from feature spacing (tippecanoe's `-z` and `-zg`; `g` reads the files one extra time) [default: 14] |
| `--bounds <BOUNDS>` | Output bounds (lon/lat west,south,east,north). Default: the whole world (tiles are only made where features exist) [alias: --bbox] |
| `--tmp-dir <TMP_DIR>` | Directory for temporary files [env: PLANETORE_TMP_DIR=] [default: system temporary directory] |
| `--threads <THREADS>` | Number of threads (default: number of CPUs) [env: PLANETORE_THREADS=] |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`) [default: gzip] |
| `--tile-type <mvt\|mlt>` | Tile format (`mvt` / `mlt`). `mlt` is MapLibre Tile (MapLibre GL JS 5.12 or later) [default: mvt] |
| `--progress-interval <SECS>` | Progress log interval in seconds; 0 disables it [default: 10] |
| `--max-tile-size <KIB>` | Maximum tile size (KiB after compression). Larger tiles are thinned to fit (not at max zoom) [default: 500] |
| `--keep-all` | Do not thin features even in oversized tiles |
| `--keep-small` | Instead of dropping lines and polygons smaller than 1 px (on a 256 px tile), keep them as 1 px segments/squares with probability proportional to length/area (total length and area are roughly preserved, so the distribution of small features like buildings stays visible at low zooms; tippecanoe's tiny polygon reduction; schema `keep_small: true`) |
| `--detect-shared-borders` | Simplify adjacent polygons along aligned shared borders (no gaps or overlaps between them; tippecanoe's `--detect-shared-borders`; layer `shared_borders` in the schema) |
| `--point-density` | Store in attribute `point_density` the number of points (including itself) within a 16 px radius of each point (tippecanoe's `--calculate-feature-density`; layer `point_density`) |
| `--visvalingam` | Simplify with Visvalingam-Whyatt instead of Douglas-Peucker (removes points whose triangle area is below the squared tolerance; tippecanoe's `--visvalingam`; layer `simplify_algorithm: visvalingam`) |
| `--simplify-only-low-zooms` | Do not simplify at max zoom (tippecanoe's `--simplify-only-low-zooms`; rule `simplify_at_max_zoom: 0`) |
| `--no-simplification-of-shared-nodes` | Simplify lines while keeping points shared with other lines, such as intersections (tippecanoe's `--no-simplification-of-shared-nodes`; layer `shared_nodes`) |
| `--no-clipping` | Do not clip features; emit them whole into every tile they touch (tippecanoe's `--no-clipping`; layer `clip: false`) |
| `--no-duplication` | Do not clip features; emit each only into the tile holding its first vertex, per zoom (tippecanoe's `--no-duplication`; layer `clip: single_tile`) |
| `-g, --gamma <GAMMA>` | Reduce points clustered within 1 px to n^(1/GAMMA) of the cluster's n points (not at max zoom; tippecanoe's `-g`; layer `gamma`) |
| `--retain-points-multiplier <N>` | With `--drop-rate`, keep this many times the points at each zoom and mark points that the 1x rate would keep with `retain_points_multiplier_first: true` (tippecanoe's `--retain-points-multiplier`; schema `drop_rate.retain_multiplier`) |
| `--order-by <ATTR>` | Sort features in a tile by this attribute, ascending (drawing order; `ATTR:desc` for descending; repeatable, earlier keys take precedence; numbers numerically, strings lexically, missing values last; tippecanoe's `--order-by`; layer `order_by`) |
| `--order-descending-by <ATTR>` | Sort features in a tile by this attribute, descending (compared after `--order-by` keys; tippecanoe's `--order-descending-by`) |
| `--order-smallest-first` | Sort features in a tile smallest first (lines by length, polygons by area; after attribute keys; tippecanoe's `--order-smallest-first`) |
| `--order-largest-first` | Sort features in a tile largest first (tippecanoe's `--order-largest-first`) |
| `--max-tile-features <N>` | Maximum features per tile (tippecanoe's `--maximum-tile-features`; unlimited by default). Tiles over it are coalesced and thinned as for the size limit |
| `--coalesce-as-needed` | When a tile is over the limit, first merge features with identical attributes into one multi-feature before thinning (geometry unchanged; also at max zoom; layer `coalesce_as_needed: true`) |
| `--drop-densest-as-needed` | When a tile is over the limit, drop points, lines and polygons from the densest areas (default: points from dense areas, lines and polygons smallest first; layer `drop_as_needed: densest`) |
| `--drop-fraction-as-needed` | When a tile is over the limit, drop a fixed fraction evenly regardless of location (`drop_as_needed: fraction`) |
| `--drop-smallest-as-needed` | When a tile is over the limit, drop the shortest lines and smallest polygons first (points by fraction; `drop_as_needed: smallest`) |
| `--coalesce-densest-as-needed` | When a tile is over the limit, instead of dropping features in dense areas, merge them into the geometry of a nearby kept feature (attributes of the kept one; layer `coalesce_as_needed: densest`) |
| `--coalesce-fraction-as-needed` | Like `--coalesce-densest-as-needed`, but merges a fixed fraction of features (`coalesce_as_needed: fraction`) |
| `--coalesce-smallest-as-needed` | Like `--coalesce-densest-as-needed`, but merges shortest lines and smallest polygons first (`coalesce_as_needed: smallest`) |
| `--fail-on-oversize` | Fail if a tile is still over the limit after coalescing and thinning (default: write it and warn) |
| `--extend-zooms-if-still-dropping` | If max-zoom tiles are over the limit, rebuild with the max zoom raised by one each time (up to z20; tippecanoe's `--extend-zooms-if-still-dropping`) |
| `--tilestats` | Add `tilestats` to the metadata (per-layer feature counts, geometry, attribute value samples and ranges; same format as tippecanoe) |
| `--tilestats-attributes-limit <N>` | Number of attributes in tilestats (default 1000; implies `--tilestats`) |
| `--tilestats-sample-values-limit <N>` | Number of distinct values counted in tilestats (default 1000) |
| `--tilestats-values-limit <N>` | Number of sample values in tilestats (default 100) |
| `--crs <CRS>` | Input CRS (`EPSG:6677`, a proj4 string, ...). Used when the file has no CRS, and overrides one if it does |
| `--cluster <PX>` | Distance within which nearby points are merged into one (px on a 256 px tile). The count goes into `point_count`. Not applied at max zoom |
| `--accumulate-attribute <NAME:OP>` | How to aggregate values of points merged by `--cluster` (`NAME:OP`, OP is `sum` / `mean` / `min` / `max` / `comma`; comma-separated or repeatable; tippecanoe's `--accumulate-attribute`) |
| `-r, --drop-rate <RATE>` | Thin points at low zooms: each zoom below `--base-zoom` keeps `1 / RATE` of the points (tippecanoe's `-r`; tippecanoe defaults to 2.5, planetore does not thin unless given) |
| `-B, --base-zoom <ZOOM>` | With `--drop-rate`, keep all points at and above this zoom (default: max zoom; tippecanoe's `-B`) |
| `--layer-from-attribute <ATTR>` | Put features into a layer named by this attribute's value (features without it go to the usual layer; OSM is not split). `tippecanoe.layer` reads GeoJSON's per-feature `{"tippecanoe": {"layer": ...}}` |
| `--generate-ids` | Build external feature IDs from the index within the file (or GeoJSON `id`) and the file index. The default ID is the in-file index, which collides with features of other files put into one layer with `-l` etc. (MapLibre feature-state distinguishes IDs per layer; tippecanoe's `--generate-ids`) |
| `--drop-lines` | With `--drop-rate`, thin lines too (positioned at their bbox center; tippecanoe's `--drop-lines`) |
| `--drop-polygons` | With `--drop-rate`, thin polygons too (tippecanoe's `--drop-polygons`) |
| `-S, --simplification <PX>` | Simplification tolerance for lines and polygons (px on a 256 px tile; default 0.1, at most 0.0625 at max zoom). 0 disables simplification (tippecanoe's `-S`) |
| `-b, --buffer <PX>` | Buffer kept outside the tile (px on a 256 px tile; default 4; tippecanoe's `-b`, whose default is 5) |
| `-y, --include <ATTRS>` | Attributes to keep (comma-separated; `*` and `?` wildcards; all if omitted) |
| `-x, --exclude <ATTRS>` | Attributes to remove (comma-separated; `*` and `?` wildcards) |
| `-T, --attribute-type <NAME:TYPE>` | Set attribute types (`NAME:TYPE`, TYPE is `string` / `int` / `float` / `bool`; comma-separated or repeatable; `*` and `?` wildcards in NAME). Values that cannot be converted are dropped (tippecanoe's `-T`) |
| `--id-attribute <NAME>` | Use this attribute's value as the feature ID (integer-like values only, including strings like `"123"`). Otherwise the source ID is used (tippecanoe's `--use-attribute-for-id`) |
| `--where <EXPR>` | Emit only features for which this expression is true (schema `${...}` expression, e.g. `rank <= 3`, `kind == 'park' and has(name)`; tippecanoe's `-j`) |
| `--print-schema` | Print the assembled schema (YAML) instead of building tiles, as a starting point to edit and pass to `planetore build`. File paths are relative to the current directory (assumes the schema is saved there) |
| `--save-schema <FILE>` | Write the assembled schema (YAML) to this file, with file paths relative to its location. Tiles are also built if `-o` is given |
| `-h, --help` | Print help |
