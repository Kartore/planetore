---
title: Getting started
description: Install Planetore, build the minimal example and view the tiles in a browser.
---

Planetore is a single `planetore` binary. This page builds the minimal example (one `roads` layer from OpenStreetMap) and views the result in a browser.

## Install

Prebuilt binaries are attached to the [GitHub releases](https://github.com/Kartore/planetore/releases): Linux (x86_64 and aarch64, glibc 2.28 or later, e.g. Ubuntu 20.04, Debian 10, RHEL 8) and macOS (Apple silicon). Each archive holds the `planetore` binary and its license files.

To build from source, install Rust with [rustup](https://rustup.rs). The toolchain version is pinned in `rust-toolchain.toml`, so `cargo` installs it automatically inside the repository.

```bash
cargo build --release
```

## Build the minimal example

Build the minimal example (one `roads` layer) from a Geofabrik extract. `--download` fetches missing inputs from the `url` given in the schema.

```bash
planetore build examples/minimal/schema.yaml --download -o roads.pmtiles
```

Use another PBF with `--source`, or let `--area` pick a Geofabrik extract by name:

```bash
planetore build examples/minimal/schema.yaml -o roads.pmtiles --source osm=monaco-latest.osm.pbf
planetore build examples/minimal/schema.yaml -o roads.pmtiles --area monaco
```

## View the result

View the result in a browser (MapLibre) and look at what is inside:

```bash
planetore serve roads.pmtiles
planetore inspect roads.pmtiles --layers
```

`planetore serve` starts a local web server with a MapLibre viewer and reloads when the tile file changes. You can also open the standalone [examples/minimal/index.html](https://github.com/Kartore/planetore/blob/main/examples/minimal/index.html) page, or drop the file on [pmtiles.io](https://pmtiles.io).

![Hokkaido at zoom 6](../../../images/minimal-z6.jpg)

## Tile files without a schema

Files can also be tiled without a schema. Each file becomes one layer, with all of its attributes kept:

```bash
planetore tile parks.geojson stations.fgb -o out.pmtiles --maxzoom 14
```

Put temporary files on a fast local disk with `--tmp-dir`, which defaults to the system temporary directory.

## Next steps

- [Commands](/guides/commands/) — what each command does and the notable `build` options
- [Schema guide](/guides/schema/) — write your own schema
- [Examples](/guides/examples/) — minimal, OpenMapTiles schema and plugins
- [CLI reference](/reference/cli/) — every command and option
