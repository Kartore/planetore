---
title: Expressions
description: The ${...} expression language for filters, attribute values, zoom rules and tile-stage settings.
---

Expressions are written as strings starting with `${...}` and can be used in conditions (`include_when`, `exclude_when`, `when`, `defer`, `filter`), `min_zoom` / `max_zoom` / `sort_key`, attribute values, `group_by`, `unless`, tile attributes and more.

```yaml
include_when: "${num(admin_level) <= 4 and not has(maritime)}"
min_zoom: "${if(population > 100000, 8, 10)}"
attributes:
  ele_ft: "${round(meters(ele) * 3.2808399)}"
```

Expressions may use `defs.NAME` (named expressions) and `args.NAME` (schema arguments). See [Reuse](/guides/schema/#reuse-args-defs-and-extends).

## Values and variables

- **Names** are tag values (strings). `:` and `.` are allowed in names, as in `name:en`. Tags containing `-` and the like need `tag('ISO3166-1')`.
- **Strings** use single or double quotes. Numbers, `true`, `false` and `null` are literals.
- **Variables** starting with `$` are feature properties:

| Variable | Value |
|---|---|
| `$id` | Original feature ID |
| `$kind` | `node` / `way` / `relation` / empty |
| `$source` | Source name |
| `$source_layer` | Layer name of the source (file name without extension for multi-file sources) |
| `$area` | Polygon area in square meters (latitude-corrected) |
| `$world_area` | Polygon area in equatorial Web Mercator square meters (no latitude correction) |
| `$length` | Line length in meters (latitude-corrected) |
| `$world_length` | Line length in equatorial Web Mercator meters (no latitude correction) |
| `$zoom` | Tile zoom (tile-stage expressions) |
| `$coord` | Coordinate key of a point (for `collect` with `each: vertices`) |
| `$overlap_area` | Overlap area in equatorial Web Mercator square meters when collecting with `each: overlaps` (same unit as `$world_area`) |
| `$closed` | Whether the feature can be a polygon |

Values are strings, numbers, booleans and `null`. Missing tags, failed conversions and division by zero give `null`.

## Operators and truthiness

| Operator | Meaning |
|---|---|
| `+ - * / %` | Arithmetic (and unary `-`). Strings are used as numbers if they parse, otherwise `null`. |
| `< <= > >=` | Numeric comparisons. |
| `== !=` | Compare as numbers if both sides parse as numbers, otherwise as strings (`null == null` is true). |
| `and` / `or` / `not` | Boolean operators (`&&` / `||` / `!` also work). |
| `( ... )` | Grouping. |

`null`, `false`, `0` and the empty string are false; everything else is true.

## Functions

### Tags and types

| Function | Description |
|---|---|
| `tag('key')` | Value of the tag `key` (use for names with `-` etc.) |
| `has(x)` | True if `x` exists and is not empty |
| `coalesce(a, b, ...)` | First non-null, non-empty value |
| `if(cond, then[, else])` | Conditional value |
| `num(x)` | Convert to number (null if it does not parse) |
| `int(x)` | Convert to integer |
| `str(x)` | Convert to string |
| `bool(x)` | Convert to boolean (`""`, `"0"`, `"false"`, `"no"` are false) |
| `typeof(x)` | `string`, `number`, `boolean` or `null` |
| `meters(x)` | Parse a length with units (`m`, `km`, `mi`, `ft`, `nmi`, or feet/inches like `6'2"`) to meters |
| `leading_int(x)` | Leading integer of a string, e.g. `leading_int("A12")` is null, `leading_int("12a")` is 12 |
| `hash(x)` | 53-bit FNV-1a hash of a string (fits losslessly in a JavaScript number) |

### Math

| Function | Description |
|---|---|
| `round(x)`, `floor(x)`, `ceil(x)`, `abs(x)` | Rounding and absolute value |
| `min(a, b, ...)`, `max(a, b, ...)` | Minimum / maximum of the numeric arguments |
| `clamp(x, lo, hi)` | Clamp `x` to `[lo, hi]` |
| `sqrt(x)`, `pow(x, y)`, `log(x)`, `ln(x)`, `log10(x)`, `log2(x)`, `exp(x)` | Powers, square root and logarithms (`log` and `ln` are both natural log) |
| `sin(x)`, `cos(x)`, `tan(x)`, `asin(x)`, `acos(x)`, `atan(x)`, `atan2(y, x)` | Trigonometry |
| `pi()`, `e()` | Constants |

### Strings

| Function | Description |
|---|---|
| `lower(s)`, `upper(s)` | Change case |
| `trim(s)` | Remove surrounding whitespace |
| `concat(a, b, ...)` | Concatenate values as strings |
| `replace(s, from, to)` | Replace all occurrences |
| `starts_with(s, prefix)`, `ends_with(s, suffix)`, `contains(s, sub)` | String tests |
| `len(s)` | Number of characters (Unicode code points) |
| `utf16_len(s)` | Number of UTF-16 code units (like Java's `String.length()`) |
| `in(x, a, b, ...)` | True if `x` equals any of the other arguments (compared as strings) |
| `split(s, sep, i)` | `i`-th part of `s` split by `sep`, trimmed (null if missing) |
| `index_of(s, sub)` | Character index of `sub`, or `-1` |
| `slice(s, start[, end])` | Substring by character index; negative indices count from the end |
| `regex(s, 'pattern')` | First match, or its first group if the pattern has one; null if no match |

### Geometry, zoom and interpolation

| Function | Description |
|---|---|
| `size_zoom(px)` | Smallest zoom at which the feature's measured size (line length or square root of polygon area) reaches `px` pixels on a 256-pixel tile |
| `interpolate(x, x0, y0, x1, y1, ...)` | Linear interpolation between stops |
| `interpolate_exp(base, x, x0, y0, x1, y1, ...)` | Exponential interpolation between stops |
| `step(x, y0, x1, y1, ...)` | `y0` if `x < x1`, otherwise the value for the last threshold `<= x` (same as MapLibre's `step`) |

### Scripts and names

| Function | Description |
|---|---|
| `is_latin(s)` | True if the text contains only Latin characters |
| `remove_latin(s)` | Remove Latin characters |
| `strip_accents(s)` | Remove diacritics |
| `transliterate(s)` | Transliterate Cyrillic, Greek, Hangul, Georgian and Armenian into Latin script |
| `wikidata_name(lang)` | Name in `lang` from the Wikidata translation file, using the feature's `wikidata` tag |

### Japanese text

These need a `segmenter:` in the schema. See [Japanese text](/guides/japanese-text/).

| Function | Description |
|---|---|
| `segment(s)` | Insert line-break opportunities (U+200B) at word boundaries |
| `romanize(name[, reading])` | Romanize a Japanese name (optionally with a kana reading) |

### Joins

Join tables are defined under `joins:`. Functions taking a table and column require the join to have `geometry: true` where geometry is involved.

| Function | Description |
|---|---|
| `join('table', key, 'column')` | Column value for `key` |
| `within('table', 'column')` | Column of the first polygon containing the feature's point |
| `intersects('table', 'column'[, meters])` | Column of the first polygon with any feature vertex inside it or within `meters` of its boundary |
| `near('table', meters, 'column'[, 'compare column', value, ...])` | Column of the first row whose point is within `meters` and where any compare column equals the value (case-insensitive; any row within `meters` if no compare columns are given) |

### Relations and collect tables

Relation definitions are written under `relations:`, collect tables under `collect:`. The definition and value names are quoted strings.

| Function | Description |
|---|---|
| `rel_count('def'[, 'condition value'])` | Number of relations of this definition (optionally with a truthy condition value) |
| `rel_min('def', 'value'[, 'condition'])` | Minimum numeric value across the relations |
| `rel_max('def', 'value'[, 'condition'])` | Maximum numeric value |
| `rel_first('def', 'value'[, 'condition'])` | Value from the first relation (in `sort_by` order) |
| `rel_any('def', 'value'[, 'condition'])` | True if any relation has a truthy value |
| `rel_list('def', 'value', 'separator'[, 'condition'])` | Distinct non-empty values joined by the separator |
| `rel_get('def', 'value', index[, 'condition'])` | The `index`-th distinct non-empty value (from 0) |
| `agg('collect', key)` | Value from a collect table |
| `side('collect', 'left' \| 'right'[, meters])` | Value of the polygon on the left or right of a line (sampled at `meters` offset, default 10), from a collect with `each: relations` and `reduce: rings` |
