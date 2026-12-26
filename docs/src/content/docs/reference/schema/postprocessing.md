---
title: "Merging and post-processing"
description: "Line and polygon merging, clustering, thinning, density and shared borders."
---

Line and polygon merging, clustering, thinning, density and shared borders. Generated from `planetore.schema.json`; see the [Schema guide](/guides/schema/) for examples.

<a id="rawmerge"></a>

## Line and polygon merge (`RawMerge`)

Line / polygon merge settings (lengths in pixels, areas in square pixels, on a 256-pixel tile)

| Name | Type | Default | Description |
|---|---|---|---|
| `aggregate` | map of string | `{}` | How merged features' attribute values are computed (attribute -> sum / product / min / max / mean / comma / concat / arbitrary / arbitrary_non_null), over each group merged in the tile |
| `directed` | string or null | `null` | Lines: lines where this attribute (or `${...}`) is truthy (e.g. one-way roads) are directed; only runs with equal attributes that continue in the same direction (end meets the next start, with exactly one line ending and one starting there) are joined. Joined lines are not joined with others by the later undirected merge |
| `drop_short` | string or null | `null` | Lines: which short lines to drop. dead_ends (default; dead ends and isolated lines) or all (even if connected; for labeled lines: at 4-way points the two straight pairs are joined, at 3-way points nothing is joined) |
| `group_by` | [RawGroupBy](/reference/schema/layers/#rawgroupby) or null | — | Value that further splits merge groups (`${...}`, evaluated with attributes and `$zoom`). A list of attribute names merges features with equal values of those and drops other attributes (except those in `aggregate` and those starting with `_`) |
| `ignore_attrs` | array of string | `[]` | Attributes removed after evaluating unless / group_by and before merging (do not split groups; e.g. num_points_attr attributes) |
| `ignore_sort_key` | boolean | `false` | Merge features with equal attributes even if sort_key differs |
| `join` | string or null | `null` | Lines (drop_short: all): how ends are joined. collapsed (default; at 4-way points join the two straight pairs, and merge ends within snap), simple (join only where exactly two ends meet, measure length after simplifying; JTS LineMerger), loop (collapse small loops into one line, drop stubs, join straight continuations at intersections; same as Planetiler's current FeatureMerge.mergeLineStrings) |
| `max_zoom` | integer or null | `null` | Maximum zoom to merge at (default: one below the schema's max zoom) |
| `min_area` | any | `null` | Polygons: drop polygons smaller than this (square pixels; zoom table allowed) |
| `min_features` | integer | `0` | Do nothing if the tile layer has fewer features than this |
| `min_hole_area` | any | `null` | Polygons: drop interior holes smaller than this (square pixels; zoom table allowed) |
| `min_length` | any | `null` | Lines: drop lines shorter than this (pixels; zoom table allowed; `${...}` allowed with `drop_short: all`) |
| `min_zoom` | integer | `0` | Minimum zoom to merge at (default 0) |
| `nearby` | any | `null` | Polygons: join polygons closer than this (pixels) by buffering, unioning and unbuffering |
| `snap` | any | `null` | Lines (drop_short: all): also join ends closer than this (pixels). A zoom table is allowed |
| `tolerance` | any | `null` | Simplification tolerance after merging (pixels; zoom table allowed) |
| `trim_buffer` | number or null | `null` | Lines (drop_short: all): after joining, remove parts farther than this (pixels) outside the tile |
| `unless` | string or null | `null` | Features where this attribute (usually a `_` temporary) is truthy are not merged and are kept as is (placed first). `${...}` is evaluated with the feature's attributes and `$zoom` |

<a id="rawmergemulti"></a>

## Multi-feature merge (`RawMergeMulti`)

Merge into multi-features

| Name | Type | Default | Description |
|---|---|---|---|
| `aggregate` | map of string | `{}` | How merged features' attribute values are computed (same as merge_lines' `aggregate`) |
| `group_by` | array of string or null | `null` | Merge features with equal values of these attributes and drop other attributes (except those in `aggregate`) |
| `max_zoom` | integer or null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `unless` | string or null | `null` | Do not merge features where this attribute (usually a `_` temporary) is truthy (`${...}` allowed) |

<a id="rawcluster"></a>

## Point clustering (`RawCluster`)

Point clustering

| Name | Type | Default | Description |
|---|---|---|---|
| `aggregate` | map of string | `{}` | Attribute -> aggregation (sum / product / min / max / mean / comma / concat / arbitrary / arbitrary_non_null) |
| `comma` | array of string | `[]` | Attributes set to the distinct values of clustered points joined by commas |
| `count` | string or null | `null` | Attribute for the cluster count (default `point_count`; not set on single points) |
| `distance` *(required)* | number | — | Clustering distance (pixels on a 256-pixel tile) |
| `max` | array of string | `[]` | Numeric attributes set to the maximum over clustered points |
| `max_zoom` | integer or null | `null` | Cluster up to this zoom (default one below max zoom) |
| `mean` | array of string | `[]` | Numeric attributes averaged over clustered points |
| `min` | array of string | `[]` | Numeric attributes set to the minimum over clustered points |
| `min_zoom` | integer | `0` |  |
| `sum` | array of string | `[]` | Numeric attributes summed over clustered points |

<a id="rawdroprate"></a>

## Point thinning by zoom (`RawDropRate`)

Settings for thinning points at low zooms

| Name | Type | Default | Description |
|---|---|---|---|
| `base_zoom` | integer or null | `null` | Keep all points at and above this zoom (default: the schema's max zoom) |
| `lines` | boolean | `false` | Thin lines too (positioned at the bbox center; tippecanoe's `--drop-lines`). Default: points only |
| `polygons` | boolean | `false` | Thin polygons too (tippecanoe's `--drop-polygons`) |
| `rate` *(required)* | number | — | Inverse of the fraction of points kept at each lower zoom (tippecanoe default 2.5) |
| `retain_multiplier` | number or null | `null` | Keep this multiple of the points `rate` would keep at each zoom, and mark those `rate` keeps with `retain_points_multiplier_first: true` (filtering on `["has", "retain_points_multiplier_first"]` in a style gives the `rate` look; tippecanoe's `--retain-points-multiplier`, default 1) |

<a id="rawpointdensity"></a>

## `point_density` (`RawPointDensity`)

Point density settings

**Type:** boolean or [RawPointDensityWith](/reference/schema/postprocessing/#rawpointdensitywith)

<a id="rawpointdensitywith"></a>

## Point density settings (`RawPointDensityWith`)

| Name | Type | Default | Description |
|---|---|---|---|
| `attribute` | string or null | `null` | Attribute to store the count in (default `point_density`) |
| `max_zoom` | integer or null | `null` | Store up to this zoom (default max zoom) |
| `min_zoom` | integer | `0` |  |
| `radius` | number or null | `null` | Counting radius (pixels on a 256-pixel tile, default 16). At or below the layer buffer, values match across tile edges |

<a id="rawsharedborders"></a>

## `shared_borders` / `shared_nodes` (`RawSharedBorders`)

Settings for simplifying shared polygon borders or shared line nodes

**Type:** boolean or [RawSharedBordersWith](/reference/schema/postprocessing/#rawsharedborderswith)

<a id="rawsharedborderswith"></a>

## Shared borders settings (`RawSharedBordersWith`)

| Name | Type | Default | Description |
|---|---|---|---|
| `at_max_zoom` | number or null | `null` | Tolerance at max zoom (pixels; defaults to `tolerance`, or 0.0625 if that is omitted too; 0 disables simplification) |
| `tolerance` | any | `null` | Simplification tolerance (pixels; a zoom table is allowed). Default 0.1 (0.0625 at max zoom, same as the rule default) |

<a id="rawsimplifyalgorithm"></a>

## Simplification algorithm (`RawSimplifyAlgorithm`)

Simplification method

**Type:** `douglas_peucker` / `visvalingam`
