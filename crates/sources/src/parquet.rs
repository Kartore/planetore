//! GeoParquet reader (row API of the `parquet` crate; no arrow).
//!
//! Geometry columns may be WKB or GeoArrow native encodings (`point` / `linestring` / `polygon` /
//! `multipoint` / `multilinestring` / `multipolygon`, coordinates as `{x, y}` structs). The geometry
//! column and CRS come from the `geo` file metadata.
//! Parquet without `geo` metadata yields points from lon/lat columns (chosen with `lon` / `lat`, or
//! found among `lon` `lng` `longitude` `x` and `lat` `latitude` `y`, plus the Japanese words for
//! longitude and latitude); the CRS defaults
//! to WGS84 and row groups outside the bounds are skipped using column statistics.
//! Non-geometry columns become string attributes (except GeoParquet's `bbox` column).

use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use geozero::GeozeroGeometry;
use parquet::file::metadata::RowGroupMetaData;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::file::statistics::Statistics;
use parquet::record::{Field, List, Row};
use rayon::prelude::*;
use serde_json::Value as J;

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options, fmt_f64, push_json_prop};

/// Parts of the `geo` metadata that are used.
struct GeoMeta {
    column: String,
    encoding: String,
    crs: Option<Crs>,
    /// Bounding box columns (paths of the xmin, ymin, xmax, ymax columns): GeoParquet 1.1
    /// `covering.bbox`, else `xmin` etc. of a `bbox` struct (Overture Maps layout).
    bbox_columns: [Vec<String>; 4],
}

/// Lon/lat column names looked up without `geo` metadata (compared lowercased; earlier wins).
const LON_COLUMNS: [&str; 5] = ["lon", "lng", "longitude", "経度", "x"];
const LAT_COLUMNS: [&str; 4] = ["lat", "latitude", "緯度", "y"];

/// `encoding` used when building points from lon/lat columns.
const LONLAT: &str = "lonlat";

fn geo_meta(r: &SerializedFileReader<File>, path: &Path, options: &Options) -> Result<GeoMeta> {
    let kv = r.metadata().file_metadata().key_value_metadata();
    let geo = kv
        .into_iter()
        .flatten()
        .find(|kv| kv.key == "geo")
        .and_then(|kv| kv.value.as_deref());
    let Some(geo) = geo.filter(|_| options.lon.is_none() && options.lat.is_none()) else {
        // Lon/lat columns (top-level columns only).
        let columns: Vec<String> = r
            .metadata()
            .file_metadata()
            .schema()
            .get_fields()
            .iter()
            .map(|f| f.name().to_string())
            .collect();
        let find = |given: &Option<String>, names: &[&str]| -> Result<Option<String>> {
            match given {
                Some(g) => {
                    if !columns.contains(g) {
                        bail!("no column '{g}' (columns: {})", columns.join(", "));
                    }
                    Ok(Some(g.clone()))
                }
                None => Ok(names
                    .iter()
                    .find_map(|n| columns.iter().find(|c| c.to_lowercase() == *n).cloned())),
            }
        };
        let (Some(lon), Some(lat)) = (
            find(&options.lon, &LON_COLUMNS)?,
            find(&options.lat, &LAT_COLUMNS)?,
        ) else {
            bail!(
                "{}: no 'geo' metadata (not a GeoParquet file) and no longitude / latitude columns \
                 among {columns:?} (set 'lon' and 'lat')",
                path.display()
            );
        };
        return Ok(GeoMeta {
            bbox_columns: [
                vec![lon.clone()],
                vec![lat.clone()],
                vec![lon.clone()],
                vec![lat.clone()],
            ],
            column: format!("{lon}\0{lat}"),
            encoding: LONLAT.to_string(),
            crs: Some(Crs::Wgs84),
        });
    };
    let geo: J = serde_json::from_str(geo).context("parse 'geo' metadata")?;
    let column = geo["primary_column"]
        .as_str()
        .unwrap_or("geometry")
        .to_string();
    let col = &geo["columns"][&column];
    let encoding = col["encoding"]
        .as_str()
        .unwrap_or("WKB")
        .to_ascii_lowercase();
    let bbox_columns =
        ["xmin", "ymin", "xmax", "ymax"].map(|k| match col["covering"]["bbox"][k].as_array() {
            Some(path) => path
                .iter()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect(),
            None => vec!["bbox".to_string(), k.to_string()],
        });
    Ok(GeoMeta {
        column,
        encoding,
        crs: crs_of(&col["crs"])?,
        bbox_columns,
    })
}

/// CRS from PROJJSON; OGC:CRS84 (the GeoParquet default) when absent.
fn crs_of(crs: &J) -> Result<Option<Crs>> {
    match crs {
        J::Null => Ok(Some(Crs::Wgs84)),
        J::Object(_) => {
            let id = &crs["id"];
            if let (Some(auth), Some(code)) = (id["authority"].as_str(), id["code"].as_i64()) {
                if auth.eq_ignore_ascii_case("EPSG") {
                    return Crs::from_epsg(code).map(Some);
                }
                if auth.eq_ignore_ascii_case("OGC") {
                    return Ok(Some(Crs::Wgs84));
                }
            }
            let name = crs["name"].as_str().unwrap_or("");
            if name.contains("CRS84") || name == "WGS 84" {
                return Ok(Some(Crs::Wgs84));
            }
            if name.contains("Pseudo-Mercator") {
                return Ok(Some(Crs::WebMercator));
            }
            bail!("CRS '{name}' is not supported (a PROJJSON CRS needs an EPSG id; or set `crs`)")
        }
        // Strings etc. cannot be parsed; defer to the schema's crs.
        _ => Ok(None),
    }
}

/// Bounding box of a row group (min / max statistics of the bbox columns). `None` without statistics.
fn group_bbox(rg: &RowGroupMetaData, cols: &[Vec<String>; 4]) -> Option<[f64; 4]> {
    let stat = |path: &[String], max: bool| -> Option<f64> {
        let c = rg
            .columns()
            .iter()
            .find(|c| c.column_path().parts() == path)?;
        match c.statistics()? {
            Statistics::Double(s) => (if max { s.max_opt() } else { s.min_opt() }).copied(),
            Statistics::Float(s) => {
                (if max { s.max_opt() } else { s.min_opt() }).map(|v| *v as f64)
            }
            _ => None,
        }
    };
    Some([
        stat(&cols[0], false)?,
        stat(&cols[1], false)?,
        stat(&cols[2], true)?,
        stat(&cols[3], true)?,
    ])
}

/// Turns one row into a feature.
fn row_feature(
    row: &Row,
    meta: &GeoMeta,
    crs: Crs,
    row_no: i64,
    bad: &mut crate::external::Unreadable,
) -> Result<ExternalFeature> {
    let mut b = GeomBuilder::new(crs);
    let mut props = Vec::new();
    let mut text = Vec::new();
    // Names of the lon/lat columns (when `encoding` is lonlat) and their values.
    let lonlat = (meta.encoding == LONLAT).then(|| meta.column.split_once('\0').unwrap());
    let (mut x, mut y) = (None, None);
    for (name, field) in row.get_column_iter() {
        if let Some((lon, lat)) = lonlat
            && (name == lon || name == lat)
        {
            let v = match field {
                Field::Double(v) => Some(*v),
                Field::Float(v) => Some(*v as f64),
                Field::Int(v) => Some(*v as f64),
                Field::Long(v) => Some(*v as f64),
                Field::Short(v) => Some(*v as f64),
                Field::Str(s) => s.trim().parse().ok(),
                _ => None,
            };
            if name == lon { x = v } else { y = v }
        } else if *name == meta.column {
            if let Err(e) = add_geometry(&mut b, field, &meta.encoding) {
                // Rows with unreadable geometry are read without geometry.
                bad.note(|| format!("row #{row_no}: {e:#}"));
                b = GeomBuilder::new(crs);
            }
        } else if name == "bbox" {
        } else if matches!(
            field,
            Field::Group(_) | Field::ListInternal(_) | Field::MapInternal(_)
        ) {
            // Structs / maps are flattened like `names.primary`; the column itself becomes a JSON
            // string.
            push_json_prop(&mut props, &mut text, name, &field_json(field));
        } else if let Some(s) = field_string(field) {
            props.push((name.clone(), s));
            text.push(!is_number_or_bool(field));
        }
    }
    if let (Some(x), Some(y)) = (x, y) {
        b.coord(x, y);
        b.end_points();
    }
    let mut f = ExternalFeature {
        id: row_no,
        props,
        text,
        geoms: b.finish(),
    };
    // Sorting happens on the parallel reader side (read_features then only checks the order).
    f.sort_props();
    Ok(f)
}

/// Reads row group `group` (`first_row` is the number of its first row, 1-based).
fn read_group(
    path: &Path,
    meta: &GeoMeta,
    crs: Crs,
    group: usize,
    first_row: i64,
) -> Result<(Vec<ExternalFeature>, crate::external::Unreadable)> {
    let reader = SerializedFileReader::new(File::open(path)?)?;
    let rg = reader.get_row_group(group)?;
    let mut out = Vec::with_capacity(rg.metadata().num_rows().max(0) as usize);
    let mut bad = crate::external::Unreadable::default();
    for (i, row) in rg.get_row_iter(None)?.enumerate() {
        out.push(row_feature(
            &row?,
            meta,
            crs,
            first_row + i as i64,
            &mut bad,
        )?);
    }
    Ok((out, bad))
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let file = File::open(path)?;
    let reader = SerializedFileReader::new(file)?;
    let meta = geo_meta(&reader, path, options)?;
    let crs = match (options.crs, meta.crs) {
        (Some(c), _) | (None, Some(c)) => c,
        (None, None) => bail!("{}: unknown CRS; set 'crs' in the schema", path.display()),
    };
    // Open a reader per row group, read in parallel and emit in group order (at most twice the thread
    // count in flight).
    let mut first_rows = Vec::new();
    let mut next = 1i64;
    for rg in reader.metadata().row_groups() {
        first_rows.push(next);
        next += rg.num_rows();
    }
    // With bounds, skip row groups whose bbox column statistics miss them (row numbers are
    // unchanged).
    let groups: Vec<usize> = match options.bbox {
        Some(b) => {
            let b = crs.bbox_from_lonlat(b);
            let keep: Vec<usize> = reader
                .metadata()
                .row_groups()
                .iter()
                .enumerate()
                .filter(|(_, rg)| {
                    group_bbox(rg, &meta.bbox_columns).is_none_or(|g| {
                        g[0] <= b[2] && g[2] >= b[0] && g[1] <= b[3] && g[3] >= b[1]
                    })
                })
                .map(|(i, _)| i)
                .collect();
            if keep.len() < first_rows.len() {
                log::info!(
                    "{}: reading {} of {} row groups in the bounds",
                    path.display(),
                    keep.len(),
                    first_rows.len()
                );
            }
            keep
        }
        None => (0..first_rows.len()).collect(),
    };
    drop(reader);
    let window = rayon::current_num_threads() * 2;
    let mut bad = crate::external::Unreadable::default();
    for w in groups.chunks(window) {
        let parts: Vec<Result<(Vec<ExternalFeature>, crate::external::Unreadable)>> = w
            .par_iter()
            .with_max_len(1)
            .map(|&g| read_group(path, &meta, crs, g, first_rows[g]))
            .collect();
        for part in parts {
            let (features, b) = part?;
            bad.merge(b);
            for feature in features {
                f(feature)?;
            }
        }
    }
    bad.warn(path, "geometries");
    Ok(())
}

/// Whether a value is numeric or boolean (others are output as strings).
fn is_number_or_bool(v: &Field) -> bool {
    matches!(
        v,
        Field::Bool(_)
            | Field::Byte(_)
            | Field::Short(_)
            | Field::Int(_)
            | Field::Long(_)
            | Field::UByte(_)
            | Field::UShort(_)
            | Field::UInt(_)
            | Field::ULong(_)
            | Field::Float16(_)
            | Field::Float(_)
            | Field::Double(_)
    )
}

fn field_string(v: &Field) -> Option<String> {
    Some(match v {
        Field::Null => return None,
        Field::Bool(v) => v.to_string(),
        Field::Byte(v) => v.to_string(),
        Field::Short(v) => v.to_string(),
        Field::Int(v) => v.to_string(),
        Field::Long(v) => v.to_string(),
        Field::UByte(v) => v.to_string(),
        Field::UShort(v) => v.to_string(),
        Field::UInt(v) => v.to_string(),
        Field::ULong(v) => v.to_string(),
        Field::Float16(v) => fmt_f64(f64::from(*v)),
        Field::Float(v) => fmt_f64(*v as f64),
        Field::Double(v) => fmt_f64(*v),
        Field::Str(v) => v.clone(),
        Field::Decimal(_)
        | Field::Bytes(_)
        | Field::Date(_)
        | Field::TimeMillis(_)
        | Field::TimeMicros(_)
        | Field::TimestampMillis(_)
        | Field::TimestampMicros(_)
        | Field::Group(_)
        | Field::ListInternal(_)
        | Field::MapInternal(_) => v.to_string(),
    })
}

/// Converts a nested value to JSON (null object members omitted; non-numeric types as strings).
fn field_json(v: &Field) -> J {
    match v {
        Field::Null => J::Null,
        Field::Bool(b) => J::Bool(*b),
        Field::Byte(n) => J::from(*n),
        Field::Short(n) => J::from(*n),
        Field::Int(n) => J::from(*n),
        Field::Long(n) => J::from(*n),
        Field::UByte(n) => J::from(*n),
        Field::UShort(n) => J::from(*n),
        Field::UInt(n) => J::from(*n),
        Field::ULong(n) => J::from(*n),
        Field::Float16(n) => J::from(f64::from(*n)),
        Field::Float(n) => J::from(*n as f64),
        Field::Double(n) => J::from(*n),
        Field::Str(s) => J::String(s.clone()),
        Field::Group(row) => J::Object(
            row.get_column_iter()
                .map(|(k, f)| (k.clone(), field_json(f)))
                .filter(|(_, v)| !v.is_null())
                .collect(),
        ),
        Field::ListInternal(l) => J::Array(l.elements().iter().map(field_json).collect()),
        Field::MapInternal(m) => J::Object(
            m.entries()
                .iter()
                .filter_map(|(k, v)| {
                    let key = match field_json(k) {
                        J::String(s) => s,
                        J::Null => return None,
                        other => other.to_string(),
                    };
                    Some((key, field_json(v))).filter(|(_, v)| !v.is_null())
                })
                .collect(),
        ),
        other => field_string(other).map_or(J::Null, J::String),
    }
}

fn add_geometry(b: &mut GeomBuilder, v: &Field, encoding: &str) -> Result<()> {
    match (encoding, v) {
        (_, Field::Null) => {}
        ("wkb", Field::Bytes(bytes)) => {
            crate::wkt::check_wkb_depth(bytes.data())?;
            geozero::wkb::Wkb(bytes.data()).process_geom(b)?;
        }
        ("point", Field::Group(p)) => {
            xy(b, p)?;
            b.end_points();
        }
        ("linestring", Field::ListInternal(l)) => line(b, l)?,
        ("polygon", Field::ListInternal(l)) => polygon(b, l)?,
        ("multipoint", Field::ListInternal(l)) => {
            for p in l.elements() {
                let Field::Group(p) = p else {
                    bail!("bad point: {p}");
                };
                xy(b, p)?;
            }
            b.end_points();
        }
        ("multilinestring", Field::ListInternal(l)) => {
            for e in l.elements() {
                line(b, as_list(e)?)?;
            }
        }
        ("multipolygon", Field::ListInternal(l)) => {
            for e in l.elements() {
                polygon(b, as_list(e)?)?;
            }
        }
        (enc, v) => bail!("geometry encoding '{enc}' with value {v} is not supported"),
    }
    Ok(())
}

fn as_list(v: &Field) -> Result<&List> {
    match v {
        Field::ListInternal(l) => Ok(l),
        _ => bail!("expected a list, got {v}"),
    }
}

fn xy(b: &mut GeomBuilder, p: &Row) -> Result<()> {
    let mut x = None;
    let mut y = None;
    for (k, v) in p.get_column_iter() {
        let n = match v {
            Field::Double(v) => *v,
            Field::Float(v) => *v as f64,
            _ => continue,
        };
        match k.as_str() {
            "x" => x = Some(n),
            "y" => y = Some(n),
            _ => {}
        }
    }
    let (Some(x), Some(y)) = (x, y) else {
        bail!("coordinate without x / y");
    };
    b.coord(x, y);
    Ok(())
}

fn line(b: &mut GeomBuilder, l: &List) -> Result<()> {
    for p in l.elements() {
        let Field::Group(p) = p else {
            bail!("bad coordinate: {p}");
        };
        xy(b, p)?;
    }
    b.end_line();
    Ok(())
}

fn polygon(b: &mut GeomBuilder, l: &List) -> Result<()> {
    b.begin_polygon();
    for ring in l.elements() {
        line(b, as_list(ring)?)?;
    }
    b.end_polygon();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Writes a GeoParquet with 3 row groups (WKB points and an integer column).
    fn write_points(path: &Path, groups: usize, rows: usize) {
        use parquet::data_type::{ByteArray, ByteArrayType, Int64Type};
        use parquet::file::metadata::KeyValue;
        use parquet::file::properties::WriterProperties;
        use parquet::file::writer::SerializedFileWriter;
        use std::sync::Arc;
        let schema = Arc::new(
            parquet::schema::parser::parse_message_type(
                "message s { REQUIRED BYTE_ARRAY geometry; REQUIRED INT64 n; }",
            )
            .unwrap(),
        );
        let geo = json!({"version": "1.0.0", "primary_column": "geometry",
            "columns": {"geometry": {"encoding": "WKB"}}});
        let props = Arc::new(
            WriterProperties::builder()
                .set_key_value_metadata(Some(vec![KeyValue::new(
                    "geo".to_string(),
                    geo.to_string(),
                )]))
                .build(),
        );
        let mut w = SerializedFileWriter::new(File::create(path).unwrap(), schema, props).unwrap();
        for g in 0..groups {
            let ns: Vec<i64> = (0..rows).map(|r| (g * rows + r) as i64).collect();
            let wkb: Vec<ByteArray> = ns
                .iter()
                .map(|&n| {
                    // WKB point (little-endian, type 1)
                    let mut b = vec![1u8, 1, 0, 0, 0];
                    b.extend_from_slice(&(n as f64).to_le_bytes());
                    b.extend_from_slice(&1.0f64.to_le_bytes());
                    ByteArray::from(b)
                })
                .collect();
            let mut rg = w.next_row_group().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&wkb, None, None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&ns, None, None)
                .unwrap();
            col.close().unwrap();
            rg.close().unwrap();
        }
        w.close().unwrap();
    }

    /// Nested columns (struct / map / list) are flattened like `names.primary` (as in Overture Maps
    /// places).
    #[test]
    fn flattens_nested_columns() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/external/nested.parquet");
        let mut got = Vec::new();
        read(&path, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 3);
        let get = |i: usize, k: &str| {
            got[i]
                .props
                .iter()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get(0, "id"), Some("a"));
        assert_eq!(get(0, "names.primary"), Some("札幌駅"));
        assert_eq!(get(0, "names.common.en"), Some("Sapporo Station"));
        assert_eq!(get(0, "names.common.ja-Hira"), Some("さっぽろえき"));
        assert_eq!(
            get(0, "names.rules"),
            Some(r#"[{"language":"ja","value":"札駅","variant":"short"}]"#)
        );
        assert_eq!(get(0, "categories.primary"), Some("train_station"));
        assert_eq!(
            get(0, "categories.alternate"),
            Some(r#"["transportation"]"#)
        );
        assert_eq!(get(0, "websites"), Some(r#"["https://example.com/a"]"#));
        assert_eq!(get(0, "confidence"), Some("0.9"));
        // The column itself is JSON (null members omitted).
        assert_eq!(get(1, "names"), Some(r#"{"primary":"時計台"}"#));
        assert_eq!(get(1, "names.common"), None);
        assert_eq!(get(1, "categories.alternate"), None);
        assert_eq!(get(2, "names"), None);
        assert_eq!(get(2, "names.primary"), None);
        assert_eq!(get(2, "websites"), Some("[]"));
        // GeoParquet's bbox column is not an attribute.
        assert!(
            got.iter()
                .all(|f| f.props.iter().all(|(k, _)| !k.starts_with("bbox")))
        );
        assert_eq!(got[0].geoms.points.len(), 1);
    }

    #[test]
    fn reads_row_groups_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pts.parquet");
        write_points(&path, 3, 4);
        let mut got = Vec::new();
        read(&path, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 12);
        for (i, f) in got.iter().enumerate() {
            assert_eq!(f.id, i as i64 + 1);
            assert_eq!(f.props, vec![("n".to_string(), i.to_string())]);
            assert_eq!(f.geoms.points, vec![Crs::Wgs84.to_world(i as f64, 1.0)]);
        }
    }

    /// Parquet with only lon/lat columns and no `geo` metadata (longitude shifted by 10 degrees per
    /// group).
    fn write_lonlat(path: &Path, groups: usize) {
        use parquet::data_type::{ByteArray, ByteArrayType, DoubleType};
        use parquet::file::properties::WriterProperties;
        use parquet::file::writer::SerializedFileWriter;
        use std::sync::Arc;
        let schema = Arc::new(
            parquet::schema::parser::parse_message_type(
                "message s { REQUIRED BYTE_ARRAY name (UTF8); REQUIRED DOUBLE Longitude; REQUIRED DOUBLE Latitude; }",
            )
            .unwrap(),
        );
        let props = Arc::new(WriterProperties::builder().build());
        let mut w = SerializedFileWriter::new(File::create(path).unwrap(), schema, props).unwrap();
        for g in 0..groups {
            let mut rg = w.next_row_group().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&[ByteArray::from(format!("p{g}").as_str())], None, None)
                .unwrap();
            col.close().unwrap();
            for v in [g as f64 * 10.0, 35.0] {
                let mut col = rg.next_column().unwrap().unwrap();
                col.typed::<DoubleType>()
                    .write_batch(&[v], None, None)
                    .unwrap();
                col.close().unwrap();
            }
            rg.close().unwrap();
        }
        w.close().unwrap();
    }

    #[test]
    fn plain_parquet_with_lonlat_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.parquet");
        write_lonlat(&path, 3);
        let read_with = |options: &Options| {
            let mut got = Vec::new();
            read(&path, options, &mut |f| {
                got.push(f);
                Ok(())
            })
            .map(|_| got)
        };
        let got = read_with(&Options::default()).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1].props, vec![("name".to_string(), "p1".to_string())]);
        assert_eq!(got[1].geoms.points, vec![Crs::Wgs84.to_world(10.0, 35.0)]);
        // Row groups outside the bounds are skipped via column statistics (row numbers are
        // unchanged).
        let got = read_with(&Options {
            bbox: Some([5.0, 30.0, 15.0, 40.0]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, 2);
        // Columns must be chosen (error otherwise).
        let e = read_with(&Options {
            lon: Some("lng".into()),
            lat: Some("Latitude".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert!(format!("{e:#}").contains("no column 'lng'"), "{e:#}");
    }

    /// Writes points in the Overture Maps layout (a `bbox` struct column, no covering).
    fn write_points_with_bbox(path: &Path, groups: usize, rows: usize) {
        use parquet::data_type::{ByteArray, ByteArrayType, DoubleType, Int64Type};
        use parquet::file::metadata::KeyValue;
        use parquet::file::properties::WriterProperties;
        use parquet::file::writer::SerializedFileWriter;
        use std::sync::Arc;
        let schema = Arc::new(
            parquet::schema::parser::parse_message_type(
                "message s { REQUIRED BYTE_ARRAY geometry; REQUIRED INT64 n;
                 REQUIRED group bbox { REQUIRED DOUBLE xmin; REQUIRED DOUBLE ymin;
                                       REQUIRED DOUBLE xmax; REQUIRED DOUBLE ymax; } }",
            )
            .unwrap(),
        );
        let geo = json!({"version": "1.0.0", "primary_column": "geometry",
            "columns": {"geometry": {"encoding": "WKB"}}});
        let props = Arc::new(
            WriterProperties::builder()
                .set_key_value_metadata(Some(vec![KeyValue::new(
                    "geo".to_string(),
                    geo.to_string(),
                )]))
                .build(),
        );
        let mut w = SerializedFileWriter::new(File::create(path).unwrap(), schema, props).unwrap();
        for g in 0..groups {
            let ns: Vec<i64> = (0..rows).map(|r| (g * rows + r) as i64).collect();
            let xs: Vec<f64> = ns.iter().map(|&n| n as f64).collect();
            let ys = vec![1.0f64; rows];
            let wkb: Vec<ByteArray> = ns
                .iter()
                .map(|&n| {
                    let mut b = vec![1u8, 1, 0, 0, 0];
                    b.extend_from_slice(&(n as f64).to_le_bytes());
                    b.extend_from_slice(&1.0f64.to_le_bytes());
                    ByteArray::from(b)
                })
                .collect();
            let mut rg = w.next_row_group().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<ByteArrayType>()
                .write_batch(&wkb, None, None)
                .unwrap();
            col.close().unwrap();
            let mut col = rg.next_column().unwrap().unwrap();
            col.typed::<Int64Type>()
                .write_batch(&ns, None, None)
                .unwrap();
            col.close().unwrap();
            for v in [&xs, &ys, &xs, &ys] {
                let mut col = rg.next_column().unwrap().unwrap();
                col.typed::<DoubleType>()
                    .write_batch(v, None, None)
                    .unwrap();
                col.close().unwrap();
            }
            rg.close().unwrap();
        }
        w.close().unwrap();
    }

    #[test]
    fn skips_row_groups_outside_the_bbox() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pts.parquet");
        write_points_with_bbox(&path, 3, 4);
        let read_ids = |bbox: Option<[f64; 4]>| {
            let mut got = Vec::new();
            let o = Options {
                bbox,
                ..Default::default()
            };
            read(&path, &o, &mut |f| {
                got.push(f);
                Ok(())
            })
            .unwrap();
            got
        };
        let all = read_ids(None);
        assert_eq!(all.len(), 12);
        // bbox columns are not attributes.
        assert_eq!(all[5].props, vec![("n".to_string(), "5".to_string())]);
        // Bounds hitting only the second row group (x = 4..7). Row numbers match a full read.
        let some = read_ids(Some([4.5, 0.0, 6.5, 2.0]));
        let ids: Vec<i64> = some.iter().map(|f| f.id).collect();
        assert_eq!(ids, vec![5, 6, 7, 8]);
        assert_eq!(some[1], all[5]);
        // Only outside the bounds.
        assert!(read_ids(Some([20.0, 0.0, 30.0, 2.0])).is_empty());
        // Without statistics columns everything is read.
        let plain = dir.path().join("plain.parquet");
        write_points(&plain, 3, 4);
        let mut n = 0;
        let o = Options {
            bbox: Some([4.5, 0.0, 6.5, 2.0]),
            ..Default::default()
        };
        read(&plain, &o, &mut |_| {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 12);
    }

    #[test]
    fn crs() {
        assert_eq!(crs_of(&J::Null).unwrap(), Some(Crs::Wgs84));
        let crs84 = json!({"type": "GeographicCRS", "name": "WGS 84 (CRS84)",
            "id": {"authority": "OGC", "code": "CRS84"}});
        assert_eq!(crs_of(&crs84).unwrap(), Some(Crs::Wgs84));
        let merc =
            json!({"name": "WGS 84 / Pseudo-Mercator", "id": {"authority": "EPSG", "code": 3857}});
        assert_eq!(crs_of(&merc).unwrap(), Some(Crs::WebMercator));
        assert!(
            crs_of(&json!({"name": "NAD27", "id": {"authority": "EPSG", "code": 4267}})).is_err()
        );
    }
}
