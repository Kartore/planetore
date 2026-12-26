---
title: "planetore extract"
description: "Extract part of a tileset by area (rectangle or polygon) and zoom (tile contents unchanged)"
---

Extract part of a tileset by area (rectangle or polygon) and zoom (tile contents unchanged)

## Usage

```sh
planetore extract [OPTIONS] --output <OUTPUT> <INPUT>
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUT>` | Input tiles (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory) |

## Options

| Option | Description |
|---|---|
| `-o, --output <OUTPUT>` | Output (MBTiles for `.mbtiles`, a directory if it ends with `/`) |
| `--bounds <BOUNDS>` | Lon/lat bounds `west,south,east,north`; tiles touching them are kept (also `--bbox`) [alias: --bbox] |
| `--polygon <POLYGON>` | Keep only tiles touching this polygon (Osmosis `.poly`, GeoJSON polygons, ...) |
| `--zoom <ZOOM>` | Zooms to keep (`10`, `0..12` or `0-12`) |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as input |
| `-h, --help` | Print help |
