//! Limiting features per tile, removing polygons that cover the tile (`remove_filled`), and
//! capping layer size (`max_size`).

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::TileCoord;
use crate::feature::TileFeature;
use crate::geom::{EXTENT, TileGeometry};
use crate::order::{attr, compare};

/// How to limit the number of features.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LimitKind {
    /// Keep this many in the tile (and buffer).
    Count(usize),
    /// Keep one per region of a `side` x `side` grid over the tile.
    Regions(u32),
}

impl LimitKind {
    /// Rounds a region count (1, 4, 16, ..., 16384) to the nearest power of 4.
    pub fn regions(count: f64) -> Self {
        let k = (count.max(1.0).log(4.0)).round().clamp(0.0, 7.0) as u32;
        LimitKind::Regions(1 << k)
    }
}

/// Feature position (its first point).
fn first_point(g: &TileGeometry) -> Option<[i32; 2]> {
    match g {
        TileGeometry::Point(ps) => ps.first().copied(),
        TileGeometry::Line(ls) => ls.first().and_then(|l| l.first().copied()),
        TileGeometry::Polygon(ps) => ps
            .first()
            .and_then(|p| p.first())
            .and_then(|r| r.first().copied()),
    }
}

/// Sorts features where `applies` holds by attribute `by` ascending (descending if `highest`;
/// missing values last) and keeps as many as `kind` allows. Other features and order are untouched.
pub fn limit_features(
    tile: TileCoord,
    features: &mut Vec<TileFeature>,
    applies: impl Fn(&TileFeature) -> bool,
    kind: LimitKind,
    by: &str,
    highest: bool,
) {
    let mut cand: Vec<usize> = (0..features.len())
        .filter(|&i| applies(&features[i]))
        .collect();
    cand.sort_by(|&a, &b| {
        match (attr(&features[a], by), attr(&features[b], by)) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => {
                let o = compare(x, y);
                if highest { o.reverse() } else { o }
            }
        }
        .then(a.cmp(&b))
    });
    let mut keep = vec![true; features.len()];
    match kind {
        LimitKind::Count(n) => {
            for &i in cand.iter().skip(n) {
                keep[i] = false;
            }
        }
        LimitKind::Regions(side) => {
            let size_px = 256.0 / side as f64;
            let mut seen: HashMap<u64, ()> = HashMap::new();
            for &i in &cand {
                let Some(p) = first_point(&features[i].geometry) else {
                    keep[i] = false;
                    continue;
                };
                let cell = crate::label::grid_cell(tile, p, size_px);
                if seen.insert(cell, ()).is_some() {
                    keep[i] = false;
                }
            }
        }
    }
    let mut i = 0;
    features.retain(|_| {
        i += 1;
        keep[i - 1]
    });
}

/// Whether this is a polygon covering the whole tile (one hole-free rectangle containing it).
pub fn is_filled(g: &TileGeometry) -> bool {
    let TileGeometry::Polygon(ps) = g else {
        return false;
    };
    let [p] = ps.as_slice() else {
        return false;
    };
    let [ring] = p.as_slice() else {
        return false;
    };
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for q in ring {
        x0 = x0.min(q[0]);
        y0 = y0.min(q[1]);
        x1 = x1.max(q[0]);
        y1 = y1.max(q[1]);
    }
    let e = EXTENT as i32;
    if x0 > 0 || y0 > 0 || x1 < e || y1 < e {
        return false;
    }
    // Every point is a bbox corner and all four corners appear (a rectangle).
    ring.iter()
        .all(|q| (q[0] == x0 || q[0] == x1) && (q[1] == y0 || q[1] == y1))
        && [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
            .iter()
            .all(|c| ring.contains(c))
}

/// If the layer's MVT encoding exceeds `max_bytes`, drops features from the end until it fits.
/// Returns the number dropped.
pub fn fit_layer_size(name: &str, features: &mut Vec<TileFeature>, max_bytes: usize) -> usize {
    let size = |n: usize, fs: &[TileFeature]| crate::mvt::encode_layer(name, &fs[..n]).len();
    let total = features.len();
    if total == 0 || size(total, features) <= max_bytes {
        return 0;
    }
    // Binary search for the largest count that fits.
    let (mut lo, mut hi) = (0usize, total);
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if size(mid, features) <= max_bytes {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    features.truncate(lo);
    total - lo
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::Value;

    fn pt(id: u64, x: i32, y: i32, rank: i64) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("rank".into(), Value::Int(rank))],
            geometry: TileGeometry::Point(vec![[x, y]]),
        }
    }

    #[test]
    fn limits_by_count_and_region() {
        let tile = TileCoord { z: 5, x: 3, y: 4 };
        let mk = || {
            vec![
                pt(1, 100, 100, 3),
                pt(2, 200, 100, 1),
                pt(3, 3000, 3000, 2),
                pt(4, 3100, 3000, 5),
            ]
        };
        let ids = |fs: &[TileFeature]| fs.iter().map(|f| f.id).collect::<Vec<_>>();
        let mut fs = mk();
        limit_features(tile, &mut fs, |_| true, LimitKind::Count(2), "rank", false);
        assert_eq!(ids(&fs), [2, 3]);
        let mut fs = mk();
        limit_features(tile, &mut fs, |_| true, LimitKind::Count(1), "rank", true);
        assert_eq!(ids(&fs), [4]);
        let mut fs = mk();
        limit_features(
            tile,
            &mut fs,
            |f| f.id != 4,
            LimitKind::Count(1),
            "rank",
            true,
        );
        assert_eq!(ids(&fs), [1, 4]);
        // Four regions: two points each in the top-left and bottom-right.
        let mut fs = mk();
        limit_features(
            tile,
            &mut fs,
            |_| true,
            LimitKind::regions(4.0),
            "rank",
            false,
        );
        assert_eq!(ids(&fs), [2, 3]);
        assert_eq!(LimitKind::regions(5.0), LimitKind::Regions(2));
        assert_eq!(LimitKind::regions(16384.0), LimitKind::Regions(128));
    }

    #[test]
    fn detects_filled_polygons() {
        let e = EXTENT as i32;
        let sq = |a: i32, b: i32| {
            TileGeometry::Polygon(vec![vec![vec![[a, a], [b, a], [b, b], [a, b], [a, a]]]])
        };
        assert!(is_filled(&sq(-64, e + 64)));
        assert!(is_filled(&sq(0, e)));
        assert!(!is_filled(&sq(10, e)));
        assert!(!is_filled(&TileGeometry::Polygon(vec![vec![vec![
            [-64, -64],
            [e + 64, -64],
            [e + 64, e + 64],
            [-64, -64]
        ]]])));
    }

    #[test]
    fn fits_layer_size() {
        let mut fs: Vec<TileFeature> = (0..100).map(|i| pt(i, i as i32, 0, 0)).collect();
        let full = crate::mvt::encode_layer("x", &fs).len();
        let n = fit_layer_size("x", &mut fs, full / 2);
        assert!(n > 0 && !fs.is_empty());
        assert!(crate::mvt::encode_layer("x", &fs).len() <= full / 2);
        assert_eq!(fs[0].id, 0);
    }
}
