//! planetore command line
//!
//! ```text
//! planetore build examples/minimal/schema.yaml -o hokkaido-roads.pmtiles
//! planetore inspect hokkaido-roads.pmtiles
//! planetore inspect hokkaido-roads.pmtiles --tile 14/14552/5961
//! planetore build examples/minimal/schema.yaml -o part1.pmtiles --part 1/2   # build in parts
//! planetore build examples/minimal/schema.yaml -o part2.pmtiles --part 2/2
//! planetore merge part1.pmtiles part2.pmtiles -o hokkaido-roads.pmtiles      # merge them
//! planetore convert hokkaido-roads.pmtiles hokkaido-roads.mbtiles           # change format
//! planetore check examples/minimal/schema.yaml                               # validate schema
//! planetore json-schema -o planetore.schema.json                             # editor completion
//! planetore readings data/hokkaido.osm.pbf -o data/readings.tsv              # extract name readings
//! ```

mod check;
mod diskspace;
mod download;
mod dump;
mod explain;
mod http;
mod outputs;
mod remote;
mod serve;
mod stats;
mod stylecheck;
mod tile;
mod validate;
mod watch;
mod wikidata;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use planetore_core::pmtiles::{TileCompression, TileType};
use planetore_core::{BuildOptions, GeometryType, Pipeline, Plugin, Source, TileCoord};
use planetore_schema::{Bounds, Schema, parse_bounds};
use planetore_sources::NodeStoreChoice;

// Geometry Vecs are allocated and freed a lot; glibc malloc took ~10% of CPU time, hence mimalloc.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Set when logs are emitted as JSON lines, so plain-text summaries also go through the logger.
static JSON_LOGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Parser)]
#[command(
    name = "planetore",
    version = env!("PLANETORE_VERSION"),
    about = "Build PMTiles from OSM PBF and external data according to a schema"
)]
struct Cli {
    /// Log level (error / warn / info / debug / trace). Default: RUST_LOG, or info
    #[arg(long, global = true, env = "PLANETORE_LOG_LEVEL", value_name = "LEVEL")]
    log_level: Option<String>,
    /// Log format: plain (human-readable) or json (one JSON object per line, for container log
    /// collectors)
    #[arg(
        long,
        global = true,
        env = "PLANETORE_LOG_FORMAT",
        value_name = "plain|json",
        value_parser = ["plain", "json"],
        default_value = "plain"
    )]
    log_format: String,
    #[command(subcommand)]
    command: Command,
}

// Built only once, so large variants are not boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Build PMTiles according to a schema
    Build(BuildArgs),
    /// Tile vector files (GeoJSON, TopoJSON, FlatGeobuf, GeoPackage, Shapefile, GeoParquet, KML, GPX,
    /// OSM, ...) directly without writing a schema. All attributes are kept
    Tile(TileArgs),
    /// Show the contents of a PMTiles file
    Inspect(InspectArgs),
    /// Compare two PMTiles per layer and zoom (feature count, line length, polygon area, bytes)
    Compare(CompareArgs),
    /// Merge part files made with `build --part` into one PMTiles
    Merge(MergeArgs),
    /// Join separately built tilesets by putting the layers of same-coordinate tiles side by side
    /// (like tippecanoe's tile-join). For layers with the same name, the later file wins
    Join(JoinArgs),
    /// Convert between PMTiles, MBTiles and `{z}/{x}/{y}.pbf` directories (format from the output
    /// extension)
    Convert(ConvertArgs),
    /// Validate a schema and list its sources, layers, attributes etc. (builds no tiles)
    Check(CheckArgs),
    /// Check that the source-layers, attributes and values a style (MapLibre JSON) uses exist in the
    /// output tiles
    CheckStyle(CheckStyleArgs),
    /// Check that output tiles follow the MVT spec (decoding, ring winding, short lines and rings,
    /// self-intersections, ...)
    Validate(ValidateArgs),
    /// Remove layers and attributes a style does not use from the tiles (geometry is unchanged)
    Prune(PruneArgs),
    /// Extract part of a tileset by area (rectangle or polygon) and zoom (tile contents unchanged)
    Extract(ExtractArgs),
    /// Print the JSON Schema of the schema (for editor completion and validation)
    JsonSchema(JsonSchemaArgs),
    /// Extract pairs of names and human-entered readings (name:ja-Hira etc.) from an OSM PBF
    /// (passed to the schema's `segmenter: {readings: [...]}`, romanization and line-break candidates
    /// use the human readings)
    Readings(ReadingsArgs),
    /// Fetch translations of names for OSM `wikidata` tags from Wikidata and write the file read by
    /// `build --wikidata` (same format as Planetiler's `wikidata_names.json`)
    Wikidata(wikidata::WikidataArgs),
    /// Download a dictionary for the schema's `segmenter:` (`build --download` does this for a
    /// schema with `segmenter: {download: NAME}`), or list them
    #[command(subcommand)]
    Dict(DictCommand),
    /// Serve PMTiles / MBTiles from a local HTTP server and view them in a browser (MapLibre)
    Serve(ServeArgs),
    /// Print a shell completion script (e.g. `planetore completions bash >
    /// ~/.local/share/bash-completion/completions/planetore`)
    Completions(CompletionsArgs),
    /// Check the runtime environment (CPU, memory / cgroup limits, temp and output directories,
    /// free space) for running in a container
    Doctor(DoctorArgs),
}

#[derive(clap::Args)]
struct CompletionsArgs {
    /// Shell (bash / zsh / fish / elvish / powershell)
    shell: clap_complete::Shell,
}

#[derive(clap::Args)]
struct DoctorArgs {
    /// Directory for temporary files (default: --tmp-dir / PLANETORE_TMP_DIR / system temp)
    #[arg(long, env = "PLANETORE_TMP_DIR", default_value_os_t = std::env::temp_dir())]
    tmp_dir: PathBuf,
    /// Directory where outputs will be written (default: current directory)
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct ServeArgs {
    /// PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory (reopened on the next request when rebuilt).
    /// An `https://...` PMTiles URL is served via per-tile range requests
    file: PathBuf,
    /// Port to listen on (0 picks a free one)
    #[arg(long, default_value_t = 8080)]
    port: u16,
    /// Address to listen on
    #[arg(long, default_value = "127.0.0.1")]
    bind: String,
    /// Style to use (JSON, may be an `https://...` URL). Its vector sources are pointed at this
    /// server. If omitted, a style coloring each layer differently is generated
    #[arg(long)]
    style: Option<PathBuf>,
    /// Vector sources of `--style` to point at this server (comma-separated; all if omitted)
    #[arg(long, value_delimiter = ',', requires = "style")]
    style_source: Vec<String>,
    /// Another tileset shown side by side for comparison (synced movement; clicks show attributes of
    /// both). A served PMTiles URL also works (to compare against a rebuild)
    #[arg(long, value_name = "FILE")]
    compare: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ReadingsArgs {
    /// OSM PBF or schema. For a schema, its OSM PBF is read, and without `-o` the output goes to the
    /// first file of the schema's `segmenter: {readings: [...]}`
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Output TSV (name, reading, count)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Override schema source paths (same as build)
    #[arg(long = "source", value_name = "NAME=PATH")]
    sources: Vec<String>,
    /// Values for schema arguments (`args:`) (same as build)
    #[arg(long = "arg", value_name = "NAME=VALUE")]
    args: Vec<String>,
    /// Name tags, searched in this order (default name:ja, name)
    #[arg(long = "name-tag")]
    name_tags: Vec<String>,
    /// Reading tags, searched in this order (default name:ja-Hira, name:ja-Kana, name:ja_kana)
    #[arg(long = "reading-tag")]
    reading_tags: Vec<String>,
}

#[derive(clap::Args)]
struct CheckArgs {
    /// Schema (same as build; `-` reads stdin)
    schema: PathBuf,
    /// Override source paths (same as build)
    #[arg(long = "source", value_name = "NAME=PATH")]
    sources: Vec<String>,
    /// Values for schema arguments (`args:`) (same as build)
    #[arg(long = "arg", value_name = "NAME=VALUE")]
    args: Vec<String>,
    /// Print the result (sources, layers and attribute types, warnings, problems) as JSON
    /// (exit code is still 1 on problems)
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct CheckStyleArgs {
    /// Style (JSON, may be an `https://...` URL)
    style: PathBuf,
    /// Output tiles (PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory). For an `https://...` PMTiles
    /// URL only the metadata is read via range requests (`--values` is unavailable)
    tiles: PathBuf,
    /// Vector source of the style to check (repeatable; all vector sources if omitted)
    #[arg(long = "source", value_name = "NAME")]
    sources: Vec<String>,
    /// Also check that values compared in filters and `match` occur at least once in the tiles (reads
    /// the tiles)
    #[arg(long)]
    values: bool,
    /// Zooms read by `--values` (`10`, `6..14` or `6-14`)
    #[arg(long, value_parser = parse_zoom_range, requires = "values")]
    zoom: Option<(u8, u8)>,
    /// Print the result as JSON (exit code is still 1 if something is missing)
    #[arg(long)]
    json: bool,
}

#[derive(clap::Subcommand)]
enum DictCommand {
    /// List the dictionaries that can be downloaded
    List,
    /// Download a dictionary, check its SHA-256 and unpack it
    Download {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(
            planetore_core::text::dictionaries::names()
        ))]
        name: String,
        /// Where to put it, as the schema's `segmenter: {dictionary: ...}` names it: the system.dic
        /// file for Sudachi, the directory for Lindera
        path: PathBuf,
    },
}

#[derive(clap::Args)]
struct JsonSchemaArgs {
    /// Output file (stdout if omitted)
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(clap::Args)]
struct CompareArgs {
    /// Base of the comparison (left): PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory
    /// (with `--tile`, an `https://...` PMTiles URL also works)
    a: PathBuf,
    /// Target of the comparison (right)
    b: PathBuf,
    /// Only these zooms (`10`, `6..10` or `6-10`)
    #[arg(long, value_parser = parse_zoom_range)]
    zoom: Option<(u8, u8)>,
    /// Also print rows with equal values
    #[arg(long)]
    all: bool,
    /// Decode tiles and compare their contents (layers sorted by name, attributes by key), counting
    /// tiles that differ
    #[arg(long)]
    tiles: bool,
    /// Compare the features of this tile and print those only on one side (`z/x/y` or `z/lon,lat`)
    #[arg(long, conflicts_with_all = ["tiles", "all", "zoom"])]
    tile: Option<String>,
    /// Layers compared with `--tile` (comma-separated)
    #[arg(long, value_delimiter = ',', requires = "tile")]
    layer: Vec<String>,
    /// Pair the differing features of `--tile` by ID, count them per combination of differing
    /// attributes (and geometry) and show examples (features only on one side get just a count and
    /// examples). For surveying differences between two tools or versions
    #[arg(long, requires = "tile")]
    by_id: bool,
    /// Number of examples per kind of difference for `--by-id`
    #[arg(long, default_value_t = 3, requires = "by_id")]
    examples: usize,
    /// Print the layer table (and `--tiles` result) as JSON
    #[arg(long, conflicts_with = "tile")]
    json: bool,
}

#[derive(clap::Args)]
struct ConvertArgs {
    /// PMTiles or MBTiles (detected from contents), or a `{z}/{x}/{y}.pbf` directory
    input: PathBuf,
    /// Output (MBTiles if the extension is `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends
    /// with `/`, otherwise PMTiles; `s3://` and `gs://` URLs also work)
    output: PathBuf,
    /// Tile compression (`gzip` / `none`). Default: same as input for PMTiles, otherwise gzip
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
    /// Tile format (`mvt` / `mlt`). Default: same as input. `mlt` converts MVT tiles to MapLibre Tile
    /// (`mvt` converts MLT back to MVT)
    #[arg(long, value_name = "mvt|mlt")]
    tile_type: Option<TileType>,
}

#[derive(clap::Args)]
struct MergeArgs {
    /// Part files
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`;
    /// `s3://` and `gs://` URLs also work)
    #[arg(short, long)]
    output: PathBuf,
    /// Tile compression (`gzip` / `none`). Default: same as the part files
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
}

#[derive(clap::Args)]
struct ValidateArgs {
    /// PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory
    file: PathBuf,
    /// Zooms to check (`14`, `10..14` or `10-14`)
    #[arg(long, value_parser = parse_zoom_range)]
    zoom: Option<(u8, u8)>,
    /// Also check that polygon ring edges do not intersect (slow)
    #[arg(long)]
    self_intersections: bool,
    /// Print the result as JSON (exit code is still 1 on errors)
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct ExtractArgs {
    /// Input tiles (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory)
    input: PathBuf,
    /// Output (MBTiles for `.mbtiles`, a directory if it ends with `/`)
    #[arg(short, long)]
    output: PathBuf,
    /// Lon/lat bounds `west,south,east,north`; tiles touching them are kept (also `--bbox`)
    #[arg(long, visible_alias = "bbox", value_parser = parse_bounds, allow_hyphen_values = true)]
    bounds: Option<Bounds>,
    /// Keep only tiles touching this polygon (Osmosis `.poly`, GeoJSON polygons, ...)
    #[arg(long)]
    polygon: Option<PathBuf>,
    /// Zooms to keep (`10`, `0..12` or `0-12`)
    #[arg(long, value_parser = parse_zoom_range)]
    zoom: Option<(u8, u8)>,
    /// Tile compression (`gzip` / `none`). Default: same as input
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
}

#[derive(clap::Args)]
struct PruneArgs {
    /// Input tiles (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory)
    input: PathBuf,
    /// Output (MBTiles for `.mbtiles`, a directory if it ends with `/`)
    #[arg(short, long)]
    output: PathBuf,
    /// Style that decides what to keep (JSON, may be an `https://...` URL). Only source-layers and
    /// attributes used by its layers are kept, and a layer is removed from tiles outside its
    /// minzoom/maxzoom
    #[arg(long)]
    style: PathBuf,
    /// Vector source of the style that uses these tiles (repeatable; all vector sources if omitted)
    #[arg(long = "source", value_name = "NAME")]
    sources: Vec<String>,
    /// Keep attributes (prune by layer and zoom only)
    #[arg(long)]
    keep_fields: bool,
    /// Do not prune by zoom
    #[arg(long)]
    all_zooms: bool,
    /// Tile compression (`gzip` / `none`). Default: same as input
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
}

#[derive(clap::Args)]
struct JoinArgs {
    /// Tilesets to join (PMTiles / MBTiles / `{z}/{x}/{y}.pbf` directory). For layers with the same
    /// name the later one wins and the earlier one is removed from every tile (merged with
    /// `--merge-layers`). With a single input, only renames and filters layers
    #[arg(required = true, num_args = 1..)]
    inputs: Vec<PathBuf>,
    /// Output (MBTiles for `.mbtiles`, a directory if it ends with `/`)
    #[arg(short, long)]
    output: PathBuf,
    /// Remove these layers (comma-separated; names after `--rename`)
    #[arg(long, value_delimiter = ',', value_name = "LAYERS")]
    exclude_layers: Vec<String>,
    /// Keep only these layers (comma-separated; names after `--rename`)
    #[arg(long, value_delimiter = ',', value_name = "LAYERS")]
    layers: Vec<String>,
    /// Rename layers (`OLD:NEW`; comma-separated or repeatable). Layers renamed to the same name
    /// are merged into one
    #[arg(long, value_delimiter = ',', value_name = "OLD:NEW")]
    rename: Vec<String>,
    /// Merge features of same-named layers into one layer instead of replacing (earlier file's
    /// features first)
    #[arg(long)]
    merge_layers: bool,
    /// Keep only these attributes (comma-separated; in every layer)
    #[arg(long, value_delimiter = ',', value_name = "ATTRS")]
    include_attrs: Vec<String>,
    /// Remove these attributes (comma-separated; in every layer)
    #[arg(long, value_delimiter = ',', value_name = "ATTRS")]
    exclude_attrs: Vec<String>,
    /// Do not write tiles below this zoom
    #[arg(long, value_name = "Z")]
    min_zoom: Option<u8>,
    /// Do not write tiles above this zoom
    #[arg(long, value_name = "Z")]
    max_zoom: Option<u8>,
    /// Tile compression (`gzip` / `none`). Default: same as the first file
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
}

#[derive(clap::Args)]
struct TileArgs {
    /// Input files (one layer per file, named after the file). `-` reads GeoJSON from stdin
    /// (FeatureCollection or one feature per line, e.g. piped from
    /// `ogr2ogr -f GeoJSONSeq /vsistdout/ ...`) into a layer named `stdin`
    #[arg(required_unless_present = "named_layers")]
    files: Vec<PathBuf>,
    /// File with an explicit layer name (`NAME:FILE`; repeatable; files with the same name share one
    /// layer; tippecanoe's `-L`)
    #[arg(short = 'L', long = "named-layer", value_name = "NAME:FILE")]
    named_layers: Vec<String>,
    /// Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`;
    /// `s3://` and `gs://` URLs also work). Not needed with `--print-schema` or `--save-schema`
    #[arg(short, long, required_unless_present_any = ["print_schema", "save_schema"])]
    output: Option<PathBuf>,
    /// Put all files into one layer with this name (tippecanoe's `-l`)
    #[arg(short = 'l', long)]
    layer: Option<String>,
    /// Tileset name (default: the layer name or the first file's name; tippecanoe's `-n`)
    #[arg(short = 'n', long)]
    name: Option<String>,
    /// Attribution in the metadata (tippecanoe's `-A`)
    #[arg(short = 'A', long)]
    attribution: Option<String>,
    /// Minimum zoom (tippecanoe's `-Z`)
    #[arg(short = 'Z', long, default_value_t = 0)]
    minzoom: u8,
    /// Maximum zoom. `g` guesses it from feature spacing (tippecanoe's `-z` and `-zg`; `g` reads
    /// the files one extra time)
    #[arg(short = 'z', long, default_value = "14", value_parser = parse_tile_max_zoom, value_name = "ZOOM|g")]
    maxzoom: TileMaxZoom,
    /// Output bounds (lon/lat west,south,east,north). Default: the whole world (tiles are only made
    /// where features exist)
    #[arg(long, visible_alias = "bbox", allow_hyphen_values = true)]
    bounds: Option<String>,
    /// Directory for temporary files
    #[arg(long, env = "PLANETORE_TMP_DIR", default_value_os_t = std::env::temp_dir())]
    tmp_dir: PathBuf,
    /// Number of threads (default: number of CPUs)
    #[arg(long, env = "PLANETORE_THREADS")]
    threads: Option<usize>,
    /// Tile compression (`gzip` / `none`)
    #[arg(long, default_value = "gzip", value_name = "gzip|none")]
    tile_compression: String,
    /// Tile format (`mvt` / `mlt`). `mlt` is MapLibre Tile (MapLibre GL JS 5.12 or later)
    #[arg(long, default_value = "mvt", value_name = "mvt|mlt")]
    tile_type: String,
    /// Progress log interval in seconds; 0 disables it
    #[arg(long, default_value_t = 10.0, value_name = "SECS")]
    progress_interval: f64,
    /// Maximum tile size (KiB after compression). Larger tiles are thinned to fit (not at max zoom)
    #[arg(long, default_value_t = 500, value_name = "KIB")]
    max_tile_size: u64,
    /// Do not thin features even in oversized tiles
    #[arg(long)]
    keep_all: bool,
    /// Instead of dropping lines and polygons smaller than 1 px (on a 256 px tile), keep them as
    /// 1 px segments/squares with probability proportional to length/area (total length and area
    /// are roughly preserved, so the distribution of small features like buildings stays visible at
    /// low zooms; tippecanoe's tiny polygon reduction; schema `keep_small: true`)
    #[arg(long)]
    keep_small: bool,
    /// Simplify adjacent polygons along aligned shared borders (no gaps or overlaps between them;
    /// tippecanoe's `--detect-shared-borders`; layer `shared_borders` in the schema)
    #[arg(long)]
    detect_shared_borders: bool,
    /// Store in attribute `point_density` the number of points (including itself) within a 16 px
    /// radius of each point (tippecanoe's `--calculate-feature-density`; layer `point_density`)
    #[arg(long)]
    point_density: bool,
    /// Simplify with Visvalingam-Whyatt instead of Douglas-Peucker (removes points whose triangle
    /// area is below the squared tolerance; tippecanoe's `--visvalingam`; layer
    /// `simplify_algorithm: visvalingam`)
    #[arg(long)]
    visvalingam: bool,
    /// Do not simplify at max zoom (tippecanoe's `--simplify-only-low-zooms`; rule
    /// `simplify_at_max_zoom: 0`)
    #[arg(long)]
    simplify_only_low_zooms: bool,
    /// Simplify lines while keeping points shared with other lines, such as intersections
    /// (tippecanoe's `--no-simplification-of-shared-nodes`; layer `shared_nodes`)
    #[arg(long)]
    no_simplification_of_shared_nodes: bool,
    /// Do not clip features; emit them whole into every tile they touch (tippecanoe's
    /// `--no-clipping`; layer `clip: false`)
    #[arg(long)]
    no_clipping: bool,
    /// Do not clip features; emit each only into the tile holding its first vertex, per zoom
    /// (tippecanoe's `--no-duplication`; layer `clip: single_tile`)
    #[arg(long, conflicts_with = "no_clipping")]
    no_duplication: bool,
    /// Reduce points clustered within 1 px to n^(1/GAMMA) of the cluster's n points (not at max zoom;
    /// tippecanoe's `-g`; layer `gamma`)
    #[arg(short = 'g', long, value_name = "GAMMA")]
    gamma: Option<f64>,
    /// With `--drop-rate`, keep this many times the points at each zoom and mark points that the
    /// 1x rate would keep with `retain_points_multiplier_first: true` (tippecanoe's
    /// `--retain-points-multiplier`; schema `drop_rate.retain_multiplier`)
    #[arg(long, value_name = "N", requires = "drop_rate")]
    retain_points_multiplier: Option<f64>,
    /// Sort features in a tile by this attribute, ascending (drawing order; `ATTR:desc` for
    /// descending; repeatable, earlier keys take precedence; numbers numerically, strings
    /// lexically, missing values last; tippecanoe's `--order-by`; layer `order_by`)
    #[arg(long, value_name = "ATTR")]
    order_by: Vec<String>,
    /// Sort features in a tile by this attribute, descending (compared after `--order-by` keys;
    /// tippecanoe's `--order-descending-by`)
    #[arg(long, value_name = "ATTR")]
    order_descending_by: Vec<String>,
    /// Sort features in a tile smallest first (lines by length, polygons by area; after attribute
    /// keys; tippecanoe's `--order-smallest-first`)
    #[arg(long, conflicts_with = "order_largest_first")]
    order_smallest_first: bool,
    /// Sort features in a tile largest first (tippecanoe's `--order-largest-first`)
    #[arg(long)]
    order_largest_first: bool,
    /// Maximum features per tile (tippecanoe's `--maximum-tile-features`; unlimited by default).
    /// Tiles over it are coalesced and thinned as for the size limit
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_tile_features: Option<u64>,
    /// When a tile is over the limit, first merge features with identical attributes into one
    /// multi-feature before thinning (geometry unchanged; also at max zoom; layer
    /// `coalesce_as_needed: true`)
    #[arg(long, conflicts_with_all = ["coalesce_densest_as_needed", "coalesce_fraction_as_needed", "coalesce_smallest_as_needed"])]
    coalesce_as_needed: bool,
    /// When a tile is over the limit, drop points, lines and polygons from the densest areas
    /// (default: points from dense areas, lines and polygons smallest first; layer
    /// `drop_as_needed: densest`)
    #[arg(long, conflicts_with_all = ["keep_all", "drop_fraction_as_needed", "drop_smallest_as_needed"])]
    drop_densest_as_needed: bool,
    /// When a tile is over the limit, drop a fixed fraction evenly regardless of location
    /// (`drop_as_needed: fraction`)
    #[arg(long, conflicts_with_all = ["keep_all", "drop_smallest_as_needed"])]
    drop_fraction_as_needed: bool,
    /// When a tile is over the limit, drop the shortest lines and smallest polygons first (points
    /// by fraction; `drop_as_needed: smallest`)
    #[arg(long, conflicts_with = "keep_all")]
    drop_smallest_as_needed: bool,
    /// When a tile is over the limit, instead of dropping features in dense areas, merge them into
    /// the geometry of a nearby kept feature (attributes of the kept one; layer
    /// `coalesce_as_needed: densest`)
    #[arg(long, conflicts_with_all = ["coalesce_fraction_as_needed", "coalesce_smallest_as_needed"])]
    coalesce_densest_as_needed: bool,
    /// Like `--coalesce-densest-as-needed`, but merges a fixed fraction of features
    /// (`coalesce_as_needed: fraction`)
    #[arg(long, conflicts_with = "coalesce_smallest_as_needed")]
    coalesce_fraction_as_needed: bool,
    /// Like `--coalesce-densest-as-needed`, but merges shortest lines and smallest polygons first
    /// (`coalesce_as_needed: smallest`)
    #[arg(long)]
    coalesce_smallest_as_needed: bool,
    /// Fail if a tile is still over the limit after coalescing and thinning (default: write it
    /// and warn)
    #[arg(long)]
    fail_on_oversize: bool,
    /// If max-zoom tiles are over the limit, rebuild with the max zoom raised by one each time (up to
    /// z20; tippecanoe's `--extend-zooms-if-still-dropping`)
    #[arg(long)]
    extend_zooms_if_still_dropping: bool,
    /// Add `tilestats` to the metadata (per-layer feature counts, geometry, attribute value samples
    /// and ranges; same format as tippecanoe)
    #[arg(long)]
    tilestats: bool,
    /// Number of attributes in tilestats (default 1000; implies `--tilestats`)
    #[arg(long, value_name = "N")]
    tilestats_attributes_limit: Option<u64>,
    /// Number of distinct values counted in tilestats (default 1000)
    #[arg(long, value_name = "N")]
    tilestats_sample_values_limit: Option<u64>,
    /// Number of sample values in tilestats (default 100)
    #[arg(long, value_name = "N")]
    tilestats_values_limit: Option<u64>,
    /// Input CRS (`EPSG:6677`, a proj4 string, ...). Used when the file has no CRS, and overrides
    /// one if it does
    #[arg(long, value_name = "CRS")]
    crs: Option<String>,
    /// Distance within which nearby points are merged into one (px on a 256 px tile). The count goes
    /// into `point_count`. Not applied at max zoom
    #[arg(long, value_name = "PX")]
    cluster: Option<f64>,
    /// How to aggregate values of points merged by `--cluster` (`NAME:OP`, OP is `sum` / `mean` /
    /// `min` / `max` / `comma`; comma-separated or repeatable; tippecanoe's `--accumulate-attribute`)
    #[arg(
        long = "accumulate-attribute",
        value_delimiter = ',',
        value_name = "NAME:OP"
    )]
    accumulate_attributes: Vec<String>,
    /// Thin points at low zooms: each zoom below `--base-zoom` keeps `1 / RATE` of the points
    /// (tippecanoe's `-r`; tippecanoe defaults to 2.5, planetore does not thin unless given)
    #[arg(short = 'r', long, value_name = "RATE")]
    drop_rate: Option<f64>,
    /// With `--drop-rate`, keep all points at and above this zoom (default: max zoom;
    /// tippecanoe's `-B`)
    #[arg(short = 'B', long, value_name = "ZOOM")]
    base_zoom: Option<u8>,
    /// Put features into a layer named by this attribute's value (features without it go to the usual
    /// layer; OSM is not split). `tippecanoe.layer` reads GeoJSON's per-feature
    /// `{"tippecanoe": {"layer": ...}}`
    #[arg(long, value_name = "ATTR")]
    layer_from_attribute: Option<String>,
    /// Build external feature IDs from the index within the file (or GeoJSON `id`) and the file
    /// index. The default ID is the in-file index, which collides with features of other files put
    /// into one layer with `-l` etc. (MapLibre feature-state distinguishes IDs per layer;
    /// tippecanoe's `--generate-ids`)
    #[arg(long, conflicts_with = "id_attribute")]
    generate_ids: bool,
    /// With `--drop-rate`, thin lines too (positioned at their bbox center; tippecanoe's
    /// `--drop-lines`)
    #[arg(long, requires = "drop_rate")]
    drop_lines: bool,
    /// With `--drop-rate`, thin polygons too (tippecanoe's `--drop-polygons`)
    #[arg(long, requires = "drop_rate")]
    drop_polygons: bool,
    /// Simplification tolerance for lines and polygons (px on a 256 px tile; default 0.1, at most
    /// 0.0625 at max zoom). 0 disables simplification (tippecanoe's `-S`)
    #[arg(long, short = 'S', value_name = "PX")]
    simplification: Option<f64>,
    /// Buffer kept outside the tile (px on a 256 px tile; default 4; tippecanoe's `-b`, whose
    /// default is 5)
    #[arg(long, short = 'b', value_name = "PX")]
    buffer: Option<f64>,
    /// Attributes to keep (comma-separated; `*` and `?` wildcards; all if omitted)
    #[arg(short = 'y', long, value_delimiter = ',', value_name = "ATTRS")]
    include: Vec<String>,
    /// Attributes to remove (comma-separated; `*` and `?` wildcards)
    #[arg(short = 'x', long, value_delimiter = ',', value_name = "ATTRS")]
    exclude: Vec<String>,
    /// Set attribute types (`NAME:TYPE`, TYPE is `string` / `int` / `float` / `bool`;
    /// comma-separated or repeatable; `*` and `?` wildcards in NAME). Values that cannot be converted
    /// are dropped (tippecanoe's `-T`)
    #[arg(
        short = 'T',
        long = "attribute-type",
        value_delimiter = ',',
        value_name = "NAME:TYPE"
    )]
    attribute_types: Vec<String>,
    /// Use this attribute's value as the feature ID (integer-like values only, including strings
    /// like `"123"`). Otherwise the source ID is used (tippecanoe's `--use-attribute-for-id`)
    #[arg(long, value_name = "NAME")]
    id_attribute: Option<String>,
    /// Emit only features for which this expression is true (schema `${...}` expression, e.g.
    /// `rank <= 3`, `kind == 'park' and has(name)`; tippecanoe's `-j`)
    #[arg(long = "where", value_name = "EXPR")]
    filter: Option<String>,
    /// Print the assembled schema (YAML) instead of building tiles, as a starting point to edit and
    /// pass to `planetore build`. File paths are relative to the current directory (assumes the
    /// schema is saved there)
    #[arg(long)]
    print_schema: bool,
    /// Write the assembled schema (YAML) to this file, with file paths relative to its location.
    /// Tiles are also built if `-o` is given
    #[arg(long, value_name = "FILE", conflicts_with = "print_schema")]
    save_schema: Option<PathBuf>,
}

#[derive(clap::Args, Clone)]
struct BuildArgs {
    /// Schema (YAML / JSON / JSONC / JSON5, by extension). `-` reads stdin (JSON or YAML
    /// detected from contents; relative source paths resolve from the current directory)
    schema: PathBuf,
    /// Output PMTiles (MBTiles for `.mbtiles`, a `{z}/{x}/{y}.pbf` directory if it ends with `/`;
    /// `s3://` and `gs://` URLs also work). Default: the schema's `output: {path: ...}`
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Override a source path (e.g. --source osm=data/hokkaido.osm.pbf)
    #[arg(long = "source", value_name = "NAME=PATH")]
    sources: Vec<String>,
    /// Value for a schema argument (`args:`) (e.g. --arg area=kyushu)
    #[arg(long = "arg", value_name = "NAME=VALUE")]
    args: Vec<String>,
    /// Use a Geofabrik extract as the schema's OSM source (`hokkaido`, `japan`, `monaco`, ...;
    /// `planet` for the whole planet). Downloads `NAME-latest.osm.pbf` into the source's directory
    /// if missing (Planetiler's `--area`)
    #[arg(long, value_name = "NAME")]
    area: Option<String>,
    /// Download missing source files from the schema's `url`
    #[arg(long, env = "PLANETORE_DOWNLOAD")]
    download: bool,
    /// Download missing source files (and dictionary) and exit without building (for a separate
    /// fetch step in a container)
    #[arg(long, env = "PLANETORE_DOWNLOAD_ONLY")]
    download_only: bool,
    /// Never use the network: fail if a source file is missing or a source is a URL (for
    /// air-gapped containers; cannot be combined with --download)
    #[arg(long, env = "PLANETORE_OFFLINE")]
    offline: bool,
    /// Validate the schema and inputs, report what would be built (sources, layers, zooms, missing
    /// files, estimated disk use) and exit without downloading or writing tiles
    #[arg(long, env = "PLANETORE_DRY_RUN")]
    dry_run: bool,
    /// Omit layers with no features from the metadata (vector_layers), as Planetiler does (`tile`
    /// always does this)
    #[arg(long)]
    omit_empty_layers: bool,
    /// Wikidata name translations (made by `planetore wikidata`; Planetiler's
    /// `wikidata_names.json` also works). Fills `name:xx` missing from tags using translations of
    /// the OSM `wikidata` tag (name_en etc. are unchanged)
    #[arg(long, value_name = "FILE")]
    wikidata: Option<PathBuf>,
    /// Directory for temporary files (local NVMe recommended)
    #[arg(long, env = "PLANETORE_TMP_DIR", default_value_os_t = std::env::temp_dir())]
    tmp_dir: PathBuf,
    /// Size of one external sort chunk (e.g. 512M, 2G, 1.5GiB). About twice this is held in memory
    /// (three times while the memory has room for many more).
    /// `auto` uses 1/8 of free memory (64M to 1G)
    #[arg(long, env = "PLANETORE_SORT_CHUNK_SIZE", default_value = "auto", value_parser = parse_chunk_size)]
    sort_chunk_size: usize,
    /// Sorted chunks kept in memory instead of temporary files, in all (e.g. 8G; 0 writes every
    /// chunk to a file). `auto` keeps each chunk while the available memory, less the node store's
    /// page cache and an eighth of all memory, has room for it (where the available memory is
    /// unknown, as on macOS, up to a quarter of all memory)
    #[arg(long, env = "PLANETORE_SORT_MEMORY", default_value = "auto", value_parser = parse_memory_size)]
    // Spelled out so that clap takes the parser's `Option` as the value (`auto` is `None`).
    sort_memory: std::option::Option<u64>,
    /// Records of tile batches read ahead of writing, in all (e.g. 4G). Tiles are written in order,
    /// so more lets threads run further past a slow tile, holding more in memory. `auto` is 16 MiB
    /// per thread, at least 256 MiB
    #[arg(long, env = "PLANETORE_ENCODE_MEMORY", default_value = "auto", value_parser = parse_memory_size)]
    encode_memory: std::option::Option<u64>,
    /// Number of threads (default: number of CPUs)
    #[arg(long, env = "PLANETORE_THREADS")]
    threads: Option<usize>,
    /// How node coordinates are stored (auto / packed / sorted / sparse)
    #[arg(long, default_value = "auto")]
    node_store: NodeStoreChoice,
    /// Override the minimum zoom
    #[arg(long)]
    minzoom: Option<u8>,
    /// Override the maximum zoom
    #[arg(long)]
    maxzoom: Option<u8>,
    /// Output bounds (lon/lat west,south,east,north; e.g. --bounds 139.5,35.5,140.0,35.9).
    /// Default: the schema's `output: {bounds: ...}`, else the OSM PBF header bounds, else the extent
    /// of all features. `world` for the whole world
    #[arg(long, env = "PLANETORE_BOUNDS", visible_alias = "bbox", value_parser = parse_bounds, allow_hyphen_values = true)]
    bounds: Option<Bounds>,
    /// Only emit tiles touching this polygon (Osmosis .poly or a vector file such as GeoJSON). For a
    /// Geofabrik extract, pass the .poly of the same name to skip tiles outside the extract
    #[arg(long, value_name = "FILE")]
    polygon: Option<PathBuf>,
    /// Build only part K (from 1) of N (e.g. --part 2/4). Tiles of each zoom are split in Hilbert
    /// order into blocks the size of one z10 tile, dealt out to parts in turn. Merge the part files
    /// with `planetore merge`
    #[arg(long, value_parser = parse_part)]
    part: Option<(u32, u32)>,
    /// Featurize only these features and show which rule or plugin emitted them to which layer, at
    /// which zooms and with which attributes (`w123` / `way/123` / `n1` / `r5`, or `123` for any
    /// type; comma-separated or repeatable). The output tiles contain only these features
    #[arg(long, value_delimiter = ',', value_name = "IDS")]
    explain: Vec<String>,
    /// Also write the final statistics as JSON
    #[arg(long)]
    stats_json: Option<PathBuf>,
    /// Build only these layers (comma-separated; for tuning a schema)
    #[arg(long, value_delimiter = ',', value_name = "LAYERS")]
    only_layers: Vec<String>,
    /// Skip these layers (comma-separated)
    #[arg(long, value_delimiter = ',', value_name = "LAYERS")]
    exclude_layers: Vec<String>,
    /// Progress log interval in seconds; 0 disables it
    #[arg(long, default_value_t = 10.0, value_name = "SECS")]
    progress_interval: f64,
    /// Tile compression (`gzip` / `none`; default gzip or the schema's
    /// `output: {tile_compression: ...}`). `none` is for hosts that cannot set `Content-Encoding`
    /// (MBTiles is gzip only)
    #[arg(long, value_name = "gzip|none")]
    tile_compression: Option<TileCompression>,
    /// Tile format (`mvt` / `mlt`; default mvt or the schema's `output: {tile_type: ...}`). `mlt` is
    /// MapLibre Tile (read by MapLibre GL JS 5.12+ with `"encoding": "mlt"` on the source).
    /// Tiles are encoded as MVT first, then converted
    #[arg(long, value_name = "mvt|mlt")]
    tile_type: Option<TileType>,
    /// Maximum tile size (KiB after compression; default 500 or the schema's
    /// `output: {max_tile_size: ...}`). Larger tiles are fitted by merging `coalesce_as_needed`
    /// layers and thinning `drop_as_needed` layers (not at max zoom for thinning)
    #[arg(long, value_name = "KIB")]
    max_tile_size: Option<u64>,
    /// Maximum features per tile (default unlimited or the schema's
    /// `output: {max_tile_features: ...}`). Tiles over it are handled as for the size limit: features of `coalesce_as_needed` layers are
    /// merged and those of `drop_as_needed` layers thinned
    #[arg(long, value_name = "N")]
    max_tile_features: Option<u64>,
    /// Fail if a tile is still over the limit (size or feature count) after coalescing and thinning
    /// (default: write it and warn; schema `output: {fail_on_oversize: true}`)
    #[arg(long)]
    fail_on_oversize: bool,
    /// Add `tilestats` to the metadata (Mapbox tilestats format: per-layer feature counts, geometry,
    /// attribute value samples and ranges). Counts features of max-zoom tiles (schema
    /// `output: {tilestats: true}`)
    #[arg(long)]
    tilestats: bool,
    /// Number of attributes in tilestats (default 1000; implies `--tilestats`; tippecanoe's
    /// `--tile-stats-attributes-limit`)
    #[arg(long, value_name = "N")]
    tilestats_attributes_limit: Option<u64>,
    /// Number of distinct values counted in tilestats (default 1000; `count` saturates here;
    /// `--tile-stats-sample-values-limit`)
    #[arg(long, value_name = "N")]
    tilestats_sample_values_limit: Option<u64>,
    /// Number of sample values in tilestats (default 100; `--tile-stats-values-limit`)
    #[arg(long, value_name = "N")]
    tilestats_values_limit: Option<u64>,
    /// After building, watch the schema (and files under its directory) and source files, and
    /// rebuild on every change (Ctrl-C to stop). With `planetore serve`, the map shows the new tiles
    /// after each save
    #[arg(long)]
    watch: bool,
    /// Skip building when the schema, every input file and every option that affects the output
    /// are unchanged since the previous build (state in the manifest file, `<output>.manifest.json`
    /// by default). When something changed, the changed inputs are logged before rebuilding
    #[arg(long)]
    incremental: bool,
    /// Write a build manifest (input fingerprints, options, output and statistics) to this file.
    /// Implied by `--incremental`; defaults to `<output>.manifest.json`
    #[arg(long, value_name = "FILE")]
    manifest: Option<PathBuf>,
    /// Re-hash every input when checking an incremental build, even if its size and modification
    /// time match the manifest (for volumes or archives whose mtimes are not reliable)
    #[arg(long, env = "PLANETORE_VERIFY_INPUTS")]
    verify_inputs: bool,
    /// Log a hint to use `--keep-small` if many small lines/polygons were dropped (set by `tile`)
    #[arg(long, hide = true)]
    hint_keep_small: bool,
}

#[derive(clap::Args)]
struct InspectArgs {
    /// PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory. For an `https://...` PMTiles URL, only the
    /// needed ranges are read (summary and `--tile`)
    file: PathBuf,
    /// Show the features of this tile as JSON (`z/x/y`, or `z/lon,lat` like `14/139.767,35.681` for
    /// the tile containing that point)
    #[arg(long)]
    tile: Option<String>,
    /// Print the `--tile` features as lon/lat GeoJSON (FeatureCollection) instead of tile
    /// coordinates, for overlaying in QGIS etc. Without `--tile`, prints features of all tiles at
    /// `--zoom` (default max zoom) as GeoJSONSeq (attribute `_tile` holds `z/x/y`; buffers overlap neighboring tiles)
    #[arg(long, conflicts_with_all = ["json", "attributes", "layers", "largest"])]
    geojson: bool,
    /// Layers shown by `--tile` / `--attributes` (comma-separated)
    #[arg(long, value_delimiter = ',')]
    layer: Vec<String>,
    /// Per layer attribute: type, feature count, distinct values, numeric range and frequent values
    /// (for writing styles). Zoom from `--zoom` (default max zoom)
    #[arg(long)]
    attributes: bool,
    /// Per layer and zoom: tile, feature and vertex counts, line length, polygon area (px) and bytes
    #[arg(long)]
    layers: bool,
    /// List the N largest tiles (compressed) with bytes per layer
    #[arg(long, value_name = "N")]
    largest: Option<usize>,
    /// Zooms for `--layers` / `--largest` / `--attributes` / `--geojson` without `--tile` (`10`,
    /// `6..10` or `6-10`)
    #[arg(long, value_parser = parse_zoom_range)]
    zoom: Option<(u8, u8)>,
    /// Print the summary, `--layers`, `--largest` and `--attributes` as JSON (for scripts; up to 20
    /// frequent values for `--attributes`)
    #[arg(long, conflicts_with = "tile")]
    json: bool,
}

/// Zoom range: `10`, `6..14` or `6-14` (inclusive).
fn parse_zoom_range(s: &str) -> Result<(u8, u8), String> {
    let bad = || format!("bad zoom '{s}': write one zoom (`10`) or a range (`6..14` or `6-14`)");
    let (lo, hi) = s
        .split_once("..")
        .or_else(|| s.split_once('-'))
        .unwrap_or((s, s));
    let p = |v: &str| v.trim().parse::<u8>().map_err(|_| bad());
    let (lo, hi) = (p(lo)?, p(hi)?);
    if lo > hi {
        return Err(format!("bad zoom range '{s}': {lo} is above {hi}"));
    }
    Ok((lo, hi))
}

fn parse_part(s: &str) -> Result<(u32, u32), String> {
    let (k, n) = s.split_once('/').ok_or("part must be K/N (e.g. 2/4)")?;
    let k: u32 = k.trim().parse().map_err(|e| format!("part: {e}"))?;
    let n: u32 = n.trim().parse().map_err(|e| format!("part: {e}"))?;
    if n == 0 || k == 0 || k > n {
        return Err(format!("bad part {s} (1 <= K <= N)"));
    }
    Ok((k - 1, n))
}

/// Bounds when `--bounds` is omitted: the union of source bounds (OSM PBF headers). For
/// `read_bounds: strict` sources, the lon/lat bounds converted to world coordinates.
fn strict_bounds_world(
    def: &planetore_schema::SourceDef,
    bounds: Option<[f64; 4]>,
) -> Option<[f64; 4]> {
    let strict = def.options.get("read_bounds").and_then(|v| v.as_str()) == Some("strict");
    let [w, s, e, n] = bounds.filter(|_| strict)?;
    let a = planetore_core::geom::lonlat_to_world(w, n);
    let b = planetore_core::geom::lonlat_to_world(e, s);
    Some([a[0], a[1], b[0], b[1]])
}

fn default_bounds(sources: &[Box<dyn Source>]) -> Result<Option<[f64; 4]>> {
    let mut out: Option<[f64; 4]> = None;
    for s in sources {
        if let Some(b) = s.bounds()? {
            log::info!(
                "bounds from source '{}': {:.4},{:.4},{:.4},{:.4} (--bounds world to build everything)",
                s.name(),
                b[0],
                b[1],
                b[2],
                b[3]
            );
            out = Some(match out {
                None => b,
                Some(a) => [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ],
            });
        }
    }
    Ok(out)
}

/// Build marker stored in `--part` files: FNV-1a hash of the schema file contents and the
/// command-line arguments that are the same for every part (excluding `--part`, output, temp
/// dir, thread count, ...).
fn build_id(schema: &std::path::Path) -> String {
    const SKIP: &[&str] = &[
        "--part",
        "-o",
        "--output",
        "--tmp-dir",
        "--threads",
        "--sort-chunk-size",
        "--progress-interval",
        "--node-store",
    ];
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for &x in b.iter().chain(&[0u8]) {
            h = (h ^ u64::from(x)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    if let Ok(text) = std::fs::read(schema) {
        eat(&text);
    }
    let mut args = std::env::args().skip(2);
    while let Some(a) = args.next() {
        let name = a.split('=').next().unwrap_or(&a);
        if SKIP.contains(&name) {
            if !a.contains('=') {
                args.next();
            }
            continue;
        }
        eat(a.as_bytes());
    }
    format!("{h:016x}")
}

/// Whether this looks like PMTiles, MBTiles (SQLite) or a tile directory (by leading bytes or
/// being a directory).
fn is_tileset(path: &std::path::Path) -> bool {
    use std::io::Read;
    if path.is_dir() {
        return true;
    }
    let mut head = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| head.starts_with(b"PMTiles") || head.starts_with(b"SQLite format 3\0"))
}

/// Errors if the output is the same file as an input: the output is written then renamed into
/// place, which would destroy the input PBF or tileset.
fn ensure_output_is_not_an_input<'a>(
    output: &std::path::Path,
    inputs: impl IntoIterator<Item = &'a std::path::Path>,
) -> Result<()> {
    outputs::check(&[("output", output)], inputs)
}

/// Restores the default SIGPIPE behavior (exit silently).
fn default_sigpipe() {
    #[cfg(unix)]
    // SAFETY: only resets the signal disposition, called before any other thread starts.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// Failed reads/writes of mmapped files (disk full while writing the sparse node store, a file
/// truncated while being read) crash with SIGBUS rather than an error. Print the likely cause
/// instead of dying silently, then exit with the default action.
fn explain_sigbus() {
    #[cfg(unix)]
    {
        extern "C" fn on_sigbus(_: libc::c_int) {
            const MSG: &[u8] = b"\nplanetore: bus error (SIGBUS) on a memory-mapped file: \
the disk for temporary files (--tmp-dir) is probably full, \
or a file was changed or truncated while it was being read\n";
            // SAFETY: all calls here are async-signal-safe.
            unsafe {
                libc::write(2, MSG.as_ptr().cast(), MSG.len());
                libc::signal(libc::SIGBUS, libc::SIG_DFL);
                // The signal is blocked inside the handler, so returning ends with the default
                // action.
                libc::raise(libc::SIGBUS);
            }
        }
        // SAFETY: only installs the handler, which calls async-signal-safe functions only.
        unsafe {
            libc::signal(
                libc::SIGBUS,
                on_sigbus as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
}

/// Initializes logging from `--log-level` / `--log-format` (or `PLANETORE_LOG_LEVEL` /
/// `PLANETORE_LOG_FORMAT`), falling back to `RUST_LOG` and then `info`.
fn init_logging(cli: &Cli) {
    let mut builder = env_logger::Builder::new();
    if let Some(level) = &cli.log_level {
        builder.parse_filters(level);
    } else {
        builder.parse_env(env_logger::Env::default().default_filter_or("info"));
    }
    if cli.log_format == "json" {
        JSON_LOGS.store(true, std::sync::atomic::Ordering::Relaxed);
        builder.format(|buf, record| {
            use std::io::Write as _;
            let ts = buf.timestamp();
            let msg = record.args().to_string();
            writeln!(
                buf,
                "{}",
                serde_json::json!({
                    "time": ts.to_string(),
                    "level": record.level().as_str().to_ascii_lowercase(),
                    "target": record.target(),
                    "message": msg,
                })
            )
        });
    } else {
        builder.format_timestamp_millis();
    }
    builder.init();
}

/// Sets up the rayon thread pool: `--threads` if given, otherwise the CPUs available to this
/// process capped by the cgroup CPU quota (containers).
fn configure_threads(threads: Option<usize>) -> Result<()> {
    let n = threads.unwrap_or_else(planetore_core::stats::effective_cpus);
    rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .build_global()
        .context("set up thread pool")?;
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_logging(&cli);
    #[cfg(feature = "cloud")]
    planetore_core::output::set_remote(Box::new(planetore_cloud::ObjectStorage::new()));
    // Commands that only print results exit silently when the reader closes early (`| head`): Rust
    // ignores SIGPIPE, so println! would panic on a broken pipe. Commands that write files keep the
    // default so they can remove temp files before stopping.
    if matches!(
        cli.command,
        Command::Inspect(_)
            | Command::Compare(_)
            | Command::Check(_)
            | Command::CheckStyle(_)
            | Command::Validate(_)
            | Command::JsonSchema(_)
            | Command::Doctor(_)
            | Command::Dict(DictCommand::List)
    ) {
        default_sigpipe();
    }
    explain_sigbus();
    // On Ctrl-C / SIGTERM, remove partial output and extracted zips before exiting (Drop does not
    // run when killed by a signal, and a planet build leaves tens of GB of temp files).
    if let Err(e) = ctrlc::set_handler(|| {
        // Always exit even if stderr's reader closed early (`2>&1 | head`): eprintln! would panic
        // there, killing only the handler thread and leaving the process running.
        use std::io::Write;
        for m in planetore_core::cleanup::remove_registered() {
            let _ = writeln!(std::io::stderr(), "\ninterrupted: {m}");
        }
        std::process::exit(130);
    }) {
        log::warn!("cannot handle Ctrl-C: {e}");
    }
    let threads = match &cli.command {
        Command::Build(a) => a.threads,
        Command::Tile(a) => a.threads,
        _ => None,
    };
    configure_threads(threads)?;
    match cli.command {
        Command::Build(args) => {
            if args.watch {
                build_watch(args)
            } else if args.download_only {
                download_only_build(args)
            } else {
                build(args).map(drop)
            }
        }
        Command::Tile(args) => tile(args),
        Command::Inspect(args) => inspect(args),
        Command::Compare(args) => compare(args),
        Command::Merge(args) => merge(args),
        Command::Join(args) => join(args),
        Command::Convert(args) => convert(args),
        Command::Check(args) => check_schema(args),
        Command::CheckStyle(args) => check_style(args),
        Command::Prune(args) => prune(args),
        Command::Extract(args) => extract(args),
        Command::Validate(args) => {
            let t = std::time::Instant::now();
            let r = planetore_core::mbtiles::open_as_pmtiles(&args.file)?;
            let report = validate::validate(&r, args.zoom, args.self_intersections)?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&report.json())?);
            } else {
                print!("{}", report.text());
            }
            log::info!("validated in {:.1}s", t.elapsed().as_secs_f64());
            if report.errors() > 0 {
                bail!("{} problems in the tiles", report.errors());
            }
            Ok(())
        }
        Command::Readings(args) => readings(args),
        Command::Wikidata(args) => wikidata::run(args),
        Command::Dict(c) => dict(c),
        Command::Completions(args) => {
            use clap::CommandFactory;
            let mut out = std::io::stdout().lock();
            clap_complete::generate(args.shell, &mut Cli::command(), "planetore", &mut out);
            std::io::Write::flush(&mut out)?;
            Ok(())
        }
        Command::Doctor(args) => doctor(args),
        Command::Serve(a) => serve::run(serve::Options {
            file: a.file,
            bind: a.bind,
            port: a.port,
            style: a.style,
            style_sources: a.style_source,
            compare: a.compare,
        }),
        Command::JsonSchema(args) => {
            let text = serde_json::to_string_pretty(&Schema::json_schema())? + "\n";
            match args.output {
                Some(p) => outputs::write_checked("output", &p, text.as_bytes(), &[], []),
                None => {
                    print!("{text}");
                    Ok(())
                }
            }
        }
    }
}

fn is_pbf(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pbf"))
}

/// Resolves the PBFs to read and the loaded schema from the `readings` / `wikidata` input (an
/// OSM PBF or a schema). For a schema, reads its source PBF (overridable with `--source`).
fn pbf_inputs(
    inputs: &[PathBuf],
    sources: &[String],
    args: &[String],
) -> Result<(Vec<PathBuf>, Vec<Schema>)> {
    let (mut pbfs, mut schemas) = (Vec::new(), Vec::new());
    for input in inputs {
        if is_pbf(input) {
            pbfs.push(input.clone());
            continue;
        }
        let mut schema = load_schema(input, args).with_context(|| {
            format!(
                "{} is not an OSM PBF (.pbf), so read it as a schema",
                input.display()
            )
        })?;
        override_sources(&mut schema, sources)?;
        let mut found = false;
        for (name, def) in &schema.sources {
            if !is_pbf(&def.path) {
                continue;
            }
            found = true;
            if def.path.exists() {
                pbfs.push(def.path.clone());
            } else if def.optional {
                log::warn!(
                    "source '{name}': {} does not exist; skipped",
                    def.path.display()
                );
            } else {
                bail!(
                    "source '{name}': {} does not exist (give it with --source {name}=PATH)",
                    def.path.display()
                );
            }
        }
        ensure!(
            found,
            "{}: the schema has no OSM PBF source",
            input.display()
        );
        schemas.push(schema);
    }
    Ok((pbfs, schemas))
}

/// `planetore readings`: extracts name/reading pairs from a PBF into a TSV.
fn readings(args: ReadingsArgs) -> Result<()> {
    let (pbfs, schemas) = pbf_inputs(&args.inputs, &args.sources, &args.args)?;
    let schema_output = schemas
        .iter()
        .find_map(|s| s.segmenter_readings.first().cloned());
    let output = args.output.clone().or(schema_output).context(
        "give the output with -o FILE (or write `segmenter: {readings: [FILE]}` in the schema)",
    )?;
    // The inputs given, the PBFs they name, and what the schemas read (base schemas, dictionary,
    // WASM plugins, ...), except the readings tables the schemas name: those are what this writes
    let mut inputs: Vec<PathBuf> = args.inputs.iter().chain(&pbfs).cloned().collect();
    for s in &schemas {
        inputs.extend(s.read_files_besides(planetore_schema::Maintained::Readings));
    }
    ensure_output_is_not_an_input(&output, inputs.iter().map(PathBuf::as_path))?;
    use planetore_sources::readings;
    let or_default = |v: Vec<String>, d: &[&str]| {
        if v.is_empty() {
            d.iter().map(|s| s.to_string()).collect()
        } else {
            v
        }
    };
    let name_tags = or_default(args.name_tags, readings::NAME_TAGS);
    let reading_tags = or_default(args.reading_tags, readings::READING_TAGS);
    let mut all = readings::Counts::new();
    for input in &pbfs {
        let t = std::time::Instant::now();
        let c = readings::extract(input, &name_tags, &reading_tags)?;
        log::info!(
            "{}: {} names with readings ({:.1}s)",
            input.display(),
            c.len(),
            t.elapsed().as_secs_f64()
        );
        for (k, v) in c {
            *all.entry(k).or_default() += v;
        }
    }
    // The table is a few MiB, so build it in memory first; a failed write (e.g. disk full) leaves
    // no partial file and keeps an existing one.
    let mut tsv = Vec::new();
    readings::write_tsv(&all, &mut tsv)?;
    outputs::write_checked(
        "output",
        &output,
        &tsv,
        &[],
        inputs.iter().map(PathBuf::as_path),
    )?;
    eprintln!("{} pairs -> {}", all.len(), output.display());
    Ok(())
}

/// Overrides schema source paths with `--source NAME=PATH`.
fn override_sources(schema: &mut Schema, sources: &[String]) -> Result<()> {
    let mut overrides = BTreeMap::new();
    for s in sources {
        let (name, path) = s.split_once('=').context("--source must be NAME=PATH")?;
        if !schema.sources.contains_key(name) {
            bail!("--source {name}: the schema has no source named '{name}'");
        }
        overrides.insert(name.to_string(), path);
    }
    for (name, path) in overrides {
        let def = schema.sources.get_mut(&name).unwrap();
        // URLs are kept as-is and downloaded at the start of build (download::url_sources).
        def.path = PathBuf::from(path);
        // Reading a different file, so don't download from the schema's URL.
        def.url = None;
    }
    Ok(())
}

fn check_schema(args: CheckArgs) -> Result<()> {
    let mut schema = load_schema(&args.schema, &args.args)?;
    override_sources(&mut schema, &args.sources)?;
    // Also instantiate the plugins to validate their config and collect their layers.
    let mut plugin_layers = Vec::new();
    let mut plugins = Vec::new();
    for def in schema.plugins.clone() {
        let before: Vec<String> = schema.layers.iter().map(|l| l.name.clone()).collect();
        let max_zoom = schema.max_zoom;
        plugins.push(
            make_plugin(&def, &mut schema, max_zoom)
                .with_context(|| format!("plugin '{}'", def.name))?,
        );
        let added = schema
            .layers
            .iter()
            .map(|l| l.name.clone())
            .filter(|n| !before.contains(n))
            .collect();
        plugin_layers.push((def.name.clone(), added));
    }
    if schema.open_plugin_segmenter(&plugins)? {
        schema.wait_ready()?;
    }
    let r = check::report(&schema, &plugin_layers);
    if args.json {
        println!("{}", serde_json::to_string_pretty(&r.json)?);
        if !r.problems.is_empty() {
            bail!(
                "{} problem(s) in {}",
                r.problems.len(),
                args.schema.display()
            );
        }
        return Ok(());
    }
    print!("{}", r.text);
    if r.problems.is_empty() {
        println!("\nOK");
        Ok(())
    } else {
        println!("\nproblems:");
        for p in &r.problems {
            println!("  {p}");
        }
        bail!(
            "{} problem(s) in {}",
            r.problems.len(),
            args.schema.display()
        )
    }
}

/// `planetore dict`
fn dict(c: DictCommand) -> Result<()> {
    use planetore_core::text::dictionaries::{DICTIONARIES, Layout, find};
    let built_in = Schema::builtin_segmenter_engines();
    match c {
        DictCommand::List => {
            println!("NAME                    ENGINE    VERSION   DOWNLOAD  LICENSE");
            for d in DICTIONARIES {
                println!(
                    "{:<23} {:<9} {:<9} {:>4} MB   {}{}",
                    d.name,
                    d.engine,
                    d.version,
                    d.size.div_ceil(1_000_000),
                    d.license,
                    if built_in.contains(&d.engine) {
                        ""
                    } else {
                        " (engine not in this build: --features lindera)"
                    }
                );
            }
            Ok(())
        }
        DictCommand::Download { name, path } => {
            let d = find(&name).context("unknown dictionary")?;
            let there = match d.layout {
                Layout::File { .. } => path.is_file(),
                Layout::Dir { .. } => path.join("metadata.json").is_file(),
            };
            if there {
                eprintln!("already there: {}", path.display());
            } else {
                download::install_dictionary(d, &path)?;
            }
            let engine = match d.engine {
                "sudachi" => String::new(),
                e => format!("engine: {e}, "),
            };
            eprintln!(
                "in a schema (dictionary is relative to the schema file):\n  \
                 segmenter: {{{engine}dictionary: {}, download: {}}}",
                path.display(),
                d.name
            );
            if !built_in.contains(&d.engine) {
                log::warn!(
                    "engine {} needs planetore built with the '{}' feature",
                    d.engine,
                    d.engine
                );
            }
            Ok(())
        }
    }
}

/// `planetore doctor`: check the runtime environment for container / batch runs.
fn doctor(args: DoctorArgs) -> Result<()> {
    let output_dir = match &args.output_dir {
        Some(p) => p.clone(),
        None => std::env::current_dir().context("current directory")?,
    };
    let check_dir = |dir: &std::path::Path| -> (bool, Option<u64>, Option<String>) {
        if let Err(e) = std::fs::create_dir_all(dir) {
            return (false, None, Some(format!("create {}: {e}", dir.display())));
        }
        let free = diskspace::free_space(dir).map(|f| f.bytes);
        let probe = dir.join(format!(".planetore-doctor-{}", std::process::id()));
        let writable = match std::fs::write(&probe, b"") {
            Ok(()) => {
                let _ = std::fs::remove_file(&probe);
                (true, None)
            }
            Err(e) => (false, Some(format!("write {}: {e}", dir.display()))),
        };
        (writable.0, free, writable.1)
    };
    let (tmp_ok, tmp_free, tmp_err) = check_dir(&args.tmp_dir);
    let (out_ok, out_free, out_err) = check_dir(&output_dir);
    let host_cpus = std::thread::available_parallelism().map(|n| n.get()).ok();
    let cpus = planetore_core::stats::effective_cpus();
    let cpu_quota = planetore_core::stats::cgroup_cpu_quota();
    let total = planetore_core::stats::total_memory_bytes();
    let available = planetore_core::stats::available_memory_bytes();
    let cgroup = planetore_core::stats::cgroup_memory();
    let v = serde_json::json!({
        "version": env!("PLANETORE_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cpus": cpus,
        "host_cpus": host_cpus,
        "cpu_quota_cpus": cpu_quota,
        "total_memory_bytes": total,
        "available_memory_bytes": available,
        "memory_limit_bytes": cgroup.map(|(limit, _)| limit),
        "memory_usage_bytes": cgroup.map(|(_, usage)| usage),
        "tmp_dir": {
            "path": args.tmp_dir.to_string_lossy(),
            "writable": tmp_ok,
            "free_bytes": tmp_free,
            "error": tmp_err,
        },
        "output_dir": {
            "path": output_dir.to_string_lossy(),
            "writable": out_ok,
            "free_bytes": out_free,
            "error": out_err,
        },
    });
    if args.json {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        let size = |b: Option<u64>| b.map_or_else(|| "unknown".to_string(), human_bytes);
        println!("planetore {}", env!("PLANETORE_VERSION"));
        println!(
            "platform: {} {}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        println!(
            "cpus: {}{}",
            cpus,
            cpu_quota.map_or_else(String::new, |q| format!(
                " (cgroup quota {q}, host {})",
                host_cpus.map_or_else(|| "unknown".to_string(), |n| n.to_string())
            ))
        );
        println!(
            "memory: {} total, {} available{}",
            size(total),
            size(available),
            cgroup.map_or_else(String::new, |(limit, usage)| format!(
                " (cgroup limit {}, usage {})",
                human_bytes(limit),
                human_bytes(usage)
            ))
        );
        println!(
            "tmp-dir: {} ({}, {} free){}",
            args.tmp_dir.display(),
            if tmp_ok { "writable" } else { "NOT writable" },
            size(tmp_free),
            tmp_err.map_or_else(String::new, |e| format!(": {e}"))
        );
        println!(
            "output-dir: {} ({}, {} free){}",
            output_dir.display(),
            if out_ok { "writable" } else { "NOT writable" },
            size(out_free),
            out_err.map_or_else(String::new, |e| format!(": {e}"))
        );
    }
    if !tmp_ok || !out_ok {
        bail!("environment check failed: a directory is not writable");
    }
    Ok(())
}

/// Loads a schema; `-` is stdin. `args` are the `--arg NAME=VALUE` values.
fn load_schema(path: &std::path::Path, args: &[String]) -> Result<Schema> {
    let schema = load_schema_lazy(path, args)?;
    schema.wait_ready()?;
    Ok(schema)
}

/// Loads a schema. The `segmenter:` dictionary starts loading on another thread without waiting
/// (wait with [`Schema::wait_ready`]).
fn load_schema_lazy(path: &std::path::Path, args: &[String]) -> Result<Schema> {
    let mut given = planetore_schema::ArgValues::new();
    for a in args {
        let (name, value) = a.split_once('=').context("--arg must be NAME=VALUE")?;
        if given.insert(name.to_string(), value.to_string()).is_some() {
            bail!("--arg {name} is given twice");
        }
    }
    if path.as_os_str() != "-" {
        return Schema::from_path_with_args(path, &given);
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).context("read stdin")?;
    let format = planetore_schema::SchemaFormat::sniff(&text);
    Schema::from_text_with_args(&text, format, &std::env::current_dir()?, &given)
        .context("load schema from stdin")
}

/// `tile --maxzoom`: a number, or `g` to guess it.
#[derive(Clone, Copy, Debug)]
enum TileMaxZoom {
    Fixed(u8),
    Guess,
}

fn parse_tile_max_zoom(s: &str) -> Result<TileMaxZoom, String> {
    match s {
        "g" | "guess" => Ok(TileMaxZoom::Guess),
        _ => s.parse().map(TileMaxZoom::Fixed).map_err(|_| {
            format!(
                "'{s}' is not a zoom (0-{}) or g",
                planetore_core::tileid::MAX_ZOOM
            )
        }),
    }
}

/// `planetore tile`: assembles a schema from the given files and builds it.
fn tile(args: TileArgs) -> Result<()> {
    // Stdin is written to a temp directory first (removed on return).
    let mut stdin_dir = None;
    let mut files = args.files.clone();
    // Files from `-L NAME:FILE` go into the named layer.
    let mut layer_names: Vec<Option<String>> = vec![None; files.len()];
    for l in &args.named_layers {
        let Some((name, file)) = l
            .split_once(':')
            .filter(|(n, f)| !n.is_empty() && !f.is_empty())
        else {
            bail!("--named-layer must be NAME:FILE, not '{l}'");
        };
        files.push(PathBuf::from(file));
        layer_names.push(Some(name.to_string()));
    }
    if args.layer.is_some() && !args.named_layers.is_empty() {
        bail!("--layer puts every file into one layer; it cannot be used with --named-layer");
    }
    for f in files.iter_mut().filter(|f| f.as_os_str() == "-") {
        if args.print_schema || args.save_schema.is_some() {
            bail!("--print-schema / --save-schema cannot read from standard input ('-')");
        }
        if stdin_dir.is_some() {
            bail!("'-' (standard input) can be given only once");
        }
        std::fs::create_dir_all(&args.tmp_dir)
            .with_context(|| format!("create {}", args.tmp_dir.display()))?;
        let dir = tempfile::Builder::new()
            .prefix("planetore-stdin-")
            .tempdir_in(&args.tmp_dir)
            .context("create a temp directory for standard input")?;
        // Also removed on Ctrl-C mid-read (ogr2ogr may stream many GB).
        let registered = planetore_core::cleanup::Registered::new(dir.path());
        let path = dir.path().join("stdin");
        let mut out = std::io::BufWriter::new(
            std::fs::File::create(&path).with_context(|| format!("create {}", path.display()))?,
        );
        let bytes =
            std::io::copy(&mut std::io::stdin().lock(), &mut out).context("read standard input")?;
        out.into_inner().map_err(|e| e.into_error())?;
        // Detect the format from contents (GeoJSON, CSV, KML, GML, GeoPackage, FlatGeobuf,
        // GeoParquet, zip, gzip).
        let ext = tile::sniff_extension(&path)?;
        let named = dir.path().join(format!("stdin.{ext}"));
        std::fs::rename(&path, &named)?;
        log::info!(
            "read {:.1} MiB from standard input (as .{ext})",
            bytes as f64 / (1 << 20) as f64
        );
        *f = named;
        stdin_dir = Some((dir, registered));
    }
    // http(s) URLs are downloaded to a temp directory (removed on return).
    let mut url_dir = None;
    for (i, f) in files.iter_mut().enumerate() {
        let url = f.to_string_lossy().to_string();
        if !download::is_url(&url) {
            continue;
        }
        if args.print_schema || args.save_schema.is_some() {
            bail!(
                "--print-schema / --save-schema cannot read a URL ({}); download it first",
                http::shown(&url)
            );
        }
        if url_dir.is_none() {
            std::fs::create_dir_all(&args.tmp_dir)
                .with_context(|| format!("create {}", args.tmp_dir.display()))?;
            let dir = tempfile::Builder::new()
                .prefix("planetore-url-")
                .tempdir_in(&args.tmp_dir)
                .context("create a temp directory for downloads")?;
            let registered = planetore_core::cleanup::Registered::new(dir.path());
            url_dir = Some((dir, registered));
        }
        // The file name (which becomes the layer name) comes from the URL's last segment; one
        // directory per file.
        let name = download::url_file_name(&url);
        let dest = url_dir
            .as_ref()
            .unwrap()
            .0
            .path()
            .join(i.to_string())
            .join(&name);
        download::fetch(&url, &dest)?;
        // Detect the format from contents when the extension does not tell (e.g. API responses).
        *f = if planetore_sources::infer_type(&dest).is_none()
            && !planetore_sources::archive::is_archive(&dest)
        {
            let ext = tile::sniff_extension(&dest)?;
            let named = dest.with_file_name(format!("{name}.{ext}"));
            std::fs::rename(&dest, &named)?;
            named
        } else {
            dest
        };
    }
    let mut types = Vec::new();
    for a in &args.attribute_types {
        let Some((name, ty)) = a.rsplit_once(':').filter(|(n, _)| !n.is_empty()) else {
            bail!("--attribute-type must be NAME:TYPE, not '{a}'");
        };
        planetore_schema::AttrType::parse(ty).with_context(|| format!("--attribute-type {a}"))?;
        types.push((name.to_string(), ty.to_string()));
    }
    let mut order_by: Vec<(Option<String>, bool)> = args
        .order_by
        .iter()
        .map(|a| match a.strip_suffix(":desc") {
            Some(a) => (Some(a.to_string()), true),
            None => (Some(a.strip_suffix(":asc").unwrap_or(a).to_string()), false),
        })
        .collect();
    order_by.extend(
        args.order_descending_by
            .iter()
            .map(|a| (Some(a.clone()), true)),
    );
    if args.order_smallest_first || args.order_largest_first {
        order_by.push((None, args.order_largest_first));
    }
    let mut accumulate = Vec::new();
    for a in &args.accumulate_attributes {
        let Some((name, op)) = a.rsplit_once(':').filter(|(n, _)| !n.is_empty()) else {
            bail!("--accumulate-attribute must be NAME:OP, not '{a}'");
        };
        if planetore_core::cluster::Accumulate::parse(op).is_none() {
            bail!("--accumulate-attribute {a}: OP must be sum, mean, min, max or comma");
        }
        accumulate.push((name.to_string(), op.to_string()));
    }
    if !accumulate.is_empty() && args.cluster.is_none() {
        bail!("--accumulate-attribute needs --cluster");
    }
    if args.drop_rate.is_some_and(|r| !(r >= 1.0 && r.is_finite())) {
        bail!("--drop-rate must be 1 or more");
    }
    if args.base_zoom.is_some() && args.drop_rate.is_none() {
        bail!("--base-zoom needs --drop-rate");
    }
    // Directories expand to the readable files inside (like zips).
    let (files, layer_names) = tile::expand_dirs(&files, &layer_names)?;
    // Write only non-default values to `output:` (always write bounds, since `tile` defaults to the
    // whole world).
    let tile_type: TileType = args.tile_type.parse()?;
    let tile_compression: TileCompression = args.tile_compression.parse()?;
    let bounds = args.bounds.clone().unwrap_or_else(|| "world".into());
    parse_bounds(&bounds).map_err(|e| anyhow::anyhow!("--bounds: {e}"))?;
    // `--save-schema` paths are relative to the written file's directory.
    let save_dir = args
        .save_schema
        .as_ref()
        .map(|save| -> Result<PathBuf> {
            Ok(std::path::absolute(save)?
                .parent()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default())
        })
        .transpose()?;
    let mut ts = tile::TileSchema {
        keep_small: args.keep_small,
        shared_borders: args.detect_shared_borders,
        point_density: args.point_density,
        visvalingam: args.visvalingam,
        simplify_only_low_zooms: args.simplify_only_low_zooms,
        shared_nodes: args.no_simplification_of_shared_nodes,
        clip: if args.no_clipping {
            Some("false")
        } else if args.no_duplication {
            Some("single_tile")
        } else {
            None
        },
        gamma: args.gamma,
        retain_multiplier: args.retain_points_multiplier,
        order_by: &order_by,
        paths_from: None,
        output: tile::TileOutput {
            path: args.output.as_deref(),
            bounds: Some(&bounds),
            tile_type: (tile_type != TileType::Mvt).then(|| tile_type.name()),
            tile_compression: (tile_compression != TileCompression::Gzip)
                .then(|| tile_compression.name()),
            max_tile_size: (args.max_tile_size != 500).then_some(args.max_tile_size),
            max_tile_features: args.max_tile_features,
            fail_on_oversize: args.fail_on_oversize,
            tilestats: args.tilestats,
            tilestats_limits: [
                args.tilestats_attributes_limit,
                args.tilestats_sample_values_limit,
                args.tilestats_values_limit,
            ],
        },
        files: &files,
        layer_names: &layer_names,
        layer: args.layer.as_deref(),
        name: args.name.as_deref(),
        attribution: args.attribution.as_deref(),
        min_zoom: args.minzoom,
        max_zoom: match args.maxzoom {
            TileMaxZoom::Fixed(z) => z,
            TileMaxZoom::Guess => 15,
        },
        drop_as_needed: !args.keep_all,
        coalesce_as_needed: args.coalesce_as_needed,
        drop_strategy: [
            (args.drop_densest_as_needed, "densest"),
            (args.drop_fraction_as_needed, "fraction"),
            (args.drop_smallest_as_needed, "smallest"),
        ]
        .into_iter()
        .find_map(|(on, s)| on.then_some(s)),
        coalesce_strategy: [
            (args.coalesce_densest_as_needed, "densest"),
            (args.coalesce_fraction_as_needed, "fraction"),
            (args.coalesce_smallest_as_needed, "smallest"),
        ]
        .into_iter()
        .find_map(|(on, s)| on.then_some(s)),
        cluster: args.cluster,
        accumulate: &accumulate,
        drop_rate: args.drop_rate.map(|r| (r, args.base_zoom)),
        drop_lines: args.drop_lines,
        drop_polygons: args.drop_polygons,
        layer_from: None,
        generate_ids: args.generate_ids,
        simplification: args.simplification,
        buffer: args.buffer,
        crs: args.crs.as_deref(),
        include: &args.include,
        types: &types,
        id_attribute: args.id_attribute.as_deref(),
        filter: args.filter.as_deref(),
        exclude: &args.exclude,
    };
    if let TileMaxZoom::Guess = args.maxzoom {
        ts.max_zoom = tile::guess_max_zoom(&ts, &args.tmp_dir)?;
    }
    if let Some(key) = &args.layer_from_attribute {
        let values = tile::layer_values(&ts, key, &args.tmp_dir, 1000)?;
        log::info!("{key}: {} layers from its values", values.len());
        ts.layer_from = Some((key, values));
    }
    // The schema passed to build lives in a temp directory, so use absolute paths.
    let yaml = tile::schema_yaml(&ts)?;
    if args.print_schema {
        let cwd = std::env::current_dir().context("current directory")?;
        ts.paths_from = Some(&cwd);
        print!("{}", tile::schema_yaml(&ts)?);
        return Ok(());
    }
    if let Some(save) = &args.save_schema {
        let mut written = vec![("--save-schema", save.as_path())];
        written.extend(args.output.as_deref().map(|o| ("output", o)));
        // Shapefiles' .dbf / .shx / .prj / .cpg count as inputs too (outputs::check)
        let inputs = || files.iter().chain(&args.files).map(PathBuf::as_path);
        outputs::check(&written, inputs())?;
        ts.paths_from = save_dir.as_deref();
        let saved = tile::schema_yaml(&ts)?;
        ts.paths_from = None;
        outputs::write_checked("--save-schema", save, saved.as_bytes(), &written, inputs())?;
        log::info!("wrote the schema to {}", save.display());
        if args.output.is_none() {
            return Ok(());
        }
    }
    let output = args.output.clone().context("--output is required")?;
    std::fs::create_dir_all(&args.tmp_dir)
        .with_context(|| format!("create {}", args.tmp_dir.display()))?;
    // A new directory for the generated schema and stats (removed when done)
    let work = planetore_core::paths::Temp::dir_in(&args.tmp_dir, "planetore-tile-", "")?;
    let schema = work.path().join("schema.yaml");
    let stats_json = work.path().join("stats.json");
    let mut yaml = yaml;
    loop {
        let result = build_tile_schema(&args, &yaml, &schema, &output, &bounds, &stats_json);
        let _ = std::fs::remove_file(&schema);
        // If max-zoom tiles are still over the limit, rebuild with a higher max zoom.
        let over = result.as_ref().ok().and_then(|_| {
            let j: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&stats_json).ok()?).ok()?;
            j["over_limit_at_max_zoom"].as_u64()
        });
        let _ = std::fs::remove_file(&stats_json);
        result?;
        match over {
            Some(n)
                if n > 0
                    && args.extend_zooms_if_still_dropping
                    && ts.max_zoom < planetore_core::tileid::MAX_ZOOM =>
            {
                ts.max_zoom += 1;
                log::info!(
                    "{n} tiles at the max zoom are over the limit; building again to z{}",
                    ts.max_zoom
                );
                yaml = tile::schema_yaml(&ts)?;
            }
            _ => return Ok(()),
        }
    }
}

/// One `tile` build: writes the schema and calls `build`.
fn build_tile_schema(
    args: &TileArgs,
    yaml: &str,
    schema: &std::path::Path,
    output: &std::path::Path,
    bounds: &str,
    stats_json: &std::path::Path,
) -> Result<()> {
    std::fs::write(schema, yaml).with_context(|| format!("write {}", schema.display()))?;
    let argv: Vec<std::ffi::OsString> = vec![
        "planetore".into(),
        schema.into(),
        "-o".into(),
        output.into(),
        "--tmp-dir".into(),
        args.tmp_dir.clone().into(),
        "--stats-json".into(),
        stats_json.into(),
        "--bounds".into(),
        bounds.into(),
        "--tile-compression".into(),
        args.tile_compression.clone().into(),
        "--tile-type".into(),
        args.tile_type.clone().into(),
        "--progress-interval".into(),
        args.progress_interval.to_string().into(),
        "--max-tile-size".into(),
        args.max_tile_size.to_string().into(),
        // Omit layers that emitted nothing (e.g. PLATEAU DEM, which has no readable geometry).
        "--omit-empty-layers".into(),
    ];
    let mut argv = argv;
    if !args.keep_small {
        argv.push("--hint-keep-small".into());
    }
    if let Some(n) = args.max_tile_features {
        argv.push("--max-tile-features".into());
        argv.push(n.to_string().into());
    }
    if args.fail_on_oversize {
        argv.push("--fail-on-oversize".into());
    }
    if args.tilestats {
        argv.push("--tilestats".into());
    }
    for (flag, v) in [
        (
            "--tilestats-attributes-limit",
            args.tilestats_attributes_limit,
        ),
        (
            "--tilestats-sample-values-limit",
            args.tilestats_sample_values_limit,
        ),
        ("--tilestats-values-limit", args.tilestats_values_limit),
    ] {
        if let Some(v) = v {
            argv.push(flag.into());
            argv.push(v.to_string().into());
        }
    }
    <BuildArgs as clap::FromArgMatches>::from_arg_matches(
        &<BuildArgs as clap::Args>::augment_args(clap::Command::new("planetore"))
            .try_get_matches_from(argv)?,
    )
    .map_err(anyhow::Error::from)
    .and_then(build)
    .map(drop)
}

/// `build --watch`: builds, then rebuilds when watched files change. Failures are logged and
/// watching continues.
fn build_watch(args: BuildArgs) -> Result<()> {
    if args.schema.as_os_str() == "-" {
        bail!("--watch needs a schema file (not stdin)");
    }
    if args.download_only {
        bail!("--watch and --download-only cannot be combined");
    }
    loop {
        // Compare against the state before building so changes made during the build are caught.
        let files = watched_files(&args);
        let before = watch::snapshot(&files);
        let started = std::time::Instant::now();
        match build(args.clone()) {
            Ok(output) => log::info!(
                "built {} in {:.1}s; watching {} files for changes (Ctrl-C to stop)",
                output.display(),
                started.elapsed().as_secs_f64(),
                files.len()
            ),
            Err(e) => log::error!(
                "build failed: {e:#}\nwatching {} files for changes (Ctrl-C to stop)",
                files.len()
            ),
        }
        let changed = watch::wait_for_change(&files, &before);
        let shown: Vec<String> = changed
            .iter()
            .take(3)
            .map(|p| p.display().to_string())
            .collect();
        let more = changed.len().saturating_sub(shown.len());
        log::info!(
            "changed: {}{}; rebuilding",
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        );
    }
}

/// The Wikidata translations file to use (`--wikidata`, else the schema's `wikidata`). A missing
/// `optional: true` file in the schema is warned about and skipped.
fn wikidata_file(schema: &Schema, args: &BuildArgs) -> Option<PathBuf> {
    if let Some(p) = &args.wikidata {
        return Some(p.clone());
    }
    let w = schema.wikidata.as_ref()?;
    if w.optional && !w.path.exists() {
        log::warn!(
            "wikidata: {} does not exist; building without name translations \
             (make it with `planetore wikidata <PBF> -o {}`)",
            w.path.display(),
            w.path.display()
        );
        return None;
    }
    Some(w.path.clone())
}

/// Files watched by `--watch`. If the schema cannot be read (e.g. half-written), only files under
/// its directory.
fn watched_files(args: &BuildArgs) -> Vec<std::path::PathBuf> {
    let dir = match args.schema.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let mut files = vec![args.schema.clone()];
    if let Some(p) = &args.polygon {
        files.push(p.clone());
    }
    files.extend(args.wikidata.clone());
    let schema = load_schema(&args.schema, &args.args).and_then(|mut s| {
        override_sources(&mut s, &args.sources)?;
        Ok(s)
    });
    let mut output = args.output.clone();
    if let Ok(schema) = schema {
        output = output.or(schema.output.path.clone());
        files.extend(schema.read_files());
    }
    let mut skip: Vec<PathBuf> = output.into_iter().chain(args.stats_json.clone()).collect();
    // Skip anything under the temp dir, unless the schema itself is under it (e.g. /tmp).
    let abs = |p: &std::path::Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    if !abs(&dir).starts_with(abs(&args.tmp_dir)) {
        skip.push(args.tmp_dir.clone());
    }
    watch::collect(&files, &[dir], &skip)
}

/// Builds the schema's patches (after plugins have registered their layers).
fn make_patches(schema: &Schema) -> Result<Vec<Arc<dyn Plugin>>> {
    let mut out: Vec<Arc<dyn Plugin>> = Vec::new();
    for p in &schema.patches {
        let context = || format!("patch '{}'", p.name);
        for l in p.layers.iter().flatten() {
            if schema.layers.id(l).is_none() {
                bail!(
                    "patch '{}': unknown layer '{l}'{}",
                    p.name,
                    planetore_schema::did_you_mean(
                        l,
                        schema.layers.iter().map(|i| i.name.as_str())
                    )
                );
            }
        }
        let paths = planetore_schema::expand_glob(&p.mask).with_context(context)?;
        let mask = planetore_patch::load_mask(&paths, None).with_context(context)?;
        let mode = match p.mode {
            planetore_schema::PatchMode::Clip => planetore_patch::PatchMode::Clip,
            planetore_schema::PatchMode::Drop => planetore_patch::PatchMode::Drop,
        };
        log::info!(
            "patch '{}': {} mask polygons, {:?} {}",
            p.name,
            mask.polygon_count(),
            mode,
            p.targets.join(", ")
        );
        out.push(Arc::new(planetore_patch::Patch::new(
            &p.name,
            mode,
            p.targets.iter().cloned(),
            p.layers.clone(),
            mask,
        )));
    }
    Ok(out)
}

/// Warns before reading if the temp and output disks look short on free space.
fn warn_about_disk_space(schema: &Schema, args: &BuildArgs, output: &std::path::Path) {
    let (mut pbf, mut other) = (0u64, 0u64);
    for def in schema.sources.values() {
        let mut files = def.expand_paths().unwrap_or_default();
        if files.is_empty() {
            files.push(def.path.clone());
        }
        for f in files {
            let len = std::fs::metadata(&f).map_or(0, |m| m.len());
            if f.to_string_lossy().ends_with(".pbf") {
                pbf += len;
            } else {
                other += len;
            }
        }
    }
    let mut need = diskspace::estimate(
        pbf,
        other,
        args.part.map_or(1, |(_, n)| n),
        args.sort_chunk_size,
    );
    // Object storage outputs are streamed: only the temporary files take local disk.
    let output = if planetore_core::output::is_remote(output) {
        need.output = 0;
        args.tmp_dir.as_path()
    } else {
        output
    };
    let (Some(tmp), Some(out)) = (
        diskspace::free_space(&args.tmp_dir),
        diskspace::free_space(output),
    ) else {
        return;
    };
    log::debug!(
        "disk space: need about {} bytes for temporary files and {} for the output; free {} / {}",
        need.tmp,
        need.output,
        tmp.bytes,
        out.bytes
    );
    for w in diskspace::shortage(need, &args.tmp_dir, tmp, output, out) {
        log::warn!("{w}");
    }
}

/// Output settings of `build`: the option, else the schema's `output:`, else the default.
struct OutputSettings {
    path: PathBuf,
    bounds: Option<Bounds>,
    tile_type: TileType,
    tile_compression: Option<TileCompression>,
    max_tile_size: u64,
    max_tile_features: Option<u64>,
    fail_on_oversize: bool,
    tilestats: bool,
    tilestats_limits: planetore_core::pipeline::TilestatsLimits,
}

fn output_settings(args: &BuildArgs, schema: &planetore_schema::Output) -> Result<OutputSettings> {
    let path = args
        .output
        .clone()
        .or_else(|| schema.path.clone())
        .context("give the output with -o FILE (or write `output: {path: FILE}` in the schema)")?;
    Ok(OutputSettings {
        path,
        bounds: args.bounds.or(schema.bounds),
        tile_type: args.tile_type.or(schema.tile_type).unwrap_or_default(),
        tile_compression: args.tile_compression.or(schema.tile_compression),
        max_tile_size: args.max_tile_size.or(schema.max_tile_size).unwrap_or(500),
        max_tile_features: args.max_tile_features.or(schema.max_tile_features),
        fail_on_oversize: args.fail_on_oversize || schema.fail_on_oversize.unwrap_or(false),
        tilestats: args.tilestats
            || args.tilestats_attributes_limit.is_some()
            || args.tilestats_sample_values_limit.is_some()
            || args.tilestats_values_limit.is_some()
            || schema.tilestats.unwrap_or(false),
        tilestats_limits: {
            let d = planetore_core::pipeline::TilestatsLimits::default();
            let pick = |a: Option<u64>, s: Option<u64>, d: usize| {
                a.or(s)
                    .map_or(d, |n| usize::try_from(n).unwrap_or(usize::MAX))
            };
            let [sa, ss, sv] = schema.tilestats_limits;
            planetore_core::pipeline::TilestatsLimits {
                attributes: pick(args.tilestats_attributes_limit, sa, d.attributes),
                sample_values: pick(args.tilestats_sample_values_limit, ss, d.sample_values),
                values: pick(args.tilestats_values_limit, sv, d.values),
            }
        },
    })
}

/// Default build manifest path: `<output>.manifest.json`.
fn default_manifest_path(output: &std::path::Path) -> PathBuf {
    let mut s = output.as_os_str().to_os_string();
    s.push(".manifest.json");
    PathBuf::from(s)
}

/// `build --download-only`: fetch missing sources and dictionary, then exit without building.
fn download_only_build(args: BuildArgs) -> Result<()> {
    let _protection = planetore_core::paths::protection_scope();
    if args.offline {
        bail!("--download-only cannot be combined with --offline");
    }
    if args.dry_run {
        bail!("--download-only cannot be combined with --dry-run");
    }
    let mut schema = load_schema_lazy(&args.schema, &args.args)?;
    override_sources(&mut schema, &args.sources)?;
    if let Some(area) = &args.area {
        download::apply_area(&mut schema, area, &args.sources, true)?;
    }
    download::missing_sources(&schema, true)?;
    download::segmenter_dictionary(&schema, true)?;
    for (name, def) in &schema.sources {
        let paths = def.expand_paths().unwrap_or_default();
        if !def.optional && (paths.is_empty() || paths.iter().any(|p| !p.exists())) {
            bail!(
                "source '{name}': {} is still missing after downloading",
                def.path.display()
            );
        }
    }
    for (name, def) in &schema.sources {
        if download::is_url(&def.path.to_string_lossy()) {
            log::warn!(
                "source '{name}' is a URL; --download-only does not keep URL sources \
                 (they are fetched into a temporary directory during a build)"
            );
        }
    }
    log::info!("downloads complete (--download-only; no tiles built)");
    Ok(())
}

/// `build --dry-run`: report sources, layers, zooms, missing inputs and estimated disk use
/// without downloading or writing tiles. `--stats-json` writes the same summary as JSON.
fn dry_run_build(
    args: &BuildArgs,
    schema: &Schema,
    out: &OutputSettings,
    named: &[PathBuf],
    manifest_path: &Option<PathBuf>,
) -> Result<()> {
    let mut missing = Vec::new();
    let mut sources = Vec::new();
    let mut lines = Vec::new();
    let (mut pbf, mut other) = (0u64, 0u64);
    for (name, def) in &schema.sources {
        let mut paths = def
            .expand_paths()
            .unwrap_or_else(|_| vec![def.path.clone()]);
        if paths.is_empty() {
            paths.push(def.path.clone());
        }
        let absent = paths.iter().any(|p| !p.exists());
        let todo = download::missing_urls(name, def)?;
        let status = if !absent {
            "ok".to_string()
        } else if !todo.is_empty() && args.download {
            format!(
                "missing; would download from {}",
                crate::http::shown(todo[0].0)
            )
        } else if def.optional {
            "missing (optional; skipped)".to_string()
        } else if !todo.is_empty() {
            missing.push(format!(
                "source '{name}': {} is missing (run with --download to fetch it)",
                def.path.display()
            ));
            format!(
                "missing; would fail without --download ({})",
                crate::http::shown(todo[0].0)
            )
        } else {
            missing.push(format!(
                "source '{name}': {} is missing",
                def.path.display()
            ));
            "missing; would fail".to_string()
        };
        for p in &paths {
            let len = std::fs::metadata(p).map_or(0, |m| m.len());
            if p.to_string_lossy().ends_with(".pbf") {
                pbf += len;
            } else {
                other += len;
            }
        }
        let kind = def.kind.clone().unwrap_or_else(|| "?".to_string());
        let shown_paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        sources.push(serde_json::json!({
            "name": name,
            "kind": kind,
            "paths": shown_paths,
            "optional": def.optional,
            "status": status,
        }));
        lines.push(format!(
            "source {name} ({kind}): {} [{status}]",
            shown_paths.join(", ")
        ));
    }
    let layers: Vec<String> = schema.layers.iter().map(|l| l.name.clone()).collect();
    let min_zoom = args.minzoom.unwrap_or(schema.min_zoom);
    let max_zoom = args.maxzoom.unwrap_or(schema.max_zoom);
    let tile_compression = planetore_core::output::compression_for(
        &out.path,
        out.tile_compression,
        TileCompression::Gzip,
    )?;
    let estimate = diskspace::estimate(
        pbf,
        other,
        args.part.map_or(1, |(_, n)| n),
        args.sort_chunk_size,
    );
    let tmp_free = diskspace::free_space(&args.tmp_dir).map(|f| f.bytes);
    let out_free = if planetore_core::output::is_remote(&out.path) {
        None
    } else {
        diskspace::free_space(&out.path).map(|f| f.bytes)
    };
    println!("dry run: would build {}", out.path.display());
    println!("  schema: {} ({})", schema.name, args.schema.display());
    println!(
        "  zooms: {min_zoom}..{max_zoom}, tile type {}, compression {}",
        out.tile_type.name(),
        tile_compression.name()
    );
    println!("  layers ({}): {}", layers.len(), layers.join(", "));
    for l in &lines {
        println!("  {l}");
    }
    println!(
        "  estimated temporary files: {}, output: {}",
        human_bytes(estimate.tmp),
        human_bytes(estimate.output)
    );
    if let Some(b) = tmp_free {
        println!(
            "  free space at --tmp-dir {}: {}",
            args.tmp_dir.display(),
            human_bytes(b)
        );
    }
    if let Some(b) = out_free {
        println!(
            "  free space at output {}: {}",
            out.path.display(),
            human_bytes(b)
        );
    }
    if let Some(m) = manifest_path {
        println!("  manifest: {}", m.display());
    }
    if !missing.is_empty() {
        bail!(
            "dry run: {} missing input(s):\n  {}",
            missing.len(),
            missing.join("\n  ")
        );
    }
    if let Some(p) = &args.stats_json {
        let inputs: Vec<PathBuf> = named.iter().cloned().chain(schema.read_files()).collect();
        let mut written = vec![("--stats-json", p.as_path())];
        written.extend(manifest_path.as_deref().map(|p| ("--manifest", p)));
        let j = serde_json::json!({
            "dry_run": true,
            "schema": schema.name,
            "output": out.path.to_string_lossy(),
            "min_zoom": min_zoom,
            "max_zoom": max_zoom,
            "tile_type": out.tile_type.name(),
            "tile_compression": tile_compression.name(),
            "layers": layers,
            "sources": sources,
            "estimated_tmp_bytes": estimate.tmp,
            "estimated_output_bytes": estimate.output,
            "free_tmp_bytes": tmp_free,
            "free_output_bytes": out_free,
        });
        outputs::write_checked(
            "--stats-json",
            p,
            serde_json::to_string_pretty(&j)?.as_bytes(),
            &written,
            inputs.iter().map(PathBuf::as_path),
        )?;
    }
    Ok(())
}

/// Returns the path of the built output.
fn build(args: BuildArgs) -> Result<PathBuf> {
    // The inputs registered by this build are released when it ends (also on failure), so a
    // rebuild of `--watch` checks only what the schema reads then
    let _protection = planetore_core::paths::protection_scope();
    let started = std::time::Instant::now();
    let mut schema = load_schema_lazy(&args.schema, &args.args)?;
    let out = output_settings(&args, &schema.output)?;
    if args.offline && args.download {
        bail!("--offline cannot be combined with --download (one forbids network access)");
    }
    if args.watch && args.dry_run {
        bail!("--watch and --dry-run cannot be combined");
    }
    let manifest_path: Option<PathBuf> = args
        .manifest
        .clone()
        .or_else(|| args.incremental.then(|| default_manifest_path(&out.path)));
    if args.incremental && planetore_core::output::is_remote(&out.path) {
        bail!(
            "--incremental needs a local output file (the manifest is kept next to the output; \
             use --manifest FILE for a manifest with an object storage output)"
        );
    }
    if planetore_core::output::is_remote(&out.path) {
        if args.watch {
            bail!("--watch serves the output from local disk; give a local output path");
        }
        if !args.explain.is_empty() {
            bail!("--explain reads the output back; give a local output path");
        }
    }
    override_sources(&mut schema, &args.sources)?;
    if args.offline {
        download::check_offline(&schema)?;
    }
    // An engine a plugin provides is opened after the plugins are created (below), and a
    // dictionary to download after downloading it
    if !args.dry_run
        && schema
            .joins
            .segmenter
            .as_ref()
            .is_some_and(|sg| !sg.is_deferred())
    {
        await_segmenter(&schema, args.watch)?;
    }
    // What is known to be read now (the command line's files, and the schema's with `--source`
    // applied) is kept from every download's work files from the first one on (`--area`); what
    // the downloads add is registered after them
    let named: Vec<PathBuf> = std::iter::once(args.schema.clone())
        .chain(args.polygon.clone())
        .chain(args.wikidata.clone())
        .collect();
    planetore_core::paths::protect(
        named
            .iter()
            .cloned()
            .chain(schema.read_files())
            .collect::<Vec<_>>()
            .iter()
            .map(PathBuf::as_path),
    );
    if let Some(area) = &args.area {
        let allow_download = !args.offline && !args.dry_run;
        match download::apply_area(&mut schema, area, &args.sources, allow_download) {
            Ok(()) => {}
            Err(e) if args.dry_run => log::info!("dry run: {e:#}"),
            Err(e) => return Err(e),
        }
    }
    // Before downloading anything else: the outputs against the files known now (downloads only
    // create files that are not there; all inputs are checked again below)
    {
        let mut written = vec![("output", out.path.as_path())];
        written.extend(args.stats_json.as_deref().map(|p| ("--stats-json", p)));
        written.extend(manifest_path.as_deref().map(|p| ("--manifest", p)));
        let known: Vec<PathBuf> = named.iter().cloned().chain(schema.read_files()).collect();
        outputs::check(&written, known.iter().map(PathBuf::as_path))?;
    }
    if args.dry_run {
        dry_run_build(&args, &schema, &out, &named, &manifest_path)?;
        return Ok(out.path);
    }
    download::missing_sources(&schema, args.download)?;
    if download::segmenter_dictionary(&schema, args.download)? {
        await_segmenter(&schema, args.watch)?;
    }
    // `--source NAME=URL` is downloaded to a temp directory (removed on return).
    let _downloads = download::url_sources(&mut schema, &args.tmp_dir)?;
    // Everything read: checked against the outputs now, and again before the stats are written
    let inputs = {
        let mut inputs = vec![args.schema.clone()];
        inputs.extend(args.polygon.clone());
        inputs.extend(args.wikidata.clone());
        // Patches' inserted files are a source (`insert_source`)
        inputs.extend(schema.read_files());
        inputs
    };
    let out_path = out.path.clone();
    let mut written = vec![("output", out_path.as_path())];
    written.extend(args.stats_json.as_deref().map(|p| ("--stats-json", p)));
    written.extend(manifest_path.as_deref().map(|p| ("--manifest", p)));
    outputs::check(&written, inputs.iter().map(PathBuf::as_path))?;
    warn_about_disk_space(&schema, &args, &out.path);
    let min_zoom = args.minzoom.unwrap_or(schema.min_zoom);
    let max_zoom = args.maxzoom.unwrap_or(schema.max_zoom);
    let limit = planetore_core::tileid::MAX_ZOOM;
    if min_zoom > max_zoom || max_zoom > limit {
        bail!("bad zoom range {min_zoom}..{max_zoom} (max {limit})");
    }
    let tile_compression = planetore_core::output::compression_for(
        &out.path,
        out.tile_compression,
        TileCompression::Gzip,
    )?;

    for w in &schema.warnings {
        log::warn!("{w}");
    }
    if let Some(path) = wikidata_file(&schema, &args) {
        let t = planetore_core::wikidata::Translations::load(&path)?;
        log::info!(
            "wikidata: name translations for {} items from {}",
            t.len(),
            path.display()
        );
        // Replaced by the reloaded file when it changes under `--watch`.
        planetore_core::wikidata::set_global(t);
    } else if schema.rules.iter().any(|r| r.uses_wikidata()) {
        log::warn!(
            "wikidata_name() is used but no translations are given (write `wikidata: FILE` in the schema \
             or pass --wikidata FILE); it gives null"
        );
    }
    let wanted = LayerFilter::new(&schema, &args.only_layers, &args.exclude_layers)?;
    // Create Rust plugins and register their layers.
    let mut rust_plugins: Vec<Arc<dyn Plugin>> = Vec::new();
    for mut def in schema.plugins.clone() {
        wanted.apply_to_plugin(&mut def);
        rust_plugins.push(
            make_plugin(&def, &mut schema, max_zoom)
                .with_context(|| format!("plugin '{}'", def.name))?,
        );
    }
    if schema.open_plugin_segmenter(&rust_plugins)? {
        await_segmenter(&schema, args.watch)?;
    }
    let patches = make_patches(&schema)?;
    let skip_layers = wanted.skipped(&schema.layers);
    // Do not featurize rules of skipped layers.
    schema.rules.retain(|r| !skip_layers.contains(&r.layer));
    let absent = wanted.absent();
    if !absent.is_empty() {
        log::info!("skipping layers: {}", absent.join(", "));
    }
    let kind_of = |name: &str| -> Result<String> {
        let def = &schema.sources[name];
        match &def.kind {
            Some(k) => Ok(k.clone()),
            None => planetore_sources::infer_source_type(
                &def.path,
                &def.expand_paths().unwrap_or_default(),
                def.files(),
            )
            .map(str::to_string)
            .with_context(|| {
                format!(
                    "source '{name}': cannot tell the type from {} (set 'type')",
                    def.path.display()
                )
            }),
        }
    };

    // Zip sources are extracted (extracted files are removed when the build ends).
    let mut unpacker = planetore_sources::archive::Unpacker::new(&args.tmp_dir);

    let mut plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(schema.plugin())];
    plugins.extend(rust_plugins);
    if !patches.is_empty() && plugins.len() + patches.len() > 64 {
        // Each patching plugin gets one bit of the records' 64-bit patch tag.
        bail!(
            "too many plugins and patches ({}); patches work only within the first 64",
            plugins.len() + patches.len()
        );
    }
    plugins.extend(patches);
    let targets = args
        .explain
        .iter()
        .map(|s| explain::Target::parse(s))
        .collect::<Result<Vec<_>>>()?;
    let recorder = Arc::new(explain::Recorder::default());
    if !targets.is_empty() {
        plugins = plugins
            .into_iter()
            .map(|p| explain::ExplainPlugin::wrap(p, &targets, &recorder, &schema.layers))
            .collect();
    }

    // Sources named in plugins are read in that order (a later source's features may be matched
    // against earlier ones), then the other sources by name.
    let mut order: Vec<String> = Vec::new();
    for name in schema
        .plugins
        .iter()
        .flat_map(|p| p.sources.iter().cloned())
        .chain(schema.feature_sources().into_iter().map(str::to_string))
    {
        if !order.contains(&name) {
            order.push(name);
        }
    }
    let mut sources: Vec<Box<dyn Source>> = Vec::new();
    for name in order.iter().map(String::as_str) {
        let def = &schema.sources[name];
        let paths = match def.expand_paths() {
            Ok(p) if p.iter().all(|p| p.exists()) => p,
            Ok(_) | Err(_) if def.optional => {
                log::warn!(
                    "source '{name}': {} is not there; skipping it (optional)",
                    def.path.display()
                );
                continue;
            }
            Ok(p) => p,
            Err(e) => return Err(e.context(format!("source '{name}'"))),
        };
        let kind = kind_of(name)?;
        let paths = unpacker
            .expand_matching(&paths, Some(&kind), def.files())
            .with_context(|| format!("source '{name}'"))?;
        let mut opts = def.options.clone();
        if kind == "osm" && args.node_store != NodeStoreChoice::Auto {
            opts.insert(
                "node_store".into(),
                serde_json::Value::String(args.node_store.to_string()),
            );
        }
        if kind == "osm" && !opts.contains_key("multipolygons") {
            // Skip multipolygon assembly (and thus the first pass) if no rule or plugin uses areas.
            let wants = schema.rules.iter().any(|r| {
                (r.geometry == GeometryType::Polygon || r.label_point)
                    && r.sources.iter().any(|s| s == name)
            }) || schema
                .plugins
                .iter()
                .any(|p| p.sources.iter().any(|s| s == name));
            opts.insert("multipolygons".into(), serde_json::Value::Bool(wants));
        }
        sources.push(planetore_sources::open_source_paths(
            name,
            &kind,
            &paths,
            &opts,
            &args.tmp_dir,
        )?);
    }

    // With --polygon, the output bounds are also clamped to the polygon's bbox.
    let bounds = match out.bounds {
        Some(Bounds::Box(b)) => Some(b),
        Some(Bounds::World) => None,
        None => {
            let b = default_bounds(&sources)?;
            if b.is_none() && args.polygon.is_none() {
                // Full tiles such as ocean polygons are generated worldwide, which is orders of
                // magnitude slower than with restricted bounds.
                log::warn!(
                    "no --bounds and no source has a bounding box (e.g. a PBF without one in its header): \
                     building the whole world. Pass --bounds west,south,east,north, or --bounds world to hide this"
                );
            }
            b
        }
    };
    // Load join tables before reading sources, after bounds are known (rows may be filtered by
    // bounds).
    for (name, join) in &schema.joins {
        let def = &schema.sources[&join.source];
        // Skip tables no expression references (e.g. its layer was excluded by --only-layers).
        // Expressions hold tables via Arc, so no owner besides the schema's list means unused.
        if Arc::strong_count(join) == 1 {
            log::info!("join '{name}': not used by the layers being built; not loaded");
            if join.with_geometry {
                join.set_rows_with_geometry(Vec::new())?;
            } else {
                join.set_rows(Vec::new())?;
            }
            continue;
        }
        let t = std::time::Instant::now();
        let mut paths = def
            .expand_paths()
            .with_context(|| format!("join '{name}': source '{}'", join.source))?;
        if def.optional && !paths.iter().any(|p| p.exists()) {
            // Tables of optional sources become empty.
            log::warn!(
                "join '{name}': {} is not there; the table is empty (optional)",
                def.path.display()
            );
            if join.with_geometry {
                join.set_rows_with_geometry(Vec::new())?;
            } else {
                join.set_rows(Vec::new())?;
            }
            continue;
        }
        let kind = kind_of(&join.source)?;
        paths = unpacker
            .expand_matching(&paths, Some(&kind), def.files())
            .with_context(|| format!("join '{name}': source '{}'", join.source))?;
        if let Some(layer) = &join.layer {
            paths.retain(|p| p.file_stem().and_then(|s| s.to_str()) == Some(layer.as_str()));
            if paths.is_empty() {
                bail!(
                    "join '{name}': source '{}' has no file named '{layer}' ({})",
                    join.source,
                    def.path.display()
                );
            }
        }
        let load = if join.with_geometry {
            // For `read_bounds: strict` sources, drop rows outside the bounds' bbox, like the
            // source's features (avoids holding worldwide Natural Earth country polygons or lake centerlines).
            let keep = strict_bounds_world(def, bounds);
            // Formats that can skip rows outside a bbox read only those around it (a little more, as
            // the filter below decides in world coordinates)
            let bbox = bounds
                .filter(|_| keep.is_some())
                .map(|[w, s, e, n]| [w - 1e-6, s - 1e-6, e + 1e-6, n + 1e-6]);
            let mut rows = Vec::new();
            for p in &paths {
                rows.extend(
                    planetore_sources::read_table_with_geometry(&kind, p, &def.options, bbox)
                        .with_context(|| format!("join '{name}': read {}", p.display()))?
                        .into_iter()
                        .filter(|(_, g)| {
                            keep.is_none_or(|r| {
                                g.as_ref().and_then(|g| g.bbox()).is_some_and(|b| {
                                    b[2] >= r[0] && b[0] <= r[2] && b[3] >= r[1] && b[1] <= r[3]
                                })
                            })
                        }),
                );
            }
            join.set_rows_with_geometry(rows)?
        } else {
            let mut rows = Vec::new();
            for p in &paths {
                rows.extend(
                    planetore_sources::read_table(&kind, p, &def.options)
                        .with_context(|| format!("join '{name}': read {}", p.display()))?,
                );
            }
            join.set_rows(rows)?
        };
        log::info!(
            "join '{name}': {} rows from {} in {:.1}s",
            load.rows,
            def.path.display(),
            t.elapsed().as_secs_f64()
        );
        if load.without_key > 0 {
            log::warn!(
                "join '{name}': {} rows have no '{}'",
                load.without_key,
                join.key
            );
        }
        if load.duplicates > 0 && join.with_geometry {
            log::info!(
                "join '{name}': {} rows repeat a key (attributes from the first row, geometries combined)",
                load.duplicates
            );
        } else if load.duplicates > 0 {
            log::warn!(
                "join '{name}': {} rows repeat a key (the first row is used)",
                load.duplicates
            );
        }
    }

    let options = BuildOptions {
        min_zoom,
        max_zoom,
        tmp_dir: args.tmp_dir.clone(),
        sort_chunk_bytes: args.sort_chunk_size,
        sort_memory_bytes: args.sort_memory,
        encode_memory_bytes: args.encode_memory,
        name: schema.name.clone(),
        description: schema.description.clone(),
        attribution: schema.attribution.clone(),
        bounds,
        part: args.part,
        skip_layers,
        progress_interval: std::time::Duration::from_secs_f64(args.progress_interval.max(0.0)),
        polygon: args
            .polygon
            .as_deref()
            .map(planetore_sources::poly::read_polygon)
            .transpose()?,
        tile_compression,
        tile_type: out.tile_type,
        max_tile_bytes: out.max_tile_size.saturating_mul(1024),
        max_tile_features: out
            .max_tile_features
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
        fail_on_oversize: out.fail_on_oversize,
        omit_empty_layers: args.omit_empty_layers,
        build_id: args.part.map(|_| build_id(&args.schema)),
        git_hash: Some(env!("PLANETORE_GIT_HASH").to_string()).filter(|h| !h.is_empty()),
        hint_keep_small: args.hint_keep_small,
        tilestats: out.tilestats,
        tilestats_limits: out.tilestats_limits,
    };
    // Incremental builds: fingerprint the options and inputs, and skip the build when the
    // previous manifest says the output is already up to date.
    let incremental_options = serde_json::json!({
        "schema": std::path::absolute(&args.schema)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| args.schema.to_string_lossy().into_owned()),
        "output": out.path.to_string_lossy().into_owned(),
        "args": args.args,
        "sources": args.sources,
        "area": args.area,
        "min_zoom": min_zoom,
        "max_zoom": max_zoom,
        "bounds": bounds,
        "world_bounds": options.world_bounds(),
        "part": args.part,
        "only_layers": args.only_layers,
        "exclude_layers": args.exclude_layers,
        "tile_compression": tile_compression.name(),
        "tile_type": out.tile_type.name(),
        "max_tile_bytes": options.max_tile_bytes,
        "max_tile_features": options.max_tile_features,
        "fail_on_oversize": options.fail_on_oversize,
        "omit_empty_layers": options.omit_empty_layers,
        "tilestats": options.tilestats,
        "tilestats_limits": [
            options.tilestats_limits.attributes,
            options.tilestats_limits.sample_values,
            options.tilestats_limits.values,
        ],
        "node_store": args.node_store.to_string(),
        "explain": args.explain,
        "polygon": args.polygon,
        "wikidata": args.wikidata,
        "planetore_version": env!("PLANETORE_VERSION"),
    });
    let previous = match &manifest_path {
        Some(p) => match planetore_core::incremental::BuildManifest::load(p) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("{e:#}");
                None
            }
        },
        None => None,
    };
    let input_fingerprints = match &manifest_path {
        Some(_) => planetore_core::incremental::fingerprint_inputs(
            &inputs,
            previous.as_ref(),
            args.verify_inputs,
        )?,
        None => Vec::new(),
    };
    let build_fingerprint =
        planetore_core::incremental::fingerprint(&incremental_options, &input_fingerprints);
    if args.incremental
        && targets.is_empty()
        && let Some(prev) = &previous
    {
        if prev.is_up_to_date(&build_fingerprint, &out.path) {
            log::info!(
                "incremental: {} is up to date ({} inputs and options unchanged); skipping build",
                out.path.display(),
                input_fingerprints.len()
            );
            if let Some(p) = &args.stats_json {
                outputs::write_checked(
                    "--stats-json",
                    p,
                    serde_json::to_string_pretty(&prev.stats)?.as_bytes(),
                    &written,
                    inputs.iter().map(PathBuf::as_path),
                )?;
            }
            return Ok(out.path);
        }
        let changed = planetore_core::incremental::changed_inputs(prev, &input_fingerprints);
        if changed.is_empty() {
            log::info!("incremental: build options changed since the last build; rebuilding");
        } else {
            let shown: Vec<String> = changed.iter().take(5).cloned().collect();
            let more = changed.len().saturating_sub(shown.len());
            log::info!(
                "incremental: {} input(s) changed since the last build: {}{}; rebuilding",
                changed.len(),
                shown.join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            );
        }
    }
    let pipeline = Pipeline::new(options, schema.layers.clone(), plugins);
    let refs: Vec<&dyn Source> = sources.iter().map(|s| s.as_ref()).collect();
    let setup_time = started.elapsed();
    let mut stats = pipeline.run(&refs, &out.path)?;
    stats.setup_time = setup_time;
    if JSON_LOGS.load(std::sync::atomic::Ordering::Relaxed) {
        log::info!("{stats}");
    } else {
        eprint!("{stats}");
    }
    if let Some(w) = empty_output_warning(&stats, args.part.is_some()) {
        log::warn!("{w}");
    }
    if !targets.is_empty() {
        print!("{}", explain::report(&recorder, &targets, &out.path)?);
    }
    let a = &stats.assemble;
    let stats_j = serde_json::json!({
        "source_features": stats.source_features,
        "features": stats.features,
        "records": stats.records,
        "sort_disk_bytes": stats.sort_disk_bytes,
        "sort_send_wait_seconds": stats.sort_send_wait.as_secs_f64(),
        "sort_writer_wait_seconds": stats.sort_writer_wait.as_secs_f64(),
        "tiles": stats.tiles,
        "tile_contents": stats.tile_contents,
        "output_bytes": stats.output_bytes,
        "cpus": planetore_core::stats::effective_cpus(),
        "host_cpus": std::thread::available_parallelism().map(|n| n.get()).ok(),
        "cpu_quota_cpus": planetore_core::stats::cgroup_cpu_quota(),
        "total_memory_bytes": planetore_core::stats::total_memory_bytes(),
        "available_memory_bytes": planetore_core::stats::available_memory_bytes(),
        "memory_limit_bytes": planetore_core::stats::cgroup_memory().map(|(limit, _)| limit),
        "memory_usage_bytes": planetore_core::stats::cgroup_memory().map(|(_, usage)| usage),
        "read_seconds": stats.read_time.as_secs_f64(),
        "sort_seconds": stats.sort_time.as_secs_f64(),
        "write_seconds": stats.write_time.as_secs_f64(),
        "setup_seconds": stats.setup_time.as_secs_f64(),
        "total_seconds": (stats.setup_time + stats.total_time).as_secs_f64(),
        "peak_rss_bytes": stats.peak_rss_bytes,
        "large_tiles": stats.large_tiles,
        "thinned_tiles": stats.thinned_tiles,
        "coalesced_tiles": stats.coalesced_tiles,
        "over_limit_tiles": stats.over_limit_tiles,
        "over_limit_at_max_zoom": stats.over_limit_at_max_zoom,
        "largest_tiles": stats.largest.iter().map(|(t, b)| serde_json::json!({
            "tile": format!("{}/{}/{}", t.z, t.x, t.y),
            "bytes": b,
        })).collect::<Vec<_>>(),
        "encode_loop_seconds": {
            "batches": stats.encode_loop.batches,
            "threads": stats.encode_loop.threads,
            "wall": stats.encode_loop.wall.as_secs_f64(),
            "cpu": stats.encode_loop.cpu.as_secs_f64(),
            "read": stats.encode_loop.read.as_secs_f64(),
            "readers": stats.encode_loop.readers,
            "ranges": stats.encode_loop.ranges,
            "write": stats.encode_loop.write.as_secs_f64(),
            "waiting_for_encode": stats.encode_loop.waiting_for_encode.as_secs_f64(),
            "waiting_for_room": stats.encode_loop.waiting_for_room.as_secs_f64(),
        },
        "encode_loop_full": {
            "bytes": stats.encode_loop.full_of_bytes,
            "batches": stats.encode_loop.full_of_batches,
        },
        "encode_in_flight": {
            "limit_bytes": stats.encode_loop.limit.0,
            "limit_batches": stats.encode_loop.limit.1,
            "bytes": stats.encode_loop.in_flight.bytes,
            "batches": stats.encode_loop.in_flight.batches,
            "encoded_bytes": stats.encode_loop.done.bytes,
            "encoded_batches": stats.encode_loop.done.batches,
        },
        "slowest_batches": stats.slowest_batches.iter().map(|b| serde_json::json!({
            "first_tile": format!("{}/{}/{}", b.first.z, b.first.x, b.first.y),
            "tiles": b.tiles,
            "bytes": b.bytes,
            "start_seconds": b.start.as_secs_f64(),
            "seconds": b.took.as_secs_f64(),
        })).collect::<Vec<_>>(),
        "encode_cpu_seconds": {
            "decode": a.decode.as_secs_f64(),
            "tile_postprocess": a.tile.as_secs_f64(),
            "mvt": a.mvt.as_secs_f64(),
            "gzip": a.gzip.as_secs_f64(),
            "layers": a.layers.iter().map(|(n, d)| (n.clone(), serde_json::json!(d.as_secs_f64())))
                .collect::<serde_json::Map<String, serde_json::Value>>(),
        },
    });
    if let Some(p) = &args.stats_json {
        outputs::write_checked(
            "--stats-json",
            p,
            serde_json::to_string_pretty(&stats_j)?.as_bytes(),
            &written,
            inputs.iter().map(PathBuf::as_path),
        )?;
    }
    if let Some(mp) = &manifest_path {
        let output_size = std::fs::metadata(&out.path).map_or(0, |m| m.len());
        let manifest = planetore_core::incremental::manifest_for(
            env!("PLANETORE_VERSION"),
            build_fingerprint,
            input_fingerprints,
            incremental_options,
            started.elapsed().as_secs_f64(),
            stats_j,
            planetore_core::incremental::OutputFingerprint {
                path: out.path.to_string_lossy().into_owned(),
                size: output_size,
                tiles: stats.tiles,
                tile_entries: stats.tile_entries,
                tile_contents: stats.tile_contents,
                output_bytes: stats.output_bytes,
            },
        );
        outputs::write_checked(
            "--manifest",
            mp,
            &manifest.to_json()?,
            &written,
            inputs.iter().map(PathBuf::as_path),
        )?;
    }
    Ok(out.path)
}

/// Warning when no tile was produced (not for part files, whose range may legitimately be empty).
fn empty_output_warning(
    stats: &planetore_core::pipeline::BuildStats,
    part: bool,
) -> Option<String> {
    if stats.tiles > 0 || part {
        return None;
    }
    Some(if stats.source_features == 0 {
        "no tiles were written: the sources had no features \
         (check the paths, --bounds and that the files are not empty)"
            .to_string()
    } else {
        format!(
            "no tiles were written: {} source features matched no layer or had no geometry \
             (check the conditions in the schema, --only-layers / --exclude-layers and the zoom range)",
            stats.source_features
        )
    })
}

/// `--only-layers` / `--exclude-layers`.
struct LayerFilter {
    only: Vec<String>,
    exclude: Vec<String>,
    /// Layer names known to exist.
    known: Vec<String>,
}

impl LayerFilter {
    /// Validates layer names against the schema's layers and those built-in plugins can produce.
    fn new(schema: &Schema, only: &[String], exclude: &[String]) -> Result<Self> {
        let mut known: Vec<String> = schema.layers.iter().map(|l| l.name.clone()).collect();
        for p in &schema.plugins {
            if p.options.contains_key("wasm") {
                known.extend(wasm_layer_names(p));
            } else if p.name == "openmaptiles" {
                known.extend(
                    planetore_openmaptiles::layers::NAMES
                        .iter()
                        .map(|s| s.to_string()),
                );
            }
        }
        known.sort();
        known.dedup();
        for n in only.iter().chain(exclude) {
            if !known.contains(n) {
                bail!(
                    "unknown layer '{n}'{} (layers: {})",
                    planetore_schema::did_you_mean(n, known.iter().map(|s| s.as_str())),
                    known.join(", ")
                );
            }
        }
        Ok(Self {
            only: only.to_vec(),
            exclude: exclude.to_vec(),
            known,
        })
    }

    /// Names of layers not to build.
    fn absent(&self) -> Vec<String> {
        self.known
            .iter()
            .filter(|n| !self.wants(n))
            .cloned()
            .collect()
    }

    fn wants(&self, name: &str) -> bool {
        (self.only.is_empty() || self.only.iter().any(|n| n == name))
            && !self.exclude.iter().any(|n| n == name)
    }

    /// Tells a built-in plugin which layers to skip (so it skips featurizing them).
    fn apply_to_plugin(&self, def: &mut planetore_schema::PluginDef) {
        if self.only.is_empty() && self.exclude.is_empty() {
            return;
        }
        if def.options.contains_key("wasm") {
            let skip: Vec<serde_json::Value> = wasm_layer_names(def)
                .into_iter()
                .filter(|n| !self.wants(n))
                .map(serde_json::Value::String)
                .collect();
            def.options
                .insert("exclude_layers".into(), serde_json::Value::Array(skip));
            return;
        }
        if def.name != "openmaptiles" {
            return;
        }
        let mut skip: Vec<serde_json::Value> = match def.options.get("exclude_layers") {
            Some(serde_json::Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        for n in planetore_openmaptiles::layers::NAMES {
            if !self.wants(n) {
                skip.push(serde_json::Value::String(n.to_string()));
            }
        }
        def.options
            .insert("exclude_layers".into(), serde_json::Value::Array(skip));
    }

    /// Registered layers that are not built.
    fn skipped(&self, layers: &planetore_core::LayerRegistry) -> Vec<planetore_core::LayerId> {
        layers
            .iter()
            .enumerate()
            .filter(|(_, l)| !self.wants(&l.name))
            .map(|(i, _)| i as planetore_core::LayerId)
            .collect()
    }
}

/// Layer names listed in a WASM plugin's `layers`.
fn wasm_layer_names(def: &planetore_schema::PluginDef) -> Vec<String> {
    match def.options.get("layers") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|l| l.as_str().or_else(|| l.get("id").and_then(|v| v.as_str())))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Once the `segmenter:` dictionary has started opening: with `--watch`, waits for it (an error
/// is reported per build); otherwise exits if it fails to open
fn await_segmenter(schema: &Schema, watch: bool) -> Result<()> {
    if watch {
        schema.wait_ready()?;
    } else if let Some(sg) = &schema.joins.segmenter {
        exit_if_segmenter_fails(sg.clone());
    }
    Ok(())
}

/// Opens the `segmenter:` dictionary concurrently with input setup and the first OSM pass. Exits if
/// it fails to open: its users would return strings unchanged, silently building unsegmented tiles.
fn exit_if_segmenter_fails(sg: planetore_schema::expr::SegmenterRef) {
    std::thread::spawn(move || {
        if let Err(e) = sg.wait() {
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "Error: segmenter: {e:#}");
            for m in planetore_core::cleanup::remove_registered() {
                let _ = writeln!(std::io::stderr(), "{m}");
            }
            std::process::exit(1);
        }
    });
}

/// Creates a built-in plugin from its name in the schema's `plugins` (layers are registered in
/// `schema.layers`).
fn make_plugin(
    def: &planetore_schema::PluginDef,
    schema: &mut Schema,
    max_zoom: u8,
) -> Result<Arc<dyn Plugin>> {
    if def.options.contains_key("wasm") {
        #[cfg(feature = "wasm")]
        return Ok(Arc::new(planetore_wasm::WasmPlugin::new(
            &def.name,
            &def.sources,
            &def.options,
            &mut schema.layers,
        )?));
        #[cfg(not(feature = "wasm"))]
        bail!("this planetore is built without WASM plugins (the 'wasm' feature)");
    }
    match def.name.as_str() {
        "openmaptiles" => Ok(Arc::new(planetore_openmaptiles::OpenMapTiles::new(
            &def.options,
            &mut schema.layers,
            max_zoom,
        )?)),
        other => bail!(
            "unknown plugin '{other}' (built-in plugins: openmaptiles; for a WASM plugin, give 'wasm: path.wasm')"
        ),
    }
}

/// `auto` derives the size from free memory; anything else goes through parse_size.
fn parse_chunk_size(s: &str) -> Result<usize> {
    if s.trim().eq_ignore_ascii_case("auto") {
        Ok(auto_chunk_size(
            planetore_core::stats::available_memory_bytes(),
        ))
    } else {
        parse_size(s)
    }
}

fn parse_memory_size(s: &str) -> Result<Option<u64>> {
    if s.trim().eq_ignore_ascii_case("auto") {
        Ok(None)
    } else {
        parse_size(s).map(|b| Some(b as u64))
    }
}

/// 1/8 of free memory clamped to 64 MiB..1 GiB; 512 MiB if free memory is unknown.
fn auto_chunk_size(available: Option<u64>) -> usize {
    match available {
        Some(b) => ((b / 8) as usize).clamp(64 << 20, 1 << 30),
        None => 512 << 20,
    }
}

/// Sizes like 512M, 2G or 1.5GiB. K / M / G / T step by 1024, and a trailing `B` / `iB` is
/// optional (`MB` and `MiB` both mean 1024 × 1024).
fn parse_size(s: &str) -> Result<usize> {
    let s = s.trim();
    let split = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (num, unit) = (s[..split].trim(), s[split..].trim());
    let unit = unit.to_ascii_uppercase();
    let unit = unit
        .strip_suffix("IB")
        .or(unit.strip_suffix('B'))
        .unwrap_or(&unit);
    let mul: u64 = match unit {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => bail!("unknown size unit in '{s}' (K / M / G / T, optionally followed by B or iB)"),
    };
    let bytes = if let Ok(n) = num.parse::<u64>() {
        n.checked_mul(mul)
    } else {
        let f: f64 = num.parse().with_context(|| format!("bad size '{s}'"))?;
        ensure!(f.is_finite() && f >= 0.0, "bad size '{s}'");
        let b = (f * mul as f64).round();
        (b < u64::MAX as f64).then_some(b as u64)
    };
    let bytes = bytes.with_context(|| format!("size '{s}' is too large"))?;
    usize::try_from(bytes).with_context(|| format!("size '{s}' is too large"))
}

/// `z/x/y`, or `z/lon,lat` (the tile containing that point).
fn parse_tile(s: &str) -> Result<TileCoord> {
    let parts: Vec<&str> = s.split('/').collect();
    let (z, x, y) = match parts.as_slice() {
        [z, x, y] => (z.parse::<u8>()?, x.parse::<u32>()?, y.parse::<u32>()?),
        [z, lonlat] if lonlat.contains(',') => {
            let z: u8 = z.parse()?;
            let (lon, lat) = lonlat.split_once(',').unwrap();
            let (lon, lat): (f64, f64) = (lon.trim().parse()?, lat.trim().parse()?);
            if !(-180.0..=180.0).contains(&lon) || !(-90.0..=90.0).contains(&lat) {
                bail!("'{s}': longitude must be in -180..180 and latitude in -90..90");
            }
            if z > 30 {
                bail!("tile zoom must be 30 or less, got {z}");
            }
            let p = planetore_core::geom::lonlat_to_world(lon, lat);
            let n = (1u64 << z) as f64;
            let cell = |v: f64| (v * n).floor().clamp(0.0, n - 1.0) as u32;
            let t = TileCoord::new(z, cell(p[0]), cell(p[1]));
            log::info!("tile {t} contains {lon},{lat}");
            return Ok(t);
        }
        _ => bail!("tile must be z/x/y or z/lon,lat, got '{s}'"),
    };
    if z > 30 || x as u64 >= 1u64 << z || y as u64 >= 1u64 << z {
        bail!("tile {z}/{x}/{y} is outside zoom {z}");
    }
    Ok(TileCoord::new(z, x, y))
}

fn merge(args: MergeArgs) -> Result<()> {
    let t = std::time::Instant::now();
    let inputs: Vec<&std::path::Path> = args.inputs.iter().map(PathBuf::as_path).collect();
    ensure_output_is_not_an_input(&args.output, inputs.iter().copied())?;
    let h =
        planetore_core::pmtiles::merge_files(&inputs, &args.output, args.tile_compression, None)?;
    log::info!(
        "merged {} files into {}: {} tiles ({} unique) in {:.1}s",
        inputs.len(),
        args.output.display(),
        h.tiles,
        h.tile_contents,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

fn join(args: JoinArgs) -> Result<()> {
    let t = std::time::Instant::now();
    let inputs: Vec<&std::path::Path> = args.inputs.iter().map(PathBuf::as_path).collect();
    ensure_output_is_not_an_input(&args.output, inputs.iter().copied())?;
    let rename = args
        .rename
        .iter()
        .map(|r| match r.split_once(':') {
            Some((from, to)) if !from.is_empty() && !to.is_empty() => {
                Ok((from.to_string(), to.to_string()))
            }
            _ => anyhow::bail!("--rename {r}: expected OLD:NEW"),
        })
        .collect::<Result<_>>()?;
    let opts = planetore_core::join::JoinOptions {
        exclude: args.exclude_layers,
        layers: args.layers,
        rename,
        merge_layers: args.merge_layers,
        include_attrs: args.include_attrs,
        exclude_attrs: args.exclude_attrs,
        min_zoom: args.min_zoom,
        max_zoom: args.max_zoom,
        compression: args.tile_compression,
    };
    let h = planetore_core::join::join_files(&inputs, &args.output, &opts)?;
    log::info!(
        "joined {} tilesets into {}: {} tiles ({} unique) in {:.1}s",
        inputs.len(),
        args.output.display(),
        h.tiles,
        h.tile_contents,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

fn extract(args: ExtractArgs) -> Result<()> {
    let t = std::time::Instant::now();
    ensure_output_is_not_an_input(
        &args.output,
        [Some(args.input.as_path()), args.polygon.as_deref()]
            .into_iter()
            .flatten(),
    )?;
    ensure!(
        args.bounds.is_some() || args.polygon.is_some() || args.zoom.is_some(),
        "pass --bounds, --polygon or --zoom"
    );
    let ex = planetore_core::extract::Extract {
        bounds: match args.bounds {
            Some(Bounds::Box(b)) => Some(b),
            _ => None,
        },
        polygon: args
            .polygon
            .as_deref()
            .map(planetore_sources::poly::read_polygon)
            .transpose()?,
        zooms: args.zoom,
    };
    let h = planetore_core::extract::extract_file(
        &args.input,
        &args.output,
        &ex,
        args.tile_compression,
    )?;
    log::info!(
        "extracted {} tiles ({} unique) from {} into {} in {:.1}s",
        h.tiles,
        h.tile_contents,
        args.input.display(),
        args.output.display(),
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

fn prune(args: PruneArgs) -> Result<()> {
    let t = std::time::Instant::now();
    ensure_output_is_not_an_input(&args.output, [args.input.as_path(), args.style.as_path()])?;
    let text = download::read_text(&args.style)?;
    let style: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("parse {}", download::shown_path(&args.style)))?;
    let sources = stylecheck::vector_sources(&style, &args.sources)?;
    let mut keep = stylecheck::keep_for_style(&style, &sources);
    ensure!(
        !keep.is_empty(),
        "no layer of the style uses the vector sources {}",
        sources.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    for k in keep.values_mut() {
        if args.keep_fields {
            k.fields = None;
        }
        if args.all_zooms {
            k.zooms.clear();
        }
    }
    let meta = planetore_core::mbtiles::open_as_pmtiles(&args.input)?.metadata()?;
    let tiles = stylecheck::tile_layers(&meta);
    let dropped: Vec<&str> = tiles
        .keys()
        .filter(|l| !keep.contains_key(*l))
        .map(String::as_str)
        .collect();
    if !dropped.is_empty() {
        log::info!("dropping layers: {}", dropped.join(", "));
    }
    for (name, k) in &keep {
        if let (Some(fields), Some(tl)) = (&k.fields, tiles.get(name)) {
            let gone: Vec<&str> = tl
                .fields
                .iter()
                .filter(|f| !fields.contains(*f))
                .map(String::as_str)
                .collect();
            if !gone.is_empty() {
                let shown = gone.iter().take(8).copied().collect::<Vec<_>>().join(", ");
                let more = gone.len().saturating_sub(8);
                log::info!(
                    "{name}: dropping {} fields: {shown}{}",
                    gone.len(),
                    if more > 0 {
                        format!(" and {more} more")
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
    let h =
        planetore_core::prune::prune_file(&args.input, &args.output, &keep, args.tile_compression)?;
    let size = |p: &std::path::Path| -> u64 {
        if p.is_dir() {
            walk_size(p)
        } else {
            std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
        }
    };
    let (before, after) = (size(&args.input), size(&args.output));
    log::info!(
        "pruned {} into {}: {} tiles ({} unique), {} -> {} ({:.1}%) in {:.1}s",
        args.input.display(),
        args.output.display(),
        h.tiles,
        h.tile_contents,
        human_bytes(before),
        human_bytes(after),
        after as f64 / before.max(1) as f64 * 100.0,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

fn human_bytes(n: u64) -> String {
    let n = n as f64;
    if n >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.2} GiB", n / 1024.0 / 1024.0 / 1024.0)
    } else if n >= 1024.0 * 1024.0 {
        format!("{:.1} MiB", n / 1024.0 / 1024.0)
    } else {
        format!("{:.1} KiB", n / 1024.0)
    }
}

/// Total size of the files under a directory.
fn walk_size(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => walk_size(&e.path()),
            _ => e.metadata().map(|m| m.len()).unwrap_or(0),
        })
        .sum()
}

fn convert(args: ConvertArgs) -> Result<()> {
    let t = std::time::Instant::now();
    ensure_output_is_not_an_input(&args.output, [args.input.as_path()])?;
    let w = planetore_core::mbtiles::convert(
        &args.input,
        &args.output,
        args.tile_compression,
        args.tile_type,
    )?;
    log::info!(
        "converted {} to {}: {} tiles ({} unique) in {:.1}s",
        args.input.display(),
        args.output.display(),
        w.tiles,
        w.tile_contents,
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Reads and decompresses one tile as MVT (PMTiles, MBTiles, directory or URL; MLT is converted
/// to MVT).
fn read_tile(path: &std::path::Path, tile: TileCoord) -> Result<Option<Vec<u8>>> {
    use planetore_core::mbtiles;
    let of_type = |t: u8| TileType::from_header(t).unwrap_or_default();
    let (data, tile_type) = if let Some(url) = path.to_str().filter(|s| download::is_url(s)) {
        let r = remote::RemotePmtiles::open(url)?;
        (r.tile(tile)?, of_type(r.header.tile_type))
    } else if path.is_dir() {
        match planetore_core::files::read_dir_tile(path, tile)? {
            Some((d, t)) => (Some(d), t),
            None => (None, TileType::Mvt),
        }
    } else if mbtiles::is_mbtiles(path)? {
        let r = mbtiles::Reader::open(path)?;
        let data = r
            .tile(tile)?
            .map(|d| {
                if d.starts_with(&[0x1f, 0x8b]) {
                    planetore_core::pmtiles::gunzip(&d)
                } else {
                    Ok(d)
                }
            })
            .transpose()?;
        (data, r.writer_options()?.tile_type)
    } else {
        let r = planetore_core::pmtiles::PmtilesReader::open(path)?;
        (r.tile(tile)?, of_type(r.header.tile_type))
    };
    data.map(|d| tile_type.to_mvt(d)).transpose()
}

fn inspect(args: InspectArgs) -> Result<()> {
    use planetore_core::mbtiles;
    if let Some(t) = args.tile {
        let tile = parse_tile(&t)?;
        let Some(data) = read_tile(&args.file, tile)? else {
            bail!("tile {tile} is not in {}", download::shown_path(&args.file));
        };
        let mut layers = planetore_core::mvt::decode_tile(&data)?;
        if !args.layer.is_empty() {
            layers.retain(|l| args.layer.contains(&l.name));
        }
        let out = if args.geojson {
            dump::tile_geojson(tile, &layers)
        } else {
            dump::tile_json(&layers)
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if let Some(url) = args.file.to_str().filter(|s| download::is_url(s)) {
        let r = remote::RemotePmtiles::open(url)?;
        if args.attributes || args.layers || args.largest.is_some() {
            bail!(
                "--attributes / --layers / --largest read every tile; download {} and give its path",
                http::shown(url)
            );
        }
        if !args.layer.is_empty() {
            bail!("--layer goes with --tile or --attributes");
        }
        let sm = r.summary()?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&dump::summary_json(&sm))?
            );
        } else {
            println!("{}", dump::summary(&sm)?);
        }
        return Ok(());
    }
    let r = mbtiles::open_as_pmtiles(&args.file)?;
    if args.geojson {
        let zooms = args.zoom.unwrap_or((r.header.max_zoom, r.header.max_zoom));
        return dump::all_geojson(&r, zooms, &args.layer, &mut std::io::stdout().lock());
    }
    if args.attributes {
        let zooms = args.zoom.unwrap_or((r.header.max_zoom, r.header.max_zoom));
        let a = stats::attributes(&r, zooms, &args.layer)?;
        if args.json {
            let v = stats::attributes_json(&a, zooms, 20);
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else {
            print!("{}", stats::attributes_table(&a, zooms, 8));
        }
        return Ok(());
    }
    if !args.layer.is_empty() {
        bail!("--layer goes with --tile or --attributes");
    }
    if args.json {
        let mut out = serde_json::Map::new();
        if args.layers {
            out.insert(
                "layers".into(),
                stats::table_json(&stats::collect(&r, args.zoom)?),
            );
        }
        if let Some(n) = args.largest {
            out.insert(
                "largest".into(),
                stats::largest_json(&stats::largest(&r, args.zoom, n)?),
            );
        }
        if out.is_empty() {
            out = dump::summary_json(&dump::Summary::of(&r)?);
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if args.layers || args.largest.is_some() {
        if args.layers {
            print!("{}", stats::table(&stats::collect(&r, args.zoom)?));
        }
        if let Some(n) = args.largest {
            if args.layers {
                println!();
            }
            print!(
                "{}",
                stats::largest_table(&stats::largest(&r, args.zoom, n)?)
            );
        }
        return Ok(());
    }
    println!("{}", dump::summary(&dump::Summary::of(&r)?)?);
    Ok(())
}

fn check_style(args: CheckStyleArgs) -> Result<()> {
    // Arguments are style then tiles; say so if they were swapped (a tileset in the style position).
    if is_tileset(&args.style) {
        bail!(
            "{} looks like a tileset: the arguments are the style first, then the tiles \
             (planetore check-style STYLE.json TILES)",
            download::shown_path(&args.style)
        );
    }
    let text = download::read_text(&args.style)?;
    let style: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("parse {}", download::shown_path(&args.style)))?;
    let sources = stylecheck::vector_sources(&style, &args.sources)?;
    // For a URL tileset only the metadata is read (checking values would need every tile).
    if let Some(url) = args.tiles.to_str().filter(|s| download::is_url(s)) {
        if args.values {
            bail!(
                "--values reads every tile; download {} and give its path",
                http::shown(url)
            );
        }
        let report = stylecheck::check(
            &style,
            &sources,
            &remote::RemotePmtiles::open(url)?.metadata()?,
        );
        return finish_style_check(&report, &sources, &args);
    }
    let r = planetore_core::mbtiles::open_as_pmtiles(&args.tiles)?;
    let mut report = stylecheck::check(&style, &sources, &r.metadata()?);
    if args.values {
        let wanted = stylecheck::compared_fields(&style, &sources);
        let values = stylecheck::tile_values(&r, args.zoom, &wanted)?;
        stylecheck::check_values(&style, &sources, &values, &mut report);
    }
    finish_style_check(&report, &sources, &args)
}

fn finish_style_check(
    report: &stylecheck::Report,
    sources: &std::collections::BTreeSet<String>,
    args: &CheckStyleArgs,
) -> Result<()> {
    if args.json {
        let v = stylecheck::json(report, sources, args.values);
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print!("{}", stylecheck::text(report, sources, args.values));
    }
    if report.has_errors() {
        bail!("the style uses source-layers or fields that the tiles do not have");
    }
    Ok(())
}

fn compare(args: CompareArgs) -> Result<()> {
    if let Some(t) = &args.tile {
        let tile = parse_tile(t)?;
        let layers = |path: &std::path::Path| -> Result<Vec<planetore_core::mvt::DecodedLayer>> {
            let mut ls = match read_tile(path, tile)? {
                Some(d) => planetore_core::mvt::decode_tile(&d)?,
                None => Vec::new(),
            };
            if !args.layer.is_empty() {
                ls.retain(|l| args.layer.contains(&l.name));
            }
            Ok(ls)
        };
        let (a, b) = (layers(&args.a)?, layers(&args.b)?);
        if args.by_id {
            print!(
                "{}",
                dump::diff_tile_by_id(
                    &a,
                    &b,
                    &download::shown_path(&args.a),
                    &download::shown_path(&args.b),
                    args.examples,
                )
            );
            return Ok(());
        }
        print!(
            "{}",
            dump::diff_tile(
                &a,
                &b,
                &download::shown_path(&args.a),
                &download::shown_path(&args.b)
            )
        );
        return Ok(());
    }
    for p in [&args.a, &args.b] {
        if p.to_str().is_some_and(download::is_url) {
            bail!(
                "comparing whole tilesets reads every tile; download {} and give its path \
                 (--tile reads one tile from a URL)",
                download::shown_path(p)
            );
        }
    }
    let a = planetore_core::mbtiles::open_as_pmtiles(&args.a)?;
    let b = planetore_core::mbtiles::open_as_pmtiles(&args.b)?;
    let (sa, sb) = rayon::join(
        || stats::collect(&a, args.zoom),
        || stats::collect(&b, args.zoom),
    );
    let (sa, sb) = (sa?, sb?);
    if args.json {
        let mut out = serde_json::json!({
            "a": args.a.display().to_string(),
            "b": args.b.display().to_string(),
            "layers": stats::compare_json(&sa, &sb, args.all),
        });
        if args.tiles {
            let d = stats::diff_tiles(&a, &b, args.zoom)?;
            out["tiles"] = serde_json::json!({
                "same": d.same,
                "differ": d.differ.len(),
                "only_a": d.only_a,
                "only_b": d.only_b,
                "differ_examples": d.differ.iter().take(10).map(|t| t.to_string()).collect::<Vec<_>>(),
            });
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    print!("{}", stats::compare_table(&sa, &sb, args.all));
    if args.tiles {
        let d = stats::diff_tiles(&a, &b, args.zoom)?;
        println!(
            "tiles: {} same, {} differ, {} only in {}, {} only in {}",
            d.same,
            d.differ.len(),
            d.only_a,
            args.a.display(),
            d.only_b,
            args.b.display()
        );
        for t in d.differ.iter().take(10) {
            println!("  differ: {t}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_ranges() {
        assert_eq!(parse_zoom_range("10"), Ok((10, 10)));
        assert_eq!(parse_zoom_range("6..14"), Ok((6, 14)));
        assert_eq!(parse_zoom_range("0-14"), Ok((0, 14)));
        assert_eq!(parse_zoom_range(" 3 - 5 "), Ok((3, 5)));
        for bad in ["x", "1..", "-3", "6..x", "1-2-3", ""] {
            let e = parse_zoom_range(bad).unwrap_err();
            assert!(e.contains("`6..14` or `6-14`"), "{bad}: {e}");
        }
        assert!(
            parse_zoom_range("9..3")
                .unwrap_err()
                .contains("9 is above 3")
        );
    }

    #[test]
    fn warns_about_empty_output() {
        let mut stats = planetore_core::pipeline::BuildStats::default();
        let w = empty_output_warning(&stats, false).unwrap();
        assert!(w.contains("no features"), "{w}");
        stats.source_features = 5;
        let w = empty_output_warning(&stats, false).unwrap();
        assert!(w.contains("5 source features matched no layer"), "{w}");
        assert!(empty_output_warning(&stats, true).is_none());
        stats.tiles = 1;
        assert!(empty_output_warning(&stats, false).is_none());
    }

    #[test]
    fn tile_from_lonlat() {
        let t = |s| {
            parse_tile(s)
                .map(|t| t.to_string())
                .map_err(|e| e.to_string())
        };
        assert_eq!(t("14/14552/6451").unwrap(), "14/14552/6451");
        // Tokyo Station
        assert_eq!(t("14/139.7671,35.6812").unwrap(), "14/14552/6451");
        assert_eq!(t("0/0,0").unwrap(), "0/0/0");
        assert_eq!(t("2/180,-90").unwrap(), "2/3/3");
        assert!(t("14/35.6812").is_err());
        assert!(t("14/200,35").is_err());
        assert!(t("2/4/0").is_err());
        assert!(t("31/0/0").is_err());
    }

    #[test]
    fn chunk_size() {
        assert_eq!(parse_chunk_size("16M").unwrap(), 16 << 20);
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("512k").unwrap(), 512 << 10);
        assert_eq!(parse_size("32MiB").unwrap(), 32 << 20);
        assert_eq!(parse_size("32 MB").unwrap(), 32 << 20);
        assert_eq!(parse_size("2GB").unwrap(), 2 << 30);
        assert_eq!(parse_size("1.5G").unwrap(), 3 << 29);
        assert_eq!(parse_size("0.5 gib").unwrap(), 1 << 29);
        assert_eq!(parse_size("100B").unwrap(), 100);
        assert!(parse_size("32X").is_err());
        assert!(parse_size("M").is_err());
        assert!(parse_size("-1M").is_err());
        assert!(parse_size("99999999999T").is_err());
        assert_eq!(auto_chunk_size(None), 512 << 20);
        assert_eq!(auto_chunk_size(Some(1 << 30)), 128 << 20);
        assert_eq!(auto_chunk_size(Some(64 << 30)), 1 << 30);
        assert_eq!(auto_chunk_size(Some(16 << 20)), 64 << 20);
        assert!(parse_chunk_size("auto").unwrap() >= 64 << 20);
    }
}
