# Test fixtures

## sapporo.osm.pbf

OSM data around Sapporo Station (longitude 141.345–141.358, latitude 43.062–43.070).

- Source: the Hokkaido extract (`hokkaido-latest.osm.pbf` from openstreetmap.fr, downloaded on 2026-12-11)
- Made with `scripts/make_fixture.py`: the nodes in the bbox, every node of the ways that reference them, and the relations that
  reference those. It is written in ID order, with `Sort.Type_then_ID` in the header

  ```bash
  python3 scripts/make_fixture.py hokkaido-latest.osm.pbf tests/fixtures/sapporo.osm.pbf --bbox 141.345,43.062,141.358,43.070
  ```

- Contents: 10,892 nodes, 1,922 ways, 257 relations (relation members are not complete)
- Information about people that the tests do not need is removed, as in Geofabrik's public extracts: the editors (user name,
  user ID, changeset), contact tags (keys containing `phone`, `fax` or `email`, and `contact:*`) and `owner`. Versions and
  timestamps are kept.

License: © OpenStreetMap contributors, [ODbL 1.0](https://opendatacommons.org/licenses/odbl/)

## external/

Data for the external source tests: made-up features around Sapporo Station, not map data.

- `areas.geojson`: hand-written GeoJSON with a polygon with a hole, multipolygons, lines, multilines, points, multipoints,
  a GeometryCollection and a row without geometry. Attributes are strings, integers, floats, booleans and null
- `areas.fgb` / `areas.gpkg`: `areas.geojson` converted with GDAL (pyogrio). Rebuild them with `scripts/make_external_fixtures.py`
  (needs pyogrio; the FlatGeobuf is written without a spatial index because it has a row without geometry)

  ```bash
  python3 scripts/make_external_fixtures.py
  ```

- `nested.parquet`: three GeoParquet points with nested columns (a struct, a map and a list of structs, shaped like
  Overture Maps places). Rebuild it with `scripts/make_parquet_fixture.py` (needs pyarrow)
- `places.kml` / `places.kmz`: hand-written KML (Folder, ExtendedData, MultiGeometry), and the same zipped as `doc.kml` in a KMZ
- `stats.csv`: a table joined by key (the `code` column; some rows have the values of OSM `highway`)
- `points.csv`: points with longitude and latitude columns (`;`-separated, including rows without coordinates)
- `schema.yaml`: a schema that uses all of the above (OSM is `../sapporo.osm.pbf`)

## patch/

Data for the patch tests: made-up features around Sapporo Station. They are not map data and have nothing to do with real borders.

- `base.yaml`: a schema without patches (OSM buildings, roads and points; polygons and lines from `ne.geojson`; points from `landmarks.geojson`)
- `patched.yaml`: `base.yaml` with one patch (`--arg mode=drop` switches it to drop). It targets `ne` and `osm`, not `landmarks`
- `mask.geojson`: the mask, a polygon with a hole, plus a rectangle where only the `ne.geojson` polygon is (a fully covered tile)
- `ne.geojson`: a polygon covering a wide area, a line crossing the mask and running far away, and a small polygon away from the mask
- `landmarks.geojson`: points inside and outside the mask
- `insert-lines.geojson` / `insert-points.geojson`: lines and points to insert (inside the mask)

## wasm/

The WASM plugin test (`wasm_plugin_sapporo`).

- `roads.wasm`: built from [examples/wasm-plugin](../../examples/wasm-plugin) (feature generation and layer post-processing). To rebuild it:

  ```bash
  rustup target add wasm32-unknown-unknown
  (cd examples/wasm-plugin && cargo build --release --locked --target wasm32-unknown-unknown)
  cp examples/wasm-plugin/target/wasm32-unknown-unknown/release/planetore_wasm_example.wasm tests/fixtures/wasm/roads.wasm
  ```

- `schema.yaml`: a schema that makes the roads layer with `roads.wasm` (OSM is `sapporo.osm.pbf`)
