//! Records fed to the external sort (one feature per tile).
//!
//! Key: (tile ID, layer index and sort order, feature ID). Value: attributes and geometry
//! in integer tile coordinates. Sorting by key groups each tile's features in layer and
//! sort order.
//!
//! A value may end with a varint patch tag (bit `i`: plugin `i` may patch the feature, see
//! [`crate::plugin::Plugin::patch_targets`]). Untagged records have no trailing bytes, so builds
//! without patches write the same records as before.

use crate::feature::{LayerId, TileFeature, Value};
use crate::geom::{IPoint, TileGeometry};
use crate::varint::{DecodeError, Reader, write_varint, zigzag};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct SortKey {
    pub tile: u64,
    /// Upper 32 bits: layer index; lower 32 bits: sort order (sign-flipped sort_key).
    pub order: u64,
    pub id: u64,
}

impl SortKey {
    pub const BYTES: usize = 24;

    pub fn new(tile: u64, layer: LayerId, sort_key: i32, id: u64) -> Self {
        let order = ((layer as u64) << 32) | ((sort_key as u32) ^ 0x8000_0000) as u64;
        Self { tile, order, id }
    }

    pub fn layer(&self) -> LayerId {
        (self.order >> 32) as LayerId
    }

    pub fn sort_key(&self) -> i32 {
        ((self.order as u32) ^ 0x8000_0000) as i32
    }

    pub fn to_bytes(self) -> [u8; Self::BYTES] {
        let mut b = [0u8; Self::BYTES];
        b[0..8].copy_from_slice(&self.tile.to_le_bytes());
        b[8..16].copy_from_slice(&self.order.to_le_bytes());
        b[16..24].copy_from_slice(&self.id.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8; Self::BYTES]) -> Self {
        Self {
            tile: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            order: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            id: u64::from_le_bytes(b[16..24].try_into().unwrap()),
        }
    }
}

const V_STRING: u8 = 0;
const V_INT: u8 = 1;
const V_DOUBLE: u8 = 2;
const V_TRUE: u8 = 3;
const V_FALSE: u8 = 4;

/// Encodes attributes (reused across all tiles of the same zoom).
pub fn encode_attrs<'a>(
    out: &mut Vec<u8>,
    attrs: impl ExactSizeIterator<Item = (&'a str, &'a Value)>,
) {
    encode_attrs_len(out, attrs.len(), attrs);
}

/// Like [`encode_attrs`], with the attribute count passed separately (for iterators that are not
/// `ExactSizeIterator`, e.g. filtered attributes).
pub fn encode_attrs_len<'a>(
    out: &mut Vec<u8>,
    len: usize,
    attrs: impl Iterator<Item = (&'a str, &'a Value)>,
) {
    write_varint(out, len as u64);
    for (k, v) in attrs {
        write_varint(out, k.len() as u64);
        out.extend_from_slice(k.as_bytes());
        match v {
            Value::String(s) => {
                out.push(V_STRING);
                write_varint(out, s.len() as u64);
                out.extend_from_slice(s.as_bytes());
            }
            Value::Int(i) => {
                out.push(V_INT);
                write_varint(out, zigzag(*i));
            }
            Value::Double(d) => {
                out.push(V_DOUBLE);
                out.extend_from_slice(&d.to_le_bytes());
            }
            Value::Bool(true) => out.push(V_TRUE),
            Value::Bool(false) => out.push(V_FALSE),
        }
    }
}

fn write_points(out: &mut Vec<u8>, pts: &[IPoint]) {
    write_varint(out, pts.len() as u64);
    let (mut x, mut y) = (0i64, 0i64);
    for p in pts {
        write_varint(out, zigzag(p[0] as i64 - x));
        write_varint(out, zigzag(p[1] as i64 - y));
        x = p[0] as i64;
        y = p[1] as i64;
    }
}

pub fn encode_geometry(out: &mut Vec<u8>, g: &TileGeometry) {
    match g {
        TileGeometry::Point(ps) => {
            out.push(1);
            write_points(out, ps);
        }
        TileGeometry::Line(ls) => {
            out.push(2);
            write_varint(out, ls.len() as u64);
            for l in ls {
                write_points(out, l);
            }
        }
        TileGeometry::Polygon(ps) => {
            out.push(3);
            write_varint(out, ps.len() as u64);
            for p in ps {
                write_varint(out, p.len() as u64);
                for r in p {
                    write_points(out, r);
                }
            }
        }
    }
}

fn read_str(r: &mut Reader<'_>) -> Result<String, DecodeError> {
    let b = r.len_bytes()?;
    String::from_utf8(b.to_vec()).map_err(|_| DecodeError::Invalid("utf8"))
}

fn read_points(r: &mut Reader<'_>) -> Result<Vec<IPoint>, DecodeError> {
    let n = r.varint()? as usize;
    let mut pts = Vec::with_capacity(n.min(1 << 16));
    let (mut x, mut y) = (0i64, 0i64);
    for _ in 0..n {
        x += r.svarint()?;
        y += r.svarint()?;
        pts.push([x as i32, y as i32]);
    }
    Ok(pts)
}

/// Appends the patch tag (nothing for 0).
pub fn encode_patch_tag(out: &mut Vec<u8>, tag: u64) {
    if tag != 0 {
        write_varint(out, tag);
    }
}

/// Decodes a record value.
pub fn decode_feature(key: &SortKey, value: &[u8]) -> Result<TileFeature, DecodeError> {
    decode_tagged_feature(key, value).map(|(f, _)| f)
}

/// Decodes a record value and its patch tag (0 if untagged).
pub fn decode_tagged_feature(
    key: &SortKey,
    value: &[u8],
) -> Result<(TileFeature, u64), DecodeError> {
    let mut r = Reader::new(value);
    let n = r.varint()? as usize;
    let mut attrs = Vec::with_capacity(n);
    for _ in 0..n {
        let k = read_str(&mut r)?;
        let v = match r.u8()? {
            V_STRING => Value::String(read_str(&mut r)?),
            V_INT => Value::Int(r.svarint()?),
            V_DOUBLE => Value::Double(f64::from_bits(r.fixed64()?)),
            V_TRUE => Value::Bool(true),
            V_FALSE => Value::Bool(false),
            _ => return Err(DecodeError::Invalid("value type")),
        };
        attrs.push((k, v));
    }
    let geometry = match r.u8()? {
        1 => TileGeometry::Point(read_points(&mut r)?),
        2 => {
            let n = r.varint()? as usize;
            let mut ls = Vec::with_capacity(n);
            for _ in 0..n {
                ls.push(read_points(&mut r)?);
            }
            TileGeometry::Line(ls)
        }
        3 => {
            let n = r.varint()? as usize;
            let mut ps = Vec::with_capacity(n);
            for _ in 0..n {
                let nr = r.varint()? as usize;
                let mut rings = Vec::with_capacity(nr);
                for _ in 0..nr {
                    rings.push(read_points(&mut r)?);
                }
                ps.push(rings);
            }
            TileGeometry::Polygon(ps)
        }
        _ => return Err(DecodeError::Invalid("geometry type")),
    };
    let tag = if r.is_empty() { 0 } else { r.varint()? };
    Ok((
        TileFeature {
            id: key.id,
            sort_key: key.sort_key(),
            attrs,
            geometry,
        },
        tag,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_order() {
        let a = SortKey::new(5, 0, 100, 1);
        let b = SortKey::new(5, 0, -100, 1);
        let c = SortKey::new(5, 1, -1000, 0);
        let d = SortKey::new(6, 0, 0, 0);
        let mut v = vec![d, c, a, b];
        v.sort();
        assert_eq!(v, vec![b, a, c, d]);
        assert_eq!(a.layer(), 0);
        assert_eq!(c.layer(), 1);
        assert_eq!(b.sort_key(), -100);
        assert_eq!(SortKey::from_bytes(&c.to_bytes()), c);
    }

    #[test]
    fn feature_roundtrip() {
        let attrs = vec![
            ("name".to_string(), Value::String("札幌".into())),
            ("lanes".to_string(), Value::Int(-2)),
            ("w".to_string(), Value::Double(1.5)),
            ("oneway".to_string(), Value::Bool(true)),
        ];
        let geometry = TileGeometry::Polygon(vec![vec![
            vec![[0, 0], [10, 0], [10, 10], [0, 0]],
            vec![[2, 2], [3, 2], [3, 3], [2, 2]],
        ]]);
        let mut buf = Vec::new();
        encode_attrs(&mut buf, attrs.iter().map(|(k, v)| (k.as_str(), v)));
        encode_geometry(&mut buf, &geometry);
        let key = SortKey::new(1, 2, 3, 42);
        let f = decode_feature(&key, &buf).unwrap();
        assert_eq!(f.attrs, attrs);
        assert_eq!(f.geometry, geometry);
        assert_eq!(f.id, 42);
        assert_eq!(f.sort_key, 3);
        assert_eq!(decode_tagged_feature(&key, &buf).unwrap().1, 0);
        let untagged = buf.clone();
        encode_patch_tag(&mut buf, 0);
        assert_eq!(buf, untagged);
        encode_patch_tag(&mut buf, 0b101);
        let (g, tag) = decode_tagged_feature(&key, &buf).unwrap();
        assert_eq!(g, f);
        assert_eq!(tag, 0b101);
    }
}
