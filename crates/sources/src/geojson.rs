//! GeoJSON (RFC 7946) and GeoJSON Text Sequences (one feature per line) reader.
//!
//! FeatureCollection `features` are handed over one at a time, so the file is never fully loaded.
//! Files with `.geojsonl` / `.geojsons` / `.geojsonseq` / `.ndjson` / `.jsonl` are read as one
//! feature per line. A top-level array may hold GeoJSON features or plain objects (common in API
//! responses, `[{"name": "A", "lat": 43, "lon": 141}, ...]`). Plain objects become points from
//! their lon/lat keys (chosen with `lon` / `lat`, or found among `lon` `lng` `longitude` and `lat`
//! `latitude`, plus the Japanese words for each) with the remaining keys as attributes.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::de::{DeserializeSeed, Error as _, MapAccess, SeqAccess, Visitor};
use serde_json::Value as J;

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options, push_json_prop};

struct Ctx<'a> {
    crs: Crs,
    /// When the CRS is set in the config, the file's `crs` is ignored.
    crs_fixed: bool,
    row: i64,
    f: &'a mut dyn FnMut(ExternalFeature) -> Result<()>,
    /// The mapped file and the offset up to which pages were released (pages already parsed are
    /// released so RSS does not grow).
    mapped: Option<&'a memmap2::Mmap>,
    released: usize,
    /// Batch size in bytes for FeatureCollection features.
    batch_bytes: usize,
    /// How to read non-GeoJSON objects.
    records: &'a Records<'a>,
    /// TopoJSON object to read (None for all).
    layer: Option<&'a str>,
}

/// Settings for turning non-GeoJSON objects (no `type`) into point features, and the count of objects
/// whose position could not be read (shared across threads for line-based reading).
#[derive(Default)]
struct Records<'a> {
    /// Lon/lat keys (config `lon` / `lat`).
    lon: Option<&'a str>,
    lat: Option<&'a str>,
    unreadable: std::sync::atomic::AtomicU64,
    example: std::sync::Mutex<Option<String>>,
    /// Count of features with unreadable geometry and a description of the first (attributes are
    /// still passed without geometry).
    bad_geometry: std::sync::atomic::AtomicU64,
    bad_geometry_example: std::sync::Mutex<Option<String>>,
}

impl Records<'_> {
    /// GeoJSON feature with a point from the lon/lat keys and the rest as attributes.
    fn to_feature(&self, mut obj: serde_json::Map<String, J>) -> J {
        let key =
            |given: Option<&str>, names: &[&str], obj: &serde_json::Map<String, J>| match given {
                Some(k) => obj.contains_key(k).then(|| k.to_string()),
                None => names
                    .iter()
                    .find_map(|n| obj.keys().find(|k| k.to_lowercase() == *n).cloned()),
            };
        let lon_key = key(self.lon, &LON_KEYS, &obj);
        let lat_key = key(self.lat, &LAT_KEYS, &obj);
        let degrees = |v: &J| match v {
            J::Number(n) => n.as_f64().ok_or_else(|| v.to_string()),
            J::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .or_else(|| crate::csv::parse_degrees(s))
                .ok_or_else(|| s.clone()),
            _ => Err(v.to_string()),
        };
        let mut geometry = J::Null;
        if let (Some(kx), Some(ky)) = (&lon_key, &lat_key) {
            let (x, y) = (obj.remove(kx).unwrap(), obj.remove(ky).unwrap());
            if !x.is_null() && !y.is_null() {
                match (degrees(&x), degrees(&y)) {
                    (Ok(x), Ok(y)) => {
                        geometry = serde_json::json!({"type": "Point", "coordinates": [x, y]});
                    }
                    (Err(bad), _) | (_, Err(bad)) => {
                        self.unreadable
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        self.example.lock().unwrap().get_or_insert(bad);
                    }
                }
            }
        }
        // As in GeoJSON, a numeric `id` becomes the feature ID; it is also kept as an attribute.
        let id = obj.get("id").filter(|v| v.is_number()).cloned();
        let mut f = serde_json::json!({"type": "Feature", "geometry": geometry, "properties": obj});
        if let Some(id) = id {
            f["id"] = id;
        }
        f
    }

    /// Counts a feature with unreadable geometry (`place` is e.g. "feature #3" or "line 12").
    fn skip_geometry(&self, place: &dyn Fn() -> String, e: &anyhow::Error) {
        self.bad_geometry
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut example = self
            .bad_geometry_example
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Read in parallel, so this is not necessarily the first one in the file.
        example.get_or_insert_with(|| format!("{}: {e:#}", place()));
    }

    fn warn(&self, path: &Path) {
        let bad = self.bad_geometry.load(std::sync::atomic::Ordering::Relaxed);
        if bad > 0 {
            log::warn!(
                "{}: {bad} features have a geometry that cannot be read (e.g. {}); \
                 they are read without a geometry",
                path.display(),
                self.bad_geometry_example
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_default()
            );
        }
        let n = self.unreadable.load(std::sync::atomic::Ordering::Relaxed);
        if n > 0 {
            log::warn!(
                "{}: {n} objects have a longitude / latitude that is not a number or \
                 degrees-minutes-seconds (e.g. '{}'); they have no position",
                path.display(),
                self.example.lock().unwrap().clone().unwrap_or_default()
            );
        }
    }
}

/// Lon/lat keys looked up in object arrays (compared lowercased; earlier wins).
const LON_KEYS: [&str; 5] = ["lon", "lng", "longitude", "経度", "long"];
const LAT_KEYS: [&str; 3] = ["lat", "latitude", "緯度"];

/// Batch size for FeatureCollection features (4 MiB per thread; smaller in tests).
fn options_batch_bytes() -> usize {
    #[cfg(test)]
    if let Some(b) = TEST_BATCH_BYTES.with(|b| b.get()) {
        return b;
    }
    rayon::current_num_threads() * (4 << 20)
}

#[cfg(test)]
thread_local! {
    static TEST_BATCH_BYTES: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

impl Ctx<'_> {
    /// Returns pages of the mapped file before `ptr` (already parsed) to the OS; touching them again
    /// rereads from the file.
    fn release_before(&mut self, ptr: *const u8) {
        let Some(map) = self.mapped else { return };
        let Some(off) = (ptr as usize).checked_sub(map.as_ptr() as usize) else {
            return;
        };
        let end = off.min(map.len()) / 4096 * 4096;
        if end > self.released {
            // SAFETY: read-only file mapping and no references into the released range remain
            // (those features are parsed). Touching it again just rereads the same file contents.
            #[cfg(unix)]
            unsafe {
                let _ = map.unchecked_advise_range(
                    memmap2::UncheckedAdvice::DontNeed,
                    self.released,
                    end - self.released,
                );
            }
            self.released = end;
        }
    }
    /// Turns a plain (non-GeoJSON) object into a feature with a lon/lat point and the rest as
    /// attributes.
    fn record(&mut self, obj: serde_json::Map<String, J>) -> Result<()> {
        let f = self.records.to_feature(obj);
        self.feature(f)
    }

    fn feature(&mut self, v: J) -> Result<()> {
        self.row += 1;
        let row = self.row;
        let place = || format!("feature #{row}");
        let f = convert(v, row, self.crs, self.records, &place).with_context(place)?;
        (self.f)(f)
    }
}

fn position(b: &mut GeomBuilder, c: &J) -> Result<()> {
    let a = c.as_array().context("a position must be an array")?;
    let (Some(x), Some(y)) = (a.first().and_then(J::as_f64), a.get(1).and_then(J::as_f64)) else {
        bail!("bad position {c}");
    };
    b.coord(x, y);
    Ok(())
}

fn positions(b: &mut GeomBuilder, c: &J) -> Result<()> {
    for p in c.as_array().context("expected an array of positions")? {
        position(b, p)?;
    }
    Ok(())
}

fn polygon(b: &mut GeomBuilder, c: &J) -> Result<()> {
    b.begin_polygon();
    for ring in c
        .as_array()
        .context("a polygon must be an array of rings")?
    {
        positions(b, ring)?;
        b.end_line();
    }
    b.end_polygon();
    Ok(())
}

fn geometry(b: &mut GeomBuilder, g: &J) -> Result<()> {
    if g.is_null() {
        return Ok(());
    }
    let t = g
        .get("type")
        .and_then(J::as_str)
        .context("geometry has no type")?;
    if t == "GeometryCollection" {
        for c in g
            .get("geometries")
            .and_then(J::as_array)
            .context("no geometries")?
        {
            geometry(b, c)?;
        }
        return Ok(());
    }
    let c = g
        .get("coordinates")
        .context("geometry has no coordinates")?;
    match t {
        "Point" => {
            position(b, c)?;
            b.end_points();
        }
        "MultiPoint" => {
            positions(b, c)?;
            b.end_points();
        }
        "LineString" => {
            positions(b, c)?;
            b.end_line();
        }
        "MultiLineString" => {
            for l in c.as_array().context("bad MultiLineString")? {
                positions(b, l)?;
                b.end_line();
            }
        }
        "Polygon" => polygon(b, c)?,
        "MultiPolygon" => {
            for p in c.as_array().context("bad MultiPolygon")? {
                polygon(b, p)?;
            }
        }
        _ => bail!("unknown geometry type '{t}'"),
    }
    Ok(())
}

fn convert(
    v: J,
    row: i64,
    crs: Crs,
    records: &Records,
    place: &dyn Fn() -> String,
) -> Result<ExternalFeature> {
    let (mut f, has_id) = convert_without_row(v, crs, records, place)?;
    if !has_id {
        f.id = row;
    }
    Ok(f)
}

/// Converts to a feature. Without `id` the feature ID stays 0 (second return value false); the row
/// number is filled in later. Unreadable geometry (no coordinates, non-numeric positions, unknown
/// type, ...) yields a feature without geometry and is counted, so one bad feature in a large file
/// does not stop the whole read (tippecanoe and GDAL also skip and continue).
fn convert_without_row(
    v: J,
    crs: Crs,
    records: &Records,
    place: &dyn Fn() -> String,
) -> Result<(ExternalFeature, bool)> {
    let t = v
        .get("type")
        .and_then(J::as_str)
        .context("object has no type")?;
    let mut b = GeomBuilder::new(crs);
    let mut props = Vec::new();
    let mut text = Vec::new();
    let mut id = None;
    if t == "Feature" {
        if let Some(g) = v.get("geometry")
            && let Err(e) = geometry(&mut b, g)
        {
            records.skip_geometry(place, &e);
            b = GeomBuilder::new(crs);
        }
        if let Some(p) = v.get("properties").and_then(J::as_object) {
            for (k, v) in p {
                push_json_prop(&mut props, &mut text, k, v);
            }
        }
        id = v.get("id").and_then(J::as_i64);
        // tippecanoe per-feature settings ({"minzoom": 5, "maxzoom": 9, "layer": "x"}) become
        // attributes such as `tippecanoe.minzoom`.
        if let Some(t @ J::Object(_)) = v.get("tippecanoe") {
            push_json_prop(&mut props, &mut text, "tippecanoe", t);
            // The container's raw JSON string itself is not needed.
            if let Some(i) = props.iter().position(|(k, _)| k == "tippecanoe") {
                props.remove(i);
                text.remove(i);
            }
        }
    } else if let Err(e) = geometry(&mut b, &v) {
        records.skip_geometry(place, &e);
        b = GeomBuilder::new(crs);
    }
    Ok((
        ExternalFeature {
            id: id.unwrap_or(0),
            props,
            text,
            geoms: b.finish(),
        },
        id.is_some(),
    ))
}

/// Legacy GeoJSON `crs` member (`{"type": "name", "properties": {"name": "EPSG:3857"}}`).
fn crs_member(v: &J) -> Result<Crs> {
    let name = v
        .pointer("/properties/name")
        .and_then(J::as_str)
        .context("unsupported crs member")?;
    Crs::parse(name)
}

struct TopLevel<'a, 'b>(&'a mut Ctx<'b>);

impl<'de> DeserializeSeed<'de> for TopLevel<'_, '_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for TopLevel<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a GeoJSON object or an array of features or objects")
    }

    /// Top-level array: GeoJSON features (with `type`) as is, other objects as lon/lat points.
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let ctx = self.0;
        while let Some(v) = seq.next_element::<J>()? {
            let r = match v {
                J::Object(o) if o.get("type").is_some_and(J::is_string) => {
                    ctx.feature(J::Object(o))
                }
                J::Object(o) => ctx.record(o),
                other => {
                    let text: String = other.to_string().chars().take(60).collect();
                    Err(anyhow::anyhow!(
                        "item #{} is not an object: {text}",
                        ctx.row + 1
                    ))
                }
            };
            r.map_err(|e| A::Error::custom(format!("{e:#}")))?;
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let ctx = self.0;
        let mut rest = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if key == "features" {
                map.next_value_seed(FeatureSeq(ctx))?;
                continue;
            }
            let v: J = map.next_value()?;
            if key == "crs" && !ctx.crs_fixed {
                ctx.crs = crs_member(&v).map_err(|e| A::Error::custom(format!("{e:#}")))?;
            }
            rest.insert(key, v);
        }
        match rest.get("type").and_then(J::as_str) {
            Some("FeatureCollection") => Ok(()),
            Some("Topology") => {
                let layer = ctx.layer;
                crate::topojson::for_each_feature(&rest, layer, &mut |f| ctx.feature(f))
                    .map_err(|e| A::Error::custom(format!("{e:#}")))
            }
            Some(_) => ctx
                .feature(J::Object(rest))
                .map_err(|e| A::Error::custom(format!("{e:#}"))),
            // Not GeoJSON: read an inner array of objects (API responses like `{"data": [...]}` or
            // `{"results": [...]}`); the first such array if there are several.
            None => {
                let records = rest.into_iter().find_map(|(_, v)| match v {
                    J::Array(a) if !a.is_empty() && a.iter().all(J::is_object) => Some(a),
                    _ => None,
                });
                let Some(records) = records else {
                    return Err(A::Error::custom(
                        "object has no type (and no array of objects to read)",
                    ));
                };
                for v in records {
                    let J::Object(o) = v else { unreachable!() };
                    let r = if o.get("type").is_some_and(J::is_string) {
                        ctx.feature(J::Object(o))
                    } else {
                        ctx.record(o)
                    };
                    r.map_err(|e| A::Error::custom(format!("{e:#}")))?;
                }
                Ok(())
            }
        }
    }
}

struct FeatureSeq<'a, 'b>(&'a mut Ctx<'b>);

impl<'de> DeserializeSeed<'de> for FeatureSeq<'_, '_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for FeatureSeq<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an array of features")
    }

    /// Slices features out as raw JSON into batches (fast, since it only tracks tokens) and parses
    /// each batch on another thread, slicing the next batch meanwhile. Features are emitted in file
    /// order.
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let ctx = self.0;
        let crs = ctx.crs;
        let err = |e: anyhow::Error| A::Error::custom(format!("{e:#}"));
        let budget = ctx.batch_bytes;
        let mut first_row = ctx.row + 1;
        std::thread::scope(|s| -> Result<(), A::Error> {
            let mut pending: Option<std::thread::ScopedJoinHandle<'_, Vec<Parsed>>> = None;
            let deliver = |h: std::thread::ScopedJoinHandle<'_, Vec<Parsed>>,
                           ctx: &mut Ctx<'_>|
             -> Result<()> {
                let parts = h
                    .join()
                    .map_err(|_| anyhow::anyhow!("parser thread panicked"))?;
                for part in parts {
                    for (mut f, has_id) in part? {
                        ctx.row += 1;
                        if !has_id {
                            f.id = ctx.row;
                        }
                        (ctx.f)(f)?;
                    }
                }
                Ok(())
            };
            loop {
                let mut batch: Vec<&'de serde_json::value::RawValue> = Vec::new();
                let mut bytes = 0;
                let mut end = false;
                while bytes < budget {
                    match seq.next_element::<&'de serde_json::value::RawValue>()? {
                        Some(v) => {
                            bytes += v.get().len();
                            batch.push(v);
                        }
                        None => {
                            end = true;
                            break;
                        }
                    }
                }
                if let Some(h) = pending.take() {
                    deliver(h, ctx).map_err(err)?;
                }
                // The previous batch is fully emitted, so release pages before the current batch.
                if let Some(first) = batch.first() {
                    ctx.release_before(first.get().as_ptr());
                }
                if !batch.is_empty() {
                    let start = first_row;
                    first_row += batch.len() as i64;
                    let records = ctx.records;
                    pending = Some(s.spawn(move || parse_raw(&batch, start, crs, records)));
                }
                if end {
                    break;
                }
            }
            if let Some(h) = pending.take() {
                deliver(h, ctx).map_err(err)?;
            }
            Ok(())
        })
    }
}

/// Parses raw JSON features in parallel (`first_row` is the number of the first feature, 1-based).
/// Split into four times the thread count chunks.
fn parse_raw(
    batch: &[&serde_json::value::RawValue],
    first_row: i64,
    crs: Crs,
    records: &Records,
) -> Vec<Parsed> {
    use rayon::prelude::*;
    let size = batch
        .len()
        .div_ceil(rayon::current_num_threads() * 4)
        .max(1);
    batch
        .par_chunks(size)
        .enumerate()
        .map(|(c, chunk)| {
            let mut out = Vec::with_capacity(chunk.len());
            for (i, raw) in chunk.iter().enumerate() {
                let row = first_row + (c * size + i) as i64;
                let v: J =
                    serde_json::from_str(raw.get()).with_context(|| format!("feature #{row}"))?;
                let place = || format!("feature #{row}");
                let (mut f, has_id) =
                    convert_without_row(v, crs, records, &place).with_context(place)?;
                f.sort_props();
                out.push((f, has_id));
            }
            Ok(out)
        })
        .collect()
}

fn is_sequence(path: &Path) -> Result<bool> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "geojsonl" | "geojsons" | "geojsonseq" | "ndjson" | "jsonl"
    ) {
        return Ok(true);
    }
    let mut head = Vec::new();
    File::open(path)?.take(SNIFF_BYTES).read_to_end(&mut head)?;
    Ok(looks_like_sequence(&head))
}

/// Number of bytes sniffed to decide the format.
const SNIFF_BYTES: u64 = 1 << 20;

/// Reads line by line even with extensions like `.geojson` when the content is one feature per line
/// (`ogr2ogr -f GeoJSONSeq` output, stdin): it starts with RS (0x1E), or the first line alone is a
/// JSON object other than a FeatureCollection and more content follows.
fn looks_like_sequence(head: &[u8]) -> bool {
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(head.len());
    let head = &head[start..];
    if head.first() == Some(&0x1e) {
        return true;
    }
    let Some(nl) = head.iter().position(|&b| b == b'\n') else {
        return false;
    };
    let rest_has_more = head[nl..].iter().any(|b| !b.is_ascii_whitespace());
    rest_has_more
        && serde_json::from_slice::<J>(&head[..nl]).is_ok_and(|v| {
            v.is_object() && v.get("type").and_then(J::as_str) != Some("FeatureCollection")
        })
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let crs = options.crs.unwrap_or(Crs::Wgs84);
    let crs_fixed = options.crs.is_some();
    let records = Records {
        lon: options.lon.as_deref(),
        lat: options.lat.as_deref(),
        ..Default::default()
    };
    let file = File::open(path)?;
    if is_sequence(path)? {
        let mut ctx = Ctx {
            crs,
            crs_fixed,
            row: 0,
            f,
            mapped: None,
            released: 0,
            batch_bytes: 0,
            records: &records,
            layer: options.layer.as_deref(),
        };
        read_sequence(BufReader::with_capacity(1 << 20, file), &mut ctx)?;
        records.warn(path);
        return Ok(());
    }
    // Map the file and read it as bytes (tokenizing is much faster than from Read, and features can
    // be sliced without copying).
    let map = if file.metadata()?.len() == 0 {
        None
    } else {
        // SAFETY: the input file must not be modified while reading (same assumption as other
        // readers).
        Some(unsafe { memmap2::Mmap::map(&file)? })
    };
    let bytes: &[u8] = map.as_deref().unwrap_or(&[]);
    let mut ctx = Ctx {
        crs,
        crs_fixed,
        row: 0,
        f,
        mapped: map.as_ref(),
        released: 0,
        batch_bytes: options_batch_bytes(),
        records: &records,
        layer: options.layer.as_deref(),
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    TopLevel(&mut ctx).deserialize(&mut de).map_err(eof_hint)?;
    de.end().map_err(eof_hint)?;
    records.warn(path);
    Ok(())
}

/// When JSON ends mid-file, hint that the file may be truncated.
fn eof_hint(e: serde_json::Error) -> anyhow::Error {
    if e.is_eof() {
        anyhow::Error::new(e).context("the file is cut short (an incomplete copy or download?)")
    } else {
        e.into()
    }
}

/// Reads one feature per line in parallel, in chunks split at line breaks (emitted in file order).
/// The next chunk is read and parsed on another thread while the previous chunk's features are
/// emitted.
fn read_sequence(reader: impl BufRead + Send, ctx: &mut Ctx<'_>) -> Result<()> {
    read_sequence_in(reader, ctx, 4 << 20)
}

/// [`read_sequence`] with a given chunk size in bytes.
fn read_sequence_in(
    mut reader: impl BufRead + Send,
    ctx: &mut Ctx<'_>,
    block: usize,
) -> Result<()> {
    let crs = ctx.crs;
    let records = ctx.records;
    let mut line_no = 1usize;
    let mut current: Vec<Parsed> = Vec::new();
    loop {
        let (next, delivered) = std::thread::scope(|s| {
            let next = s.spawn(|| -> Result<Option<Vec<Parsed>>> {
                let blocks = read_blocks(&mut reader, &mut line_no, block)?;
                if blocks.is_empty() {
                    return Ok(None);
                }
                Ok(Some(parse_blocks(&blocks, crs, records)))
            });
            let delivered = (|| -> Result<()> {
                for part in std::mem::take(&mut current) {
                    for (mut f, has_id) in part? {
                        ctx.row += 1;
                        if !has_id {
                            f.id = ctx.row;
                        }
                        (ctx.f)(f)?;
                    }
                }
                Ok(())
            })();
            let next = next
                .join()
                .map_err(|_| anyhow::anyhow!("reader thread panicked"));
            (next, delivered)
        });
        delivered?;
        match next?? {
            Some(p) => current = p,
            None => return Ok(()),
        }
    }
}

/// Features parsed from one chunk (and whether they had an `id`).
type Parsed = Result<Vec<(ExternalFeature, bool)>>;

/// Reads thread-count chunks (about 4 MiB each, up to the end of a line), keeping at most twice that
/// including chunks being emitted. Paired with the number of each chunk's first line (1-based).
fn read_blocks(
    reader: &mut impl BufRead,
    line_no: &mut usize,
    block: usize,
) -> Result<Vec<(usize, Vec<u8>)>> {
    let window = rayon::current_num_threads();
    let mut blocks = Vec::with_capacity(window);
    while blocks.len() < window {
        let mut buf = Vec::with_capacity(block + 4096);
        reader.take(block as u64).read_to_end(&mut buf)?;
        if buf.is_empty() {
            break;
        }
        // If cut mid-line, read to the end of the line.
        if buf.last() != Some(&b'\n') {
            reader.read_until(b'\n', &mut buf)?;
        }
        let start = *line_no;
        *line_no += buf.iter().filter(|&&b| b == b'\n').count();
        blocks.push((start, buf));
    }
    Ok(blocks)
}

fn parse_blocks(blocks: &[(usize, Vec<u8>)], crs: Crs, records: &Records) -> Vec<Parsed> {
    use rayon::prelude::*;
    blocks
        .par_iter()
        .map(|(start, buf)| {
            let mut out = Vec::new();
            for (i, line) in buf.split(|&b| b == b'\n').enumerate() {
                let line = line.trim_ascii();
                let line = line.strip_prefix(b"\x1e").unwrap_or(line).trim_ascii();
                if line.is_empty() {
                    continue;
                }
                let n = start + i;
                let v: J = serde_json::from_slice(line).with_context(|| format!("line {n}"))?;
                // Non-GeoJSON objects become lon/lat points.
                let v = match v {
                    J::Object(o) if !o.get("type").is_some_and(J::is_string) => {
                        records.to_feature(o)
                    }
                    v => v,
                };
                let place = || format!("line {n}");
                let (mut f, has_id) =
                    convert_without_row(v, crs, records, &place).with_context(place)?;
                // Sort here (read_features then only checks the order).
                f.sort_props();
                out.push((f, has_id));
            }
            Ok(out)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn read_str(name: &str, text: &str) -> Result<Vec<ExternalFeature>> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(name);
        std::fs::File::create(&p)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        let mut out = Vec::new();
        read(&p, &Options::default(), &mut |f| {
            out.push(f);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn cut_short_file_says_so() {
        let full = r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":{"type":"Point","coordinates":[1,2]},"properties":{}}]}"#;
        let e = read_str("a.geojson", &full[..full.len() - 10]).unwrap_err();
        assert!(format!("{e:#}").contains("the file is cut short"), "{e:#}");
        // Syntax errors other than early EOF get no hint.
        let e = read_str("b.geojson", &full.replace("}]}", "},]}")).unwrap_err();
        assert!(!format!("{e:#}").contains("cut short"), "{e:#}");
    }

    fn prop<'a>(f: &'a ExternalFeature, k: &str) -> Option<&'a str> {
        f.props
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn arrays_of_objects_and_features() {
        let fs = read_str(
            "a.json",
            r#"[{"id": 7, "name": "A", "Lat": 43, "lng": "141.5", "tags": {"k": 1}},
                {"name": "B", "緯度": "43度30分", "経度": "141度"},
                {"name": "C", "lat": null, "lon": null},
                {"name": "D", "lat": "?", "lon": 141},
                {"type": "Feature", "properties": {"name": "E"}, "geometry": {"type": "Point", "coordinates": [140, 42]}}]"#,
        )
        .unwrap();
        assert_eq!(fs.len(), 5);
        let a = &fs[0];
        assert_eq!(a.id, 7);
        assert_eq!(prop(a, "name"), Some("A"));
        assert_eq!(prop(a, "Lat"), None);
        assert_eq!(prop(a, "tags"), Some(r#"{"k":1}"#));
        assert_eq!(a.geoms.points, vec![Crs::Wgs84.to_world(141.5, 43.0)]);
        assert_eq!(fs[1].geoms.points, vec![Crs::Wgs84.to_world(141.0, 43.5)]);
        assert_eq!(fs[1].id, 2);
        assert!(fs[2].geoms.points.is_empty() && fs[3].geoms.points.is_empty());
        assert_eq!(prop(&fs[4], "name"), Some("E"));
        assert_eq!(fs[4].geoms.points, vec![Crs::Wgs84.to_world(140.0, 42.0)]);
        // Keys set in the config.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("b.json");
        std::fs::write(&p, r#"[{"px": 141, "py": 43, "lat": 0, "lon": 0}]"#).unwrap();
        let options = Options {
            lon: Some("px".into()),
            lat: Some("py".into()),
            ..Default::default()
        };
        let mut got = Vec::new();
        read(&p, &options, &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got[0].geoms.points, vec![Crs::Wgs84.to_world(141.0, 43.0)]);
        assert_eq!(prop(&got[0], "lat"), Some("0"));
        // Non-object elements are an error.
        assert!(read_str("c.json", "[1, 2]").is_err());
        // Object wrapping an array.
        let fs = read_str(
            "d.json",
            r#"{"count": 2, "meta": [], "data": [{"lat": 43, "lon": 141}, {"lat": 44, "lon": 142, "n": 1}]}"#,
        )
        .unwrap();
        assert_eq!(fs.len(), 2);
        assert_eq!(prop(&fs[1], "n"), Some("1"));
        assert!(read_str("e.json", r#"{"count": 2}"#).is_err());
        // Also line-delimited.
        let fs = read_str(
            "f.ndjson",
            "{\"lat\": 43, \"lon\": 141, \"n\": 1}\n{\"lat\": \"x\", \"lon\": 141}\n{\"type\": \"Feature\", \"properties\": {}, \"geometry\": null}\n",
        )
        .unwrap();
        assert_eq!(fs.len(), 3);
        assert_eq!(fs[0].geoms.points, vec![Crs::Wgs84.to_world(141.0, 43.0)]);
        assert!(fs[1].geoms.points.is_empty());
    }

    #[test]
    fn feature_collection() {
        let fs = read_str(
            "a.geojson",
            r#"{"type": "FeatureCollection", "name": "x", "features": [
                {"type": "Feature", "id": 42, "properties": {"name": "札幌", "pop": 1.97e6, "n": null},
                 "geometry": {"type": "Point", "coordinates": [141.35, 43.06]}},
                {"type": "Feature", "properties": {}, "geometry": {"type": "MultiPolygon", "coordinates":
                  [[[[0,0],[1,0],[1,1],[0,0]], [[0.2,0.1],[0.3,0.1],[0.3,0.2],[0.2,0.1]]], [[[5,5],[6,5],[6,6],[5,5]]]]}},
                {"type": "Feature", "properties": {"k": [1]}, "geometry": {"type": "GeometryCollection", "geometries": [
                  {"type": "Point", "coordinates": [1, 1]}, {"type": "LineString", "coordinates": [[0,0],[1,1]]}]}},
                {"type": "Feature", "properties": {"only": "attrs"}, "geometry": null}
            ]}"#,
        )
        .unwrap();
        assert_eq!(fs.len(), 4);
        assert_eq!(fs[0].id, 42);
        assert_eq!(
            fs[0].props,
            vec![
                ("name".into(), "札幌".into()),
                ("pop".into(), "1970000".into())
            ]
        );
        assert_eq!(fs[0].geoms.points.len(), 1);
        assert_eq!(fs[1].id, 2);
        assert_eq!(fs[1].geoms.polygons.len(), 2);
        assert_eq!(fs[1].geoms.polygons[0].len(), 2);
        assert_eq!((fs[2].geoms.points.len(), fs[2].geoms.lines.len()), (1, 1));
        assert_eq!(fs[2].props[0].1, "[1]");
        assert!(fs[3].geoms.is_empty());
    }

    #[test]
    fn crs_member_and_single_feature() {
        let fs = read_str(
            "b.geojson",
            r#"{"type": "Feature", "crs": {"type": "name", "properties": {"name": "urn:ogc:def:crs:EPSG::3857"}},
                "properties": {"a": 1}, "geometry": {"type": "Point", "coordinates": [0, 0]}}"#,
        )
        .unwrap();
        assert_eq!(fs.len(), 1);
        assert_eq!(fs[0].geoms.points[0], [0.5, 0.5]);
        let e = read_str(
            "c.geojson",
            r#"{"type": "FeatureCollection", "crs": {"type": "name", "properties": {"name": "EPSG:4267"}}, "features": []}"#,
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("4267"), "{e:#}");
    }

    #[test]
    fn sequence() {
        let fs = read_str(
            "c.geojsonl",
            "{\"type\":\"Feature\",\"properties\":{\"a\":\"x\"},\"geometry\":{\"type\":\"Point\",\"coordinates\":[1,2]}}\n\n\u{1e}{\"type\":\"Point\",\"coordinates\":[3,4]}\n",
        )
        .unwrap();
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[1].id, 2);
    }

    /// Reading a FeatureCollection in small batches keeps the same order, numbers and IDs.
    #[test]
    fn feature_collection_in_small_batches() {
        let mut text = String::from(r#"{"type": "FeatureCollection", "name": "x", "features": ["#);
        for i in 0..300 {
            if i > 0 {
                text.push(',');
            }
            let id = if i % 4 == 0 {
                format!(r#""id": {},"#, 5000 + i)
            } else {
                String::new()
            };
            text.push_str(&format!(
                r#"{{"type": "Feature", {id} "properties": {{"i": {i}, "s": "{i}"}}, "geometry": {{"type": "Point", "coordinates": [141, 43.{i}]}}}}"#
            ));
        }
        text.push_str("]}");
        let whole = read_str("a.geojson", &text).unwrap();
        assert_eq!(whole.len(), 300);
        for bytes in [1, 500, 10_000] {
            TEST_BATCH_BYTES.with(|b| b.set(Some(bytes)));
            let got = read_str("a.geojson", &text);
            TEST_BATCH_BYTES.with(|b| b.set(None));
            assert_eq!(got.unwrap(), whole, "batch {bytes}");
        }
        for (i, f) in whole.iter().enumerate() {
            let want = if i % 4 == 0 {
                5000 + i as i64
            } else {
                i as i64 + 1
            };
            assert_eq!(f.id, want);
            assert_eq!(f.props[0], ("i".to_string(), i.to_string()));
            assert_eq!(f.text, [false, true]);
        }
        // Parse errors include the feature number.
        let bad = text.replacen(r#""i": 42,"#, r#""i": 42, "g": nul,"#, 1);
        TEST_BATCH_BYTES.with(|b| b.set(Some(500)));
        let e = format!("{:#}", read_str("a.geojson", &bad).unwrap_err());
        TEST_BATCH_BYTES.with(|b| b.set(None));
        assert!(e.contains("line 1"), "{e}");
        // A feature with unreadable geometry is passed with attributes only (other features are
        // unaffected).
        let bad = text.replacen(r#"[141, 43.42]}"#, r#"[141, 43.42], "type": "Bogus"}"#, 1);
        TEST_BATCH_BYTES.with(|b| b.set(Some(500)));
        let got = read_str("a.geojson", &bad).unwrap();
        TEST_BATCH_BYTES.with(|b| b.set(None));
        assert_eq!(got.len(), whole.len());
        for (i, (g, w)) in got.iter().zip(&whole).enumerate() {
            assert_eq!(g.props, w.props);
            assert_eq!(g.geoms.is_empty(), i == 42, "feature #{}", i + 1);
        }
    }

    /// Reading in small chunks keeps the same line order, line numbers and feature IDs.
    #[test]
    fn sequence_in_small_blocks() {
        let mut text = String::new();
        for i in 0..500 {
            match i % 50 {
                7 => text.push_str("\n   \n"),
                13 => text.push('\u{1e}'),
                _ => {}
            }
            let id = if i % 3 == 0 {
                format!("\"id\": {},", 10000 + i)
            } else {
                String::new()
            };
            text.push_str(&format!(
                "{{\"type\": \"Feature\", {id} \"properties\": {{\"i\": {i}, \"b\": \"x\", \"a\": 1}}, \
                 \"geometry\": {{\"type\": \"Point\", \"coordinates\": [141.{i}, 43]}}}}\r\n"
            ));
        }
        let read_with = |block: usize, text: &str| -> Result<Vec<ExternalFeature>> {
            let mut out = Vec::new();
            let mut f = |f: ExternalFeature| {
                out.push(f);
                Ok(())
            };
            let mut ctx = Ctx {
                crs: Crs::Wgs84,
                crs_fixed: false,
                row: 0,
                f: &mut f,
                mapped: None,
                released: 0,
                batch_bytes: 0,
                records: &Records::default(),
                layer: None,
            };
            read_sequence_in(std::io::Cursor::new(text.as_bytes()), &mut ctx, block)?;
            Ok(out)
        };
        let whole = read_with(1 << 20, &text).unwrap();
        assert_eq!(whole.len(), 500);
        for block in [1, 37, 1000] {
            assert_eq!(read_with(block, &text).unwrap(), whole, "block {block}");
        }
        for (i, f) in whole.iter().enumerate() {
            let want = if i % 3 == 0 {
                10000 + i as i64
            } else {
                i as i64 + 1
            };
            assert_eq!(f.id, want);
            assert_eq!(f.props[2], ("i".to_string(), i.to_string()));
            // Attributes are sorted by key, with the string flags sorted along.
            assert_eq!(f.props[0].0, "a");
            assert_eq!(f.text, [false, true, false]);
        }
        // Line numbers count blank lines too (2 lines before i = 7).
        let bad = text.replacen("\"i\": 20,", "\"i\": ,", 1);
        for block in [37, 1 << 20] {
            let e = format!("{:#}", read_with(block, &bad).unwrap_err());
            assert!(e.contains("line 23:"), "{e}");
        }
    }

    #[test]
    fn sniffs_sequences() {
        let line = "{\"type\":\"Feature\",\"properties\":{},\"geometry\":{\"type\":\"Point\",\"coordinates\":[1,2]}}";
        let fs = read_str("e.geojson", &format!("{line}\n{line}\n")).unwrap();
        assert_eq!(fs.len(), 2);
        assert!(looks_like_sequence(format!("\n\u{1e}{line}").as_bytes()));
        // A single Feature, a pretty-printed FeatureCollection and a one-line FeatureCollection are
        // not sequences.
        assert!(!looks_like_sequence(format!("{line}\n").as_bytes()));
        assert!(!looks_like_sequence(
            b"{\n  \"type\": \"FeatureCollection\",\n  \"features\": []\n}\n"
        ));
        assert!(!looks_like_sequence(
            b"{\"type\":\"FeatureCollection\",\"features\":[]}\n\n"
        ));
        let fs = read_str(
            "f.json",
            &format!("{{\"type\":\"FeatureCollection\",\"features\":[{line},{line}]}}\n"),
        )
        .unwrap();
        assert_eq!(fs.len(), 2);
    }

    #[test]
    fn errors_have_context() {
        let e = read_str("d.geojson", r#"{"type":"FeatureCollection","features":[{"type":"Feature","geometry":null},{"geometry":{"type":"Point","coordinates":[1,2]}}]}"#)
            .unwrap_err();
        assert!(format!("{e:#}").contains("feature #2"), "{e:#}");
        // JSON syntax errors report line and column.
        let e = read_str("d.geojson", r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{"a":tru}}]}"#)
            .unwrap_err();
        assert!(format!("{e:#}").contains("line 1 column"), "{e:#}");
    }

    /// Features with unreadable geometry (no coordinates, non-numeric positions, unknown type, ...)
    /// do not stop the whole read.
    #[test]
    fn bad_geometries_are_read_without_a_geometry() {
        let good = r#"{"type":"Feature","geometry":{"type":"Point","coordinates":[141,43]},"properties":{"n":0}}"#;
        let bads = [
            r#"{"type":"Point","coordinates":["a"]}"#,
            r#"{"type":"Point","coordinates":[]}"#,
            r#"{"type":"LineString","coordinates":[[1,2],[null,3]]}"#,
            r#"{"type":"Polygon"}"#,
            r#"{"coordinates":[1,2]}"#,
            r#"{"type":"Bogus","coordinates":[1,2]}"#,
            r#"{"type":"GeometryCollection","geometries":[{"type":"Point","coordinates":[1,2]},{"type":"Point","coordinates":[true]}]}"#,
        ];
        let features: Vec<String> = bads
            .iter()
            .enumerate()
            .map(|(i, g)| {
                format!(
                    r#"{{"type":"Feature","geometry":{g},"properties":{{"n":{}}}}}"#,
                    i + 1
                )
            })
            .collect();
        for text in [
            format!(
                r#"{{"type":"FeatureCollection","features":[{good},{}]}}"#,
                features.join(",")
            ),
            format!("{good}\n{}\n", features.join("\n")),
        ] {
            let got = read_str("b.geojson", &text).unwrap();
            assert_eq!(got.len(), bads.len() + 1);
            assert!(!got[0].geoms.is_empty());
            for (i, f) in got.iter().enumerate().skip(1) {
                assert!(f.geoms.is_empty(), "{}", bads[i - 1]);
                assert_eq!(f.props[0].1, i.to_string());
            }
        }
    }
}
