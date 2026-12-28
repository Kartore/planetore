# Planetore

A vector tile generator written in Rust. It builds PMTiles (or MBTiles) from OpenStreetMap data and
other geodata, following a schema written in YAML.

Planetore follows the design of [Planetiler](https://github.com/onthegomap/planetiler): features are
generated from the input, sorted by tile ID on disk, then encoded tile by tile. The code is written
from scratch in Rust, except for the parts listed in [NOTICE](NOTICE).

- **Layers are defined in a schema file.** Filters, attribute expressions, zoom ranges, line and polygon
  merging, label thinning and joins with external data are all written in YAML. Logic that is hard to
  express in YAML can go into a Rust plugin, compiled into the binary, or a WASM plugin, loaded at run time.
- **Many inputs.** OSM PBF and OSM XML, GeoJSON (also newline-delimited) and TopoJSON, FlatGeobuf,
  GeoPackage, Shapefile, CSV, GeoParquet, GML,
  KML/KMZ and GPX. Zip archives can be read directly.
- **Fast on large inputs.** The whole planet builds in about 6 minutes on 64 cores ([Performance](#performance)).

The documentation site (guides and generated CLI / schema references) is built with Starlight from [docs/](docs/README.md).

![Roads around Sapporo Station, z14](docs/images/minimal-z14.jpg)

## Contents

- [Getting started](#getting-started)
- [Performance](#performance)
- [Commands](#commands)
- [Schema](#schema)
- [Plugins](#plugins)
- [Examples](#examples)
- [Development](#development)
- [License and credits](#license-and-credits)

## Getting started

Prebuilt binaries are attached to the GitHub releases: Linux (x86_64 and aarch64, glibc 2.28 or later, e.g. Ubuntu
20.04, Debian 10, RHEL 8) and macOS (Apple silicon). Each archive holds the `planetore` binary and its license files.

To build from source, install Rust with [rustup](https://rustup.rs). The toolchain version is pinned in `rust-toolchain.toml`,
so `cargo` installs it automatically inside the repository.

```bash
cargo build --release
```

Build the minimal example (one `roads` layer) from a Geofabrik extract. `--download` fetches missing
inputs from the `url` given in the schema.

```bash
planetore build examples/minimal/schema.yaml --download -o roads.pmtiles
```

Use another PBF with `--source`, or let `--area` pick a Geofabrik extract by name:

```bash
planetore build examples/minimal/schema.yaml -o roads.pmtiles --source osm=monaco-latest.osm.pbf
planetore build examples/minimal/schema.yaml -o roads.pmtiles --area monaco
```

View the result in a browser (MapLibre) and look at what is inside:

```bash
planetore serve roads.pmtiles
planetore inspect roads.pmtiles --layers
```

Files can also be tiled without a schema. Each file becomes one layer, with all of its attributes kept:

```bash
planetore tile parks.geojson stations.fgb -o out.pmtiles --maxzoom 14
```

Put temporary files on a fast local disk with `--tmp-dir`, which defaults to the system temporary directory.

## Performance

Building the whole planet with the OpenMapTiles layers, Planetore was about 4.6 times as fast as Planetiler and used about
a fifth of the CPU time:

| | Planetore 0.1.2 | Planetiler 0.11.2 |
|---|---|---|
| Time | **5m57s** | 27m11s – 28m08s |
| CPU time | 5h16m – 5h17m | 25h04m – 25h44m |
| Peak memory (RSS) | 417 – 418 GiB | 330 – 364 GiB |
| Disk reads | 97 GB | 363 – 421 GB |
| Disk writes | 165 – 166 GB | 670 – 675 GB |
| Output (PMTiles, z0–14) | 85.4 GB | 85.2 GB |
| Runs | 2 | 4 |

Measured in December 2026 on AWS r8gd.16xlarge instances (Graviton4, 64 vCPUs, 512 GiB of memory, two local NVMe SSDs in
RAID 0) with `planet-261214.osm.pbf` (96 GB).

- **Settings**: Planetore ran [examples/openmaptiles-plugin](examples/openmaptiles-plugin/README.md) with default options,
  and Planetiler its OpenMapTiles profile with the in-memory settings of its
  [planet guide](https://github.com/onthegomap/planetiler/blob/v0.11.2/PLANET.md) (`--storage=ram --nodemap-type=array`)
  and half of the memory as heap (`-Xmx247g`). Both merged buildings at z13 (the default) and left out Wikidata names.
  The times do not include downloads, and the page cache was dropped before each run.
- **Memory**: Planetore keeps sorted data in memory while there is room, so it uses more on a machine this size.
  `--sort-memory` limits it. The two have not been compared on smaller machines.
- **Output**: the tilesets are not identical, but close in size and number of tiles (276.3 and 276.4 million). See
  [the differences from Planetiler](examples/openmaptiles-plugin/README.md#differences-from-planetiler).
- **Tuning**: with `--encode-memory 4G`, which reads more tiles ahead of writing, Planetore took 5m25s (one run).

[scripts/bench](scripts/bench/README.md) has the scripts to run the same comparison on EC2.

## Commands

| Command | What it does |
|---|---|
| `build` | Build tiles from a schema |
| `tile` | Tile vector files directly, without a schema (similar to tippecanoe) |
| `inspect` | Summary, per-layer and per-zoom statistics, largest tiles, attribute values, or the features of one tile. Also works on `https://` PMTiles URLs (range requests) |
| `serve` | Serve PMTiles / MBTiles locally and view them with MapLibre, with or without a style. Reloads when the file changes |
| `compare` | Compare two tilesets per layer and zoom, or feature by feature for one tile |
| `check` | Validate a schema and list its sources, layers and attributes without building |
| `check-style` | Check that the source layers, attributes and values a MapLibre style uses exist in the tiles |
| `validate` | Check that the tiles follow the MVT spec (ring winding, self-intersections, ...) |
| `merge` | Merge the part files of `build --part K/N`, which can be built on different machines |
| `join` | Put the layers of several tilesets side by side (like tippecanoe's `tile-join`) |
| `prune` | Remove the layers and attributes a style does not use |
| `extract` | Cut out an area and a zoom range |
| `convert` | Convert between PMTiles, MBTiles and `{z}/{x}/{y}.pbf` directories |
| `readings`, `wikidata`, `dict` | Prepare name readings, Wikidata name translations, and dictionaries for the Japanese text features |
| `json-schema` | Print the JSON Schema of the schema format, for editor completion |
| `completions` | Print a shell completion script |
| `doctor` | Check the runtime environment for container / batch runs (CPUs, memory and cgroup limits, writable temp / output directories, free space) |

Run `planetore <command> --help` for all options. Some notable `build` options:

- `--bounds west,south,east,north` or `--polygon FILE` limit the output area
- `--minzoom` / `--maxzoom`, `--only-layers` / `--exclude-layers` narrow what is built
- `--tile-type mlt` writes MapLibre Tiles instead of MVT
- `--max-tile-size` and `--max-tile-features` keep tiles small by thinning or merging features of layers that allow it
- `--part K/N` builds one of N parts, to be combined with `merge`
- `--explain w123` shows which rule turned a feature into which layer, at which zooms and with which attributes
- `--watch` rebuilds when the schema or the inputs change (use it together with `serve`)
- `--incremental` skips the build when the schema, every input file and every output-affecting option are unchanged since the last build, using a manifest (`<output>.manifest.json` by default) with input SHA-256 fingerprints; changed inputs are logged before rebuilding. `--manifest FILE` writes the manifest without skipping, and `--verify-inputs` re-hashes inputs whose mtime/size look unchanged
- `--download-only` fetches missing sources (and the dictionary) and exits without building; `--offline` forbids all network access; `--dry-run` reports sources, layers, zooms, missing inputs and estimated disk use without writing or downloading
- Outputs can go straight to object storage: `-o s3://bucket/key.pmtiles` or `gs://bucket/key.pmtiles`

## Containers and batch runs

Planetore is a single self-contained binary; `planetore doctor` checks the runtime environment (CPUs, memory, cgroup limits, writable temp / output directories and free space). Behaviour that matters in containers:

- **cgroup-aware resources.** Available memory, total memory, CPU count and the default thread pool respect cgroup v2 (`memory.max`, `cpu.max`) and v1 limits, so a container with a memory or CPU quota does not try to use the host's full capacity. `--sort-memory`, `--encode-memory` and `--threads` still override the automatic values.
- **Environment variables.** Common options can be set from the environment: `PLANETORE_TMP_DIR`, `PLANETORE_THREADS`, `PLANETORE_SORT_CHUNK_SIZE`, `PLANETORE_SORT_MEMORY`, `PLANETORE_ENCODE_MEMORY`, `PLANETORE_BOUNDS`, `PLANETORE_DOWNLOAD`, `PLANETORE_DOWNLOAD_ONLY`, `PLANETORE_OFFLINE`, `PLANETORE_DRY_RUN`, `PLANETORE_VERIFY_INPUTS`, `PLANETORE_LOG_LEVEL` and `PLANETORE_LOG_FORMAT`. `RUST_LOG` still works.
- **Structured logs.** `--log-format json` (or `PLANETORE_LOG_FORMAT=json`) writes one JSON object per line (`time`, `level`, `target`, `message`), including the build statistics summary, for container log collectors. `--log-level error|warn|info|debug|trace` sets the level.
- **Separate fetch and build steps.** `--download-only` downloads missing sources and dictionaries and exits; `--offline` fails before any network access; `--incremental` skips unchanged builds and logs changed inputs; `--verify-inputs` hashes inputs even when size and mtime match.
- **Dry run.** `--dry-run` validates inputs and prints what would be built, including missing files and estimated temporary / output disk use; with `--stats-json` it writes the summary as JSON and exits non-zero if a required input is missing.
- **Safe interruption.** Ctrl-C / SIGTERM remove partial outputs, temporary sort files and extracted archives; outputs are renamed into place only when complete. `--tmp-dir` (or `PLANETORE_TMP_DIR`) puts temporary files on a mounted volume instead of the container's overlay filesystem.

## Schema

A schema lists the sources and the layers made from them.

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

- **Conditions** (`include_when`, `exclude_when`, `when`): every key of a map must match (AND), and any item of a
  list can match (OR). `true` means the tag is present and `false` that it is absent. `any_of`, `all_of`
  and `not` are also available.
- **Values**: constants, `{tag: key}`, `coalesce`, `match`, and expressions (`${...}`), with type conversion.
  Use `all_attributes: true` to keep every attribute of the source.
- **External data**: any source format can feed a layer. External sources can also be joined to other features by
  key (for example a CSV table joined on an OSM tag) or by location.
- **Post-processing**: line merging (including Planetiler's loop merging), polygon merging, label grids, clustering,
  thinning of oversized tiles, shared borders between neighbouring polygons, and more.
- **Reuse**: schema arguments (`args`), named expressions (`defs`), and `extends` to build on another schema.
- **Patches**: remove or clip features of chosen sources inside a mask polygon, and insert replacement features
  from other files in their place.

![External data: GeoJSON polygons, lines and points and CSV points over OSM roads, with attributes joined from a CSV table](docs/images/external-z15.jpg)

Schemas can also be written in JSON, JSONC or JSON5. `planetore json-schema` prints a JSON Schema
([planetore.schema.json](planetore.schema.json)) for completion and validation in editors. Use
`planetore check` to validate a schema without building it. The two OpenMapTiles examples show most of
the schema features in use.

## Plugins

Plugins can be used at three levels:

1. **Schema YAML** covers most layers.
2. **Rust plugins** implement the `planetore_core::Plugin` trait and are compiled into the CLI. They are
   registered in `make_plugin` in [crates/cli/src/main.rs](crates/cli/src/main.rs). The trait has hooks
   for relation preprocessing, feature generation, the end of a source, patches, layer post-processing,
   tile post-processing and morphological analyzers. See
   [examples/openmaptiles-plugin](examples/openmaptiles-plugin/README.md).
3. **WASM plugins** are `wasm32-unknown-unknown` modules run with [wasmi](https://github.com/wasmi-labs/wasmi).
   They can be swapped without rebuilding Planetore and can be written in any language. They handle feature
   generation and, optionally, layer and tile post-processing, exchanging JSON with Planetore. The protocol is
   described in [crates/wasm/src/lib.rs](crates/wasm/src/lib.rs), and an example written in Rust is in
   [examples/wasm-plugin](examples/wasm-plugin/src/lib.rs).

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

## Examples

| Example | |
|---|---|
| [examples/minimal](examples/minimal/README.md) | One `roads` layer from OSM, and a MapLibre viewer page |
| [examples/openmaptiles-schema](examples/openmaptiles-schema/README.md) | OpenMapTiles 3.x (16 layers), written in schema YAML only |
| [examples/openmaptiles-plugin](examples/openmaptiles-plugin/README.md) | OpenMapTiles 3.x (16 layers) as a Rust plugin, ported from planetiler-openmaptiles |
| [examples/wasm-plugin](examples/wasm-plugin/src/lib.rs) | A WASM plugin for roads (feature generation and post-processing) |

Both OpenMapTiles examples download their other inputs with `--download`: Natural Earth, the water polygons, the lake
centerlines and, for the schema-only example, the Sudachi dictionary. Maps that use their tiles must credit
"© OpenMapTiles" and "© OpenStreetMap contributors". The schemas already put this credit in the tileset's
attribution.

## Development

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

- CI ([.github/workflows/ci.yml](.github/workflows/ci.yml)) runs the same checks, plus builds without the
  default features, with the `lindera` feature, and of the WASM plugin example.
- Golden tests (`crates/cli/tests/golden.rs`) build tiles from the fixtures in `tests/fixtures/` and compare them
  with `tests/snapshots/`. Update the snapshots after an intended change:

  ```bash
  UPDATE_SNAPSHOTS=1 cargo test -p planetore-cli --test golden
  ```

- How the fixtures are made is described in [tests/fixtures/README.md](tests/fixtures/README.md).

Workspace layout:

```
crates/
  core/      planetore-core     pipeline, external sort, MVT / MLT / PMTiles / MBTiles, plugin trait, merging
  schema/    planetore-schema   schema YAML -> internal representation, tag index, the schema plugin
  sources/   planetore-sources  OSM PBF / XML (node store, multipolygons) and the external formats
  text/      planetore-text     label text: Japanese word boundaries, romanization
  wasm/      planetore-wasm     WASM plugins (wasmi)
  patch/     planetore-patch    patches (remove or clip features inside a mask)
  cloud/     planetore-cloud    S3 / GCS outputs (object_store)
  cli/       planetore-cli      the planetore command
examples/
  minimal/              one roads layer
  openmaptiles-schema/  OpenMapTiles in schema YAML
  openmaptiles-plugin/  OpenMapTiles as a Rust plugin (planetore-openmaptiles)
  wasm-plugin/          a WASM plugin (outside the workspace)
scripts/                fixture generators, release archives, THIRD-PARTY-LICENSES.txt generator
  bench/                planet benchmarks against Planetiler on EC2
docs/                   Starlight documentation site (Cloudflare Workers), with generated CLI / schema reference
```

## License and credits

Planetore is licensed under the [Apache License 2.0](LICENSE). Some files are derived from third-party work under
their own licenses. [NOTICE](NOTICE) lists which files they are, and the license texts are in [LICENSES/](LICENSES/).
The licenses of the Rust crates compiled into the binary go in `THIRD-PARTY-LICENSES.txt`, which
[scripts/third-party-licenses.sh](scripts/third-party-licenses.sh) generates for binary distributions.

- The design follows [Planetiler](https://github.com/onthegomap/planetiler) (Apache-2.0). Line merging (LoopLineMerger,
  FeatureMerge) is translated from it.
- The OpenMapTiles examples are a port of [planetiler-openmaptiles](https://github.com/openmaptiles/planetiler-openmaptiles)
  (BSD 3-Clause) and use the [OpenMapTiles](https://github.com/openmaptiles/openmaptiles) schema (CC-BY 4.0).
- Map data in the test fixtures and screenshots: © OpenStreetMap contributors, [ODbL](https://www.openstreetmap.org/copyright).
- Japanese word boundaries: [sudachi.rs](https://github.com/WorksApplications/sudachi.rs) and
  [SudachiDict](https://github.com/WorksApplications/SudachiDict) (Apache-2.0, © Works Applications Co., Ltd.).
  The dictionary is not included in this repository; it is downloaded by those who use it. The optional `lindera` feature uses
  [Lindera](https://github.com/lindera/lindera) (MIT).
