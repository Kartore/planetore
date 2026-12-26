//! Input sources for planetore.
//!
//! Every source implements [`planetore_core::Source`] and feeds features into the same entry point
//! (the feature workers).
//!
//! | type | format |
//! |---|---|
//! | `osm` | OSM PBF |
//! | `geojson` | GeoJSON / GeoJSON Text Sequences |
//! | `flatgeobuf` | FlatGeobuf |
//! | `geopackage` | GeoPackage |
//! | `shapefile` | Shapefile (.shp with sibling .shx / .dbf / .prj / .cpg) |
//! | `csv` | CSV (attribute table, or points from lon/lat columns) |
//! | `geoparquet` | GeoParquet |
//! | `gml` | GML (e.g. FGD GML from GSI's Fundamental Geospatial Data) |
//! | `kml` | KML / KMZ |
//! | `gpx` | GPX |
//!
//! When `type` is omitted it is inferred from the extension ([`infer_type`]).

pub mod archive;
pub mod csv;
pub mod external;
pub mod fgb;
pub mod geojson;
pub mod gml;
pub mod gpkg;
pub mod gpx;
pub mod kml;
pub mod multipolygon;
pub mod nodestore;
pub mod osm;
pub mod osm_xml;
pub mod parquet;
mod pbf_scan;
pub mod poly;
pub mod readings;
pub mod shp;
pub mod text_encoding;
pub mod tm;
pub mod topojson;
pub mod waystore;
pub mod wikidata;
pub mod wkt;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use planetore_core::Source;

pub use external::{ExternalFeature, ExternalSource, Format, Options};
pub use osm::{NodeStoreChoice, OsmPbfSource};

/// Infers the source type from the file extension.
pub fn infer_type(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    // For gzip, use the inner name (without `.gz`).
    let name = name.strip_suffix(".gz").unwrap_or(&name);
    let ext = name.rsplit('.').next()?;
    Some(match ext {
        "pbf" | "osm" => "osm",
        "geojson" | "json" | "topojson" | "geojsonl" | "geojsons" | "geojsonseq" | "ndjson"
        | "jsonl" => "geojson",
        "fgb" => "flatgeobuf",
        "gpkg" => "geopackage",
        "shp" => "shapefile",
        "csv" | "tsv" => "csv",
        "gml" | "xml" => "gml",
        "kml" | "kmz" => "kml",
        "gpx" => "gpx",
        "parquet" | "geoparquet" => "geoparquet",
        _ => return None,
    })
}

/// Determines the source format. A zip whose extension says nothing uses the format of its contents
/// if they are all one kind (restricted to `files` if given). `pattern` is the path as written in
/// the schema and `paths` its glob expansion; `files` extensions decide first, then the first zip's
/// entries.
pub fn infer_source_type(
    pattern: &Path,
    paths: &[std::path::PathBuf],
    files: Option<&[String]>,
) -> Option<&'static str> {
    if let Some(k) = infer_type(pattern) {
        return Some(k);
    }
    // Use the format shared by all pattern extensions, if any.
    if let Some(fs) = files {
        let kinds: Vec<Option<&str>> = fs.iter().map(|f| infer_type(Path::new(f))).collect();
        if let Some(Some(k)) = kinds.first()
            && kinds.iter().all(|x| x == &Some(*k))
        {
            return Some(k);
        }
    }
    let first = paths.iter().find(|p| archive::is_zip(p))?;
    archive::content_type_matching(first, files).ok().flatten()
}

/// Opens a source over multiple files (external data only; OSM is a single file).
pub fn open_source_paths(
    name: &str,
    kind: &str,
    paths: &[std::path::PathBuf],
    options: &BTreeMap<String, serde_json::Value>,
    tmp_dir: &Path,
) -> Result<Box<dyn Source>> {
    match paths {
        [] => bail!("source '{name}': no files"),
        [p] => open_source(name, kind, p, options, tmp_dir),
        _ => {
            if kind == "osm" {
                bail!("source '{name}': osm reads one file, got {}", paths.len());
            }
            let Some(format) = Format::from_type(kind) else {
                bail!("source '{name}': unknown type '{kind}'");
            };
            for p in paths {
                if !p.exists() {
                    bail!("source '{name}': {} does not exist", p.display());
                }
            }
            let opts = Options::parse(format, options)
                .map_err(|e| e.context(format!("source '{name}'")))?;
            Ok(Box::new(ExternalSource::with_paths(
                name,
                paths.to_vec(),
                format,
                opts,
            )))
        }
    }
}

/// Builds a pipeline source from a schema source definition.
pub fn open_source(
    name: &str,
    kind: &str,
    path: &Path,
    options: &BTreeMap<String, serde_json::Value>,
    tmp_dir: &Path,
) -> Result<Box<dyn Source>> {
    if !path.exists() {
        bail!(
            "source '{name}': {} does not exist (download it, or pass --source {name}=PATH)",
            path.display()
        );
    }
    if kind == "osm" {
        let mut choice = NodeStoreChoice::Auto;
        let mut multipolygons = true;
        for (k, v) in options {
            match (k.as_str(), v) {
                ("node_store", serde_json::Value::String(s)) => choice = s.parse()?,
                ("multipolygons", serde_json::Value::Bool(b)) => multipolygons = *b,
                _ => bail!("source '{name}': unknown option '{k}' for osm"),
            }
        }
        // OSM XML is converted to a temporary PBF and read from there.
        if osm_xml::is_xml(path)? {
            std::fs::create_dir_all(tmp_dir)
                .with_context(|| format!("create {}", tmp_dir.display()))?;
            let pbf = tempfile::Builder::new()
                .prefix(&format!("{name}-"))
                .suffix(".osm.pbf")
                .tempfile_in(tmp_dir)?
                .into_temp_path();
            osm_xml::to_pbf(path, &pbf).with_context(|| format!("source '{name}'"))?;
            return Ok(Box::new(
                OsmPbfSource::new(name, &pbf, tmp_dir)
                    .with_node_store(choice)
                    .with_multipolygons(multipolygons)
                    .with_temp_file(pbf),
            ));
        }
        return Ok(Box::new(
            OsmPbfSource::new(name, path, tmp_dir)
                .with_node_store(choice)
                .with_multipolygons(multipolygons),
        ));
    }
    let Some(format) = Format::from_type(kind) else {
        bail!(
            "source '{name}': unknown type '{kind}' (osm / geojson / flatgeobuf / geopackage / shapefile / csv / geoparquet / gml / kml / gpx)"
        );
    };
    let opts =
        Options::parse(format, options).map_err(|e| e.context(format!("source '{name}'")))?;
    Ok(Box::new(ExternalSource::new(name, path, format, opts)))
}

/// Reads external features one by one (`kind` and `options` as in the schema source).
pub fn read_external(
    kind: &str,
    path: &Path,
    options: &BTreeMap<String, serde_json::Value>,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let Some(format) = Format::from_type(kind) else {
        bail!("type '{kind}' is not external data");
    };
    external::read_features(format, path, &Options::parse(format, options)?, f)
}

/// Reads a table used to join attributes by key.
pub fn read_table(
    kind: &str,
    path: &Path,
    options: &BTreeMap<String, serde_json::Value>,
) -> Result<Vec<Vec<(String, String)>>> {
    let Some(format) = Format::from_type(kind) else {
        bail!("type '{kind}' cannot be used as a join table");
    };
    external::read_table(format, path, &Options::parse(format, options)?)
}

/// Reads as a table including geometry (schema `joins` with `geometry: true`). With `bbox` (lon/lat
/// `[west, south, east, north]`), rows outside it may be left out, where the format can skip them
/// without reading them; callers that need only rows inside still have to filter.
pub fn read_table_with_geometry(
    kind: &str,
    path: &Path,
    options: &BTreeMap<String, serde_json::Value>,
    bbox: Option<[f64; 4]>,
) -> Result<Vec<external::TableRow>> {
    let Some(format) = Format::from_type(kind) else {
        bail!("type '{kind}' cannot be used as a join table");
    };
    let options = Options {
        bbox,
        ..Options::parse(format, options)?
    };
    external::read_table_with_geometry(format, path, &options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_from_extensions() {
        assert_eq!(
            infer_type(Path::new("a/hokkaido-latest.osm.pbf")),
            Some("osm")
        );
        assert_eq!(infer_type(Path::new("x.GeoJSON")), Some("geojson"));
        assert_eq!(infer_type(Path::new("x.fgb")), Some("flatgeobuf"));
        assert_eq!(infer_type(Path::new("x.gpkg")), Some("geopackage"));
        assert_eq!(infer_type(Path::new("x.csv")), Some("csv"));
        assert_eq!(infer_type(Path::new("x.shp")), Some("shapefile"));
        assert_eq!(infer_type(Path::new("x.zip")), None);
    }
}
