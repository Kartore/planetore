---
title: Commands
description: Overview of the planetore command line, with links to the generated CLI reference.
---

Planetore is a single command with subcommands. Run `planetore <command> --help` for all options; the [CLI reference](/reference/cli/) has a generated page for every command and option.

## Command overview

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
| `doctor` | Check the runtime environment (CPUs, memory / cgroup limits, temp and output directories, free space) |

## Notable `build` options

- `--bounds west,south,east,north` or `--polygon FILE` limit the output area
- `--minzoom` / `--maxzoom`, `--only-layers` / `--exclude-layers` narrow what is built
- `--tile-type mlt` writes MapLibre Tiles instead of MVT
- `--max-tile-size` and `--max-tile-features` keep tiles small by thinning or merging features of layers that allow it
- `--part K/N` builds one of N parts, to be combined with `merge`
- `--explain w123` shows which rule turned a feature into which layer, at which zooms and with which attributes
- `--watch` rebuilds when the schema or the inputs change (use it together with `serve`)
- `--incremental` skips the build when the schema, inputs and output-affecting options are unchanged (manifest with input SHA-256 fingerprints; changed inputs are logged); `--verify-inputs` re-hashes inputs whose mtime/size look unchanged
- `--download-only` fetches missing inputs and exits, `--offline` forbids network access, and `--dry-run` reports what would be built without writing or downloading
- `--log-format json` writes one JSON log object per line; common options read `PLANETORE_*` environment variables (e.g. `PLANETORE_TMP_DIR`, `PLANETORE_THREADS`)
- Outputs can go straight to object storage: `-o s3://bucket/key.pmtiles` or `gs://bucket/key.pmtiles`

## Examples

```bash
# Build from a schema, downloading missing inputs
planetore build examples/minimal/schema.yaml --download -o roads.pmtiles

# Build in parts on two machines, then merge them
planetore build schema.yaml -o part1.pmtiles --part 1/2
planetore build schema.yaml -o part2.pmtiles --part 2/2
planetore merge part1.pmtiles part2.pmtiles -o out.pmtiles

# Look at a tile
planetore inspect out.pmtiles --tile 14/14552/5961

# Convert to MBTiles
planetore convert out.pmtiles out.mbtiles

# Validate a schema without building
planetore check schema.yaml

# Editor completion for schema files
planetore json-schema -o planetore.schema.json
```

## Command reference

- [CLI overview](/reference/cli/)
- [`build`](/reference/cli/build/)
- [`tile`](/reference/cli/tile/)
- [`inspect`](/reference/cli/inspect/)
- [`serve`](/reference/cli/serve/)
- [`compare`](/reference/cli/compare/)
- [`check`](/reference/cli/check/)
- [`check-style`](/reference/cli/check-style/)
- [`validate`](/reference/cli/validate/)
- [`merge`](/reference/cli/merge/)
- [`join`](/reference/cli/join/)
- [`prune`](/reference/cli/prune/)
- [`extract`](/reference/cli/extract/)
- [`convert`](/reference/cli/convert/)
- [`readings`](/reference/cli/readings/)
- [`wikidata`](/reference/cli/wikidata/)
- [`dict`](/reference/cli/dict/)
- [`json-schema`](/reference/cli/json-schema/)
- [`completions`](/reference/cli/completions/)
- [`doctor`](/reference/cli/doctor/)
