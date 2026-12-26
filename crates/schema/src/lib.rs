//! Schema YAML -> internal representation, and the plugin driven by the schema.
//!
//! ```yaml
//! name: minimal
//! attribution: "© OpenStreetMap contributors"
//! minzoom: 0
//! maxzoom: 14
//! sources:
//!   osm:
//!     type: osm
//!     path: data/hokkaido-latest.osm.pbf
//! layers:
//!   - id: transportation
//!     features:
//!       - source: osm
//!         geometry: line
//!         include_when: {highway: [motorway, trunk, primary]}
//!         min_zoom: {match: [{when: {highway: motorway}, value: 5}], default: 8}
//!         attributes:
//!           class: {tag: highway}
//! ```
//!
//! External data (`type` defaults from the extension) and tables joined by key:
//!
//! ```yaml
//! sources:
//!   cities: {path: data/cities.fgb}
//!   stats: {path: data/stats.csv}
//! joins:
//!   stats: {source: stats, key: code}
//! layers:
//!   - id: city
//!     features:
//!       - source: cities
//!         geometry: polygon
//!         attributes:
//!           population: {join: stats, on: {tag: code}, field: population, type: integer}
//! ```
//!
//! Trying every rule on every input feature is slow, so the tags each rule requires are extracted
//! from its conditions and indexed by key and key/value ([`TagIndex`]).

mod args;
pub mod calc;
pub mod collect;
pub mod expr;
mod extends;
pub mod output;
pub mod relations;
mod schema_doc;
pub mod spatial;
mod yaml_locate;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use planetore_core::merge::{
    LineMerge, PolygonMerge, merge_lines, merge_nearby_polygons, merge_polygons,
};
use planetore_core::{
    Attr, Feature, GeometryType, LayerId, LayerInfo, LayerRegistry, Plugin, RelationInfo,
    SourceFeature, TileCoord, TileFeature, TileGeometry, Value,
};
use serde::Deserialize;
use serde_json::Value as J;

pub use args::ArgValues;
pub use calc::{Calc, Ctx};
pub use expr::{Expr, Filter, JoinLoad, JoinTable, Joins};
pub use output::{Bounds, Output, parse_bounds};
pub use relations::RelationStore;

/// Schema YAML as written
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "planetore schema")]
struct RawSchema {
    /// Location of this JSON Schema (for editor completion in JSON; ignored when loading)
    #[serde(rename = "$schema", default)]
    #[allow(dead_code)]
    schema: Option<String>,
    /// Schema arguments (name -> default, or {default, description}). `${args.NAME}` in strings is
    /// replaced with the value; override with `planetore build --arg NAME=VALUE`
    #[serde(default)]
    #[allow(dead_code)]
    args: BTreeMap<String, J>,
    /// Named expressions (name -> expression). `defs.NAME` in expressions is replaced with `(expr)`.
    /// Expressions may reference each other and use `args.NAME`
    #[serde(default)]
    #[allow(dead_code)]
    defs: BTreeMap<String, String>,
    /// Base schemas (relative to this file; a list is merged in order). `layers` with the same `id`
    /// and `plugins` / `patches` with the same `name` replace the base in place, new ones are appended.
    /// `sources`, `joins`, `relations`, `collect`, `args` and `defs` are replaced per name, `output`
    /// per field; other keys replace the base's
    #[serde(default)]
    #[allow(dead_code)]
    extends: Option<OneOrMany>,
    /// Layers to remove from the `extends` base schemas
    #[serde(default)]
    #[allow(dead_code)]
    remove_layers: Vec<String>,
    /// Tileset name (PMTiles metadata)
    name: String,
    #[serde(default)]
    description: String,
    /// Attribution shown on the map (HTML)
    #[serde(default)]
    attribution: String,
    #[serde(default)]
    minzoom: u8,
    #[serde(default = "default_maxzoom")]
    maxzoom: u8,
    /// Inputs (name -> definition)
    #[serde(default)]
    sources: BTreeMap<String, SourceDef>,
    /// Tables looked up by key (name -> definition), for the expression functions join / within /
    /// near / intersects, collect's `each: overlaps` and the rule's geometry_from
    #[serde(default)]
    joins: BTreeMap<String, RawJoin>,
    /// Pass OSM relation values to their members (name -> definition); read with rel_ functions
    #[serde(default)]
    #[schemars(schema_with = "schema_doc::relations")]
    relations: BTreeMap<String, J>,
    /// Tables aggregated while reading (name -> definition); read with agg / side in defer rules and
    /// layer filters
    #[serde(default)]
    #[schemars(schema_with = "schema_doc::collects")]
    collect: BTreeMap<String, J>,
    #[serde(default)]
    layers: Vec<RawLayer>,
    /// Built-in Rust plugins and WASM plugins (entries with `wasm:`)
    #[serde(default)]
    #[schemars(schema_with = "schema_doc::plugins")]
    plugins: Vec<PluginDef>,
    /// Morphological analyzer that inserts line-break hints (U+200B) at word boundaries in labels.
    /// Applies to the expression `segment()` and to the attributes chosen by `layers` / `attributes`
    #[serde(default)]
    segmenter: Option<RawSegmenter>,
    /// Wikidata name translation file (made by `planetore wikidata`, relative to the schema). Fills
    /// `name:xx` missing from tags using translations of the OSM `wikidata` tag. `build --wikidata`
    /// takes precedence
    #[serde(default)]
    wikidata: Option<RawWikidata>,
    /// Output settings (file, bounds, tile format and compression, size / feature limits, tilestats).
    /// Defaults for `planetore build` `-o`, `--bounds`, `--tile-type`, `--tile-compression`,
    /// `--max-tile-size`, `--max-tile-features`, `--fail-on-oversize` and `--tilestats` (options
    /// given take precedence)
    #[serde(default)]
    output: Option<output::RawOutput>,
    /// Patches: after tiling, delete or cut features of some sources where they meet a mask
    /// polygon, and add features from other files (applied in order)
    #[serde(default)]
    patches: Vec<RawPatch>,
}

/// One entry of `patches:`
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawPatch {
    /// Patch name. With `insert`, also the name of the source that reads the inserted files (layer
    /// rules and plugins pick their features up by this name)
    name: String,
    /// File of mask polygons (GeoJSON / GeoPackage / FlatGeobuf / ...; `*` / `?` in the last
    /// component reads all matching files). Points and lines in it are ignored
    mask: String,
    /// Sources whose features are deleted or cut under the mask
    targets: Vec<String>,
    /// `clip` (default): keep the parts outside the mask. `drop`: delete a whole feature, from every
    /// tile and zoom, when any part of it meets the mask
    #[serde(default)]
    mode: PatchMode,
    /// Only target features of these layers (all layers if omitted)
    #[serde(default)]
    layers: Option<Vec<String>>,
    /// Files whose features are added as ordinary features of the source named `name` (`*` / `?`
    /// in the last component; all files must be of one format)
    #[serde(default)]
    insert: Option<Patterns>,
}

/// What a patch does to targeted features that meet its mask
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PatchMode {
    /// Keep the parts outside the mask
    #[default]
    Clip,
    /// Delete the whole feature, from every tile and zoom, if any part of it meets the mask
    Drop,
}

/// A loaded `patches:` entry
#[derive(Debug, Clone)]
pub struct PatchDef {
    pub name: String,
    /// Mask file (resolved; may contain `*` / `?` in the last component)
    pub mask: PathBuf,
    pub targets: Vec<String>,
    pub mode: PatchMode,
    pub layers: Option<Vec<String>>,
    /// Source reading the `insert` files (named after the patch; added to `sources`)
    pub insert_source: Option<String>,
}

/// `wikidata: data/wikidata_names.json` or `{path: ..., optional: true}`
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawWikidata {
    Path(PathBuf),
    Full(RawWikidataFull),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawWikidataFull {
    /// Translation file (relative to the schema)
    path: PathBuf,
    /// If the file is missing, warn and continue without translations
    #[serde(default)]
    optional: bool,
}

/// Wikidata name translation file
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikidataDef {
    /// Resolved against the schema's directory
    pub path: PathBuf,
    /// Continue without translations if the file is missing
    pub optional: bool,
}

/// Morphological analyzer settings
///
/// ```yaml
/// segmenter:
///   dictionary: data/sudachi/system.dic   # SudachiDict V1 (in the sudachidict_core wheel)
///   download: sudachidict-core            # build --download fetches it if missing
///   optional: true                        # continue without segmenting if the dictionary is missing
///   layers: [place, poi]                  # all layers if omitted
///   attributes: [name, "name:ja"]         # only the expression segment() if omitted
/// ```
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawSegmenter {
    /// Morphological analyzer: sudachi (default), lindera (planetore built with the `lindera`
    /// feature), or a name a Rust plugin provides (its `tokenizer` hook)
    #[serde(default)]
    engine: Option<String>,
    /// Dictionary (relative to the schema). sudachi: a SudachiDict V1 system.dic; lindera: the
    /// directory of an unpacked Lindera dictionary release (IPADIC, UniDic, ...); a plugin engine:
    /// passed to the plugin
    #[serde(default)]
    dictionary: Option<PathBuf>,
    /// Config file. sudachi: sudachi.json (e.g. userDict for user dictionaries; Sudachi's default if
    /// omitted); a plugin engine: passed to the plugin
    #[serde(default)]
    config: Option<PathBuf>,
    /// If the dictionary file is missing, warn and continue without segmenting
    #[serde(default)]
    optional: bool,
    /// Dictionary that `build --download` fetches into `dictionary` when it is missing (also
    /// `planetore dict download NAME PATH`): sudachidict-core (engine sudachi), lindera-ipadic,
    /// lindera-unidic, lindera-sudachidict or lindera-ipadic-neologd (engine lindera)
    #[serde(default)]
    download: Option<String>,
    /// Do not make chunks shorter than this (characters). Default 2
    #[serde(default)]
    min_chars: Option<usize>,
    /// Layers whose `attributes` are segmented. All layers if omitted
    #[serde(default)]
    layers: Option<Vec<String>>,
    /// Attributes to segment (set by names or attributes, e.g. [name, "name:ja"]). Only the expression
    /// segment() if omitted
    #[serde(default)]
    attributes: Vec<String>,
    /// TSV of names and human-given readings (made from an OSM PBF by `planetore readings`; one
    /// `name<TAB>reading[<TAB>count]` per line, lines starting with `#` are skipped). Per-word readings
    /// are learned and added to Sudachi; an exact name match uses its reading. Warns if missing
    #[serde(default)]
    readings: Vec<PathBuf>,
    /// Romanize Japanese names (the expression `romanize()` and names' name:latin / name_int)
    #[serde(default)]
    romanize: Option<RawRomanize>,
}

/// Romanization settings
///
/// ```yaml
/// segmenter:
///   dictionary: data/sudachi/system.dic
///   readings: [data/readings.tsv]
///   romanize:
///     long_vowels: macron     # macron (Ōdōri) / double (Oodoori) / omit (Odori)
///     spelling: modern        # modern (kanpai, icchi) / traditional (Shimbashi, Kutchan)
/// ```
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawRomanize {
    /// Long vowels: macron (default; ā ū ē ō, the basic form of the 2025 Cabinet Notice on romaji) /
    /// double (repeated vowels: oo, ou; allowed by the notice) / omit (Tokyo; common on road signs)
    #[serde(default)]
    long_vowels: Option<String>,
    /// Spelling: modern (default; per the notice, n before b/m/p and c before ch: kanpai, icchi) /
    /// traditional (traditional Hepburn: Shimbashi, Kutchan; passports, road signs, station names)
    #[serde(default)]
    spelling: Option<String>,
    /// Name tags to romanize (searched in order). Default [name:ja, name]
    #[serde(default)]
    from: Option<Vec<String>>,
    /// Tags with human-given readings (searched in order). Default [name:ja-Hira, name:ja-Kana,
    /// name:ja_kana]
    #[serde(default)]
    reading_tags: Option<Vec<String>>,
    /// Fill names' name:latin (and name_int when name:en and int_name are absent) with romaji when
    /// there is no other Latin name. Default true; false limits romanization to the expression romanize()
    #[serde(default)]
    names: Option<bool>,
    /// Layers whose names are filled. Defaults to the segmenter's `layers`
    #[serde(default)]
    layers: Option<Vec<String>>,
}

/// Settings for filling names' name:latin with romaji
#[derive(Debug, Clone)]
pub struct RomanizeDef {
    pub segmenter: expr::SegmenterRef,
    /// Name tags to romanize
    pub from: Vec<String>,
    /// Tags with human-given readings
    pub reading_tags: Vec<String>,
}

/// Rust plugin settings (the CLI builds the built-in plugin by name)
///
/// ```yaml
/// plugins:
///   - name: openmaptiles
///     sources: [osm, natural_earth]   # sources the plugin reads
///     languages: [en, ja]             # other keys are passed to the plugin as its config
/// ```
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct PluginDef {
    pub name: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(flatten)]
    pub options: serde_json::Map<String, J>,
}

/// Simple wildcard supporting only `*` and `?`
fn wildcard(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.split_first(), name.split_first()) {
        (None, None) => true,
        (Some((b'*', rest)), _) => {
            wildcard(rest, name) || (!name.is_empty() && wildcard(pattern, &name[1..]))
        }
        (Some((b'?', rest)), Some((_, n))) => wildcard(rest, n),
        (Some((p, rest)), Some((c, n))) if p == c => wildcard(rest, n),
        _ => false,
    }
}

/// Expands `*` / `?` in the last path component (sorted by name); other paths pass through
pub fn expand_glob(path: &Path) -> Result<Vec<PathBuf>> {
    expand_paths(
        Path::new(""),
        &OneOrMany::One(path.to_string_lossy().into_owned()),
    )
}

/// Resolves paths and expands `*` / `?` in the last component (sorted by name)
fn expand_paths(base: &Path, patterns: &OneOrMany) -> Result<Vec<PathBuf>> {
    let patterns = match patterns {
        OneOrMany::One(p) => std::slice::from_ref(p),
        OneOrMany::Many(v) => v.as_slice(),
    };
    let mut out = Vec::new();
    for p in patterns {
        let path = base.join(p);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("bad path '{p}'"))?;
        if !name.contains(['*', '?']) {
            out.push(path);
            continue;
        }
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("read {} for '{p}'", dir.display()))?
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| wildcard(name.as_bytes(), n.as_bytes()))
            })
            .map(|e| e.path())
            .collect();
        if found.is_empty() {
            bail!("no file matches '{p}'");
        }
        found.sort();
        out.extend(found);
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawJoin {
    /// Name of the source (defined under `sources:`) to read the table from
    source: String,
    /// Column used as the lookup key
    key: String,
    /// Also read geometries (required for `within()` / `near()` / `intersects()`, collect's
    /// `each: overlaps`, and the rule's `geometry_from`)
    #[serde(default)]
    geometry: bool,
    /// For multi-file sources, the file to read (name without extension, same as `$source_layer`)
    #[serde(default)]
    layer: Option<String>,
}

fn default_maxzoom() -> u8 {
    14
}

/// Input source definition. Type-specific settings stay in `options`
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub struct SourceDef {
    /// osm / geojson / flatgeobuf / geopackage / shapefile / csv / geoparquet / gml / kml / gpx.
    /// Inferred from the extension if omitted
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    /// Path. `*` / `?` in the last component reads all matching files (external data only)
    pub path: PathBuf,
    /// Continue without reading if the file is missing
    #[serde(default)]
    pub optional: bool,
    /// When the file is missing, `build --download` fetches it from here into `path` (http / https).
    /// A zip URL with a non-zip `path` is extracted so the file of the same name lands at `path`. If
    /// `path` is a pattern like `*.shp`, list URLs; each zip is extracted into `path`'s directory
    /// (`ne_10m_lakes.zip` is fetched if `ne_10m_lakes.shp` is missing)
    #[serde(default)]
    pub url: Option<Patterns>,
    /// When `path` is a zip, which files inside to read (paths in the zip; `*` also matches `/`, e.g.
    /// `*/UTF-8/*_RailroadSection.geojson`; a list matches any). All readable files if omitted
    #[serde(default)]
    pub files: Option<Patterns>,
    #[serde(flatten)]
    pub options: BTreeMap<String, J>,
    /// More paths read after `path` (patterns like `path`; set for patch `insert` sources)
    #[serde(skip)]
    pub extra_paths: Vec<PathBuf>,
}

impl SourceDef {
    /// `path` and `extra_paths` with `*` / `?` expanded
    pub fn expand_paths(&self) -> Result<Vec<PathBuf>> {
        let mut out = expand_glob(&self.path)?;
        for p in &self.extra_paths {
            out.extend(expand_glob(p)?);
        }
        Ok(out)
    }

    /// Patterns of `files` (None if not written)
    pub fn files(&self) -> Option<&[String]> {
        self.files.as_ref().map(Patterns::as_slice)
    }

    /// The `url` list (empty if not written)
    pub fn urls(&self) -> &[String] {
        self.url.as_ref().map_or(&[], Patterns::as_slice)
    }
}

/// Pattern written as one value or a list
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Patterns {
    One(String),
    Many(Vec<String>),
}

impl Patterns {
    pub fn as_slice(&self) -> &[String] {
        match self {
            Patterns::One(s) => std::slice::from_ref(s),
            Patterns::Many(v) => v,
        }
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLayer {
    /// Layer name in the output tiles
    id: String,
    /// Layer description (written to `vector_layers` metadata)
    #[serde(default)]
    description: String,
    /// Merge line features with identical attributes within each tile
    #[serde(default)]
    merge_lines: Option<RawMerge>,
    /// Merge polygon features with identical attributes within each tile
    #[serde(default)]
    merge_polygons: Option<RawMerge>,
    /// Thin point labels with a grid and optionally assign ranks
    #[serde(default)]
    label_grid: Option<RawLabelGrid>,
    /// Remove duplicate features with identical values within a tile
    #[serde(default)]
    dedupe: Option<RawDedupe>,
    /// Merge points / lines / polygons with identical attributes into one multi-feature (shapes unchanged)
    #[serde(default)]
    merge_multi: Option<RawMergeMulti>,
    /// Condition for keeping features at the tile stage (applied first in post-processing)
    #[serde(default)]
    filter: Option<RawTileFilters>,
    /// Attributes computed at the tile stage (values varying with `$zoom`, aggregates after merging)
    #[serde(default)]
    tile_attributes: Option<RawTileAttributes>,
    /// Attribute names to output (`*` and `?` wildcards). Others are removed at the end of
    /// post-processing
    #[serde(default)]
    output_attributes: Option<Vec<String>>,
    /// Limit the number of features (N per tile in attribute order, or one per grid cell of the tile)
    #[serde(default)]
    limit: Vec<RawLimit>,
    /// Remove polygons covering the whole tile (`true`, or `${...}` evaluated with attributes and
    /// `$zoom`)
    #[serde(default)]
    remove_filled: Option<RawRemoveFilled>,
    /// MVT layer extent (power of two from 256 to 8192, default 4096; smaller values coarsen
    /// coordinates to shrink tiles)
    #[serde(default)]
    extent: Option<u32>,
    /// Max size of this layer in a tile (KiB, uncompressed MVT). Features at the end of the order are
    /// dropped beyond it
    #[serde(default)]
    max_size: Option<f64>,
    /// Attributes whose value is a per-zoom array (JSON array string). Zoom z uses element z (or the
    /// last)
    #[serde(default)]
    zoom_element: Vec<String>,
    /// Minimum zoom written to `vector_layers` (derived from rules by default)
    #[serde(default)]
    min_zoom: Option<u8>,
    /// Maximum zoom written to `vector_layers` (derived from rules by default)
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Thin this layer's features when a tile exceeds the limit (`build --max-tile-size`, default
    /// 500 KiB); not at max zoom. `true` drops points from dense areas, short lines and small polygons
    /// first. Also `densest` (dense areas first for all), `fraction` (an even fraction everywhere) and
    /// `smallest` (smallest lines / polygons first, points by fraction); tippecanoe's
    /// `--drop-*-as-needed`
    #[serde(default)]
    drop_as_needed: RawAsNeeded,
    /// Coalesce when a tile exceeds a limit (size or feature count). `true` merges features of this
    /// layer with identical attributes and sort order into one multi-feature before dropping (shapes
    /// unchanged, also at max zoom; the merged ID is the first feature's ID with the kind digit set
    /// to 0). `densest` / `fraction` / `smallest` pick features as `drop_as_needed` does but add their
    /// shapes to a nearby kept feature instead of discarding them (kept feature's attributes; not at
    /// max zoom; tippecanoe's `--coalesce-*-as-needed`)
    #[serde(default)]
    coalesce_as_needed: RawAsNeeded,
    /// Cluster nearby points into one and store the count in an attribute (tippecanoe's
    /// `--cluster-distance`)
    #[serde(default)]
    cluster: Option<RawCluster>,
    /// Thin points at low zooms (tippecanoe's `--drop-rate` / `--base-zoom`). Each zoom below
    /// `base_zoom` keeps `1 / rate` of the points
    #[serde(default)]
    drop_rate: Option<RawDropRate>,
    /// Simplify shared polygon borders consistently (tippecanoe's `--detect-shared-borders`). Polygons
    /// are not simplified when sliced; at the tile stage, points where two or more polygons meet are
    /// kept and the borders between are simplified identically (no gaps or overlaps between
    /// neighbors). `true` or `{tolerance: pixels}`
    #[serde(default)]
    shared_borders: Option<RawSharedBorders>,
    /// Simplify lines keeping points shared with other lines, such as intersections (tippecanoe's
    /// `--no-simplification-of-shared-nodes`). Lines are not simplified when sliced; at the tile stage,
    /// points occurring twice or more and endpoints are kept and the rest is simplified.
    /// `true` or `{tolerance: pixels, at_max_zoom: pixels}`
    #[serde(default)]
    shared_nodes: Option<RawSharedBorders>,
    /// Simplification method (`douglas_peucker` / `visvalingam`, default `douglas_peucker` as in
    /// Planetiler). `visvalingam` removes points whose triangle with their neighbors has an area below
    /// the squared tolerance (tippecanoe's `--visvalingam`)
    #[serde(default)]
    simplify_algorithm: Option<RawSimplifyAlgorithm>,
    /// Clip features to tiles (default `true`). `false` writes whole features to every tile they touch
    /// (tippecanoe's `--no-clipping`); `single_tile` writes them unclipped only to the tile holding the
    /// first vertex per zoom (tippecanoe's `--no-duplication`). Large features make tiles large since
    /// each tile holds the whole shape
    #[serde(default)]
    clip: Option<RawClip>,
    /// Reduce points clustered within 1 pixel to n^(1/gamma) for a cluster of n (not at max zoom;
    /// tippecanoe's `-g` / `--gamma`; with 2, a cluster of 100 becomes 10)
    #[serde(default)]
    gamma: Option<f64>,
    /// Store per point the number of points nearby, itself included (like tippecanoe's
    /// `--calculate-feature-density`). `true` (attribute `point_density`, radius 16 pixels) or
    /// `{attribute, radius, min_zoom, max_zoom}`
    #[serde(default)]
    point_density: Option<RawPointDensity>,
    /// Reorder features in a tile (draw order) at the end of post-processing (default: `sort_key`
    /// order). A list of attribute names (ascending), `{attribute: name, descending: true}`, or size
    /// `{size: true}` (length for lines, area for polygons; `descending: true` for largest first).
    /// Ties fall through to the next key, then `sort_key` order (tippecanoe's `--order-by` /
    /// `--order-descending-by` / `--order-smallest-first` / `--order-largest-first`)
    #[serde(default)]
    order_by: Vec<RawOrderKey>,
    /// Feature rules that emit features into this layer
    features: Vec<RawRule>,
}

/// Sort key
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawOrderKey {
    /// Attribute name (ascending)
    Attribute(String),
    With(RawOrderKeyWith),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawOrderKeyWith {
    /// Order by attribute value (numbers numerically, strings lexically, numbers first; features
    /// without the value last)
    #[serde(default)]
    attribute: Option<String>,
    /// Order by size (length for lines, area for polygons, 0 for points)
    #[serde(default)]
    size: bool,
    /// Descending order
    #[serde(default)]
    descending: bool,
}

/// `drop_as_needed` / `coalesce_as_needed`: `true` / `false` or a strategy
#[derive(Debug, Clone, Copy, Default, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawAsNeeded {
    On(bool),
    How(RawThin),
    #[default]
    #[serde(skip)]
    Off,
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
enum RawThin {
    Densest,
    Fraction,
    Smallest,
}

impl RawThin {
    fn strategy(self) -> planetore_core::thin::ThinStrategy {
        use planetore_core::thin::ThinStrategy;
        match self {
            RawThin::Densest => ThinStrategy::Densest,
            RawThin::Fraction => ThinStrategy::Fraction,
            RawThin::Smallest => ThinStrategy::Smallest,
        }
    }
}

/// Point density settings
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawPointDensity {
    On(bool),
    With(RawPointDensityWith),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawPointDensityWith {
    /// Attribute to store the count in (default `point_density`)
    #[serde(default)]
    attribute: Option<String>,
    /// Counting radius (pixels on a 256-pixel tile, default 16). At or below the layer buffer, values
    /// match across tile edges
    #[serde(default)]
    radius: Option<f64>,
    #[serde(default)]
    min_zoom: u8,
    /// Store up to this zoom (default max zoom)
    #[serde(default)]
    max_zoom: Option<u8>,
}

/// Settings for simplifying shared polygon borders or shared line nodes
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawSharedBorders {
    On(bool),
    With(RawSharedBordersWith),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawSharedBordersWith {
    /// Simplification tolerance (pixels; a zoom table is allowed). Default 0.1 (0.0625 at max zoom,
    /// same as the rule default)
    #[serde(default)]
    tolerance: Option<J>,
    /// Tolerance at max zoom (pixels; defaults to `tolerance`, or 0.0625 if that is omitted too; 0
    /// disables simplification)
    #[serde(default)]
    at_max_zoom: Option<f64>,
}

/// Whether to clip to tiles
#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawClip {
    On(bool),
    Mode(RawClipMode),
}

#[derive(Debug, Clone, Copy, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RawClipMode {
    SingleTile,
}

/// Simplification method
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RawSimplifyAlgorithm {
    DouglasPeucker,
    Visvalingam,
}

/// Settings for thinning points at low zooms
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawDropRate {
    /// Inverse of the fraction of points kept at each lower zoom (tippecanoe default 2.5)
    rate: f64,
    /// Keep all points at and above this zoom (default: the schema's max zoom)
    #[serde(default)]
    base_zoom: Option<u8>,
    /// Thin lines too (positioned at the bbox center; tippecanoe's `--drop-lines`). Default: points only
    #[serde(default)]
    lines: bool,
    /// Thin polygons too (tippecanoe's `--drop-polygons`)
    #[serde(default)]
    polygons: bool,
    /// Keep this multiple of the points `rate` would keep at each zoom, and mark those `rate` keeps
    /// with `retain_points_multiplier_first: true` (filtering on `["has",
    /// "retain_points_multiplier_first"]` in a style gives the `rate` look; tippecanoe's
    /// `--retain-points-multiplier`, default 1)
    #[serde(default)]
    retain_multiplier: Option<f64>,
}

/// Point clustering
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawCluster {
    /// Clustering distance (pixels on a 256-pixel tile)
    distance: f64,
    #[serde(default)]
    min_zoom: u8,
    /// Cluster up to this zoom (default one below max zoom)
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Attribute for the cluster count (default `point_count`; not set on single points)
    #[serde(default)]
    count: Option<String>,
    /// Numeric attributes summed over clustered points
    #[serde(default)]
    sum: Vec<String>,
    /// Numeric attributes averaged over clustered points
    #[serde(default)]
    mean: Vec<String>,
    /// Numeric attributes set to the minimum over clustered points
    #[serde(default)]
    min: Vec<String>,
    /// Numeric attributes set to the maximum over clustered points
    #[serde(default)]
    max: Vec<String>,
    /// Attributes set to the distinct values of clustered points joined by commas
    #[serde(default)]
    comma: Vec<String>,
    /// Attribute -> aggregation (sum / product / min / max / mean / comma / concat / arbitrary /
    /// arbitrary_non_null)
    #[serde(default)]
    aggregate: BTreeMap<String, String>,
}

/// Condition for keeping features at the tile stage
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawTileFilter {
    #[serde(default)]
    min_zoom: u8,
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Attribute name (kept when truthy) or `${...}` evaluated with attributes and `$zoom`
    keep: String,
    /// Apply after merging lines / polygons (and into multi-features); default: first in post-processing
    #[serde(default)]
    after_merge: bool,
}

/// Attributes computed at the tile stage (`tile_attributes`): name -> `${...}` (evaluated with
/// attributes, `$zoom` and `$id`) or a value. null removes the attribute. Name `$id` sets the
/// feature ID (null writes no ID)
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawTileAttributes {
    Set(BTreeMap<String, J>),
    Many(Vec<RawTileAttributeSet>),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawTileAttributeSet {
    set: BTreeMap<String, J>,
    /// Compute before merging lines / polygons (default: after)
    #[serde(default)]
    before_merge: bool,
    #[serde(default)]
    min_zoom: u8,
    #[serde(default)]
    max_zoom: Option<u8>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawTileFilters {
    One(RawTileFilter),
    Many(Vec<RawTileFilter>),
}

/// Remove duplicates within a tile
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawDedupe {
    /// Among features with the same value of this attribute (usually a `_` temporary), keep the first
    /// in order
    by: String,
    /// Prefer features where this attribute is truthy (replaces a kept one where it is falsy)
    #[serde(default)]
    prefer: Option<String>,
    #[serde(default)]
    min_zoom: u8,
    #[serde(default)]
    max_zoom: Option<u8>,
}

/// Merge into multi-features
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawMergeMulti {
    #[serde(default)]
    min_zoom: u8,
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Do not merge features where this attribute (usually a `_` temporary) is truthy (`${...}` allowed)
    #[serde(default)]
    unless: Option<String>,
    /// Merge features with equal values of these attributes and drop other attributes (except those
    /// in `aggregate`)
    #[serde(default)]
    group_by: Option<Vec<String>>,
    /// How merged features' attribute values are computed (same as merge_lines' `aggregate`)
    #[serde(default)]
    aggregate: BTreeMap<String, String>,
}

/// Label thinning (point features)
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLabelGrid {
    /// Grid cell size (pixels)
    size: f64,
    /// Max features per cell (0 for no limit). A zoom table is allowed
    #[serde(default)]
    limit: Option<J>,
    /// Thin up to this zoom (default one below max zoom)
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Attribute for the rank within the cell (from 1). Ranks are set at all zooms
    #[serde(default)]
    rank: Option<String>,
    /// First rank (default 1)
    #[serde(default)]
    rank_start: Option<i64>,
    /// After ranking, remove points farther than this (pixels) outside the tile
    #[serde(default)]
    keep_within: Option<f64>,
    /// Only features where this attribute (usually a `_` temporary) is truthy go into the grid; others
    /// are counted as one gridless group
    #[serde(default)]
    only_if: Option<String>,
    /// Only features where this attribute is truthy are dropped by the limit (others still count)
    #[serde(default)]
    limit_only_if: Option<String>,
    /// Set the rank only on points (and only where only_if is truthy, if given)
    #[serde(default)]
    rank_points_only: bool,
}

/// Line / polygon merge settings (lengths in pixels, areas in square pixels, on a 256-pixel tile)
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawMerge {
    /// Minimum zoom to merge at (default 0)
    #[serde(default)]
    min_zoom: u8,
    /// Maximum zoom to merge at (default: one below the schema's max zoom)
    #[serde(default)]
    max_zoom: Option<u8>,
    /// Lines: drop lines shorter than this (pixels; zoom table allowed; `${...}` allowed with
    /// `drop_short: all`)
    #[serde(default)]
    min_length: Option<J>,
    /// Simplification tolerance after merging (pixels; zoom table allowed)
    #[serde(default)]
    tolerance: Option<J>,
    /// Polygons: drop polygons smaller than this (square pixels; zoom table allowed)
    #[serde(default)]
    min_area: Option<J>,
    /// Polygons: drop interior holes smaller than this (square pixels; zoom table allowed)
    #[serde(default)]
    min_hole_area: Option<J>,
    /// Polygons: join polygons closer than this (pixels) by buffering, unioning and unbuffering
    #[serde(default)]
    nearby: Option<J>,
    /// Merge features with equal attributes even if sort_key differs
    #[serde(default)]
    ignore_sort_key: bool,
    /// Lines: which short lines to drop. dead_ends (default; dead ends and isolated lines) or all (even
    /// if connected; for labeled lines: at 4-way points the two straight pairs are joined, at 3-way
    /// points nothing is joined)
    #[serde(default)]
    drop_short: Option<String>,
    /// Lines (drop_short: all): how ends are joined. collapsed (default; at 4-way points join the two
    /// straight pairs, and merge ends within snap), simple (join only where exactly two ends meet,
    /// measure length after simplifying; JTS LineMerger), loop (collapse small loops into one line,
    /// drop stubs, join straight continuations at intersections; same as Planetiler's current
    /// FeatureMerge.mergeLineStrings)
    #[serde(default)]
    join: Option<String>,
    /// Lines (drop_short: all): also join ends closer than this (pixels). A zoom table is allowed
    #[serde(default)]
    snap: Option<J>,
    /// Lines (drop_short: all): after joining, remove parts farther than this (pixels) outside the tile
    #[serde(default)]
    trim_buffer: Option<f64>,
    /// Features where this attribute (usually a `_` temporary) is truthy are not merged and are kept
    /// as is (placed first). `${...}` is evaluated with the feature's attributes and `$zoom`
    #[serde(default)]
    unless: Option<String>,
    /// Lines: lines where this attribute (or `${...}`) is truthy (e.g. one-way roads) are directed; only
    /// runs with equal attributes that continue in the same direction (end meets the next start, with
    /// exactly one line ending and one starting there) are joined. Joined lines are not joined with
    /// others by the later undirected merge
    #[serde(default)]
    directed: Option<String>,
    /// Value that further splits merge groups (`${...}`, evaluated with attributes and `$zoom`). A list
    /// of attribute names merges features with equal values of those and drops other attributes
    /// (except those in `aggregate` and those starting with `_`)
    #[serde(default)]
    group_by: Option<RawGroupBy>,
    /// How merged features' attribute values are computed (attribute -> sum / product / min / max /
    /// mean / comma / concat / arbitrary / arbitrary_non_null), over each group merged in the tile
    #[serde(default)]
    aggregate: BTreeMap<String, String>,
    /// Do nothing if the tile layer has fewer features than this
    #[serde(default)]
    min_features: usize,
    /// Attributes removed after evaluating unless / group_by and before merging (do not split groups;
    /// e.g. num_points_attr attributes)
    #[serde(default)]
    ignore_attrs: Vec<String>,
}

/// Feature count limit
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawLimit {
    /// Features to limit (attribute name or `${...}`; all if omitted). Other features are kept
    #[serde(default, rename = "where")]
    where_: Option<String>,
    /// Number to keep within the tile (and buffer)
    #[serde(default)]
    count: Option<usize>,
    /// Number of regions the tile is split into (1, 4, 16, ..., 16384; rounded to the nearest power of
    /// 4). One feature is kept per region
    #[serde(default)]
    regions: Option<f64>,
    /// Attribute to order by (features without the value last)
    by: String,
    /// lowest (keep smallest first, default) or highest
    #[serde(default)]
    order: Option<String>,
    #[serde(default)]
    min_zoom: u8,
    #[serde(default)]
    max_zoom: Option<u8>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawRemoveFilled {
    On(bool),
    When(String),
}

/// `group_by`: `${...}` or a list of attribute names
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawGroupBy {
    Calc(String),
    Keys(Vec<String>),
}

/// Zoom-dependent value: a number or `{9: 2, 13: 8, default: 1}` (2 up to zoom 9, 8 up to 13,
/// otherwise 1)
#[derive(Debug, Clone, PartialEq)]
pub struct ZoomValue {
    pub default: f64,
    /// (zoom, value) by ascending zoom; the first entry whose zoom is >= z applies
    pub up_to: Vec<(u8, f64)>,
}

impl ZoomValue {
    pub fn constant(v: f64) -> Self {
        Self {
            default: v,
            up_to: Vec::new(),
        }
    }

    pub fn parse(v: &J, default: f64) -> Result<Self> {
        match v {
            J::Number(n) => Ok(Self::constant(n.as_f64().context("bad number")?)),
            J::Object(map) => {
                let mut out = Self::constant(default);
                for (k, x) in map {
                    let val = x
                        .as_f64()
                        .with_context(|| format!("zoom value '{k}' must be a number"))?;
                    if k == "default" {
                        out.default = val;
                    } else {
                        let z: u8 = k
                            .trim()
                            .parse()
                            .with_context(|| format!("bad key '{k}' (a zoom, or 'default')"))?;
                        out.up_to.push((z, val));
                    }
                }
                out.up_to.sort_by_key(|(z, _)| *z);
                Ok(out)
            }
            _ => bail!("expected a number or a mapping of zoom → number, got {v}"),
        }
    }

    pub fn at(&self, z: u8) -> f64 {
        self.up_to
            .iter()
            .find(|(t, _)| z <= *t)
            .map(|(_, v)| *v)
            .unwrap_or(self.default)
    }

    fn scaled(mut self, k: f64) -> Self {
        self.default *= k;
        for (_, v) in &mut self.up_to {
            *v *= k;
        }
        self
    }
}

/// Zoom table whose values may be expressions (`${...}`) evaluated per feature (`min_pixel_size`)
#[derive(Debug, Clone)]
pub struct ZoomExpr {
    default: NumOrExpr,
    up_to: Vec<(u8, NumOrExpr)>,
}

#[derive(Debug, Clone)]
enum NumOrExpr {
    Num(f64),
    /// Expression, and the value when it yields none
    Expr(Box<Expr>, f64),
}

impl NumOrExpr {
    fn parse(v: &J, fallback: f64, joins: &Joins) -> Result<Self> {
        if let Some(n) = v.as_f64() {
            return Ok(Self::Num(n));
        }
        match v {
            J::String(s) if calc::calc_source(s).is_some() => {
                Ok(Self::Expr(Box::new(Expr::parse_with(v, joins)?), fallback))
            }
            _ => bail!("expected a number or an expression ${{...}}, got {v}"),
        }
    }

    fn eval(&self, ctx: &Ctx<'_, '_>) -> f64 {
        match self {
            Self::Num(n) => *n,
            Self::Expr(e, fallback) => e.eval_f64(ctx).unwrap_or(*fallback),
        }
    }
}

impl ZoomExpr {
    fn parse(v: &Option<J>, default: f64, joins: &Joins) -> Result<Self> {
        let Some(v) = v else {
            return Ok(Self {
                default: NumOrExpr::Num(default),
                up_to: Vec::new(),
            });
        };
        let J::Object(map) = v else {
            return Ok(Self {
                default: NumOrExpr::parse(v, default, joins)?,
                up_to: Vec::new(),
            });
        };
        let mut out = Self {
            default: NumOrExpr::Num(default),
            up_to: Vec::new(),
        };
        for (k, x) in map {
            let val =
                NumOrExpr::parse(x, default, joins).with_context(|| format!("zoom value '{k}'"))?;
            if k == "default" {
                out.default = val;
            } else {
                let z: u8 = k
                    .trim()
                    .parse()
                    .with_context(|| format!("bad key '{k}' (a zoom, or 'default')"))?;
                out.up_to.push((z, val));
            }
        }
        out.up_to.sort_by_key(|(z, _)| *z);
        Ok(out)
    }

    /// Value for a feature (the default when the expression yields none or a non-number)
    fn eval(&self, ctx: &Ctx<'_, '_>) -> ZoomValue {
        ZoomValue {
            default: self.default.eval(ctx),
            up_to: self.up_to.iter().map(|(z, v)| (*z, v.eval(ctx))).collect(),
        }
    }
}

/// Widths (buffers etc.) cannot be negative
fn non_negative(v: ZoomValue) -> Result<ZoomValue> {
    if let Some(x) = std::iter::once(v.default)
        .chain(v.up_to.iter().map(|(_, x)| *x))
        .find(|x| *x < 0.0)
    {
        bail!("must be 0 or more, got {x}");
    }
    Ok(v)
}

fn zoom_value(v: &Option<J>, default: f64) -> Result<ZoomValue> {
    match v {
        Some(v) => ZoomValue::parse(v, default),
        None => Ok(ZoomValue::constant(default)),
    }
}

/// How line ends are joined in line merging (drop_short: all)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineJoin {
    /// At 4-way points join the two straight pairs, and merge ends within snap
    Collapsed,
    /// Join only where exactly two ends meet (JTS LineMerger)
    Simple,
    /// Planetiler's LoopLineMerger ([`planetore_core::loopmerge`])
    Loop,
}

/// Line merge settings (tile coordinates)
#[derive(Debug, Clone)]
pub struct LineMergeDef {
    pub min_length: ZoomLimit,
    pub tolerance: ZoomValue,
    pub ignore_sort_key: bool,
    /// Also drop short lines connected to other lines (merging labeled lines)
    pub drop_all_short: bool,
    /// How ends are joined with drop_short: all
    pub join: LineJoin,
    /// Distance for joining ends (extent units)
    pub snap: ZoomValue,
    /// Width kept after joining (extent units)
    pub trim_buffer: Option<f64>,
    pub unless: Option<TileCond>,
    /// Directed lines (joined preserving direction)
    pub directed: Option<TileCond>,
    pub group_by: Option<calc::Calc>,
    pub aggregate: AggregateDef,
    pub min_features: usize,
    pub ignore_attrs: Vec<String>,
}

/// Evaluates an expression with tile feature attributes (as strings) as tags; `$zoom` is tile zoom
fn eval_on_attrs(c: &calc::Calc, z: u8, attrs: &[(String, Value)]) -> Option<Value> {
    eval_on_attrs_id(c, z, attrs, 0)
}

/// Evaluates an expression with tile feature attributes, zoom and ID (`$id`)
fn eval_on_feature(c: &calc::Calc, z: u8, f: &TileFeature) -> Option<Value> {
    eval_on_attrs_id(c, z, &f.attrs, f.id as i64)
}

fn eval_on_attrs_id(c: &calc::Calc, z: u8, attrs: &[(String, Value)], id: i64) -> Option<Value> {
    let strings: Vec<(String, String)> = attrs
        .iter()
        .map(|(k, v)| (k.clone(), expr::key_string(v.clone())))
        .collect();
    let tags: Vec<(&str, &str)> = strings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let g = planetore_core::ReadyGeometry(planetore_core::geom::Geometry::Point(Vec::new()));
    let sf = SourceFeature {
        text_tags: &[],
        source: "",
        source_layer: None,
        kind: planetore_core::ElementKind::Other,
        id,
        tags: &tags,
        geometry: &g,
    };
    c.eval(&calc::Ctx::new(&sf).with_zoom(z))
}

/// Tile-stage condition: an attribute name (truthy) or `${...}` evaluated with attributes and `$zoom`
#[derive(Debug, Clone)]
pub enum TileCond {
    Attr(String),
    Calc(calc::Calc),
}

impl TileCond {
    fn parse(s: &str, joins: &Joins) -> Result<Self> {
        Ok(match calc::calc_source(s) {
            Some(src) => TileCond::Calc(calc::Calc::parse_with(src, joins)?),
            None => TileCond::Attr(s.to_string()),
        })
    }

    fn test(&self, z: u8, f: &TileFeature) -> bool {
        match self {
            TileCond::Attr(k) => attr_truthy(f, k),
            TileCond::Calc(c) => calc::truthy(&eval_on_feature(c, z, f)),
        }
    }
}

fn tile_cond(v: &Option<String>, joins: &Joins) -> Result<Option<TileCond>> {
    v.as_deref().map(|s| TileCond::parse(s, joins)).transpose()
}

fn group_calc(v: &Option<String>, joins: &Joins) -> Result<Option<calc::Calc>> {
    match v.as_deref() {
        None => Ok(None),
        Some(s) => match calc::calc_source(s) {
            Some(src) => Ok(Some(calc::Calc::parse_with(src, joins)?)),
            None => bail!("group_by must be a ${{...}} expression"),
        },
    }
}

fn group_by_calc(v: &Option<RawGroupBy>, joins: &Joins) -> Result<Option<calc::Calc>> {
    match v {
        Some(RawGroupBy::Calc(s)) => group_calc(&Some(s.clone()), joins),
        _ => Ok(None),
    }
}

fn group_by_keys(v: &Option<RawGroupBy>) -> Option<Vec<String>> {
    match v {
        Some(RawGroupBy::Keys(k)) => Some(k.clone()),
        _ => None,
    }
}

fn drop_attrs(features: &mut [TileFeature], keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    for f in features.iter_mut() {
        f.attrs.retain(|(k, _)| !keys.contains(k));
    }
}

/// Stores the `group_by` value in the temporary attribute `_group` (only equal ones merge)
fn set_group(features: &mut [TileFeature], z: u8, g: &Option<calc::Calc>) {
    let Some(c) = g else {
        return;
    };
    for f in features.iter_mut() {
        if let Some(v) = eval_on_feature(c, z, f) {
            f.attrs.push(("_group".to_string(), v));
        }
    }
}

/// Zoom-dependent minimum length. A number or `${...}` computed from attributes (null drops the line)
#[derive(Debug, Clone)]
pub struct ZoomLimit {
    pub default: LimitItem,
    pub up_to: Vec<(u8, LimitItem)>,
    /// Unit conversion (pixels -> extent)
    pub scale: f64,
}

#[derive(Debug, Clone)]
pub enum LimitItem {
    Num(f64),
    Calc(calc::Calc),
}

impl ZoomLimit {
    fn parse(v: &Option<J>, scale: f64) -> Result<Self> {
        let item = |x: &J| -> Result<LimitItem> {
            match x {
                J::String(s) if calc::calc_source(s).is_some() => Ok(LimitItem::Calc(
                    calc::Calc::parse(calc::calc_source(s).unwrap())?,
                )),
                _ => Ok(LimitItem::Num(x.as_f64().with_context(|| {
                    format!("expected a number or ${{...}}, got {x}")
                })?)),
            }
        };
        let mut out = ZoomLimit {
            default: LimitItem::Num(0.0),
            up_to: Vec::new(),
            scale,
        };
        match v {
            None => {}
            Some(J::Object(map)) => {
                for (k, x) in map {
                    if k == "default" {
                        out.default = item(x)?;
                    } else {
                        let z: u8 = k
                            .trim()
                            .parse()
                            .with_context(|| format!("bad key '{k}' (a zoom, or 'default')"))?;
                        out.up_to.push((z, item(x)?));
                    }
                }
                out.up_to.sort_by_key(|(z, _)| *z);
            }
            Some(x) => out.default = item(x)?,
        }
        Ok(out)
    }

    fn item(&self, z: u8) -> &LimitItem {
        self.up_to
            .iter()
            .find(|(t, _)| z <= *t)
            .map(|(_, v)| v)
            .unwrap_or(&self.default)
    }

    /// Constant value at zoom z (None if computed from attributes)
    pub fn constant_at(&self, z: u8) -> Option<f64> {
        match self.item(z) {
            LimitItem::Num(n) => Some(n * self.scale),
            LimitItem::Calc(_) => None,
        }
    }

    /// Value computed from the feature's attributes (extent units); infinity if null
    pub fn eval(&self, z: u8, attrs: &[(String, Value)]) -> f64 {
        match self.item(z) {
            LimitItem::Num(n) => n * self.scale,
            LimitItem::Calc(c) => match eval_on_attrs(c, z, attrs) {
                Some(v) => match expr::convert(v, expr::ValueType::Number) {
                    Some(Value::Int(i)) => i as f64 * self.scale,
                    Some(Value::Double(d)) => d * self.scale,
                    _ => f64::INFINITY,
                },
                None => f64::INFINITY,
            },
        }
    }
}

/// Polygon merge settings (tile coordinates)
#[derive(Debug, Clone)]
pub struct PolygonMergeDef {
    pub min_area: ZoomValue,
    pub min_hole_area: ZoomValue,
    pub nearby: ZoomValue,
    /// Simplification tolerance after merging (extent units; shared borders simplified consistently)
    pub tolerance: ZoomValue,
    pub ignore_sort_key: bool,
    pub unless: Option<TileCond>,
    pub group_by: Option<calc::Calc>,
    pub aggregate: AggregateDef,
    pub min_features: usize,
    pub ignore_attrs: Vec<String>,
}

/// Label thinning settings
#[derive(Debug, Clone)]
pub struct LabelGridDef {
    pub size_px: f64,
    pub limit: ZoomValue,
    pub max_zoom: u8,
    pub rank: Option<String>,
    pub rank_start: i64,
    pub keep_within: Option<f64>,
    pub only_if: Option<String>,
    pub limit_only_if: Option<String>,
    pub rank_points_only: bool,
}

/// Low-zoom thinning settings (layer `drop_rate`)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropRateDef {
    pub rate: f64,
    pub base_zoom: u8,
    /// Thin lines / polygons too (default: points only)
    pub lines: bool,
    pub polygons: bool,
    /// Keep this multiple of points per zoom and mark those kept at 1x (no mark if 1)
    pub retain_multiplier: f64,
}

/// Attribute marking points kept at 1x with `drop_rate.retain_multiplier`
pub const RETAIN_FIRST_ATTR: &str = "retain_points_multiplier_first";

/// Deduplication settings
#[derive(Debug, Clone)]
pub struct DedupeDef {
    pub by: String,
    pub prefer: Option<String>,
}

/// Layer post-processing settings (zoom ranges and values converted to tile coordinates)
#[derive(Debug, Clone, Default)]
pub struct LayerPostprocess {
    /// (min zoom, max zoom, keep condition)
    pub filters: Vec<(u8, u8, TileCond)>,
    /// Conditions applied after merging
    pub filters_after_merge: Vec<(u8, u8, TileCond)>,
    /// Attributes computed at the tile stage
    pub tile_attributes: Vec<TileAttributeSet>,
    /// Attribute names to output (wildcards)
    pub output_attributes: Option<Vec<String>>,
    /// Attributes holding per-zoom arrays
    pub zoom_element: Vec<String>,
    /// Feature count limits
    pub limits: Vec<LimitDef>,
    /// Remove polygons covering the whole tile (condition; None means all)
    pub remove_filled: Option<Option<TileCond>>,
    /// Max layer size (bytes)
    pub max_size: Option<usize>,
    pub dedupe: Option<(u8, u8, DedupeDef)>,
    /// (min zoom, max zoom, condition for features not merged, aggregation)
    pub merge_multi: Option<(u8, u8, Option<TileCond>, AggregateDef)>,
    pub cluster: Option<(u8, u8, planetore_core::cluster::ClusterOptions)>,
    pub label_grid: Option<LabelGridDef>,
    pub merge_lines: Option<(u8, u8, LineMergeDef)>,
    pub merge_polygons: Option<(u8, u8, PolygonMergeDef)>,
    /// Simplify shared polygon borders consistently (tolerance in extent units)
    pub shared_borders: Option<SharedBordersDef>,
    /// Simplify lines keeping shared points (tolerance in extent units)
    pub shared_nodes: Option<SharedBordersDef>,
    /// (min zoom, max zoom, attribute, radius in pixels): stores the number of nearby points
    pub point_density: Option<(u8, u8, String, f64)>,
    /// Feature order (reordered at the end of post-processing)
    pub order_by: Vec<planetore_core::order::OrderKey>,
    /// (gamma, up to this zoom): reduce clustered points
    pub gamma: Option<(f64, u8)>,
}

/// How merged features' attributes are computed
#[derive(Debug, Clone, Default)]
pub struct AggregateDef {
    /// Group only by these attributes (and those starting with `_`); None means all attributes
    pub keys: Option<Vec<String>>,
    pub aggregate: Vec<(String, planetore_core::cluster::Accumulate)>,
}

impl AggregateDef {
    fn parse(keys: Option<Vec<String>>, aggregate: &BTreeMap<String, String>) -> Result<Self> {
        Ok(Self {
            keys,
            aggregate: parse_aggregate(aggregate)?,
        })
    }

    fn is_empty(&self) -> bool {
        self.keys.is_none() && self.aggregate.is_empty()
    }
}

fn parse_aggregate(
    m: &BTreeMap<String, String>,
) -> Result<Vec<(String, planetore_core::cluster::Accumulate)>> {
    m.iter()
        .map(|(k, how)| {
            let a = planetore_core::cluster::Accumulate::parse(how).with_context(|| {
                format!(
                    "aggregate.{k}: '{how}' must be sum, product, min, max, mean, comma, concat, arbitrary or arbitrary_non_null"
                )
            })?;
            Ok((k.clone(), a))
        })
        .collect()
}

/// Aggregates attribute values per group, runs `f` (the merge), then sets the aggregated values on
/// merged features. Groups are split by geometry type, sort_key and the non-aggregated attributes
/// (with `keys`, those attributes and `_` ones)
fn aggregate_then(
    features: &mut Vec<TileFeature>,
    def: &AggregateDef,
    f: impl FnOnce(&mut Vec<TileFeature>),
) {
    if def.is_empty() {
        f(features);
        return;
    }
    const KEY: &str = "_aggregate_group";
    let mut groups: HashMap<String, usize> = HashMap::new();
    let mut values: Vec<Vec<Vec<Option<Value>>>> = Vec::new();
    for feat in features.iter_mut() {
        let vals: Vec<Option<Value>> = def
            .aggregate
            .iter()
            .map(|(k, _)| {
                feat.attrs
                    .iter()
                    .position(|(a, _)| a == k)
                    .map(|i| feat.attrs.remove(i).1)
            })
            .collect();
        if let Some(keys) = &def.keys {
            feat.attrs
                .retain(|(k, _)| k.starts_with('_') || keys.contains(k));
        }
        let mut attrs: Vec<&(String, Value)> = feat.attrs.iter().collect();
        attrs.sort_by(|a, b| a.0.cmp(&b.0));
        let key = format!(
            "{:?}|{}|{attrs:?}",
            std::mem::discriminant(&feat.geometry),
            feat.sort_key
        );
        let n = groups.len();
        let g = *groups.entry(key).or_insert(n);
        if g == values.len() {
            values.push(vec![Vec::new(); def.aggregate.len()]);
        }
        for (i, v) in vals.into_iter().enumerate() {
            values[g][i].push(v);
        }
        feat.attrs.push((KEY.to_string(), Value::Int(g as i64)));
    }
    let results: Vec<Vec<Option<Value>>> = values
        .iter()
        .map(|g| {
            def.aggregate
                .iter()
                .zip(g)
                .map(|((_, how), vs)| how.apply_opt(vs.iter().map(|v| v.as_ref())))
                .collect()
        })
        .collect();
    f(features);
    for feat in features.iter_mut() {
        let Some(i) = feat.attrs.iter().position(|(k, _)| k == KEY) else {
            continue;
        };
        let Value::Int(g) = feat.attrs.remove(i).1 else {
            continue;
        };
        for ((k, _), v) in def.aggregate.iter().zip(&results[g as usize]) {
            if let Some(v) = v {
                feat.attrs.push((k.clone(), v.clone()));
            }
        }
    }
}

/// Feature count limit (layer `limit`)
#[derive(Debug, Clone)]
pub struct LimitDef {
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub applies: Option<TileCond>,
    pub kind: planetore_core::limit::LimitKind,
    pub by: String,
    pub highest: bool,
}

/// Set of attributes computed at the tile stage
#[derive(Debug, Clone)]
pub struct TileAttributeSet {
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub before_merge: bool,
    /// (name, value); `None` removes the attribute
    pub set: Vec<(String, TileValue)>,
}

/// Tile-stage value: a constant or an expression evaluated with attributes and zoom
#[derive(Debug, Clone)]
pub enum TileValue {
    Const(Option<Value>),
    Calc(calc::Calc),
}

impl TileValue {
    fn parse(v: &J, joins: &Joins) -> Result<Self> {
        Ok(match v {
            J::Null => TileValue::Const(None),
            J::Bool(b) => TileValue::Const(Some(Value::Bool(*b))),
            J::Number(n) => TileValue::Const(Some(match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Double(n.as_f64().unwrap_or(0.0)),
            })),
            J::String(s) => match calc::calc_source(s) {
                Some(src) => TileValue::Calc(calc::Calc::parse_with(src, joins)?),
                None => TileValue::Const(Some(Value::String(s.clone()))),
            },
            _ => bail!("write a value or a ${{...}} expression"),
        })
    }

    fn eval(&self, z: u8, f: &TileFeature) -> Option<Value> {
        match self {
            TileValue::Const(v) => v.clone(),
            TileValue::Calc(c) => eval_on_feature(c, z, f),
        }
    }
}

/// Turns a value into a feature ID: absolute value for integers, truncation for floats, absolute
/// value for integer strings, a hash (0 to 2^53 - 1) for other strings. None for empty strings,
/// booleans and null
pub fn id_from_value(v: Option<&Value>) -> Option<u64> {
    const MAX: u64 = (1 << 53) - 1;
    match v? {
        Value::Int(i) => Some(i.unsigned_abs().min(MAX)),
        Value::Double(d) if d.is_finite() => Some((d.abs().floor() as u64).min(MAX)),
        Value::Double(_) | Value::Bool(_) => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => match s.trim().parse::<i64>() {
            Ok(i) => Some(i.unsigned_abs().min(MAX)),
            Err(_) => Some(calc::hash53(s)),
        },
    }
}

/// Sets attributes (`$id` is the feature ID)
fn apply_tile_attributes(features: &mut [TileFeature], z: u8, set: &TileAttributeSet) {
    if !(set.min_zoom..=set.max_zoom).contains(&z) {
        return;
    }
    for f in features.iter_mut() {
        // Within one set, evaluate everything against the attributes before any are set
        let vals: Vec<Option<Value>> = set.set.iter().map(|(_, v)| v.eval(z, f)).collect();
        for ((k, _), v) in set.set.iter().zip(vals) {
            if k == "$id" {
                f.id = id_from_value(v.as_ref()).unwrap_or(planetore_core::feature::NO_ID);
                continue;
            }
            let v = v.filter(|v| !matches!(v, Value::String(s) if s.is_empty()));
            match (f.attrs.iter().position(|(a, _)| a == k), v) {
                (Some(i), Some(v)) => f.attrs[i].1 = v,
                (Some(i), None) => {
                    f.attrs.remove(i);
                }
                (None, Some(v)) => f.attrs.push((k.clone(), v)),
                (None, None) => {}
            }
        }
    }
}

/// Replaces attributes holding JSON array strings with the element for zoom z (the last element
/// beyond the array; removed if null)
fn apply_zoom_element(features: &mut [TileFeature], z: u8, keys: &[String]) {
    for f in features.iter_mut() {
        f.attrs.retain_mut(|(k, v)| {
            if !keys.contains(k) {
                return true;
            }
            let Value::String(s) = v else {
                return true;
            };
            let Ok(J::Array(a)) = serde_json::from_str::<J>(s) else {
                return true;
            };
            let Some(e) = a.get(z as usize).or(a.last()) else {
                return false;
            };
            *v = match e {
                J::Null => return false,
                J::Bool(b) => Value::Bool(*b),
                J::Number(n) => match n.as_i64() {
                    Some(i) => Value::Int(i),
                    None => Value::Double(n.as_f64().unwrap_or(0.0)),
                },
                J::String(s) if s.is_empty() => return false,
                J::String(s) => Value::String(s.clone()),
                other => Value::String(other.to_string()),
            };
            true
        });
    }
}

/// Settings for simplifying shared polygon borders
#[derive(Debug, Clone)]
pub struct SharedBordersDef {
    /// Tolerance (extent units)
    pub tolerance: ZoomValue,
    /// Tolerance at max zoom (`None` keeps `tolerance`)
    pub at_max_zoom: Option<f64>,
    pub max_zoom: u8,
    /// Simplify with Visvalingam-Whyatt (layer `simplify_algorithm`)
    pub visvalingam: bool,
}

impl SharedBordersDef {
    pub fn tolerance_at(&self, z: u8) -> f64 {
        match self.at_max_zoom {
            Some(t) if z >= self.max_zoom => t,
            _ => self.tolerance.at(z),
        }
    }
}

impl LayerPostprocess {
    fn parse(l: &RawLayer, max_zoom: u8, joins: &Joins) -> Result<Self> {
        let px = planetore_core::geom::PX;
        let tile_cond = |v: &Option<String>| tile_cond(v, joins);
        let range = |m: &RawMerge| -> Result<(u8, u8)> {
            // Feature IDs are kept at max zoom, so by default merge only up to one zoom below
            let hi = m.max_zoom.unwrap_or(max_zoom.saturating_sub(1));
            if m.min_zoom > hi {
                bail!("min_zoom {} is above max_zoom {hi}", m.min_zoom);
            }
            Ok((m.min_zoom, hi))
        };
        let mut out = Self::default();
        if let Some(m) = &l.merge_lines {
            if m.min_area.is_some() || m.min_hole_area.is_some() || m.nearby.is_some() {
                bail!(
                    "merge_lines takes min_length and tolerance, not min_area / min_hole_area / nearby"
                );
            }
            let drop_all_short = match m.drop_short.as_deref() {
                None | Some("dead_ends") => false,
                Some("all") => true,
                Some(o) => bail!("merge_lines.drop_short must be dead_ends or all, got '{o}'"),
            };
            let min_length =
                ZoomLimit::parse(&m.min_length, px).context("merge_lines.min_length")?;
            let has_calc = std::iter::once(&min_length.default)
                .chain(min_length.up_to.iter().map(|(_, v)| v))
                .any(|v| matches!(v, LimitItem::Calc(_)));
            if !drop_all_short
                && (m.snap.is_some() || m.trim_buffer.is_some() || m.join.is_some() || has_calc)
            {
                bail!(
                    "merge_lines: join, snap, trim_buffer and ${{...}} in min_length need drop_short: all"
                );
            }
            let join = match m.join.as_deref() {
                None | Some("collapsed") => LineJoin::Collapsed,
                Some("simple") => LineJoin::Simple,
                Some("loop") => LineJoin::Loop,
                Some(o) => bail!("merge_lines.join must be collapsed, simple or loop, got '{o}'"),
            };
            if join != LineJoin::Collapsed && m.snap.is_some() {
                bail!("merge_lines: snap needs join: collapsed");
            }
            let (lo, hi) = range(m).context("merge_lines")?;
            out.merge_lines = Some((
                lo,
                hi,
                LineMergeDef {
                    min_length,
                    tolerance: zoom_value(&m.tolerance, 0.0)
                        .context("merge_lines.tolerance")?
                        .scaled(px),
                    ignore_sort_key: m.ignore_sort_key,
                    drop_all_short,
                    join,
                    snap: zoom_value(&m.snap, 0.0)
                        .context("merge_lines.snap")?
                        .scaled(px),
                    trim_buffer: match m.trim_buffer {
                        Some(b) if b < 0.0 => {
                            bail!("merge_lines.trim_buffer must be 0 or more, got {b}")
                        }
                        b => b.map(|b| b * px),
                    },
                    unless: tile_cond(&m.unless).context("merge_lines.unless")?,
                    directed: tile_cond(&m.directed).context("merge_lines.directed")?,
                    group_by: group_by_calc(&m.group_by, joins).context("merge_lines.group_by")?,
                    aggregate: AggregateDef::parse(group_by_keys(&m.group_by), &m.aggregate)
                        .context("merge_lines")?,
                    min_features: m.min_features,
                    ignore_attrs: m.ignore_attrs.clone(),
                },
            ));
        }
        if let Some(m) = &l.merge_polygons {
            if m.min_length.is_some() || m.directed.is_some() {
                bail!(
                    "merge_polygons takes min_area, min_hole_area, nearby and tolerance, not min_length / directed"
                );
            }
            let (lo, hi) = range(m).context("merge_polygons")?;
            out.merge_polygons = Some((
                lo,
                hi,
                PolygonMergeDef {
                    min_area: zoom_value(&m.min_area, 0.0)
                        .context("merge_polygons.min_area")?
                        .scaled(px * px),
                    min_hole_area: zoom_value(&m.min_hole_area, 0.0)
                        .context("merge_polygons.min_hole_area")?
                        .scaled(px * px),
                    nearby: zoom_value(&m.nearby, 0.0)
                        .and_then(non_negative)
                        .context("merge_polygons.nearby")?
                        .scaled(px),
                    tolerance: zoom_value(&m.tolerance, 0.0)
                        .context("merge_polygons.tolerance")?
                        .scaled(px),
                    ignore_sort_key: m.ignore_sort_key,
                    unless: tile_cond(&m.unless).context("merge_polygons.unless")?,
                    group_by: group_by_calc(&m.group_by, joins)
                        .context("merge_polygons.group_by")?,
                    aggregate: AggregateDef::parse(group_by_keys(&m.group_by), &m.aggregate)
                        .context("merge_polygons")?,
                    min_features: m.min_features,
                    ignore_attrs: m.ignore_attrs.clone(),
                },
            ));
        }
        out.gamma = match l.gamma {
            None => None,
            Some(g) if g > 0.0 && g.is_finite() => Some((g, max_zoom.saturating_sub(1))),
            Some(_) => bail!("gamma: must be above 0"),
        };
        out.order_by = l
            .order_by
            .iter()
            .map(|k| {
                use planetore_core::order::OrderKey;
                Ok(match k {
                    RawOrderKey::Attribute(name) => OrderKey::Attribute {
                        name: name.clone(),
                        descending: false,
                    },
                    RawOrderKey::With(w) => match (&w.attribute, w.size) {
                        (Some(name), false) => OrderKey::Attribute {
                            name: name.clone(),
                            descending: w.descending,
                        },
                        (None, true) => OrderKey::Size {
                            descending: w.descending,
                        },
                        _ => bail!("order_by: write either `attribute: NAME` or `size: true`"),
                    },
                })
            })
            .collect::<Result<_>>()?;
        out.point_density = match &l.point_density {
            None | Some(RawPointDensity::On(false)) => None,
            Some(RawPointDensity::On(true)) => Some((0, max_zoom, "point_density".into(), 16.0)),
            Some(RawPointDensity::With(d)) => {
                let (lo, hi) = (d.min_zoom, d.max_zoom.unwrap_or(max_zoom));
                if lo > hi {
                    bail!("point_density: min_zoom {lo} is above max_zoom {hi}");
                }
                let radius = d.radius.unwrap_or(16.0);
                if !(radius > 0.0 && radius.is_finite()) {
                    bail!("point_density.radius: must be above 0 (pixels)");
                }
                Some((
                    lo,
                    hi,
                    d.attribute
                        .clone()
                        .unwrap_or_else(|| "point_density".into()),
                    radius,
                ))
            }
        };
        let visvalingam = l.simplify_algorithm == Some(RawSimplifyAlgorithm::Visvalingam);
        let shared =
            |v: &Option<RawSharedBorders>, what: &str| -> Result<Option<SharedBordersDef>> {
                Ok(match v {
                    None | Some(RawSharedBorders::On(false)) => None,
                    Some(RawSharedBorders::On(true)) => Some(SharedBordersDef {
                        tolerance: ZoomValue::constant(0.1 * px),
                        at_max_zoom: Some(0.0625 * px),
                        max_zoom,
                        visvalingam,
                    }),
                    Some(RawSharedBorders::With(w)) => {
                        let tolerance = match &w.tolerance {
                            Some(t) => ZoomValue::parse(t, 0.1)
                                .and_then(non_negative)
                                .with_context(|| format!("{what}.tolerance"))?,
                            None => ZoomValue::constant(0.1),
                        };
                        let at_max_zoom = match (w.at_max_zoom, &w.tolerance) {
                            (Some(t), _) if t >= 0.0 => Some(t * px),
                            (Some(_), _) => bail!("{what}.at_max_zoom: must not be negative"),
                            (None, None) => Some(0.0625 * px),
                            (None, Some(_)) => None,
                        };
                        Some(SharedBordersDef {
                            tolerance: tolerance.scaled(px),
                            at_max_zoom,
                            max_zoom,
                            visvalingam,
                        })
                    }
                })
            };
        out.shared_borders = shared(&l.shared_borders, "shared_borders")?;
        out.shared_nodes = shared(&l.shared_nodes, "shared_nodes")?;
        let full = |lo: u8, hi: Option<u8>| -> Result<(u8, u8)> {
            // Deduplication and multi-feature merging also apply at max zoom
            let hi = hi.unwrap_or(max_zoom);
            if lo > hi {
                bail!("min_zoom {lo} is above max_zoom {hi}");
            }
            Ok((lo, hi))
        };
        let filters = match &l.filter {
            None => Vec::new(),
            Some(RawTileFilters::One(f)) => vec![f.clone()],
            Some(RawTileFilters::Many(v)) => v.clone(),
        };
        for f in &filters {
            let (lo, hi) = full(f.min_zoom, f.max_zoom).context("filter")?;
            let to = if f.after_merge {
                &mut out.filters_after_merge
            } else {
                &mut out.filters
            };
            to.push((
                lo,
                hi,
                TileCond::parse(&f.keep, joins).context("filter.keep")?,
            ));
        }
        let sets = match &l.tile_attributes {
            None => Vec::new(),
            Some(RawTileAttributes::Set(m)) => vec![RawTileAttributeSet {
                set: m.clone(),
                before_merge: false,
                min_zoom: 0,
                max_zoom: None,
            }],
            Some(RawTileAttributes::Many(v)) => v.clone(),
        };
        for t in &sets {
            let (lo, hi) = full(t.min_zoom, t.max_zoom).context("tile_attributes")?;
            out.tile_attributes.push(TileAttributeSet {
                min_zoom: lo,
                max_zoom: hi,
                before_merge: t.before_merge,
                set: t
                    .set
                    .iter()
                    .map(|(k, v)| {
                        Ok((
                            k.clone(),
                            TileValue::parse(v, joins)
                                .with_context(|| format!("tile_attributes.{k}"))?,
                        ))
                    })
                    .collect::<Result<_>>()?,
            });
        }
        for (i, m) in l.limit.iter().enumerate() {
            use planetore_core::limit::LimitKind;
            let what = || format!("limit[{i}]");
            let (lo, hi) = full(m.min_zoom, m.max_zoom).with_context(what)?;
            let kind = match (m.count, m.regions) {
                (Some(n), None) => LimitKind::Count(n),
                (None, Some(r)) if r >= 1.0 && r.is_finite() => LimitKind::regions(r),
                (None, Some(_)) => bail!("{}.regions: must be 1 or more", what()),
                _ => bail!("{}: write either count or regions", what()),
            };
            let highest = match m.order.as_deref() {
                None | Some("lowest") => false,
                Some("highest") => true,
                Some(o) => bail!("{}.order must be lowest or highest, got '{o}'", what()),
            };
            out.limits.push(LimitDef {
                min_zoom: lo,
                max_zoom: hi,
                applies: tile_cond(&m.where_).with_context(what)?,
                kind,
                by: m.by.clone(),
                highest,
            });
        }
        out.remove_filled = match &l.remove_filled {
            None | Some(RawRemoveFilled::On(false)) => None,
            Some(RawRemoveFilled::On(true)) => Some(None),
            Some(RawRemoveFilled::When(c)) => {
                Some(Some(TileCond::parse(c, joins).context("remove_filled")?))
            }
        };
        out.max_size = match l.max_size {
            None => None,
            Some(k) if k > 0.0 && k.is_finite() => Some((k * 1024.0) as usize),
            Some(_) => bail!("max_size: must be above 0 (KiB)"),
        };
        out.output_attributes = l.output_attributes.clone();
        out.zoom_element = l.zoom_element.clone();
        if let Some(d) = &l.dedupe {
            let (lo, hi) = full(d.min_zoom, d.max_zoom).context("dedupe")?;
            out.dedupe = Some((
                lo,
                hi,
                DedupeDef {
                    by: d.by.clone(),
                    prefer: d.prefer.clone(),
                },
            ));
        }
        if let Some(m) = &l.merge_multi {
            let (lo, hi) = full(m.min_zoom, m.max_zoom).context("merge_multi")?;
            out.merge_multi = Some((
                lo,
                hi,
                tile_cond(&m.unless).context("merge_multi.unless")?,
                AggregateDef::parse(m.group_by.clone(), &m.aggregate).context("merge_multi")?,
            ));
        }
        if let Some(c) = &l.cluster {
            if c.distance.is_nan() || c.distance <= 0.0 {
                bail!("cluster.distance must be positive");
            }
            let hi = c.max_zoom.unwrap_or(max_zoom.saturating_sub(1));
            if c.min_zoom > hi {
                bail!("cluster: min_zoom {} is above max_zoom {hi}", c.min_zoom);
            }
            out.cluster = Some((
                c.min_zoom,
                hi,
                planetore_core::cluster::ClusterOptions {
                    distance_px: c.distance,
                    count: c.count.clone().unwrap_or_else(|| "point_count".into()),
                    accumulate: {
                        use planetore_core::cluster::Accumulate;
                        [
                            (&c.sum, Accumulate::Sum),
                            (&c.mean, Accumulate::Mean),
                            (&c.min, Accumulate::Min),
                            (&c.max, Accumulate::Max),
                            (&c.comma, Accumulate::Comma),
                        ]
                        .into_iter()
                        .flat_map(|(keys, how)| keys.iter().map(move |k| (k.clone(), how)))
                        .chain(parse_aggregate(&c.aggregate).context("cluster")?)
                        .collect()
                    },
                },
            ));
        }
        if let Some(g) = &l.label_grid {
            if g.size <= 0.0 {
                bail!("label_grid.size must be positive");
            }
            out.label_grid = Some(LabelGridDef {
                size_px: g.size,
                limit: zoom_value(&g.limit, 0.0)
                    .and_then(non_negative)
                    .context("label_grid.limit")?,
                max_zoom: g.max_zoom.unwrap_or(max_zoom.saturating_sub(1)),
                rank: g.rank.clone(),
                rank_start: g.rank_start.unwrap_or(1),
                keep_within: g.keep_within,
                only_if: g.only_if.clone(),
                limit_only_if: g.limit_only_if.clone(),
                rank_points_only: g.rank_points_only,
            });
        }
        Ok(out)
    }

    fn is_empty(&self) -> bool {
        self.filters.is_empty()
            && self.filters_after_merge.is_empty()
            && self.tile_attributes.is_empty()
            && self.output_attributes.is_none()
            && self.zoom_element.is_empty()
            && self.limits.is_empty()
            && self.remove_filled.is_none()
            && self.max_size.is_none()
            && self.merge_lines.is_none()
            && self.merge_polygons.is_none()
            && self.label_grid.is_none()
            && self.cluster.is_none()
            && self.dedupe.is_none()
            && self.merge_multi.is_none()
            && self.shared_borders.is_none()
            && self.shared_nodes.is_none()
            && self.point_density.is_none()
            && self.order_by.is_empty()
            && self.gamma.is_none()
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

/// `all_attributes`: `true` or a filter on names to keep
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RawAllAttributes {
    Bool(bool),
    Filter(RawAllAttributesFilter),
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawAllAttributesFilter {
    /// Names to keep (all if omitted)
    #[serde(default)]
    include: Vec<String>,
    /// Names to exclude
    #[serde(default)]
    exclude: Vec<String>,
    /// Attribute types (name -> `string` / `int` / `float` / `bool`; `*` and `?` wildcards in names).
    /// Inferred from the value if omitted. Attributes that do not convert (e.g. `abc` as `int`) are
    /// not output
    #[serde(default)]
    types: BTreeMap<String, String>,
}

impl Default for RawAllAttributes {
    fn default() -> Self {
        RawAllAttributes::Bool(false)
    }
}

/// Filter on names kept when all source attributes are output (`*` and `?` wildcards)
#[derive(Debug, Clone, Default)]
pub struct AllAttributes {
    /// Names to keep (all if empty)
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// Typed names (wildcards). Exact names win; otherwise wildcards are tried in name order
    pub types: Vec<(String, AttrType)>,
}

impl AllAttributes {
    pub fn keeps(&self, key: &str) -> bool {
        let m = |p: &String| wildcard(p.as_bytes(), key.as_bytes());
        (self.include.is_empty() || self.include.iter().any(m)) && !self.exclude.iter().any(m)
    }

    /// Type set for `key`
    pub fn type_of(&self, key: &str) -> Option<AttrType> {
        self.types
            .iter()
            .find(|(p, _)| p == key)
            .or_else(|| {
                self.types
                    .iter()
                    .find(|(p, _)| wildcard(p.as_bytes(), key.as_bytes()))
            })
            .map(|(_, t)| *t)
    }
}

/// Type written in `all_attributes` `types`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrType {
    String,
    Int,
    Float,
    Bool,
}

impl AttrType {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "string" | "str" => AttrType::String,
            "int" | "integer" => AttrType::Int,
            "float" | "double" | "number" => AttrType::Float,
            "bool" | "boolean" => AttrType::Bool,
            _ => bail!("unknown attribute type '{s}' (string, int, float or bool)"),
        })
    }

    /// Converts a string value to this type; None if it does not convert
    pub fn convert(self, s: &str) -> Option<Value> {
        let t = s.trim();
        match self {
            AttrType::String => Some(Value::String(s.to_string())),
            AttrType::Int => t
                .parse::<i64>()
                .ok()
                .or_else(|| {
                    // Floats like `12.0` become integers too (out-of-range values do not convert)
                    let d = t.parse::<f64>().ok()?;
                    (d.is_finite() && d.abs() < 9.0e18).then_some(d.trunc() as i64)
                })
                .map(Value::Int),
            AttrType::Float => t
                .parse::<f64>()
                .ok()
                .filter(|d| d.is_finite())
                .map(Value::Double),
            AttrType::Bool => match t.to_ascii_lowercase().as_str() {
                "true" | "yes" | "1" | "t" | "y" => Some(Value::Bool(true)),
                "false" | "no" | "0" | "f" | "n" => Some(Value::Bool(false)),
                _ => None,
            },
        }
    }
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawRule {
    /// Source name (one or a list)
    source: OneOrMany,
    /// Output geometry
    #[schemars(schema_with = "schema_doc::geometry")]
    geometry: String,
    /// Condition (tag map, a list means "any", `${...}`, all_of / any_of / not)
    #[serde(default)]
    include_when: Option<J>,
    /// Exclusion condition
    #[serde(default)]
    exclude_when: Option<J>,
    /// Min zoom (number, expression, match)
    #[serde(default)]
    min_zoom: Option<J>,
    /// Max zoom (number, expression, match)
    #[serde(default)]
    max_zoom: Option<J>,
    /// Draw order (smaller first)
    #[serde(default)]
    sort_key: Option<J>,
    /// Tile feature ID (non-negative integer; expressions and `{tag: code, type: integer}` allowed).
    /// If omitted or empty, `source ID × 10 + kind` (OSM: node 1 / way 2 / relation 3, others 0)
    #[serde(default)]
    id: Option<J>,
    /// Buffer outside the tile (pixels; a zoom table is allowed)
    #[serde(default)]
    buffer: Option<J>,
    /// Drop lines / polygons smaller than this (pixels; a zoom table is allowed; values may be `${...}`)
    #[serde(default)]
    min_pixel_size: Option<J>,
    /// Instead of dropping lines / polygons below `min_pixel_size`, keep them with probability
    /// proportional to length / area as a segment of `min_pixel_size` length or a `min_pixel_size`
    /// square (total length / area is roughly preserved, so the distribution of small features shows
    /// at low zooms; like tippecanoe's tiny polygon reduction). Default false (drop)
    #[serde(default)]
    keep_small: bool,
    /// Simplification tolerance (pixels; a zoom table is allowed; values may be `${...}`)
    #[serde(default)]
    simplify_tolerance: Option<J>,
    /// Simplify polygons only outward (no gaps between neighbors, slight overlaps instead)
    #[serde(default)]
    simplify_outward_only: bool,
    /// Clip features to this area (`[west, south, east, north]` in degrees)
    #[serde(default)]
    bbox: Option<[f64; 4]>,
    /// Simplification tolerance at max zoom (pixels; default: the smaller of `simplify_tolerance` and
    /// 0.0625). `0` disables simplification at max zoom (tippecanoe's `--simplify-only-low-zooms`)
    #[serde(default)]
    simplify_at_max_zoom: Option<f64>,
    /// Attribute storing the vertex count after simplification (usually a `_` temporary, used in
    /// post-processing)
    #[serde(default)]
    num_points_attr: Option<String>,
    /// Name attributes (`openmaptiles` or {preset, languages, min_zoom, name, from_relation,
    /// transliterate})
    #[serde(default)]
    names: Option<J>,
    /// Look up the geometry from a join table (`geometry: true`): `{join, on, else: label_point | skip}` (default `skip`)
    #[serde(default)]
    geometry_from: Option<J>,
    /// Attributes (name -> value: constant, {tag}, `${...}`, match / coalesce / join, {value, min_zoom})
    #[serde(default)]
    attributes: BTreeMap<String, J>,
    /// Output every source attribute (tag) as is; values that parse as numbers / booleans become
    /// numbers / booleans. Names in `attributes` use only that definition.
    /// `{include: [...], exclude: [...]}` filters names (`*` and `?` wildcards)
    #[serde(default)]
    all_attributes: RawAllAttributes,
    /// Evaluate after all sources are read (true or a condition; for rules reading collect tables
    /// with `agg` / `side`)
    #[serde(default)]
    defer: Option<J>,
    /// Emit one feature per relation of this definition the feature belongs to (rel_ functions only see
    /// that relation)
    #[serde(default)]
    for_each_relation: Option<String>,
}

/// Attribute definition
#[derive(Debug, Clone)]
pub struct AttrRule {
    pub key: String,
    pub value: Expr,
    /// Number or expression
    pub min_zoom: Expr,
}

/// Name attributes set by `names:` ([`planetore_core::names`])
#[derive(Debug, Clone)]
pub struct NamesRule {
    pub languages: Vec<String>,
    pub min_zoom: u8,
    /// Value used instead of the `name` tag (the `name` tag if absent)
    pub name: Option<Expr>,
    /// Take name tags from the first relation of this definition (`name_tags: true`) the feature
    /// belongs to, instead of the feature
    pub from_relation: Option<String>,
    /// Transliterate name into name:latin when there is no Latin name (default false; Planetiler's
    /// `--transliterate`)
    pub transliterate: bool,
}

/// Names of the name attributes (written to vector_layers)
fn name_fields(n: &NamesRule) -> Vec<String> {
    let mut out: Vec<String> = [
        "name",
        "name_en",
        "name_de",
        "name:latin",
        "name:nonlatin",
        "name_int",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for l in &n.languages {
        let k = format!("name:{l}");
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// Infers the type of an `all_attributes` value from its string. Only values that round-trip to the
/// same string become numbers / booleans (`0123` and `1e3` stay strings)
pub fn infer_value(s: &str) -> Value {
    match s {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Ok(i) = s.parse::<i64>()
        && i.to_string() == s
    {
        return Value::Int(i);
    }
    if let Ok(d) = s.parse::<f64>()
        && d.is_finite()
        && d.to_string() == s
    {
        return Value::Double(d);
    }
    Value::String(s.to_string())
}

/// Rule that emits features (one item of a layer's `features`)
#[derive(Debug, Clone)]
pub struct Rule {
    pub layer: LayerId,
    pub sources: Vec<String>,
    pub geometry: GeometryType,
    /// `geometry: label_point` / `centroid` / `centroid_if_convex` / `innermost_point`: make a point
    /// from any input
    pub label_point: bool,
    pub point_from: Option<PointFrom>,
    pub include: Option<Filter>,
    pub exclude: Option<Filter>,
    pub min_zoom: Expr,
    /// Upper bound (at most the schema's max zoom); when set by an expression, see [`Rule::max_zoom_expr`]
    pub max_zoom: u8,
    pub max_zoom_expr: Option<Expr>,
    pub sort_key: Option<Expr>,
    /// Tile feature ID (if omitted or empty, `source ID × 10 + kind`)
    pub id: Option<Expr>,
    /// Thin points at low zooms (layer `drop_rate`)
    pub drop_rate: Option<DropRateDef>,
    /// Buffer kept outside the tile (pixels). A zoom table is allowed
    pub buffer: ZoomValue,
    pub num_points_attr: Option<String>,
    pub min_pixel_size: ZoomExpr,
    /// Keep too-small lines / polygons as segments / squares ([`planetore_core::Feature::keep_small`])
    pub keep_small: bool,
    /// Do not simplify polygons when slicing (layer `shared_borders`;
    /// [`planetore_core::Feature::shared_borders`])
    pub shared_borders: bool,
    /// Do not simplify lines when slicing (layer `shared_nodes`)
    pub shared_nodes: bool,
    /// Simplify with Visvalingam-Whyatt (layer `simplify_algorithm`)
    pub visvalingam: bool,
    /// Whether to clip to tiles (layer `clip`)
    pub clip: planetore_core::geom::ClipMode,
    /// Simplify polygons only outward
    pub outward_only: bool,
    /// Area to clip features to (world coordinates)
    pub bbox: Option<[f64; 4]>,
    pub tolerance: ZoomExpr,
    /// Simplification tolerance at max zoom (pixels; `None` means the smaller of `tolerance` and 0.0625)
    pub tolerance_at_max_zoom: Option<f64>,
    pub names: Option<NamesRule>,
    /// Look up the geometry from a table
    pub geometry_from: Option<GeometryFrom>,
    pub attributes: Vec<AttrRule>,
    /// Output all source attributes (`all_attributes`)
    pub all_attributes: Option<AllAttributes>,
    /// Features matching this condition are evaluated after all sources are read
    pub defer: Option<Filter>,
    /// include_when / exclude_when use collect tables (cannot be evaluated until reading finishes)
    pub filters_use_collect: bool,
    /// Emit one feature per relation of this definition
    pub for_each_relation: Option<String>,
    /// Attributes that get line-break hints at word boundaries before output (schema `segmenter:`)
    pub segment: Option<(expr::SegmenterRef, Vec<String>)>,
    /// Fill names' name:latin with romaji (schema `segmenter: {romanize: ...}`)
    pub romanize: Option<Arc<RomanizeDef>>,
}

/// `geometry_from: {join: centerlines, on: ${$id}, else: label_point}`
#[derive(Debug, Clone)]
pub struct GeometryFrom {
    pub table: Arc<JoinTable>,
    pub on: Expr,
    /// Emit a representative point when the table has no row (default: emit nothing)
    pub else_label_point: bool,
}

fn parse_geometry_from(v: &J, joins: &Joins) -> Result<GeometryFrom> {
    let J::Object(m) = v else {
        bail!("geometry_from must be {{join: <name>, on: <value>, else: label_point}}");
    };
    let mut join = None;
    let mut on = None;
    let mut else_label_point = false;
    for (k, x) in m {
        match k.as_str() {
            "join" => {
                let name = x.as_str().context("join must be the name of a join")?;
                let t = joins.get(name).with_context(|| {
                    format!(
                        "unknown join '{name}'{}",
                        did_you_mean(name, joins.keys().map(String::as_str))
                    )
                })?;
                if !t.with_geometry {
                    bail!("join '{name}' needs 'geometry: true' to be used in geometry_from");
                }
                join = Some(t.clone());
            }
            "on" => {
                on = Some(match x {
                    J::String(t) if calc::calc_source(t).is_none() => {
                        Expr::Tag(calc::TagKey::new(t))
                    }
                    other => Expr::parse_with(other, joins)?,
                })
            }
            "else" => match x.as_str() {
                Some("label_point") => else_label_point = true,
                Some("skip") => else_label_point = false,
                _ => bail!("else must be label_point or skip"),
            },
            other => bail!("unknown key '{other}' in geometry_from (join / on / else)"),
        }
    }
    Ok(GeometryFrom {
        table: join.context("geometry_from needs 'join'")?,
        on: on.context("geometry_from needs 'on'")?,
        else_label_point,
    })
}

/// Suggests a close candidate for a likely typo as `" (did you mean 'x'?)"` (empty if none)
pub fn did_you_mean<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> String {
    let limit = (name.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .map(|c| (edit_distance(name, c), c))
        .filter(|&(d, c)| d <= limit && c != name)
        .min()
        .map(|(_, c)| format!(" (did you mean '{c}'?)"))
        .unwrap_or_default()
}

/// Adds a close name to serde errors like "unknown field `x`, expected one of `a`, `b`" or
/// "unknown variant ..." (`min_zom` -> `min_zoom`)
pub fn with_field_hint(e: impl std::fmt::Display) -> anyhow::Error {
    let msg = e.to_string();
    // The top level is not a mapping (not a schema file): do not echo its content
    if msg.contains("expected struct RawSchema") {
        let got = msg
            .strip_prefix("invalid type: ")
            .and_then(|r| r.split([' ', ',']).next())
            .unwrap_or("something else");
        return anyhow::anyhow!(
            "not a schema: the top level must be a mapping (name: / sources: / layers: ...), got {got} (to make tiles from a vector file without a schema, use `planetore tile`)"
        );
    }
    let hint = (|| {
        let rest = msg
            .split_once("unknown field `")
            .or_else(|| msg.split_once("unknown variant `"))?
            .1;
        let (name, rest) = rest.split_once('`')?;
        let expected = rest.split_once("expected ")?.1;
        // Candidates are in backticks ("one of `a`, `b`" / "`a` or `b`" / "`a`")
        let candidates: Vec<&str> = expected.split('`').skip(1).step_by(2).collect();
        Some(did_you_mean(name, candidates))
    })()
    .unwrap_or_default();
    anyhow::anyhow!("{msg}{hint}")
}

/// Adds the original file's line and column to errors from reading layer rules (bad expressions
/// etc.) by turning the error context (`layer 'x', feature #2` -> `attribute 'name'` ...) into a
/// YAML path
fn locate_rule_error(e: anyhow::Error, text: &str, layer_ids: &[String]) -> anyhow::Error {
    let mut path = String::new();
    for c in e.chain() {
        let c = c.to_string();
        let step = (|| -> Option<String> {
            if let Some(rest) = c.strip_prefix("layer '") {
                let (id, rest) = rest.split_once('\'')?;
                let i = layer_ids.iter().position(|l| l == id)?;
                let mut p = format!("layers[{i}]");
                if let Some(n) = rest.strip_prefix(", feature #") {
                    let n: usize = n
                        .split(|c: char| !c.is_ascii_digit())
                        .next()?
                        .parse()
                        .ok()?;
                    p += &format!(".features[{}]", n.checked_sub(1)?);
                }
                return Some(p);
            }
            if let Some(rest) = c.strip_prefix("attribute '") {
                let (k, rest) = rest.split_once('\'')?;
                let mut p = format!(".attributes.{k}");
                if rest == ": min_zoom" {
                    p += ".min_zoom";
                }
                return Some(p);
            }
            const KEYS: &[&str] = &[
                "include_when",
                "exclude_when",
                "min_zoom",
                "max_zoom",
                "sort_key",
                "id",
                "buffer",
                "min_pixel_size",
                "keep_small",
                "simplify_tolerance",
                "simplify_at_max_zoom",
                "simplify_outward_only",
                "bbox",
                "names",
                "geometry_from",
            ];
            KEYS.contains(&c.as_str()).then(|| format!(".{c}"))
        })();
        match step {
            // The first step must be the layer
            Some(s) if path.is_empty() == s.starts_with("layers[") => path += &s,
            _ => break,
        }
    }
    match (path.is_empty(), yaml_locate::locate_path(text, &path)) {
        (false, Some((line, col))) => e.context(format!("{path} at line {line} column {col}")),
        _ => e,
    }
}

/// Edit distance (a transposition of adjacent characters counts as 1)
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let w = b.len() + 1;
    let mut d: Vec<usize> = (0..(a.len() + 1) * w).collect();
    for i in 0..=a.len() {
        d[i * w] = i;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[(i - 1) * w + j] + 1)
                .min(d[i * w + j - 1] + 1)
                .min(d[(i - 1) * w + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[(i - 2) * w + j - 2] + 1);
            }
            d[i * w + j] = v;
        }
    }
    d[a.len() * w + b.len()]
}

impl Rule {
    fn matches(&self, ctx: &Ctx<'_, '_>) -> bool {
        self.include.as_ref().is_none_or(|w| w.matches(ctx))
            && !self.exclude.as_ref().is_some_and(|w| w.matches(ctx))
    }

    /// Tag names read by the rule (excluding per-language tags of `names:`)
    pub fn tag_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.include.iter().chain(&self.exclude) {
            out.extend(f.tag_names());
        }
        for e in self.exprs() {
            out.extend(e.tag_names());
        }
        out.retain(|k| !k.starts_with('$'));
        out.sort();
        out.dedup();
        out
    }

    /// Visits the `${...}` evaluated per feature
    fn visit_calcs_mut(&mut self, f: &mut dyn FnMut(&mut calc::Calc)) {
        for w in [&mut self.include, &mut self.exclude, &mut self.defer]
            .into_iter()
            .flatten()
        {
            w.visit_calcs_mut(f);
        }
        self.min_zoom.visit_calcs_mut(f);
        for e in [&mut self.max_zoom_expr, &mut self.sort_key, &mut self.id]
            .into_iter()
            .flatten()
        {
            e.visit_calcs_mut(f);
        }
        if let Some(e) = self.names.as_mut().and_then(|n| n.name.as_mut()) {
            e.visit_calcs_mut(f);
        }
        if let Some(g) = &mut self.geometry_from {
            g.on.visit_calcs_mut(f);
        }
        for a in &mut self.attributes {
            a.value.visit_calcs_mut(f);
            a.min_zoom.visit_calcs_mut(f);
        }
    }

    fn exprs(&self) -> impl Iterator<Item = &Expr> {
        [
            Some(&self.min_zoom),
            self.max_zoom_expr.as_ref(),
            self.sort_key.as_ref(),
            self.id.as_ref(),
            self.names.as_ref().and_then(|n| n.name.as_ref()),
            self.geometry_from.as_ref().map(|g| &g.on),
        ]
        .into_iter()
        .flatten()
        .chain(self.attributes.iter().flat_map(|a| [&a.value, &a.min_zoom]))
    }

    /// Whether expressions use `wikidata_name`
    pub fn uses_wikidata(&self) -> bool {
        self.include
            .iter()
            .chain(&self.exclude)
            .any(|f| f.uses_wikidata())
            || self.exprs().any(|e| e.uses_wikidata())
    }

    /// collect tables used by expressions
    pub fn collect_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.include.iter().chain(&self.exclude) {
            out.extend(f.collect_names());
        }
        for e in self.exprs() {
            out.extend(e.collect_names());
        }
        out.sort();
        out.dedup();
        out
    }

    /// collect tables (final values) can only be used by defer rules
    fn checked_collects(mut self) -> Result<Self> {
        let names = self.collect_names();
        if !names.is_empty() && self.defer.is_none() {
            bail!(
                "agg() / side() ({}) can only be used in rules with 'defer' (or in layer filters)",
                names.join(", ")
            );
        }
        if self
            .defer
            .as_ref()
            .is_some_and(|d| !d.collect_names().is_empty())
        {
            bail!("defer cannot use agg() / side()");
        }
        self.filters_use_collect = self
            .include
            .iter()
            .chain(&self.exclude)
            .any(|f| !f.collect_names().is_empty());
        Ok(self)
    }

    /// Relation definition names used by expressions
    fn relation_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for f in self.include.iter().chain(&self.exclude) {
            out.extend(f.relation_names());
        }
        for e in [
            Some(&self.min_zoom),
            self.max_zoom_expr.as_ref(),
            self.sort_key.as_ref(),
            self.id.as_ref(),
        ]
        .into_iter()
        .flatten()
        .chain(self.attributes.iter().flat_map(|a| [&a.value, &a.min_zoom]))
        {
            out.extend(e.relation_names());
        }
        out.extend(self.for_each_relation.iter().cloned());
        out.extend(self.names.iter().flat_map(|n| n.from_relation.clone()));
        out.sort();
        out.dedup();
        out
    }
}

/// The schema file a command writes, besides reading the others ([`Schema::read_files_besides`])
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Maintained {
    None,
    /// `segmenter: {readings: [...]}` (`planetore readings`)
    Readings,
    /// `wikidata:` (`planetore wikidata`)
    Wikidata,
}

/// Loaded schema
#[derive(Debug, Clone)]
pub struct Schema {
    pub name: String,
    pub description: String,
    pub attribution: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Paths are resolved against the schema file's directory
    pub sources: BTreeMap<String, SourceDef>,
    /// Tables joining attributes by key. Rows are loaded before the build
    pub joins: Joins,
    /// OSM relations whose values members read (collected in pass 1)
    pub relations: Arc<RelationStore>,
    pub layers: LayerRegistry,
    pub rules: Vec<Rule>,
    /// Layer name -> layer post-processing (line / polygon merging)
    pub postprocess: BTreeMap<String, LayerPostprocess>,
    /// Rust plugins (built by the CLI by name)
    pub plugins: Vec<PluginDef>,
    /// Likely mistakes that do not stop loading
    pub warnings: Vec<String>,
    /// Schema argument values (`args:` defaults and given values)
    pub args: BTreeMap<String, J>,
    /// `defs:` names and their expressions as written (without `${...}`)
    pub defs: BTreeMap<String, String>,
    /// Base schema files followed through `extends:`
    pub extends: Vec<PathBuf>,
    /// Wikidata name translation file
    pub wikidata: Option<WikidataDef>,
    /// Files of `segmenter: {readings: [...]}` (written by `planetore readings`)
    pub segmenter_readings: Vec<PathBuf>,
    /// `segmenter: {engine: ...}` (sudachi if omitted); `None` without `segmenter:`
    pub segmenter_engine: Option<String>,
    /// Files read besides sources (segmenter dictionary / config / readings, WASM
    /// plugins); watched by `build --watch`
    pub other_files: Vec<PathBuf>,
    /// Output settings (`output:`; paths resolved against the schema file's directory)
    pub output: Output,
    /// Patches in order
    pub patches: Vec<PatchDef>,
}

/// How a point is made from any input
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointFrom {
    /// Representative point inside polygons; for lines, the vertex nearest the centroid
    LabelPoint,
    /// Centroid (may fall outside the polygon)
    Centroid,
    /// Centroid for convex polygons, otherwise the representative point
    CentroidIfConvex,
    /// Point farthest from the edge inside the polygon (polylabel; suits long or intricate polygons)
    Innermost,
}

/// Names allowed in `geometry`
pub const GEOMETRY_NAMES: [&str; 7] = [
    "point",
    "line",
    "polygon",
    "label_point",
    "centroid",
    "centroid_if_convex",
    "innermost_point",
];

/// Geometry type and how points are made
fn parse_geometry(s: &str) -> Result<(GeometryType, Option<PointFrom>)> {
    Ok(match s {
        "point" => (GeometryType::Point, None),
        "line" => (GeometryType::Line, None),
        "polygon" => (GeometryType::Polygon, None),
        "label_point" => (GeometryType::Point, Some(PointFrom::LabelPoint)),
        "centroid" => (GeometryType::Point, Some(PointFrom::Centroid)),
        "centroid_if_convex" => (GeometryType::Point, Some(PointFrom::CentroidIfConvex)),
        "innermost_point" => (GeometryType::Point, Some(PointFrom::Innermost)),
        _ => bail!(
            "unknown geometry '{s}'{} (point / line / polygon / label_point / centroid / centroid_if_convex / innermost_point)",
            did_you_mean(s, GEOMETRY_NAMES)
        ),
    })
}

/// Schema format
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFormat {
    Yaml,
    /// JSON / JSONC / JSON5 (read with the JSON5 parser; comments and trailing commas allowed)
    Json,
}

impl SchemaFormat {
    /// From the extension (YAML if unknown)
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("json" | "jsonc" | "json5") => Self::Json,
            _ => Self::Yaml,
        }
    }

    /// From the content (e.g. stdin): JSON if it starts with `{`, otherwise YAML
    pub fn sniff(text: &str) -> Self {
        let body = text
            .lines()
            .map(str::trim_start)
            .find(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with('#'))
            .unwrap_or("");
        if body.starts_with('{') {
            Self::Json
        } else {
            Self::Yaml
        }
    }
}

/// Reads a schema file and picks its format from the extension. Jsonnet is not read: convert it
/// to JSON first (`jsonnet schema.jsonnet > schema.json`).
pub(crate) fn read_schema_file(path: &Path) -> Result<(String, SchemaFormat)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if matches!(ext.as_deref(), Some("jsonnet" | "libsonnet")) {
        bail!(
            "{}: Jsonnet schemas are not read; convert it to JSON first \
             (e.g. `jsonnet {} > schema.json`) or write the schema in YAML / JSON",
            path.display(),
            path.display()
        );
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    Ok((text, SchemaFormat::from_path(path)))
}

impl Schema {
    /// Every local file the schema reads, besides the schema file itself: base schemas, sources
    /// (with `*` / `?` expanded; Shapefile companions aside), patch masks, the Wikidata table,
    /// dictionaries, readings tables and WASM plugins. Commands that write files refuse to
    /// overwrite any of these, and `build --watch` watches them.
    pub fn read_files(&self) -> Vec<PathBuf> {
        self.read_files_besides(Maintained::None)
    }

    /// [`Schema::read_files`] for a command that writes one of them (`readings` the readings
    /// tables, `wikidata` the Wikidata table): only that entry is left out, so a path that is
    /// also read in another role (a base schema, a source, ...) stays an input.
    pub fn read_files_besides(&self, maintained: Maintained) -> Vec<PathBuf> {
        let is_pattern = |p: &Path| p.to_string_lossy().contains(['*', '?']);
        let mut out: Vec<PathBuf> = self.extends.clone();
        for d in self.sources.values() {
            // A pattern as written is not a file; what it expands to is (even a name with `?`)
            for p in std::iter::once(&d.path).chain(&d.extra_paths) {
                if !is_pattern(p) {
                    out.push(p.clone());
                }
            }
            out.extend(d.expand_paths().unwrap_or_default());
        }
        for p in &self.patches {
            if !is_pattern(&p.mask) {
                out.push(p.mask.clone());
            }
            out.extend(expand_glob(&p.mask).unwrap_or_default());
        }
        if maintained != Maintained::Wikidata {
            out.extend(self.wikidata.iter().map(|w| w.path.clone()));
        }
        // Dictionary, config, readings tables, WASM plugins: one listing of each readings table
        // is the readings entry
        let mut readings: Vec<&PathBuf> = match maintained {
            Maintained::Readings => self.segmenter_readings.iter().collect(),
            _ => Vec::new(),
        };
        for f in &self.other_files {
            if let Some(i) = readings.iter().position(|r| *r == f) {
                readings.swap_remove(i);
                continue;
            }
            out.push(f.clone());
        }
        // URLs are not local files
        out.retain(|p| !p.to_string_lossy().contains("://"));
        let mut seen = std::collections::HashSet::new();
        out.retain(|p| seen.insert(p.clone()));
        out
    }

    /// Waits until the `segmenter:` dictionary has been opened (opening starts on another thread when
    /// the schema is loaded); returns the error if it failed.
    /// An engine left to a plugin is not waited for until [`Self::open_plugin_segmenter`] gives it,
    /// nor a dictionary to download ([`Self::segmenter_download`])
    pub fn wait_ready(&self) -> Result<()> {
        match &self.joins.segmenter {
            Some(s) if !s.is_deferred() => s.wait().context("segmenter"),
            _ => Ok(()),
        }
    }

    /// JSON Schema of the schema (for editor completion and validation; works for YAML and JSON)
    pub fn json_schema() -> J {
        schemars::schema_for!(RawSchema).to_value()
    }

    /// Loads from a file. The format follows the extension (.json / .jsonc / .json5 as JSON5,
    /// otherwise YAML; .jsonnet is an error)
    pub fn from_path(path: &Path) -> Result<Self> {
        Self::from_path_with_args(path, &ArgValues::new())
    }

    /// Loads from a file with argument (`args:`) values
    pub fn from_path_with_args(path: &Path, given: &ArgValues) -> Result<Self> {
        let base = path.parent().unwrap_or(Path::new("."));
        let (text, format) = read_schema_file(path)?;
        let mut stack = Vec::new();
        if let Ok(c) = path.canonicalize() {
            stack.push(c);
        }
        Self::from_text_extending(&text, format, base, given, &mut stack)
            .with_context(|| format!("load schema {}", path.display()))
    }

    /// Follows and merges `extends` if present, then loads
    fn from_text_extending(
        text: &str,
        format: SchemaFormat,
        base_dir: &Path,
        given: &ArgValues,
        stack: &mut Vec<PathBuf>,
    ) -> Result<Self> {
        if !extends::mentions_extends(text) {
            return Self::from_text_with_args(text, format, base_dir, given);
        }
        let mut files = Vec::new();
        let tree = extends::load_text(text, format, base_dir, stack, &mut files)?;
        let text = yaml_serde::to_string(&tree)?;
        // Line/column in the merged tree belong to no single file, so errors get no position
        let mut schema = Self::from_yaml_inner(&text, base_dir, given, None)?;
        schema.extends = files;
        Ok(schema)
    }

    /// Loads from a string. `base_dir` is the base for relative source paths
    pub fn from_text(text: &str, format: SchemaFormat, base_dir: &Path) -> Result<Self> {
        Self::from_text_with_args(text, format, base_dir, &ArgValues::new())
    }

    /// Loads from a string with argument (`args:`) values
    pub fn from_text_with_args(
        text: &str,
        format: SchemaFormat,
        base_dir: &Path,
        given: &ArgValues,
    ) -> Result<Self> {
        if extends::mentions_extends(text) {
            return Self::from_text_extending(text, format, base_dir, given, &mut Vec::new());
        }
        match format {
            SchemaFormat::Yaml => Self::from_yaml_with_args(text, base_dir, given),
            SchemaFormat::Json => Self::from_json_with_args(text, base_dir, given),
        }
    }

    /// Loads from JSON / JSONC / JSON5
    pub fn from_json(text: &str, base_dir: &Path) -> Result<Self> {
        Self::from_json_with_args(text, base_dir, &ArgValues::new())
    }

    fn from_json_with_args(text: &str, base_dir: &Path, given: &ArgValues) -> Result<Self> {
        let mut v: J = json5::from_str(text).map_err(|e| anyhow::anyhow!("{e}"))?;
        let values = args::resolve(v.get("args"), given)?;
        let defs = args::resolve_defs(v.get("defs"), &values)?;
        let used = args::apply_json(&mut v, &values, &defs)?;
        let unused = args::unused_defs(v.get("defs"), &used);
        let written = args::written_defs(v.get("defs"));
        let raw: RawSchema = serde_json::from_value(v).map_err(with_field_hint)?;
        let mut schema = Self::from_raw(raw, base_dir)?;
        schema.args = values;
        schema.defs = written;
        schema.warn_unused_defs(unused);
        Ok(schema)
    }

    /// `base_dir` is the base for relative source paths
    pub fn from_yaml(text: &str, base_dir: &Path) -> Result<Self> {
        Self::from_yaml_with_args(text, base_dir, &ArgValues::new())
    }

    fn from_yaml_with_args(text: &str, base_dir: &Path, given: &ArgValues) -> Result<Self> {
        Self::from_yaml_inner(text, base_dir, given, Some(text))
    }

    /// `orig` is the original file content used to locate errors (None: no position)
    fn from_yaml_inner(
        text: &str,
        base_dir: &Path,
        given: &ArgValues,
        orig: Option<&str>,
    ) -> Result<Self> {
        // Merge keys (`<<: *anchor`) and args are expanded on the tree, then written out and re-read:
        // deserializing directly from a Value cannot turn numeric keys like `{9: 2}` into strings.
        let mut values = BTreeMap::new();
        let mut unused = Vec::new();
        let mut written = BTreeMap::new();
        let raw: RawSchema =
            if text.contains("<<") || text.contains("args") || text.contains("defs") {
                let mut v: yaml_serde::Value = yaml_serde::from_str(text)?;
                v.apply_merge()?;
                let defs: Option<J> = v
                    .get("args")
                    .map(|a| yaml_serde::from_value(a.clone()))
                    .transpose()?;
                values = args::resolve(defs.as_ref(), given)?;
                let exprs: Option<J> = v
                    .get("defs")
                    .map(|a| yaml_serde::from_value(a.clone()))
                    .transpose()?;
                let resolved = args::resolve_defs(exprs.as_ref(), &values)?;
                let used = args::apply_yaml(&mut v, &values, &resolved)?;
                unused = args::unused_defs(exprs.as_ref(), &used);
                written = args::written_defs(exprs.as_ref());
                // Line/column of the re-serialized text do not match the original file, so map them back
                yaml_serde::from_str(&yaml_serde::to_string(&v)?)
                    .map_err(|e| with_field_hint(yaml_locate::relocate(e, orig)))?
            } else {
                args::resolve(None, given)?;
                yaml_serde::from_str(text).map_err(|e| match orig {
                    Some(_) => with_field_hint(e),
                    None => with_field_hint(yaml_locate::relocate(e, None)),
                })?
            };
        let layer_ids: Vec<String> = raw.layers.iter().map(|l| l.id.clone()).collect();
        let mut schema = Self::from_raw(raw, base_dir).map_err(|e| match orig {
            Some(text) => locate_rule_error(e, text, &layer_ids),
            None => e,
        })?;
        schema.args = values;
        schema.defs = written;
        schema.warn_unused_defs(unused);
        Ok(schema)
    }

    fn warn_unused_defs(&mut self, unused: Vec<String>) {
        for name in unused {
            self.warnings.push(format!(
                "def '{name}' is not used (defs.{name} appears nowhere)"
            ));
        }
    }

    fn from_raw(raw: RawSchema, base_dir: &Path) -> Result<Self> {
        let limit = planetore_core::tileid::MAX_ZOOM;
        if raw.minzoom > raw.maxzoom || raw.maxzoom > limit {
            bail!(
                "bad zoom range {}..{} (max {limit})",
                raw.minzoom,
                raw.maxzoom
            );
        }
        let mut sources = raw.sources;
        for s in sources.values_mut() {
            if s.path.is_relative() {
                s.path = base_dir.join(&s.path);
            }
        }
        let patches = Self::parse_patches(&raw.patches, base_dir, &mut sources)?;
        let mut joins = Joins::new();
        let mut warnings = Vec::new();
        if let Some(sg) = &raw.segmenter {
            joins.segmenter =
                Some(Self::open_segmenter(sg, base_dir, &mut warnings).context("segmenter")?);
        }
        let romanize_def = match (&raw.segmenter, &joins.segmenter) {
            (Some(sg), Some(seg)) => sg
                .romanize
                .as_ref()
                .filter(|r| r.names.unwrap_or(true))
                .map(|r| {
                    let or = |v: &Option<Vec<String>>, d: &[&str]| {
                        v.clone()
                            .unwrap_or_else(|| d.iter().map(|s| s.to_string()).collect())
                    };
                    Arc::new(RomanizeDef {
                        segmenter: seg.clone(),
                        from: or(&r.from, &["name:ja", "name"]),
                        reading_tags: or(
                            &r.reading_tags,
                            &["name:ja-Hira", "name:ja-Kana", "name:ja_kana"],
                        ),
                    })
                }),
            _ => None,
        };
        for (name, j) in &raw.joins {
            if !sources.contains_key(&j.source) {
                bail!(
                    "join '{name}': unknown source '{}'{}",
                    j.source,
                    did_you_mean(&j.source, sources.keys().map(String::as_str))
                );
            }
            joins.insert(
                name.clone(),
                Arc::new(
                    JoinTable::new(name, &j.source, &j.key)
                        .with_geometry(j.geometry)
                        .with_layer(j.layer.clone()),
                ),
            );
        }
        let mut relation_defs = Vec::new();
        for (name, v) in &raw.relations {
            relation_defs.push(
                relations::RelationDef::parse(name, v, &joins)
                    .with_context(|| format!("relation '{name}'"))?,
            );
        }
        let relations = Arc::new(RelationStore::new(relation_defs));
        for (name, v) in &raw.collect {
            let t = collect::CollectTable::parse(name, v, &joins, &relations)
                .with_context(|| format!("collect '{name}'"))?;
            for src in t.sources.iter().chain(t.keys_sources()) {
                if !sources.contains_key(src) {
                    bail!(
                        "collect '{name}': unknown source '{src}'{}",
                        did_you_mean(src, sources.keys().map(String::as_str))
                    );
                }
            }
            let mut rel_names: Vec<String> =
                t.exprs().iter().flat_map(|e| e.relation_names()).collect();
            rel_names.extend(t.filters().iter().flat_map(|f| f.relation_names()));
            for r in rel_names {
                if relations.def_index(&r).is_none() {
                    bail!(
                        "collect '{name}': unknown relation '{r}'{} (define it under 'relations:')",
                        did_you_mean(&r, relations.names())
                    );
                }
            }
            if t.exprs().iter().any(|e| !e.collect_names().is_empty())
                || t.filters().iter().any(|f| !f.collect_names().is_empty())
            {
                bail!("collect '{name}': agg() / side() cannot be used while collecting");
            }
            joins.collects.insert(name.clone(), Arc::new(t));
        }
        let feature_source_names: BTreeSet<String> = sources.keys().cloned().collect();
        let mut layers = LayerRegistry::new();
        let mut rules = Vec::new();
        let mut postprocess = BTreeMap::new();
        for l in &raw.layers {
            if layers.id(&l.id).is_some() {
                bail!("layer '{}' is defined twice", l.id);
            }
            let post = LayerPostprocess::parse(l, raw.maxzoom, &joins)
                .with_context(|| format!("layer '{}'", l.id))?;
            if !post.is_empty() {
                postprocess.insert(l.id.clone(), post);
            }
            let mut info = LayerInfo::new(&l.id);
            info.description = l.description.clone();
            if let Some(e) = l.extent {
                if !(256..=8192).contains(&e) || !e.is_power_of_two() {
                    bail!(
                        "layer '{}': extent must be a power of 2 from 256 to 8192, got {e}",
                        l.id
                    );
                }
                info.extent = e;
            }
            match l.drop_as_needed {
                RawAsNeeded::On(on) => info.drop_as_needed = on,
                RawAsNeeded::How(h) => {
                    info.drop_as_needed = true;
                    info.drop_strategy = h.strategy();
                }
                RawAsNeeded::Off => {}
            }
            match l.coalesce_as_needed {
                RawAsNeeded::On(on) => info.coalesce_as_needed = on,
                RawAsNeeded::How(h) => info.coalesce_strategy = Some(h.strategy()),
                RawAsNeeded::Off => {}
            }
            let layer = layers.add(info);
            let mut lmin = u8::MAX;
            let mut lmax = 0u8;
            let drop_rate = match &l.drop_rate {
                Some(d) if !(d.rate >= 1.0 && d.rate.is_finite()) => {
                    bail!("layer '{}': drop_rate.rate must be 1 or more", l.id)
                }
                Some(d)
                    if d.retain_multiplier
                        .is_some_and(|m| !(m >= 1.0 && m.is_finite())) =>
                {
                    bail!(
                        "layer '{}': drop_rate.retain_multiplier must be 1 or more",
                        l.id
                    )
                }
                Some(d) => Some(DropRateDef {
                    rate: d.rate,
                    base_zoom: d.base_zoom.unwrap_or(raw.maxzoom),
                    lines: d.lines,
                    polygons: d.polygons,
                    retain_multiplier: d.retain_multiplier.unwrap_or(1.0),
                }),
                None => None,
            };
            for (i, r) in l.features.iter().enumerate() {
                let mut rule = Self::parse_rule(
                    layer,
                    r,
                    raw.minzoom,
                    raw.maxzoom,
                    &feature_source_names,
                    &joins,
                )
                .with_context(|| format!("layer '{}', feature #{}", l.id, i + 1))?;
                rule.drop_rate = drop_rate;
                rule.shared_borders =
                    !matches!(l.shared_borders, None | Some(RawSharedBorders::On(false)));
                rule.shared_nodes =
                    !matches!(l.shared_nodes, None | Some(RawSharedBorders::On(false)));
                rule.visvalingam = l.simplify_algorithm == Some(RawSimplifyAlgorithm::Visvalingam);
                rule.clip = match l.clip {
                    None | Some(RawClip::On(true)) => planetore_core::geom::ClipMode::Clip,
                    Some(RawClip::On(false)) => planetore_core::geom::ClipMode::NoClip,
                    Some(RawClip::Mode(RawClipMode::SingleTile)) => {
                        planetore_core::geom::ClipMode::SingleTile
                    }
                };
                for name in rule.relation_names() {
                    if relations.def_index(&name).is_none() {
                        bail!(
                            "layer '{}', feature #{}: unknown relation '{name}'{} (define it under 'relations:')",
                            l.id,
                            i + 1,
                            did_you_mean(&name, relations.names())
                        );
                    }
                }
                if let Some(name) = rule.names.as_ref().and_then(|n| n.from_relation.as_ref())
                    && !relations
                        .def_index(name)
                        .is_some_and(|d| relations.has_name_tags(d))
                {
                    bail!(
                        "layer '{}', feature #{}: names.from_relation '{name}' needs 'name_tags: true' in the relation",
                        l.id,
                        i + 1
                    );
                }
                let static_min = rule
                    .min_zoom
                    .constants()
                    .and_then(|c| {
                        c.iter()
                            .filter_map(|v| match v {
                                planetore_core::Value::Int(i) => Some((*i).clamp(0, 255) as u8),
                                _ => None,
                            })
                            .min()
                    })
                    .unwrap_or(raw.minzoom);
                // A constant zoom where the rule never appears (usually a typo)
                if let Expr::Const(planetore_core::Value::Int(m)) = &rule.min_zoom {
                    if *m > rule.max_zoom as i64 {
                        warnings.push(format!(
                            "layer '{}', feature #{}: min_zoom {m} is above max_zoom {}, so it never appears",
                            l.id,
                            i + 1,
                            rule.max_zoom
                        ));
                    } else if *m > raw.maxzoom as i64 {
                        warnings.push(format!(
                            "layer '{}', feature #{}: min_zoom {m} is above the schema's maxzoom {}, so it never appears",
                            l.id,
                            i + 1,
                            raw.maxzoom
                        ));
                    }
                }
                lmin = lmin.min(static_min);
                lmax = lmax.max(rule.max_zoom);
                let info = layers.get_mut(layer);
                // Attribute names and types are collected from the features written to tiles into the metadata
                info.fields_from_data |= rule.all_attributes.is_some();
                if rule.drop_rate.is_some_and(|d| d.retain_multiplier > 1.0) {
                    info.fields
                        .insert(RETAIN_FIRST_ATTR.to_string(), "Boolean".to_string());
                }
                if let Some(n) = &rule.names {
                    for k in name_fields(n) {
                        info.fields.entry(k).or_insert_with(|| "String".to_string());
                    }
                }
                for a in &rule.attributes {
                    // Attributes starting with `_` are temporaries for post-processing (not written to tiles)
                    if a.key.starts_with('_') {
                        continue;
                    }
                    let ty = a.value.field_type();
                    match info.fields.get(&a.key) {
                        None => {
                            info.fields.insert(a.key.clone(), ty.to_string());
                        }
                        Some(prev) if prev != ty => warnings.push(format!(
                            "layer '{}': attribute '{}' is {prev} in one feature and {ty} in another",
                            l.id, a.key
                        )),
                        Some(_) => {}
                    }
                }
                let mut rule = rule;
                if let (Some(sg), Some(s)) = (&raw.segmenter, &joins.segmenter) {
                    let in_layers =
                        |ls: Option<&Vec<String>>| ls.is_none_or(|ls| ls.contains(&l.id));
                    if !sg.attributes.is_empty() && in_layers(sg.layers.as_ref()) {
                        rule.segment = Some((s.clone(), sg.attributes.clone()));
                    }
                    let rz_layers = sg
                        .romanize
                        .as_ref()
                        .and_then(|r| r.layers.as_ref())
                        .or(sg.layers.as_ref());
                    if in_layers(rz_layers) {
                        rule.romanize = romanize_def.clone();
                    }
                }
                rules.push(rule);
            }
            if let (Some(lo), Some(hi)) = (l.min_zoom, l.max_zoom)
                && lo > hi
            {
                bail!("layer '{}': min_zoom {lo} is above max_zoom {hi}", l.id);
            }
            let info = layers.get_mut(layer);
            info.min_zoom = l.min_zoom.unwrap_or(lmin).clamp(raw.minzoom, raw.maxzoom);
            info.max_zoom = l.max_zoom.unwrap_or(lmax).clamp(info.min_zoom, raw.maxzoom);
            // Label grid rank attribute
            if let Some(key) = l.label_grid.as_ref().and_then(|g| g.rank.as_ref()) {
                info.fields
                    .entry(key.clone())
                    .or_insert_with(|| "Number".to_string());
            }
            // Cluster count attribute
            if let Some(c) = &l.cluster {
                info.fields
                    .entry(c.count.clone().unwrap_or_else(|| "point_count".into()))
                    .or_insert_with(|| "Number".to_string());
            }
        }
        for p in &raw.plugins {
            for s in &p.sources {
                if !sources.contains_key(s) {
                    bail!(
                        "plugin '{}': unknown source '{s}'{}",
                        p.name,
                        did_you_mean(s, sources.keys().map(String::as_str))
                    );
                }
            }
        }
        let used: BTreeSet<&str> = rules
            .iter()
            .flat_map(|r| r.sources.iter().map(String::as_str))
            .chain(joins.values().map(|j| j.source.as_str()))
            .chain(
                joins
                    .collects
                    .values()
                    .flat_map(|c| c.sources.iter().chain(c.keys_sources()))
                    .map(String::as_str),
            )
            .chain(
                raw.plugins
                    .iter()
                    .flat_map(|p| p.sources.iter().map(String::as_str)),
            )
            .collect();
        for name in sources.keys() {
            if !used.contains(name.as_str()) {
                warnings.push(format!("source '{name}' is not used by any layer or join"));
            }
        }
        if let Some(sg) = &raw.segmenter {
            let rz = sg.romanize.as_ref().and_then(|r| r.layers.as_ref());
            for l in sg.layers.iter().chain(rz).flatten() {
                if layers.id(l).is_none() {
                    bail!(
                        "segmenter: unknown layer '{l}'{}",
                        did_you_mean(l, layers.iter().map(|i| i.name.as_str()))
                    );
                }
            }
        }
        let resolve = |p: &Path| {
            if p.is_relative() {
                base_dir.join(p)
            } else {
                p.to_path_buf()
            }
        };
        let other_files: Vec<PathBuf> = raw
            .segmenter
            .iter()
            .flat_map(|sg| {
                sg.dictionary
                    .iter()
                    .chain(&sg.config)
                    .chain(&sg.readings)
                    .map(|p| resolve(p))
            })
            .chain(
                raw.plugins
                    .iter()
                    .filter_map(|p| match p.options.get("wasm") {
                        Some(J::String(w)) => Some(base_dir.join(w)),
                        _ => None,
                    }),
            )
            .collect();
        let segmenter_readings: Vec<PathBuf> = raw
            .segmenter
            .iter()
            .flat_map(|sg| sg.readings.iter().map(|p| resolve(p)))
            .collect();
        let output = match raw.output {
            Some(o) => o.resolve(base_dir)?,
            None => Output::default(),
        };
        Ok(Self {
            name: raw.name,
            description: raw.description,
            attribution: raw.attribution,
            min_zoom: raw.minzoom,
            max_zoom: raw.maxzoom,
            sources,
            joins,
            relations,
            layers,
            rules,
            postprocess,
            plugins: raw
                .plugins
                .into_iter()
                .map(|mut p| {
                    // WASM module paths are relative to the schema file
                    if let Some(J::String(w)) = p.options.get_mut("wasm") {
                        *w = base_dir.join(&*w).display().to_string();
                    }
                    p
                })
                .collect(),
            warnings,
            args: BTreeMap::new(),
            defs: BTreeMap::new(),
            extends: Vec::new(),
            wikidata: raw.wikidata.map(|w| match w {
                RawWikidata::Path(path) => WikidataDef {
                    path: base_dir.join(path),
                    optional: false,
                },
                RawWikidata::Full(f) => WikidataDef {
                    path: base_dir.join(f.path),
                    optional: f.optional,
                },
            }),
            other_files,
            segmenter_readings,
            segmenter_engine: raw
                .segmenter
                .as_ref()
                .map(|sg| sg.engine.clone().unwrap_or_else(|| "sudachi".into())),
            output,
            patches,
        })
    }

    /// Checks `patches:` and adds a source for each patch's `insert` files.
    fn parse_patches(
        raw: &[RawPatch],
        base_dir: &Path,
        sources: &mut BTreeMap<String, SourceDef>,
    ) -> Result<Vec<PatchDef>> {
        let mut out: Vec<PatchDef> = Vec::new();
        for p in raw {
            if out.iter().any(|q| q.name == p.name) {
                bail!("patch '{}' is defined twice", p.name);
            }
            let insert_source = match &p.insert {
                Some(paths) if !paths.as_slice().is_empty() => {
                    if sources.contains_key(&p.name) {
                        bail!(
                            "patch '{}': a source named '{}' already exists (the inserted files are read as a source named after the patch)",
                            p.name,
                            p.name
                        );
                    }
                    let mut paths = paths.as_slice().iter().map(|x| base_dir.join(x));
                    sources.insert(
                        p.name.clone(),
                        SourceDef {
                            kind: None,
                            path: paths.next().unwrap(),
                            optional: false,
                            url: None,
                            files: None,
                            options: BTreeMap::new(),
                            extra_paths: paths.collect(),
                        },
                    );
                    Some(p.name.clone())
                }
                _ => None,
            };
            out.push(PatchDef {
                name: p.name.clone(),
                mask: base_dir.join(&p.mask),
                targets: p.targets.clone(),
                mode: p.mode,
                layers: p.layers.clone(),
                insert_source,
            });
        }
        for p in &out {
            if p.targets.is_empty() {
                bail!("patch '{}': targets is empty", p.name);
            }
            for t in &p.targets {
                if Some(t) == p.insert_source.as_ref() {
                    bail!(
                        "patch '{}': cannot target its own inserted features",
                        p.name
                    );
                }
                if !sources.contains_key(t) {
                    bail!(
                        "patch '{}': unknown target source '{t}'{}",
                        p.name,
                        did_you_mean(t, sources.keys().map(String::as_str))
                    );
                }
            }
        }
        Ok(out)
    }

    /// Readings TSV (`name<TAB>reading[<TAB>count]`; lines starting with `#` and blank lines skipped)
    fn parse_readings(text: &str) -> Vec<(String, String, u32)> {
        text.lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| {
                let mut f = l.split('\t');
                let name = f.next()?.trim();
                let reading = f.next()?.trim();
                let n = f.next().and_then(|n| n.trim().parse().ok()).unwrap_or(1);
                (!name.is_empty() && !reading.is_empty())
                    .then(|| (name.to_string(), reading.to_string(), n))
            })
            .collect()
    }

    /// Opens the `segmenter:` dictionary (with `optional: true` and no dictionary, a non-segmenting
    /// tool)
    fn open_segmenter(
        sg: &RawSegmenter,
        base_dir: &Path,
        warnings: &mut Vec<String>,
    ) -> Result<expr::SegmenterRef> {
        let engine = sg.engine.as_deref().unwrap_or("sudachi");
        let resolve = |p: &Path| {
            if p.is_relative() {
                base_dir.join(p)
            } else {
                p.to_path_buf()
            }
        };
        let path = sg.dictionary.as_deref().map(resolve);
        let config = sg.config.as_deref().map(resolve);
        let style = match &sg.romanize {
            Some(r) => planetore_text::romaji::Style {
                long: r
                    .long_vowels
                    .as_deref()
                    .unwrap_or("macron")
                    .parse()
                    .map_err(|e: String| anyhow::anyhow!("romanize: {e}"))?,
                traditional: match r.spelling.as_deref().unwrap_or("modern") {
                    "modern" => false,
                    "traditional" => true,
                    o => bail!("romanize: spelling must be modern or traditional, not {o:?}"),
                },
            },
            None => Default::default(),
        };
        if matches!(engine, "sudachi" | "lindera") && path.is_none() {
            bail!("engine {engine} needs a dictionary");
        }
        if engine == "lindera" && config.is_some() {
            bail!("config is not used by engine lindera");
        }
        #[cfg(not(feature = "lindera"))]
        if engine == "lindera" {
            bail!(
                "engine lindera needs planetore built with the 'lindera' feature \
                 (cargo install --features lindera ...)"
            );
        }
        let download = match &sg.download {
            Some(name) => {
                let d = planetore_text::dictionaries::find(name).with_context(|| {
                    format!(
                        "download: unknown dictionary '{name}' (one of {})",
                        planetore_text::dictionaries::names().join(", ")
                    )
                })?;
                if d.engine != engine {
                    bail!(
                        "download: {name} is a dictionary for engine {}, not {engine}",
                        d.engine
                    );
                }
                Some(d)
            }
            None => None,
        };
        let missing = path.as_deref().is_some_and(|p| match engine {
            "sudachi" => !p.is_file(),
            "lindera" => !p.join("metadata.json").is_file(),
            _ => !p.exists(),
        });
        if missing && sg.optional && download.is_none() {
            warnings.push(format!(
                "segmenter: dictionary {} not found; labels are not segmented",
                path.unwrap_or_default().display()
            ));
            return Ok(expr::SegmenterRef::off());
        }
        let mut readings = Vec::new();
        for p in &sg.readings {
            let p = resolve(p);
            match std::fs::read_to_string(&p) {
                Ok(text) => readings.extend(Self::parse_readings(&text)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => warnings.push(format!(
                    "segmenter: readings {} not found; not used \
                     (make it with `planetore readings <schema>`)",
                    p.display()
                )),
                Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
            }
        }
        let min_chars = sg.min_chars;
        // Only check that the files exist now; opening happens on another thread and is awaited on
        // first use
        let open: Box<dyn FnOnce() -> Result<planetore_text::Segmenter> + Send> = match engine {
            "sudachi" => {
                let path = path.clone().unwrap_or_default();
                if missing && download.is_none() {
                    bail!(
                        "Sudachi dictionary not found: {} (add `download: sudachidict-core` \
                         to fetch it with build --download)",
                        path.display()
                    );
                }
                if let Some(c) = config.as_deref().filter(|c| !c.is_file()) {
                    bail!("Sudachi config not found: {}", c.display());
                }
                Box::new(move || {
                    planetore_text::Segmenter::sudachi(&path, config.as_deref(), &readings)
                })
            }
            #[cfg(feature = "lindera")]
            "lindera" => {
                let path = path.clone().unwrap_or_default();
                if missing && download.is_none() {
                    bail!(
                        "Lindera dictionary not found: {} (give the directory of an unpacked \
                         Lindera dictionary release, with metadata.json; or add \
                         `download: lindera-ipadic` etc. to fetch it with build --download)",
                        path.display()
                    );
                }
                Box::new(move || planetore_text::Segmenter::lindera(&path, &readings))
            }
            other => {
                return Ok(expr::SegmenterRef::for_plugin(expr::PluginEngine {
                    request: planetore_text::TokenizerRequest {
                        engine: other.to_string(),
                        dictionary: path,
                        config,
                        readings,
                    },
                    min_chars,
                    style,
                }));
            }
        };
        let open = move || {
            let mut s = open()?;
            s.style = style;
            if let Some(m) = min_chars {
                s.min_chars = m;
            }
            Ok(s)
        };
        if missing && let Some(dictionary) = download {
            let download = expr::DictDownload {
                dictionary,
                path: path.unwrap_or_default(),
                optional: sg.optional,
            };
            return Ok(expr::SegmenterRef::after_download(download, open));
        }
        Ok(expr::SegmenterRef::spawn(open))
    }

    /// The `segmenter:` dictionary to download before it can be opened (`download:` with the
    /// dictionary missing); start opening it with [`expr::SegmenterRef::start`] once it is there
    pub fn segmenter_download(&self) -> Option<expr::DictDownload> {
        self.joins.segmenter.as_ref()?.pending_download()
    }

    /// Engines built into this planetore
    pub fn builtin_segmenter_engines() -> &'static [&'static str] {
        if cfg!(feature = "lindera") {
            &["sudachi", "lindera"]
        } else {
            &["sudachi"]
        }
    }

    /// Asks the plugins for the `segmenter:` engine when it is not built in (the first plugin that
    /// provides it wins); its tokenizer opens on another thread. Returns whether a plugin was asked
    /// for it (nothing to do otherwise)
    pub fn open_plugin_segmenter(&self, plugins: &[Arc<dyn Plugin>]) -> Result<bool> {
        let Some(sg) = &self.joins.segmenter else {
            return Ok(false);
        };
        let Some(request) = sg.plugin_request() else {
            return Ok(false);
        };
        for p in plugins {
            if let Some(open) = p.tokenizer(&request) {
                log::info!(
                    "segmenter: engine '{}' from plugin '{}'",
                    request.engine,
                    p.name()
                );
                sg.provide(open);
                return Ok(true);
            }
        }
        bail!(
            "segmenter: unknown engine '{}' (built in: {}; no plugin provides it)",
            request.engine,
            Self::builtin_segmenter_engines().join(", ")
        )
    }

    /// Sources that emit features (excluding sources used only as tables; including sources read by
    /// plugins)
    pub fn feature_sources(&self) -> BTreeSet<&str> {
        self.rules
            .iter()
            .flat_map(|r| r.sources.iter().map(String::as_str))
            .chain(
                self.joins
                    .collects
                    .values()
                    .flat_map(|c| c.sources.iter().chain(c.keys_sources()))
                    .map(String::as_str),
            )
            .chain(
                self.plugins
                    .iter()
                    .flat_map(|p| p.sources.iter().map(String::as_str)),
            )
            .collect()
    }

    fn parse_rule(
        layer: LayerId,
        r: &RawRule,
        min_zoom: u8,
        max_zoom: u8,
        sources: &BTreeSet<String>,
        joins: &Joins,
    ) -> Result<Rule> {
        let srcs = match &r.source {
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        };
        for s in &srcs {
            if !sources.contains(s) {
                bail!(
                    "unknown source '{s}'{}",
                    did_you_mean(s, sources.iter().map(String::as_str))
                );
            }
        }
        let mut attributes = Vec::new();
        for (k, v) in &r.attributes {
            let (v, amin) = match v {
                J::Object(m) if m.contains_key("min_zoom") => {
                    let mut m = m.clone();
                    let z = m.remove("min_zoom").unwrap();
                    let z = Expr::parse_with(&z, joins)
                        .with_context(|| format!("attribute '{k}': min_zoom"))?;
                    // If only the value of {value: ..., min_zoom: ...} is left, unwrap it
                    let v = match m.len() {
                        1 if m.contains_key("value") => m.remove("value").unwrap(),
                        _ => J::Object(m),
                    };
                    (v, z)
                }
                _ => (v.clone(), Expr::Const(Value::Int(0))),
            };
            attributes.push(AttrRule {
                key: k.clone(),
                value: Expr::parse_with(&v, joins).with_context(|| format!("attribute '{k}'"))?,
                min_zoom: amin,
            });
        }
        let (geometry, point_from) = parse_geometry(&r.geometry)?;
        Rule {
            layer,
            sources: srcs,
            geometry,
            label_point: point_from.is_some(),
            point_from,
            include: r
                .include_when
                .as_ref()
                .map(|f| Filter::parse_with(f, joins))
                .transpose()
                .context("include_when")?,
            exclude: r
                .exclude_when
                .as_ref()
                .map(|f| Filter::parse_with(f, joins))
                .transpose()
                .context("exclude_when")?,
            min_zoom: match &r.min_zoom {
                Some(v) => Expr::parse_with(v, joins).context("min_zoom")?,
                None => Expr::Const(planetore_core::Value::Int(min_zoom as i64)),
            },
            max_zoom: match &r.max_zoom {
                Some(J::Number(n)) => {
                    (n.as_u64().context("max_zoom must be a zoom")?.min(255) as u8).min(max_zoom)
                }
                _ => max_zoom,
            },
            max_zoom_expr: match &r.max_zoom {
                Some(v @ (J::Object(_) | J::String(_))) => {
                    Some(Expr::parse_with(v, joins).context("max_zoom")?)
                }
                Some(J::Number(_)) | None => None,
                Some(v) => bail!("max_zoom must be a zoom or a value, got {v}"),
            },
            sort_key: r
                .sort_key
                .as_ref()
                .map(|v| Expr::parse_with(v, joins))
                .transpose()
                .context("sort_key")?,
            id: r
                .id
                .as_ref()
                .map(|v| Expr::parse_with(v, joins))
                .transpose()
                .context("id")?,
            drop_rate: None,
            buffer: zoom_value(&r.buffer, 4.0)
                .and_then(non_negative)
                .context("buffer")?,
            num_points_attr: r.num_points_attr.clone(),
            min_pixel_size: ZoomExpr::parse(&r.min_pixel_size, 1.0, joins)
                .context("min_pixel_size")?,
            keep_small: r.keep_small,
            shared_borders: false,
            shared_nodes: false,
            visvalingam: false,
            outward_only: r.simplify_outward_only,
            bbox: match r.bbox {
                None => None,
                Some([w, s, e, n]) if w < e && s < n => {
                    let a = planetore_core::geom::lonlat_to_world(w, n);
                    let b = planetore_core::geom::lonlat_to_world(e, s);
                    Some([a[0], a[1], b[0], b[1]])
                }
                Some(b) => bail!("bbox: write [west, south, east, north], got {b:?}"),
            },
            clip: planetore_core::geom::ClipMode::Clip,
            tolerance: ZoomExpr::parse(&r.simplify_tolerance, 0.1, joins)
                .context("simplify_tolerance")?,
            tolerance_at_max_zoom: match r.simplify_at_max_zoom {
                Some(t) if t < 0.0 || t.is_nan() => {
                    bail!("simplify_at_max_zoom: must not be negative")
                }
                t => t,
            },
            names: match &r.names {
                None => None,
                Some(v) => Some(parse_names(v, joins).context("names")?),
            },
            geometry_from: match &r.geometry_from {
                None => None,
                Some(v) => Some(parse_geometry_from(v, joins).context("geometry_from")?),
            },
            attributes,
            all_attributes: match &r.all_attributes {
                RawAllAttributes::Bool(false) => None,
                RawAllAttributes::Bool(true) => Some(AllAttributes::default()),
                RawAllAttributes::Filter(f) => Some(AllAttributes {
                    include: f.include.clone(),
                    exclude: f.exclude.clone(),
                    types: f
                        .types
                        .iter()
                        .map(|(k, t)| {
                            Ok((
                                k.clone(),
                                AttrType::parse(t)
                                    .with_context(|| format!("all_attributes.types.{k}"))?,
                            ))
                        })
                        .collect::<Result<_>>()?,
                }),
            },
            defer: match &r.defer {
                None | Some(J::Bool(false)) => None,
                Some(J::Bool(true)) => Some(Filter::All(Vec::new())),
                Some(v) => Some(Filter::parse_with(v, joins).context("defer")?),
            },
            filters_use_collect: false,
            for_each_relation: r.for_each_relation.clone(),
            segment: None,
            romanize: None,
        }
        .checked_collects()
    }

    /// Builds the plugin that featurizes with the schema
    pub fn plugin(&self) -> SchemaPlugin {
        let mut p = SchemaPlugin::new(self.rules.clone())
            .with_postprocess(self.postprocess.clone())
            .with_relations(self.relations.clone())
            .with_collects(self.joins.collects.values().cloned().collect());
        // Only layers emitted by schema rules (plugin layers are left alone)
        p.layer_names = self
            .rules
            .iter()
            .map(|r| r.layer)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|id| self.layers.get(id).name.clone())
            .collect();
        p.layer_by_id = self.layers.iter().map(|l| l.name.clone()).collect();
        p
    }
}

/// `names: openmaptiles` or `{languages: [en, ja], min_zoom: 0}`
fn parse_names(v: &J, joins: &Joins) -> Result<NamesRule> {
    let default_langs = || {
        planetore_core::names::OMT_LANGUAGES
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    };
    match v {
        J::String(s) if s == "openmaptiles" => Ok(NamesRule {
            languages: default_langs(),
            min_zoom: 0,
            name: None,
            from_relation: None,
            transliterate: false,
        }),
        J::Object(m) => {
            let mut out = NamesRule {
                languages: default_langs(),
                min_zoom: 0,
                name: None,
                from_relation: None,
                transliterate: false,
            };
            for (k, x) in m {
                match k.as_str() {
                    "languages" => {
                        out.languages = x
                            .as_array()
                            .context("languages must be a list")?
                            .iter()
                            .map(|l| {
                                l.as_str()
                                    .map(str::to_string)
                                    .context("a language must be a string")
                            })
                            .collect::<Result<_>>()?
                    }
                    "min_zoom" => {
                        out.min_zoom = x
                            .as_u64()
                            .filter(|z| *z <= 255)
                            .context("min_zoom must be a zoom")?
                            as u8
                    }
                    "name" => out.name = Some(Expr::parse_with(x, joins).context("name")?),
                    "from_relation" => {
                        out.from_relation = Some(
                            x.as_str()
                                .context("from_relation must be the name of a relation")?
                                .to_string(),
                        )
                    }
                    "transliterate" => {
                        out.transliterate =
                            x.as_bool().context("transliterate must be true or false")?
                    }
                    "preset" if x.as_str() == Some("openmaptiles") => {}
                    "preset" => bail!("names.preset must be openmaptiles"),
                    other => {
                        bail!(
                            "unknown key '{other}' in names (preset / languages / min_zoom / name / from_relation / transliterate)"
                        )
                    }
                }
            }
            Ok(out)
        }
        _ => bail!("names must be 'openmaptiles' or {{languages: [...], min_zoom: z}}"),
    }
}

/// Index from tags to rules (per source)
#[derive(Debug, Default)]
pub struct TagIndex {
    /// Rules whose required tags could not be extracted (always tried)
    always: Vec<usize>,
    by_key: planetore_core::fasthash::HashMap<String, KeyIndex>,
}

#[derive(Debug, Default)]
struct KeyIndex {
    /// Candidates if the key is present
    any: Vec<usize>,
    /// Candidates by key and value
    by_value: planetore_core::fasthash::HashMap<String, Vec<usize>>,
}

impl TagIndex {
    fn add(&mut self, idx: usize, rule: &Rule) {
        let Some(hints) = rule.include.as_ref().and_then(|f| f.index_hint()) else {
            self.always.push(idx);
            return;
        };
        for (k, values) in hints {
            let ki = self.by_key.entry(k.to_string()).or_default();
            match values {
                None => ki.any.push(idx),
                Some(values) => {
                    for v in values {
                        ki.by_value.entry(v.clone()).or_default().push(idx);
                    }
                }
            }
        }
    }

    /// Collects candidate rules for the tags (ascending, deduplicated)
    pub fn candidates(&self, tags: &[(&str, &str)], out: &mut Vec<usize>) {
        out.clear();
        out.extend_from_slice(&self.always);
        for (k, v) in tags {
            if let Some(ki) = self.by_key.get(*k) {
                out.extend_from_slice(&ki.any);
                if let Some(r) = ki.by_value.get(*v) {
                    out.extend_from_slice(r);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
    }
}

/// Plugin that featurizes with the schema rules
pub struct SchemaPlugin {
    rules: Vec<Rule>,
    index: planetore_core::fasthash::HashMap<String, TagIndex>,
    postprocess: BTreeMap<String, LayerPostprocess>,
    relations: Option<Arc<RelationStore>>,
    /// Layers of this schema (`_` temporary attributes are removed after post-processing)
    layer_names: BTreeSet<String>,
    /// Layer index -> name (for `--explain` output)
    layer_by_id: Vec<String>,
    /// Tables aggregated while reading
    collects: Vec<Arc<collect::CollectTable>>,
    /// Sources read by collect tables (including keys_from)
    collect_sources: BTreeSet<String>,
    /// Features evaluated after reading finishes (`defer`)
    deferred: std::sync::Mutex<Vec<Deferred>>,
}

/// Input feature kept for evaluation after reading finishes
struct Deferred {
    rule: usize,
    source: String,
    source_layer: Option<String>,
    kind: planetore_core::ElementKind,
    id: i64,
    tags: Vec<(String, String)>,
    text_tags: Vec<bool>,
    geometry: OwnedGeometry,
}

/// Prebuilt geometry
struct OwnedGeometry {
    point: Option<planetore_core::geom::Geometry>,
    line: Option<planetore_core::geom::Geometry>,
    polygon: Option<planetore_core::geom::Geometry>,
}

impl planetore_core::GeometrySource for OwnedGeometry {
    fn can_be_point(&self) -> bool {
        self.point.is_some()
    }
    fn can_be_line(&self) -> bool {
        self.line.is_some()
    }
    fn can_be_polygon(&self) -> bool {
        self.polygon.is_some()
    }
    fn point(&self) -> Option<planetore_core::geom::Geometry> {
        self.point.clone()
    }
    fn line(&self) -> Option<planetore_core::geom::Geometry> {
        self.line.clone()
    }
    fn polygon(&self) -> Option<planetore_core::geom::Geometry> {
        self.polygon.clone()
    }
}

impl Deferred {
    fn new(rule: usize, f: &SourceFeature<'_>) -> Self {
        let g = |t: GeometryType| {
            if f.can_be(t) { f.geometry_as(t) } else { None }
        };
        Self {
            rule,
            source: f.source.to_string(),
            source_layer: f.source_layer.map(str::to_string),
            kind: f.kind,
            id: f.id,
            tags: f
                .tags
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            text_tags: f.text_tags.to_vec(),
            geometry: OwnedGeometry {
                point: g(GeometryType::Point),
                line: g(GeometryType::Line),
                polygon: g(GeometryType::Polygon),
            },
        }
    }
}

impl SchemaPlugin {
    pub fn new(mut rules: Vec<Rule>) -> Self {
        let mut memos = calc::Memos::default();
        for r in &mut rules {
            r.visit_calcs_mut(&mut |c| memos.count(c));
        }
        for r in &mut rules {
            r.visit_calcs_mut(&mut |c| memos.apply(c));
        }
        let mut index: planetore_core::fasthash::HashMap<String, TagIndex> = Default::default();
        for (i, r) in rules.iter().enumerate() {
            for s in &r.sources {
                index.entry(s.clone()).or_default().add(i, r);
            }
        }
        Self {
            rules,
            index,
            postprocess: BTreeMap::new(),
            relations: None,
            layer_names: BTreeSet::new(),
            layer_by_id: Vec::new(),
            collects: Vec::new(),
            collect_sources: BTreeSet::new(),
            deferred: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Tables aggregated while reading
    pub fn with_collects(mut self, collects: Vec<Arc<collect::CollectTable>>) -> Self {
        self.collect_sources = collects
            .iter()
            .flat_map(|c| c.sources.iter().chain(c.keys_sources()).cloned())
            .collect();
        self.collects = collects;
        self
    }

    /// Whether the rule can make its geometry from the input feature
    fn can(r: &Rule, f: &SourceFeature<'_>) -> bool {
        if r.label_point || r.geometry_from.is_some() {
            f.can_be(GeometryType::Point)
                || f.can_be(GeometryType::Line)
                || f.can_be(GeometryType::Polygon)
        } else {
            f.can_be(r.geometry)
        }
    }

    /// Featurizes with one rule
    fn featurize(
        &self,
        r: &Rule,
        ctx: &Ctx<'_, '_>,
        f: &SourceFeature<'_>,
        out: &mut Vec<Feature>,
    ) {
        let Some(name) = &r.for_each_relation else {
            return self.featurize_one(r, ctx, f, out);
        };
        let Some(store) = ctx.relations() else {
            return;
        };
        let Some(def) = store.def_index(name) else {
            return;
        };
        for m in ctx.memberships().iter().filter(|m| m.def == def) {
            let sub = Ctx::new(f)
                .with_relations(Some(store))
                .with_memberships(vec![*m]);
            self.featurize_one(r, &sub, f, out);
        }
    }

    fn featurize_one(
        &self,
        r: &Rule,
        ctx: &Ctx<'_, '_>,
        f: &SourceFeature<'_>,
        out: &mut Vec<Feature>,
    ) {
        ctx.set_geometry_type((!r.label_point).then_some(r.geometry));
        if !r.matches(ctx) {
            return;
        }
        let Some(min_zoom) = r.min_zoom.eval_int(ctx) else {
            return;
        };
        let min_zoom = min_zoom.clamp(0, 255) as u8;
        let max_zoom = match &r.max_zoom_expr {
            Some(e) => match e.eval_int(ctx) {
                Some(z) => (z.clamp(0, 255) as u8).min(r.max_zoom),
                None => return,
            },
            None => r.max_zoom,
        };
        if min_zoom > max_zoom {
            return;
        }
        let geometry = if let Some(gf) = &r.geometry_from {
            let joined = gf
                .on
                .eval(ctx)
                .and_then(|k| gf.table.geometry(&expr::key_string(k)))
                .filter(|g| r.label_point || g.geometry_type() == r.geometry);
            match joined {
                Some(g) => Some(g),
                None if gf.else_label_point => ctx.label_point(),
                None => None,
            }
        } else if let Some(pf) = r.point_from {
            match pf {
                PointFrom::LabelPoint => ctx.label_point(),
                PointFrom::Centroid => ctx.centroid(false),
                PointFrom::CentroidIfConvex => ctx.centroid(true),
                // Precision of 1 pixel (1/256 of a tile) at the rule's max zoom
                PointFrom::Innermost => {
                    ctx.innermost_point(1.0 / (256.0 * (1u64 << r.max_zoom) as f64))
                }
            }
        } else {
            ctx.geometry(r.geometry)
        };
        let Some(geometry) = geometry.cloned() else {
            return;
        };
        let geometry = match r.bbox {
            Some(b) => match planetore_core::geom::clip_to_box(&geometry, b) {
                Some(g) => g,
                None => return,
            },
            None => geometry,
        };
        let id =
            r.id.as_ref()
                .and_then(|e| e.eval_int(ctx))
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or_else(|| f.feature_id());
        // Thin points (and lines / polygons if requested) at low zooms by raising min zoom; lines and
        // polygons are positioned at their bbox center
        let at = |d: &DropRateDef| {
            use planetore_core::geom::Geometry as G;
            match &geometry {
                G::Point(ps) => ps.first().copied(),
                G::Line(_) if d.lines => geometry
                    .bbox()
                    .map(|b| [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]),
                G::Polygon(_) if d.polygons => geometry
                    .bbox()
                    .map(|b| [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]),
                _ => None,
            }
        };
        // retain_multiplier: zoom from which points kept at 1x are marked
        let mut first_from: Option<u8> = None;
        let min_zoom = match r.drop_rate.as_ref().and_then(|d| Some((d, at(d)?))) {
            Some((d, p)) => {
                let z = min_zoom.max(planetore_core::thin::drop_rate_min_zoom_with(
                    p,
                    id,
                    d.rate,
                    d.base_zoom,
                    d.retain_multiplier,
                ));
                if z > max_zoom {
                    return;
                }
                if d.retain_multiplier > 1.0 {
                    first_from = Some(min_zoom.max(planetore_core::thin::drop_rate_min_zoom(
                        p,
                        id,
                        d.rate,
                        d.base_zoom,
                    )));
                }
                z
            }
            None => min_zoom,
        };
        let mut feature = Feature::new(r.layer, id, geometry);
        feature.min_zoom = min_zoom;
        feature.max_zoom = max_zoom;
        feature.sort_key = r
            .sort_key
            .as_ref()
            .and_then(|e| e.eval_int(ctx))
            .map(|v| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
            .unwrap_or(0);
        feature.buffer_px = r.buffer.at(max_zoom);
        feature.num_points_attr = r.num_points_attr.clone();
        let min_pixel_size = r.min_pixel_size.eval(ctx);
        feature.min_pixel_size = min_pixel_size.default;
        feature.min_pixel_size_thresholds = min_pixel_size.up_to;
        feature.keep_small = r.keep_small;
        feature.shared_borders = r.shared_borders;
        feature.shared_nodes = r.shared_nodes;
        feature.visvalingam = r.visvalingam;
        feature.clip = r.clip;
        let tolerance = r.tolerance.eval(ctx);
        feature.tolerance_px = tolerance.default;
        feature.tolerance_px_at_max_zoom = r
            .tolerance_at_max_zoom
            .unwrap_or_else(|| tolerance.default.min(0.0625));
        feature.tolerance_thresholds = tolerance.up_to;
        feature.outward_only = r.outward_only;
        if let Some(n) = &r.names {
            let base = n.name.as_ref().map(|e| match e.eval(ctx) {
                Some(Value::String(s)) => s,
                Some(v) => expr::key_string(v),
                None => String::new(),
            });
            let rel_tags: Option<Vec<(String, String)>> = n.from_relation.as_ref().map(|name| {
                ctx.relations()
                    .and_then(|store| {
                        let def = store.def_index(name)?;
                        let m = ctx.memberships().iter().find(|m| m.def == def)?;
                        store.name_tags(*m)
                    })
                    .unwrap_or_default()
            });
            let rel_refs: Vec<(&str, &str)> = rel_tags
                .iter()
                .flatten()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let tags = if rel_tags.is_some() {
                &rel_refs[..]
            } else {
                f.tags
            };
            let get = |k: &str| {
                match (&base, k) {
                    (Some(b), "name") => Some(b.as_str()),
                    _ => tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v),
                }
                .filter(|v| !v.is_empty())
            };
            let romanized = || {
                let rz = r.romanize.as_ref()?;
                let name = rz.from.iter().find_map(|k| get(k))?;
                let reading = rz.reading_tags.iter().find_map(|k| get(k));
                rz.segmenter.romanize(name, reading)
            };
            for (k, v) in planetore_core::names::names_from_opts(
                get,
                tags,
                &n.languages,
                romanized,
                n.transliterate,
            ) {
                feature.attrs.push(Attr {
                    key: k,
                    value: v,
                    min_zoom: n.min_zoom,
                });
            }
        }
        if let Some(all) = &r.all_attributes {
            for (i, (k, v)) in f.tags.iter().enumerate() {
                // Names written in `attributes` are left to that definition (not output if it yields no value)
                if !v.is_empty()
                    && all.keeps(k)
                    && !feature.attrs.iter().any(|a| a.key == *k)
                    && !r.attributes.iter().any(|a| a.key == *k)
                {
                    // Typed attributes are converted (not output if conversion fails). String columns of typed formats
                    // stay strings even if they look numeric, so the type does not vary per feature
                    let value = if let Some(t) = all.type_of(k) {
                        match t.convert(v) {
                            Some(v) => v,
                            None => continue,
                        }
                    } else if f.text_tags.get(i) == Some(&true) {
                        Value::String(v.to_string())
                    } else {
                        infer_value(v)
                    };
                    feature.attrs.push(Attr {
                        key: k.to_string(),
                        value,
                        min_zoom: 0,
                    });
                }
            }
        }
        for a in &r.attributes {
            let Some(v) = a.value.eval(ctx) else {
                continue;
            };
            if matches!(&v, Value::String(s) if s.is_empty()) {
                continue;
            }
            let Some(z) = a.min_zoom.eval_int(ctx) else {
                continue;
            };
            // For attributes with the same name (e.g. overlapping names), the later one wins
            feature.attrs.retain(|x| x.key != a.key);
            feature.attrs.push(Attr {
                key: a.key.clone(),
                value: v,
                min_zoom: z.clamp(0, 255) as u8,
            });
        }
        if let Some(z) = first_from.filter(|z| *z <= max_zoom) {
            feature.attrs.retain(|x| x.key != RETAIN_FIRST_ATTR);
            feature.attrs.push(Attr {
                key: RETAIN_FIRST_ATTR.to_string(),
                value: Value::Bool(true),
                min_zoom: z,
            });
        }
        if let Some((s, keys)) = &r.segment {
            for a in &mut feature.attrs {
                if let Value::String(t) = &a.value
                    && keys.contains(&a.key)
                    && let std::borrow::Cow::Owned(t) = s.segment(t)
                {
                    a.value = Value::String(t);
                }
            }
        }
        if r.buffer.up_to.is_empty() {
            out.push(feature);
        } else {
            // When the buffer varies by zoom, split into zoom ranges with the same buffer
            let mut start = feature.min_zoom;
            for z in feature.min_zoom..=feature.max_zoom {
                let b = r.buffer.at(z);
                if z == feature.max_zoom || r.buffer.at(z + 1) != b {
                    let mut part = feature.clone();
                    part.min_zoom = start;
                    part.max_zoom = z;
                    part.buffer_px = b.max(0.0);
                    out.push(part);
                    start = z + 1;
                }
            }
        }
    }

    /// Relation values (collected in pass 1)
    pub fn with_relations(mut self, relations: Arc<RelationStore>) -> Self {
        self.relations = (!relations.is_empty()).then_some(relations);
        self
    }

    /// Adds layer post-processing (line / polygon merging)
    pub fn with_postprocess(mut self, postprocess: BTreeMap<String, LayerPostprocess>) -> Self {
        self.postprocess = postprocess;
        self
    }
}

thread_local! {
    static CANDIDATES: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Plugin for SchemaPlugin {
    /// Tile x / y is only used by label grids (points only), so filled tiles are unaffected
    fn fill_tiles_ignore_position(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "schema"
    }

    /// Smallest min zoom among rules reading the source (rules with expression zooms count as 0)
    fn source_min_zoom(&self, source: &str) -> Option<u8> {
        self.rules
            .iter()
            .filter(|r| r.sources.iter().any(|s| s == source))
            .map(|r| {
                r.min_zoom
                    .constants()
                    .and_then(|vs| {
                        vs.iter()
                            .map(|v| match v {
                                Value::Int(i) => Some((*i).clamp(0, 255) as u8),
                                _ => None,
                            })
                            .collect::<Option<Vec<u8>>>()
                    })
                    .and_then(|zs| zs.into_iter().min())
                    .unwrap_or(0)
            })
            .min()
    }

    fn wants_relations(&self) -> bool {
        self.relations.is_some()
    }

    fn preprocess_relation(&self, relation: &RelationInfo<'_>) {
        if let Some(r) = &self.relations {
            r.add(relation);
        }
    }

    fn process_feature(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let index = self.index.get(f.source);
        let collecting = self.collect_sources.contains(f.source);
        if index.is_none() && !collecting {
            return;
        }
        // Geometry is shared by multiple rules for the same input (the context owns what it builds)
        let ctx = Ctx::new(f).with_relations(self.relations.as_deref());
        if collecting {
            for c in &self.collects {
                c.register(&ctx);
                c.contribute(&ctx);
            }
        }
        let Some(index) = index else {
            return;
        };
        CANDIDATES.with_borrow_mut(|cands| {
            index.candidates(f.tags, cands);
            for &i in cands.iter() {
                let r = &self.rules[i];
                if !Self::can(r, f) {
                    continue;
                }
                if let Some(d) = &r.defer {
                    ctx.set_geometry_type((!r.label_point).then_some(r.geometry));
                    if d.matches(&ctx) {
                        // Evaluate after reading finishes (if the condition does not use collect tables, non-matching
                        // features are not kept)
                        if r.filters_use_collect || r.matches(&ctx) {
                            self.deferred.lock().unwrap().push(Deferred::new(i, f));
                        }
                        continue;
                    }
                }
                self.featurize(r, &ctx, f, out);
            }
        });
    }

    fn explain(&self, f: &SourceFeature<'_>) -> Vec<String> {
        let Some(index) = self.index.get(f.source) else {
            return Vec::new();
        };
        let ctx = Ctx::new(f).with_relations(self.relations.as_deref());
        let mut cands = Vec::new();
        index.candidates(f.tags, &mut cands);
        let mut out = Vec::new();
        let mut not_included = 0;
        for &i in &cands {
            let r = &self.rules[i];
            ctx.set_geometry_type((!r.label_point).then_some(r.geometry));
            // Rules whose include_when does not match are unrelated to this feature; only count them
            if r.include.as_ref().is_some_and(|w| !w.matches(&ctx)) {
                not_included += 1;
                continue;
            }
            let layer = self
                .layer_by_id
                .get(r.layer as usize)
                .map_or("?", String::as_str);
            // Position of the rule within the layer (from 1)
            let nth = self.rules[..=i]
                .iter()
                .filter(|x| x.layer == r.layer)
                .count();
            let geometry = if r.label_point {
                "point (label point)".to_string()
            } else {
                format!("{:?}", r.geometry).to_lowercase()
            };
            let why = if !Self::can(r, f) {
                format!("include_when matches, but the feature cannot be a {geometry}")
            } else if r.defer.as_ref().is_some_and(|d| d.matches(&ctx)) {
                "deferred: decided after all sources are read".into()
            } else if r.exclude.as_ref().is_some_and(|w| w.matches(&ctx)) {
                "exclude_when is true".into()
            } else if let Some(name) = &r.for_each_relation {
                format!("matched (once for each relation '{name}')")
            } else {
                match (
                    r.min_zoom.eval_int(&ctx),
                    r.max_zoom_expr.as_ref().map(|e| e.eval_int(&ctx)),
                ) {
                    (None, _) => "min_zoom has no value".into(),
                    (_, Some(None)) => "max_zoom has no value".into(),
                    (Some(lo), hi) => {
                        let hi = hi
                            .flatten()
                            .map_or(r.max_zoom as i64, |h| h.min(r.max_zoom as i64));
                        if lo > hi {
                            format!("min_zoom {lo} > max_zoom {hi}")
                        } else if r.geometry_from.is_some() {
                            format!("matched z{lo}-{hi} (geometry from a join)")
                        } else {
                            format!("matched z{lo}-{hi}")
                        }
                    }
                }
            };
            out.push(format!("{layer} rule {nth} ({geometry}): {why}"));
        }
        if not_included > 0 {
            out.push(format!("{not_included} other rules: include_when is false"));
        } else if cands.is_empty() {
            out.push("no rule looks at its tags".into());
        }
        out
    }

    fn finish_all(&self, out: &mut Vec<planetore_core::FinishedFeature>) {
        for c in &self.collects {
            c.freeze();
            log::info!("collect '{}': {} keys", c.name, c.len());
        }
        let mut deferred = std::mem::take(&mut *self.deferred.lock().unwrap());
        if deferred.is_empty() {
            return;
        }
        // Use the same order regardless of read order (which depends on threads)
        deferred.sort_by(|a, b| {
            (a.rule, &a.source, a.kind as u8, a.id).cmp(&(b.rule, &b.source, b.kind as u8, b.id))
        });
        let mut features = Vec::new();
        for d in &deferred {
            let tags: Vec<(&str, &str)> = d
                .tags
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let sf = SourceFeature {
                text_tags: &d.text_tags,
                source: &d.source,
                source_layer: d.source_layer.as_deref(),
                kind: d.kind,
                id: d.id,
                tags: &tags,
                geometry: &d.geometry,
            };
            let ctx = Ctx::new(&sf).with_relations(self.relations.as_deref());
            self.featurize(&self.rules[d.rule], &ctx, &sf, &mut features);
            out.extend(
                features
                    .drain(..)
                    .map(|feature| planetore_core::FinishedFeature {
                        source: d.source.clone(),
                        feature,
                    }),
            );
        }
        log::info!(
            "schema: {} deferred source features into {} features",
            deferred.len(),
            out.len()
        );
    }

    fn postprocess_layer(
        &self,
        tile: TileCoord,
        layer: &LayerInfo,
        features: &mut Vec<TileFeature>,
    ) {
        if !self.layer_names.contains(&layer.name) {
            return;
        }
        let z = tile.z;
        let post = self.postprocess.get(&layer.name);
        if let Some(post) = post {
            if !post.zoom_element.is_empty() {
                apply_zoom_element(features, z, &post.zoom_element);
            }
            for t in post.tile_attributes.iter().filter(|t| t.before_merge) {
                apply_tile_attributes(features, z, t);
            }
            for (lo, hi, keep) in &post.filters {
                if (*lo..=*hi).contains(&z) {
                    features.retain(|f| keep.test(z, f));
                }
            }
            if let Some((lo, hi, d)) = &post.dedupe
                && (*lo..=*hi).contains(&z)
            {
                dedupe(features, &d.by, d.prefer.as_deref());
            }
            for m in &post.limits {
                if (m.min_zoom..=m.max_zoom).contains(&z) {
                    planetore_core::limit::limit_features(
                        tile,
                        features,
                        |f| m.applies.as_ref().is_none_or(|c| c.test(z, f)),
                        m.kind,
                        &m.by,
                        m.highest,
                    );
                }
            }
            if let Some((g, hi)) = post.gamma
                && z <= hi
            {
                planetore_core::cluster::gamma_thin(features, g);
            }
            if let Some((lo, hi, c)) = &post.cluster
                && (*lo..=*hi).contains(&z)
            {
                planetore_core::cluster::cluster_points(tile, c, features);
            }
            if let Some((lo, hi, attr, radius)) = &post.point_density
                && (*lo..=*hi).contains(&z)
            {
                planetore_core::cluster::point_density(tile, *radius, attr, features);
            }
            if let Some(g) = &post.label_grid {
                let flag = |f: &TileFeature, key: &Option<String>| match key {
                    None => true,
                    Some(k) => attr_truthy(f, k),
                };
                let groups = if z <= g.max_zoom {
                    planetore_core::label::apply_label_grid_by(
                        tile,
                        g.size_px,
                        g.limit.at(z).max(0.0) as usize,
                        features,
                        |f| flag(f, &g.only_if),
                        |f| flag(f, &g.limit_only_if),
                    )
                } else {
                    vec![None; features.len()]
                };
                if let Some(key) = &g.rank {
                    planetore_core::label::rank_in_label_grid_where(
                        features,
                        &groups,
                        key,
                        g.rank_start,
                        |f| {
                            !g.rank_points_only
                                || (matches!(f.geometry, TileGeometry::Point(_))
                                    && flag(f, &g.only_if))
                        },
                    );
                }
                if let Some(px) = g.keep_within {
                    features.retain(|f| match &f.geometry {
                        TileGeometry::Point(ps) => ps
                            .iter()
                            .all(|p| planetore_core::label::inside_tile_buffer(*p, px)),
                        _ => true,
                    });
                }
            }
            if let Some((lo, hi, m)) = &post.merge_lines
                && (*lo..=*hi).contains(&z)
                && features.len() >= m.min_features
            {
                apart_then(features, z, m.unless.as_ref(), |features| {
                    set_group(features, z, &m.group_by);
                    drop_attrs(features, &m.ignore_attrs);
                    if m.ignore_sort_key {
                        features.iter_mut().for_each(|f| f.sort_key = 0);
                    }
                    if let Some(c) = &m.directed {
                        let flags = planetore_core::merge::join_directed_features(features, |f| {
                            c.test(z, f)
                        });
                        // Put each directed line in its own group (the `_directed` attribute is removed before output)
                        for (n, (f, _)) in features
                            .iter_mut()
                            .zip(flags)
                            .filter(|(_, d)| *d)
                            .enumerate()
                        {
                            f.attrs
                                .push(("_directed".to_string(), Value::Int(n as i64 + 1)));
                        }
                    }
                    aggregate_then(features, &m.aggregate, |features| {
                        if m.drop_all_short && m.join == LineJoin::Loop {
                            planetore_core::merge::merge_lines_loop(
                                features,
                                |attrs| m.min_length.eval(z, attrs),
                                m.tolerance.at(z),
                                m.trim_buffer.unwrap_or(f64::INFINITY),
                            );
                        } else if m.join == LineJoin::Simple {
                            planetore_core::merge::merge_lines_drop_short(
                                features,
                                |attrs| m.min_length.eval(z, attrs),
                                m.tolerance.at(z),
                                m.trim_buffer.unwrap_or(f64::INFINITY),
                            );
                        } else if m.drop_all_short {
                            planetore_core::merge::merge_label_lines(
                                features,
                                |attrs| m.min_length.eval(z, attrs),
                                m.tolerance.at(z),
                                m.trim_buffer.unwrap_or(f64::INFINITY),
                                m.snap.at(z).round() as i32,
                            );
                        } else {
                            merge_lines(
                                features,
                                &LineMerge {
                                    // Expressions are only allowed with drop_short: all (checked when loading)
                                    min_length: m.min_length.constant_at(z).unwrap_or(0.0),
                                    tolerance: m.tolerance.at(z),
                                },
                            );
                        }
                    });
                });
            }
            if let Some((lo, hi, m)) = &post.merge_polygons
                && (*lo..=*hi).contains(&z)
                && features.len() >= m.min_features
            {
                apart_then(features, z, m.unless.as_ref(), |features| {
                    set_group(features, z, &m.group_by);
                    drop_attrs(features, &m.ignore_attrs);
                    if m.ignore_sort_key {
                        features.iter_mut().for_each(|f| f.sort_key = 0);
                    }
                    let (min_area, min_hole_area, nearby) =
                        (m.min_area.at(z), m.min_hole_area.at(z), m.nearby.at(z));
                    aggregate_then(features, &m.aggregate, |features| {
                        if nearby > 0.0 {
                            merge_nearby_polygons(features, min_area, min_hole_area, nearby);
                        } else {
                            merge_polygons(
                                features,
                                &PolygonMerge {
                                    min_area,
                                    min_hole_area,
                                },
                            );
                        }
                        let tol = m.tolerance.at(z);
                        if tol > 0.0 {
                            planetore_core::merge::simplify_shared_borders(features, tol, false);
                        }
                    });
                });
            }
            if let Some(s) = &post.shared_borders {
                planetore_core::merge::simplify_shared_borders(
                    features,
                    s.tolerance_at(z),
                    s.visvalingam,
                );
            }
            if let Some(s) = &post.shared_nodes {
                planetore_core::merge::simplify_shared_nodes(
                    features,
                    s.tolerance_at(z),
                    s.visvalingam,
                );
            }
        }
        let multi = post
            .and_then(|p| p.merge_multi.as_ref())
            .filter(|(lo, hi, _, _)| (*lo..=*hi).contains(&z));
        if let Some((_, _, unless, agg)) = multi {
            apart_then(features, z, unless.as_ref(), |features| {
                strip_temp_attrs(features);
                aggregate_then(features, agg, |features| {
                    for t in [
                        GeometryType::Point,
                        GeometryType::Line,
                        GeometryType::Polygon,
                    ] {
                        planetore_core::merge::merge_multi(features, t);
                    }
                });
            });
        }
        if let Some(post) = post {
            for (lo, hi, keep) in &post.filters_after_merge {
                if (*lo..=*hi).contains(&z) {
                    features.retain(|f| keep.test(z, f));
                }
            }
            for t in post.tile_attributes.iter().filter(|t| !t.before_merge) {
                apply_tile_attributes(features, z, t);
            }
            if let Some(keep) = &post.output_attributes {
                for f in features.iter_mut() {
                    f.attrs
                        .retain(|(k, _)| keep.iter().any(|p| wildcard(p.as_bytes(), k.as_bytes())));
                }
            }
        }
        if let Some(Some(c)) = post.map(|p| &p.remove_filled) {
            // Conditions are checked before `_` attributes are removed
            features.retain(|f| {
                !(planetore_core::limit::is_filled(&f.geometry)
                    && c.as_ref().is_none_or(|c| c.test(z, f)))
            });
        }
        strip_temp_attrs(features);
        if let Some(post) = post {
            planetore_core::order::order_features(features, &post.order_by);
            if let Some(max) = post.max_size {
                planetore_core::limit::fit_layer_size(&layer.name, features, max);
            }
        }
    }
}

/// Removes `_` temporary attributes
fn strip_temp_attrs(features: &mut [TileFeature]) {
    for f in features.iter_mut() {
        f.attrs.retain(|(k, _)| !k.starts_with('_'));
    }
}

/// Runs `f` on features except those where attribute `unless` is truthy; the excluded features come
/// first, then `f`'s output
fn apart_then(
    features: &mut Vec<TileFeature>,
    z: u8,
    unless: Option<&TileCond>,
    f: impl FnOnce(&mut Vec<TileFeature>),
) {
    let Some(cond) = unless else {
        f(features);
        return;
    };
    let (mut apart, mut rest): (Vec<_>, Vec<_>) = features.drain(..).partition(|x| cond.test(z, x));
    f(&mut rest);
    apart.append(&mut rest);
    *features = apart;
}

fn attr_truthy(f: &TileFeature, key: &str) -> bool {
    f.attrs
        .iter()
        .find(|(a, _)| a == key)
        .is_some_and(|(_, v)| calc::truthy(&Some(v.clone())))
}

/// Keeps the first feature per value of `by` (or the first where `prefer` is truthy, if any)
fn dedupe(features: &mut Vec<TileFeature>, by: &str, prefer: Option<&str>) {
    let mut best: HashMap<String, (usize, bool)> = HashMap::new();
    for (i, f) in features.iter().enumerate() {
        let key = f
            .attrs
            .iter()
            .find(|(a, _)| a == by)
            .map(|(_, v)| expr::key_string(v.clone()))
            .unwrap_or_default();
        let good = prefer.is_none_or(|p| attr_truthy(f, p));
        best.entry(key)
            .and_modify(|b| {
                if !b.1 && good {
                    *b = (i, good);
                }
            })
            .or_insert((i, good));
    }
    let mut keep = vec![false; features.len()];
    for (i, _) in best.values() {
        keep[*i] = true;
    }
    let mut it = keep.into_iter();
    features.retain(|_| it.next().unwrap());
}

#[cfg(test)]
mod tests {
    #[test]
    fn suggests_close_field_names() {
        let err = |text: &str| {
            Schema::from_yaml(text, Path::new("/b"))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        let base = "name: t\nsources:\n  osm: {type: osm, path: x.pbf}\nlayers:\n  - id: l\n    features:\n";
        let e = err(&format!(
            "{base}      - {{source: osm, geometry: line, min_zom: 4}}\n"
        ));
        assert!(
            e.contains("unknown field `min_zom`") && e.ends_with("(did you mean 'min_zoom'?)"),
            "{e}"
        );
        let e = err(&format!("{base}      - {{source: osm, geometry: lines}}\n"));
        assert!(
            e.contains("unknown geometry 'lines' (did you mean 'line'?)"),
            "{e}"
        );
        let e = err(&format!(
            "{base}      - {{source: osm, geometry: line}}\nmaxzom: 3\n"
        ));
        assert!(e.contains("(did you mean 'maxzoom'?)"), "{e}");
        // Distant names get no suggestion
        let e = err(&format!(
            "{base}      - {{source: osm, geometry: line, zzzzzz: 4}}\n"
        ));
        assert!(
            e.contains("unknown field `zzzzzz`") && !e.contains("did you mean"),
            "{e}"
        );
        let e = Schema::from_json(
            r#"{"name": "t", "sources": {}, "layers": [], "atribution": "x"}"#,
            Path::new("/b"),
        )
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
        assert!(e.contains("(did you mean 'attribution'?)"), "{e}");
    }

    #[test]
    fn suggests_close_names() {
        use super::did_you_mean;
        let cols = ["name", "rank", "code", "population"];
        assert_eq!(did_you_mean("nmae", cols), " (did you mean 'name'?)");
        assert_eq!(did_you_mean("rnak", cols), " (did you mean 'rank'?)");
        assert_eq!(
            did_you_mean("populaton", cols),
            " (did you mean 'population'?)"
        );
        assert_eq!(did_you_mean("height", cols), "");
        assert_eq!(did_you_mean("name", cols), "");
        let s = Schema::from_yaml("name: t\nsources:\n  x: {path: x.geojson}\nlayers:\n  - id: a\n    features:\n      - source: x\n        geometry: point\n        attributes:\n          n: ${coalese(name, ref)}\n", Path::new("/b"))
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_default();
        assert!(s.contains("did you mean 'coalesce'"), "{s}");
        let err = |yaml: &str| {
            Schema::from_yaml(yaml, Path::new("/b"))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        let base =
            "name: t\nsources:\n  osm: {path: x.osm.pbf}\nlayers:\n  - id: roads\n    features:\n";
        let e = err(&format!("{base}      - {{source: osn, geometry: line}}\n"));
        assert!(
            e.contains("unknown source 'osn' (did you mean 'osm'?)"),
            "{e}"
        );
        let e = err(&format!(
            "{base}      - {{source: osm, geometry: line, min_zoom: \"${{if($zom > 3, 1, 2)}}\"}}\n"
        ));
        assert!(
            e.contains("unknown variable '$zom' (did you mean '$zoom'?)"),
            "{e}"
        );
    }

    /// Errors report the original file's line/column even when the tree is rewritten for merge keys
    /// or args
    #[test]
    fn error_lines_point_into_the_original_file() {
        let err = |yaml: &str| {
            Schema::from_yaml(yaml, Path::new("/b"))
                .err()
                .map(|e| format!("{e:#}"))
                .unwrap_or_default()
        };
        let text = "\
name: t
sources:
  osm: {path: x.osm.pbf}
layers:
  - id: roads
    label_grid: &grid {size: 64}
    features:
      - {source: osm, geometry: line}
  - id: rails
    label_grid:
      <<: *grid
      limt: 3
    features:
      - {source: osm, geometry: line}
";
        let e = err(text);
        assert!(
            e.contains("layers[1].label_grid: unknown field `limt`"),
            "{e}"
        );
        // Position of the key in the original file (not in the re-serialized text)
        assert!(e.contains("at line 12 column 7"), "{e}");
        assert!(e.contains("did you mean 'limit'"), "{e}");
        let text = "\
name: t
args:
  z: {default: 3}
sources:
  osm: {path: x.osm.pbf}
layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        min_zoom: ${args.z}
        mxa_zoom: 9
";
        let e = err(text);
        assert!(e.contains("at line 12 column 9"), "{e}");
        // Expression errors point to the position found via layer, feature and attribute
        let text = "\
name: t
sources:
  osm: {path: x.osm.pbf}
layers:
  - id: roads
    features:
      - {source: osm, geometry: line}
  - id: rails
    features:
      - source: osm
        geometry: line
      - source: osm
        geometry: line
        sort_key: 1
        attributes:
          class: rail
          name: ${concat(name,, ref)}
";
        let e = err(text);
        assert!(
            e.contains("layers[1].features[1].attributes.name at line 17 column 17"),
            "{e}"
        );
        assert!(e.contains("layer 'rails', feature #2"), "{e}");
        let e = err(&text
            .replace("sort_key: 1", "sort_key: ${1 +}")
            .replace("name,,", "name,"));
        assert!(
            e.contains("layers[1].features[1].sort_key at line 14 column 19"),
            "{e}"
        );
    }

    #[test]
    fn rules_list_the_tags_they_read() {
        let s = Schema::from_yaml(
            "name: t\nsources:\n  x: {path: x.geojson}\nlayers:\n  - id: a\n    features:\n      - source: x\n        geometry: point\n        include_when: {kind: [a, b]}\n        exclude_when: \"${$area > 1 and tag('bad') == 'y'}\"\n        min_zoom: \"${if(rank > 2, 5, 3)}\"\n        attributes:\n          n: {coalesce: [{tag: name}, {tag: ref}]}\n          u: ${upper(nmae)}\n",
            Path::new("/b"),
        )
        .unwrap();
        assert_eq!(
            s.rules[0].tag_names(),
            ["bad", "kind", "name", "nmae", "rank", "ref"]
        );
    }
    use super::*;
    use planetore_core::{ElementKind, ReadyGeometry, RelationMember, Value, geom::Geometry};

    const SCHEMA: &str = r#"
name: test
attribution: "© OpenStreetMap contributors"
maxzoom: 14
sources:
  osm: {type: osm, path: data/x.osm.pbf}
layers:
  - id: transportation
    features:
      - source: osm
        geometry: line
        include_when: {highway: [motorway, primary, residential]}
        exclude_when: {access: private}
        min_zoom:
          match:
            - {when: {highway: motorway}, value: 4}
            - {when: {highway: primary}, value: 7}
          default: 12
        sort_key: {tag: layer, type: integer}
        attributes:
          class: {tag: highway}
          name: {tag: name, min_zoom: 12}
          oneway: {tag: oneway, type: boolean}
  - id: poi
    features:
      - source: osm
        geometry: point
        include_when: {amenity: true}
        min_zoom: 14
        attributes:
          class: {tag: amenity}
"#;

    fn run(plugin: &SchemaPlugin, tags: &[(&str, &str)], g: Geometry) -> Vec<Feature> {
        let rg = ReadyGeometry(g);
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 7,
            tags,
            geometry: &rg,
        };
        let mut out = Vec::new();
        plugin.process_feature(&sf, &mut out);
        out
    }

    #[test]
    fn explain_rules() {
        let s = Schema::from_yaml(
            r#"
name: explain
sources: {osm: {type: osm, path: x.pbf}}
layers:
  - id: roads
    features:
      - {source: osm, geometry: line, include_when: {highway: true}, exclude_when: {highway: service}}
      - {source: osm, geometry: polygon, include_when: {highway: true}}
      - {source: osm, geometry: line, include_when: {highway: true}, min_zoom: 15, max_zoom: 14}
  - id: shops
    features:
      - {source: osm, geometry: point, include_when: {shop: true}}
"#,
            Path::new("/"),
        )
        .unwrap();
        let p = s.plugin();
        let explain = |tags: &[(&str, &str)]| {
            let rg = ReadyGeometry(Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]));
            let sf = SourceFeature {
                text_tags: &[],
                source: "osm",
                source_layer: None,
                kind: ElementKind::Way,
                id: 7,
                tags,
                geometry: &rg,
            };
            p.explain(&sf)
        };
        assert_eq!(
            explain(&[("highway", "service")]),
            [
                "roads rule 1 (line): exclude_when is true",
                "roads rule 2 (polygon): include_when matches, but the feature cannot be a polygon",
                "roads rule 3 (line): min_zoom 15 > max_zoom 14",
            ]
        );
        assert_eq!(
            explain(&[("highway", "primary")])[0],
            "roads rule 1 (line): matched z0-14"
        );
        assert_eq!(explain(&[("name", "x")]), ["no rule looks at its tags"]);
    }

    const ARGS_SCHEMA: &str = r#"
name: args test
args:
  area: hokkaido
  road_min_zoom: {default: 7, description: minimum zoom for roads}
  min_lanes: 2
  with_names: true
sources:
  osm: {type: osm, path: "data/${args.area}.osm.pbf"}
layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: ${num(lanes) >= args.min_lanes}
        min_zoom: ${args.road_min_zoom}
        attributes:
          name: ${if(args.with_names, name, null)}
"#;

    #[test]
    fn args_are_substituted() {
        let given = |kv: &[(&str, &str)]| -> ArgValues {
            kv.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let line = || Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]);
        let tags = [("lanes", "2"), ("name", "国道")];

        let s = Schema::from_yaml(ARGS_SCHEMA, Path::new("/b")).unwrap();
        assert_eq!(s.sources["osm"].path, Path::new("/b/data/hokkaido.osm.pbf"));
        assert_eq!(s.args["road_min_zoom"], serde_json::json!(7));
        let out = run(&s.plugin(), &tags, line());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].min_zoom, 7);
        assert_eq!(out[0].attrs.len(), 1);

        let s = Schema::from_text_with_args(
            ARGS_SCHEMA,
            SchemaFormat::Yaml,
            Path::new("/b"),
            &given(&[
                ("area", "kyushu"),
                ("road_min_zoom", "10"),
                ("min_lanes", "3"),
                ("with_names", "false"),
            ]),
        )
        .unwrap();
        assert_eq!(s.sources["osm"].path, Path::new("/b/data/kyushu.osm.pbf"));
        assert!(run(&s.plugin(), &tags, line()).is_empty());
        let out = run(&s.plugin(), &[("lanes", "4"), ("name", "x")], line());
        assert_eq!(out[0].min_zoom, 10);
        assert!(out[0].attrs.is_empty());

        // Same with JSON
        let v: serde_json::Value = yaml_serde::from_str(ARGS_SCHEMA).unwrap();
        let s = Schema::from_text_with_args(
            &v.to_string(),
            SchemaFormat::Json,
            Path::new("/b"),
            &given(&[("road_min_zoom", "12")]),
        )
        .unwrap();
        assert_eq!(run(&s.plugin(), &tags, line())[0].min_zoom, 12);

        // Unknown arg, mismatched type, undefined args.X
        let err = |g: &[(&str, &str)], text: &str| {
            Schema::from_text_with_args(text, SchemaFormat::Yaml, Path::new("."), &given(g))
                .unwrap_err()
                .to_string()
        };
        assert!(err(&[("nope", "1")], ARGS_SCHEMA).contains("unknown arg 'nope'"));
        assert!(err(&[("road_min_zoom", "x")], ARGS_SCHEMA).contains("road_min_zoom"));
        assert!(err(&[("nope", "1")], SCHEMA).contains("unknown arg"));
        let undefined = ARGS_SCHEMA.replace("${args.road_min_zoom}", "${args.missing}");
        let e = Schema::from_yaml(&undefined, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("args.missing"), "{e:#}");
    }

    #[test]
    fn defs_name_expressions() {
        let yaml = r#"
name: defs test
args:
  min_lanes: 2
defs:
  wide: ${num(lanes) >= args.min_lanes}
  zoom: "if(defs.wide, 6, 9)"
sources:
  osm: {type: osm, path: x.pbf}
layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: ${defs.wide or has(name)}
        min_zoom: ${defs.zoom}
        attributes:
          zoom: ${defs.zoom * 10}
"#;
        let line = || Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]);
        let s = Schema::from_yaml(yaml, Path::new("/b")).unwrap();
        // Expressions as written (shown by `planetore check`)
        assert_eq!(s.defs["wide"], "num(lanes) >= args.min_lanes");
        assert_eq!(s.defs["zoom"], "if(defs.wide, 6, 9)");
        let out = run(&s.plugin(), &[("lanes", "3")], line());
        assert_eq!(out[0].min_zoom, 6);
        assert_eq!(out[0].attrs[0].value, Value::Int(60));
        let out = run(&s.plugin(), &[("lanes", "1"), ("name", "x")], line());
        assert_eq!(out[0].min_zoom, 9);
        assert!(run(&s.plugin(), &[("lanes", "1")], line()).is_empty());
        // Same with JSON
        let v: serde_json::Value = yaml_serde::from_str(yaml).unwrap();
        let s = Schema::from_json(&v.to_string(), Path::new("/b")).unwrap();
        assert_eq!(run(&s.plugin(), &[("lanes", "3")], line())[0].min_zoom, 6);
        assert_eq!(s.defs["zoom"], "if(defs.wide, 6, 9)");
        // Unknown name
        let e = Schema::from_yaml(&yaml.replace("${defs.zoom}", "${defs.zom}"), Path::new("."))
            .unwrap_err();
        assert!(format!("{e:#}").contains("unknown def 'defs.zom'"), "{e:#}");
    }

    #[test]
    fn unused_defs_are_warned() {
        let yaml = r#"
name: defs test
defs:
  wide: "num(lanes) >= 2"
  zoom: "if(defs.wide, 6, 9)"
  spare: "1"
  spare_too: "defs.spare + 1"
sources:
  osm: {type: osm, path: x.pbf}
layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        min_zoom: ${defs.zoom}
"#;
        let unused = |s: &Schema| -> Vec<String> {
            s.warnings
                .iter()
                .filter(|w| w.starts_with("def "))
                .cloned()
                .collect()
        };
        // wide is used by zoom; spare is only referenced by the unused spare_too
        let s = Schema::from_yaml(yaml, Path::new("/b")).unwrap();
        let w = unused(&s);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(
            w[0].contains("'spare'") && w[1].contains("'spare_too'"),
            "{w:?}"
        );
        let v: serde_json::Value = yaml_serde::from_str(yaml).unwrap();
        let s = Schema::from_json(&v.to_string(), Path::new("/b")).unwrap();
        assert_eq!(unused(&s), w);
        // Nothing is reported when all are used
        let s = Schema::from_yaml(
            &yaml.replace("${defs.zoom}", "${defs.zoom + defs.spare_too}"),
            Path::new("/b"),
        )
        .unwrap();
        assert!(unused(&s).is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn load_and_process() {
        let s = Schema::from_yaml(SCHEMA, Path::new("/base")).unwrap();
        assert_eq!(s.sources["osm"].path, Path::new("/base/data/x.osm.pbf"));
        assert_eq!(s.layers.len(), 2);
        let t = s.layers.get(0);
        assert_eq!(t.min_zoom, 4);
        assert_eq!(t.fields["oneway"], "Boolean");
        assert_eq!(t.fields["class"], "String");
        assert_eq!(s.layers.get(1).min_zoom, 14);

        let p = s.plugin();
        let line = Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]);
        let out = run(
            &p,
            &[
                ("highway", "primary"),
                ("name", "国道"),
                ("oneway", "yes"),
                ("layer", "1"),
            ],
            line.clone(),
        );
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!((f.layer, f.id, f.min_zoom, f.sort_key), (0, 72, 7, 1));
        assert_eq!(f.attrs.len(), 3);
        assert_eq!(f.attrs[0].key, "class");
        assert_eq!(f.attrs[1].key, "name");
        assert_eq!(f.attrs[1].min_zoom, 12);
        assert_eq!(f.attrs[2].value, Value::Bool(true));

        assert!(
            run(
                &p,
                &[("highway", "primary"), ("access", "private")],
                line.clone()
            )
            .is_empty()
        );
        assert!(run(&p, &[("highway", "footway")], line.clone()).is_empty());
        // Lines are not passed to point rules
        assert!(run(&p, &[("amenity", "cafe")], line).is_empty());
        let out = run(
            &p,
            &[("amenity", "cafe")],
            Geometry::Point(vec![[0.5, 0.5]]),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].layer, 1);
    }

    #[test]
    fn errors_are_reported() {
        let bad = SCHEMA.replace("geometry: line", "geometry: lines");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown geometry"), "{e:#}");
        let bad = SCHEMA.replace(
            "source: osm\n        geometry: point",
            "source: nope\n        geometry: point",
        );
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown source 'nope'"), "{e:#}");
        let bad = SCHEMA.replace("maxzoom: 14", "maxzoom: 14\nmaxzom: 3");
        assert!(Schema::from_yaml(&bad, Path::new(".")).is_err());
    }

    #[test]
    fn all_attributes_filter() {
        let all = AllAttributes {
            include: vec!["name*".into(), "rank".into()],
            exclude: vec!["name:??".into()],
            types: Vec::new(),
        };
        assert!(all.keeps("name"));
        assert!(all.keeps("name:latin"));
        assert!(!all.keeps("name:ja"));
        assert!(all.keeps("rank"));
        assert!(!all.keeps("ratio"));
        assert!(AllAttributes::default().keeps("anything"));
        let rule = |v: &str| {
            Schema::from_yaml(
                &format!(
                    "name: t\nsources: {{a: {{path: a.geojson}}}}\nlayers:\n  - id: a\n    features:\n      - {{source: a, geometry: point, all_attributes: {v}}}\n"
                ),
                Path::new("."),
            )
        };
        let s = rule("{exclude: [note]}").unwrap();
        assert!(s.rules[0].all_attributes.as_ref().unwrap().exclude == ["note"]);
        assert!(rule("false").unwrap().rules[0].all_attributes.is_none());
        assert!(rule("{exlude: [note]}").is_err());
        // Types: exact names first, then wildcards
        let s = rule("{types: {code: string, \"n_*\": int, n_x: float}}").unwrap();
        let all = s.rules[0].all_attributes.as_ref().unwrap();
        assert_eq!(all.type_of("code"), Some(AttrType::String));
        assert_eq!(all.type_of("n_a"), Some(AttrType::Int));
        assert_eq!(all.type_of("n_x"), Some(AttrType::Float));
        assert_eq!(all.type_of("other"), None);
        let e = rule("{types: {code: text}}").unwrap_err();
        assert!(
            format!("{e:#}").contains("unknown attribute type 'text'"),
            "{e:#}"
        );
    }

    #[test]
    fn attribute_types_convert() {
        use AttrType::*;
        assert_eq!(String.convert("001"), Some(Value::String("001".into())));
        assert_eq!(Int.convert(" 12 "), Some(Value::Int(12)));
        assert_eq!(Int.convert("12.7"), Some(Value::Int(12)));
        assert_eq!(Int.convert("abc"), None);
        assert_eq!(Int.convert("1e30"), None);
        assert_eq!(Float.convert("1e3"), Some(Value::Double(1000.0)));
        assert_eq!(Float.convert("NaN"), None);
        assert_eq!(Bool.convert("Yes"), Some(Value::Bool(true)));
        assert_eq!(Bool.convert("0"), Some(Value::Bool(false)));
        assert_eq!(Bool.convert("maybe"), None);
    }

    #[test]
    fn infer_values() {
        assert_eq!(infer_value("12"), Value::Int(12));
        assert_eq!(infer_value("-3"), Value::Int(-3));
        assert_eq!(infer_value("1.5"), Value::Double(1.5));
        assert_eq!(infer_value("true"), Value::Bool(true));
        assert_eq!(infer_value("false"), Value::Bool(false));
        // Values that change when written back stay strings (zero-padded codes, exponents, leading +,
        // whitespace)
        for s in [
            "0123", "1e3", "+1", " 1", "1.50", "NaN", "inf", "yes", "True",
        ] {
            assert_eq!(infer_value(s), Value::String(s.to_string()), "{s}");
        }
    }

    #[test]
    fn wildcards() {
        assert!(wildcard(b"a*c", b"abbc"));
        assert!(wildcard(b"a*", b"a"));
        assert!(wildcard(b"?b", b"ab"));
        assert!(!wildcard(b"a?c", b"ac"));
        assert!(!wildcard(b"*.geojson", b"a.fgb"));
    }

    const JOINED: &str = r#"
name: joined
sources:
  roads: {path: roads.geojson}
  stats: {path: stats.csv}
  spare: {path: spare.fgb}
joins:
  stats: {source: stats, key: code}
layers:
  - id: roads
    features:
      - source: roads
        geometry: line
        attributes:
          kind: {tag: kind}
          lanes: {join: stats, on: code, field: lanes, type: integer}
          label: {coalesce: [{join: stats, on: {tag: code}, field: label}, {tag: name}]}
      - source: roads
        geometry: point
        attributes:
          lanes: {tag: lanes}
"#;

    #[test]
    fn a_file_that_is_not_a_mapping_is_not_a_schema() {
        for text in ["hello", "<?xml version=\"1.0\"?><gpx></gpx>", "- a\n- b\n"] {
            let e = Schema::from_yaml(text, Path::new("."))
                .unwrap_err()
                .to_string();
            assert!(e.starts_with("not a schema"), "{e}");
            assert!(!e.contains("gpx"), "{e}");
        }
    }

    #[test]
    fn joins_and_warnings() {
        let s = Schema::from_yaml(JOINED, Path::new("/d")).unwrap();
        assert_eq!(s.sources["roads"].kind, None);
        assert_eq!(
            s.feature_sources().into_iter().collect::<Vec<_>>(),
            vec!["roads"]
        );
        assert_eq!(s.warnings.len(), 2, "{:?}", s.warnings);
        assert!(s.warnings[0].contains("'lanes' is Number in one feature and String"));
        assert!(s.warnings[1].contains("source 'spare'"));
        assert_eq!(s.layers.get(0).fields["lanes"], "Number");

        let load = s.joins["stats"]
            .set_rows(vec![
                vec![("code".into(), "A".into()), ("lanes".into(), "4".into())],
                vec![
                    ("code".into(), "B".into()),
                    ("label".into(), "表から".into()),
                ],
                vec![("code".into(), "A".into()), ("lanes".into(), "9".into())],
                vec![("lanes".into(), "1".into())],
            ])
            .unwrap();
        assert_eq!(
            load,
            JoinLoad {
                rows: 4,
                without_key: 1,
                duplicates: 1
            }
        );
        // A cloned schema (plugin) sees the same tables
        let p = s.clone().plugin();
        let line = Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]);
        let run_src = |tags: &[(&str, &str)]| {
            let rg = ReadyGeometry(line.clone());
            let sf = SourceFeature {
                text_tags: &[],
                source: "roads",
                source_layer: None,
                kind: ElementKind::Other,
                id: 3,
                tags,
                geometry: &rg,
            };
            let mut out = Vec::new();
            p.process_feature(&sf, &mut out);
            out
        };
        let out = run_src(&[("code", "A"), ("name", "n"), ("kind", "k")]);
        let attrs: Vec<_> = out[0]
            .attrs
            .iter()
            .map(|a| (a.key.as_str(), a.value.clone()))
            .collect();
        assert_eq!(
            attrs,
            vec![
                ("kind", Value::from("k")),
                ("label", Value::from("n")),
                ("lanes", Value::Int(4))
            ]
        );
        let out = run_src(&[("code", "B")]);
        let attrs: Vec<_> = out[0]
            .attrs
            .iter()
            .map(|a| (a.key.as_str(), a.value.clone()))
            .collect();
        assert_eq!(attrs, vec![("label", Value::from("表から"))]);

        let bad = JOINED.replace("{join: stats, on: code", "{join: nope, on: code");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown join 'nope'"), "{e:#}");
        let bad = JOINED.replace("stats: {source: stats", "stats: {source: nope");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown source 'nope'"), "{e:#}");
    }

    #[test]
    fn merges_in_layers() {
        let yaml = r#"
name: merge
maxzoom: 14
sources:
  osm: {type: osm, path: x.osm.pbf}
layers:
  - id: roads
    merge_lines: {min_length: 1, tolerance: 0.5}
    features:
      - {source: osm, geometry: line, include_when: {highway: true}, attributes: {class: {tag: highway}}}
  - id: landuse
    merge_polygons: {min_zoom: 4, max_zoom: 12, min_area: 2}
    features:
      - &lu {source: osm, geometry: polygon, include_when: {landuse: true}}
      - <<: *lu
        include_when: {leisure: park}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        assert_eq!(s.rules.len(), 3);
        let px = planetore_core::geom::PX;
        let (lo, hi, m) = s.postprocess["roads"].merge_lines.clone().unwrap();
        assert_eq!((lo, hi), (0, 13));
        assert_eq!(m.min_length.constant_at(5), Some(px));
        assert_eq!(m.tolerance.at(5), 0.5 * px);
        let (lo, hi, m) = s.postprocess["landuse"].merge_polygons.clone().unwrap();
        assert_eq!((lo, hi), (4, 12));
        assert_eq!(m.min_area.at(5), 2.0 * px * px);

        // Post-processing applies only within its zoom range
        let p = s.plugin();
        let roads = s.layers.get(0).clone();
        let f = |id, pts: Vec<[i32; 2]>| TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("class".into(), Value::from("primary"))],
            geometry: planetore_core::TileGeometry::Line(vec![pts]),
        };
        let input = vec![f(1, vec![[0, 0], [100, 0]]), f(2, vec![[100, 0], [200, 0]])];
        let mut at13 = input.clone();
        p.postprocess_layer(TileCoord { z: 13, x: 0, y: 0 }, &roads, &mut at13);
        assert_eq!(at13.len(), 1);
        let mut at14 = input.clone();
        p.postprocess_layer(TileCoord { z: 14, x: 0, y: 0 }, &roads, &mut at14);
        assert_eq!(at14, input);

        let bad = yaml.replace("{min_length: 1, tolerance: 0.5}", "{min_area: 1}");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("merge_lines takes"), "{e:#}");
        let bad = yaml.replace("min_zoom: 4, max_zoom: 12", "min_zoom: 13, max_zoom: 12");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("above max_zoom"), "{e:#}");
    }

    #[test]
    fn merge_conditions() {
        let yaml = r#"
name: t
maxzoom: 14
sources:
  osm: {type: osm, path: x.osm.pbf}
layers:
  - id: lc
    merge_polygons:
      unless: "${$zoom >= 8 and _n >= 3}"
      group_by: "${if(_n < 2, 'a', 'b')}"
      ignore_attrs: [_n]
      min_features: 2
    features:
      - {source: osm, geometry: polygon, include_when: {landuse: true}, num_points_attr: _n}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        assert_eq!(s.rules[0].num_points_attr.as_deref(), Some("_n"));
        let p = s.clone().plugin();
        let info = s.layers.get(0).clone();
        let sq = |id: u64, x: i32, n: i64| TileFeature {
            id,
            sort_key: 0,
            attrs: vec![
                ("class".into(), Value::from("wood")),
                ("_n".into(), Value::Int(n)),
            ],
            geometry: planetore_core::TileGeometry::Polygon(vec![vec![vec![
                [x, 0],
                [x + 100, 0],
                [x + 100, 100],
                [x, 100],
                [x, 0],
            ]]]),
        };
        let input = vec![sq(1, 0, 1), sq(2, 100, 1), sq(3, 200, 5)];
        // z9: 3 is not merged and goes first; 1 and 2 merge (ID is 1's with the kind digit 0); _n is removed
        let mut fs = input.clone();
        p.postprocess_layer(TileCoord { z: 9, x: 0, y: 0 }, &info, &mut fs);
        assert_eq!(fs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![3, 0]);
        assert!(
            fs.iter()
                .all(|f| f.attrs == vec![("class".to_string(), Value::from("wood"))])
        );
        // z5: all merge, but group_by puts 3 in its own group
        let mut fs = input.clone();
        p.postprocess_layer(TileCoord { z: 5, x: 0, y: 0 }, &info, &mut fs);
        assert_eq!(fs.len(), 2);
        // Nothing happens with a single feature
        let mut fs = vec![sq(1, 0, 1)];
        p.postprocess_layer(TileCoord { z: 5, x: 0, y: 0 }, &info, &mut fs);
        assert_eq!(fs.len(), 1);
    }

    #[test]
    fn innermost_point_rule() {
        let yaml = r#"
name: t
maxzoom: 14
sources:
  osm: {type: osm, path: x.osm.pbf}
layers:
  - id: a
    features:
      - {source: osm, geometry: innermost_point, include_when: {natural: water}}
      - {source: osm, geometry: label_point, include_when: {natural: water}}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let p = s.plugin();
        // L shape with a horizontal arm 0.02 wide and a vertical arm 0.004 wide
        let l = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [0.1, 0.0],
            [0.1, 0.02],
            [0.004, 0.02],
            [0.004, 0.1],
            [0.0, 0.1],
            [0.0, 0.0],
        ]]]);
        let rg = ReadyGeometry(l);
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 5,
            tags: &[("natural", "water")],
            geometry: &rg,
        };
        let mut out = Vec::new();
        p.process_feature(&sf, &mut out);
        let pts: Vec<_> = out
            .iter()
            .map(|f| match &f.geometry {
                Geometry::Point(p) => p[0],
                g => panic!("{g:?}"),
            })
            .collect();
        assert_eq!(pts.len(), 2);
        // polylabel lands mid-way in the thick arm (0.01 from the edge)
        assert!(
            (pts[0][1] - 0.01).abs() < 1e-4 && pts[0][0] > 0.01,
            "{pts:?}"
        );
        // The representative point is in the thin arm at mid-height (0.002 from the edge), a different point
        assert!((pts[1][1] - 0.01).abs() > 0.02, "{pts:?}");
    }

    #[test]
    fn layer_postprocess_options() {
        let yaml = r#"
name: t
maxzoom: 14
sources:
  osm: {type: osm, path: x.osm.pbf}
layers:
  - id: housenumber
    min_zoom: 3
    dedupe: {by: _key, prefer: _good}
    merge_multi: {min_zoom: 13}
    label_grid: {size: 256, limit: 1, rank: rank, rank_start: 11, only_if: _grid, limit_only_if: _limit, rank_points_only: true}
    features:
      - source: osm
        geometry: centroid
        include_when: {addr:housenumber: true}
        buffer: {7: 16, default: 8}
        attributes:
          n: {tag: addr:housenumber}
  - id: names
    merge_lines: {drop_short: all, min_length: {13: "${len(name) * 6}", default: 0}, trim_buffer: 8, snap: {11: 0.0625, default: 0}}
    features:
      - {source: osm, geometry: line, include_when: {highway: true}}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let info = s.layers.get(0);
        assert_eq!(info.min_zoom, 3);
        assert_eq!(info.fields["rank"], "Number");

        // The buffer table splits the feature into zoom ranges; points use the centroid
        let p = s.clone().plugin();
        let sq = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [0.4, 0.0],
            [0.4, 0.4],
            [0.0, 0.4],
            [0.0, 0.0],
        ]]]);
        let rg = ReadyGeometry(sq);
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 5,
            tags: &[("addr:housenumber", "1")],
            geometry: &rg,
        };
        let mut out = Vec::new();
        p.process_feature(&sf, &mut out);
        let ranges: Vec<_> = out
            .iter()
            .map(|f| (f.min_zoom, f.max_zoom, f.buffer_px))
            .collect();
        assert_eq!(ranges, vec![(0, 7, 16.0), (8, 14, 8.0)]);
        assert_eq!(out[0].geometry, Geometry::Point(vec![[0.2, 0.2]]));

        // Deduplicate, thin by grid with ranks, then merge into multi-features
        let pt = |id: u64, x: i32, attrs: &[(&str, Value)]| TileFeature {
            id,
            sort_key: 0,
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            geometry: planetore_core::TileGeometry::Point(vec![[x, 10]]),
        };
        let t = Value::Bool(true);
        let mut fs = vec![
            pt(
                1,
                10,
                &[("n", Value::from("1")), ("_key", Value::from("a"))],
            ),
            pt(
                2,
                20,
                &[
                    ("n", Value::from("1")),
                    ("_key", Value::from("a")),
                    ("_good", t.clone()),
                ],
            ),
            pt(3, 30, &[("n", Value::from("2")), ("_grid", t.clone())]),
            pt(
                4,
                40,
                &[
                    ("n", Value::from("3")),
                    ("_key", Value::from("c")),
                    ("_grid", t.clone()),
                    ("_limit", t.clone()),
                ],
            ),
            pt(
                5,
                50,
                &[
                    ("n", Value::from("4")),
                    ("_key", Value::from("d")),
                    ("_grid", t.clone()),
                ],
            ),
        ];
        p.postprocess_layer(TileCoord { z: 13, x: 0, y: 0 }, info, &mut fs);
        let got: Vec<_> = fs
            .iter()
            .map(|f| (f.id, f.attrs.clone(), f.geometry.clone()))
            .collect();
        let a = |n: &str, r: Option<i64>| {
            let mut v = vec![("n".to_string(), Value::from(n))];
            if let Some(r) = r {
                v.push(("rank".to_string(), Value::Int(r)));
            }
            v
        };
        assert_eq!(
            got,
            vec![
                (
                    2,
                    a("1", None),
                    planetore_core::TileGeometry::Point(vec![[20, 10]])
                ),
                (
                    3,
                    a("2", Some(11)),
                    planetore_core::TileGeometry::Point(vec![[30, 10]])
                ),
                (
                    5,
                    a("4", Some(12)),
                    planetore_core::TileGeometry::Point(vec![[50, 10]])
                ),
            ]
        );

        // Labeled lines: dropped by name length
        let names = s.layers.get(1).clone();
        let line = |id: u64, name: &str, len: i32| TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("name".into(), Value::from(name))],
            geometry: planetore_core::TileGeometry::Line(vec![vec![
                [0, 100 * id as i32],
                [len, 100 * id as i32],
            ]]),
        };
        let px = planetore_core::geom::PX as i32;
        let mut fs = vec![
            line(1, "ab", 13 * px),
            line(2, "abcd", 13 * px),
            line(3, "", 13 * px),
        ];
        p.postprocess_layer(TileCoord { z: 13, x: 0, y: 0 }, &names, &mut fs);
        assert_eq!(fs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 3]);

        let bad = yaml.replace("drop_short: all, ", "");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("need drop_short: all"), "{e:#}");
        let bad = yaml.replace("drop_short: all, ", "drop_short: all, join: simple, ");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(
            format!("{e:#}").contains("snap needs join: collapsed"),
            "{e:#}"
        );
        let bad = yaml.replace("drop_short: all, ", "drop_short: all, join: loose, ");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(
            format!("{e:#}").contains("collapsed, simple or loop"),
            "{e:#}"
        );
    }

    #[test]
    fn expressions_relations_and_labels() {
        let yaml = r#"
name: t
maxzoom: 14
sources:
  osm: {type: osm, path: x.osm.pbf}
  ne: {type: shapefile, path: "ne/*.shp"}
relations:
  admin:
    when: {type: boundary, boundary: administrative}
    members: way
    values:
      level: {tag: admin_level, type: integer}
layers:
  - id: boundary
    features:
      - source: osm
        geometry: line
        include_when: ${rel_count('admin') > 0}
        min_zoom: ${if(rel_min('admin', 'level') <= 4, 5, 9)}
        min_pixel_size: {9: 2, 13: 4, default: 0}
        attributes:
          admin_level: ${rel_min('admin', 'level')}
          _tmp: 1
  - id: peak
    label_grid: {size: 128, limit: 1, max_zoom: 13, rank: rank, keep_within: 64}
    features:
      - source: osm
        geometry: point
        include_when: {natural: peak}
        names: {languages: [ja]}
        sort_key: ${-meters(ele)}
        id: {tag: ele, type: integer}
        attributes:
          ele_ft: ${round(meters(ele) * 3.2808399)}
          detail: {value: x, min_zoom: "${if(has(name), 10, 12)}"}
  - id: lakes
    features:
      - source: ne
        geometry: polygon
        include_when: {$source_layer: ne_10m_lakes}
        max_zoom: "${if(num(scalerank) <= 2, 6, 4)}"
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        assert!(
            s.warnings.iter().all(|w| !w.contains("boundary")),
            "{:?}",
            s.warnings
        );
        let b = s.layers.get(s.layers.id("boundary").unwrap());
        assert!(b.fields.contains_key("admin_level") && !b.fields.contains_key("_tmp"));
        let peak = s.layers.get(s.layers.id("peak").unwrap()).clone();
        assert!(peak.fields.contains_key("name:ja") && peak.fields.contains_key("name:latin"));

        let p = s.plugin();
        assert!(p.wants_relations());
        let members = [RelationMember {
            kind: ElementKind::Way,
            id: 7,
            role: "outer",
        }];
        p.preprocess_relation(&RelationInfo {
            source: "osm",
            id: 1,
            tags: &[
                ("type", "boundary"),
                ("boundary", "administrative"),
                ("admin_level", "4"),
            ],
            members: &members,
        });
        let line = || Geometry::Line(vec![vec![[0.5, 0.5], [0.6, 0.6]]]);
        let out = run(&p, &[("natural", "x")], line());
        assert_eq!(out.len(), 1);
        let f = &out[0];
        assert_eq!(f.min_zoom, 5);
        assert_eq!(f.min_pixel_size, 0.0);
        assert_eq!(f.min_pixel_size_thresholds, vec![(9, 2.0), (13, 4.0)]);
        assert_eq!(
            f.attrs
                .iter()
                .find(|a| a.key == "admin_level")
                .unwrap()
                .value,
            Value::Int(4)
        );

        let pt = || Geometry::Point(vec![[0.5, 0.5]]);
        let out = run(
            &p,
            &[
                ("natural", "peak"),
                ("ele", "1000"),
                ("name", "山"),
                ("name:en", "Yama"),
            ],
            pt(),
        );
        let f = &out[0];
        assert_eq!(f.sort_key, -1000);
        // The id: value becomes the feature ID; without a value, derived from the source ID
        assert_eq!(f.id, 1000);
        let other = run(&p, &[("natural", "peak")], pt());
        assert_eq!(other[0].id, 72);
        let get = |k: &str| {
            f.attrs
                .iter()
                .find(|a| a.key == k)
                .map(|a| (&a.value, a.min_zoom))
        };
        assert_eq!(get("ele_ft"), Some((&Value::Int(3281), 0)));
        assert_eq!(get("detail"), Some((&Value::from("x"), 10)));
        assert_eq!(get("name:latin"), Some((&Value::from("Yama"), 0)));

        // Select by Natural Earth table name, with max_zoom from an expression
        let ne = |layer: &'static str, rank: &'static str| {
            let rg = ReadyGeometry(Geometry::Polygon(vec![vec![vec![
                [0.1, 0.1],
                [0.2, 0.1],
                [0.2, 0.2],
                [0.1, 0.1],
            ]]]));
            let tags = [("scalerank", rank)];
            let sf = SourceFeature {
                text_tags: &[],
                source: "ne",
                source_layer: Some(layer),
                kind: ElementKind::Other,
                id: 1,
                tags: &tags,
                geometry: &rg,
            };
            let mut out = Vec::new();
            p.process_feature(&sf, &mut out);
            out.iter().map(|f| f.max_zoom).collect::<Vec<_>>()
        };
        assert_eq!(ne("ne_10m_lakes", "1"), vec![6]);
        assert_eq!(ne("ne_10m_lakes", "5"), vec![4]);
        assert_eq!(ne("ne_50m_lakes", "1"), Vec::<u8>::new());

        // Label grid: one per cell, ranks, points outside the buffer removed, temporaries removed
        let tf = |id, x: i32, y: i32| TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("_tmp".into(), Value::Int(1))],
            geometry: TileGeometry::Point(vec![[x, y]]),
        };
        let input = vec![
            tf(1, 10, 10),
            tf(2, 20, 20),
            tf(3, 3000, 10),
            tf(4, -2000, 10),
        ];
        let mut at10 = input.clone();
        p.postprocess_layer(TileCoord { z: 10, x: 0, y: 0 }, &peak, &mut at10);
        assert_eq!(at10.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 3]);
        assert!(
            at10.iter()
                .all(|f| f.attrs == vec![("rank".to_string(), Value::Int(1))])
        );
        let mut at14 = input.clone();
        p.postprocess_layer(TileCoord { z: 14, x: 0, y: 0 }, &peak, &mut at14);
        assert_eq!(at14.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(at14[1].attrs, vec![("rank".to_string(), Value::Int(2))]);

        // Unknown relation, bad zoom table
        let bad = yaml.replace(
            "rel_min('admin', 'level') <= 4",
            "rel_min('adm', 'level') <= 4",
        );
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("unknown relation 'adm'"), "{e:#}");
        let bad = yaml.replace("{9: 2, 13: 4, default: 0}", "{z9: 2}");
        assert!(Schema::from_yaml(&bad, Path::new(".")).is_err());
        let bad = yaml.replace("$source_layer", "$layer");
        assert!(Schema::from_yaml(&bad, Path::new(".")).is_err());
    }

    #[test]
    fn geometry_from_join() {
        let yaml = r#"
name: t
sources:
  osm: {type: osm, path: x.osm.pbf}
  cl: {type: geojson, path: cl.geojson}
joins:
  cl: {source: cl, key: OSM_ID, geometry: true}
layers:
  - id: water_name
    features:
      - source: osm
        geometry: line
        include_when: {natural: water}
        geometry_from: {join: cl, on: "${if($kind == 'relation', -$id, $id)}", else: label_point}
        attributes: {name: {tag: name}}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let line = |x: f64| Some(Geometry::Line(vec![vec![[x, 0.5], [x + 0.1, 0.5]]]));
        s.joins["cl"]
            .set_rows_with_geometry(vec![
                (vec![("OSM_ID".into(), "7".into())], line(0.1)),
                (vec![("OSM_ID".into(), "7".into())], line(0.3)),
            ])
            .unwrap();
        let p = s.plugin();
        let sq = || {
            Geometry::Polygon(vec![vec![vec![
                [0.6, 0.6],
                [0.7, 0.6],
                [0.7, 0.7],
                [0.6, 0.6],
            ]]])
        };
        // way 7 is in the table, so its centerline (two lines merged)
        let out = run(&p, &[("natural", "water"), ("name", "湖")], sq());
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0].geometry, Geometry::Line(ls) if ls.len() == 2));
        // Features not in the table get a representative point
        let rg = ReadyGeometry(sq());
        let tags = [("natural", "water")];
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Relation,
            id: 7,
            tags: &tags,
            geometry: &rg,
        };
        let mut out = Vec::new();
        p.process_feature(&sf, &mut out);
        assert!(matches!(&out[0].geometry, Geometry::Point(_)));

        let bad = yaml.replace(", geometry: true", "");
        let e = Schema::from_yaml(&bad, Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("geometry: true"), "{e:#}");
    }
}

/// collect (tables aggregated while reading), defer (rules evaluated after reading), filter
/// (tile-stage conditions)
#[cfg(test)]
mod collect_tests {
    use super::*;
    use planetore_core::feature::feature_id;
    use planetore_core::geom::Geometry;
    use planetore_core::{ElementKind, FinishedFeature, ReadyGeometry, RelationMember};

    const YAML: &str = r#"
name: t
sources:
  osm: {type: osm, path: x.osm.pbf}
  ne: {type: geojson, path: ne.geojson}
joins:
  lakes: {source: ne, key: ne_id, geometry: true}
relations:
  river: {when: {waterway: river}, members: way}
  country:
    when: {boundary: administrative, admin_level: "2"}
    members: way
    values: {iso: {tag: "ISO3166-1:alpha3"}}
collect:
  junction_rank:
    source: osm
    when: {highway: true, $kind: way}
    each: vertices
    keys_from: {source: osm, when: {highway: motorway_junction, $kind: node}, key: "${$coord}"}
    value: {match: [{when: {highway: motorway}, value: 3}, {when: {highway: trunk}, value: 2}]}
    reduce: max
  river_length:
    source: osm
    when: {waterway: true}
    each: relations
    relation: river
    value: ${$length}
    reduce: sum
  stops:
    source: osm
    when: {uic_ref: true}
    key: ${uic_ref}
    value: ${$id}
    by: {match: [{when: {railway: station}, value: 0}], default: 1}
    reduce: representative
  lake_osm:
    source: osm
    when: {natural: water}
    each: overlaps
    join: lakes
    match: {column: name, value: {tag: name}}
    value: ${if($overlap_area > 0, $id)}
    by: ${$overlap_area}
    reduce: max_by
  countries:
    source: osm
    each: relations
    relation: country
    value: ${rel_first('country', 'iso')}
    reduce: rings
layers:
  - id: junctions
    features:
      - source: osm
        geometry: point
        include_when:
          all_of: [{highway: motorway_junction}, "${agg('junction_rank', $coord) > 0}"]
        defer: true
        attributes:
          rank: ${agg('junction_rank', $coord)}
  - id: stops
    features:
      - source: osm
        geometry: point
        include_when: {uic_ref: true}
        defer: {uic_ref: true}
        attributes:
          agg_stop: ${if(agg('stops', uic_ref) == $id, 1)}
  - id: lakes
    features:
      - source: ne
        geometry: polygon
        defer: true
        attributes:
          id: ${agg('lake_osm', ne_id)}
  - id: boundary
    features:
      - source: osm
        geometry: line
        include_when: ${rel_count('country') > 0}
        defer: true
        attributes:
          adm0_l: ${side('countries', 'left')}
          adm0_r: ${side('countries', 'right')}
  - id: rivers
    filter: {keep: "${agg('river_length', _rel) >= 30000}"}
    features:
      - source: osm
        geometry: line
        include_when: {waterway: true}
        attributes:
          _rel: ${rel_first('river', '$id')}
"#;

    fn feed(
        p: &SchemaPlugin,
        source: &str,
        kind: ElementKind,
        id: i64,
        tags: &[(&str, &str)],
        g: Geometry,
    ) -> Vec<Feature> {
        let rg = ReadyGeometry(g);
        let sf = SourceFeature {
            text_tags: &[],
            source,
            source_layer: None,
            kind,
            id,
            tags,
            geometry: &rg,
        };
        let mut out = Vec::new();
        p.process_feature(&sf, &mut out);
        out
    }

    fn line(pts: &[[f64; 2]]) -> Geometry {
        Geometry::Line(vec![pts.to_vec()])
    }

    fn square(x: f64, y: f64, d: f64) -> Geometry {
        Geometry::Polygon(vec![vec![vec![
            [x, y],
            [x + d, y],
            [x + d, y + d],
            [x, y + d],
            [x, y],
        ]]])
    }

    fn attr<'a>(f: &'a Feature, k: &str) -> Option<&'a Value> {
        f.attrs.iter().find(|a| a.key == k).map(|a| &a.value)
    }

    #[test]
    fn collect_defer_and_filter() {
        let s = Schema::from_yaml(YAML, Path::new(".")).unwrap();
        s.joins["lakes"]
            .set_rows_with_geometry(vec![
                (
                    vec![("ne_id".into(), "L1".into()), ("name".into(), "Big".into())],
                    Some(square(0.1, 0.6, 0.2)),
                ),
                (
                    vec![
                        ("ne_id".into(), "L2".into()),
                        ("name".into(), "Other".into()),
                    ],
                    Some(square(0.5, 0.6, 0.1)),
                ),
            ])
            .unwrap();
        let p = s.plugin();
        let (node, way) = (ElementKind::Node, ElementKind::Way);
        let m = |id| RelationMember {
            kind: way,
            id,
            role: "",
        };
        let rel = |id, tags: &[(&str, &str)], members: &[RelationMember<'_>]| {
            p.preprocess_relation(&RelationInfo {
                source: "osm",
                id,
                tags,
                members,
            })
        };
        rel(100, &[("waterway", "river")], &[m(1), m(2)]);
        rel(101, &[("waterway", "river")], &[m(3)]);
        let country = |iso| {
            [
                ("boundary", "administrative"),
                ("admin_level", "2"),
                ("ISO3166-1:alpha3", iso),
            ]
        };
        rel(200, &country("AAA"), &[m(20), m(21)]);
        rel(201, &country("BBB"), &[m(20), m(22)]);

        let mut out = Vec::new();
        // Junctions: (0.5, 0.5) is on a motorway and a trunk road; (0.7, 0.7) only on a residential road
        let jn = [("highway", "motorway_junction")];
        out.extend(feed(
            &p,
            "osm",
            node,
            1,
            &jn,
            Geometry::Point(vec![[0.5, 0.5]]),
        ));
        out.extend(feed(
            &p,
            "osm",
            node,
            2,
            &jn,
            Geometry::Point(vec![[0.7, 0.7]]),
        ));
        let road = |hw| [("highway", hw)];
        out.extend(feed(
            &p,
            "osm",
            way,
            5,
            &road("trunk"),
            line(&[[0.5, 0.4], [0.5, 0.5]]),
        ));
        out.extend(feed(
            &p,
            "osm",
            way,
            6,
            &road("motorway"),
            line(&[[0.4, 0.5], [0.5, 0.5], [0.6, 0.5]]),
        ));
        out.extend(feed(
            &p,
            "osm",
            way,
            7,
            &road("residential"),
            line(&[[0.7, 0.6], [0.7, 0.7]]),
        ));
        // Rivers: relation 100 is 20 km × 2, 101 is 4 km
        let ww = [("waterway", "river")];
        out.extend(feed(
            &p,
            "osm",
            way,
            1,
            &ww,
            line(&[[0.2, 0.5], [0.2005, 0.5]]),
        ));
        out.extend(feed(
            &p,
            "osm",
            way,
            2,
            &ww,
            line(&[[0.2005, 0.5], [0.201, 0.5]]),
        ));
        out.extend(feed(
            &p,
            "osm",
            way,
            3,
            &ww,
            line(&[[0.3, 0.5], [0.3001, 0.5]]),
        ));
        // Stations and stops: among stations (preferred), 3 is closest to the group centroid (0.2, 0.1)
        for (id, kind, x) in [
            (11, "bus_stop", 0.1),
            (12, "station", 0.3),
            (13, "station", 0.2),
        ] {
            let tags = [
                ("uic_ref", "A"),
                (
                    if kind == "station" {
                        "railway"
                    } else {
                        "highway"
                    },
                    kind,
                ),
            ];
            out.extend(feed(
                &p,
                "osm",
                node,
                id,
                &tags,
                Geometry::Point(vec![[x, 0.1]]),
            ));
        }
        // Lakes: 50 overlaps L2; 51 has L1's name but does not overlap; 52 has the same name and overlaps
        let lake = |name| [("natural", "water"), ("name", name)];
        feed(&p, "osm", way, 50, &lake("x"), square(0.55, 0.65, 0.1));
        feed(&p, "osm", way, 51, &lake("Big"), square(0.9, 0.9, 0.01));
        feed(&p, "osm", way, 52, &lake("Big"), square(0.25, 0.65, 0.1));
        // Countries: 20 is the border between AAA (left square) and BBB (right square)
        out.extend(feed(
            &p,
            "osm",
            way,
            20,
            &[],
            line(&[[0.8, 0.2], [0.8, 0.4]]),
        ));
        feed(
            &p,
            "osm",
            way,
            21,
            &[],
            line(&[[0.8, 0.4], [0.6, 0.4], [0.6, 0.2], [0.8, 0.2]]),
        );
        feed(
            &p,
            "osm",
            way,
            22,
            &[],
            line(&[[0.8, 0.4], [1.0, 0.4], [1.0, 0.2], [0.8, 0.2]]),
        );
        // Natural Earth lakes (ids assigned after reading)
        for k in ["L1", "L2"] {
            feed(
                &p,
                "ne",
                ElementKind::Other,
                1,
                &[("ne_id", k)],
                square(0.1, 0.6, 0.2),
            );
        }
        // defer rules emit nothing while reading (only rivers)
        assert!(
            out.iter()
                .all(|f| f.layer == s.layers.id("rivers").unwrap()),
            "{out:?}"
        );

        let mut fin: Vec<FinishedFeature> = Vec::new();
        p.finish_all(&mut fin);
        let layer = |name: &str| {
            let id = s.layers.id(name).unwrap();
            fin.iter()
                .filter(move |f| f.feature.layer == id)
                .map(|f| &f.feature)
                .collect::<Vec<_>>()
        };
        // Junctions: the highest-class road passing through (motorway 3); junctions without roads are
        // not emitted
        let j = layer("junctions");
        assert_eq!(j.len(), 1);
        assert_eq!(j[0].id, feature_id(node, 1));
        assert_eq!(attr(j[0], "rank"), Some(&Value::Int(3)));
        // agg_stop only on the representative stop
        let st = layer("stops");
        assert_eq!(st.len(), 3);
        for f in st {
            let want = (f.id == feature_id(node, 13)).then_some(Value::Int(1));
            assert_eq!(attr(f, "agg_stop"), want.as_ref(), "{}", f.id);
        }
        // Lakes: name match (52), overlap (50)
        let lk = layer("lakes");
        assert_eq!(lk.len(), 2);
        assert_eq!(attr(lk[0], "id"), Some(&Value::Int(52)));
        assert_eq!(attr(lk[1], "id"), Some(&Value::Int(50)));
        // Left/right of the border (y points down; the line runs +y, so right is the -x side)
        let b = layer("boundary");
        assert_eq!(b.len(), 3);
        let border = b.iter().find(|f| f.id == feature_id(way, 20)).unwrap();
        assert_eq!(attr(border, "adm0_r"), Some(&Value::from("AAA")));
        assert_eq!(attr(border, "adm0_l"), Some(&Value::from("BBB")));
        // Rivers: at the tile stage, keep only relations 30 km or longer
        let info = s.layers.get(s.layers.id("rivers").unwrap()).clone();
        let tf = |rel: i64| TileFeature {
            id: 1,
            sort_key: 0,
            attrs: vec![("_rel".into(), Value::Int(rel))],
            geometry: TileGeometry::Line(vec![vec![[0, 0], [10, 0]]]),
        };
        let mut feats = vec![tf(100), tf(101)];
        p.postprocess_layer(TileCoord::new(14, 0, 0), &info, &mut feats);
        assert_eq!(feats.len(), 1);
        assert!(
            feats[0].attrs.is_empty(),
            "temporary attributes are removed"
        );
        let len = s.joins.collects["river_length"]
            .get("100")
            .unwrap()
            .value
            .clone();
        assert!(
            matches!(len, Some(Value::Double(m)) if (m - 40075.0).abs() < 1.0),
            "{len:?}"
        );
    }

    #[test]
    fn for_each_relation_and_relation_names() {
        let yaml = r#"
name: t
sources: {osm: {type: osm, path: x.osm.pbf}}
relations:
  river: {when: {waterway: river}, members: way, name_tags: true}
layers:
  - id: rivers
    features:
      - source: osm
        geometry: line
        include_when: ${rel_count('river') > 0}
        for_each_relation: river
        names: {preset: openmaptiles, from_relation: river, languages: [ja]}
        attributes:
          _rel: ${rel_first('river', '$id')}
          len: ${round($world_length)}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let p = s.plugin();
        let rel = |id, tags: &[(&str, &str)]| {
            p.preprocess_relation(&RelationInfo {
                source: "osm",
                id,
                tags,
                members: &[RelationMember {
                    kind: ElementKind::Way,
                    id: 1,
                    role: "",
                }],
            })
        };
        rel(
            10,
            &[
                ("waterway", "river"),
                ("name", "石狩川"),
                ("name:ja", "石狩川"),
                ("name:en", "Ishikari"),
            ],
        );
        rel(11, &[("waterway", "river"), ("name", "Other")]);
        // The way's own name is not used
        let out = feed(
            &p,
            "osm",
            ElementKind::Way,
            1,
            &[("name", "way")],
            line(&[[0.5, 0.3], [0.5001, 0.3]]),
        );
        assert_eq!(out.len(), 2);
        assert_eq!(attr(&out[0], "_rel"), Some(&Value::Int(10)));
        assert_eq!(attr(&out[0], "name"), Some(&Value::from("石狩川")));
        assert_eq!(attr(&out[0], "name_en"), Some(&Value::from("Ishikari")));
        assert_eq!(attr(&out[0], "name:ja"), Some(&Value::from("石狩川")));
        assert_eq!(attr(&out[1], "_rel"), Some(&Value::Int(11)));
        assert_eq!(attr(&out[1], "name"), Some(&Value::from("Other")));
        // Meters at the equator (no latitude correction)
        assert_eq!(attr(&out[0], "len"), Some(&Value::Int(4008)));

        let bad = yaml.replace(", name_tags: true", "");
        let e = format!("{:#}", Schema::from_yaml(&bad, Path::new(".")).unwrap_err());
        assert!(e.contains("name_tags"), "{e}");
    }

    #[test]
    fn min_pixel_size_can_be_an_expression() {
        let yaml = r#"
name: t
sources: {osm: {type: osm, path: x.osm.pbf}}
layers:
  - id: water_name
    features:
      - source: osm
        geometry: line
        include_when: {natural: water}
        min_pixel_size: {13: "${6 * len(name)}", default: 0}
      - source: osm
        geometry: line
        include_when: {natural: bay}
        min_pixel_size: ${num(width)}
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let p = s.plugin();
        let line = Geometry::Line(vec![vec![[0.1, 0.1], [0.2, 0.2]]]);
        let out = feed(
            &p,
            "osm",
            ElementKind::Way,
            1,
            &[("natural", "water"), ("name", "Озеро Тунайча")],
            line.clone(),
        );
        assert_eq!(out[0].min_pixel_size, 0.0);
        assert_eq!(out[0].min_pixel_size_thresholds, vec![(13, 78.0)]);
        // Without a name (expression is null), the default 1 pixel
        let out = feed(
            &p,
            "osm",
            ElementKind::Way,
            2,
            &[("natural", "water")],
            line.clone(),
        );
        assert_eq!(out[0].min_pixel_size_thresholds, vec![(13, 1.0)]);
        let out = feed(
            &p,
            "osm",
            ElementKind::Way,
            3,
            &[("natural", "bay"), ("width", "2.5")],
            line,
        );
        assert_eq!(out[0].min_pixel_size, 2.5);
        assert!(out[0].min_pixel_size_thresholds.is_empty());
        let bad = yaml.replace("${num(width)}", "wide");
        let e = format!("{:#}", Schema::from_yaml(&bad, Path::new(".")).unwrap_err());
        assert!(e.contains("min_pixel_size"), "{e}");
    }

    #[test]
    fn names_transliterate_when_asked() {
        let yaml = r#"
name: t
sources: {osm: {type: osm, path: x.osm.pbf}}
layers:
  - id: place
    features:
      - source: osm
        geometry: point
        include_when: {place: true}
        names: {preset: openmaptiles, transliterate: true}
  - id: poi
    features:
      - source: osm
        geometry: point
        include_when: {amenity: true}
        names: openmaptiles
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        let p = s.plugin();
        let pt = Geometry::Point(vec![[0.5, 0.5]]);
        let out = feed(
            &p,
            "osm",
            ElementKind::Node,
            1,
            &[("place", "town"), ("name", "Холмск")],
            pt.clone(),
        );
        assert_eq!(attr(&out[0], "name:latin"), Some(&Value::from("Kholmsk")));
        assert_eq!(attr(&out[0], "name_int"), Some(&Value::from("Kholmsk")));
        let out = feed(
            &p,
            "osm",
            ElementKind::Node,
            2,
            &[("amenity", "cafe"), ("name", "Холмск")],
            pt,
        );
        assert_eq!(attr(&out[0], "name:latin"), None);
        assert_eq!(attr(&out[0], "name_int"), Some(&Value::from("Холмск")));
        let bad = yaml.replace("transliterate: true", "transliterate: 1");
        let e = format!("{:#}", Schema::from_yaml(&bad, Path::new(".")).unwrap_err());
        assert!(e.contains("transliterate must be true or false"), "{e}");
    }

    #[test]
    fn other_files_are_listed() {
        let yaml = "name: t\nsources: {osm: {type: osm, path: x.osm.pbf}}\nlayers: []\n\
            segmenter: {dictionary: d/system.dic, optional: true, readings: [r.tsv, /abs/r2.tsv]}\n\
            plugins: [{name: roads, wasm: p/roads.wasm}]\n";
        let s = Schema::from_yaml(yaml, Path::new("/s")).unwrap();
        assert_eq!(
            s.other_files,
            [
                "/s/d/system.dic",
                "/s/r.tsv",
                "/abs/r2.tsv",
                "/s/p/roads.wasm"
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn wikidata_file() {
        let base = "name: t\nsources: {osm: {type: osm, path: x.osm.pbf}}\nlayers: []\n";
        let s =
            Schema::from_yaml(&format!("{base}wikidata: data/w.json\n"), Path::new("/s")).unwrap();
        assert_eq!(
            s.wikidata,
            Some(WikidataDef {
                path: PathBuf::from("/s/data/w.json"),
                optional: false
            })
        );
        let s = Schema::from_yaml(
            &format!("{base}wikidata: {{path: w.json, optional: true}}\n"),
            Path::new("/s"),
        )
        .unwrap();
        assert!(s.wikidata.unwrap().optional);
        assert!(
            Schema::from_yaml(base, Path::new("/s"))
                .unwrap()
                .wikidata
                .is_none()
        );
        assert!(
            Schema::from_yaml(
                &format!("{base}wikidata: {{file: w.json}}\n"),
                Path::new("/s")
            )
            .is_err()
        );
    }

    #[test]
    fn segmenter() {
        let dir = tempfile::tempdir().unwrap();
        let (dic, cfg) = planetore_text::test_support::tiny_dictionary(dir.path());
        let yaml = format!(
            r#"
name: t
sources: {{osm: {{type: osm, path: x.osm.pbf}}}}
segmenter:
  dictionary: {}
  config: {}
  layers: [place]
  attributes: [name, "name:ja"]
layers:
  - id: place
    features:
      - source: osm
        geometry: point
        include_when: {{place: true}}
        names: {{preset: openmaptiles, languages: [ja]}}
        attributes:
          label: ${{segment(name)}}
          n: ${{segment(1 + 1)}}
  - id: poi
    features:
      - source: osm
        geometry: point
        include_when: {{amenity: true}}
        names: openmaptiles
"#,
            dic.display(),
            cfg.display()
        );
        let s = Schema::from_yaml(&yaml, Path::new(".")).unwrap();
        let p = s.plugin();
        let pt = Geometry::Point(vec![[0.5, 0.5]]);
        let tags = [
            ("place", "city"),
            ("name", "札幌中央病院"),
            ("name:ja", "札幌中央病院"),
            ("name:en", "Sapporo"),
            ("population", "100"),
        ];
        let out = feed(&p, "osm", ElementKind::Node, 1, &tags, pt.clone());
        let zw = |s: &str| Value::from(s.replace('/', "\u{200B}"));
        assert_eq!(attr(&out[0], "name"), Some(&zw("札幌/中央/病院")));
        assert_eq!(attr(&out[0], "name:ja"), Some(&zw("札幌/中央/病院")));
        assert_eq!(attr(&out[0], "label"), Some(&zw("札幌/中央/病院")));
        // name_en is made from name, but only the chosen attributes are segmented
        assert_eq!(attr(&out[0], "name_en"), Some(&Value::from("Sapporo")));
        assert_eq!(
            attr(&out[0], "name:nonlatin"),
            Some(&Value::from("札幌中央病院"))
        );
        // Non-string values are unchanged
        assert_eq!(attr(&out[0], "n"), Some(&Value::Int(2)));
        // Layers not in `layers` are not segmented
        let tags = [("amenity", "hospital"), ("name", "札幌中央病院")];
        let out = feed(&p, "osm", ElementKind::Node, 2, &tags, pt);
        assert_eq!(attr(&out[0], "name"), Some(&Value::from("札幌中央病院")));

        // Missing dictionary: with optional, warn and skip segmenting; otherwise an error
        let missing = yaml.replace(&dic.display().to_string(), "none.dic");
        let e = format!(
            "{:#}",
            Schema::from_yaml(&missing, Path::new(".")).unwrap_err()
        );
        assert!(e.contains("not found"), "{e}");
        let optional = missing.replace("  layers: [place]", "  optional: true\n  layers: [place]");
        let s = Schema::from_yaml(&optional, Path::new(".")).unwrap();
        assert!(
            s.warnings.iter().any(|w| w.contains("not segmented")),
            "{:?}",
            s.warnings
        );
        let out = feed(
            &s.plugin(),
            "osm",
            ElementKind::Node,
            1,
            &[("place", "city"), ("name", "札幌中央病院")],
            Geometry::Point(vec![[0.5, 0.5]]),
        );
        assert_eq!(attr(&out[0], "label"), Some(&Value::from("札幌中央病院")));

        let err = |from: &str, to: &str| {
            let y = yaml.replacen(from, to, 1);
            assert_ne!(y, yaml, "{from}");
            format!("{:#}", Schema::from_yaml(&y, Path::new(".")).unwrap_err())
        };
        let e = err("layers: [place]", "layers: [places]");
        assert!(e.contains("unknown layer 'places'"), "{e}");
        let e = err("  layers: [place]", "  engine: lindera\n  layers: [place]");
        assert!(e.contains("config is not used by engine lindera"), "{e}");
        let start = yaml.find("segmenter:").unwrap();
        let end = yaml.find("layers:\n").unwrap();
        let e = err(&yaml[start..end], "");
        assert!(e.contains("segment() needs a segmenter"), "{e}");
    }

    /// A tokenizer that makes a word of every two characters
    struct Pairs;

    impl planetore_text::Tokenizer for Pairs {
        fn tokens(&self, text: &str) -> Vec<planetore_text::Token> {
            let ends: Vec<usize> = text.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
            ends.iter()
                .skip(1)
                .step_by(2)
                .chain(ends.last().filter(|_| ends.len() % 2 == 1))
                .map(|&end| planetore_text::Token {
                    end,
                    kind: planetore_text::Kind::Word,
                })
                .collect()
        }

        fn learned_words(&self) -> usize {
            7
        }
    }

    struct PairsPlugin;

    impl Plugin for PairsPlugin {
        fn name(&self) -> &str {
            "pairs"
        }

        fn tokenizer(
            &self,
            request: &planetore_core::TokenizerRequest,
        ) -> Option<planetore_core::TokenizerOpener> {
            if request.engine != "pairs" {
                return None;
            }
            assert!(
                request
                    .dictionary
                    .as_ref()
                    .unwrap()
                    .ends_with("d/pairs.dic")
            );
            assert_eq!(request.readings.len(), 0);
            Some(Box::new(|| Ok(Box::new(Pairs))))
        }
    }

    #[test]
    fn segmenter_download() {
        let dir = tempfile::tempdir().unwrap();
        let (dic, cfg) = planetore_text::test_support::tiny_dictionary(dir.path());
        let yaml = |extra: &str| {
            format!(
                "name: t\nsources: {{osm: {{type: osm, path: x.osm.pbf}}}}\n\
                 segmenter: {{dictionary: d/system.dic, config: {}, attributes: [name]{extra}}}\n\
                 layers:\n  - id: place\n    features:\n      - source: osm\n        \
                 geometry: point\n        include_when: {{place: true}}\n        \
                 names: openmaptiles\n",
                cfg.display()
            )
        };
        let load = |extra: &str| Schema::from_yaml(&yaml(extra), dir.path());
        // Missing without download: an error, or off with optional
        let e = format!("{:#}", load("").unwrap_err());
        assert!(e.contains("download: sudachidict-core"), "{e}");
        assert!(
            !load(", optional: true")
                .unwrap()
                .joins
                .segmenter
                .unwrap()
                .is_on()
        );
        for (extra, msg) in [
            (", download: nope", "unknown dictionary 'nope'"),
            (
                ", download: lindera-ipadic",
                "for engine lindera, not sudachi",
            ),
        ] {
            let e = format!("{:#}", load(extra).unwrap_err());
            assert!(e.contains(msg), "{e}");
        }
        // Missing with download: opening waits until the dictionary is there
        for extra in [
            ", download: sudachidict-core",
            ", download: sudachidict-core, optional: true",
        ] {
            let s = load(extra).unwrap();
            let d = s.segmenter_download().unwrap();
            assert_eq!(d.dictionary.name, "sudachidict-core");
            assert_eq!(d.path, dir.path().join("d/system.dic"));
            assert_eq!(d.optional, extra.contains("optional"));
            s.wait_ready().unwrap();
            let seg = s.joins.segmenter.as_ref().unwrap();
            assert!(seg.is_deferred());
            assert_eq!(seg.segment("札幌中央病院"), "札幌中央病院");
        }
        let s = load(", download: sudachidict-core").unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        std::fs::copy(&dic, dir.path().join("d/system.dic")).unwrap();
        let seg = s.joins.segmenter.as_ref().unwrap().clone();
        seg.start();
        assert!(s.segmenter_download().is_none() && !seg.is_deferred());
        s.wait_ready().unwrap();
        assert_eq!(seg.segment("札幌中央病院"), "札幌\u{200B}中央\u{200B}病院");
        // Already there: opened as usual
        assert!(
            load(", download: sudachidict-core")
                .unwrap()
                .segmenter_download()
                .is_none()
        );
    }

    #[test]
    fn plugin_segmenter() {
        let yaml = r#"
name: t
sources: {osm: {type: osm, path: x.osm.pbf}}
segmenter: {engine: pairs, dictionary: d/pairs.dic, attributes: [name]}
layers:
  - id: place
    features:
      - source: osm
        geometry: point
        include_when: {place: true}
        names: openmaptiles
"#;
        let s = Schema::from_yaml(yaml, Path::new(".")).unwrap();
        assert_eq!(s.segmenter_engine.as_deref(), Some("pairs"));
        // Not waited for until a plugin provides it
        s.wait_ready().unwrap();
        let e = format!("{:#}", s.open_plugin_segmenter(&[]).unwrap_err());
        assert!(e.contains("unknown engine 'pairs'"), "{e}");
        let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(PairsPlugin)];
        assert!(s.open_plugin_segmenter(&plugins).unwrap());
        s.wait_ready().unwrap();
        // Provided once
        assert!(!s.open_plugin_segmenter(&plugins).unwrap());
        let seg = s.joins.segmenter.as_ref().unwrap();
        assert_eq!(seg.get().unwrap().readings_info(), (0, 7));
        let out = feed(
            &s.plugin(),
            "osm",
            ElementKind::Node,
            1,
            &[("place", "city"), ("name", "札幌中央病院")],
            Geometry::Point(vec![[0.5, 0.5]]),
        );
        let zw = |s: &str| Value::from(s.replace('/', "\u{200B}"));
        assert_eq!(attr(&out[0], "name"), Some(&zw("札幌/中央/病院")));
        // Built-in engines need a dictionary
        let e = format!(
            "{:#}",
            Schema::from_yaml(
                &yaml.replace("engine: pairs, dictionary: d/pairs.dic", "engine: sudachi"),
                Path::new(".")
            )
            .unwrap_err()
        );
        assert!(e.contains("engine sudachi needs a dictionary"), "{e}");
    }

    #[cfg(not(feature = "lindera"))]
    #[test]
    fn lindera_needs_the_feature() {
        let yaml = r#"
name: t
sources: {osm: {type: osm, path: x.osm.pbf}}
segmenter: {engine: lindera, dictionary: d/ipadic}
layers: []
"#;
        let e = format!("{:#}", Schema::from_yaml(yaml, Path::new(".")).unwrap_err());
        assert!(e.contains("'lindera' feature"), "{e}");
    }

    #[test]
    fn zoom_mistakes() {
        let yaml = "
name: t
maxzoom: 14
sources:
  osm: {path: a.osm.pbf}
layers:
  - id: poi
    LAYER
    features:
      - {source: osm, geometry: point, include_when: {amenity: true}FEAT}
";
        let parse = |layer: &str, feat: &str| {
            let y = yaml.replace("LAYER", layer).replace("FEAT", feat);
            Schema::from_yaml(&y, Path::new(".")).map_err(|e| format!("{e:#}"))
        };
        let warnings = |layer: &str, feat: &str| parse(layer, feat).unwrap().warnings.join("\n");
        assert_eq!(warnings("", ", min_zoom: 3, max_zoom: 5"), "");
        let w = warnings("", ", min_zoom: 12, max_zoom: 5");
        assert!(
            w.contains("feature #1: min_zoom 12 is above max_zoom 5"),
            "{w}"
        );
        let w = warnings("", ", min_zoom: 15");
        assert!(w.contains("never appears"), "{w}");
        // Zooms from value expressions are not warned about (they vary per feature)
        assert_eq!(
            warnings(
                "",
                ", min_zoom: {match: [{when: {amenity: cafe}, value: 20}], default: 5}"
            ),
            ""
        );
        let e = parse("min_zoom: 12\n    max_zoom: 5", "").unwrap_err();
        assert!(
            e.contains("layer 'poi': min_zoom 12 is above max_zoom 5"),
            "{e}"
        );
        let e = parse("label_grid: {size: 10, limit: -2}", "").unwrap_err();
        assert!(e.contains("label_grid.limit: must be 0 or more"), "{e}");
        let e = parse("merge_polygons: {nearby: -3}", "").unwrap_err();
        assert!(
            e.contains("merge_polygons.nearby: must be 0 or more"),
            "{e}"
        );
    }

    #[test]
    fn widths_cannot_be_negative() {
        let yaml = "
name: t
sources:
  osm: {path: a.osm.pbf}
layers:
  - id: roads
    features:
      - {source: osm, geometry: line, buffer: BUF}
    merge_lines: {drop_short: all, trim_buffer: TRIM}
";
        let parse = |buf: &str, trim: &str| {
            let y = yaml.replace("BUF", buf).replace("TRIM", trim);
            Schema::from_yaml(&y, Path::new(".")).map_err(|e| format!("{e:#}"))
        };
        assert!(parse("0", "0").is_ok());
        assert!(parse("{7: 16, default: 4}", "8").is_ok());
        let e = parse("-1", "0").unwrap_err();
        assert!(e.contains("buffer: must be 0 or more, got -1"), "{e}");
        let e = parse("{7: -2, default: 4}", "0").unwrap_err();
        assert!(e.contains("got -2"), "{e}");
        let e = parse("4", "-3").unwrap_err();
        assert!(e.contains("trim_buffer must be 0 or more, got -3"), "{e}");
    }

    #[test]
    fn romanize() {
        let dir = tempfile::tempdir().unwrap();
        let (dic, cfg) = planetore_text::test_support::tiny_dictionary(dir.path());
        std::fs::write(
            dir.path().join("readings.tsv"),
            "# name\treading\tcount\n大通公園\tおおどおりこうえん\t3\n",
        )
        .unwrap();
        let yaml = format!(
            r#"
name: t
sources: {{osm: {{type: osm, path: x.osm.pbf}}}}
segmenter:
  dictionary: {}
  config: {}
  readings: [readings.tsv, none.tsv]
  layers: [place]
  romanize: {{long_vowels: omit}}
layers:
  - id: place
    features:
      - source: osm
        geometry: point
        include_when: {{place: true}}
        names: openmaptiles
        attributes:
          rm: ${{romanize(name)}}
          rm2: ${{romanize(name, tag('yomi'))}}
  - id: poi
    features:
      - source: osm
        geometry: point
        include_when: {{amenity: true}}
        names: openmaptiles
"#,
            dic.display(),
            cfg.display()
        );
        let s = Schema::from_yaml(&yaml, dir.path()).unwrap();
        assert!(
            s.warnings.iter().any(|w| w.contains("none.tsv")),
            "{:?}",
            s.warnings
        );
        let p = s.plugin();
        let pt = Geometry::Point(vec![[0.5, 0.5]]);
        let tags = [
            ("place", "city"),
            ("name", "札幌中央病院"),
            ("yomi", "さっぽろちゅうおうびょういん"),
        ];
        let out = feed(&p, "osm", ElementKind::Node, 1, &tags, pt.clone());
        assert_eq!(
            attr(&out[0], "name:latin"),
            Some(&Value::from("Sapporo Chuo Byoin"))
        );
        assert_eq!(
            attr(&out[0], "name_int"),
            Some(&Value::from("Sapporo Chuo Byoin"))
        );
        // name_en stays as name, as in OMT
        assert_eq!(attr(&out[0], "name_en"), Some(&Value::from("札幌中央病院")));
        assert_eq!(
            attr(&out[0], "rm"),
            Some(&Value::from("Sapporo Chuo Byoin"))
        );
        assert_eq!(
            attr(&out[0], "rm2"),
            Some(&Value::from("Sapporo Chuo Byoin"))
        );
        // Reading tags, then the readings dictionary (exact name match)
        let tags = [("place", "city"), ("name", "大通公園")];
        let out = feed(&p, "osm", ElementKind::Node, 2, &tags, pt.clone());
        assert_eq!(
            attr(&out[0], "name:latin"),
            Some(&Value::from("Odori Koen"))
        );
        let tags = [
            ("place", "city"),
            ("name", "札幌"),
            ("name:ja-Hira", "さつほろ"),
        ];
        let out = feed(&p, "osm", ElementKind::Node, 3, &tags, pt.clone());
        assert_eq!(attr(&out[0], "name:latin"), Some(&Value::from("Satsuhoro")));
        // A Latin name is used if present
        let tags = [
            ("place", "city"),
            ("name", "札幌"),
            ("name:en", "Sapporo City"),
        ];
        let out = feed(&p, "osm", ElementKind::Node, 4, &tags, pt.clone());
        assert_eq!(
            attr(&out[0], "name:latin"),
            Some(&Value::from("Sapporo City"))
        );
        // Layers not in `layers` do not get names filled
        let tags = [("amenity", "hospital"), ("name", "札幌中央病院")];
        let out = feed(&p, "osm", ElementKind::Node, 5, &tags, pt);
        assert_eq!(attr(&out[0], "name:latin"), None);

        let e = format!(
            "{:#}",
            Schema::from_yaml(&yaml.replace("omit", "short"), dir.path()).unwrap_err()
        );
        assert!(e.contains("macron, double or omit"), "{e}");
    }

    #[test]
    fn collect_errors() {
        let err = |from: &str, to: &str| {
            let y = YAML.replacen(from, to, 1);
            assert_ne!(y, YAML, "{from}");
            format!("{:#}", Schema::from_yaml(&y, Path::new(".")).unwrap_err())
        };
        // agg in a rule without defer
        let e = err(
            "        defer: true\n        attributes:\n          rank",
            "        attributes:\n          rank",
        );
        assert!(e.contains("defer"), "{e}");
        let e = err(
            "    keys_from: {source: osm, when: {highway: motorway_junction, $kind: node}, key: \"${$coord}\"}\n",
            "",
        );
        assert!(e.contains("keys_from"), "{e}");
        let e = err("side('countries', 'left')", "side('stops', 'left')");
        assert!(e.contains("rings"), "{e}");
        let e = err("    reduce: max\n", "    reduce: maximum\n");
        assert!(e.contains("unknown reduce"), "{e}");
        let e = err("agg('lake_osm', ne_id)", "agg('nope', ne_id)");
        assert!(e.contains("unknown collect"), "{e}");
        let e = err("    relation: river\n", "    relation: rivers\n");
        assert!(e.contains("unknown relation"), "{e}");
    }
}

/// The bundled example schemas load (the OMT YAML version exercises expressions, joins and
/// post-processing)
#[cfg(test)]
mod example_schemas {
    use super::Schema;
    use std::path::Path;

    fn load(rel: &str) -> Schema {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(rel);
        Schema::from_path(&path).unwrap_or_else(|e| panic!("{rel}: {e:#}"))
    }

    #[test]
    fn openmaptiles_yaml() {
        let s = load("examples/openmaptiles-schema/openmaptiles.yaml");
        for name in [
            "water",
            "waterway",
            "landcover",
            "landuse",
            "mountain_peak",
            "park",
            "boundary",
            "aeroway",
            "transportation",
            "building",
            "water_name",
            "transportation_name",
            "place",
            "housenumber",
            "poi",
            "aerodrome_label",
        ] {
            assert!(s.layers.id(name).is_some(), "layer {name}");
        }
    }

    /// `extends` OMT and remove, replace and add layers
    #[test]
    fn extends_openmaptiles() {
        let omt = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/openmaptiles-schema/openmaptiles.yaml")
            .canonicalize()
            .unwrap();
        let base = Schema::from_path(&omt).unwrap();
        let dir = tempfile::tempdir().unwrap();
        // With nothing added, same as the base
        let same = dir.path().join("same.json");
        std::fs::write(
            &same,
            format!("{{extends: {:?}}}", omt.display().to_string()),
        )
        .unwrap();
        let s = Schema::from_path(&same).unwrap();
        assert_eq!(format!("{:?}", s.rules), format!("{:?}", base.rules));
        assert_eq!(format!("{:?}", s.sources), format!("{:?}", base.sources));
        assert_eq!(s.extends, std::slice::from_ref(&omt));

        let child = dir.path().join("child.yaml");
        std::fs::write(
            &child,
            format!(
                r#"
extends: {omt:?}
name: mine
remove_layers: [housenumber]
sources:
  shops: {{type: geojson, path: shops.geojson}}
layers:
  - id: poi
    features:
      - {{source: shops, geometry: point, attributes: {{class: shop}}}}
  - id: shops_area
    features:
      - {{source: osm, geometry: polygon, include_when: {{shop: true}}}}
"#,
                omt = omt.display().to_string()
            ),
        )
        .unwrap();
        let s = Schema::from_path(&child).unwrap();
        assert_eq!(s.name, "mine");
        assert_eq!(s.layers.len(), base.layers.len());
        assert!(s.layers.id("housenumber").is_none());
        assert!(s.layers.id("shops_area").is_some());
        // poi keeps the base's position; additions go last
        let names = |s: &Schema| s.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        let mut want = names(&base);
        want.retain(|n| n != "housenumber");
        want.push("shops_area".into());
        assert_eq!(names(&s), want);
        // Base relative paths resolve from the base; additions from this file
        assert_eq!(
            s.sources["osm"].path,
            omt.parent().unwrap().join("data/hokkaido-latest.osm.pbf")
        );
        assert_eq!(s.sources["shops"].path, dir.path().join("shops.geojson"));
        // Cycles are errors
        let a = dir.path().join("a.yaml");
        std::fs::write(&a, "extends: b.yaml").unwrap();
        std::fs::write(dir.path().join("b.yaml"), "extends: a.yaml").unwrap();
        let e = Schema::from_path(&a).unwrap_err();
        assert!(format!("{e:#}").contains("extends itself"), "{e:#}");
    }

    /// A schema given by a relative path does not get its location prefixed twice to base paths
    #[test]
    fn extends_from_a_relative_path() {
        let tmp = tempfile::tempdir_in(".").unwrap();
        let name = tmp.path().file_name().unwrap();
        let dir = Path::new(name).join("base");
        std::fs::create_dir_all(tmp.path().join("base")).unwrap();
        std::fs::write(
            tmp.path().join("base/schema.yaml"),
            "name: b\nsources: {osm: {path: data/a.osm.pbf}}\nlayers: [{id: x, features: [{source: osm, geometry: point}]}]",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("base/ext.yaml"),
            "extends: schema.yaml\nsources: {extra: {path: data/extra.zip}}\nlayers: [{id: y, features: [{source: extra, geometry: line}]}]",
        )
        .unwrap();
        let s = Schema::from_path(&dir.join("ext.yaml")).unwrap();
        assert_eq!(s.sources["osm"].path, dir.join("data/a.osm.pbf"));
        assert_eq!(s.sources["extra"].path, dir.join("data/extra.zip"));
        assert!(s.layers.id("y").is_some());
        // Nested: a schema in a subdirectory extends a parent schema by relative path
        std::fs::create_dir(tmp.path().join("sub")).unwrap();
        let child = Path::new(name).join("sub/child.yaml");
        std::fs::write(
            &child,
            "extends: ../base/ext.yaml\nsources: {mine: {path: mine.geojson}}",
        )
        .unwrap();
        let s = Schema::from_path(&child).unwrap();
        let osm = &s.sources["osm"].path;
        assert_eq!(
            osm,
            &Path::new(name).join("sub/../base/data/a.osm.pbf"),
            "{}",
            osm.display()
        );
        assert!(
            osm.starts_with(Path::new(name).join("sub")),
            "{}",
            osm.display()
        );
        assert_eq!(
            s.sources["mine"].path,
            Path::new(name).join("sub/mine.geojson")
        );
        // WASM modules also resolve from the base
        std::fs::write(
            tmp.path().join("sub/base.yaml"),
            "name: t\nplugins: [{name: r, wasm: m.wasm}]\nlayers: []",
        )
        .unwrap();
        std::fs::write(tmp.path().join("top.yaml"), "extends: sub/base.yaml").unwrap();
        let s = Schema::from_path(&Path::new(name).join("top.yaml")).unwrap();
        assert_eq!(
            s.plugins[0].options["wasm"],
            Path::new(name).join("sub/m.wasm").display().to_string()
        );
    }

    /// Loading YAML converted to JSON gives the same result (numeric keys become strings in JSON)
    #[test]
    fn json_is_same_as_yaml() {
        use super::SchemaFormat;
        for rel in [
            "examples/openmaptiles-schema/openmaptiles.yaml",
            "examples/minimal/schema.yaml",
            "tests/fixtures/external/schema.yaml",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(rel);
            let text = std::fs::read_to_string(&path).unwrap();
            let mut v: yaml_serde::Value = yaml_serde::from_str(&text).unwrap();
            v.apply_merge().unwrap();
            let j: serde_json::Value =
                yaml_serde::from_str(&yaml_serde::to_string(&v).unwrap()).unwrap();
            let json = serde_json::to_string_pretty(&j).unwrap();
            let base = path.parent().unwrap();
            let a = Schema::from_text(&text, SchemaFormat::Yaml, base).unwrap();
            let b = Schema::from_text(&json, SchemaFormat::sniff(&json), base)
                .unwrap_or_else(|e| panic!("{rel}: {e:#}"));
            assert_eq!(format!("{:?}", a.rules), format!("{:?}", b.rules), "{rel}");
            assert_eq!(
                format!("{:?}", a.postprocess),
                format!("{:?}", b.postprocess),
                "{rel}"
            );
            assert_eq!(a.layers.len(), b.layers.len());
        }
    }

    /// The committed planetore.schema.json matches the current schema
    /// (regenerate with `cargo run -p planetore-cli -- json-schema -o planetore.schema.json`)
    #[test]
    fn committed_json_schema_is_current() {
        let now = serde_json::to_string_pretty(&Schema::json_schema()).unwrap() + "\n";
        let committed = include_str!("../../../planetore.schema.json");
        assert!(
            now == committed,
            "planetore.schema.json is stale: run `cargo run -p planetore-cli -- json-schema -o planetore.schema.json`"
        );
    }

    /// The JSON Schema covers the YAML keys
    #[test]
    fn json_schema_has_the_keys() {
        let s = Schema::json_schema();
        let text = serde_json::to_string(&s).unwrap();
        for key in [
            "sources",
            "joins",
            "relations",
            "collect",
            "layers",
            "plugins",
            "include_when",
            "for_each_relation",
            "defer",
            "merge_lines",
            "label_grid",
            "keys_from",
            "representative",
            "centroid_if_convex",
            "name_tags",
        ] {
            assert!(text.contains(&format!("\"{key}\"")), "{key}");
        }
    }

    /// JSON5: comments, trailing commas, unquoted keys, single quotes
    #[test]
    fn json5_schema() {
        use super::SchemaFormat;
        let text = r#"
// Roads only
{
  $schema: '../../planetore.schema.json',   // for editor completion (ignored when reading)
  name: 'roads',
  sources: {osm: {type: 'osm', path: 'data/x.osm.pbf'}},
  layers: [
    {
      id: 'transportation',
      features: [
        {
          source: 'osm',
          geometry: 'line',
          include_when: {highway: ['motorway', 'primary']},
          min_zoom: {match: [{when: {highway: 'motorway'}, value: 4}], default: 7},
          buffer: {'7': 16, default: 4},   /* zoom table keys are strings */
          attributes: {class: {tag: 'highway'}},
        },
      ],
    },
  ],
}
"#;
        assert_eq!(SchemaFormat::sniff(text), SchemaFormat::Json);
        let s = Schema::from_text(text, SchemaFormat::Json, Path::new("/x")).unwrap();
        assert_eq!(s.rules.len(), 1);
        assert_eq!(s.rules[0].buffer.at(7), 16.0);
        assert_eq!(s.rules[0].buffer.at(8), 4.0);
        assert_eq!(s.sources["osm"].path, Path::new("/x/data/x.osm.pbf"));
        assert_eq!(SchemaFormat::sniff("name: x\n"), SchemaFormat::Yaml);
        assert_eq!(
            SchemaFormat::from_path(Path::new("a/b.JSONC")),
            SchemaFormat::Json
        );
        // Jsonnet is not read (it used to be, through an external command)
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonnet");
        std::fs::write(&p, "{name: 'x', layers: []}").unwrap();
        let e = format!("{:#}", Schema::from_path(&p).unwrap_err());
        assert!(e.contains("convert it to JSON"), "{e}");
    }

    #[test]
    fn other_examples() {
        load("examples/minimal/schema.yaml");
        load("examples/openmaptiles-plugin/schema.yaml");
    }
}
