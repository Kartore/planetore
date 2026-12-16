//! Reorders features in a tile (draw order) by attribute value or size (tippecanoe's
//! `--order-by` / `--order-descending-by` / `--order-smallest-first` / `--order-largest-first`).

use std::cmp::Ordering;

use crate::feature::{TileFeature, Value};
use crate::geom::TileGeometry;

/// Sort key.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderKey {
    /// By attribute value (numbers numerically, strings lexically, numbers first; features without
    /// the value last).
    Attribute { name: String, descending: bool },
    /// By size (length for lines, area for polygons, 0 for points).
    Size { descending: bool },
}

/// Stable sort by `keys` in order; ties keep the current (`sort_key`) order.
pub fn order_features(features: &mut [TileFeature], keys: &[OrderKey]) {
    if keys.is_empty() {
        return;
    }
    let needs_size = keys.iter().any(|k| matches!(k, OrderKey::Size { .. }));
    let mut tagged: Vec<(f64, TileFeature)> = features
        .iter_mut()
        .map(|f| {
            let size = if needs_size {
                feature_size(&f.geometry)
            } else {
                0.0
            };
            (size, std::mem::replace(f, placeholder()))
        })
        .collect();
    tagged.sort_by(|(sa, a), (sb, b)| {
        for k in keys {
            let o = match k {
                OrderKey::Attribute { name, descending } => {
                    let (va, vb) = (attr(a, name), attr(b, name));
                    match (va, vb) {
                        (None, None) => Ordering::Equal,
                        // Missing values go last regardless of direction.
                        (None, Some(_)) => Ordering::Greater,
                        (Some(_), None) => Ordering::Less,
                        (Some(x), Some(y)) => {
                            let o = compare(x, y);
                            if *descending { o.reverse() } else { o }
                        }
                    }
                }
                OrderKey::Size { descending } => {
                    let o = sa.total_cmp(sb);
                    if *descending { o.reverse() } else { o }
                }
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
    for (f, (_, t)) in features.iter_mut().zip(tagged) {
        *f = t;
    }
}

fn placeholder() -> TileFeature {
    TileFeature {
        id: 0,
        sort_key: 0,
        attrs: Vec::new(),
        geometry: TileGeometry::Point(Vec::new()),
    }
}

pub(crate) fn attr<'a>(f: &'a TileFeature, name: &str) -> Option<&'a Value> {
    f.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

pub(crate) fn compare(a: &Value, b: &Value) -> Ordering {
    let num = |v: &Value| match v {
        Value::Int(i) => Some(*i as f64),
        Value::Double(d) => Some(*d),
        Value::Bool(b) => Some(*b as u8 as f64),
        Value::String(_) => None,
    };
    match (num(a), num(b), a, b) {
        (Some(x), Some(y), _, _) => x.total_cmp(&y),
        (Some(_), None, _, _) => Ordering::Less,
        (None, Some(_), _, _) => Ordering::Greater,
        (None, None, Value::String(x), Value::String(y)) => x.cmp(y),
        _ => Ordering::Equal,
    }
}

/// Feature size in tile coordinates (length for lines, area for polygons, 0 for points).
pub fn feature_size(g: &TileGeometry) -> f64 {
    match g {
        TileGeometry::Point(_) => 0.0,
        TileGeometry::Line(lines) => lines
            .iter()
            .flat_map(|l| l.windows(2))
            .map(|w| {
                let dx = (w[1][0] - w[0][0]) as f64;
                let dy = (w[1][1] - w[0][1]) as f64;
                dx.hypot(dy)
            })
            .sum(),
        TileGeometry::Polygon(polys) => polys
            .iter()
            .map(|rings| rings.iter().map(|r| ring_area(r)).sum::<f64>().abs())
            .sum(),
    }
}

fn ring_area(r: &[[i32; 2]]) -> f64 {
    r.windows(2)
        .map(|w| w[0][0] as f64 * w[1][1] as f64 - w[1][0] as f64 * w[0][1] as f64)
        .sum::<f64>()
        / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: u64, attrs: Vec<(&str, Value)>, size: i32) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            geometry: TileGeometry::Line(vec![vec![[0, 0], [size, 0]]]),
        }
    }

    fn ids(fs: &[TileFeature]) -> Vec<u64> {
        fs.iter().map(|f| f.id).collect()
    }

    #[test]
    fn orders_by_attribute_then_size() {
        let mut fs = vec![
            f(1, vec![("rank", Value::Int(3))], 10),
            f(2, vec![("rank", Value::String("a".into()))], 10),
            f(3, vec![], 10),
            f(4, vec![("rank", Value::Double(1.5))], 5),
            f(5, vec![("rank", Value::Double(1.5))], 50),
        ];
        let mut a = fs.clone();
        order_features(
            &mut a,
            &[OrderKey::Attribute {
                name: "rank".into(),
                descending: false,
            }],
        );
        assert_eq!(
            ids(&a),
            [4, 5, 1, 2, 3],
            "numbers, then strings, then no value; ties stay"
        );
        order_features(
            &mut fs,
            &[
                OrderKey::Attribute {
                    name: "rank".into(),
                    descending: true,
                },
                OrderKey::Size { descending: true },
            ],
        );
        assert_eq!(ids(&fs), [2, 1, 5, 4, 3]);
        order_features(&mut fs, &[OrderKey::Size { descending: false }]);
        assert_eq!(ids(&fs)[0], 4);
    }
}
