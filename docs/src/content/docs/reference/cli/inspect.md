---
title: "planetore inspect"
description: "Show the contents of a PMTiles file"
---

Show the contents of a PMTiles file

## Usage

```sh
planetore inspect [OPTIONS] <FILE>
```

## Arguments

| Argument | Description |
|---|---|
| `<FILE>` | PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory. For an `https://...` PMTiles URL, only the needed ranges are read (summary and `--tile`) |

## Options

| Option | Description |
|---|---|
| `--log-level <LEVEL>` | Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info [env: PLANETORE_LOG_LEVEL=] |
| `--tile <TILE>` | Show the features of this tile as JSON (`z/x/y`, or `z/lon,lat` like `14/139.767,35.681` for the tile containing that point) |
| `--geojson` | Print the `--tile` features as lon/lat GeoJSON (FeatureCollection) instead of tile coordinates, for overlaying in QGIS etc. Without `--tile`, prints features of all tiles at `--zoom` (default max zoom) as GeoJSONSeq (attribute `_tile` holds `z/x/y`; buffers overlap neighboring tiles) |
| `--log-format <plain\|json>` | Log format: plain (human-readable) or json (one JSON object per line, for container log collectors) [env: PLANETORE_LOG_FORMAT=] [default: plain] [possible values: plain, json] |
| `--layer <LAYER>` | Layers shown by `--tile` / `--attributes` (comma-separated) |
| `--attributes` | Per layer attribute: type, feature count, distinct values, numeric range and frequent values (for writing styles). Zoom from `--zoom` (default max zoom) |
| `--layers` | Per layer and zoom: tile, feature and vertex counts, line length, polygon area (px) and bytes |
| `--largest <N>` | List the N largest tiles (compressed) with bytes per layer |
| `--zoom <ZOOM>` | Zooms for `--layers` / `--largest` / `--attributes` / `--geojson` without `--tile` (`10`, `6..10` or `6-10`) |
| `--json` | Print the summary, `--layers`, `--largest` and `--attributes` as JSON (for scripts; up to 20 frequent values for `--attributes`) |
| `-h, --help` | Print help |
