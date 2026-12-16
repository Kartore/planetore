//! Shapefile reader (`shapefile` crate; .shp / .shx / .dbf, plus .prj / .cpg if present).
//!
//! Mainly for the ocean / land polygons from osmdata.openstreetmap.de (water-polygons-split-*.shp
//! etc.). The CRS is detected from `.prj`: EPSG:4326 / 3857, JGD lon/lat, Japan Plane Rectangular
//! CS and UTM use built-in transforms; anything else is converted from WKT to a proj4 string for
//! proj4rs. The `crs` option overrides it. Polygon rings are assembled by containment rather than
//! outer / hole markers, since exporters set those inconsistently.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use shapefile::dbase::FieldValue;
use shapefile::{PolygonRing, Shape};

use crate::external::{Crs, ExternalFeature, Geoms, Options, fmt_f64};
use crate::multipolygon::nest_rings;
use crate::text_encoding;

/// Determines the CRS from `.prj` (WKT); EPSG:4326 when missing.
fn prj_crs(path: &Path) -> Result<Crs> {
    let prj = path.with_extension("prj");
    let Ok(wkt) = std::fs::read_to_string(&prj) else {
        log::warn!("{}: no .prj; assuming EPSG:4326", path.display());
        return Ok(Crs::Wgs84);
    };
    if let Some(c) = wkt_crs(&wkt) {
        return Ok(c);
    }
    bail!(
        "{}: the CRS cannot be read (set `crs` to its EPSG code or a proj4 string)",
        prj.display()
    )
}

/// Reads a CRS from WKT (WKT1 `.prj`, including ESRI names). CRSs recognizable by name (Japanese ones
/// etc.) use built-in transforms; others are converted to a proj4 string.
fn wkt_crs(wkt: &str) -> Option<Crs> {
    known_wkt_crs(wkt).or_else(|| Crs::from_wkt(wkt).ok())
}

fn known_wkt_crs(wkt: &str) -> Option<Crs> {
    let w = wkt.trim_start().to_ascii_uppercase();
    // Outermost AUTHORITY["EPSG","6677"] / ID["EPSG",6677] (the last one in the WKT).
    for key in ["AUTHORITY[\"EPSG\",", "ID[\"EPSG\","] {
        if let Some(i) = w.rfind(key) {
            let code: String = w[i + key.len()..]
                .chars()
                .skip_while(|c| *c == '"' || c.is_whitespace())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Some(c) = code.parse().ok().and_then(|c| Crs::from_epsg(c).ok()) {
                return Some(c);
            }
        }
    }
    let name: String = w
        .split_once('"')
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(n, _)| n.replace(['_', '/'], " "))
        .unwrap_or_default();
    let jgd = name.contains("JGD 2011")
        || name.contains("JGD2011")
        || name.contains("JGD 2000")
        || name.contains("JGD2000");
    // Tokyo Datum ("Tokyo", ESRI "GCS_Tokyo" / "D_Tokyo")
    let tokyo = !jgd && w.contains("TOKYO");
    if w.starts_with("GEOGCS") || w.starts_with("GEOGCRS") {
        if tokyo {
            return Some(Crs::Tokyo(None));
        }
        if (w.contains("WGS") && w.contains("84")) || jgd {
            return Some(Crs::Wgs84);
        }
        return None;
    }
    if !(w.starts_with("PROJCS") || w.starts_with("PROJCRS")) {
        return None;
    }
    if w.contains("MERCATOR")
        && (w.contains("PSEUDO") || w.contains("AUXILIARY_SPHERE") || w.contains("3857"))
    {
        return Some(Crs::WebMercator);
    }
    let words: Vec<&str> = name.split_whitespace().collect();
    let wrap = |tm| {
        Some(if tokyo {
            Crs::Tokyo(Some(tm))
        } else {
            Crs::Tm(tm)
        })
    };
    // Japan Plane Rectangular CS: "JGD2011 / Japan Plane Rectangular CS IX", ESRI
    // "JGD_2011_Japan_Zone_9", Tokyo Datum "Tokyo / Japan Plane Rectangular CS IX", ESRI
    // "Japan_Zone_9" (GCS_Tokyo)
    if (jgd || tokyo) && name.contains("JAPAN") {
        let last = words.last()?;
        let zone = last.parse::<u8>().ok().or_else(|| roman(last))?;
        if (1..=19).contains(&zone) {
            return wrap(crate::tm::Tm::JapanPlane(zone));
        }
        return None;
    }
    // UTM: "WGS 84 / UTM zone 54N", "WGS_1984_UTM_Zone_54N", "JGD2011 / UTM zone 54N", "Tokyo / UTM
    // zone 54N"
    if name.contains("UTM") && (jgd || tokyo || name.contains("WGS")) {
        let last = words.last()?;
        let (num, hemi) = last.split_at(last.len().checked_sub(1)?);
        let zone: u8 = num.parse().ok()?;
        if (1..=60).contains(&zone) && (hemi == "N" || hemi == "S") {
            return wrap(crate::tm::Tm::Utm {
                zone,
                south: hemi == "S",
            });
        }
    }
    None
}

/// I to XIX
fn roman(s: &str) -> Option<u8> {
    const R: [&str; 19] = [
        "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII", "XIII", "XIV",
        "XV", "XVI", "XVII", "XVIII", "XIX",
    ];
    R.iter().position(|r| *r == s).map(|i| i as u8 + 1)
}

fn value_to_string(v: FieldValue) -> Option<String> {
    Some(match v {
        FieldValue::Character(s) => s?,
        FieldValue::Memo(s) => s,
        FieldValue::Numeric(v) => fmt_f64(v?),
        // Go through the decimal string so f32 values keep the digits as written.
        FieldValue::Float(v) => fmt_f64(v?.to_string().parse().ok()?),
        FieldValue::Integer(v) => v.to_string(),
        FieldValue::Currency(v) | FieldValue::Double(v) => fmt_f64(v),
        FieldValue::Logical(v) => v?.to_string(),
        FieldValue::Date(v) => v?.to_string(),
        other => other.to_string(),
    })
}

fn ring(crs: Crs, pts: impl ExactSizeIterator<Item = (f64, f64)>) -> Vec<[f64; 2]> {
    // With a filter, collect grows without a size hint (costly reallocs on huge ocean polygon rings).
    let mut r: Vec<[f64; 2]> = Vec::with_capacity(pts.len() + 1);
    r.extend(
        pts.filter(|(x, y)| x.is_finite() && y.is_finite())
            .map(|(x, y)| crs.to_world(x, y))
            .filter(|p| p[0].is_finite() && p[1].is_finite()),
    );
    r.dedup();
    if r.len() >= 3 && r.first() != r.last() {
        r.push(r[0]);
    }
    r
}

/// Builds polygons from rings. With one outer, all others are its holes; otherwise use containment.
fn polygons<P>(crs: Crs, rings: &[PolygonRing<P>], xy: impl Fn(&P) -> (f64, f64)) -> Geoms {
    let mut outers = 0;
    let mut all = Vec::with_capacity(rings.len());
    for r in rings {
        let (pts, outer) = match r {
            PolygonRing::Outer(p) => (p, true),
            PolygonRing::Inner(p) => (p, false),
        };
        let r = ring(crs, pts.iter().map(&xy));
        if r.len() < 4 {
            continue;
        }
        if outer {
            outers += 1;
            // Outer first.
            all.insert(0, r);
        } else {
            all.push(r);
        }
    }
    let polygons = if outers == 1 {
        vec![all]
    } else {
        nest_rings(all)
    };
    Geoms {
        polygons,
        ..Default::default()
    }
}

fn geoms(crs: Crs, shape: Shape) -> Geoms {
    let finite = |p: &[f64; 2]| p[0].is_finite() && p[1].is_finite();
    let point = |x: f64, y: f64| Geoms {
        points: Some(crs.to_world(x, y))
            .filter(finite)
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let lines = |parts: Vec<Vec<[f64; 2]>>| Geoms {
        lines: parts.into_iter().filter(|l| l.len() >= 2).collect(),
        ..Default::default()
    };
    macro_rules! line_parts {
        ($l:expr) => {
            lines(
                $l.parts()
                    .iter()
                    .map(|p| {
                        let mut l: Vec<[f64; 2]> = p
                            .iter()
                            .map(|q| crs.to_world(q.x, q.y))
                            .filter(finite)
                            .collect();
                        l.dedup();
                        l
                    })
                    .collect(),
            )
        };
    }
    macro_rules! multipoint {
        ($m:expr) => {
            Geoms {
                points: $m
                    .points()
                    .iter()
                    .map(|q| crs.to_world(q.x, q.y))
                    .filter(finite)
                    .collect(),
                ..Default::default()
            }
        };
    }
    match shape {
        Shape::NullShape | Shape::Multipatch(_) => Geoms::default(),
        Shape::Point(p) => point(p.x, p.y),
        Shape::PointM(p) => point(p.x, p.y),
        Shape::PointZ(p) => point(p.x, p.y),
        Shape::Multipoint(m) => multipoint!(m),
        Shape::MultipointM(m) => multipoint!(m),
        Shape::MultipointZ(m) => multipoint!(m),
        Shape::Polyline(l) => line_parts!(l),
        Shape::PolylineM(l) => line_parts!(l),
        Shape::PolylineZ(l) => line_parts!(l),
        Shape::Polygon(p) => polygons(crs, p.rings(), |q| (q.x, q.y)),
        Shape::PolygonM(p) => polygons(crs, p.rings(), |q| (q.x, q.y)),
        Shape::PolygonZ(p) => polygons(crs, p.rings(), |q| (q.x, q.y)),
    }
}

/// Converts one record (attributes to strings, coordinates transformed, polygons assembled).
fn feature(crs: Crs, row: i64, shape: Shape, record: shapefile::dbase::Record) -> ExternalFeature {
    let mut props = Vec::new();
    let mut text = Vec::new();
    for (k, v) in record {
        // String, memo and date columns are output as strings.
        let is_text = matches!(
            v,
            FieldValue::Character(_) | FieldValue::Memo(_) | FieldValue::Date(_)
        );
        if let Some(s) = value_to_string(v) {
            props.push((k, s));
            text.push(is_text);
        }
    }
    let mut f = ExternalFeature {
        id: row,
        props,
        text,
        geoms: geoms(crs, shape),
    };
    // Sorting happens on the parallel reader side (read_features then only checks the order).
    f.sort_props();
    f
}

/// Records per chunk when reading in parallel.
const CHUNK: usize = 512;

/// Determines the `.dbf` encoding: schema `encoding`, then `.cpg`, then the header language driver
/// ID, then content. `None` leaves it to dbase's default (the language driver ID).
fn dbf_encoding(path: &Path, options: &Options) -> Result<Option<&'static encoding_rs::Encoding>> {
    use std::io::Read;
    if let Some(e) = options.encoding {
        return Ok(Some(e));
    }
    let dbf = path.with_extension("dbf");
    if let Ok(label) = std::fs::read_to_string(path.with_extension("cpg")) {
        match text_encoding::from_label(&label) {
            Some(e) => return Ok(Some(e)),
            None => log::warn!(
                "{}: unknown code page '{}' in the .cpg; guessing from the contents",
                path.display(),
                label.trim()
            ),
        }
    }
    let mut file = std::io::BufReader::new(
        std::fs::File::open(&dbf).with_context(|| format!("open {}", dbf.display()))?,
    );
    let mut header = [0u8; 32];
    file.read_exact(&mut header)
        .with_context(|| format!("read {}", dbf.display()))?;
    if header[29] != 0 {
        return Ok(None);
    }
    // No language driver ID: detect from all column names and values (32-byte field descriptors
    // terminated by 0x0D).
    let header_len = u16::from_le_bytes([header[8], header[9]]) as usize;
    let mut fields = vec![0u8; header_len.saturating_sub(32)];
    file.read_exact(&mut fields)
        .with_context(|| format!("read {}", dbf.display()))?;
    let mut d = text_encoding::Detector::default();
    for field in fields
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|f| f[0] != 0x0d)
    {
        let name = &field[..11];
        d.feed(&name[..name.iter().position(|&b| b == 0).unwrap_or(11)]);
        d.feed(b" ");
    }
    let mut buf = vec![0u8; 1 << 16];
    while !d.settled() {
        let n = file
            .read(&mut buf)
            .with_context(|| format!("read {}", dbf.display()))?;
        if n == 0 {
            break;
        }
        d.feed(&buf[..n]);
    }
    let e = d.finish();
    if e != encoding_rs::UTF_8 {
        log::warn!(
            "{}: no code page is given (no .cpg); reading the attributes as {} (set 'encoding' to change)",
            path.display(),
            e.name()
        );
    }
    Ok(Some(e))
}

/// `.dbf` reader.
fn dbf_reader(
    path: &Path,
    encoding: Option<&'static encoding_rs::Encoding>,
) -> Result<shapefile::dbase::Reader<std::io::BufReader<std::fs::File>>> {
    use shapefile::dbase;
    let file = std::fs::File::open(path.with_extension("dbf"))
        .with_context(|| format!("open {}", path.with_extension("dbf").display()))?;
    let source = std::io::BufReader::new(file);
    Ok(match encoding {
        Some(e) => dbase::ReaderBuilder::new()
            .with_encoding(dbase::encoding::EncodingRs::from(e))
            .build(source)?,
        None => dbase::Reader::new(source)?,
    })
}

/// Byte offsets in `.shp` of records `start..end`, from `.shx`.
fn shx_offsets(path: &Path, start: usize, end: usize) -> Result<Vec<u64>> {
    use std::io::{Read, Seek, SeekFrom};
    let shx = path.with_extension("shx");
    let mut f = std::fs::File::open(&shx).with_context(|| format!("open {}", shx.display()))?;
    f.seek(SeekFrom::Start(100 + start as u64 * 8))?;
    let mut buf = vec![0u8; (end - start) * 8];
    f.read_exact(&mut buf)
        .with_context(|| format!("read {}", shx.display()))?;
    // Offset and length (big-endian, in 16-bit words)
    Ok(buf
        .as_chunks::<8>()
        .0
        .iter()
        .map(|r| u32::from_be_bytes([r[0], r[1], r[2], r[3]]) as u64 * 2)
        .collect())
}

/// Checks `.shp` and `.dbf` for truncation using the counts and sizes in the `.shx` and `.dbf`
/// headers (otherwise reading fails midway with "failed to fill whole buffer" without naming the
/// file).
fn check_sizes(path: &Path) -> Result<()> {
    use std::io::Read;
    let len = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    let cut = |p: &Path, has: u64, why: String| {
        anyhow::anyhow!(
            "{} is cut short: it has {has} bytes, but {why} (an incomplete copy or download?)",
            p.display()
        )
    };
    let shx = path.with_extension("shx");
    let mut features = None;
    if let (Some(shp_len), Ok(bytes)) = (len(path), std::fs::read(&shx)) {
        // Offset and length (big-endian, in 16-bit words). Record headers are 8 bytes.
        let entries = bytes.get(100..).unwrap_or_default().as_chunks::<8>().0;
        features = Some(entries.len() as u64);
        let ends: Vec<u64> = entries
            .iter()
            .map(|r| {
                let word = |i: usize| u32::from_be_bytes(r[i..i + 4].try_into().unwrap()) as u64;
                word(0) * 2 + 8 + word(4) * 2
            })
            .collect();
        if let Some(i) = ends.iter().position(|&end| end > shp_len) {
            return Err(cut(
                path,
                shp_len,
                format!(
                    "{} puts feature #{} (of {}) at bytes up to {}",
                    shx.display(),
                    i + 1,
                    ends.len(),
                    ends.iter().max().unwrap()
                ),
            ));
        }
    }
    let dbf = path.with_extension("dbf");
    let mut header = [0u8; 12];
    if let (Some(dbf_len), Ok(())) = (
        len(&dbf),
        std::fs::File::open(&dbf).and_then(|mut f| f.read_exact(&mut header)),
    ) {
        let records = u32::from_le_bytes(header[4..8].try_into().unwrap()) as u64;
        let header_len = u16::from_le_bytes([header[8], header[9]]) as u64;
        let record_len = u16::from_le_bytes([header[10], header[11]]) as u64;
        let needs = header_len + records * record_len;
        if dbf_len < needs {
            return Err(cut(
                &dbf,
                dbf_len,
                format!("its header's {records} records of {record_len} bytes need {needs}"),
            ));
        }
        if let Some(n) = features
            && records < n
        {
            bail!(
                "{} has {records} records, but {} lists {n} features (one record for each feature is needed)",
                dbf.display(),
                shx.display()
            );
        }
    }
    Ok(())
}

/// Bounding box of a `.shp` record (a point's coordinates for points). None if empty or unreadable.
fn record_bbox(f: &mut std::fs::File, offset: u64) -> Option<[f64; 4]> {
    use std::io::{Read, Seek, SeekFrom};
    // After the 8-byte record header: shape type (i32) and bbox (f64 × 4; x, y for points).
    let mut b = [0u8; 36];
    f.seek(SeekFrom::Start(offset + 8)).ok()?;
    f.read_exact(&mut b[..20]).ok()?;
    let ty = i32::from_le_bytes(b[0..4].try_into().unwrap());
    let num = |b: &[u8], i: usize| f64::from_le_bytes(b[4 + i * 8..12 + i * 8].try_into().unwrap());
    match ty {
        1 | 11 | 21 => {
            let (x, y) = (num(&b, 0), num(&b, 1));
            Some([x, y, x, y])
        }
        3 | 5 | 8 | 13 | 15 | 18 | 23 | 25 | 28 | 31 => {
            f.read_exact(&mut b[20..36]).ok()?;
            Some([num(&b, 0), num(&b, 1), num(&b, 2), num(&b, 3)])
        }
        _ => None,
    }
}

/// Reads features `start..end` (0-based). With `bbox` (in this CRS), records whose `.shp` bbox misses
/// it are skipped without reading geometry (feature numbers are unchanged).
fn read_chunk(
    path: &Path,
    crs: Crs,
    encoding: Option<&'static encoding_rs::Encoding>,
    bbox: Option<[f64; 4]>,
    start: usize,
    end: usize,
) -> Result<Vec<ExternalFeature>> {
    let mut shapes = shapefile::ShapeReader::from_path(path)?;
    let mut records = dbf_reader(path, encoding)?;
    records.seek(start)?;
    let mut iter = records.iter_records();
    let mut out = Vec::with_capacity(end - start);
    let mut skip = match bbox {
        Some(b) => {
            let offsets = shx_offsets(path, start, end)?;
            let mut f =
                std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
            offsets
                .iter()
                .map(|&o| {
                    record_bbox(&mut f, o)
                        .is_some_and(|r| r[2] < b[0] || r[0] > b[2] || r[3] < b[1] || r[1] > b[3])
                })
                .collect()
        }
        None => vec![false; end - start],
    }
    .into_iter();
    for i in start..end {
        let row = i as i64 + 1;
        if skip.next() == Some(true) {
            iter.next()
                .with_context(|| format!("feature #{row}: missing record"))?
                .with_context(|| format!("feature #{row}"))?;
            continue;
        }
        let shape = shapes
            .read_nth_shape(i)
            .with_context(|| format!("feature #{row}: missing shape"))?
            .with_context(|| format!("feature #{row}"))?;
        let record = iter
            .next()
            .with_context(|| format!("feature #{row}: missing record"))?
            .with_context(|| format!("feature #{row}"))?;
        out.push(feature(crs, row, shape, record));
    }
    Ok(out)
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let crs = match options.crs {
        Some(c) => c,
        None => prj_crs(path)?,
    };
    check_sizes(path)?;
    let encoding = dbf_encoding(path, options)?;
    let mut reader = shapefile::Reader::new(
        shapefile::ShapeReader::from_path(path)?,
        dbf_reader(path, encoding)?,
    );
    if let Ok(count) = reader.shape_count() {
        // With .shx, split by record count and open a reader per chunk to read in parallel
        // (single-threaded parsing is slow). Chunks are emitted in order, at most twice the thread
        // count in flight.
        drop(reader);
        let bbox = options.bbox.map(|b| crs.bbox_from_lonlat(b));
        let chunks = count.div_ceil(CHUNK);
        let window = rayon::current_num_threads() * 2;
        for w in (0..chunks).step_by(window) {
            let parts: Vec<Result<Vec<ExternalFeature>>> = (w..(w + window).min(chunks))
                .into_par_iter()
                .with_max_len(1)
                .map(|c| {
                    read_chunk(
                        path,
                        crs,
                        encoding,
                        bbox,
                        c * CHUNK,
                        ((c + 1) * CHUNK).min(count),
                    )
                })
                .collect();
            for part in parts {
                for feature in part? {
                    f(feature)?;
                }
            }
        }
        return Ok(());
    }
    // Without .shx, read sequentially on one thread and parallelize transform and assembly per batch.
    let mut batch = Vec::with_capacity(CHUNK);
    let flush = |batch: &mut Vec<(i64, Shape, shapefile::dbase::Record)>,
                 f: &mut dyn FnMut(ExternalFeature) -> Result<()>|
     -> Result<()> {
        let done: Vec<ExternalFeature> = batch
            .par_drain(..)
            .map(|(row, shape, record)| feature(crs, row, shape, record))
            .collect();
        for feature in done {
            f(feature)?;
        }
        Ok(())
    };
    for (i, item) in reader.iter_shapes_and_records().enumerate() {
        let row = i as i64 + 1;
        let (shape, record) = item.with_context(|| format!("feature #{row}"))?;
        batch.push((row, shape, record));
        if batch.len() >= CHUNK {
            flush(&mut batch, f)?;
        }
    }
    flush(&mut batch, f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shapefile::dbase::{FieldName, TableWriterBuilder};
    use shapefile::{Point, Polygon, Writer};

    #[test]
    fn polygons_with_holes_and_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("water.shp");
        let table = TableWriterBuilder::new()
            .add_character_field(FieldName::try_from("name").unwrap(), 20)
            .add_numeric_field(FieldName::try_from("rank").unwrap(), 10, 2);
        let mut w = Writer::from_path(&path, table).unwrap();
        let sq = |x: f64, y: f64, s: f64, outer: bool| {
            // In shapefiles outers are clockwise and holes counterclockwise.
            let mut p = vec![
                Point::new(x, y),
                Point::new(x, y + s),
                Point::new(x + s, y + s),
                Point::new(x + s, y),
                Point::new(x, y),
            ];
            if outer {
                PolygonRing::Outer(p)
            } else {
                p.reverse();
                PolygonRing::Inner(p)
            }
        };
        let mut rec = shapefile::dbase::Record::default();
        rec.insert("name".into(), FieldValue::Character(Some("湖".into())));
        rec.insert("rank".into(), FieldValue::Numeric(Some(2.0)));
        // Two outers and one hole (inside the second outer).
        let poly = Polygon::with_rings(vec![
            sq(0.0, 0.0, 1.0, true),
            sq(10.0, 10.0, 4.0, true),
            sq(11.0, 11.0, 1.0, false),
        ]);
        w.write_shape_and_record(&poly, &rec).unwrap();
        drop(w);
        std::fs::write(
            path.with_extension("prj"),
            r#"GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]]"#,
        )
        .unwrap();

        let mut got = Vec::new();
        read(&path, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        let mut props = got[0].props.clone();
        props.sort();
        assert_eq!(
            props,
            vec![
                ("name".to_string(), "湖".to_string()),
                ("rank".to_string(), "2".to_string())
            ]
        );
        let ps = &got[0].geoms.polygons;
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].len(), 2, "the big square has the hole");
        assert_eq!(ps[0][0][0], crs_point(10.0, 10.0));
        assert_eq!(ps[1].len(), 1);
    }

    #[test]
    fn cut_short_files_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pts.shp");
        let table =
            TableWriterBuilder::new().add_character_field(FieldName::try_from("name").unwrap(), 20);
        let mut w = Writer::from_path(&path, table).unwrap();
        for i in 0..3 {
            let mut rec = shapefile::dbase::Record::default();
            rec.insert("name".into(), FieldValue::Character(Some(format!("p{i}"))));
            w.write_shape_and_record(&Point::new(i as f64, 0.0), &rec)
                .unwrap();
        }
        drop(w);
        let read_err = || {
            format!(
                "{:#}",
                read(&path, &Options::default(), &mut |_| Ok(())).unwrap_err()
            )
        };
        let cut = |ext: &str, by: usize| {
            let p = path.with_extension(ext);
            let b = std::fs::read(&p).unwrap();
            std::fs::write(&p, &b[..b.len() - by]).unwrap();
            b
        };
        // Last point of .shp is truncated.
        let shp = cut("shp", 4);
        let e = read_err();
        assert!(
            e.contains("pts.shp is cut short") && e.contains("feature #3 (of 3)"),
            "{e}"
        );
        std::fs::write(&path, shp).unwrap();
        // Last record of .dbf is truncated (the 0x1A end marker too).
        cut("dbf", 5);
        let e = read_err();
        assert!(e.contains("pts.dbf is cut short"), "{e}");
    }

    #[test]
    fn parallel_read_matches_sequential() {
        // Write more than one CHUNK of records and compare parallel reading with .shx to sequential
        // without.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pts.shp");
        let table = TableWriterBuilder::new()
            .add_character_field(FieldName::try_from("name").unwrap(), 20)
            .add_numeric_field(FieldName::try_from("n").unwrap(), 10, 0);
        let mut w = Writer::from_path(&path, table).unwrap();
        let count = CHUNK * 2 + 37;
        for i in 0..count {
            let mut rec = shapefile::dbase::Record::default();
            rec.insert("name".into(), FieldValue::Character(Some(format!("p{i}"))));
            rec.insert("n".into(), FieldValue::Numeric(Some(i as f64)));
            w.write_shape_and_record(&Point::new(i as f64 / 100.0, 1.0), &rec)
                .unwrap();
        }
        drop(w);
        let read_all = || {
            let mut got = Vec::new();
            read(&path, &Options::default(), &mut |mut f| {
                // Attribute order depends on dbase's Record (HashMap), so sort (read_features sorts
                // too).
                f.sort_props();
                got.push(f);
                Ok(())
            })
            .unwrap();
            got
        };
        let parallel = read_all();
        std::fs::remove_file(path.with_extension("shx")).unwrap();
        let sequential = read_all();
        assert_eq!(parallel.len(), count);
        assert_eq!(parallel, sequential);
        assert_eq!(parallel[700].id, 701);
        assert!(
            parallel[700]
                .props
                .contains(&("name".to_string(), "p700".to_string()))
        );
    }

    #[test]
    fn bbox_skips_records_outside_and_keeps_ids() {
        // With .shx, records whose bbox misses the bounds yield neither geometry nor attributes.
        // Feature numbers are unchanged.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pts.shp");
        let table =
            TableWriterBuilder::new().add_numeric_field(FieldName::try_from("n").unwrap(), 10, 0);
        let mut w = Writer::from_path(&path, table).unwrap();
        let count = CHUNK * 2 + 37;
        for i in 0..count {
            let mut rec = shapefile::dbase::Record::default();
            rec.insert("n".into(), FieldValue::Numeric(Some(i as f64)));
            w.write_shape_and_record(&Point::new(i as f64 / 100.0, 1.0), &rec)
                .unwrap();
        }
        drop(w);
        let options = Options {
            bbox: Some([5.005, 0.0, 10.005, 2.0]),
            ..Options::default()
        };
        let mut got = Vec::new();
        read(&path, &options, &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 500);
        for f in &got {
            let n: usize = f
                .props
                .iter()
                .find(|(k, _)| k == "n")
                .unwrap()
                .1
                .parse()
                .unwrap();
            assert_eq!(f.id, n as i64 + 1);
            assert!((501..=1000).contains(&n), "{n}");
        }
    }

    #[test]
    fn dbf_text_encoding() {
        // Shift_JIS .dbf. Readable with language driver ID (0x13); without it, detected from
        // content, and .cpg or the schema's encoding take precedence when present.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sjis.shp");
        let table = TableWriterBuilder::with_encoding(
            shapefile::dbase::encoding::EncodingRs::from(encoding_rs::SHIFT_JIS),
        )
        .add_character_field(FieldName::try_from("name").unwrap(), 40);
        let mut w = Writer::from_path(&path, table).unwrap();
        for name in ["札幌市中央区", "ｶﾀｶﾅ～"] {
            let mut rec = shapefile::dbase::Record::default();
            rec.insert("name".into(), FieldValue::Character(Some(name.into())));
            w.write_shape_and_record(&Point::new(141.0, 43.0), &rec)
                .unwrap();
        }
        drop(w);
        let names = |options: &Options| {
            let mut got = Vec::new();
            read(&path, options, &mut |f| {
                got.push(f.props[0].1.clone());
                Ok(())
            })
            .unwrap();
            got
        };
        let sjis = vec!["札幌市中央区".to_string(), "ｶﾀｶﾅ～".to_string()];
        let dbf = path.with_extension("dbf");
        assert_eq!(std::fs::read(&dbf).unwrap()[29], 0x13);
        assert_eq!(names(&Options::default()), sjis);
        // Clear the language driver ID.
        let mut bytes = std::fs::read(&dbf).unwrap();
        bytes[29] = 0;
        std::fs::write(&dbf, &bytes).unwrap();
        assert_eq!(names(&Options::default()), sjis);
        // .cpg takes precedence (here a wrong value, so text is garbled).
        std::fs::write(path.with_extension("cpg"), "1252").unwrap();
        assert_ne!(names(&Options::default()), sjis);
        // The schema's encoding takes precedence over that.
        let o = Options {
            encoding: Some(encoding_rs::SHIFT_JIS),
            ..Default::default()
        };
        assert_eq!(names(&o), sjis);
        // Same for sequential reading without .shx.
        std::fs::remove_file(path.with_extension("shx")).unwrap();
        assert_eq!(names(&o), sjis);
    }

    fn crs_point(x: f64, y: f64) -> [f64; 2] {
        Crs::Wgs84.to_world(x, y)
    }

    #[test]
    fn crs_from_prj() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.shp");
        assert_eq!(prj_crs(&p).unwrap(), Crs::Wgs84);
        std::fs::write(
            dir.path().join("a.prj"),
            r#"PROJCS["WGS_84_Pseudo_Mercator",GEOGCS["GCS_WGS_1984",DATUM["D_WGS_1984",SPHEROID["WGS_1984",6378137.0,298.257223563]]],PROJECTION["Mercator"],UNIT["Meter",1.0]]"#,
        )
        .unwrap();
        assert_eq!(prj_crs(&p).unwrap(), Crs::WebMercator);
        use crate::tm::Tm;
        for (wkt, crs) in [
            (
                r#"PROJCS["JGD2011 / Japan Plane Rectangular CS XII",GEOGCS["JGD2011"]]"#,
                Some(Crs::Tm(Tm::JapanPlane(12))),
            ),
            (
                r#"PROJCS["JGD_2011_Japan_Zone_9",GEOGCS["GCS_JGD_2011",DATUM["D_JGD_2011",SPHEROID["GRS_1980",6378137.0,298.257222101]]],PROJECTION["Transverse_Mercator"],PARAMETER["Scale_Factor",0.9999],PARAMETER["Central_Meridian",139.8333333333333],PARAMETER["Latitude_Of_Origin",36.0],UNIT["Meter",1.0]]"#,
                Some(Crs::Tm(Tm::JapanPlane(9))),
            ),
            (
                r#"PROJCS["WGS_1984_UTM_Zone_54N",GEOGCS["GCS_WGS_1984"],PROJECTION["Transverse_Mercator"]]"#,
                Some(Crs::Tm(Tm::Utm {
                    zone: 54,
                    south: false,
                })),
            ),
            (
                r#"PROJCS["unnamed",GEOGCS["JGD2000"],AUTHORITY["EPSG","2451"]]"#,
                Some(Crs::Tm(Tm::JapanPlane(9))),
            ),
            (
                r#"GEOGCS["GCS_JGD_2011",DATUM["D_JGD_2011"]]"#,
                Some(Crs::Wgs84),
            ),
            // Tokyo Datum
            (
                r#"PROJCS["Tokyo / Japan Plane Rectangular CS IX",GEOGCS["Tokyo"]]"#,
                Some(Crs::Tokyo(Some(Tm::JapanPlane(9)))),
            ),
            (
                r#"PROJCS["Japan_Zone_12",GEOGCS["GCS_Tokyo",DATUM["D_Tokyo",SPHEROID["Bessel_1841",6377397.155,299.1528128]]],PROJECTION["Transverse_Mercator"]]"#,
                Some(Crs::Tokyo(Some(Tm::JapanPlane(12)))),
            ),
            (
                r#"PROJCS["Tokyo / UTM zone 54N",GEOGCS["Tokyo"]]"#,
                Some(Crs::Tokyo(Some(Tm::Utm {
                    zone: 54,
                    south: false,
                }))),
            ),
            (r#"GEOGCS["Tokyo",DATUM["Tokyo"]]"#, Some(Crs::Tokyo(None))),
            (
                r#"GEOGCS["GCS_Tokyo",DATUM["D_Tokyo"]]"#,
                Some(Crs::Tokyo(None)),
            ),
            // CRSs not recognizable by name are read by converting WKT to a proj4 string.
            (r#"PROJCS["RGF_1993_Lambert_93",GEOGCS["GCS_RGF_1993",DATUM["D_RGF_1993",SPHEROID["GRS_1980",6378137.0,298.257222101]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Lambert_Conformal_Conic"],PARAMETER["False_Easting",700000.0],PARAMETER["False_Northing",6600000.0],PARAMETER["Central_Meridian",3.0],PARAMETER["Standard_Parallel_1",49.0],PARAMETER["Standard_Parallel_2",44.0],PARAMETER["Latitude_Of_Origin",46.5],UNIT["Meter",1.0]]"#, Some(Crs::parse(r#"PROJCS["RGF_1993_Lambert_93",GEOGCS["GCS_RGF_1993",DATUM["D_RGF_1993",SPHEROID["GRS_1980",6378137.0,298.257222101]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Lambert_Conformal_Conic"],PARAMETER["False_Easting",700000.0],PARAMETER["False_Northing",6600000.0],PARAMETER["Central_Meridian",3.0],PARAMETER["Standard_Parallel_1",49.0],PARAMETER["Standard_Parallel_2",44.0],PARAMETER["Latitude_Of_Origin",46.5],UNIT["Meter",1.0]]"#).unwrap())),
            // WKT missing parameters cannot be read.
            (
                r#"PROJCS["NAD27 / California zone I",GEOGCS["NAD27"],PROJECTION["Lambert_Conformal_Conic_2SP"]]"#,
                None,
            ),
        ] {
            std::fs::write(dir.path().join("a.prj"), wkt).unwrap();
            match crs {
                Some(c) => assert_eq!(prj_crs(&p).unwrap(), c, "{wkt}"),
                None => assert!(prj_crs(&p).is_err(), "{wkt}"),
            }
        }
    }
}
