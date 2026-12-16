//! Removes unused layers and attributes from tiles (`planetore prune`).
//!
//! Feature geometry commands and IDs are copied as bytes; only attribute tags and the key/value
//! tables are rebuilt. Nothing is decoded and re-encoded, so geometry stays byte-identical.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde_json::Value;

use crate::TileCoord;
use crate::pmtiles::{Entry, TileCompression, TileType, WriterOptions, gzip};

/// A layer to keep.
#[derive(Debug, Clone, Default)]
pub struct KeepLayer {
    /// Attributes to keep (`None` keeps all).
    pub fields: Option<BTreeSet<String>>,
    /// Display zoom ranges `[min, max)` that use this layer (style layers' minzoom/maxzoom).
    /// Empty keeps it at every zoom.
    pub zooms: Vec<(f64, f64)>,
}

impl KeepLayer {
    /// Whether zoom `z` tiles need it. A tile serves `[z, z + 1)`; max-zoom tiles also serve beyond.
    fn wanted_at(&self, z: u8, max_zoom: u8) -> bool {
        self.zooms.is_empty()
            || self.zooms.iter().any(|&(lo, hi)| {
                let (a, b) = (
                    z as f64,
                    if z >= max_zoom {
                        f64::INFINITY
                    } else {
                        z as f64 + 1.0
                    },
                );
                lo < b && hi > a
            })
    }
}

/// What to keep: layer name -> how. Layers not listed are removed.
pub type Keep = BTreeMap<String, KeepLayer>;

pub(crate) fn varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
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

pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// Reads one field: (number, wire type, body (payload if length-delimited, else the raw bytes
/// including the value), varint value).
pub(crate) fn field<'a>(buf: &'a [u8], pos: &mut usize) -> Result<(u64, u64, &'a [u8], u64)> {
    let key = varint(buf, pos)?;
    let start = *pos;
    let (body, v) = match key & 7 {
        0 => {
            let v = varint(buf, pos)?;
            (&buf[start..*pos], v)
        }
        1 => {
            *pos += 8;
            (buf.get(start..*pos).context("truncated")?, 0)
        }
        2 => {
            let n = varint(buf, pos)? as usize;
            let s = *pos;
            *pos += n;
            (buf.get(s..*pos).context("truncated")?, 0)
        }
        5 => {
            *pos += 4;
            (buf.get(start..*pos).context("truncated")?, 0)
        }
        w => bail!("unsupported wire type {w}"),
    };
    Ok((key >> 3, key & 7, body, v))
}

/// Writes a raw field back.
pub(crate) fn put_field(out: &mut Vec<u8>, number: u64, wire: u64, body: &[u8]) {
    put_varint(out, (number << 3) | wire);
    if wire == 2 {
        put_varint(out, body.len() as u64);
    }
    out.extend_from_slice(body);
}

/// Removes attributes not in `fields` from a layer. `None` if no features remain.
fn prune_layer(layer: &[u8], fields: Option<&BTreeSet<String>>) -> Result<Option<Vec<u8>>> {
    let mut keys: Vec<&[u8]> = Vec::new();
    let mut values: Vec<&[u8]> = Vec::new();
    let mut features: Vec<&[u8]> = Vec::new();
    let mut others: Vec<(u64, u64, &[u8])> = Vec::new();
    let mut pos = 0;
    while pos < layer.len() {
        let (n, w, body, _) = field(layer, &mut pos)?;
        match (n, w) {
            (2, 2) => features.push(body),
            (3, 2) => keys.push(body),
            (4, 2) => values.push(body),
            _ => others.push((n, w, body)),
        }
    }
    if features.is_empty() {
        return Ok(None);
    }
    let keep_key: Vec<bool> = keys
        .iter()
        .map(|k| fields.is_none_or(|f| f.contains(std::str::from_utf8(k).unwrap_or(""))))
        .collect();
    // New key/value tables with only the kept attributes, numbered in order of use.
    let mut new_keys: Vec<&[u8]> = Vec::new();
    let mut new_values: Vec<&[u8]> = Vec::new();
    let mut key_index: HashMap<u32, u32> = HashMap::new();
    let mut value_index: HashMap<u32, u32> = HashMap::new();
    let mut out_features: Vec<Vec<u8>> = Vec::with_capacity(features.len());
    for f in features {
        let mut out = Vec::with_capacity(f.len());
        let mut pos = 0;
        while pos < f.len() {
            let (n, w, body, _) = field(f, &mut pos)?;
            if n != 2 || w != 2 {
                put_field(&mut out, n, w, body);
                continue;
            }
            let mut tags = Vec::new();
            let mut p = 0;
            while p < body.len() {
                let k = varint(body, &mut p)? as u32;
                let v = varint(body, &mut p)? as u32;
                ensure!(
                    (k as usize) < keys.len() && (v as usize) < values.len(),
                    "tag index out of range"
                );
                if !keep_key[k as usize] {
                    continue;
                }
                let nk = *key_index.entry(k).or_insert_with(|| {
                    new_keys.push(keys[k as usize]);
                    (new_keys.len() - 1) as u32
                });
                let nv = *value_index.entry(v).or_insert_with(|| {
                    new_values.push(values[v as usize]);
                    (new_values.len() - 1) as u32
                });
                put_varint(&mut tags, nk as u64);
                put_varint(&mut tags, nv as u64);
            }
            if !tags.is_empty() {
                put_bytes(&mut out, 2, &tags);
            }
        }
        out_features.push(out);
    }
    let mut out = Vec::with_capacity(layer.len());
    // Name, version and extent (anything but features/keys/values) go first, in original order.
    for (n, w, body) in others {
        put_field(&mut out, n, w, body);
    }
    for f in &out_features {
        put_bytes(&mut out, 2, f);
    }
    for k in new_keys {
        put_bytes(&mut out, 3, k);
    }
    for v in new_values {
        put_bytes(&mut out, 4, v);
    }
    Ok(Some(out))
}

/// Layer name.
fn layer_name(layer: &[u8]) -> Result<String> {
    let mut pos = 0;
    while pos < layer.len() {
        let (n, w, body, _) = field(layer, &mut pos)?;
        if n == 1 && w == 2 {
            return Ok(String::from_utf8_lossy(body).into_owned());
        }
    }
    bail!("layer without a name")
}

/// Removes layers and attributes not in `keep` from a (decompressed) tile. Empty if nothing
/// remains.
pub fn prune_tile(tile: &[u8], z: u8, max_zoom: u8, keep: &Keep) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(tile.len());
    let mut pos = 0;
    while pos < tile.len() {
        let (n, w, body, _) = field(tile, &mut pos)?;
        if n != 3 || w != 2 {
            put_field(&mut out, n, w, body);
            continue;
        }
        let name = layer_name(body)?;
        let Some(k) = keep.get(&name) else { continue };
        if !k.wanted_at(z, max_zoom) {
            continue;
        }
        if let Some(l) = prune_layer(body, k.fields.as_ref())? {
            put_bytes(&mut out, 3, &l);
        }
    }
    Ok(out)
}

/// Prunes a file's tiles into `output`, updating the metadata `vector_layers` to match.
pub fn prune_file(
    input: &Path,
    output: &Path,
    keep: &Keep,
    compression: Option<TileCompression>,
) -> Result<crate::output::Written> {
    let r = crate::mbtiles::open_as_pmtiles(input)?;
    let (Some(input_compression), Some(tile_type)) = (
        TileCompression::from_header(r.header.tile_compression),
        TileType::from_header(r.header.tile_type),
    ) else {
        bail!(
            "{}: only gzip-compressed or uncompressed MVT or MLT can be read",
            input.display()
        );
    };
    let compression = crate::output::compression_for(output, compression, input_compression)?;
    let max_zoom = r.header.max_zoom;
    // Prune once per (content, zoom): the same content may keep different layers at different zooms.
    let entries = r.entries()?;
    let mut jobs: Vec<(u64, u32, u8)> = Vec::new();
    for e in &entries {
        let first = TileCoord::from_tile_id(e.tile_id).z;
        let last = TileCoord::from_tile_id(e.tile_id + e.run_length as u64 - 1).z;
        for z in first..=last {
            jobs.push((e.offset, e.length, z));
        }
    }
    jobs.sort_unstable();
    jobs.dedup();
    let pruned: HashMap<(u64, u32, u8), Vec<u8>> = jobs
        .par_iter()
        .map(|&(offset, length, z)| -> Result<_> {
            let e = Entry {
                tile_id: 0,
                offset,
                length,
                run_length: 1,
            };
            // MLT is converted to MVT, pruned, and written back as MLT.
            let raw = crate::pmtiles::tile_as_mvt(&r.header, r.entry_data(&e)?)?;
            let t = prune_tile(&raw, z, max_zoom, keep)?;
            let t = if t.is_empty() {
                t
            } else {
                let t = TileType::Mvt.convert(&t, tile_type)?;
                match compression {
                    TileCompression::Gzip => gzip(&t),
                    TileCompression::None => t.into_owned(),
                }
            };
            Ok(((offset, length, z), t))
        })
        .collect::<Result<_>>()?;
    let mut w = crate::output::create(output, tile_type)?;
    let mut written = 0u64;
    for e in &entries {
        // Split runs at zoom boundaries.
        let mut start = e.tile_id;
        let end = e.tile_id + e.run_length as u64;
        while start < end {
            let z = TileCoord::from_tile_id(start).z;
            let zoom_end = TileCoord::new(z + 1, 0, 0).tile_id().min(end);
            let data = &pruned[&(e.offset, e.length, z)];
            if !data.is_empty() {
                w.add_run(start, (zoom_end - start) as u32, data)?;
                written += zoom_end - start;
            }
            start = zoom_end;
        }
    }
    ensure!(written > 0, "no tiles left to write");
    let mut metadata = r.metadata()?;
    if let Some(ls) = metadata
        .get_mut("vector_layers")
        .and_then(Value::as_array_mut)
    {
        ls.retain(|l| l["id"].as_str().is_some_and(|id| keep.contains_key(id)));
        for l in ls.iter_mut() {
            let k = &keep[l["id"].as_str().unwrap()];
            if let (Some(fields), Some(obj)) = (
                &k.fields,
                l.get_mut("fields").and_then(Value::as_object_mut),
            ) {
                obj.retain(|f, _| fields.contains(f));
            }
        }
    }
    let h = &r.header;
    let d = 1e7;
    w.finish(&WriterOptions {
        min_zoom: h.min_zoom,
        max_zoom: h.max_zoom,
        bounds: [
            h.min_lon_e7 as f64 / d,
            h.min_lat_e7 as f64 / d,
            h.max_lon_e7 as f64 / d,
            h.max_lat_e7 as f64 / d,
        ],
        center: (
            h.center_lon_e7 as f64 / d,
            h.center_lat_e7 as f64 / d,
            h.center_zoom,
        ),
        metadata,
        tile_compression: compression,
        tile_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvt::{decode_tile, encode_tile};
    use crate::{TileFeature, TileGeometry, Value as V};

    fn feature(id: u64, attrs: &[(&str, V)]) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            geometry: TileGeometry::Polygon(vec![vec![vec![
                [0, 0],
                [10, 0],
                [10, 10],
                [0, 10],
                [0, 0],
            ]]]),
        }
    }

    #[test]
    fn drops_layers_and_fields_keeping_geometry() {
        let roads = [
            feature(
                1,
                &[
                    ("class", "primary".into()),
                    ("name", "a".into()),
                    ("name:en", "A".into()),
                ],
            ),
            feature(2, &[("name:en", "B".into())]),
        ];
        let pois = [feature(3, &[("class", "shop".into())])];
        let tile = encode_tile([("roads", &roads[..]), ("pois", &pois[..])]);
        let keep: Keep = [(
            "roads".to_string(),
            KeepLayer {
                fields: Some(["class", "name"].iter().map(|s| s.to_string()).collect()),
                zooms: vec![],
            },
        )]
        .into();
        let out = prune_tile(&tile, 14, 14, &keep).unwrap();
        let layers = decode_tile(&out).unwrap();
        assert_eq!(layers.len(), 1);
        let before = &decode_tile(&tile).unwrap()[0];
        let l = &layers[0];
        assert_eq!(l.name, "roads");
        assert_eq!(l.extent, before.extent);
        assert_eq!(
            l.features[0].attrs,
            [
                ("class".to_string(), V::from("primary")),
                ("name".to_string(), V::from("a"))
            ]
        );
        assert!(l.features[1].attrs.is_empty());
        for (a, b) in l.features.iter().zip(&before.features) {
            assert_eq!((a.id, &a.geometry), (b.id, &b.geometry));
        }
        // Keeping all attributes leaves the layer byte-identical.
        let all: Keep = [("roads".to_string(), KeepLayer::default())].into();
        let out = prune_tile(&tile, 14, 14, &all).unwrap();
        assert_eq!(decode_tile(&out).unwrap()[0], *before);
    }

    #[test]
    fn zoom_ranges() {
        let k = KeepLayer {
            fields: None,
            zooms: vec![(14.0, 24.0)],
        };
        assert!(!k.wanted_at(12, 14));
        assert!(k.wanted_at(14, 14));
        // Max-zoom tiles are also used above the max zoom.
        let k = KeepLayer {
            fields: None,
            zooms: vec![(15.5, 24.0)],
        };
        assert!(k.wanted_at(14, 14));
        assert!(!k.wanted_at(14, 16));
        let k = KeepLayer {
            fields: None,
            zooms: vec![(0.0, 6.0)],
        };
        assert!(k.wanted_at(5, 14));
        assert!(!k.wanted_at(6, 14));
    }
}
