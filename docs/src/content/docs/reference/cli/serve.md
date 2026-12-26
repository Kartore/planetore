---
title: "planetore serve"
description: "Serve PMTiles / MBTiles from a local HTTP server and view them in a browser (MapLibre)"
---

Serve PMTiles / MBTiles from a local HTTP server and view them in a browser (MapLibre)

## Usage

```sh
planetore serve [OPTIONS] <FILE>
```

## Arguments

| Argument | Description |
|---|---|
| `<FILE>` | PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory (reopened on the next request when rebuilt). An `https://...` PMTiles URL is served via per-tile range requests |

## Options

| Option | Description |
|---|---|
| `--port <PORT>` | Port to listen on (0 picks a free one) [default: 8080] |
| `--bind <BIND>` | Address to listen on [default: 127.0.0.1] |
| `--style <STYLE>` | Style to use (JSON, may be an `https://...` URL). Its vector sources are pointed at this server. If omitted, a style coloring each layer differently is generated |
| `--style-source <STYLE_SOURCE>` | Vector sources of `--style` to point at this server (comma-separated; all if omitted) |
| `--compare <FILE>` | Another tileset shown side by side for comparison (synced movement; clicks show attributes of both). A served PMTiles URL also works (to compare against a rebuild) |
| `-h, --help` | Print help |
