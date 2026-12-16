//! `planetore join`: combines separately built tilesets by placing the layers of tiles with the
//! same coordinates side by side (like tippecanoe's tile-join).
//!
//! - An MVT Tile is a repeated layer field, so concatenating decompressed tile bytes yields one
//!   tile without decoding features. MLT tiles are layer sequences too (all inputs must share a
//!   format).
//! - For layers with the same name, the later file wins (that layer is removed from every tile of
//!   earlier files), e.g. to replace some OMT layers built from OSM with separately built ones.
//! - Runs (consecutive identical tiles, such as full ocean) are written as runs.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::TileCoord;
use crate::pmtiles::{
    COMPRESSION_GZIP, Entry, PmtilesReader, TileCompression, TileType, WriterOptions, gunzip,
};

/// Layer names of a tile and their byte ranges (Tile field 3).
pub fn layer_ranges(tile: &[u8]) -> Result<Vec<(String, std::ops::Range<usize>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < tile.len() {
        let start = pos;
        let key = varint(tile, &mut pos)?;
        let end = skip_field(tile, &mut pos, key)?;
        if key >> 3 == 3 && key & 7 == 2 {
            let body_start = end - field_len(tile, start)?;
            out.push((layer_name(&tile[body_start..end])?, start..end));
        }
    }
    Ok(out)
}

/// Length of a length-delimited field's payload (`start` is the key position).
fn field_len(buf: &[u8], start: usize) -> Result<usize> {
    let mut pos = start;
    varint(buf, &mut pos)?;
    Ok(varint(buf, &mut pos)? as usize)
}

fn layer_name(layer: &[u8]) -> Result<String> {
    let mut pos = 0;
    while pos < layer.len() {
        let key = varint(layer, &mut pos)?;
        if key == (1 << 3) | 2 {
            let n = varint(layer, &mut pos)? as usize;
            let s = layer.get(pos..pos + n).context("truncated layer name")?;
            return Ok(String::from_utf8_lossy(s).into_owned());
        }
        skip_field(layer, &mut pos, key)?;
    }
    bail!("layer without a name")
}

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).context("truncated varint")?;
        *pos += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return Ok(v);
        }
    }
    bail!("bad varint")
}

/// Skips the field after its key and returns its end position.
fn skip_field(buf: &[u8], pos: &mut usize, key: u64) -> Result<usize> {
    match key & 7 {
        0 => {
            varint(buf, pos)?;
        }
        1 => *pos += 8,
        2 => {
            let n = varint(buf, pos)? as usize;
            *pos += n;
        }
        5 => *pos += 4,
        w => bail!("unsupported wire type {w}"),
    }
    ensure!(*pos <= buf.len(), "truncated tile");
    Ok(*pos)
}

/// How to join. With all defaults, same-name layers are replaced by the later file's and layers
/// are concatenated as bytes.
#[derive(Debug, Clone, Default)]
pub struct JoinOptions {
    /// Layers to exclude (names after renaming).
    pub exclude: Vec<String>,
    /// Keep only these layers (names after renaming); empty keeps all.
    pub layers: Vec<String>,
    /// Layer renames (old name, new name), applied before the other options.
    /// Layers renamed to the same name are combined into one layer.
    pub rename: Vec<(String, String)>,
    /// Combine same-name layers into one layer instead of replacing them (earlier files' features
    /// first).
    pub merge_layers: bool,
    /// Attributes to keep (empty keeps all).
    pub include_attrs: Vec<String>,
    /// Attributes to exclude.
    pub exclude_attrs: Vec<String>,
    /// Zoom range to write (all if omitted).
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    /// Tile compression; defaults to that of the first file.
    pub compression: Option<TileCompression>,
}

impl JoinOptions {
    /// Layer name after renaming.
    fn out_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.rename
            .iter()
            .rev()
            .find(|(from, _)| from == name)
            .map_or(name, |(_, to)| to)
    }

    fn wants_layer(&self, name: &str) -> bool {
        !self.exclude.iter().any(|e| e == name)
            && (self.layers.is_empty() || self.layers.iter().any(|l| l == name))
    }

    fn wants_attr(&self, key: &str) -> bool {
        (self.include_attrs.is_empty() || self.include_attrs.iter().any(|a| a == key))
            && !self.exclude_attrs.iter().any(|a| a == key)
    }

    /// Whether layer contents are rewritten (otherwise layers are concatenated as bytes).
    fn rewrites(&self) -> bool {
        !self.rename.is_empty()
            || self.merge_layers
            || !self.include_attrs.is_empty()
            || !self.exclude_attrs.is_empty()
    }

    /// Tile ID range `[lo, hi)` to write.
    fn tile_id_range(&self) -> (u64, u64) {
        (
            self.min_zoom
                .map_or(0, |z| TileCoord::new(z, 0, 0).tile_id()),
            self.max_zoom
                .map_or(u64::MAX, |z| TileCoord::new(z + 1, 0, 0).tile_id()),
        )
    }
}

/// One input.
struct Input<'a> {
    path: &'a Path,
    reader: PmtilesReader,
    tile_type: TileType,
    /// Layers dropped from this file's tiles because a later file has them (names after renaming).
    drop: HashSet<String>,
}

impl Input<'_> {
    fn keeps(&self, name: &str, opts: &JoinOptions) -> bool {
        let name = opts.out_name(name);
        !self.drop.contains(name) && opts.wants_layer(name)
    }
}

/// The used part of an input tile (decompressed), or `None` if no layer remains.
fn keep_layers(input: &Input<'_>, data: &[u8], opts: &JoinOptions) -> Result<Option<Vec<u8>>> {
    let raw = match input.reader.header.tile_compression {
        COMPRESSION_GZIP => gunzip(data)?,
        _ => data.to_vec(),
    };
    // Parse layer boundaries even with nothing to drop, so corrupt tiles are not silently joined.
    let ranges = match input.tile_type {
        TileType::Mvt => layer_ranges(&raw)?,
        TileType::Mlt => crate::mlt::layer_ranges(&raw)?,
    };
    if input.drop.is_empty() && opts.exclude.is_empty() && opts.layers.is_empty() {
        return Ok((!raw.is_empty()).then_some(raw));
    }
    let mut out = Vec::with_capacity(raw.len());
    for (name, range) in ranges {
        if input.keeps(&name, opts) {
            out.extend_from_slice(&raw[range]);
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

/// Rewrites MVT layers: names them `name`, appends their features in order and filters attributes.
/// Geometry and IDs are copied as bytes; key/value tables are deduplicated and rebuilt. `None` if
/// no features remain.
fn rebuild_layer(
    name: &str,
    bodies: &[&[u8]],
    keep_attr: impl Fn(&str) -> bool,
) -> Result<Option<Vec<u8>>> {
    use crate::prune::{field, put_bytes, put_field, put_varint, varint};
    use std::collections::HashMap;
    let mut version = None;
    let mut extent = None;
    let mut keys: Vec<&[u8]> = Vec::new();
    let mut values: Vec<&[u8]> = Vec::new();
    let mut key_index: HashMap<&[u8], u32> = HashMap::new();
    let mut value_index: HashMap<&[u8], u32> = HashMap::new();
    let mut features: Vec<Vec<u8>> = Vec::new();
    for body in bodies {
        let (mut ks, mut vs, mut fs) = (Vec::new(), Vec::new(), Vec::new());
        let mut ext = 4096;
        let mut pos = 0;
        while pos < body.len() {
            let (n, w, b, v) = field(body, &mut pos)?;
            match (n, w) {
                (2, 2) => fs.push(b),
                (3, 2) => ks.push(b),
                (4, 2) => vs.push(b),
                (5, 0) => ext = v,
                (15, 0) => {
                    version.get_or_insert(v);
                }
                _ => {}
            }
        }
        match extent {
            None => extent = Some(ext),
            Some(e) => ensure!(
                e == ext,
                "layer {name}: the tiles to merge have different extents ({e} and {ext})"
            ),
        }
        let keep_key: Vec<bool> = ks
            .iter()
            .map(|k| keep_attr(std::str::from_utf8(k).unwrap_or("")))
            .collect();
        for f in fs {
            let mut out = Vec::with_capacity(f.len());
            let mut pos = 0;
            while pos < f.len() {
                let (n, w, b, _) = field(f, &mut pos)?;
                if (n, w) != (2, 2) {
                    put_field(&mut out, n, w, b);
                    continue;
                }
                let mut tags = Vec::new();
                let mut p = 0;
                while p < b.len() {
                    let k = varint(b, &mut p)? as usize;
                    let v = varint(b, &mut p)? as usize;
                    ensure!(k < ks.len() && v < vs.len(), "tag index out of range");
                    if !keep_key[k] {
                        continue;
                    }
                    let nk = *key_index.entry(ks[k]).or_insert_with(|| {
                        keys.push(ks[k]);
                        (keys.len() - 1) as u32
                    });
                    let nv = *value_index.entry(vs[v]).or_insert_with(|| {
                        values.push(vs[v]);
                        (values.len() - 1) as u32
                    });
                    put_varint(&mut tags, nk as u64);
                    put_varint(&mut tags, nv as u64);
                }
                if !tags.is_empty() {
                    put_bytes(&mut out, 2, &tags);
                }
            }
            features.push(out);
        }
    }
    if features.is_empty() {
        return Ok(None);
    }
    let mut out = Vec::new();
    put_bytes(&mut out, 1, name.as_bytes());
    for f in &features {
        put_bytes(&mut out, 2, f);
    }
    for k in keys {
        put_bytes(&mut out, 3, k);
    }
    for v in values {
        put_bytes(&mut out, 4, v);
    }
    put_varint(&mut out, 5 << 3);
    put_varint(&mut out, extent.unwrap_or(4096));
    put_varint(&mut out, 15 << 3);
    put_varint(&mut out, version.unwrap_or(2));
    Ok(Some(out))
}

/// Rewrites and concatenates the input tiles' layers (MVT; layers with the same name after
/// renaming become one).
fn rewrite_tile(parts: &[(&Input<'_>, Vec<u8>)], opts: &JoinOptions) -> Result<Vec<u8>> {
    let mut groups: Vec<(String, Vec<&[u8]>)> = Vec::new();
    for (input, raw) in parts {
        for (name, range) in layer_ranges(raw)? {
            if !input.keeps(&name, opts) {
                continue;
            }
            let body = &raw[range.end - field_len(raw, range.start)?..range.end];
            let name = opts.out_name(&name);
            match groups.iter_mut().find(|(n, _)| n == name) {
                Some((_, bodies)) => bodies.push(body),
                None => groups.push((name.to_string(), vec![body])),
            }
        }
    }
    let mut out = Vec::new();
    for (name, bodies) in groups {
        if let Some(l) = rebuild_layer(&name, &bodies, |k| opts.wants_attr(k))? {
            crate::prune::put_bytes(&mut out, 3, &l);
        }
    }
    Ok(out)
}
/// One unit of output: `run` identical tiles, made by joining these inputs' entries.
struct Job {
    tile_id: u64,
    run: u32,
    parts: Vec<(usize, Entry)>,
}

/// Joins the inputs into `output`.
pub fn join_files(
    inputs: &[&Path],
    output: &Path,
    opts: &JoinOptions,
) -> Result<crate::output::Written> {
    ensure!(!inputs.is_empty(), "nothing to join");
    if let (Some(a), Some(b)) = (opts.min_zoom, opts.max_zoom) {
        ensure!(a <= b, "the minimum zoom {a} is above the maximum zoom {b}");
    }
    if let Some(z) = opts.max_zoom {
        ensure!(z <= 30, "the maximum zoom {z} is above 30");
    }
    let mut ins: Vec<Input<'_>> = Vec::new();
    for p in inputs {
        let reader = crate::mbtiles::open_as_pmtiles(p)?;
        let (Some(tile_type), Some(_)) = (
            TileType::from_header(reader.header.tile_type),
            TileCompression::from_header(reader.header.tile_compression),
        ) else {
            bail!(
                "{}: only gzip-compressed or uncompressed MVT or MLT can be read",
                p.display()
            );
        };
        if let Some(first) = ins.first() {
            ensure!(
                first.tile_type == tile_type,
                "{} has {} tiles but {} has {} tiles; convert one with `planetore convert IN OUT --tile-type {}`",
                first.path.display(),
                first.tile_type.name().to_uppercase(),
                p.display(),
                tile_type.name().to_uppercase(),
                first.tile_type.name()
            );
        }
        ins.push(Input {
            path: p,
            reader,
            tile_type,
            drop: HashSet::new(),
        });
    }
    // Layer list (unless merging, names present in later files are removed from earlier ones).
    let layers: Vec<Vec<Value>> = ins
        .iter()
        .map(|i| {
            Ok(i.reader.metadata()?["vector_layers"]
                .as_array()
                .cloned()
                .unwrap_or_default())
        })
        .collect::<Result<_>>()?;
    let name = |l: &Value| opts.out_name(l["id"].as_str().unwrap_or("")).to_string();
    let mut vector_layers: Vec<Value> = Vec::new();
    for (k, ls) in layers.iter().enumerate() {
        for l in ls {
            let id = name(l);
            if !opts.wants_layer(&id) {
                continue;
            }
            let later = (!opts.merge_layers)
                .then(|| {
                    layers[k + 1..]
                        .iter()
                        .position(|ls| ls.iter().any(|m| name(m) == id))
                })
                .flatten();
            if let Some(j) = later {
                log::info!(
                    "layer {id}: using {} instead of {}",
                    ins[k + 1 + j].path.display(),
                    ins[k].path.display()
                );
                ins[k].drop.insert(id);
                continue;
            }
            let mut l = l.clone();
            l["id"] = json!(id);
            if let Some(fields) = l.get_mut("fields").and_then(Value::as_object_mut) {
                fields.retain(|f, _| opts.wants_attr(f));
            }
            if let Some(z) = opts.min_zoom
                && l["minzoom"].as_u64().is_some_and(|m| m < z as u64)
            {
                l["minzoom"] = json!(z);
            }
            if let Some(z) = opts.max_zoom
                && l["maxzoom"].as_u64().is_some_and(|m| m > z as u64)
            {
                l["maxzoom"] = json!(z);
            }
            if l["minzoom"].as_u64() > l["maxzoom"].as_u64() && l["maxzoom"].is_u64() {
                continue;
            }
            match vector_layers.iter_mut().find(|v| v["id"] == l["id"]) {
                // Merged layer: union of attributes, widest zoom range.
                Some(prev) => {
                    if let (Some(a), Some(b)) = (
                        prev.get_mut("fields").and_then(Value::as_object_mut),
                        l["fields"].as_object(),
                    ) {
                        for (f, t) in b {
                            a.entry(f.clone()).or_insert_with(|| t.clone());
                        }
                    }
                    if let (Some(a), Some(b)) = (prev["minzoom"].as_u64(), l["minzoom"].as_u64()) {
                        prev["minzoom"] = json!(a.min(b));
                    }
                    if let (Some(a), Some(b)) = (prev["maxzoom"].as_u64(), l["maxzoom"].as_u64()) {
                        prev["maxzoom"] = json!(a.max(b));
                    }
                }
                None => vector_layers.push(l),
            }
        }
    }
    let first_compression =
        TileCompression::from_header(ins[0].reader.header.tile_compression).unwrap_or_default();
    let compression = crate::output::compression_for(output, opts.compression, first_compression)?;
    let rewrites = opts.rewrites();
    let tile_type = ins[0].tile_type;
    let (lo, hi) = opts.tile_id_range();

    // Current entry of each input (runs are consumed by advancing their start).
    let mut iters: Vec<_> = ins.iter().map(|i| i.reader.entry_iter()).collect();
    let mut heads: Vec<Option<Entry>> = iters
        .iter_mut()
        .map(|it| it.next().transpose())
        .collect::<Result<_>>()?;
    let mut w = crate::output::create(output, tile_type)?;
    let mut jobs: Vec<Job> = Vec::new();
    let mut written = 0u64;
    let flush = |jobs: &mut Vec<Job>, w: &mut Box<dyn crate::output::TileWriter>| -> Result<u64> {
        let tiles: Vec<Option<Vec<u8>>> = jobs
            .par_iter()
            .map(|job| {
                let context = |i: usize| {
                    format!(
                        "{}: tile {}",
                        ins[i].path.display(),
                        TileCoord::from_tile_id(job.tile_id)
                    )
                };
                let tile = if rewrites {
                    let parts = job
                        .parts
                        .iter()
                        .map(|(i, e)| {
                            let data = ins[*i].reader.entry_data(e)?;
                            let raw = crate::pmtiles::tile_as_mvt(&ins[*i].reader.header, data)
                                .with_context(|| context(*i))?;
                            Ok((&ins[*i], raw))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let t = rewrite_tile(&parts, opts).with_context(|| {
                        format!("tile {}", TileCoord::from_tile_id(job.tile_id))
                    })?;
                    if t.is_empty() {
                        t
                    } else {
                        TileType::Mvt.convert(&t, tile_type)?.into_owned()
                    }
                } else {
                    let mut tile = Vec::new();
                    for (i, e) in &job.parts {
                        let data = ins[*i].reader.entry_data(e)?;
                        if let Some(part) =
                            keep_layers(&ins[*i], data, opts).with_context(|| context(*i))?
                        {
                            tile.extend_from_slice(&part);
                        }
                    }
                    tile
                };
                (!tile.is_empty())
                    .then(|| compression.apply(&tile).map(|c| c.into_owned()))
                    .transpose()
            })
            .collect::<Result<_>>()?;
        let mut n = 0;
        for (job, tile) in jobs.iter().zip(tiles) {
            if let Some(t) = tile {
                w.add_run(job.tile_id, job.run, &t)?;
                n += job.run as u64;
            }
        }
        jobs.clear();
        Ok(n)
    };
    while let Some(cur) = heads.iter().flatten().map(|e| e.tile_id).min() {
        // Overlay entries starting at cur; a unit ends where another input starts or any entry ends.
        let covering: Vec<usize> = (0..heads.len())
            .filter(|&i| heads[i].as_ref().is_some_and(|e| e.tile_id == cur))
            .collect();
        let end = heads
            .iter()
            .flatten()
            .map(|e| {
                if e.tile_id == cur {
                    e.tile_id + e.run_length as u64
                } else {
                    e.tile_id
                }
            })
            .min()
            .unwrap();
        let run = (end - cur) as u32;
        // Only the part inside the zoom range to write.
        let (a, b) = (cur.max(lo), end.min(hi));
        if a < b {
            jobs.push(Job {
                tile_id: a,
                run: (b - a) as u32,
                parts: covering.iter().map(|&i| (i, heads[i].unwrap())).collect(),
            });
        }
        for &i in &covering {
            let e = heads[i].as_mut().unwrap();
            e.tile_id += run as u64;
            e.run_length -= run;
            if e.run_length == 0 {
                heads[i] = iters[i].next().transpose()?;
            }
        }
        if jobs.len() >= 4096 {
            written += flush(&mut jobs, &mut w)?;
        }
    }
    written += flush(&mut jobs, &mut w)?;
    ensure!(written > 0, "no tiles left to write");

    let hs: Vec<_> = ins.iter().map(|i| &i.reader.header).collect();
    let d = 1e7;
    let bounds = [
        hs.iter().map(|h| h.min_lon_e7).min().unwrap() as f64 / d,
        hs.iter().map(|h| h.min_lat_e7).min().unwrap() as f64 / d,
        hs.iter().map(|h| h.max_lon_e7).max().unwrap() as f64 / d,
        hs.iter().map(|h| h.max_lat_e7).max().unwrap() as f64 / d,
    ];
    let mut metadata = ins[0].reader.metadata()?;
    if !metadata.is_object() {
        metadata = json!({});
    }
    // tilestats: only kept layers, under output names, with only kept attributes.
    let mut tilestats: Vec<Value> = Vec::new();
    let mut any_tilestats = false;
    for i in &ins {
        let m = i.reader.metadata()?;
        any_tilestats |= m.get("tilestats").is_some();
        for l in crate::pmtiles::tilestats_layers(&m) {
            let id = opts.out_name(l["layer"].as_str().unwrap_or("")).to_string();
            if !opts.wants_layer(&id)
                || i.drop.contains(&id)
                || !vector_layers.iter().any(|v| v["id"] == id.as_str())
            {
                continue;
            }
            let mut l = l.clone();
            l["layer"] = json!(id);
            if let Some(attrs) = l.get_mut("attributes").and_then(Value::as_array_mut) {
                attrs.retain(|a| a["attribute"].as_str().is_some_and(|f| opts.wants_attr(f)));
                let n = attrs.len();
                l["attributeCount"] = json!(n);
            }
            tilestats.push(l);
        }
    }
    metadata["vector_layers"] = Value::Array(vector_layers);
    if any_tilestats {
        metadata["tilestats"] = crate::pmtiles::merge_tilestats(tilestats);
    } else if let Some(m) = metadata.as_object_mut() {
        m.remove("tilestats");
    }
    // Attributions, deduplicated.
    let mut attribution: Vec<String> = Vec::new();
    for i in &ins {
        if let Some(a) = i.reader.metadata()?["attribution"].as_str()
            && !a.is_empty()
            && !attribution.iter().any(|x| x == a)
        {
            attribution.push(a.to_string());
        }
    }
    if !attribution.is_empty() {
        metadata["attribution"] = json!(attribution.join(" "));
    }
    let first = hs[0];
    let min_zoom = hs.iter().map(|h| h.min_zoom).min().unwrap();
    let max_zoom = hs.iter().map(|h| h.max_zoom).max().unwrap();
    let (min_zoom, max_zoom) = (
        opts.min_zoom.map_or(min_zoom, |z| min_zoom.max(z)),
        opts.max_zoom.map_or(max_zoom, |z| max_zoom.min(z)),
    );
    w.finish(&WriterOptions {
        min_zoom,
        max_zoom: max_zoom.max(min_zoom),
        bounds,
        center: (
            first.center_lon_e7 as f64 / d,
            first.center_lat_e7 as f64 / d,
            first.center_zoom.clamp(min_zoom, max_zoom.max(min_zoom)),
        ),
        metadata,
        tile_compression: compression,
        tile_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvt::decode_tile;
    use crate::pmtiles::{Writer, gzip};
    use crate::{TileFeature, TileGeometry};

    /// A tile with one layer containing one point.
    fn tile(layer: &str, x: i32) -> Vec<u8> {
        let f = [TileFeature {
            id: 1,
            sort_key: 0,
            attrs: Vec::new(),
            geometry: TileGeometry::Point(vec![[x, 0]]),
        }];
        crate::mvt::encode_tile([(layer, &f[..])])
    }

    fn write(path: &Path, layers: &[&str], tiles: &[(TileCoord, u32, Vec<u8>)], gz: bool) {
        let mut w = Writer::create(path).unwrap();
        for (t, run, data) in tiles {
            let data = if gz { gzip(data) } else { data.clone() };
            w.add_run(t.tile_id(), *run, &data).unwrap();
        }
        let vl: Vec<Value> = layers
            .iter()
            .map(|l| json!({"id": l, "fields": {}}))
            .collect();
        w.finish(&WriterOptions {
            min_zoom: 0,
            max_zoom: 1,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, 0),
            metadata: json!({"name": path.display().to_string(), "attribution": "x", "vector_layers": vl}),
            tile_compression: if gz { TileCompression::Gzip } else { TileCompression::None },
            tile_type: Default::default(),
        })
        .unwrap();
    }

    fn layer_names(data: &[u8]) -> Vec<String> {
        let raw = if data.starts_with(&[0x1f, 0x8b]) {
            gunzip(data).unwrap()
        } else {
            data.to_vec()
        };
        decode_tile(&raw)
            .unwrap()
            .into_iter()
            .map(|l| l.name)
            .collect()
    }

    #[test]
    fn layers_of_a_tile() {
        let mut t = tile("roads", 1);
        t.extend(tile("water", 2));
        let ls = layer_ranges(&t).unwrap();
        assert_eq!(
            ls.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["roads", "water"]
        );
        assert_eq!(&t[ls[1].1.clone()], &tile("water", 2)[..]);
    }

    #[test]
    fn a_broken_tile_is_an_error_even_without_dropped_layers() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, out) = (
            dir.path().join("a.pmtiles"),
            dir.path().join("b.pmtiles"),
            dir.path().join("out.pmtiles"),
        );
        let t = TileCoord::new(1, 0, 0);
        write(&a, &["roads"], &[(t, 1, tile("roads", 1))], true);
        write(&b, &["pois"], &[(t, 1, b"notgzip".to_vec())], false);
        let e = join_files(&[&a, &b], &out, &JoinOptions::default()).unwrap_err();
        assert!(format!("{e:#}").contains("tile 1/0/0"), "{e:#}");
    }

    #[test]
    fn joins_layers_and_keeps_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, out) = (
            dir.path().join("a.pmtiles"),
            dir.path().join("b.pmtiles"),
            dir.path().join("out.pmtiles"),
        );
        let t = |z, x, y| TileCoord::new(z, x, y);
        let mut ab = tile("roads", 1);
        ab.extend(tile("water", 1));
        // a: a run of 4 z1 tiles (roads and water) plus z0.
        write(
            &a,
            &["roads", "water"],
            &[
                (t(0, 0, 0), 1, tile("roads", 0)),
                (t(1, 0, 0), 4, ab.clone()),
            ],
            true,
        );
        // b: only the second z1 tile (replaces water, adds pois), uncompressed.
        let mut bt = tile("water", 9);
        bt.extend(tile("pois", 9));
        let second = TileCoord::from_tile_id(t(1, 0, 0).tile_id() + 1);
        write(&b, &["water", "pois"], &[(second, 1, bt)], false);
        join_files(&[&a, &b], &out, &JoinOptions::default()).unwrap();

        let r = PmtilesReader::open(&out).unwrap();
        assert_eq!(
            r.header.tile_compression,
            TileCompression::Gzip.header_value()
        );
        let m = r.metadata().unwrap();
        let ids: Vec<&str> = m["vector_layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["roads", "water", "pois"]);
        assert_eq!(m["attribution"], "x");
        let tiles = r.tiles().unwrap();
        assert_eq!(tiles.len(), 5);
        for (c, data) in &tiles {
            let names = layer_names(data);
            if c.z == 0 {
                assert_eq!(names, ["roads"]);
            } else if *c == second {
                // a's water is removed; b's water and pois follow.
                assert_eq!(names, ["roads", "water", "pois"]);
                let water = &decode_tile(&gunzip(data).unwrap()).unwrap()[1];
                assert_eq!(water.features.len(), 1);
            } else {
                // a's water is removed even where b has no tile.
                assert_eq!(names, ["roads"], "{c}");
            }
        }
        // Runs stay runs: tile 1, tile 2, tiles 3-4.
        let entries = r.entries().unwrap();
        assert_eq!(
            entries.iter().map(|e| e.run_length).collect::<Vec<_>>(),
            [1, 1, 1, 2]
        );

        // Exclude layers; tiles left empty are not written.
        let opts = JoinOptions {
            exclude: vec!["roads".into()],
            compression: Some(TileCompression::None),
            ..Default::default()
        };
        join_files(&[&a, &b], &out, &opts).unwrap();
        let r = PmtilesReader::open(&out).unwrap();
        let tiles = r.tiles().unwrap();
        assert_eq!(tiles.len(), 1);
        assert_eq!(layer_names(tiles[0].1), ["water", "pois"]);
        let opts = JoinOptions {
            exclude: vec!["roads".into(), "water".into()],
            ..Default::default()
        };
        assert!(join_files(&[&a], &out, &opts).is_err());
    }

    #[test]
    fn renames_merges_and_filters() {
        use crate::Value as V;
        let dir = tempfile::tempdir().unwrap();
        let (a, b, out) = (
            dir.path().join("a.pmtiles"),
            dir.path().join("b.pmtiles"),
            dir.path().join("out.pmtiles"),
        );
        let feature = |id, attrs: &[(&str, V)]| TileFeature {
            id,
            sort_key: 0,
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            geometry: TileGeometry::Point(vec![[id as i32, 0]]),
        };
        let t = |z, x, y| TileCoord::new(z, x, y);
        let fa = [feature(1, &[("class", "a".into()), ("name", "x".into())])];
        let fb = [feature(2, &[("name", "y".into()), ("class", "a".into())])];
        let fc = [feature(3, &[("class", "c".into())])];
        let ta = crate::mvt::encode_tile([("roads", &fa[..]), ("water", &fc[..])]);
        let tb = crate::mvt::encode_tile([("streets", &fb[..])]);
        write(
            &a,
            &["roads", "water"],
            &[(t(0, 0, 0), 1, ta.clone()), (t(1, 0, 0), 4, ta)],
            true,
        );
        write(&b, &["streets"], &[(t(0, 0, 0), 1, tb)], false);

        // Rename streets to roads and merge same-name features; drop `name`; write z0 only.
        let opts = JoinOptions {
            rename: vec![("streets".into(), "roads".into())],
            merge_layers: true,
            exclude_attrs: vec!["name".into()],
            layers: vec!["roads".into()],
            max_zoom: Some(0),
            ..Default::default()
        };
        join_files(&[&a, &b], &out, &opts).unwrap();
        let r = PmtilesReader::open(&out).unwrap();
        assert_eq!((r.header.min_zoom, r.header.max_zoom), (0, 0));
        let ids: Vec<Value> = r.metadata().unwrap()["vector_layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].clone())
            .collect();
        assert_eq!(ids, [json!("roads")]);
        let tiles = r.tiles().unwrap();
        assert_eq!(tiles.len(), 1);
        let layers = decode_tile(&gunzip(tiles[0].1).unwrap()).unwrap();
        assert_eq!(layers.len(), 1);
        let l = &layers[0];
        assert_eq!(l.name, "roads");
        assert_eq!(
            l.features.iter().map(|f| f.id).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        for f in &l.features {
            assert_eq!(f.attrs, [("class".to_string(), V::from("a"))]);
        }
        // Identical key/value entries are deduplicated.
        let raw = gunzip(tiles[0].1).unwrap();
        assert_eq!(raw.windows(5).filter(|w| w == b"class").count(), 1);

        // Without merging, a renamed layer is still replaced by the later file's.
        let opts = JoinOptions {
            rename: vec![("streets".into(), "roads".into())],
            ..Default::default()
        };
        join_files(&[&a, &b], &out, &opts).unwrap();
        let r = PmtilesReader::open(&out).unwrap();
        for (c, data) in r.tiles().unwrap() {
            let layers = decode_tile(&gunzip(data).unwrap()).unwrap();
            let names: Vec<&str> = layers.iter().map(|l| l.name.as_str()).collect();
            if c.z == 0 {
                assert_eq!(names, ["water", "roads"]);
                assert_eq!(layers[1].features[0].id, Some(2));
            } else {
                assert_eq!(names, ["water"], "{c}");
            }
        }
    }
}
