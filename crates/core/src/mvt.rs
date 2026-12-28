//! Mapbox Vector Tile 2.1 encoding and decoding (hand-written protobuf).

use crate::fasthash::HashMap;

use crate::feature::{TileFeature, Value};
use crate::geom::{EXTENT, IPoint, TileGeometry, ring_area2};
use crate::varint::{DecodeError, Reader, write_varint, zigzag};

const WT_VARINT: u8 = 0;
const WT_FIXED64: u8 = 1;
const WT_LEN: u8 = 2;
const WT_FIXED32: u8 = 5;

fn tag(out: &mut Vec<u8>, field: u32, wt: u8) {
    write_varint(out, ((field << 3) | wt as u32) as u64);
}

fn len_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    tag(out, field, WT_LEN);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn varint_len(v: u32) -> usize {
    // 7 bits per byte; 0 still takes 1 byte.
    (32 - (v | 1).leading_zeros() as usize).div_ceil(7)
}

/// Packed repeated uint32. Computes the length first so no intermediate buffer is needed.
fn packed(out: &mut Vec<u8>, field: u32, vals: &[u32]) {
    tag(out, field, WT_LEN);
    let len: usize = vals.iter().map(|v| varint_len(*v)).sum();
    write_varint(out, len as u64);
    out.reserve(len);
    for v in vals {
        write_varint(out, *v as u64);
    }
}

/// Key for deduplicating values in the layer's value table.
#[derive(PartialEq, Eq, Hash)]
enum ValueKey<'a> {
    S(&'a str),
    I(i64),
    D(u64),
    B(bool),
}

fn value_key(v: &Value) -> ValueKey<'_> {
    match v {
        Value::String(s) => ValueKey::S(s),
        Value::Int(i) => ValueKey::I(*i),
        Value::Double(d) => ValueKey::D(d.to_bits()),
        Value::Bool(b) => ValueKey::B(*b),
    }
}

fn encode_value(out: &mut Vec<u8>, v: &Value) {
    out.clear();
    match v {
        Value::String(s) => len_field(out, 1, s.as_bytes()),
        Value::Double(d) => {
            tag(out, 3, WT_FIXED64);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Value::Int(i) if *i >= 0 => {
            tag(out, 5, WT_VARINT);
            write_varint(out, *i as u64);
        }
        Value::Int(i) => {
            tag(out, 6, WT_VARINT);
            write_varint(out, zigzag(*i));
        }
        Value::Bool(b) => {
            tag(out, 7, WT_VARINT);
            out.push(*b as u8);
        }
    }
}

fn command(id: u32, count: u32) -> u32 {
    (id & 7) | (count << 3)
}

fn zz(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

struct Cursor {
    x: i32,
    y: i32,
}

impl Cursor {
    fn to(&mut self, out: &mut Vec<u32>, p: IPoint) {
        out.push(zz(p[0] - self.x));
        out.push(zz(p[1] - self.y));
        self.x = p[0];
        self.y = p[1];
    }
}

/// Encodes a geometry as MVT commands. Exterior rings are made clockwise (positive area) and
/// holes counterclockwise.
pub fn encode_geometry(g: &TileGeometry) -> Vec<u32> {
    let mut out = Vec::new();
    encode_geometry_into(g, &mut out);
    out
}

/// [`encode_geometry`] reusing the output buffer (`out` is cleared first).
fn encode_geometry_into(g: &TileGeometry, out: &mut Vec<u32>) {
    out.clear();
    let mut c = Cursor { x: 0, y: 0 };
    match g {
        TileGeometry::Point(ps) => {
            if ps.is_empty() {
                return;
            }
            out.push(command(1, ps.len() as u32));
            for p in ps {
                c.to(out, *p);
            }
        }
        TileGeometry::Line(ls) => {
            for l in ls.iter().filter(|l| l.len() >= 2) {
                out.push(command(1, 1));
                c.to(out, l[0]);
                out.push(command(2, (l.len() - 1) as u32));
                for p in &l[1..] {
                    c.to(out, *p);
                }
            }
        }
        TileGeometry::Polygon(ps) => {
            for poly in ps {
                for (i, ring) in poly.iter().enumerate() {
                    if ring.len() < 4 {
                        continue;
                    }
                    let area = ring_area2(ring);
                    let want_positive = i == 0;
                    let open = &ring[..ring.len() - 1];
                    let n = open.len();
                    // Wrong winding: read the ring backwards, excluding the closing point.
                    let at = |j: usize| {
                        if (area > 0) == want_positive {
                            open[j]
                        } else {
                            open[n - 1 - j]
                        }
                    };
                    out.push(command(1, 1));
                    c.to(out, at(0));
                    out.push(command(2, (n - 1) as u32));
                    for j in 1..n {
                        c.to(out, at(j));
                    }
                    out.push(command(7, 1));
                }
            }
        }
    }
}

/// Encodes one layer.
pub fn encode_layer(name: &str, features: &[TileFeature]) -> Vec<u8> {
    encode_layer_with_extent(name, features, EXTENT)
}

/// Scales coordinates by `extent / 4096` and rounds (merges repeated points, drops degenerate
/// lines and rings).
fn rescale(g: &TileGeometry, extent: u32) -> TileGeometry {
    let k = extent as f64 / EXTENT as f64;
    let p = |q: &[i32; 2]| {
        [
            (q[0] as f64 * k).round() as i32,
            (q[1] as f64 * k).round() as i32,
        ]
    };
    let path = |l: &Vec<[i32; 2]>| {
        let mut out: Vec<[i32; 2]> = Vec::with_capacity(l.len());
        for q in l {
            let q = p(q);
            if out.last() != Some(&q) {
                out.push(q);
            }
        }
        out
    };
    match g {
        TileGeometry::Point(ps) => TileGeometry::Point(ps.iter().map(p).collect()),
        TileGeometry::Line(ls) => {
            TileGeometry::Line(ls.iter().map(path).filter(|l| l.len() >= 2).collect())
        }
        TileGeometry::Polygon(ps) => TileGeometry::Polygon(
            ps.iter()
                .filter_map(|poly| {
                    let mut rings = Vec::with_capacity(poly.len());
                    for (i, r) in poly.iter().enumerate() {
                        let r = path(r);
                        if r.len() >= 4 && crate::geom::ring_area2(&r) != 0 {
                            rings.push(r);
                        } else if i == 0 {
                            return None;
                        }
                    }
                    Some(rings)
                })
                .collect(),
        ),
    }
}

/// Encodes one layer with the given extent (input coordinates are in 4096 units).
pub fn encode_layer_with_extent(name: &str, features: &[TileFeature], extent: u32) -> Vec<u8> {
    let mut scratch = EncodeScratch::default();
    encode_layer_with_extent_into(name, features, extent, &mut scratch);
    scratch.layer
}

#[derive(Default)]
struct EncodeScratch {
    fbuf: Vec<u8>,
    geom: Vec<u32>,
    tags: Vec<u32>,
    /// The layer currently being encoded (reused across layers).
    layer: Vec<u8>,
}

/// Encodes one layer into `scratch.layer`.
fn encode_layer_with_extent_into(
    name: &str,
    features: &[TileFeature],
    extent: u32,
    scratch: &mut EncodeScratch,
) {
    if extent != EXTENT {
        let scaled: Vec<ScaledFeature<'_>> = features
            .iter()
            .map(|f| ScaledFeature {
                id: f.id,
                attrs: &f.attrs,
                geometry: rescale(&f.geometry, extent),
            })
            .collect();
        encode_layer_inner(name, &scaled, scratch);
        // Overwrite the trailing extent value.
        let tail = {
            let mut t = Vec::new();
            tag(&mut t, 5, WT_VARINT);
            write_varint(&mut t, EXTENT as u64);
            t
        };
        scratch.layer.truncate(scratch.layer.len() - tail.len());
        tag(&mut scratch.layer, 5, WT_VARINT);
        write_varint(&mut scratch.layer, extent as u64);
        return;
    }
    encode_layer_inner(name, features, scratch);
}

trait FeatureView {
    fn id(&self) -> u64;
    fn attrs(&self) -> &[(String, Value)];
    fn geometry(&self) -> &TileGeometry;
}

impl FeatureView for TileFeature {
    fn id(&self) -> u64 {
        self.id
    }
    fn attrs(&self) -> &[(String, Value)] {
        &self.attrs
    }
    fn geometry(&self) -> &TileGeometry {
        &self.geometry
    }
}

struct ScaledFeature<'a> {
    id: u64,
    attrs: &'a [(String, Value)],
    geometry: TileGeometry,
}

impl FeatureView for ScaledFeature<'_> {
    fn id(&self) -> u64 {
        self.id
    }
    fn attrs(&self) -> &[(String, Value)] {
        self.attrs
    }
    fn geometry(&self) -> &TileGeometry {
        &self.geometry
    }
}

fn encode_layer_inner<F: FeatureView>(name: &str, features: &[F], scratch: &mut EncodeScratch) {
    let EncodeScratch {
        fbuf,
        geom,
        tags,
        layer,
    } = scratch;
    layer.clear();
    tag(layer, 15, WT_VARINT);
    write_varint(layer, 2);
    len_field(layer, 1, name.as_bytes());

    // Attributes per layer are few, but values can be many (names, IDs). Reserve room up front so
    // large layers do not rehash their way up.
    let mut keys: Vec<&str> = Vec::with_capacity(features.len().min(16));
    let mut key_index: HashMap<&str, u32> =
        HashMap::with_capacity_and_hasher(features.len().min(16), Default::default());
    let mut values: Vec<&Value> = Vec::with_capacity(features.len().min(256));
    let mut value_index: HashMap<ValueKey, u32> =
        HashMap::with_capacity_and_hasher(features.len().min(256), Default::default());
    for f in features {
        encode_geometry_into(f.geometry(), geom);
        if geom.is_empty() {
            continue;
        }
        tags.clear();
        for (k, v) in f.attrs() {
            let ki = *key_index.entry(k.as_str()).or_insert_with(|| {
                keys.push(k.as_str());
                (keys.len() - 1) as u32
            });
            let vi = *value_index.entry(value_key(v)).or_insert_with(|| {
                values.push(v);
                (values.len() - 1) as u32
            });
            tags.push(ki);
            tags.push(vi);
        }
        fbuf.clear();
        if f.id() != crate::feature::NO_ID {
            tag(fbuf, 1, WT_VARINT);
            write_varint(fbuf, f.id());
        }
        if !tags.is_empty() {
            packed(fbuf, 2, tags);
        }
        tag(fbuf, 3, WT_VARINT);
        write_varint(fbuf, f.geometry().geometry_type() as u64);
        packed(fbuf, 4, geom);
        len_field(layer, 2, fbuf);
    }
    for k in keys {
        len_field(layer, 3, k.as_bytes());
    }
    for v in values {
        encode_value(fbuf, v);
        len_field(layer, 4, fbuf);
    }
    tag(layer, 5, WT_VARINT);
    write_varint(layer, EXTENT as u64);
}

/// Builds a tile from (layer name, features) pairs, skipping empty layers.
pub fn encode_tile<'a>(layers: impl IntoIterator<Item = (&'a str, &'a [TileFeature])>) -> Vec<u8> {
    encode_tile_with_extent(layers.into_iter().map(|(n, f)| (n, f, EXTENT)))
}

/// Builds a tile from (layer name, features, extent) tuples, skipping empty layers.
pub fn encode_tile_with_extent<'a>(
    layers: impl IntoIterator<Item = (&'a str, &'a [TileFeature], u32)>,
) -> Vec<u8> {
    let mut tile = Vec::new();
    let mut scratch = EncodeScratch::default();
    for (name, features, extent) in layers {
        if features.is_empty() {
            continue;
        }
        encode_layer_with_extent_into(name, features, extent, &mut scratch);
        len_field(&mut tile, 3, &scratch.layer);
    }
    tile
}

// ---- Decoding (for inspection and tests) ----

/// A decoded layer.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedLayer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<DecodedFeature>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFeature {
    pub id: Option<u64>,
    pub attrs: Vec<(String, Value)>,
    pub geometry: TileGeometry,
}

fn skip(r: &mut Reader<'_>, wt: u8) -> Result<(), DecodeError> {
    match wt {
        WT_VARINT => {
            r.varint()?;
        }
        WT_FIXED64 => {
            r.bytes(8)?;
        }
        WT_LEN => {
            r.len_bytes()?;
        }
        WT_FIXED32 => {
            r.bytes(4)?;
        }
        _ => return Err(DecodeError::Invalid("wire type")),
    }
    Ok(())
}

fn fields<'a>(
    buf: &'a [u8],
    mut f: impl FnMut(u32, u8, &mut Reader<'a>) -> Result<bool, DecodeError>,
) -> Result<(), DecodeError> {
    let mut r = Reader::new(buf);
    while !r.is_empty() {
        let t = r.varint()?;
        let (field, wt) = ((t >> 3) as u32, (t & 7) as u8);
        if !f(field, wt, &mut r)? {
            skip(&mut r, wt)?;
        }
    }
    Ok(())
}

fn packed_u32(buf: &[u8]) -> Result<Vec<u32>, DecodeError> {
    let mut r = Reader::new(buf);
    let mut v = Vec::new();
    while !r.is_empty() {
        v.push(r.varint()? as u32);
    }
    Ok(v)
}

fn decode_value(buf: &[u8]) -> Result<Value, DecodeError> {
    let mut out = None;
    fields(buf, |field, _wt, r| {
        out = Some(match field {
            1 => Value::String(
                String::from_utf8(r.len_bytes()?.to_vec())
                    .map_err(|_| DecodeError::Invalid("utf8"))?,
            ),
            2 => Value::Double(f32::from_bits(r.fixed32()?) as f64),
            3 => Value::Double(f64::from_bits(r.fixed64()?)),
            4 => Value::Int(r.varint()? as i64),
            5 => Value::Int(r.varint()? as i64),
            6 => Value::Int(r.svarint()?),
            7 => Value::Bool(r.varint()? != 0),
            _ => return Ok(false),
        });
        Ok(true)
    })?;
    out.ok_or(DecodeError::Invalid("empty value"))
}

fn decode_geometry(gtype: u64, cmds: &[u32]) -> Result<TileGeometry, DecodeError> {
    let (mut x, mut y) = (0i32, 0i32);
    let mut parts: Vec<Vec<IPoint>> = Vec::new();
    let mut i = 0;
    let unzz = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
    while i < cmds.len() {
        let id = cmds[i] & 7;
        let count = cmds[i] >> 3;
        i += 1;
        match id {
            1 | 2 => {
                for _ in 0..count {
                    let (dx, dy) = (
                        *cmds.get(i).ok_or(DecodeError::Eof)?,
                        *cmds.get(i + 1).ok_or(DecodeError::Eof)?,
                    );
                    i += 2;
                    // Malformed tiles can make the accumulated coordinates leave i32; wrapping
                    // matches the two's-complement deltas and must not panic (debug builds).
                    x = x.wrapping_add(unzz(dx));
                    y = y.wrapping_add(unzz(dy));
                    if id == 1 {
                        parts.push(Vec::new());
                    }
                    parts
                        .last_mut()
                        .ok_or(DecodeError::Invalid("LineTo first"))?
                        .push([x, y]);
                }
            }
            7 => {
                let p = parts
                    .last_mut()
                    .ok_or(DecodeError::Invalid("ClosePath first"))?;
                p.push(p[0]);
            }
            _ => return Err(DecodeError::Invalid("command")),
        }
    }
    Ok(match gtype {
        1 => TileGeometry::Point(parts.into_iter().flatten().collect()),
        2 => TileGeometry::Line(parts),
        3 => {
            let mut polys: Vec<Vec<Vec<IPoint>>> = Vec::new();
            for ring in parts {
                if ring_area2(&ring) > 0 || polys.is_empty() {
                    polys.push(vec![ring]);
                } else {
                    polys.last_mut().unwrap().push(ring);
                }
            }
            TileGeometry::Polygon(polys)
        }
        _ => return Err(DecodeError::Invalid("geometry type")),
    })
}

/// Name and encoded size in bytes of each layer of a (gunzipped) tile, to find heavy layers.
pub fn layer_sizes(buf: &[u8]) -> Result<Vec<(String, usize)>, DecodeError> {
    let mut out = Vec::new();
    fields(buf, |field, _wt, r| {
        if field != 3 {
            return Ok(false);
        }
        let lb = r.len_bytes()?;
        let mut name = String::new();
        fields(lb, |field, _wt, r| {
            if field == 1 {
                name = String::from_utf8_lossy(r.len_bytes()?).into_owned();
                return Ok(true);
            }
            Ok(false)
        })?;
        out.push((name, lb.len()));
        Ok(true)
    })?;
    Ok(out)
}

pub fn decode_tile(buf: &[u8]) -> Result<Vec<DecodedLayer>, DecodeError> {
    let mut layers = Vec::new();
    fields(buf, |field, _wt, r| {
        if field != 3 {
            return Ok(false);
        }
        let lb = r.len_bytes()?;
        let mut name = String::new();
        let mut extent = 4096;
        let mut keys = Vec::new();
        let mut values = Vec::new();
        let mut raw_features = Vec::new();
        fields(lb, |field, _wt, r| {
            match field {
                1 => name = String::from_utf8_lossy(r.len_bytes()?).into_owned(),
                2 => raw_features.push(r.len_bytes()?),
                3 => keys.push(String::from_utf8_lossy(r.len_bytes()?).into_owned()),
                4 => values.push(decode_value(r.len_bytes()?)?),
                5 => extent = r.varint()? as u32,
                _ => return Ok(false),
            }
            Ok(true)
        })?;
        let mut features = Vec::new();
        for fb in raw_features {
            let mut id = None;
            let mut tags = Vec::new();
            let mut gtype = 0;
            let mut geom = Vec::new();
            fields(fb, |field, _wt, r| {
                match field {
                    1 => id = Some(r.varint()?),
                    2 => tags = packed_u32(r.len_bytes()?)?,
                    3 => gtype = r.varint()?,
                    4 => geom = packed_u32(r.len_bytes()?)?,
                    _ => return Ok(false),
                }
                Ok(true)
            })?;
            let mut attrs = Vec::new();
            for kv in tags.chunks(2) {
                let k = keys
                    .get(kv[0] as usize)
                    .ok_or(DecodeError::Invalid("key index"))?;
                let v = values
                    .get(*kv.get(1).ok_or(DecodeError::Eof)? as usize)
                    .ok_or(DecodeError::Invalid("value index"))?;
                attrs.push((k.clone(), v.clone()));
            }
            features.push(DecodedFeature {
                id,
                attrs,
                geometry: decode_geometry(gtype, &geom)?,
            });
        }
        layers.push(DecodedLayer {
            name,
            extent,
            features,
        });
        Ok(true)
    })?;
    Ok(layers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_with_a_smaller_extent() {
        let f = TileFeature {
            id: 7,
            sort_key: 0,
            attrs: vec![],
            geometry: TileGeometry::Line(vec![vec![[0, 0], [4096, 2048], [4097, 2049]]]),
        };
        let t = encode_tile_with_extent([("roads", &[f][..], 512)]);
        let d = decode_tile(&t).unwrap();
        assert_eq!(d[0].extent, 512);
        assert_eq!(
            d[0].features[0].geometry,
            TileGeometry::Line(vec![vec![[0, 0], [512, 256]]])
        );
    }

    #[test]
    fn overflowing_geometry_deltas_do_not_panic() {
        let mut fbuf = Vec::new();
        tag(&mut fbuf, 3, WT_VARINT);
        write_varint(&mut fbuf, 1);
        let geom = [command(1, 1), zz(i32::MAX), 0, command(1, 1), zz(1), 0];
        packed(&mut fbuf, 4, &geom);
        let mut layer = Vec::new();
        tag(&mut layer, 15, WT_VARINT);
        write_varint(&mut layer, 2);
        len_field(&mut layer, 1, b"l");
        len_field(&mut layer, 2, &fbuf);
        tag(&mut layer, 5, WT_VARINT);
        write_varint(&mut layer, EXTENT as u64);
        let mut tile = Vec::new();
        len_field(&mut tile, 3, &layer);
        let decoded = decode_tile(&tile).unwrap();
        assert_eq!(
            decoded[0].features[0].geometry,
            TileGeometry::Point(vec![[i32::MAX, 0], [i32::MIN, 0]])
        );
    }

    #[test]
    fn varint_len_matches_encoding() {
        for v in [
            0u32,
            1,
            127,
            128,
            16383,
            16384,
            (1 << 21) - 1,
            1 << 21,
            (1 << 28) - 1,
            1 << 28,
            u32::MAX,
        ] {
            let mut b = Vec::new();
            write_varint(&mut b, v as u64);
            assert_eq!(varint_len(v), b.len(), "{v}");
        }
    }

    #[test]
    fn spec_examples() {
        // Examples from MVT spec 4.3.5.
        let p = TileGeometry::Point(vec![[25, 17]]);
        assert_eq!(encode_geometry(&p), vec![9, 50, 34]);
        let l = TileGeometry::Line(vec![vec![[2, 2], [2, 10], [10, 10]]]);
        assert_eq!(encode_geometry(&l), vec![9, 4, 4, 18, 0, 16, 16, 0]);
        let poly = TileGeometry::Polygon(vec![vec![vec![[3, 6], [8, 12], [20, 34], [3, 6]]]]);
        assert_eq!(
            encode_geometry(&poly),
            vec![9, 6, 12, 18, 10, 12, 24, 44, 15]
        );
    }

    #[test]
    fn winding_is_fixed() {
        // A counterclockwise exterior ring is made clockwise.
        let ccw = vec![[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]];
        assert!(ring_area2(&ccw) < 0);
        let g = TileGeometry::Polygon(vec![vec![ccw]]);
        let tile = encode_tile([(
            "a",
            &[TileFeature {
                id: 1,
                sort_key: 0,
                attrs: vec![],
                geometry: g,
            }][..],
        )]);
        let d = decode_tile(&tile).unwrap();
        let TileGeometry::Polygon(ps) = &d[0].features[0].geometry else {
            panic!()
        };
        assert!(ring_area2(&ps[0][0]) > 0);
    }

    #[test]
    fn roundtrip() {
        let features = [
            TileFeature {
                id: 1232,
                sort_key: 0,
                attrs: vec![
                    ("class".into(), Value::String("primary".into())),
                    ("layer".into(), Value::Int(-1)),
                    ("oneway".into(), Value::Bool(true)),
                ],
                geometry: TileGeometry::Line(vec![
                    vec![[0, 0], [100, 100]],
                    vec![[-10, 5], [4100, 7]],
                ]),
            },
            TileFeature {
                id: 11,
                sort_key: 0,
                attrs: vec![
                    ("class".into(), Value::String("primary".into())),
                    ("w".into(), Value::Double(2.5)),
                ],
                geometry: TileGeometry::Point(vec![[1, 2], [3, 4]]),
            },
        ];
        let tile = encode_tile([("transportation", &features[..])]);
        let d = decode_tile(&tile).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].name, "transportation");
        assert_eq!(d[0].extent, 4096);
        for (a, b) in features.iter().zip(&d[0].features) {
            assert_eq!(Some(a.id), b.id);
            assert_eq!(a.attrs, b.attrs);
            assert_eq!(a.geometry, b.geometry);
        }
    }
}
