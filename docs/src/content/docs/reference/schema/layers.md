---
title: "Layers and feature rules"
description: "Layers, feature rules, attributes, ordering, limits and tile-stage settings."
---

Layers, feature rules, attributes, ordering, limits and tile-stage settings. Generated from `planetore.schema.json`; see the [Schema guide](/guides/schema/) for examples.

<a id="rawlayer"></a>

## Layer (`RawLayer`)

| Name | Type | Default | Description |
|---|---|---|---|
| `clip` | [RawClip](/reference/schema/output/#rawclip) or null | — | Clip features to tiles (default `true`). `false` writes whole features to every tile they touch (tippecanoe's `--no-clipping`); `single_tile` writes them unclipped only to the tile holding the first vertex per zoom (tippecanoe's `--no-duplication`). Large features make tiles large since each tile holds the whole shape |
| `cluster` | [RawCluster](/reference/schema/postprocessing/#rawcluster) or null | — | Cluster nearby points into one and store the count in an attribute (tippecanoe's `--cluster-distance`) |
| `coalesce_as_needed` | [RawAsNeeded](/reference/schema/layers/#rawasneeded) | — | Coalesce when a tile exceeds a limit (size or feature count). `true` merges features of this layer with identical attributes and sort order into one multi-feature before dropping (shapes unchanged, also at max zoom; the merged ID is the first feature's ID with the kind digit set to 0). `densest` / `fraction` / `smallest` pick features as `drop_as_needed` does but add their shapes to a nearby kept feature instead of discarding them (kept feature's attributes; not at max zoom; tippecanoe's `--coalesce-*-as-needed`) |
| `dedupe` | [RawDedupe](/reference/schema/layers/#rawdedupe) or null | — | Remove duplicate features with identical values within a tile |
| `description` | string | `""` | Layer description (written to `vector_layers` metadata) |
| `drop_as_needed` | [RawAsNeeded](/reference/schema/layers/#rawasneeded) | — | Thin this layer's features when a tile exceeds the limit (`build --max-tile-size`, default 500 KiB); not at max zoom. `true` drops points from dense areas, short lines and small polygons first. Also `densest` (dense areas first for all), `fraction` (an even fraction everywhere) and `smallest` (smallest lines / polygons first, points by fraction); tippecanoe's `--drop-*-as-needed` |
| `drop_rate` | [RawDropRate](/reference/schema/postprocessing/#rawdroprate) or null | — | Thin points at low zooms (tippecanoe's `--drop-rate` / `--base-zoom`). Each zoom below `base_zoom` keeps `1 / rate` of the points |
| `extent` | integer or null | `null` | MVT layer extent (power of two from 256 to 8192, default 4096; smaller values coarsen coordinates to shrink tiles) |
| `features` *(required)* | array of [RawRule](/reference/schema/layers/#rawrule) | — | Feature rules that emit features into this layer |
| `filter` | [RawTileFilters](/reference/schema/layers/#rawtilefilters) or null | — | Condition for keeping features at the tile stage (applied first in post-processing) |
| `gamma` | number or null | `null` | Reduce points clustered within 1 pixel to n^(1/gamma) for a cluster of n (not at max zoom; tippecanoe's `-g` / `--gamma`; with 2, a cluster of 100 becomes 10) |
| `id` *(required)* | string | — | Layer name in the output tiles |
| `label_grid` | [RawLabelGrid](/reference/schema/layers/#rawlabelgrid) or null | — | Thin point labels with a grid and optionally assign ranks |
| `limit` | array of [RawLimit](/reference/schema/layers/#rawlimit) | — | Limit the number of features (N per tile in attribute order, or one per grid cell of the tile) |
| `max_size` | number or null | `null` | Max size of this layer in a tile (KiB, uncompressed MVT). Features at the end of the order are dropped beyond it |
| `max_zoom` | integer or null | `null` | Maximum zoom written to `vector_layers` (derived from rules by default) |
| `merge_lines` | [RawMerge](/reference/schema/postprocessing/#rawmerge) or null | — | Merge line features with identical attributes within each tile |
| `merge_multi` | [RawMergeMulti](/reference/schema/postprocessing/#rawmergemulti) or null | — | Merge points / lines / polygons with identical attributes into one multi-feature (shapes unchanged) |
| `merge_polygons` | [RawMerge](/reference/schema/postprocessing/#rawmerge) or null | — | Merge polygon features with identical attributes within each tile |
| `min_zoom` | integer or null | `null` | Minimum zoom written to `vector_layers` (derived from rules by default) |
| `order_by` | array of [RawOrderKey](/reference/schema/layers/#raworderkey) | — | Reorder features in a tile (draw order) at the end of post-processing (default: `sort_key` order). A list of attribute names (ascending), `{attribute: name, descending: true}`, or size `{size: true}` (length for lines, area for polygons; `descending: true` for largest first). Ties fall through to the next key, then `sort_key` order (tippecanoe's `--order-by` / `--order-descending-by` / `--order-smallest-first` / `--order-largest-first`) |
| `output_attributes` | array of string or null | `null` | Attribute names to output (`*` and `?` wildcards). Others are removed at the end of post-processing |
| `point_density` | [RawPointDensity](/reference/schema/postprocessing/#rawpointdensity) or null | — | Store per point the number of points nearby, itself included (like tippecanoe's `--calculate-feature-density`). `true` (attribute `point_density`, radius 16 pixels) or `{attribute, radius, min_zoom, max_zoom}` |
| `remove_filled` | [RawRemoveFilled](/reference/schema/layers/#rawremovefilled) or null | — | Remove polygons covering the whole tile (`true`, or `${...}` evaluated with attributes and `$zoom`) |
| `shared_borders` | [RawSharedBorders](/reference/schema/postprocessing/#rawsharedborders) or null | — | Simplify shared polygon borders consistently (tippecanoe's `--detect-shared-borders`). Polygons are not simplified when sliced; at the tile stage, points where two or more polygons meet are kept and the borders between are simplified identically (no gaps or overlaps between neighbors). `true` or `{tolerance: pixels}` |
| `shared_nodes` | [RawSharedBorders](/reference/schema/postprocessing/#rawsharedborders) or null | — | Simplify lines keeping points shared with other lines, such as intersections (tippecanoe's `--no-simplification-of-shared-nodes`). Lines are not simplified when sliced; at the tile stage, points occurring twice or more and endpoints are kept and the rest is simplified. `true` or `{tolerance: pixels, at_max_zoom: pixels}` |
| `simplify_algorithm` | [RawSimplifyAlgorithm](/reference/schema/postprocessing/#rawsimplifyalgorithm) or null | — | Simplification method (`douglas_peucker` / `visvalingam`, default `douglas_peucker` as in Planetiler). `visvalingam` removes points whose triangle with their neighbors has an area below the squared tolerance (tippecanoe's `--visvalingam`) |
| `tile_attributes` | [RawTileAttributes](/reference/schema/layers/#rawtileattributes) or null | — | Attributes computed at the tile stage (values varying with `$zoom`, aggregates after merging) |
| `zoom_element` | array of string | `[]` | Attributes whose value is a per-zoom array (JSON array string). Zoom z uses element z (or the last) |

<a id="rawrule"></a>

## Feature rule (`RawRule`)

| Name | Type | Default | Description |
|---|---|---|---|
| `all_attributes` | [RawAllAttributes](/reference/schema/layers/#rawallattributes) | — | Output every source attribute (tag) as is; values that parse as numbers / booleans become numbers / booleans. Names in `attributes` use only that definition. `{include: [...], exclude: [...]}` filters names (`*` and `?` wildcards) |
| `attributes` | object | `{}` | Attributes (name -> value: constant, {tag}, `${...}`, match / coalesce / join, {value, min_zoom}) |
| `bbox` | array of number or null | `null` | Clip features to this area (`[west, south, east, north]` in degrees) |
| `buffer` | any | `null` | Buffer outside the tile (pixels; a zoom table is allowed) |
| `defer` | any | `null` | Evaluate after all sources are read (true or a condition; for rules reading collect tables with `agg` / `side`) |
| `exclude_when` | any | `null` | Exclusion condition |
| `for_each_relation` | string or null | `null` | Emit one feature per relation of this definition the feature belongs to (rel_ functions only see that relation) |
| `geometry` *(required)* | `point` / `line` / `polygon` / `label_point` / `centroid` / `centroid_if_convex` / `innermost_point` | — | Output geometry |
| `geometry_from` | any | `null` | Look up the geometry from a join table (`geometry: true`): `{join, on, else: label_point \| skip}` (default `skip`) |
| `id` | any | `null` | Tile feature ID (non-negative integer; expressions and `{tag: code, type: integer}` allowed). If omitted or empty, `source ID × 10 + kind` (OSM: node 1 / way 2 / relation 3, others 0) |
| `include_when` | any | `null` | Condition (tag map, a list means "any", `${...}`, all_of / any_of / not) |
| `keep_small` | boolean | `false` | Instead of dropping lines / polygons below `min_pixel_size`, keep them with probability proportional to length / area as a segment of `min_pixel_size` length or a `min_pixel_size` square (total length / area is roughly preserved, so the distribution of small features shows at low zooms; like tippecanoe's tiny polygon reduction). Default false (drop) |
| `max_zoom` | any | `null` | Max zoom (number, expression, match) |
| `min_pixel_size` | any | `null` | Drop lines / polygons smaller than this (pixels; a zoom table is allowed; values may be `${...}`) |
| `min_zoom` | any | `null` | Min zoom (number, expression, match) |
| `names` | any | `null` | Name attributes (`openmaptiles` or {preset, languages, min_zoom, name, from_relation, transliterate}) |
| `num_points_attr` | string or null | `null` | Attribute storing the vertex count after simplification (usually a `_` temporary, used in post-processing) |
| `simplify_at_max_zoom` | number or null | `null` | Simplification tolerance at max zoom (pixels; default: the smaller of `simplify_tolerance` and 0.0625). `0` disables simplification at max zoom (tippecanoe's `--simplify-only-low-zooms`) |
| `simplify_outward_only` | boolean | `false` | Simplify polygons only outward (no gaps between neighbors, slight overlaps instead) |
| `simplify_tolerance` | any | `null` | Simplification tolerance (pixels; a zoom table is allowed; values may be `${...}`) |
| `sort_key` | any | `null` | Draw order (smaller first) |
| `source` *(required)* | [OneOrMany](/reference/schema/sources/#oneormany) | — | Source name (one or a list) |

<a id="rawallattributes"></a>

## `all_attributes` (`RawAllAttributes`)

`all_attributes`: `true` or a filter on names to keep

**Type:** boolean or [RawAllAttributesFilter](/reference/schema/layers/#rawallattributesfilter)

<a id="rawallattributesfilter"></a>

## `all_attributes` filter (`RawAllAttributesFilter`)

| Name | Type | Default | Description |
|---|---|---|---|
| `exclude` | array of string | `[]` | Names to exclude |
| `include` | array of string | `[]` | Names to keep (all if omitted) |
| `types` | map of string | `{}` | Attribute types (name -> `string` / `int` / `float` / `bool`; `*` and `?` wildcards in names). Inferred from the value if omitted. Attributes that do not convert (e.g. `abc` as `int`) are not output |

<a id="rawasneeded"></a>

## `drop_as_needed` / `coalesce_as_needed` (`RawAsNeeded`)

`drop_as_needed` / `coalesce_as_needed`: `true` / `false` or a strategy

**Type:** boolean or [RawThin](/reference/schema/layers/#rawthin)

<a id="rawthin"></a>

## Thinning strategy (`RawThin`)

**Type:** `densest` / `fraction` / `smallest`

<a id="raworderkey"></a>

## `order_by` key (`RawOrderKey`)

Sort key

**Type:** string or [RawOrderKeyWith](/reference/schema/layers/#raworderkeywith)

<a id="raworderkeywith"></a>

## `order_by` key settings (`RawOrderKeyWith`)

| Name | Type | Default | Description |
|---|---|---|---|
| `attribute` | string or null | `null` | Order by attribute value (numbers numerically, strings lexically, numbers first; features without the value last) |
| `descending` | boolean | `false` | Descending order |
| `size` | boolean | `false` | Order by size (length for lines, area for polygons, 0 for points) |

<a id="rawtilefilters"></a>

## Tile filters (`RawTileFilters`)

**Type:** [RawTileFilter](/reference/schema/layers/#rawtilefilter) or array of [RawTileFilter](/reference/schema/layers/#rawtilefilter)

<a id="rawtilefilter"></a>

## Tile filter (`RawTileFilter`)

Condition for keeping features at the tile stage

| Name | Type | Default | Description |
|---|---|---|---|
| `after_merge` | boolean | `false` | Apply after merging lines / polygons (and into multi-features); default: first in post-processing |
| `keep` *(required)* | string | — | Attribute name (kept when truthy) or `${...}` evaluated with attributes and `$zoom` |
| `max_zoom` | integer or null | `null` |  |
| `min_zoom` | integer | `0` |  |

<a id="rawtileattributes"></a>

## Tile attributes (`RawTileAttributes`)

Attributes computed at the tile stage (`tile_attributes`): name -> `${...}` (evaluated with
attributes, `$zoom` and `$id`) or a value. null removes the attribute. Name `$id` sets the
feature ID (null writes no ID)

**Type:** object or array of [RawTileAttributeSet](/reference/schema/layers/#rawtileattributeset)

<a id="rawtileattributeset"></a>

## Tile attribute set (`RawTileAttributeSet`)

| Name | Type | Default | Description |
|---|---|---|---|
| `before_merge` | boolean | `false` | Compute before merging lines / polygons (default: after) |
| `max_zoom` | integer or null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `set` *(required)* | object | — |  |

<a id="rawgroupby"></a>

## `group_by` (`RawGroupBy`)

`group_by`: `${...}` or a list of attribute names

**Type:** string or array of string

<a id="rawlimit"></a>

## Feature limit (`RawLimit`)

Feature count limit

| Name | Type | Default | Description |
|---|---|---|---|
| `by` *(required)* | string | — | Attribute to order by (features without the value last) |
| `count` | integer or null | `null` | Number to keep within the tile (and buffer) |
| `max_zoom` | integer or null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `order` | string or null | `null` | lowest (keep smallest first, default) or highest |
| `regions` | number or null | `null` | Number of regions the tile is split into (1, 4, 16, ..., 16384; rounded to the nearest power of 4). One feature is kept per region |
| `where` | string or null | `null` | Features to limit (attribute name or `${...}`; all if omitted). Other features are kept |

<a id="rawdedupe"></a>

## Dedupe (`RawDedupe`)

Remove duplicates within a tile

| Name | Type | Default | Description |
|---|---|---|---|
| `by` *(required)* | string | — | Among features with the same value of this attribute (usually a `_` temporary), keep the first in order |
| `max_zoom` | integer or null | `null` |  |
| `min_zoom` | integer | `0` |  |
| `prefer` | string or null | `null` | Prefer features where this attribute is truthy (replaces a kept one where it is falsy) |

<a id="rawremovefilled"></a>

## `remove_filled` (`RawRemoveFilled`)

**Type:** boolean or string

<a id="rawlabelgrid"></a>

## Label grid (`RawLabelGrid`)

Label thinning (point features)

| Name | Type | Default | Description |
|---|---|---|---|
| `keep_within` | number or null | `null` | After ranking, remove points farther than this (pixels) outside the tile |
| `limit` | any | `null` | Max features per cell (0 for no limit). A zoom table is allowed |
| `limit_only_if` | string or null | `null` | Only features where this attribute is truthy are dropped by the limit (others still count) |
| `max_zoom` | integer or null | `null` | Thin up to this zoom (default one below max zoom) |
| `only_if` | string or null | `null` | Only features where this attribute (usually a `_` temporary) is truthy go into the grid; others are counted as one gridless group |
| `rank` | string or null | `null` | Attribute for the rank within the cell (from 1). Ranks are set at all zooms |
| `rank_points_only` | boolean | `false` | Set the rank only on points (and only where only_if is truthy, if given) |
| `rank_start` | integer or null | `null` | First rank (default 1) |
| `size` *(required)* | number | — | Grid cell size (pixels) |
