# examples/openmaptiles-plugin

A Rust plugin (`planetore-openmaptiles`) that makes OpenMapTiles (OMT) compatible tiles, and the schema that uses it.
It produces all 16 layers of OMT 3.x, and existing OMT styles work with the output unchanged.

- `aeroway` is simple, so it is written in the schema YAML ([schema.yaml](schema.yaml))
- The other 15 layers are written in the plugin ([src/layers/](src/layers/), one file per layer), ported from `layers/*.java` of
  `openmaptiles/planetiler-openmaptiles`
- [examples/openmaptiles-schema](../openmaptiles-schema/) makes the same 16 layers with schema YAML only. It is a separate
  directory and fetches its inputs separately

## Usage

```bash
planetore build examples/openmaptiles-plugin/schema.yaml --download \
  --source osm=examples/minimal/data/hokkaido-latest.osm.pbf \
  --bounds 139.3,41.3,146.0,45.6 \
  -o examples/openmaptiles-plugin/data/openmaptiles.pmtiles
```

- `--download` fetches missing inputs from the schema's `url`s into `data/`, as Planetiler's `--download` does. Later runs
  reuse them. The inputs are the 22 Natural Earth tables (Shapefile zips, extracted), the water polygons
  (osmdata.openstreetmap.de, a zip of about 900 MB, extracted) and the lake centerlines (GeoParquet distributed by Planetiler,
  about 70 MB)
- The water polygons cover the whole world, so limit the area when building from a regional PBF. If the PBF header has a bounding
  box, it is used without `--bounds`, but Geofabrik extracts may not have one, so give `--bounds`. Otherwise, ocean tiles are made
  for the whole world
- The lake centerlines are optional (`optional: true`). Without them, lake names are placed as points instead of along lines
- Without `--source osm=...`, the OSM PBF is also fetched from the schema's `url` (the Geofabrik Hokkaido extract). A PBF given with
  `--source osm=...` is never downloaded
- To fill in `name:xx` from the names in other languages on Wikidata, as Planetiler's `--fetch-wikidata` does, first fetch them
  with `planetore wikidata`, then add `--wikidata`. This is off by default:

  ```bash
  planetore wikidata examples/minimal/data/hokkaido-latest.osm.pbf \
    -o examples/openmaptiles-plugin/data/wikidata_names.json
  # then add --wikidata examples/openmaptiles-plugin/data/wikidata_names.json to build
  ```

To view the tiles with a style, run `planetore serve examples/openmaptiles-plugin/data/openmaptiles.pmtiles --style style.json`. It points the style's vector
source at the local tiles.

## Plugin settings

Write them under `plugins:` in the schema.

```yaml
plugins:
  - name: openmaptiles
    sources: [natural_earth, water_polygons, lake_centerlines, osm]  # read in this order
    # layers: [water, transportation]       # layers to produce (default: all)
    # exclude_layers: [housenumber]          # layers to leave out
    # languages: [en, ja, ja-Latn]           # languages of name:xx (default: OMT's list)
    # source_roles:                          # source roles, when the names differ from the defaults
    #   osm: osm
    #   natural_earth: natural_earth
    #   water_polygons: water_polygons
    #   lake_centerlines: lake_centerlines
    # building_merge_z13: true               # the rest have the same names and defaults as planetiler-openmaptiles
    # building_hide_outlines_with_parts: false
    # boundary_country_names: true
    # boundary_osm_only: false
    # transportation_z13_paths: false
    # transportation_name_brunnel: false
    # transportation_name_size_for_shield: false
    # transportation_name_limit_merge: false
    # transportation_name_minor_refs: false
    # transliterate: false                   # Planetiler's argument (see the table below)
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `building_merge_z13` | `true` | Merge neighbouring buildings at z13 (`false` is faster, keeping z13 buildings detailed) |
| `building_hide_outlines_with_parts` | `false` | Set `hide_3d: true` on building outlines mostly covered (more than 50%) by `building:part`s |
| `boundary_country_names` | `true` | Add `adm0_l` / `adm0_r` (the countries on the left and right) to country borders |
| `boundary_osm_only` | `false` | Take country borders and boundaries of admin_level 4 and below from OSM at low zooms too (from z0), without Natural Earth |
| `transportation_z13_paths` | `false` | Show minor paths (path, track, ...) from z13 whether they have a name or not |
| `transportation_name_brunnel` | `false` | Add `brunnel` to transportation_name (not on lines shorter than 3 pixels; lines merge less) |
| `transportation_name_size_for_shield` | `false` | Keep lines with a `ref` if they are at least 6 pixels long, whatever the length of the name (for styles with route shields) |
| `transportation_name_limit_merge` | `false` | Do not merge lines of different route relations (such as the two directions of a road), or ramps with other lines |
| `transportation_name_minor_refs` | `false` | Without a `ref`, also use the `ref` of route relations whose network is unknown |
| `transliterate` | `false` | Without a Latin name, transliterate Cyrillic, Greek, Hangul and other scripts into name:latin and name_int (Planetiler's `--transliterate`) |

- Natural Earth tables are named by their file names without the extension (`ne_10m_lakes` and so on)
- Sources are read in the order of `sources`. Natural Earth lakes are read before OSM lakes and matched by name and position

## Differences from Planetiler

- **Deterministic ordering**: in Planetiler, features with the same `sort_key` and route relations of the same rank
  follow parallel read order. Planetore orders them by ID so builds are deterministic, which can swap `poi` ranks
  among ties or change tie-breaking for overlapping route relations.
- **One-way roads** (`transportation` at z12–13): Planetiler does not merge one-way roads. Planetore merges them where
  direction is preserved (one line ends where another starts with no other incident lines), keeping total length while
  reducing feature count.
- **Polygon merging** (`landuse` at z12 and below, `building` at z13): nearby polygons are buffered, unioned and shrunk
  back as in Planetiler, then simplified with a 0.1-pixel tolerance.
- **Wikidata translations**: Planetiler's `--fetch-wikidata` / `--use-wikidata` correspond to `planetore wikidata` and
  `build --wikidata FILE`. The `wikidata_names.json` format is compatible. Both are off by default.
- **Transliteration** (`transliterate: true`): Planetiler uses ICU's `Any-Latin`. Planetore transliterates Cyrillic,
  Greek, Hangul, Georgian and Armenian with map-friendly romanization systems and leaves Japanese names unchanged (the
  [schema version](../openmaptiles-schema/) can romanize Japanese with `romanize`). Both are off by default.

## Sources and license

- Code: a port of `openmaptiles/planetiler-openmaptiles` (BSD 3-Clause,
  [LICENSE-planetiler-openmaptiles.md](LICENSE-planetiler-openmaptiles.md)). Each file names the file it was ported from at the top
- The schema and the cartographic decisions (which tags become which classes, at which zooms features appear, and so on):
  `openmaptiles/openmaptiles` (CC-BY 4.0)
- Maps that use these tiles must show "© OpenMapTiles" and "© OpenStreetMap contributors". The credit is in the schema's
  `attribution` and is written to the PMTiles metadata
