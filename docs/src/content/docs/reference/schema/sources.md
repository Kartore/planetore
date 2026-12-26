---
title: "Sources, joins and patches"
description: "Input sources, lookup tables, relations, collect tables and patches."
---

Input sources, lookup tables, relations, collect tables and patches. Generated from `planetore.schema.json`; see the [Schema guide](/guides/schema/) for examples.

<a id="sourcedef"></a>

## Source (`SourceDef`)

Input source definition. Type-specific settings stay in `options`

| Name | Type | Default | Description |
|---|---|---|---|
| `files` | [Patterns](/reference/schema/sources/#patterns) or null | — | When `path` is a zip, which files inside to read (paths in the zip; `*` also matches `/`, e.g. `*/UTF-8/*_RailroadSection.geojson`; a list matches any). All readable files if omitted |
| `optional` | boolean | `false` | Continue without reading if the file is missing |
| `path` *(required)* | string | — | Path. `*` / `?` in the last component reads all matching files (external data only) |
| `type` | string or null | `null` | osm / geojson / flatgeobuf / geopackage / shapefile / csv / geoparquet / gml / kml / gpx. Inferred from the extension if omitted |
| `url` | [Patterns](/reference/schema/sources/#patterns) or null | — | When the file is missing, `build --download` fetches it from here into `path` (http / https). A zip URL with a non-zip `path` is extracted so the file of the same name lands at `path`. If `path` is a pattern like `*.shp`, list URLs; each zip is extracted into `path`'s directory (`ne_10m_lakes.zip` is fetched if `ne_10m_lakes.shp` is missing) |

<a id="rawjoin"></a>

## Join table (`RawJoin`)

| Name | Type | Default | Description |
|---|---|---|---|
| `geometry` | boolean | `false` | Also read geometries (required for `within()` / `near()` / `intersects()`, collect's `each: overlaps`, and the rule's `geometry_from`) |
| `key` *(required)* | string | — | Column used as the lookup key |
| `layer` | string or null | `null` | For multi-file sources, the file to read (name without extension, same as `$source_layer`) |
| `source` *(required)* | string | — | Name of the source (defined under `sources:`) to read the table from |

<a id="rawpatch"></a>

## Patch (`RawPatch`)

One entry of `patches:`

| Name | Type | Default | Description |
|---|---|---|---|
| `insert` | [Patterns](/reference/schema/sources/#patterns) or null | — | Files whose features are added as ordinary features of the source named `name` (`*` / `?` in the last component; all files must be of one format) |
| `layers` | array of string or null | `null` | Only target features of these layers (all layers if omitted) |
| `mask` *(required)* | string | — | File of mask polygons (GeoJSON / GeoPackage / FlatGeobuf / ...; `*` / `?` in the last component reads all matching files). Points and lines in it are ignored |
| `mode` | [PatchMode](/reference/schema/sources/#patchmode) | — | `clip` (default): keep the parts outside the mask. `drop`: delete a whole feature, from every tile and zoom, when any part of it meets the mask |
| `name` *(required)* | string | — | Patch name. With `insert`, also the name of the source that reads the inserted files (layer rules and plugins pick their features up by this name) |
| `targets` *(required)* | array of string | — | Sources whose features are deleted or cut under the mask |

<a id="patchmode"></a>

## Patch mode (`PatchMode`)

What a patch does to targeted features that meet its mask

**Type:** `clip` or `drop`

<a id="patterns"></a>

## Patterns (`Patterns`)

Pattern written as one value or a list

**Type:** string or array of string

<a id="oneormany"></a>

## One or many (`OneOrMany`)

**Type:** string or array of string

<a id="relations"></a>

## Relations

Pass OSM relation values to their members (name -> definition); read with rel_ functions. See the [Expressions guide](/guides/expressions/#relations-and-collect-tables) for the `rel_*` functions.

| Name | Type | Default | Description |
|---|---|---|---|
| `members` | `node` / `way` / `relation` or array of `node` / `way` / `relation` | — | Member types (all when omitted) |
| `name_tags` | boolean | — | Keep the name tags (used by a rule's names.from_relation) |
| `roles` | string or array of string | — | Member roles (all when omitted; no role is "") |
| `sort_by` | string or array of string | — | Name of the value that orders rel_first / rel_list / rel_get (ascending, ties by ID). A list compares by the next name when the previous ones are equal |
| `values` | object | — | Values to keep (name -> value). Read with rel_min('definition', 'value') and similar. '$id' is the relation ID |
| `when` | any | — | Relation condition (same syntax as a rule's include_when) |

<a id="collect"></a>

## Collect tables

Tables aggregated while reading (name -> definition); read with agg / side in defer rules and layer filters. See the [Schema guide](/guides/schema/#collect-and-defer) for an example.

| Name | Type | Default | Description |
|---|---|---|---|
| `by` | any | — | Value compared by min_by / max_by / representative |
| `each` | `vertices` / `relations` / `overlaps` | — | How keys are chosen (the key expression when omitted) |
| `join` | string or array of string | — | each: overlaps compares against this table (a join with geometry: true) |
| `key` | any | — | Key expression (when each is omitted) |
| `keys_from` | object | — | each: vertices collects these keys (e.g. coordinates of point features) |
| `match` | object | — | each: overlaps compares only against rows whose column matches, when there are any |
| `reduce` *(required)* | `max` / `min` / `sum` / `count` / `first` / `last` / `min_by` / `max_by` / `representative` / `rings` | — | Reduction |
| `relation` | string | — | each: relations uses this relation definition |
| `source` *(required)* | string or array of string | — | Sources to collect from |
| `value` | any | — | Value to collect (features with null are skipped; 1 when omitted) |
| `when` | any | — | Condition for features to collect |
