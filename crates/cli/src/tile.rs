//! `planetore tile`: turns vector files into tiles without writing a schema (tippecanoe-style).
//!
//! Builds a schema with one source and layer per file (or a single layer with `--layer`) and
//! point/line/polygon rules with `all_attributes: true`, then runs it through the same path as
//! `build`. `--print-schema` prints that schema, as a starting point for hand editing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Settings for building the schema
pub struct TileSchema<'a> {
    pub files: &'a [PathBuf],
    /// Layer name per file (`-L NAME:FILE`), in the order of `files`; missing entries are unnamed
    pub layer_names: &'a [Option<String>],
    /// Single layer for all files (`None` means one layer per file)
    pub layer: Option<&'a str>,
    pub name: Option<&'a str>,
    pub attribution: Option<&'a str>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Drop features from oversized tiles (`drop_as_needed`)
    pub drop_as_needed: bool,
    /// Merge features with equal attributes in tiles over the limit (layer `coalesce_as_needed`)
    pub coalesce_as_needed: bool,
    /// Drop strategy (`densest` / `fraction` / `smallest`; layer `drop_as_needed`)
    pub drop_strategy: Option<&'static str>,
    /// How to pick features to merge into nearby ones (`densest` / `fraction` / `smallest`;
    /// layer `coalesce_as_needed`)
    pub coalesce_strategy: Option<&'static str>,
    /// Point clustering distance in pixels (`cluster`)
    pub cluster: Option<f64>,
    /// How clustered point values are combined (attribute, `sum` / `mean` / `min` / `max` /
    /// `comma`)
    pub accumulate: &'a [(String, String)],
    /// Thin points at low zooms (rate, base_zoom; base_zoom defaults to the max zoom)
    pub drop_rate: Option<(f64, Option<u8>)>,
    /// Apply `drop_rate` to lines and polygons too
    pub drop_lines: bool,
    pub drop_polygons: bool,
    /// Route features into layers by an attribute value (attribute name, and the values found in
    /// the data). Features with a value go to the layer named after it, the rest to the usual
    /// layer (OSM excluded).
    pub layer_from: Option<(&'a str, Vec<String>)>,
    /// Generate external feature IDs from the row and source numbers (so features from different
    /// files in the same layer do not collide)
    pub generate_ids: bool,
    /// Line and polygon simplification tolerance in pixels on a 256-pixel tile
    /// (`simplify_tolerance`); default if `None`
    pub simplification: Option<f64>,
    /// Buffer kept outside the tile in pixels on a 256-pixel tile (`buffer`); default if `None`
    pub buffer: Option<f64>,
    /// Input CRS (`crs` of every source)
    pub crs: Option<&'a str>,
    /// Attributes to keep / exclude (keep all if empty; `*` and `?` wildcards)
    pub include: &'a [String],
    pub exclude: &'a [String],
    /// Attribute types (name, type; `types` of `all_attributes`)
    pub types: &'a [(String, String)],
    /// Attribute used as feature ID (only values parsable as integers; otherwise the source ID)
    pub id_attribute: Option<&'a str>,
    /// Feature filter expression (`${...}` or its body); only features where it is true
    pub filter: Option<&'a str>,
    /// Settings written to the schema's `output:`
    pub output: TileOutput<'a>,
    /// Write paths relative to this directory (where the schema goes); absolute if `None`
    pub paths_from: Option<&'a Path>,
    /// Keep tiny lines and polygons as a segment or square (`keep_small` on line and polygon rules)
    pub keep_small: bool,
    /// Simplify adjacent polygons with aligned shared borders (layer `shared_borders`)
    pub shared_borders: bool,
    /// Store the number of nearby points in attribute `point_density` (layer
    /// `point_density: true`)
    pub point_density: bool,
    /// Simplify with Visvalingam-Whyatt (layer `simplify_algorithm: visvalingam`)
    pub visvalingam: bool,
    /// No simplification at the max zoom (`simplify_at_max_zoom: 0` on line and polygon rules)
    pub simplify_only_low_zooms: bool,
    /// Simplify lines keeping shared nodes (layer `shared_nodes`)
    pub shared_nodes: bool,
    /// Whether to clip to tiles (layer `clip`: `false` or `single_tile`; clip if `None`)
    pub clip: Option<&'static str>,
    /// Thin clustered points (layer `gamma`)
    pub gamma: Option<f64>,
    /// Multiplier of points kept per zoom with `drop_rate` (`drop_rate.retain_multiplier`)
    pub retain_multiplier: Option<f64>,
    /// Feature order (layer `order_by`): (attribute, or size if `None`; descending)
    pub order_by: &'a [(Option<String>, bool)],
}

/// `p` relative to directory `base`. Both are made absolute and `.` / `..` are folded lexically.
/// Stays absolute if nothing but the root is shared (e.g. `/tmp` and `/home`). A trailing `/`
/// (directory output) is kept.
pub fn relative_path(p: &Path, base: &Path) -> String {
    use std::path::Component;
    let norm = |p: &Path| {
        let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let mut out = PathBuf::new();
        for c in abs.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                c => out.push(c),
            }
        }
        out
    };
    let (target, base) = (norm(p), norm(base));
    let pc: Vec<Component> = target.components().collect();
    let bc: Vec<Component> = base.components().collect();
    let common = pc.iter().zip(&bc).take_while(|(a, b)| a == b).count();
    let mut s = if common < 2 {
        target.to_string_lossy().into_owned()
    } else {
        let mut out = PathBuf::new();
        for _ in common..bc.len() {
            out.push("..");
        }
        for c in &pc[common..] {
            out.push(c);
        }
        if out.as_os_str().is_empty() {
            ".".to_string()
        } else {
            out.to_string_lossy().into_owned()
        }
    };
    if p.to_string_lossy().ends_with('/') && !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Settings written to the schema's `output:` (`None` fields are omitted)
#[derive(Default)]
pub struct TileOutput<'a> {
    pub path: Option<&'a Path>,
    /// `world` or `west,south,east,north`
    pub bounds: Option<&'a str>,
    pub tile_type: Option<&'a str>,
    pub tile_compression: Option<&'a str>,
    pub max_tile_size: Option<u64>,
    pub max_tile_features: Option<u64>,
    pub fail_on_oversize: bool,
    pub tilestats: bool,
    /// tilestats limits (attribute count, distinct values counted, values listed)
    pub tilestats_limits: [Option<u64>; 3],
}

impl TileSchema<'_> {
    /// Path as written to the schema (relative to `paths_from` if set, otherwise absolute)
    fn path_str(&self, p: &Path) -> String {
        match self.paths_from {
            Some(base) => relative_path(p, base),
            None => {
                let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
                let mut s = abs.to_string_lossy().into_owned();
                if p.to_string_lossy().ends_with('/') && !s.ends_with('/') {
                    s.push('/');
                }
                s
            }
        }
    }
}

/// Body of a `--where` expression inside `${...}`
fn filter_body(f: &str) -> &str {
    let f = f.trim();
    f.strip_prefix("${")
        .and_then(|b| b.strip_suffix('}'))
        .unwrap_or(f)
}

/// File name without extension (including one before `.gz` / `.zip`)
fn stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut s = name.as_str();
    for _ in 0..2 {
        match s.rsplit_once('.') {
            Some((head, _)) if !head.is_empty() => s = head,
            _ => break,
        }
        if !name.ends_with(".gz") && !name.ends_with(".zip") {
            break;
        }
    }
    // OSM `hokkaido-latest.osm.pbf` -> `hokkaido-latest`
    let s = s
        .strip_suffix(".osm")
        .filter(|h| !h.is_empty())
        .unwrap_or(s);
    s.to_string()
}

/// Layer name grouping per-mesh files (for PLATEAU or Fundamental Geospatial Data file names)
fn group_layer(stem: &str) -> Option<String> {
    plateau_layer(stem).or_else(|| fgd_layer(stem))
}

/// Feature type (`BldA`, `RdEdg`, `DEM5A`, ...) from a Fundamental Geospatial Data (GSI) file name
/// `FG-GML-{mesh}-{type}-{date}-{seq}` (DEM: `FG-GML-{mesh}-{mesh}-{mesh}-DEM5A-{date}`)
fn fgd_layer(stem: &str) -> Option<String> {
    stem.strip_prefix("FG-GML-")?
        .split('-')
        .find(|t| t.bytes().any(|b| b.is_ascii_alphabetic()) && *t != "ALL")
        .map(str::to_string)
}

/// Layer name from a PLATEAU (3D city model) file name `{mesh}_{type}_{EPSG}[_{option}]_op`
/// (`bldg`, `tran`; `urf_boka`, `luse_park` when the option is alphabetic). Files with the same
/// name share a layer, bundling per-mesh files.
fn plateau_layer(stem: &str) -> Option<String> {
    let s = stem.strip_suffix("_op").unwrap_or(stem);
    let mut it = s.split('_');
    let (mesh, kind, epsg) = (it.next()?, it.next()?, it.next()?);
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    if !(6..=10).contains(&mesh.len())
        || !digits(mesh)
        || !digits(epsg)
        || kind.is_empty()
        || !kind.bytes().all(|b| b.is_ascii_lowercase())
    {
        return None;
    }
    let mut name = kind.to_string();
    for opt in it {
        if !digits(opt) {
            name.push('_');
            name.push_str(opt);
        }
    }
    Some(name)
}

/// XML in a zip that does not become a layer (CityGML code lists and metadata; extracted anyway,
/// since code lists are looked up when reading GML)
fn is_ancillary(inner: &Path) -> bool {
    let xml = inner
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("xml"));
    xml && inner
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("codelists") || n.eq_ignore_ascii_case("metadata"))
}

/// Replaces directories with the readable files under them, recursively, sorted by name (as with
/// zips, PLATEAU and Fundamental Geospatial Data files are grouped by feature type). Skips names
/// starting with `.`, `__MACOSX`, and code list / metadata XML. `names` are layer names in the
/// order of `files` (a directory's name applies to all files in it).
pub fn expand_dirs(
    files: &[PathBuf],
    names: &[Option<String>],
) -> Result<(Vec<PathBuf>, Vec<Option<String>>)> {
    // Do not walk a directory twice through symlinks (also stops on cycles)
    fn walk(
        dir: &Path,
        root: &Path,
        seen: &mut BTreeSet<PathBuf>,
        out: &mut Vec<PathBuf>,
    ) -> Result<()> {
        let real = std::fs::canonicalize(dir).with_context(|| format!("{}", dir.display()))?;
        if !seen.insert(real) {
            return Ok(());
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("read {}", dir.display()))?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()
            .with_context(|| format!("read {}", dir.display()))?;
        entries.sort();
        for p in entries {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.starts_with('.') || name == "__MACOSX" {
                continue;
            }
            if p.is_dir() {
                walk(&p, root, seen, out)?;
            } else if (planetore_sources::infer_type(&p).is_some()
                || planetore_sources::archive::is_archive(&p))
                && !is_ancillary(p.strip_prefix(root).unwrap_or(&p))
            {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out_files = Vec::new();
    let mut out_names = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let name = names.get(i).cloned().flatten();
        if !f.is_dir() {
            out_files.push(f.clone());
            out_names.push(name);
            continue;
        }
        let mut found = Vec::new();
        walk(f, f, &mut BTreeSet::new(), &mut found)?;
        if found.is_empty() {
            bail!("{} has no file planetore can read", f.display());
        }
        out_names.extend(std::iter::repeat_n(name, found.len()));
        out_files.extend(found);
    }
    Ok((out_files, out_names))
}

/// Tags making closed OSM ways and relations areas (a simplified version of osmium's and iD's
/// rules). `area=no` is never an area; `area=yes` and `type=multipolygon` / `boundary` relations
/// always are.
const OSM_AREA: &str = "area != 'no' and (area == 'yes' or in(type, 'multipolygon', 'boundary') \
    or has(building) or has(building:part) or has(landuse) or has(leisure) or has(amenity) \
    or has(shop) or has(tourism) or has(historic) or has(military) or has(office) or has(craft) \
    or has(place) or has(water) or has(area:highway) \
    or (has(natural) and not in(natural, 'coastline', 'cliff', 'ridge', 'arete', 'tree_row', 'earth_bank')) \
    or (has(man_made) and not in(man_made, 'pipeline', 'embankment', 'cutline', 'breakwater', 'groyne', 'dyke')) \
    or (has(aeroway) and not in(aeroway, 'runway', 'taxiway', 'parking_position')) \
    or in(power, 'plant', 'substation', 'generator', 'transformer') \
    or in(waterway, 'riverbank', 'dock', 'boatyard', 'dam') \
    or in(railway, 'platform', 'station') or in(public_transport, 'platform', 'station'))";

fn is_gpkg(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gpkg"))
}

fn is_csv(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("tsv"))
}

/// Longitude / latitude column names (compared lowercased; earlier entries win)
const LON_NAMES: [&str; 7] = ["lon", "lng", "long", "longitude", "経度", "x", "x座標"];
const LAT_NAMES: [&str; 5] = ["lat", "latitude", "緯度", "y", "y座標"];

/// Detects the format of a file copied from stdin by its content and returns the extension (CSV
/// if undecided). For gzip, detects from the decompressed head and appends `.gz`.
pub fn sniff_extension(path: &Path) -> Result<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut head = Vec::new();
    file.take(4096).read_to_end(&mut head)?;
    if head.is_empty() {
        bail!("standard input is empty");
    }
    if head.starts_with(b"\x1f\x8b") {
        let file = std::fs::File::open(path)?;
        let mut inner = Vec::new();
        // Decompress only the head (if corrupt, decide from what was readable)
        let _ = flate2::read::MultiGzDecoder::new(file)
            .take(4096)
            .read_to_end(&mut inner);
        return Ok(format!("{}.gz", sniff_bytes(&inner)));
    }
    Ok(sniff_bytes(&head).to_string())
}

/// Format (extension) from the leading bytes
fn sniff_bytes(head: &[u8]) -> &'static str {
    let magic: [(&[u8], &str); 4] = [
        (b"PK\x03\x04", "zip"),
        (b"SQLite format 3\0", "gpkg"),
        (b"fgb\x03", "fgb"),
        (b"PAR1", "parquet"),
    ];
    if let Some((_, ext)) = magic.iter().find(|(m, _)| head.starts_with(m)) {
        return ext;
    }
    // OSM PBF has OSMHeader in the first blob header (after the 4-byte length)
    if head
        .get(4..head.len().min(64))
        .is_some_and(|h| h.windows(9).any(|w| w == b"OSMHeader"))
    {
        return "osm.pbf";
    }
    let text = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(0);
    match text.get(start) {
        Some(b'{' | b'[' | 0x1e) => "geojson",
        Some(b'<') if String::from_utf8_lossy(text).contains("<kml") => "kml",
        Some(b'<') if String::from_utf8_lossy(text).contains("<gpx") => "gpx",
        Some(b'<') if String::from_utf8_lossy(text).contains("<osm") => "osm",
        Some(b'<') => "gml",
        _ => "csv",
    }
}

/// Geometry (WKT / WKB) column names, tried when there are no longitude / latitude columns
const GEOMETRY_NAMES: [&str; 7] = [
    "wkt",
    "geometry",
    "geom",
    "the_geom",
    "wkb_geometry",
    "shape",
    "ジオメトリ",
];

/// CSV delimiter and location column settings (`lon` and `lat`, or `geometry`)
fn csv_columns(path: &Path) -> Result<(char, Vec<(&'static str, String)>)> {
    use std::io::{BufRead, BufReader};
    let encoding = planetore_sources::text_encoding::detect(BufReader::new(
        std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?,
    ))?;
    let mut first = Vec::new();
    BufReader::new(std::fs::File::open(path)?).read_until(b'\n', &mut first)?;
    let first = first.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&first);
    let header = encoding.decode_without_bom_handling(first).0.into_owned();
    let delimiter = [',', '\t', ';', '|']
        .into_iter()
        .max_by_key(|d| (header.matches(*d).count(), *d == ','))
        .unwrap();
    let columns: Vec<String> = header
        .trim_end_matches(['\r', '\n'])
        .split(delimiter)
        .map(|c| c.trim().trim_matches('"').to_string())
        .collect();
    let find = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| columns.iter().find(|c| c.to_lowercase() == *n).cloned())
    };
    if let (Some(lon), Some(lat)) = (find(&LON_NAMES), find(&LAT_NAMES)) {
        return Ok((delimiter, vec![("lon", lon), ("lat", lat)]));
    }
    // Annotated names such as `latitude (WGS84)` (and Japanese equivalents). Columns in the world
    // geodetic system win, Tokyo datum columns are chosen last and then set the CRS to Tokyo.
    // `x`, `y` and `long` are not matched with annotations, as they collide with columns like
    // `x_min` or `long_name`.
    let annotated = |names: &[&str]| {
        names
            .iter()
            .filter(|n| !matches!(**n, "x" | "y" | "long"))
            .find_map(|n| {
                columns
                    .iter()
                    .filter_map(|c| {
                        let (base, datum) = split_annotation(c);
                        (base == *n).then_some((datum, c))
                    })
                    .min_by_key(|(d, _)| *d)
                    .map(|(d, c)| (d, c.clone()))
            })
    };
    if let (Some((dlon, lon)), Some((dlat, lat))) = (annotated(&LON_NAMES), annotated(&LAT_NAMES)) {
        let mut options = vec![("lon", lon), ("lat", lat)];
        if dlon == Datum::Tokyo && dlat == Datum::Tokyo {
            options.push(("crs", "EPSG:4301".to_string()));
        }
        return Ok((delimiter, options));
    }
    if let Some(geometry) = find(&GEOMETRY_NAMES) {
        return Ok((delimiter, vec![("geometry", geometry)]));
    }
    bail!(
        "{}: no longitude / latitude or geometry columns among {columns:?} \
         (looked for {} and {}, or {}); write a schema with `lon` and `lat` (or `geometry`) \
         for this source and use `planetore build`",
        path.display(),
        LON_NAMES.join("/"),
        LAT_NAMES.join("/"),
        GEOMETRY_NAMES.join("/")
    )
}

/// Datum given by a column name annotation (in order of preference)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Datum {
    World,
    Unknown,
    Tokyo,
}

/// Splits a column name into the lowercased base name (before `(`, `[`, `_`, space, etc.) and
/// the datum of its annotation
fn split_annotation(column: &str) -> (String, Datum) {
    let lower = column.to_lowercase();
    let cut = lower
        .char_indices()
        .find(|(_, c)| {
            matches!(
                c,
                '(' | '（' | '[' | '［' | '【' | '_' | ' ' | '　' | ':' | '：' | '/'
            )
        })
        .map_or(lower.len(), |(i, _)| i);
    let (base, note) = lower.split_at(cut);
    let datum = if note.contains("日本測地系") || note.contains("tokyo") {
        Datum::Tokyo
    } else if note.contains("世界測地系")
        || note.contains("wgs")
        || note.contains("jgd")
        || note.contains("4326")
        || note.contains("6668")
    {
        Datum::World
    } else {
        Datum::Unknown
    };
    (base.to_string(), datum)
}

/// YAML string (JSON syntax is valid YAML)
fn q(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

/// One schema source (name, path, settings)
struct SourceDef {
    name: String,
    path: PathBuf,
    options: Vec<(&'static str, String)>,
    /// Format (when a zip holds files of different formats, split into one source per format)
    kind: Option<&'static str>,
    /// Files to read inside the zip (all if empty)
    files: Vec<String>,
    /// OSM (PBF or XML); points, lines and polygons are split by tags
    osm: bool,
}

impl SourceDef {
    /// The settings part of YAML `{path: ..., settings}` (a sequence of `, key: value`)
    fn yaml_options(&self) -> String {
        let mut o: String = self
            .kind
            .map(|k| format!(", type: {k}"))
            .into_iter()
            .chain(self.options.iter().map(|(k, v)| format!(", {k}: {}", q(v))))
            .collect();
        if !self.files.is_empty() {
            let fs: Vec<String> = self.files.iter().map(|f| q(f)).collect();
            o.push_str(&format!(", files: [{}]", fs.join(", ")));
        }
        o
    }
}

/// Path inside a zip (`/`-separated)
fn inner_str(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether the path is in a directory named after an encoding (e.g. `Shift-JIS/` and `UTF-8/` in
/// National Land Numerical Information zips)
fn in_encoding_dir(p: &Path) -> bool {
    p.parent().is_some_and(|d| {
        d.components().any(|c| {
            let c = c.as_os_str().to_string_lossy().to_ascii_lowercase();
            ["utf", "shift", "sjis", "jis", "euc", "cp932"]
                .iter()
                .any(|k| c.contains(k))
        })
    })
}

/// Picks the files to read in a zip, one of each when the same data is packed in several formats
/// or encodings (e.g. National Land Numerical Information):
/// - GML `.xml` is skipped if files in other formats exist
/// - Files with the same name (minus extension) in different formats or in encoding-named
///   directories are read once (FlatGeobuf, GeoPackage, GeoParquet, GeoJSON, Shapefile, ...
///   in that order; within a format, the one in the UTF-8 directory)
///
/// Skipped files are logged.
fn pick_zip_files(zip: &Path, inner: &mut Vec<PathBuf>) {
    use planetore_sources::infer_type;
    let is_xml = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"))
    };
    if inner.iter().any(|p| !is_xml(p)) {
        let before = inner.len();
        inner.retain(|p| !is_xml(p));
        if inner.len() < before {
            log::info!(
                "{}: not reading {} GML (.xml) file(s), as the zip has other formats",
                zip.display(),
                before - inner.len()
            );
        }
    }
    const ORDER: [&str; 9] = [
        "flatgeobuf",
        "geopackage",
        "geoparquet",
        "geojson",
        "shapefile",
        "csv",
        "kml",
        "gpx",
        "gml",
    ];
    let rank = |p: &Path| {
        let k = infer_type(p).unwrap_or("");
        let utf = inner_str(p).to_ascii_lowercase().contains("utf");
        (
            ORDER.iter().position(|o| *o == k).unwrap_or(ORDER.len()),
            !utf,
        )
    };
    let mut by_stem: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for p in inner.iter() {
        by_stem.entry(stem(p)).or_default().push(p.clone());
    }
    let mut drop: BTreeSet<PathBuf> = BTreeSet::new();
    for (name, ps) in &by_stem {
        if ps.len() < 2 {
            continue;
        }
        let kinds: BTreeSet<_> = ps.iter().map(|p| infer_type(p)).collect();
        if kinds.len() < 2 && !ps.iter().all(|p| in_encoding_dir(p)) {
            // Same format in another directory (e.g. per year) is distinct data
            continue;
        }
        let best = ps.iter().min_by_key(|p| rank(p)).unwrap();
        log::info!(
            "{}: '{name}' is in the zip {} times; reading {} (not {})",
            zip.display(),
            ps.len(),
            inner_str(best),
            ps.iter()
                .filter(|p| *p != best)
                .map(|p| inner_str(p))
                .collect::<Vec<_>>()
                .join(", ")
        );
        drop.extend(ps.iter().filter(|p| *p != best).cloned());
    }
    inner.retain(|p| !drop.contains(p));
}

/// Builds the schema (YAML) from the file list
pub fn schema_yaml(t: &TileSchema) -> Result<String> {
    let limit = planetore_core::tileid::MAX_ZOOM;
    if t.min_zoom > t.max_zoom || t.max_zoom > limit {
        bail!(
            "bad zoom range {}..{} (max {limit})",
            t.min_zoom,
            t.max_zoom
        );
    }
    let (sources, layers) = plan(t)?;
    render(t, &sources, &layers)
}

/// One layer: name, and (source, file within it ($source_layer)) pairs
struct LayerDef {
    name: String,
    parts: Vec<(String, Option<String>)>,
}

/// Decides sources and layers from the files
fn plan(t: &TileSchema) -> Result<(Vec<SourceDef>, Vec<LayerDef>)> {
    if t.files.is_empty() {
        bail!("no input files");
    }
    if let Some(c) = t.crs {
        planetore_sources::external::Crs::parse(c).with_context(|| format!("--crs {c}"))?;
    }
    // Names come from file names (_2, _3, ... on collision). GeoPackages with several tables get
    // one source per table; zips with several readable files get one layer per file (selected
    // by `$source_layer`).
    fn uniquer() -> impl FnMut(String) -> String {
        let mut used = BTreeSet::new();
        move |base: String| {
            let base = if base.is_empty() {
                "data".to_string()
            } else {
                base
            };
            let mut name = base.clone();
            let mut n = 2;
            while !used.insert(name.clone()) {
                name = format!("{base}_{n}");
                n += 1;
            }
            name
        }
    }
    let mut source_name = uniquer();
    let mut layer_name = uniquer();
    // Reserve `-L` names first (a colliding file-name-derived name gets `_2`)
    for n in t.layer_names.iter().flatten() {
        layer_name(n.clone());
    }
    let mut sources: Vec<SourceDef> = Vec::new();
    let mut layers: Vec<LayerDef> = Vec::new();
    // Per-feature-type layers of PLATEAU / Fundamental Geospatial Data (name -> index in layers)
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    // `named` is the name given to the file (files with the same name share a layer)
    let mut add_layer =
        |stem: String, source: &str, filter: Option<String>, named: Option<&str>| {
            let part = (source.to_string(), filter);
            let group = match named {
                Some(n) => Some(format!("\0{n}")),
                None => group_layer(&stem),
            };
            match group {
                Some(kind) => match groups.get(&kind) {
                    Some(&i) => layers[i].parts.push(part),
                    None => {
                        groups.insert(kind.clone(), layers.len());
                        // Given names (marked with `\0`) are kept; feature type names get `_2`
                        // on collision
                        let name = match kind.strip_prefix('\0') {
                            Some(n) => n.to_string(),
                            None => layer_name(kind),
                        };
                        layers.push(LayerDef {
                            name,
                            parts: vec![part],
                        });
                    }
                },
                None => layers.push(LayerDef {
                    name: layer_name(stem),
                    parts: vec![part],
                }),
            }
        };
    for (i, f) in t.files.iter().enumerate() {
        let named = t.layer_names.get(i).and_then(|n| n.as_deref());
        let path = std::path::absolute(f).with_context(|| format!("{}", f.display()))?;
        if !path.exists() {
            bail!("{} does not exist", f.display());
        }
        if is_gpkg(&path) {
            let tables = planetore_sources::gpkg::feature_tables(&path)
                .with_context(|| format!("{}", path.display()))?;
            if tables.len() > 1 {
                for table in tables {
                    let name = source_name(table.clone());
                    add_layer(table.clone(), &name, None, named);
                    sources.push(SourceDef {
                        name,
                        path: path.clone(),
                        options: vec![("layer", table)],
                        kind: None,
                        files: Vec::new(),
                        osm: false,
                    });
                }
                continue;
            }
        }
        if planetore_sources::archive::is_zip(&path) {
            let mut inner = planetore_sources::archive::list(&path)
                .with_context(|| format!("{}", path.display()))?;
            inner.retain(|i| !is_ancillary(i));
            if inner.len() > 1 {
                // Readable files per format in this source (candidates when extracted)
                let mut all: BTreeMap<&str, usize> = BTreeMap::new();
                for i in &inner {
                    *all.entry(planetore_sources::infer_type(i).unwrap_or(""))
                        .or_default() += 1;
                }
                pick_zip_files(&path, &mut inner);
                // One source per format; files with the same name ($source_layer) go to separate
                // sources
                let mut buckets: Vec<(&str, Vec<&PathBuf>)> = Vec::new();
                for i in &inner {
                    let kind = planetore_sources::infer_type(i).unwrap_or("");
                    match buckets
                        .iter_mut()
                        .find(|(k, fs)| *k == kind && fs.iter().all(|f| stem(f) != stem(i)))
                    {
                        Some((_, fs)) => fs.push(i),
                        None => buckets.push((kind, vec![i])),
                    }
                }
                let kinds = all.len();
                for (kind, fs) in buckets {
                    let name = source_name(stem(&path));
                    for i in &fs {
                        let s = stem(i);
                        add_layer(s.clone(), &name, Some(s), named);
                    }
                    // When reading only some files of that format, list their paths in the zip
                    let files = if fs.len() < all[kind] {
                        fs.iter().map(|f| inner_str(f)).collect()
                    } else {
                        Vec::new()
                    };
                    sources.push(SourceDef {
                        name,
                        path: path.clone(),
                        options: Vec::new(),
                        kind: (kinds > 1 && !kind.is_empty()).then_some(kind),
                        files,
                        osm: false,
                    });
                }
                continue;
            }
        }
        let mut options = Vec::new();
        if is_csv(&path) {
            let (delimiter, columns) = csv_columns(&path)?;
            options.extend(columns);
            if delimiter != ',' {
                options.push(("delimiter", delimiter.to_string()));
            }
        }
        let name = source_name(stem(&path));
        add_layer(stem(&path), &name, None, named);
        let osm = planetore_sources::infer_type(&path) == Some("osm");
        sources.push(SourceDef {
            name,
            path,
            options,
            kind: None,
            files: Vec::new(),
            osm,
        });
    }
    if let Some(c) = t.crs {
        for s in sources.iter_mut().filter(|s| !s.osm) {
            // --crs overrides the CRS derived from column names (Tokyo datum)
            s.options.retain(|(k, _)| *k != "crs");
            s.options.push(("crs", c.to_string()));
        }
    }
    Ok((sources, layers))
}

/// Guesses the max zoom from feature spacing (similar to tippecanoe's `-zg`).
///
/// Sorts all vertices (subsampled if many) in Morton order, takes the geometric mean of
/// neighbor distances as the spacing, and returns the smallest zoom at which that spacing is at
/// least [`GUESS_SPACING_PX`] pixels on a 256-pixel tile (`min_zoom` to 15).
pub fn guess_max_zoom(t: &TileSchema, tmp_dir: &Path) -> Result<u8> {
    let (sources, _) = plan(t)?;
    let mut unpacker = planetore_sources::archive::Unpacker::new(tmp_dir);
    let mut sample = MortonSample::default();
    // Skip OSM: buildings and roads would give a far too fine spacing, so only external data
    // decides (14 for OSM alone)
    for s in sources.iter().filter(|s| !s.osm) {
        let paths = [s.path.clone()];
        let files = (!s.files.is_empty()).then_some(s.files.as_slice());
        let kind = match s.kind {
            Some(k) => Some(k),
            None => planetore_sources::infer_source_type(&s.path, &paths, files),
        }
        .with_context(|| format!("unknown file type: {}", s.path.display()))?;
        let options = s
            .options
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.clone())))
            .collect();
        for path in unpacker.expand_matching(&paths, Some(kind), files)? {
            planetore_sources::read_external(kind, &path, &options, &mut |f| {
                let g = &f.geoms;
                g.points.iter().for_each(|p| sample.push(*p));
                g.lines.iter().flatten().for_each(|p| sample.push(*p));
                g.polygons
                    .iter()
                    .flatten()
                    .flatten()
                    .for_each(|p| sample.push(*p));
                Ok(())
            })
            .with_context(|| format!("read {}", path.display()))?;
        }
    }
    let spacing = sample.spacing();
    let z = match spacing {
        Some(d) => ((GUESS_SPACING_PX / (256.0 * d)).log2().ceil()).clamp(0.0, 15.0) as u8,
        None => 14,
    };
    let z = z.max(t.min_zoom);
    log::info!(
        "guessed maxzoom {z} from {} vertices (typical spacing {})",
        sample.seen,
        spacing.map_or("unknown".into(), |d| format!(
            "{:.0} m at the equator",
            d * 40_075_016.7
        ))
    );
    Ok(z)
}

/// Spacing in pixels that the guessed zoom targets
const GUESS_SPACING_PX: f64 = 4.0;

/// Collects Morton codes of vertices (keeping every other one when there are too many, to bound
/// memory)
#[derive(Default)]
struct MortonSample {
    codes: Vec<u64>,
    /// Keep one in this many (a power of 2)
    stride: u64,
    seen: u64,
}

impl MortonSample {
    const MAX: usize = 1 << 24;

    fn push(&mut self, p: [f64; 2]) {
        self.seen += 1;
        let stride = self.stride.max(1);
        if !(self.seen - 1).is_multiple_of(stride) {
            return;
        }
        let q = |v: f64| (v.clamp(0.0, 1.0) * u32::MAX as f64) as u32;
        self.codes
            .push(interleave(q(p[0])) | (interleave(q(p[1])) << 1));
        if self.codes.len() >= Self::MAX {
            let mut i = 0;
            self.codes.retain(|_| {
                i += 1;
                i % 2 == 1
            });
            self.stride = stride * 2;
        }
    }

    /// Geometric mean of neighbor distances (world coordinates, 0 to 1), ignoring coincident
    /// points
    fn spacing(&mut self) -> Option<f64> {
        self.codes.sort_unstable();
        self.codes.dedup();
        let xy = |c: u64| {
            let s = u32::MAX as f64;
            (deinterleave(c) as f64 / s, deinterleave(c >> 1) as f64 / s)
        };
        let (mut sum, mut n) = (0.0, 0u64);
        for w in self.codes.windows(2) {
            let (a, b) = (xy(w[0]), xy(w[1]));
            let d = (a.0 - b.0).hypot(a.1 - b.1);
            if d > 0.0 {
                sum += d.ln();
                n += 1;
            }
        }
        (n > 0).then(|| (sum / n as f64).exp())
    }
}

/// Spreads the bits of a 32-bit value to every other bit
fn interleave(v: u32) -> u64 {
    let mut x = v as u64;
    x = (x | (x << 16)) & 0x0000_ffff_0000_ffff;
    x = (x | (x << 8)) & 0x00ff_00ff_00ff_00ff;
    x = (x | (x << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333;
    (x | (x << 1)) & 0x5555_5555_5555_5555
}

/// Inverse of [`interleave`] (gathers the even bits)
fn deinterleave(v: u64) -> u32 {
    let mut x = v & 0x5555_5555_5555_5555;
    x = (x | (x >> 1)) & 0x3333_3333_3333_3333;
    x = (x | (x >> 2)) & 0x0f0f_0f0f_0f0f_0f0f;
    x = (x | (x >> 4)) & 0x00ff_00ff_00ff_00ff;
    x = (x | (x >> 8)) & 0x0000_ffff_0000_ffff;
    ((x | (x >> 16)) & 0x0000_0000_ffff_ffff) as u32
}

/// Writes the schema YAML
fn render(t: &TileSchema, sources: &[SourceDef], layers: &[LayerDef]) -> Result<String> {
    let title = t
        .name
        .map(str::to_string)
        .or_else(|| t.layer.map(str::to_string))
        .unwrap_or_else(|| match t.files {
            // Even with one source per table, the name comes from the first file
            [f] if !stem(f).is_empty() => stem(f),
            _ => sources[0].name.clone(),
        });
    let mut y = String::new();
    writeln!(
        y,
        "# Schema made by planetore tile (all attributes are kept)"
    )?;
    writeln!(y, "name: {}", q(&title))?;
    if let Some(a) = t.attribution {
        writeln!(y, "attribution: {}", q(a))?;
    }
    writeln!(y, "minzoom: {}", t.min_zoom)?;
    writeln!(y, "maxzoom: {}", t.max_zoom)?;
    let o = &t.output;
    let mut out = String::new();
    if let Some(p) = o.path {
        writeln!(out, "  path: {}", q(&t.path_str(p)))?;
    }
    if let Some(b) = o.bounds {
        writeln!(out, "  bounds: {}", q(b))?;
    }
    if let Some(v) = o.tile_type {
        writeln!(out, "  tile_type: {v}")?;
    }
    if let Some(v) = o.tile_compression {
        writeln!(out, "  tile_compression: {v}")?;
    }
    if let Some(v) = o.max_tile_size {
        writeln!(out, "  max_tile_size: {v}")?;
    }
    if let Some(v) = o.max_tile_features {
        writeln!(out, "  max_tile_features: {v}")?;
    }
    if o.fail_on_oversize {
        writeln!(out, "  fail_on_oversize: true")?;
    }
    let limits: Vec<String> = ["attributes_limit", "sample_values_limit", "values_limit"]
        .iter()
        .zip(o.tilestats_limits)
        .filter_map(|(k, v)| v.map(|v| format!("{k}: {v}")))
        .collect();
    if !limits.is_empty() {
        writeln!(out, "  tilestats: {{{}}}", limits.join(", "))?;
    } else if o.tilestats {
        writeln!(out, "  tilestats: true")?;
    }
    if !out.is_empty() {
        writeln!(y, "output:\n{}", out.trim_end())?;
    }
    writeln!(y, "sources:")?;
    for s in sources {
        writeln!(
            y,
            "  {}: {{path: {}{}}}",
            q(&s.name),
            q(&t.path_str(&s.path)),
            s.yaml_options()
        )?;
    }
    writeln!(y, "layers:")?;
    let drop = t.drop_as_needed;
    // Attributes to keep; GeoJSON tippecanoe settings (`tippecanoe.*`) are not output
    let all_attributes = |tippecanoe: bool| {
        let mut exclude = t.exclude.to_vec();
        if tippecanoe {
            exclude.push("tippecanoe.*".into());
        }
        if t.include.is_empty() && exclude.is_empty() && t.types.is_empty() {
            return "true".to_string();
        }
        let list = |v: &[String]| v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", ");
        let mut parts = Vec::new();
        if !t.include.is_empty() {
            parts.push(format!("include: [{}]", list(t.include)));
        }
        if !exclude.is_empty() {
            parts.push(format!("exclude: [{}]", list(&exclude)));
        }
        if !t.types.is_empty() {
            let types: Vec<String> = t
                .types
                .iter()
                .map(|(k, v)| format!("{}: {}", q(k), q(v)))
                .collect();
            parts.push(format!("types: {{{}}}", types.join(", ")));
        }
        format!("{{{}}}", parts.join(", "))
    };
    // Honor per-feature tippecanoe settings (minzoom / maxzoom) in GeoJSON
    let osm: BTreeSet<&str> = sources
        .iter()
        .filter(|s| s.osm)
        .map(|s| s.name.as_str())
        .collect();
    let geojson: BTreeSet<&str> = sources
        .iter()
        .filter(|s| {
            s.path.as_os_str() == "-" || planetore_sources::infer_type(&s.path) == Some("geojson")
        })
        .map(|s| s.name.as_str())
        .collect();
    let (lo, hi) = (t.min_zoom, t.max_zoom);
    let zooms = format!(
        ", min_zoom: \"${{coalesce(int(tippecanoe.minzoom), {lo})}}\", max_zoom: \"${{coalesce(int(tippecanoe.maxzoom), {hi})}}\""
    );
    // Only for line and polygon rules
    let small = &format!(
        "{}{}",
        if t.keep_small {
            ", keep_small: true"
        } else {
            ""
        },
        if t.simplify_only_low_zooms {
            ", simplify_at_max_zoom: 0"
        } else {
            ""
        }
    );
    let rules = |y: &mut String,
                 names: &[&str],
                 filter: &[&str],
                 route: Route<'_>|
     -> std::fmt::Result {
        // All entries of an include_when map must hold
        let mut conds = Vec::new();
        match filter {
            [] => {}
            [f] => conds.push(format!("$source_layer: {}", q(f))),
            fs => conds.push(format!(
                "$source_layer: [{}]",
                fs.iter().map(|f| q(f)).collect::<Vec<_>>().join(", ")
            )),
        }
        if let (Route::Only(v), Some((key, _))) = (route, &t.layer_from) {
            conds.push(format!("{}: {}", q(key), q(v)));
        }
        let when = if conds.is_empty() {
            String::new()
        } else {
            format!(", include_when: {{{}}}", conds.join(", "))
        };
        let tippecanoe = names.iter().any(|n| geojson.contains(n));
        let z = if tippecanoe { zooms.as_str() } else { "" };
        let all = all_attributes(tippecanoe);
        let mut id = t.id_attribute.map_or(String::new(), |a| {
            format!(", id: {{tag: {}, type: integer}}", q(a))
        });
        // Per-rule settings are appended after the ID, which is the same for every rule
        let buffer = t.buffer.map_or(String::new(), |b| format!(", buffer: {b}"));
        id += &buffer;
        // --where: exclude features where it is not true (an exclude_when list means "any")
        let unless = t
            .filter
            .map(|f| q(&format!("${{not ({})}}", filter_body(f))));
        // Exclude features routed to another layer by value
        let routed = match (route, &t.layer_from) {
            (Route::Except, Some((key, values))) if !values.is_empty() => Some(format!(
                "{{{}: [{}]}}",
                q(key),
                values.iter().map(|v| q(v)).collect::<Vec<_>>().join(", ")
            )),
            _ => None,
        };
        // OSM rules are not routed by value, so routed features are not excluded either
        let osm_exclude = unless
            .as_ref()
            .map_or(String::new(), |u| format!(", exclude_when: {u}"));
        let excludes: Vec<&String> = unless.iter().chain(routed.iter()).collect();
        let exclude = match excludes.as_slice() {
            [] => String::new(),
            [e] => format!(", exclude_when: {e}"),
            es => format!(
                ", exclude_when: [{}]",
                es.iter().map(|e| e.as_str()).collect::<Vec<_>>().join(", ")
            ),
        };
        let (osm_names, names): (Vec<&str>, Vec<&str>) =
            names.iter().partition(|n| osm.contains(*n));
        // OSM features are not routed by value
        let osm_names = if matches!(route, Route::Only(_)) {
            Vec::new()
        } else {
            osm_names
        };
        let list = |ns: &[&str]| match ns {
            [n] => q(n),
            ns => format!(
                "[{}]",
                ns.iter().map(|n| q(n)).collect::<Vec<_>>().join(", ")
            ),
        };
        if !osm_names.is_empty() {
            let source = list(&osm_names);
            // OSM: points are tagged nodes, polygons closed ways and relations with area tags,
            // lines the other ways
            let simplify = t
                .simplification
                .map_or(String::new(), |s| format!(", simplify_tolerance: {s}"))
                + small;
            let area = q(&format!("${{{OSM_AREA}}}"));
            let closed_area = q(&format!("${{$closed and ({OSM_AREA})}}"));
            let line_exclude = match &unless {
                Some(u) => format!("[{closed_area}, {u}]"),
                None => closed_area,
            };
            writeln!(
                y,
                "      - {{source: {source}, geometry: point{osm_exclude}{id}, all_attributes: {all}}}"
            )?;
            writeln!(
                y,
                "      - {{source: {source}, geometry: line, exclude_when: {line_exclude}{simplify}{id}, all_attributes: {all}}}"
            )?;
            writeln!(
                y,
                "      - {{source: {source}, geometry: polygon, include_when: {area}{osm_exclude}{simplify}{id}, all_attributes: {all}}}"
            )?;
        }
        if names.is_empty() {
            return Ok(());
        }
        // --generate-ids: one rule per source, with IDs from row and source numbers (no
        // collisions with other files in the same layer)
        let groups: Vec<Vec<&str>> = if t.generate_ids {
            names.iter().map(|n| vec![*n]).collect()
        } else {
            vec![names]
        };
        for names in groups {
            let source = list(&names);
            let id = if t.generate_ids {
                let k = sources.iter().position(|s| s.name == names[0]).unwrap_or(0);
                let id = format!("${{$id * {} + {k}}}", sources.len());
                format!(", id: {}{buffer}", q(&id))
            } else {
                id.clone()
            };
            for g in ["point", "line", "polygon"] {
                let simplify = match t.simplification {
                    Some(s) if g != "point" => format!(", simplify_tolerance: {s}"),
                    _ => String::new(),
                } + if g != "point" { small } else { "" };
                writeln!(
                    y,
                    "      - {{source: {source}, geometry: {g}{when}{exclude}{z}{simplify}{id}, all_attributes: {all}}}"
                )?;
            }
        }
        Ok(())
    };
    let head = |y: &mut String, id: &str| -> std::fmt::Result {
        writeln!(y, "  - id: {}", q(id))?;
        if drop {
            writeln!(
                y,
                "    drop_as_needed: {}",
                t.drop_strategy.unwrap_or("true")
            )?;
        }
        if let Some(s) = t.coalesce_strategy {
            writeln!(y, "    coalesce_as_needed: {s}")?;
        } else if t.coalesce_as_needed {
            writeln!(y, "    coalesce_as_needed: true")?;
        }
        if let Some(d) = t.cluster {
            let mut ops: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for (name, op) in t.accumulate {
                ops.entry(op.as_str()).or_default().push(q(name));
            }
            let ops: String = ops
                .iter()
                .map(|(op, names)| format!(", {op}: [{}]", names.join(", ")))
                .collect();
            writeln!(y, "    cluster: {{distance: {d}{ops}}}")?;
        }
        if let Some((rate, base)) = t.drop_rate {
            let mut base = base.map_or(String::new(), |b| format!(", base_zoom: {b}"));
            if t.drop_lines {
                base += ", lines: true";
            }
            if let Some(m) = t.retain_multiplier {
                base += &format!(", retain_multiplier: {m}");
            }
            if t.drop_polygons {
                base += ", polygons: true";
            }
            writeln!(y, "    drop_rate: {{rate: {rate}{base}}}")?;
        }
        // Border- and node-preserving simplification follows the rule's simplification settings
        let shared = || -> String {
            let mut w = Vec::new();
            if let Some(s) = t.simplification {
                w.push(format!("tolerance: {s}"));
            }
            if t.simplify_only_low_zooms {
                w.push("at_max_zoom: 0".to_string());
            }
            if w.is_empty() {
                "true".to_string()
            } else {
                format!("{{{}}}", w.join(", "))
            }
        };
        if t.shared_borders {
            writeln!(y, "    shared_borders: {}", shared())?;
        }
        if t.shared_nodes {
            writeln!(y, "    shared_nodes: {}", shared())?;
        }
        if t.visvalingam {
            writeln!(y, "    simplify_algorithm: visvalingam")?;
        }
        if let Some(c) = t.clip {
            writeln!(y, "    clip: {c}")?;
        }
        if let Some(g) = t.gamma {
            writeln!(y, "    gamma: {g}")?;
        }
        if t.point_density {
            writeln!(y, "    point_density: true")?;
        }
        if !t.order_by.is_empty() {
            let keys: Vec<String> = t
                .order_by
                .iter()
                .map(|(a, desc)| {
                    let key = match a {
                        Some(a) => format!("attribute: {}", q(a)),
                        None => "size: true".to_string(),
                    };
                    if *desc {
                        format!("{{{key}, descending: true}}")
                    } else {
                        format!("{{{key}}}")
                    }
                })
                .collect();
            writeln!(y, "    order_by: [{}]", keys.join(", "))?;
        }
        writeln!(y, "    features:")
    };
    // When routing by value, the usual layer's rules exclude features with a value, and each
    // value's layer gets rules for the non-OSM sources
    let (base, values): (Route<'_>, &[String]) = match &t.layer_from {
        Some((_, values)) => (Route::Except, values),
        None => (Route::All, &[]),
    };
    let external: Vec<&str> = sources
        .iter()
        .filter(|s| !s.osm)
        .map(|s| s.name.as_str())
        .collect();
    let route_into = |y: &mut String, layer: &str| -> std::fmt::Result {
        if values.iter().any(|v| v == layer) && !external.is_empty() {
            rules(y, &external, &[], Route::Only(layer))?;
        }
        Ok(())
    };
    let mut named: BTreeSet<&str> = BTreeSet::new();
    match t.layer {
        Some(layer) => {
            head(&mut y, layer)?;
            let all: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
            rules(&mut y, &all, &[], base)?;
            route_into(&mut y, layer)?;
            named.insert(layer);
        }
        None => {
            for layer in layers {
                head(&mut y, &layer.name)?;
                named.insert(&layer.name);
                // Per-file sources share one set of rules; files inside a zip are selected per
                // source by $source_layer
                let whole: Vec<&str> = layer
                    .parts
                    .iter()
                    .filter(|p| p.1.is_none())
                    .map(|p| p.0.as_str())
                    .collect();
                if !whole.is_empty() {
                    rules(&mut y, &whole, &[], base)?;
                }
                let mut inner: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                for (source, filter) in &layer.parts {
                    if let Some(f) = filter {
                        inner.entry(source).or_default().push(f);
                    }
                }
                for (source, filters) in inner {
                    rules(&mut y, &[source], &filters, base)?;
                }
                route_into(&mut y, &layer.name)?;
            }
        }
    }
    for v in values {
        if !named.contains(v.as_str()) && !external.is_empty() {
            head(&mut y, v)?;
            route_into(&mut y, v)?;
        }
    }
    Ok(y)
}

/// Features a rule takes (routing by `layer_from` value)
#[derive(Clone, Copy)]
enum Route<'a> {
    /// No routing
    All,
    /// Exclude features with a value
    Except,
    /// Only features with this value
    Only(&'a str),
}

/// Collects values of the `layer_from` attribute from non-OSM sources (in order of appearance,
/// at most `limit` distinct values)
pub fn layer_values(
    t: &TileSchema,
    key: &str,
    tmp_dir: &Path,
    limit: usize,
) -> Result<Vec<String>> {
    let (sources, _) = plan(t)?;
    let mut unpacker = planetore_sources::archive::Unpacker::new(tmp_dir);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut values = Vec::new();
    for s in sources.iter().filter(|s| !s.osm) {
        let paths = [s.path.clone()];
        let files = (!s.files.is_empty()).then_some(s.files.as_slice());
        let kind = match s.kind {
            Some(k) => Some(k),
            None => planetore_sources::infer_source_type(&s.path, &paths, files),
        }
        .with_context(|| format!("unknown file type: {}", s.path.display()))?;
        let options = s
            .options
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.clone())))
            .collect();
        for path in unpacker.expand_matching(&paths, Some(kind), files)? {
            planetore_sources::read_external(kind, &path, &options, &mut |f| {
                if let Some((_, v)) = f.props.iter().find(|(k, _)| k == key)
                    && !v.is_empty()
                    && !seen.contains(v)
                {
                    if seen.len() >= limit {
                        bail!("'{key}' has more than {limit} values; that is too many layers");
                    }
                    seen.insert(v.clone());
                    values.push(v.clone());
                }
                Ok(())
            })
            .with_context(|| format!("read {}", path.display()))?;
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_made_relative() {
        let r = |p: &str, b: &str| relative_path(Path::new(p), Path::new(b));
        assert_eq!(r("/w/data/a.geojson", "/w"), "data/a.geojson");
        assert_eq!(r("/w/data/a.geojson", "/w/recipes"), "../data/a.geojson");
        assert_eq!(
            r("/w/recipes/../data/./a.geojson", "/w/recipes/"),
            "../data/a.geojson"
        );
        assert_eq!(r("/w/out/", "/w"), "out/");
        assert_eq!(r("/w", "/w"), ".");
        // Stays absolute if nothing but the root is shared
        assert_eq!(r("/tmp/a.geojson", "/home/me"), "/tmp/a.geojson");
    }

    #[test]
    fn stems() {
        assert_eq!(stem(Path::new("a/parks.gpkg")), "parks");
        assert_eq!(stem(Path::new("roads.geojson.gz")), "roads");
        assert_eq!(stem(Path::new("water.shp.zip")), "water");
        assert_eq!(stem(Path::new("water.zip")), "water");
        assert_eq!(stem(Path::new("n.e.fgb")), "n.e");
        assert_eq!(
            stem(Path::new("hokkaido-latest.osm.pbf")),
            "hokkaido-latest"
        );
        assert_eq!(stem(Path::new("map.osm")), "map");
        assert_eq!(stem(Path::new("noext")), "noext");
    }

    #[test]
    fn crs_goes_to_every_source() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = ["a.geojson", "b.fgb"]
            .iter()
            .map(|n| {
                let p = dir.path().join(n);
                std::fs::write(&p, "").unwrap();
                p
            })
            .collect();
        let mut t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 14,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: Some("EPSG:6677"),
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        assert_eq!(y.matches(r#"crs: "EPSG:6677""#).count(), 2, "{y}");
        t.crs = Some("EPSG:99999");
        assert!(schema_yaml(&t).is_err());
        // Simplification applies only to line and polygon rules
        t.crs = None;
        t.simplification = Some(0.0);
        let y = schema_yaml(&t).unwrap();
        assert_eq!(y.matches("simplify_tolerance: 0").count(), 4, "{y}");
        assert!(!y.contains("geometry: point, simplify_tolerance"), "{y}");
    }

    #[test]
    fn sniffs_formats() {
        assert_eq!(
            sniff_bytes(b"  {\"type\": \"FeatureCollection\"}"),
            "geojson"
        );
        assert_eq!(sniff_bytes(b"\x1e{\"type\": \"Feature\"}"), "geojson");
        assert_eq!(sniff_bytes(b"\xef\xbb\xbfname,lon,lat\n"), "csv");
        assert_eq!(
            sniff_bytes(b"<?xml version=\"1.0\"?><kml xmlns=\"\">"),
            "kml"
        );
        assert_eq!(
            sniff_bytes(b"<?xml version=\"1.0\"?>\n<gpx version=\"1.1\">"),
            "gpx"
        );
        assert_eq!(
            sniff_bytes(b"<?xml version='1.0' encoding='UTF-8'?>\n<osm version=\"0.6\">"),
            "osm"
        );
        assert_eq!(
            sniff_bytes(b"\0\0\0\x0d\x0a\x09OSMHeader\x18\x10"),
            "osm.pbf"
        );
        assert_eq!(
            sniff_bytes(b"<?xml version=\"1.0\"?><gml:FeatureCollection>"),
            "gml"
        );
        assert_eq!(sniff_bytes(b"SQLite format 3\0...."), "gpkg");
        assert_eq!(sniff_bytes(b"PK\x03\x04...."), "zip");
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("in");
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, b"lon,lat\n141,43\n").unwrap();
        std::fs::write(&p, gz.finish().unwrap()).unwrap();
        assert_eq!(sniff_extension(&p).unwrap(), "csv.gz");
    }

    #[test]
    fn morton_round_trip() {
        for v in [0u32, 1, 0x1234_5678, u32::MAX] {
            assert_eq!(deinterleave(interleave(v)), v);
            assert_eq!(deinterleave(interleave(v) << 1 >> 1), v);
        }
    }

    /// Halving the spacing raises the guessed max zoom by one
    #[test]
    fn guesses_max_zoom_from_spacing() {
        let dir = tempfile::tempdir().unwrap();
        let guess = |step: f64, min_zoom: u8| {
            let mut s = String::new();
            for i in 0..40 {
                for j in 0..40 {
                    let (lon, lat) = (141.0 + i as f64 * step, 43.0 + j as f64 * step);
                    s.push_str(&format!(
                        "{{\"type\":\"Feature\",\"properties\":{{}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
                    ));
                }
            }
            let f = dir.path().join("grid.geojsonl");
            std::fs::write(&f, s).unwrap();
            let files = [f];
            let t = TileSchema {
                paths_from: None,
                keep_small: false,
                shared_borders: false,
                point_density: false,
                visvalingam: false,
                simplify_only_low_zooms: false,
                shared_nodes: false,
                clip: None,
                gamma: None,
                retain_multiplier: None,
                order_by: &[],
                output: Default::default(),
                files: &files,
                layer_names: &[],
                layer: None,
                name: None,
                attribution: None,
                min_zoom,
                max_zoom: 15,
                drop_as_needed: false,
                coalesce_as_needed: false,
                drop_strategy: None,
                coalesce_strategy: None,
                cluster: None,
                accumulate: &[],
                drop_rate: None,
                drop_lines: false,
                drop_polygons: false,
                layer_from: None,
                generate_ids: false,
                simplification: None,
                crs: None,
                include: &[],
                exclude: &[],
                types: &[],
                id_attribute: None,
                buffer: None,
                filter: None,
            };
            guess_max_zoom(&t, dir.path()).unwrap()
        };
        let a = guess(0.001, 0);
        assert!((10..=14).contains(&a), "{a}");
        assert_eq!(guess(0.0005, 0), a + 1);
        assert_eq!(guess(0.002, 0), a - 1);
        // Never below the min zoom
        assert_eq!(guess(1.0, 7), 7);
    }

    #[test]
    fn builds_a_schema() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("parks.geojson");
        let b = dir.path().join("sub").join("parks.fgb");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        let files = [a.clone(), b.clone()];
        let mut t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: Some("© test"),
            min_zoom: 2,
            max_zoom: 12,
            drop_as_needed: true,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        assert_eq!(s.name, "parks");
        assert_eq!((s.min_zoom, s.max_zoom), (2, 12));
        let names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["parks", "parks_2"]);
        assert!(y.contains("all_attributes: true"));
        assert!(s.layers.iter().all(|l| l.drop_as_needed));

        t.layer = Some("all");
        let s = planetore_schema::Schema::from_yaml(&schema_yaml(&t).unwrap(), dir.path()).unwrap();
        let names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["all"]);
        assert_eq!(s.rules.len(), 3);

        let missing = [dir.path().join("nope.geojson")];
        t.files = &missing;
        assert!(schema_yaml(&t).is_err());
        t.files = &[];
        assert!(schema_yaml(&t).is_err());
    }

    #[test]
    fn finds_csv_columns() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.csv");
        std::fs::write(&a, "id,name,Longitude,Latitude\n1,x,141,43\n").unwrap();
        assert_eq!(
            csv_columns(&a).unwrap(),
            (
                ',',
                vec![
                    ("lon", "Longitude".to_string()),
                    ("lat", "Latitude".to_string())
                ]
            )
        );
        // Shift_JIS header, tab-separated
        let b = dir.path().join("b.tsv");
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode("名称\t緯度\t経度\n駅\t43\t141\n");
        std::fs::write(&b, sjis).unwrap();
        assert_eq!(
            csv_columns(&b).unwrap(),
            (
                '\t',
                vec![("lon", "経度".to_string()), ("lat", "緯度".to_string())]
            )
        );
        let w = dir.path().join("w.csv");
        std::fs::write(&w, "id,WKT\n1,\"POINT (141 43)\"\n").unwrap();
        assert_eq!(
            csv_columns(&w).unwrap(),
            (',', vec![("geometry", "WKT".to_string())])
        );
        let c = dir.path().join("c.csv");
        std::fs::write(&c, "code;value\n1;2\n").unwrap();
        assert!(csv_columns(&c).is_err());
        // Annotated names; the world geodetic system columns win
        let a = dir.path().join("a.csv");
        std::fs::write(
            &a,
            "名称,緯度（日本測地系）,経度（日本測地系）,緯度（世界測地系）,経度（世界測地系）\n駅,1,2,3,4\n",
        )
        .unwrap();
        assert_eq!(
            csv_columns(&a).unwrap().1,
            vec![
                ("lon", "経度（世界測地系）".to_string()),
                ("lat", "緯度（世界測地系）".to_string())
            ]
        );
        // Tokyo datum only: also sets the CRS
        std::fs::write(&a, "名称,緯度(日本測地系),経度(日本測地系)\n駅,1,2\n").unwrap();
        assert_eq!(
            csv_columns(&a).unwrap().1,
            vec![
                ("lon", "経度(日本測地系)".to_string()),
                ("lat", "緯度(日本測地系)".to_string()),
                ("crs", "EPSG:4301".to_string())
            ]
        );
        std::fs::write(&a, "name,Latitude (WGS84),Longitude (WGS84)\nA,1,2\n").unwrap();
        assert_eq!(csv_columns(&a).unwrap().1[0].1, "Longitude (WGS84)");
        // x_min and y_max are not location columns
        std::fs::write(&a, "x_min,y_max\n1,2\n").unwrap();
        assert!(csv_columns(&a).is_err());
    }

    #[test]
    fn gpkg_tables_become_layers() {
        let dir = tempfile::tempdir().unwrap();
        let src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/external/areas.gpkg");
        let g = dir.path().join("two.gpkg");
        std::fs::copy(src, &g).unwrap();
        let conn = rusqlite::Connection::open(&g).unwrap();
        conn.execute_batch(
            "CREATE TABLE more AS SELECT * FROM areas;
             INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id)
               SELECT 'more', data_type, 'more', srs_id FROM gpkg_contents WHERE table_name = 'areas';
             INSERT INTO gpkg_geometry_columns
               SELECT 'more', column_name, geometry_type_name, srs_id, z, m
               FROM gpkg_geometry_columns WHERE table_name = 'areas';",
        )
        .unwrap();
        drop(conn);
        let files = [g];
        let t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 14,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        assert!(y.contains("layer: \"more\""), "{y}");
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        assert_eq!(s.name, "two");
        let names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["areas", "more"]);
    }

    #[test]
    fn named_layers() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = ["roads.geojson", "a.geojson", "b.geojson", "roads.fgb"]
            .iter()
            .map(|n| {
                let p = dir.path().join(n);
                std::fs::write(&p, "").unwrap();
                p
            })
            .collect();
        // roads.geojson is unnamed, a and b are "water", roads.fgb is "roads"
        let names = [
            None,
            Some("water".to_string()),
            Some("water".to_string()),
            Some("roads".to_string()),
        ];
        let t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &names,
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 14,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        assert!(y.contains("source: [\"a\", \"b\"]"), "{y}");
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        let mut names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        names.sort();
        // The file-name-derived roads yields to -L roads and becomes roads_2
        assert_eq!(names, ["roads", "roads_2", "water"]);
    }

    #[test]
    fn plateau_layers() {
        assert_eq!(
            plateau_layer("53393341_bldg_6697_2_op").as_deref(),
            Some("bldg")
        );
        assert_eq!(
            plateau_layer("533932_tran_6697_op").as_deref(),
            Some("tran")
        );
        assert_eq!(
            plateau_layer("533932_urf_6668_boka_op").as_deref(),
            Some("urf_boka")
        );
        assert_eq!(
            plateau_layer("533932_luse_6697_park_op").as_deref(),
            Some("luse_park")
        );
        assert_eq!(plateau_layer("51357451_bldg_6697").as_deref(), Some("bldg"));
        assert_eq!(plateau_layer("parks"), None);
        assert_eq!(plateau_layer("2024_roads_v2"), None);
        assert_eq!(plateau_layer("12345678_Bldg_6697_op"), None);
    }

    #[test]
    fn fgd_layers() {
        assert_eq!(
            group_layer("FG-GML-533946-AdmArea-20230101-0001").as_deref(),
            Some("AdmArea")
        );
        assert_eq!(
            group_layer("FG-GML-644142-BldA-20230101-0001").as_deref(),
            Some("BldA")
        );
        assert_eq!(
            group_layer("FG-GML-5339-46-00-DEM5A-20130702").as_deref(),
            Some("DEM5A")
        );
        assert_eq!(group_layer("FG-GML-533946-ALL-20230101"), None);
        assert_eq!(group_layer("parks"), None);
    }

    #[test]
    fn plateau_zip_groups_by_kind() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("13201_city_2020_citygml_op.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        for name in [
            "x/udx/bldg/53393341_bldg_6697_2_op.gml",
            "x/udx/bldg/53393340_bldg_6697_2_op.gml",
            "x/udx/tran/533933_tran_6697_op.gml",
            "x/codelists/Building_usage.xml",
            "x/metadata/udx_13201_2020_2_op.xml",
        ] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"<x/>").unwrap();
        }
        w.finish().unwrap();
        let files = [z];
        let t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 14,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        assert!(
            y.contains(
                "include_when: {$source_layer: [\"53393340_bldg_6697_2_op\", \"53393341_bldg_6697_2_op\"]}"
            ),
            "{y}"
        );
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        let names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["bldg", "tran"]);
    }

    #[test]
    fn directories_are_expanded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plateau");
        for f in [
            "udx/bldg/53394611_bldg_6697_op.gml",
            "udx/bldg/53394612_bldg_6697_op.gml",
            "udx/tran/53394611_tran_6697_op.gml",
            "codelists/Building_usage.xml",
            "metadata/x.xml",
            "schemas/a.xsd",
            "README.txt",
            ".hidden.geojson",
            "__MACOSX/udx/bldg/x.gml",
        ] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        let other = dir.path().join("a.geojson");
        std::fs::write(&other, "").unwrap();
        let (files, names) = expand_dirs(
            &[other.clone(), root.clone()],
            &[None, Some("plateau".to_string())],
        )
        .unwrap();
        let rel: Vec<String> = files
            .iter()
            .map(|f| f.strip_prefix(dir.path()).unwrap().display().to_string())
            .collect();
        assert_eq!(
            rel,
            [
                "a.geojson",
                "plateau/udx/bldg/53394611_bldg_6697_op.gml",
                "plateau/udx/bldg/53394612_bldg_6697_op.gml",
                "plateau/udx/tran/53394611_tran_6697_op.gml",
            ]
        );
        assert_eq!(names[0], None);
        assert!(names[1..].iter().all(|n| n.as_deref() == Some("plateau")));
        // Stops on symlink cycles
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&root, root.join("udx/loop")).unwrap();
            let (files, _) = expand_dirs(std::slice::from_ref(&root), &[None]).unwrap();
            assert_eq!(files.len(), 3);
        }
        // Error if there are no readable files
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        assert!(expand_dirs(&[empty], &[None]).is_err());
    }

    #[test]
    fn zip_files_become_layers() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("two.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        for name in ["roads.geojson", "rails.geojson"] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(br#"{"type":"FeatureCollection","features":[]}"#)
                .unwrap();
        }
        w.finish().unwrap();
        let files = [z];
        let t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 14,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let y = schema_yaml(&t).unwrap();
        assert!(
            y.contains("include_when: {$source_layer: \"rails\"}"),
            "{y}"
        );
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        assert_eq!(s.name, "two");
        let names: Vec<&str> = s.layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["rails", "roads"]);
    }

    /// A zip with the same data in several formats and encodings (National Land Numerical
    /// Information) is read once per dataset; same-named files in per-year directories become
    /// separate layers
    #[test]
    fn zip_with_copies_in_other_formats() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("N02.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&z).unwrap());
        let fc = br#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"n":1},"geometry":{"type":"Point","coordinates":[140,40]}}]}"#;
        for name in [
            "N02/UTF-8/rail.geojson",
            "N02/UTF-8/rail.shp",
            "N02/Shift-JIS/rail.shp",
            "N02/Shift-JIS/station.shp",
            "N02/UTF-8/station.shp",
            "N02/N02.xml",
            "2020/roads.geojson",
            "2021/roads.geojson",
        ] {
            w.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(if name.ends_with(".geojson") { fc } else { b"x" })
                .unwrap();
        }
        w.finish().unwrap();
        let files = [z];
        let t = TileSchema {
            paths_from: None,
            keep_small: false,
            shared_borders: false,
            point_density: false,
            visvalingam: false,
            simplify_only_low_zooms: false,
            shared_nodes: false,
            clip: None,
            gamma: None,
            retain_multiplier: None,
            order_by: &[],
            output: Default::default(),
            files: &files,
            layer_names: &[],
            layer: None,
            name: None,
            attribution: None,
            min_zoom: 0,
            max_zoom: 6,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: None,
            coalesce_strategy: None,
            cluster: None,
            accumulate: &[],
            drop_rate: None,
            drop_lines: false,
            drop_polygons: false,
            layer_from: None,
            generate_ids: false,
            simplification: None,
            crs: None,
            include: &[],
            exclude: &[],
            types: &[],
            id_attribute: None,
            buffer: None,
            filter: None,
        };
        let (sources, layers) = plan(&t).unwrap();
        let mut picked: Vec<(Option<&str>, Vec<String>)> =
            sources.iter().map(|s| (s.kind, s.files.clone())).collect();
        picked.sort();
        assert_eq!(
            picked,
            [
                (
                    Some("geojson"),
                    vec!["2020/roads.geojson".into(), "N02/UTF-8/rail.geojson".into()]
                ),
                (Some("geojson"), vec!["2021/roads.geojson".into()]),
                (Some("shapefile"), vec!["N02/UTF-8/station.shp".into()]),
            ]
        );
        let names: Vec<&str> = layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["roads", "rail", "roads_2", "station"]);
        // The generated schema loads (files and type become source settings)
        let y = schema_yaml(&t).unwrap();
        let s = planetore_schema::Schema::from_yaml(&y, dir.path()).unwrap();
        let mut fs: Vec<Vec<String>> = s
            .sources
            .values()
            .map(|d| d.files().unwrap_or_default().to_vec())
            .collect();
        fs.sort();
        assert_eq!(fs[0], ["2020/roads.geojson", "N02/UTF-8/rail.geojson"]);
    }
}
