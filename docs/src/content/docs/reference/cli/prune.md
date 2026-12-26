---
title: "planetore prune"
description: "Remove layers and attributes a style does not use from the tiles (geometry is unchanged)"
---

Remove layers and attributes a style does not use from the tiles (geometry is unchanged)

## Usage

```sh
planetore prune [OPTIONS] --output <OUTPUT> --style <STYLE> <INPUT>
```

## Arguments

| Argument | Description |
|---|---|
| `<INPUT>` | Input tiles (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory) |

## Options

| Option | Description |
|---|---|
| `-o, --output <OUTPUT>` | Output (MBTiles for `.mbtiles`, a directory if it ends with `/`) |
| `--style <STYLE>` | Style that decides what to keep (JSON, may be an `https://...` URL). Only source-layers and attributes used by its layers are kept, and a layer is removed from tiles outside its minzoom/maxzoom |
| `--source <NAME>` | Vector source of the style that uses these tiles (repeatable; all vector sources if omitted) |
| `--keep-fields` | Keep attributes (prune by layer and zoom only) |
| `--all-zooms` | Do not prune by zoom |
| `--tile-compression <gzip\|none>` | Tile compression (`gzip` / `none`). Default: same as input |
| `-h, --help` | Print help |
