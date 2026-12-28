---
title: CLI reference
description: Every planetore command and option, generated from the CLI help.
---

Build PMTiles from OSM PBF and external data according to a schema

This reference is generated from `planetore --help` and the help of each subcommand. Run `npm run generate` in `docs/` after changing the CLI.

## Usage

```sh
planetore [OPTIONS] <COMMAND>
```

## Commands

| Command | Description |
|---|---|
| [`build`](/reference/cli/build/) | Build PMTiles according to a schema |
| [`tile`](/reference/cli/tile/) | Tile vector files (GeoJSON, TopoJSON, FlatGeobuf, GeoPackage, Shapefile, GeoParquet, KML, GPX, OSM, ...) directly without writing a schema. All attributes are kept |
| [`inspect`](/reference/cli/inspect/) | Show the contents of a PMTiles file |
| [`compare`](/reference/cli/compare/) | Compare two PMTiles per layer and zoom (feature count, line length, polygon area, bytes) |
| [`merge`](/reference/cli/merge/) | Merge part files made with `build --part` into one PMTiles |
| [`join`](/reference/cli/join/) | Join separately built tilesets by putting the layers of same-coordinate tiles side by side (like tippecanoe's tile-join). For layers with the same name, the later file wins |
| [`convert`](/reference/cli/convert/) | Convert between PMTiles, MBTiles and `{z}/{x}/{y}.pbf` directories (format from the output extension) |
| [`check`](/reference/cli/check/) | Validate a schema and list its sources, layers, attributes etc. (builds no tiles) |
| [`check-style`](/reference/cli/check-style/) | Check that the source-layers, attributes and values a style (MapLibre JSON) uses exist in the output tiles |
| [`validate`](/reference/cli/validate/) | Check that output tiles follow the MVT spec (decoding, ring winding, short lines and rings, self-intersections, ...) |
| [`prune`](/reference/cli/prune/) | Remove layers and attributes a style does not use from the tiles (geometry is unchanged) |
| [`extract`](/reference/cli/extract/) | Extract part of a tileset by area (rectangle or polygon) and zoom (tile contents unchanged) |
| [`json-schema`](/reference/cli/json-schema/) | Print the JSON Schema of the schema (for editor completion and validation) |
| [`readings`](/reference/cli/readings/) | Extract pairs of names and human-entered readings (name:ja-Hira etc.) from an OSM PBF (passed to the schema's `segmenter: {readings: [...]}`, romanization and line-break candidates use the human readings) |
| [`wikidata`](/reference/cli/wikidata/) | Fetch translations of names for OSM `wikidata` tags from Wikidata and write the file read by `build --wikidata` (same format as Planetiler's `wikidata_names.json`) |
| [`dict`](/reference/cli/dict/) | Download a dictionary for the schema's `segmenter:` (`build --download` does this for a schema with `segmenter: {download: NAME}`), or list them |
| [`serve`](/reference/cli/serve/) | Serve PMTiles / MBTiles from a local HTTP server and view them in a browser (MapLibre) |
| [`completions`](/reference/cli/completions/) | Print a shell completion script (e.g. `planetore completions bash > ~/.local/share/bash-completion/completions/planetore`) |
| [`doctor`](/reference/cli/doctor/) | Check the runtime environment (CPU, memory / cgroup limits, temp and output directories, free space) for running in a container |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `-h, --help` | Print help |
| `-V, --version` | Print version |

Run `planetore <command> --help` in your terminal for the same information, or see the generated pages in the sidebar.
