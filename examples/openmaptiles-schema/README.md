# examples/openmaptiles-schema

OpenMapTiles (OMT) compatible tiles made with a schema YAML only ([openmaptiles.yaml](openmaptiles.yaml)), without plugins.
All 16 layers of OMT 3.x are produced using schema features only: expressions, relations, joins, label thinning,
line and polygon merging, and so on. [examples/openmaptiles-plugin](../openmaptiles-plugin/) makes the same layers with a Rust
plugin.

## Usage

```bash
planetore build examples/openmaptiles-schema/openmaptiles.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-schema/data/openmaptiles.pmtiles
```

- `--download` fetches missing inputs from the schema's `url`s into `data/`, as Planetiler's `--download` does. Later runs
  reuse them. The inputs are the 22 Natural Earth tables (Shapefile zips, extracted), the water polygons
  (osmdata.openstreetmap.de, a zip of about 900 MB, extracted), the lake centerlines (GeoParquet distributed by Planetiler,
  about 70 MB) and the Sudachi dictionary for label line breaks (a PyPI wheel, 77 MB)
- The water polygons cover the whole world. With a regional PBF, limit the area with `--bounds`, or ocean tiles are made for the
  whole world
- The lake centerlines are optional (`optional: true`). Without them, lake names are placed as points instead of along lines
- Without `--source osm=...`, the OSM PBF is also fetched from the schema's `url` (the Geofabrik Hokkaido extract)
- To drop layers or change attributes, write your own schema that builds on this one with `extends`

When the Sudachi dictionary is present, the names of point labels (place / poi / water_name / mountain_peak / aerodrome_label /
park) get line-break hints (U+200B) at word boundaries (`segmenter` in the schema). The dictionary (SudachiDict core,
Apache-2.0, 77 MB) is fetched into `data/sudachi/` by `--download` above (`download: sudachidict-core` in `segmenter`).
Without it, names are not split. To fetch only the dictionary:

```bash
planetore dict download sudachidict-core examples/openmaptiles-schema/data/sudachi/system.dic
```

`readings` (pairs of names and human-entered readings) for `segmenter` are made as below. They add place-name readings to Sudachi,
which improves where line breaks go and the readings used for romanization. Romanization (`romanize`) is commented out in the
schema. When enabled, it puts romanized Japanese names in `name:latin` and `name_int` where there is no English name.

```bash
planetore readings examples/minimal/data/hokkaido-latest.osm.pbf \
  -o examples/openmaptiles-schema/data/readings.tsv
```

## Comparison with the plugin version

Without the Sudachi dictionary, this schema produces the same 16 layers and features as the
[plugin version](../openmaptiles-plugin/) (`examples/openmaptiles-plugin/schema.yaml`), apart from attribute ordering.
The `openmaptiles_yaml_matches_plugin` test in `crates/cli/tests/golden.rs` checks that every tile matches on the
Sapporo Station fixture (`tests/fixtures/sapporo.osm.pbf`).

What the plugin does after reading OSM is expressed using the schema's `collect` (tables gathered while reading), `defer`
(rules evaluated after reading) and layer `filter`:

| Layer | Processing | YAML version |
|---|---|---|
| boundary | the countries on each side of a border (`adm0_l` / `adm0_r`) | polygons made by joining the ways of country relations (`reduce: rings`), looked up with `side` |
| transportation_name | the class of a motorway junction is the highest class of the roads through its node | highest class per road vertex coordinate (`each: vertices`), looked up by the junction's `$coord` |
| waterway | rivers at z6–8 are chosen by the total length of the relation's members | total length per relation (`each: relations`, `reduce: sum`), compared in the layer `filter` |
| water | Natural Earth lakes get the ID of the overlapping OSM lake | overlapping OSM lakes from the lake table (`each: overlaps`, `reduce: max_by`) |
| poi | one stop of each group of the same stop is chosen as the representative and gets `agg_stop` | representative per group (`reduce: representative`) |

Known limitation: the road networks of the UK and Ireland (`gb-*` / `ie-*`) in `transportation` and `transportation_name`
are not included in the YAML version (only North American road networks are).

## Sources and license

- How the layers are written: based on `layers/*.java` of `openmaptiles/planetiler-openmaptiles` (BSD 3-Clause,
  [LICENSE-planetiler-openmaptiles.md](LICENSE-planetiler-openmaptiles.md)). The comment at the top of each layer names the file it
  is based on
- The schema and the cartographic decisions (which tags become which classes, at which zooms features appear, and so on):
  `openmaptiles/openmaptiles` (CC-BY 4.0)
- Maps that use these tiles must show "© OpenMapTiles" and "© OpenStreetMap contributors". The credit is in the schema's
  `attribution` and is written to the PMTiles metadata
