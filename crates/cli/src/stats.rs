//! Per-layer, per-zoom statistics of a PMTiles archive (`inspect --layers`) and comparison of two
//! archives (`compare`).
//!
//! Lengths and areas are in pixels (256 per tile) and include the tile buffer. Each distinct
//! tile content (deduplicated) is decoded once and weighted by the number of tiles using it.

use std::collections::BTreeMap;
use std::fmt::Write;

use anyhow::{Context, Result};
use planetore_core::mvt::{DecodedLayer, decode_tile, layer_sizes};
use planetore_core::pmtiles::PmtilesReader;
use planetore_core::{TileCoord, TileGeometry};
use rayon::prelude::*;

/// Statistics of one layer at one zoom
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayerStats {
    /// Number of tiles containing this layer
    pub tiles: u64,
    pub features: u64,
    /// Number of vertices
    pub points: u64,
    /// Line length in pixels
    pub length: f64,
    /// Polygon area in square pixels, holes subtracted
    pub area: f64,
    /// Encoded layer size in bytes, before compression
    pub bytes: u64,
}

impl LayerStats {
    /// Equality, ignoring floating-point error from summation order in length and area
    fn same(&self, o: &LayerStats) -> bool {
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs());
        self.tiles == o.tiles
            && self.features == o.features
            && self.points == o.points
            && self.bytes == o.bytes
            && close(self.length, o.length)
            && close(self.area, o.area)
    }

    fn add(&mut self, o: &LayerStats) {
        self.tiles += o.tiles;
        self.features += o.features;
        self.points += o.points;
        self.length += o.length;
        self.area += o.area;
        self.bytes += o.bytes;
    }
}

/// Statistics per layer name and zoom
pub type Stats = BTreeMap<(String, u8), LayerStats>;

fn tile_bytes(r: &PmtilesReader, data: &[u8]) -> Result<Vec<u8>> {
    planetore_core::pmtiles::tile_as_mvt(&r.header, data)
}

/// Distinct tile contents (data offset and length) matching the zoom filter, with the first tile
/// pointing to each, in data offset order
pub fn content_tiles(
    r: &PmtilesReader,
    in_zoom: impl Fn(u8) -> bool,
) -> Result<Vec<((u64, u32), TileCoord)>> {
    let mut contents: BTreeMap<(u64, u32), TileCoord> = BTreeMap::new();
    for e in r.entries()? {
        for i in 0..e.run_length as u64 {
            let t = TileCoord::from_tile_id(e.tile_id + i);
            if in_zoom(t.z) {
                contents.entry((e.offset, e.length)).or_insert(t);
                break;
            }
        }
    }
    Ok(contents.into_iter().collect())
}

/// Per-layer statistics of one tile
fn tile_stats(mvt: &[u8]) -> Result<Vec<(String, LayerStats)>> {
    let sizes = layer_sizes(mvt)?;
    let layers = decode_tile(mvt)?;
    Ok(layers
        .iter()
        .zip(sizes)
        .map(|(l, (_, bytes))| {
            let px = 256.0 / l.extent.max(1) as f64;
            let mut s = LayerStats {
                tiles: 1,
                features: l.features.len() as u64,
                bytes: bytes as u64,
                ..Default::default()
            };
            for f in &l.features {
                match &f.geometry {
                    TileGeometry::Point(p) => s.points += p.len() as u64,
                    TileGeometry::Line(ls) => {
                        for line in ls {
                            s.points += line.len() as u64;
                            s.length += line
                                .windows(2)
                                .map(|w| {
                                    let dx = (w[1][0] - w[0][0]) as f64;
                                    let dy = (w[1][1] - w[0][1]) as f64;
                                    (dx * dx + dy * dy).sqrt()
                                })
                                .sum::<f64>()
                                * px;
                        }
                    }
                    TileGeometry::Polygon(ps) => {
                        for ring in ps.iter().flatten() {
                            s.points += ring.len() as u64;
                            // With y pointing down, outer rings are positive and holes negative
                            // (MVT orientation)
                            s.area += planetore_core::geom::ring_area2(ring) as f64 / 2.0 * px * px;
                        }
                    }
                }
            }
            (l.name.clone(), s)
        })
        .collect())
}

/// Collects statistics over all tiles, limited to `zooms` if given
pub fn collect(r: &PmtilesReader, zooms: Option<(u8, u8)>) -> Result<Stats> {
    let in_zoom = |z: u8| zooms.is_none_or(|(lo, hi)| lo <= z && z <= hi);
    // Group tiles by data (offset, length), in offset order so floating-point sums do not
    // depend on iteration order
    let mut contents: BTreeMap<(u64, u32), Vec<TileCoord>> = BTreeMap::new();
    for e in r.entries()? {
        for i in 0..e.run_length as u64 {
            let t = TileCoord::from_tile_id(e.tile_id + i);
            if in_zoom(t.z) {
                contents.entry((e.offset, e.length)).or_default().push(t);
            }
        }
    }
    let contents: Vec<((u64, u32), Vec<TileCoord>)> = contents.into_iter().collect();
    let per_content: Vec<Result<Vec<(String, LayerStats)>>> = contents
        .par_iter()
        .map(|((offset, length), tiles)| {
            let e = planetore_core::pmtiles::Entry {
                tile_id: 0,
                offset: *offset,
                length: *length,
                run_length: 1,
            };
            let read = || tile_stats(&tile_bytes(r, r.entry_data(&e)?)?);
            read().with_context(|| format!("tile {}", tiles[0]))
        })
        .collect();
    let mut out = Stats::new();
    for ((_, tiles), layers) in contents.iter().zip(per_content) {
        let layers = layers?;
        for t in tiles {
            for (name, s) in &layers {
                out.entry((name.clone(), t.z)).or_default().add(s);
            }
        }
    }
    Ok(out)
}

/// Largest tiles (top `n` by compressed size)
pub struct LargeTile {
    pub tile: TileCoord,
    /// Number of tiles pointing to the same data
    pub copies: usize,
    pub compressed: u32,
    pub raw: usize,
    /// Bytes per layer, largest first
    pub layers: Vec<(String, usize)>,
}

pub fn largest(r: &PmtilesReader, zooms: Option<(u8, u8)>, n: usize) -> Result<Vec<LargeTile>> {
    let in_zoom = |z: u8| zooms.is_none_or(|(lo, hi)| lo <= z && z <= hi);
    let mut contents: BTreeMap<(u64, u32), (TileCoord, usize)> = BTreeMap::new();
    for e in r.entries()? {
        for i in 0..e.run_length as u64 {
            let t = TileCoord::from_tile_id(e.tile_id + i);
            if in_zoom(t.z) {
                contents.entry((e.offset, e.length)).or_insert((t, 0)).1 += 1;
            }
        }
    }
    let mut v: Vec<_> = contents.into_iter().collect();
    // Largest first, ties by tile ID
    v.sort_by_key(|((_, len), (t, _))| (std::cmp::Reverse(*len), t.tile_id()));
    v.truncate(n);
    v.into_par_iter()
        .map(|((offset, length), (tile, copies))| {
            let e = planetore_core::pmtiles::Entry {
                tile_id: 0,
                offset,
                length,
                run_length: 1,
            };
            let mvt = tile_bytes(r, r.entry_data(&e)?)?;
            let mut layers = layer_sizes(&mvt)?;
            layers.sort_by_key(|(name, b)| (std::cmp::Reverse(*b), name.clone()));
            Ok(LargeTile {
                tile,
                copies,
                compressed: length,
                raw: mvt.len(),
                layers,
            })
        })
        .collect()
}

pub fn largest_table(tiles: &[LargeTile]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{:<16} {:>9} {:>9}  layers", "tile", "bytes", "raw");
    for t in tiles {
        let name = if t.copies > 1 {
            format!("{} (x{})", t.tile, t.copies)
        } else {
            t.tile.to_string()
        };
        let layers: Vec<String> = t
            .layers
            .iter()
            .take(5)
            .map(|(n, b)| format!("{n} {}", fmt_bytes(*b as u64)))
            .collect();
        let _ = writeln!(
            s,
            "{:<16} {:>9} {:>9}  {}",
            name,
            fmt_bytes(t.compressed.into()),
            fmt_bytes(t.raw as u64),
            layers.join(", ")
        );
    }
    s
}

fn fmt_count(v: f64) -> String {
    if v >= 1e9 {
        format!("{:.2}G", v / 1e9)
    } else if v >= 1e6 {
        format!("{:.2}M", v / 1e6)
    } else if v >= 1e4 {
        format!("{:.1}k", v / 1e3)
    } else {
        format!("{v:.0}")
    }
}

/// Byte size in KiB, MiB, GiB (powers of 1024, as in the build log)
fn fmt_bytes(b: u64) -> String {
    let v = b as f64;
    if v >= (1u64 << 30) as f64 {
        format!("{:.2}GiB", v / (1u64 << 30) as f64)
    } else if v >= (1u64 << 20) as f64 {
        format!("{:.2}MiB", v / (1u64 << 20) as f64)
    } else if v >= 10240.0 {
        format!("{:.1}KiB", v / 1024.0)
    } else {
        format!("{b}")
    }
}

/// Width of the layer name column (so long names do not misalign columns)
fn name_width<'a>(names: impl Iterator<Item = &'a String>) -> usize {
    names.map(|n| n.chars().count()).max().unwrap_or(0).max(22)
}

fn layer_json(v: &LayerStats) -> serde_json::Value {
    serde_json::json!({
        "tiles": v.tiles,
        "features": v.features,
        "points": v.points,
        "length_px": v.length,
        "area_px2": v.area,
        "bytes": v.bytes,
    })
}

/// `inspect --layers --json`
pub fn table_json(stats: &Stats) -> serde_json::Value {
    stats
        .iter()
        .map(|((name, z), v)| {
            let mut o = layer_json(v);
            o["layer"] = name.as_str().into();
            o["zoom"] = (*z).into();
            o
        })
        .collect()
}

/// `compare --json`: both values per layer and zoom (only differing rows unless `all`)
pub fn compare_json(a: &Stats, b: &Stats, all: bool) -> serde_json::Value {
    let keys: std::collections::BTreeSet<&(String, u8)> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .filter_map(|k| {
            let (x, y) = (
                a.get(k).copied().unwrap_or_default(),
                b.get(k).copied().unwrap_or_default(),
            );
            (all || !x.same(&y)).then(|| {
                serde_json::json!({
                    "layer": k.0,
                    "zoom": k.1,
                    "a": layer_json(&x),
                    "b": layer_json(&y),
                })
            })
        })
        .collect()
}

/// `inspect --largest N --json`
pub fn largest_json(tiles: &[LargeTile]) -> serde_json::Value {
    tiles
        .iter()
        .map(|t| {
            serde_json::json!({
                "tile": t.tile.to_string(),
                "copies": t.copies,
                "compressed_bytes": t.compressed,
                "bytes": t.raw,
                "layers": t.layers.iter().map(|(n, b)| serde_json::json!({"layer": n, "bytes": b})).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Turns an [`AttrStats::values`] key (strings quoted with Rust's `{:?}`) back into a JSON value
fn value_json(key: &str) -> serde_json::Value {
    if let Some(inner) = key.strip_prefix('"').and_then(|k| k.strip_suffix('"')) {
        // Inverse of escape_debug (\n \t \r \0 \\ \" \' \u{..})
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('0') => out.push('\0'),
                Some('u') => {
                    let hex: String = chars
                        .by_ref()
                        .skip_while(|c| *c == '{')
                        .take_while(|c| *c != '}')
                        .collect();
                    if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        out.push(c);
                    }
                }
                Some(c) => out.push(c),
                None => {}
            }
        }
        return out.into();
    }
    match key {
        "true" => true.into(),
        "false" => false.into(),
        _ => key
            .parse::<i64>()
            .map(Into::into)
            .or_else(|_| key.parse::<f64>().map(Into::into))
            .unwrap_or_else(|_| key.into()),
    }
}

/// `inspect --attributes --json`: feature count per layer, and per attribute the types, count,
/// distinct values, range and most common values (`top`)
pub fn attributes_json(a: &Attributes, zooms: (u8, u8), top: usize) -> serde_json::Value {
    let layers: Vec<serde_json::Value> =
        a.0.iter()
            .map(|(layer, n)| {
                let attrs: Vec<serde_json::Value> = a
                .1
                .range((layer.clone(), String::new())..)
                .take_while(|((l, _), _)| l == layer)
                .map(|((_, key), st)| {
                    let mut values: Vec<(&String, &u64)> = st.values.iter().collect();
                    values.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
                    serde_json::json!({
                        "key": key,
                        "types": st.types.iter().collect::<Vec<_>>(),
                        "features": st.features,
                        "distinct": st.values.len(),
                        "more_values": st.more_values,
                        "range": st.range.map(|(lo, hi)| [lo, hi]),
                        "top": values
                            .iter()
                            .take(top)
                            .map(|(v, n)| serde_json::json!({"value": value_json(v), "count": n}))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
                serde_json::json!({"layer": layer, "features": n, "attributes": attrs})
            })
            .collect();
    serde_json::json!({"zooms": [zooms.0, zooms.1], "layers": layers})
}

/// Table for `inspect --layers`
pub fn table(stats: &Stats) -> String {
    let mut s = String::new();
    let w = name_width(stats.keys().map(|k| &k.0));
    let _ = writeln!(
        s,
        "{:<w$} {:>3} {:>9} {:>9} {:>9} {:>10} {:>10} {:>10}",
        "layer", "z", "tiles", "features", "points", "length px", "area px2", "bytes"
    );
    for ((name, z), v) in stats {
        let _ = writeln!(
            s,
            "{:<w$} {:>3} {:>9} {:>9} {:>9} {:>10} {:>10} {:>10}",
            name,
            z,
            fmt_count(v.tiles as f64),
            fmt_count(v.features as f64),
            fmt_count(v.points as f64),
            fmt_count(v.length),
            fmt_count(v.area),
            fmt_bytes(v.bytes)
        );
    }
    s
}

fn pct(a: f64, b: f64) -> String {
    if a == b {
        "".to_string()
    } else if a == 0.0 {
        "new".to_string()
    } else {
        format!("{:+.1}%", (b - a) / a * 100.0)
    }
}

/// Table for `compare`: feature count, length, area and bytes of a (left) and b (right), and
/// their difference
pub fn compare_table(a: &Stats, b: &Stats, all: bool) -> String {
    let mut s = String::new();
    let keys: std::collections::BTreeSet<&(String, u8)> = a.keys().chain(b.keys()).collect();
    let w = name_width(keys.iter().map(|k| &k.0));
    let _ = writeln!(
        s,
        "{:<w$} {:>3} | {:>9} {:>9} {:>7} | {:>10} {:>10} {:>7} | {:>10} {:>10} {:>7} | {:>7}",
        "layer", "z", "features", "", "", "length px", "", "", "area px2", "", "", "bytes"
    );
    for k in keys {
        let (x, y) = (
            a.get(k).copied().unwrap_or_default(),
            b.get(k).copied().unwrap_or_default(),
        );
        if !all && x.same(&y) {
            continue;
        }
        let _ = writeln!(
            s,
            "{:<w$} {:>3} | {:>9} {:>9} {:>7} | {:>10} {:>10} {:>7} | {:>10} {:>10} {:>7} | {:>7}",
            k.0,
            k.1,
            fmt_count(x.features as f64),
            fmt_count(y.features as f64),
            pct(x.features as f64, y.features as f64),
            fmt_count(x.length),
            fmt_count(y.length),
            pct(x.length, y.length),
            fmt_count(x.area),
            fmt_count(y.area),
            pct(x.area, y.area),
            pct(x.bytes as f64, y.bytes as f64)
        );
    }
    s
}

/// Normalizes for comparison: layers sorted by name, feature attributes by key (feature order
/// kept)
fn normalize(mut layers: Vec<DecodedLayer>) -> Vec<DecodedLayer> {
    layers.sort_by(|a, b| a.name.cmp(&b.name));
    for l in &mut layers {
        for f in &mut l.features {
            f.attrs.sort_by(|x, y| x.0.cmp(&y.0));
        }
    }
    layers
}

/// Tiles whose content differs (compared after decoding), including tiles on only one side
#[derive(Debug, Default)]
pub struct TileDiff {
    pub only_a: u64,
    pub only_b: u64,
    pub differ: Vec<TileCoord>,
    pub same: u64,
}

pub fn diff_tiles(
    a: &PmtilesReader,
    b: &PmtilesReader,
    zooms: Option<(u8, u8)>,
) -> Result<TileDiff> {
    let in_zoom = |z: u8| zooms.is_none_or(|(lo, hi)| lo <= z && z <= hi);
    let ta: BTreeMap<TileCoord, &[u8]> = a
        .tiles()?
        .into_iter()
        .filter(|(t, _)| in_zoom(t.z))
        .collect();
    let tb: BTreeMap<TileCoord, &[u8]> = b
        .tiles()?
        .into_iter()
        .filter(|(t, _)| in_zoom(t.z))
        .collect();
    let mut d = TileDiff {
        only_a: ta.keys().filter(|t| !tb.contains_key(t)).count() as u64,
        only_b: tb.keys().filter(|t| !ta.contains_key(t)).count() as u64,
        ..Default::default()
    };
    let both: Vec<(TileCoord, &[u8], &[u8])> = ta
        .iter()
        .filter_map(|(t, x)| tb.get(t).map(|y| (*t, *x, *y)))
        .collect();
    let results: Vec<Result<Option<TileCoord>>> = both
        .par_iter()
        .map(|(t, x, y)| {
            let differ = || -> Result<bool> {
                let (x, y) = (tile_bytes(a, x)?, tile_bytes(b, y)?);
                if x == y {
                    return Ok(false);
                }
                Ok(normalize(decode_tile(&x)?) != normalize(decode_tile(&y)?))
            };
            Ok(differ().with_context(|| format!("tile {t}"))?.then_some(*t))
        })
        .collect();
    for r in results {
        match r? {
            Some(t) => d.differ.push(t),
            None => d.same += 1,
        }
    }
    d.differ.sort();
    Ok(d)
}

/// Value statistics of one attribute (`inspect --attributes`)
#[derive(Debug, Clone, Default)]
pub struct AttrStats {
    /// Number of features with this attribute
    pub features: u64,
    /// Value types (String / Number / Boolean)
    pub types: std::collections::BTreeSet<&'static str>,
    /// Count per value (up to [`MAX_VALUES`] distinct values)
    pub values: std::collections::HashMap<String, u64>,
    /// Too many distinct values to count them all
    pub more_values: bool,
    /// Minimum and maximum of numeric values
    pub range: Option<(f64, f64)>,
}

/// Cap on distinct values counted
const MAX_VALUES: usize = 10_000;

impl AttrStats {
    fn add_value(&mut self, v: &planetore_core::Value) {
        use planetore_core::Value;
        self.features += 1;
        let (ty, key, num) = match v {
            // Quote strings to tell them apart from numeric values
            Value::String(s) => ("String", format!("{s:?}"), None),
            Value::Int(i) => ("Number", i.to_string(), Some(*i as f64)),
            Value::Double(d) => ("Number", d.to_string(), Some(*d)),
            Value::Bool(b) => ("Boolean", b.to_string(), None),
        };
        self.types.insert(ty);
        if let Some(n) = num {
            self.range = Some(match self.range {
                Some((lo, hi)) => (lo.min(n), hi.max(n)),
                None => (n, n),
            });
        }
        self.add_count(key, 1);
    }

    fn add_count(&mut self, key: String, n: u64) {
        let len = self.values.len();
        match self.values.get_mut(&key) {
            Some(c) => *c += n,
            None if len < MAX_VALUES => {
                self.values.insert(key, n);
            }
            None => self.more_values = true,
        }
    }

    fn merge(&mut self, o: AttrStats) {
        self.features += o.features;
        self.types.extend(o.types);
        self.more_values |= o.more_values;
        if let Some((lo, hi)) = o.range {
            self.range = Some(match self.range {
                Some((a, b)) => (a.min(lo), b.max(hi)),
                None => (lo, hi),
            });
        }
        // HashMap order varies between runs; add the most frequent values first (ties by value)
        // so the values kept at the cap are deterministic
        let mut values: Vec<(String, u64)> = o.values.into_iter().collect();
        values.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (k, n) in values {
            self.add_count(k, n);
        }
    }
}

/// Feature count per layer, and statistics per (layer, attribute)
pub type Attributes = (BTreeMap<String, u64>, BTreeMap<(String, String), AttrStats>);

/// Collects attribute statistics over the tiles in `zooms`, each distinct content once.
///
/// Only [`MAX_VALUES`] distinct values are counted, so which ones are kept depends on merge
/// order. For deterministic output, tiles are split into fixed-size batches counted in parallel
/// and merged in batch order.
pub fn attributes(r: &PmtilesReader, zooms: (u8, u8), layers: &[String]) -> Result<Attributes> {
    const CHUNK: usize = 256;
    let contents = content_tiles(r, |z| zooms.0 <= z && z <= zooms.1)?;
    let empty = || -> Attributes { (BTreeMap::new(), BTreeMap::new()) };
    let merge = |a: &mut Attributes, b: Attributes| {
        for (k, n) in b.0 {
            *a.0.entry(k).or_default() += n;
        }
        for (k, s) in b.1 {
            a.1.entry(k).or_default().merge(s);
        }
    };
    let count = |chunk: &[((u64, u32), TileCoord)]| -> Result<Attributes> {
        let mut out = empty();
        for &((offset, length), t) in chunk {
            let e = planetore_core::pmtiles::Entry {
                tile_id: 0,
                offset,
                length,
                run_length: 1,
            };
            let read = || -> Result<_> { Ok(decode_tile(&tile_bytes(r, r.entry_data(&e)?)?)?) };
            for l in read().with_context(|| format!("tile {t}"))? {
                if !layers.is_empty() && !layers.contains(&l.name) {
                    continue;
                }
                *out.0.entry(l.name.clone()).or_default() += l.features.len() as u64;
                for f in &l.features {
                    for (k, v) in &f.attrs {
                        out.1
                            .entry((l.name.clone(), k.clone()))
                            .or_default()
                            .add_value(v);
                    }
                }
            }
        }
        Ok(out)
    };
    let chunks: Vec<&[((u64, u32), TileCoord)]> = contents.chunks(CHUNK).collect();
    // Batches counted at once (so not every batch's statistics are held at the same time)
    let wave = rayon::current_num_threads().max(1) * 4;
    let mut all = empty();
    for w in chunks.chunks(wave) {
        let parts: Vec<Attributes> = w.par_iter().map(|c| count(c)).collect::<Result<_>>()?;
        for p in parts {
            merge(&mut all, p);
        }
    }
    Ok(all)
}

/// Table for [`attributes`] (up to `top` values, most frequent first)
pub fn attributes_table(a: &Attributes, zooms: (u8, u8), top: usize) -> String {
    let mut s = String::new();
    let z = if zooms.0 == zooms.1 {
        format!("z{}", zooms.0)
    } else {
        format!("z{}..{}", zooms.0, zooms.1)
    };
    for (layer, n) in &a.0 {
        let _ = writeln!(s, "{layer} ({z}, {n} features)");
        let attrs: Vec<_> =
            a.1.range((layer.clone(), String::new())..)
                .take_while(|((l, _), _)| l == layer)
                .collect();
        let width = attrs
            .iter()
            .map(|((_, k), _)| k.chars().count())
            .max()
            .unwrap_or(0);
        for ((_, key), st) in attrs {
            let types: Vec<&str> = st.types.iter().copied().collect();
            let distinct = if st.more_values {
                format!(">{MAX_VALUES}")
            } else {
                st.values.len().to_string()
            };
            let pad = width - key.chars().count();
            let _ = write!(
                s,
                "  {key}{:pad$}  {:<14} {:>9} features  {distinct:>6} values",
                "",
                types.join("|"),
                st.features
            );
            if let Some((lo, hi)) = st.range {
                let _ = write!(s, "  range {lo}..{hi}");
            }
            let mut values: Vec<(&String, &u64)> = st.values.iter().collect();
            values.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
            let shown: Vec<String> = values
                .iter()
                .take(top)
                .map(|(v, n)| {
                    let v: String = if v.chars().count() > 32 {
                        format!("{}…", v.chars().take(31).collect::<String>())
                    } else {
                        v.to_string()
                    };
                    format!("{v} {n}")
                })
                .collect();
            let _ = writeln!(s, "\n      {}", shown.join(", "));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::mvt::encode_tile;
    use planetore_core::{TileFeature, Value};

    fn feature(geometry: TileGeometry) -> TileFeature {
        TileFeature {
            id: 1,
            sort_key: 0,
            attrs: vec![("class".to_string(), Value::String("a".to_string()))],
            geometry,
        }
    }

    #[test]
    fn errors_name_the_broken_tile() {
        use planetore_core::pmtiles::{TileCompression, Writer, WriterOptions};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.pmtiles");
        let good = encode_tile([("roads", &[feature(TileGeometry::Point(vec![[1, 1]]))][..])]);
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord { z: 1, x: 0, y: 0 }, &good).unwrap();
        // Layer (field 3) truncated
        let broken = [0x1a, 0x10, 0x0a, 0x02];
        w.add_tile(TileCoord { z: 1, x: 1, y: 0 }, &broken).unwrap();
        let opts = WriterOptions {
            max_zoom: 1,
            tile_compression: TileCompression::None,
            ..Default::default()
        };
        w.finish(&opts).unwrap();
        let r = PmtilesReader::open(&path).unwrap();
        let e = collect(&r, None).unwrap_err();
        assert!(format!("{e:#}").starts_with("tile 1/1/0: "), "{e:#}");
        let e = attributes(&r, (0, 1), &[]).unwrap_err();
        assert!(format!("{e:#}").starts_with("tile 1/1/0: "), "{e:#}");
    }

    #[test]
    fn counts_lengths_and_areas_in_pixels() {
        // extent 4096, so 16 units = 1 pixel
        let line = feature(TileGeometry::Line(vec![vec![[0, 0], [160, 0], [160, 160]]]));
        let square = feature(TileGeometry::Polygon(vec![vec![
            vec![[0, 0], [320, 0], [320, 320], [0, 320], [0, 0]],
            vec![[16, 16], [16, 32], [32, 32], [32, 16], [16, 16]],
        ]]));
        let mvt = encode_tile([("roads", &[line][..]), ("water", &[square][..])]);
        let s: BTreeMap<String, LayerStats> = tile_stats(&mvt).unwrap().into_iter().collect();
        assert_eq!(s["roads"].features, 1);
        assert_eq!(s["roads"].points, 3);
        assert!((s["roads"].length - 20.0).abs() < 1e-9);
        assert!(
            (s["water"].area - (400.0 - 1.0)).abs() < 1e-9,
            "{}",
            s["water"].area
        );
        assert!(s["water"].bytes > 0);
    }

    #[test]
    fn full_value_counts_keep_the_same_values() {
        // Adding to a full map takes the most frequent values first (ties by value)
        let full = || {
            let mut a = AttrStats::default();
            for i in 0..MAX_VALUES - 2 {
                a.add_count(format!("v{i}"), 1);
            }
            a
        };
        let other = |keys: &[(&str, u64)]| {
            let mut b = AttrStats::default();
            for (k, n) in keys {
                b.add_count(k.to_string(), *n);
            }
            b
        };
        for _ in 0..5 {
            let mut a = full();
            a.merge(other(&[("c", 1), ("b", 1), ("z", 7), ("a", 1)]));
            assert_eq!(a.values.get("z"), Some(&7));
            assert_eq!(a.values.get("a"), Some(&1));
            assert!(!a.values.contains_key("b") && !a.values.contains_key("c"));
            assert!(a.more_values);
        }
    }

    #[test]
    fn attribute_values() {
        let mut a = AttrStats::default();
        for v in [
            Value::Int(3),
            Value::Int(-1),
            Value::Int(3),
            Value::String("3".into()),
        ] {
            a.add_value(&v);
        }
        let mut b = AttrStats::default();
        b.add_value(&Value::Double(0.5));
        a.merge(b);
        assert_eq!(a.features, 5);
        assert_eq!(
            a.types.iter().copied().collect::<Vec<_>>(),
            ["Number", "String"]
        );
        assert_eq!(a.range, Some((-1.0, 3.0)));
        // Strings are quoted, so "3" differs from the number 3
        assert_eq!(a.values["3"], 2);
        assert_eq!(a.values["\"3\""], 1);
        assert_eq!(value_json("\"3\""), serde_json::json!("3"));
        assert_eq!(value_json("3"), serde_json::json!(3));
        assert_eq!(value_json("2.5"), serde_json::json!(2.5));
        assert_eq!(value_json("true"), serde_json::json!(true));
        let s = "a\"b\\c\nd\u{301}é😀";
        assert_eq!(value_json(&format!("{s:?}")), serde_json::json!(s));
        let attrs: Attributes = (
            [("roads".to_string(), 5)].into(),
            [(("roads".to_string(), "class".to_string()), a)].into(),
        );
        let t = attributes_table(&attrs, (14, 14), 2);
        assert!(t.starts_with("roads (z14, 5 features)\n"), "{t}");
        assert!(t.contains("Number|String"), "{t}");
        assert!(t.contains("range -1..3"), "{t}");
        assert!(t.contains("3 2, \"3\" 1"), "{t}");
    }
}
