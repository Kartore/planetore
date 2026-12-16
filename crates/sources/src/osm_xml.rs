//! Reads OSM XML (`.osm`, e.g. JOSM or Overpass API output, optionally gzipped). It is rewritten to
//! a temporary PBF and handed to the OSM PBF source as is: XML is meant for checking small areas,
//! and this keeps a single reading path.
//!
//! - Elements with `action="delete"` (deleted in JOSM) or `visible="false"` are skipped
//! - Negative IDs (new in JOSM) are renumbered per type after the largest positive ID
//! - `<bounds>` becomes the header bbox and Overpass `<meta osm_base>` the replication timestamp

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use quick_xml::events::Event;

/// Whether the file starts with XML (after decompression if gzipped).
pub fn is_xml(path: &Path) -> Result<bool> {
    let mut head = Vec::new();
    open(path)?.take(64).read_to_end(&mut head)?;
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&head);
    Ok(head.trim_ascii_start().starts_with(b"<"))
}

fn open(path: &Path) -> Result<Box<dyn BufRead>> {
    let mut file = std::io::BufReader::new(
        std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?,
    );
    Ok(if file.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        Box::new(std::io::BufReader::new(
            flate2::bufread::MultiGzDecoder::new(file),
        ))
    } else {
        Box::new(file)
    })
}

type Tags = Vec<(String, String)>;
/// Relation members (type 0 node / 1 way / 2 relation, ID, role).
type Members = Vec<(u8, i64, String)>;

#[derive(Default)]
struct Osm {
    nodes: Vec<(i64, i64, i64, Tags)>,
    ways: Vec<(i64, Vec<i64>, Tags)>,
    relations: Vec<(i64, Members, Tags)>,
    /// [minlon, minlat, maxlon, maxlat] in 1e-7 degrees.
    bounds: Option<[i64; 4]>,
    timestamp: Option<i64>,
}

enum Current {
    None,
    Node(i64, i64, i64, Tags),
    Way(i64, Vec<i64>, Tags),
    Relation(i64, Members, Tags),
    Skip,
}

impl Current {
    fn tags(&mut self) -> Option<&mut Tags> {
        match self {
            Current::Node(.., t) | Current::Way(.., t) | Current::Relation(.., t) => Some(t),
            _ => None,
        }
    }
}

fn decimicro(v: &str) -> Result<i64> {
    let d: f64 = v
        .trim()
        .parse()
        .with_context(|| format!("bad coordinate '{v}'"))?;
    Ok((d * 1e7).round() as i64)
}

fn parse(path: &Path) -> Result<Osm> {
    let mut reader = quick_xml::Reader::from_reader(open(path)?);
    let mut osm = Osm::default();
    let mut cur = Current::None;
    let mut buf = Vec::new();
    loop {
        let at = reader.buffer_position();
        let event = reader
            .read_event_into(&mut buf)
            .with_context(|| format!("{}: XML error at byte {at}", path.display()))?;
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let mut attrs: HashMap<String, String> = HashMap::new();
                for a in e.attributes() {
                    let a =
                        a.with_context(|| format!("{}: XML error at byte {at}", path.display()))?;
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .with_context(|| format!("{}: XML error at byte {at}", path.display()))?;
                    attrs.insert(a.key.as_ref().to_string(), v.into_owned());
                }
                let get = |k: &str| attrs.get(k).map(String::as_str);
                let id = || -> Result<i64> {
                    get("id")
                        .or(get("ref"))
                        .context("no id")?
                        .trim()
                        .parse()
                        .context("bad id")
                };
                let skipped = get("action") == Some("delete") || get("visible") == Some("false");
                let name = e.name().as_ref().to_string();
                let ctx = || format!("{}: <{name}> at byte {at}", path.display());
                match name.as_str() {
                    "node" | "way" | "relation" if skipped => cur = Current::Skip,
                    "node" => {
                        let (Some(lat), Some(lon)) = (get("lat"), get("lon")) else {
                            bail!("{}: no lat / lon", ctx());
                        };
                        cur = Current::Node(
                            id().with_context(ctx)?,
                            decimicro(lat).with_context(ctx)?,
                            decimicro(lon).with_context(ctx)?,
                            Vec::new(),
                        );
                    }
                    "way" => cur = Current::Way(id().with_context(ctx)?, Vec::new(), Vec::new()),
                    "relation" => {
                        cur = Current::Relation(id().with_context(ctx)?, Vec::new(), Vec::new())
                    }
                    "tag" => {
                        if let (Some(t), Some(k), Some(v)) = (cur.tags(), get("k"), get("v")) {
                            t.push((k.to_string(), v.to_string()));
                        }
                    }
                    "nd" => {
                        if let Current::Way(_, refs, _) = &mut cur {
                            refs.push(id().with_context(ctx)?);
                        }
                    }
                    "member" => {
                        if let Current::Relation(_, members, _) = &mut cur {
                            let kind = match get("type") {
                                Some("node") => 0,
                                Some("way") => 1,
                                Some("relation") => 2,
                                t => bail!("{}: unknown member type {t:?}", ctx()),
                            };
                            let role = get("role").unwrap_or("").to_string();
                            members.push((kind, id().with_context(ctx)?, role));
                        }
                    }
                    "bounds" => {
                        let b =
                            ["minlon", "minlat", "maxlon", "maxlat"].map(|k| get(k).map(decimicro));
                        if let [Some(a), Some(b), Some(c), Some(d)] = b {
                            osm.bounds = Some([a?, b?, c?, d?]);
                        }
                    }
                    "meta" => osm.timestamp = get("osm_base").and_then(parse_timestamp),
                    _ => {}
                }
                if empty {
                    finish(&mut osm, &mut cur, &name);
                }
            }
            Event::End(ref e) => {
                let name = e.name().as_ref().to_string();
                finish(&mut osm, &mut cur, &name);
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(osm)
}

/// End of an element (no-op for the end of child elements such as `<tag>`).
fn finish(osm: &mut Osm, cur: &mut Current, name: &str) {
    if !matches!(name, "node" | "way" | "relation") {
        return;
    }
    match std::mem::replace(cur, Current::None) {
        Current::Node(id, lat, lon, tags) => osm.nodes.push((id, lat, lon, tags)),
        Current::Way(id, refs, tags) => osm.ways.push((id, refs, tags)),
        Current::Relation(id, members, tags) => osm.relations.push((id, members, tags)),
        Current::None | Current::Skip => {}
    }
}

/// `2024-05-01T12:00:00Z` to UNIX time (seconds).
fn parse_timestamp(s: &str) -> Option<i64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let d: Vec<i64> = date
        .split('-')
        .map(|v| v.parse().ok())
        .collect::<Option<_>>()?;
    let t: Vec<i64> = time
        .split(':')
        .map(|v| v.parse().ok())
        .collect::<Option<_>>()?;
    let ([y, m, day], [hh, mm, ss]) = (d.as_slice(), t.as_slice()) else {
        return None;
    };
    // Days since 1970-01-01 from a civil date (Howard Hinnant's days_from_civil).
    let y = if *m <= 2 { y - 1 } else { *y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if *m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss)
}

/// Builds a table that renumbers negative IDs after the largest positive ID.
fn renumber(ids: impl Iterator<Item = i64>) -> Renumber {
    let max = ids.filter(|&i| i > 0).max().unwrap_or(0);
    Box::new(move |id| if id < 0 { max - id } else { id })
}

type Renumber = Box<dyn Fn(i64) -> i64>;

/// Rewrites OSM XML as PBF.
pub fn to_pbf(xml: &Path, out: &Path) -> Result<()> {
    let mut osm = parse(xml)?;
    // References are renumbered with the same tables (negative IDs only mean something inside the
    // XML).
    let node_id = renumber(osm.nodes.iter().map(|n| n.0));
    let way_id = renumber(osm.ways.iter().map(|w| w.0));
    let rel_id = renumber(osm.relations.iter().map(|r| r.0));
    for n in &mut osm.nodes {
        n.0 = node_id(n.0);
    }
    for w in &mut osm.ways {
        w.0 = way_id(w.0);
        for r in &mut w.1 {
            *r = node_id(*r);
        }
    }
    for r in &mut osm.relations {
        r.0 = rel_id(r.0);
        for m in &mut r.1 {
            m.1 = match m.0 {
                0 => node_id(m.1),
                1 => way_id(m.1),
                _ => rel_id(m.1),
            };
        }
    }
    // Sorted by ID per type (the later element wins for duplicate IDs).
    osm.nodes.reverse();
    osm.nodes.sort_by_key(|n| n.0);
    osm.nodes.dedup_by_key(|n| n.0);
    osm.ways.reverse();
    osm.ways.sort_by_key(|w| w.0);
    osm.ways.dedup_by_key(|w| w.0);
    osm.relations.reverse();
    osm.relations.sort_by_key(|r| r.0);
    osm.relations.dedup_by_key(|r| r.0);

    let mut w = std::io::BufWriter::new(
        std::fs::File::create(out).with_context(|| format!("create {}", out.display()))?,
    );
    let mut header = Vec::new();
    if let Some([minlon, minlat, maxlon, maxlat]) = osm.bounds {
        let mut b = Vec::new();
        // 1e-9 degrees
        for (field, v) in [(1, minlon), (2, maxlon), (3, maxlat), (4, minlat)] {
            field_varint(&mut b, field, zigzag(v * 100));
        }
        field_bytes(&mut header, 1, &b);
    }
    field_bytes(&mut header, 4, b"OsmSchema-V0.6");
    field_bytes(&mut header, 4, b"DenseNodes");
    field_bytes(&mut header, 5, b"Sort.Type_then_ID");
    field_bytes(&mut header, 16, b"planetore");
    if let Some(t) = osm.timestamp {
        field_varint(&mut header, 32, t as u64);
    }
    blob(&mut w, "OSMHeader", &header)?;

    const PER_BLOCK: usize = 8000;
    for chunk in osm.nodes.chunks(PER_BLOCK) {
        let mut st = Strings::default();
        let (mut ids, mut lats, mut lons, mut kv) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut prev = (0, 0, 0);
        for (id, lat, lon, tags) in chunk {
            ids.push(zigzag(id - prev.0));
            lats.push(zigzag(lat - prev.1));
            lons.push(zigzag(lon - prev.2));
            prev = (*id, *lat, *lon);
            for (k, v) in tags {
                kv.push(st.get(k));
                kv.push(st.get(v));
            }
            kv.push(0);
        }
        let mut dense = Vec::new();
        field_bytes(&mut dense, 1, &packed(&ids));
        field_bytes(&mut dense, 8, &packed(&lats));
        field_bytes(&mut dense, 9, &packed(&lons));
        field_bytes(&mut dense, 10, &packed(&kv));
        let mut group = Vec::new();
        field_bytes(&mut group, 2, &dense);
        blob(&mut w, "OSMData", &st.block(&group))?;
    }
    for chunk in osm.ways.chunks(PER_BLOCK) {
        let mut st = Strings::default();
        let mut group = Vec::new();
        for (id, refs, tags) in chunk {
            let mut way = Vec::new();
            field_varint(&mut way, 1, *id as u64);
            push_tags(&mut way, &mut st, tags);
            let mut prev = 0;
            let refs: Vec<u64> = refs
                .iter()
                .map(|&r| {
                    let d = zigzag(r - prev);
                    prev = r;
                    d
                })
                .collect();
            field_bytes(&mut way, 8, &packed(&refs));
            field_bytes(&mut group, 3, &way);
        }
        blob(&mut w, "OSMData", &st.block(&group))?;
    }
    for chunk in osm.relations.chunks(PER_BLOCK) {
        let mut st = Strings::default();
        let mut group = Vec::new();
        for (id, members, tags) in chunk {
            let mut rel = Vec::new();
            field_varint(&mut rel, 1, *id as u64);
            push_tags(&mut rel, &mut st, tags);
            let roles: Vec<u64> = members.iter().map(|m| st.get(&m.2)).collect();
            let mut prev = 0;
            let ids: Vec<u64> = members
                .iter()
                .map(|m| {
                    let d = zigzag(m.1 - prev);
                    prev = m.1;
                    d
                })
                .collect();
            let types: Vec<u64> = members.iter().map(|m| m.0 as u64).collect();
            field_bytes(&mut rel, 8, &packed(&roles));
            field_bytes(&mut rel, 9, &packed(&ids));
            field_bytes(&mut rel, 10, &packed(&types));
            field_bytes(&mut group, 4, &rel);
        }
        blob(&mut w, "OSMData", &st.block(&group))?;
    }
    w.flush()?;
    log::info!(
        "{}: read {} nodes, {} ways, {} relations from OSM XML",
        xml.display(),
        osm.nodes.len(),
        osm.ways.len(),
        osm.relations.len()
    );
    Ok(())
}

/// String table of a block (index 0 is the empty string).
#[derive(Default)]
struct Strings {
    index: HashMap<String, u64>,
    list: Vec<String>,
}

impl Strings {
    fn get(&mut self, s: &str) -> u64 {
        if self.list.is_empty() {
            self.list.push(String::new());
            self.index.insert(String::new(), 0);
        }
        if let Some(&i) = self.index.get(s) {
            return i;
        }
        let i = self.list.len() as u64;
        self.index.insert(s.to_string(), i);
        self.list.push(s.to_string());
        i
    }

    fn block(mut self, group: &[u8]) -> Vec<u8> {
        self.get("");
        let mut st = Vec::new();
        for s in &self.list {
            field_bytes(&mut st, 1, s.as_bytes());
        }
        let mut b = Vec::new();
        field_bytes(&mut b, 1, &st);
        field_bytes(&mut b, 2, group);
        b
    }
}

fn push_tags(out: &mut Vec<u8>, st: &mut Strings, tags: &Tags) {
    let keys: Vec<u64> = tags.iter().map(|(k, _)| st.get(k)).collect();
    let vals: Vec<u64> = tags.iter().map(|(_, v)| st.get(v)).collect();
    field_bytes(out, 2, &packed(&keys));
    field_bytes(out, 3, &packed(&vals));
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn field_varint(out: &mut Vec<u8>, field: u64, v: u64) {
    varint(out, field << 3);
    varint(out, v);
}

fn field_bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    varint(out, (field << 3) | 2);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

fn packed(vs: &[u64]) -> Vec<u8> {
    let mut b = Vec::new();
    for &v in vs {
        varint(&mut b, v);
    }
    b
}

/// Uncompressed (raw) blob; it is a temp file, so skip the compression cost.
fn blob(out: &mut impl Write, kind: &str, data: &[u8]) -> Result<()> {
    let mut blob = Vec::new();
    field_bytes(&mut blob, 1, data);
    field_varint(&mut blob, 2, data.len() as u64);
    let mut header = Vec::new();
    field_bytes(&mut header, 1, kind.as_bytes());
    field_varint(&mut header, 3, blob.len() as u64);
    out.write_all(&(header.len() as u32).to_be_bytes())?;
    out.write_all(&header)?;
    out.write_all(&blob)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2024-05-01T12:34:56Z"), Some(1714566896));
        assert_eq!(parse_timestamp("2024-05-01"), None);
    }

    #[test]
    fn negative_ids_follow_positive_ones() {
        let f = renumber([5, -1, 3, -2].into_iter());
        assert_eq!((f(5), f(-1), f(-2), f(3)), (5, 6, 7, 3));
    }
}
