# examples/minimal

The smallest schema: OSM roads (`highway=*`) in a single `roads` layer.

## Build

From the repository root:

```bash
planetore build examples/minimal/schema.yaml --download -o examples/minimal/data/minimal.pmtiles
```

- `--download` fetches the Hokkaido extract from Geofabrik (the schema's `url`) into `examples/minimal/data/` if it is missing
- Use `--source osm=PATH` to read another PBF
- Temporary files go to `--tmp-dir` (default: the system temporary directory)
- Look inside: `planetore inspect examples/minimal/data/minimal.pmtiles`
  (add `--tile 14/14625/6016` to print the features of one tile as JSON)

## View with MapLibre

The quickest way is the built-in viewer:

```bash
planetore serve examples/minimal/data/minimal.pmtiles
```

[index.html](index.html) is a standalone viewer page (MapLibre GL JS 5 and pmtiles 4 from unpkg). Browsers read PMTiles with
HTTP range requests, so serve `examples/minimal` with a static server that supports them (Python's `http.server` does
not), then open `index.html`.

- It shows `data/minimal.pmtiles` by default. Use `?file=data/other.pmtiles` to show another file
- Click a road to see its attributes (`class` / `name` / `ref` / `oneway` / `layer` / `brunnel`)
- The view is kept in the URL as `#zoom/lat/lon`, for example `#14/43.0686/141.3507` (Sapporo Station)

You can also drop the file on [pmtiles.io](https://pmtiles.io).

![Hokkaido, z6](../../docs/images/minimal-z6.jpg)

## Layer

`roads` (lines)

| Attribute | Type | Content | Zooms |
|---|---|---|---|
| `class` | String | value of `highway` | all |
| `name` | String | `name:ja`, else `name` | 12 and above |
| `ref` | String | route number | all |
| `oneway` | Boolean | one-way road | 14 |
| `layer` | Number | `layer` tag | all |
| `brunnel` | String | `bridge` / `tunnel` | all |

The first zoom of each road class is set by `min_zoom` in `schema.yaml` (motorways and trunk roads from 5, primary roads from 7, ...).
