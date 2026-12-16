//! Point clustering (similar to tippecanoe's `--cluster-distance`).
//!
//! In sort_key order, each point absorbs not-yet-clustered points within `distance_px` (on a
//! 256 px tile) and stores the count in an attribute. The cluster keeps the first point's position
//! and attributes (moving it to the centroid would shift it across tile edges).
//! Points inside the tile and buffer points are clustered separately. Each inside point lives in
//! exactly one tile, so the inside counts of a zoom sum to the original number of points (buffer
//! points only exist for the neighbours' rendering).

use std::collections::HashMap;

use crate::feature::{TileFeature, Value};
use crate::geom::{EXTENT, PX, TileGeometry};
use crate::tileid::TileCoord;

/// Clustering settings.
#[derive(Debug, Clone)]
pub struct ClusterOptions {
    /// Clustering distance in pixels on a 256 px tile.
    pub distance_px: f64,
    /// Attribute that receives the cluster size (not set on unclustered points).
    pub count: String,
    /// Attributes to aggregate over clustered points, with how to aggregate them.
    pub accumulate: Vec<(String, Accumulate)>,
}

/// How to aggregate values of clustered points (tippecanoe's `--accumulate-attribute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accumulate {
    /// Sum (numeric).
    Sum,
    /// Mean (numeric).
    Mean,
    /// Minimum (numeric).
    Min,
    /// Maximum (numeric).
    Max,
    /// Distinct values joined with commas, in order of appearance.
    Comma,
    /// Product (numeric).
    Product,
    /// Values concatenated without separator, in order (duplicates repeated).
    Concat,
    /// The first feature's value (omitted if it has none).
    Arbitrary,
    /// The first non-null value.
    ArbitraryNonNull,
}

impl Accumulate {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "sum" => Self::Sum,
            "mean" => Self::Mean,
            "min" => Self::Min,
            "max" => Self::Max,
            "comma" => Self::Comma,
            "product" => Self::Product,
            "concat" => Self::Concat,
            "arbitrary" => Self::Arbitrary,
            "arbitrary_non_null" | "arbitrary-non-null" => Self::ArbitraryNonNull,
            _ => return None,
        })
    }

    /// Aggregates per-feature values (`None` when the attribute is missing). `None` if nothing to
    /// aggregate.
    pub fn apply_opt<'a>(
        self,
        mut values: impl Iterator<Item = Option<&'a Value>>,
    ) -> Option<Value> {
        if self == Self::Arbitrary {
            return values.next().flatten().cloned();
        }
        self.apply(values.flatten())
    }

    /// Aggregates values. `None` if nothing to aggregate.
    fn apply<'a>(self, mut values: impl Iterator<Item = &'a Value>) -> Option<Value> {
        let text = |v: &Value| match v {
            Value::String(s) => s.clone(),
            Value::Int(i) => i.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
        };
        match self {
            Self::Arbitrary | Self::ArbitraryNonNull => return values.next().cloned(),
            Self::Concat => {
                let mut out = String::new();
                let mut any = false;
                for v in values {
                    out.push_str(&text(v));
                    any = true;
                }
                return any.then_some(Value::String(out));
            }
            _ => {}
        }
        if self == Self::Comma {
            let mut seen: Vec<String> = Vec::new();
            for v in values {
                let s = match v {
                    Value::String(s) => s.clone(),
                    Value::Int(i) => i.to_string(),
                    Value::Double(d) => d.to_string(),
                    Value::Bool(b) => b.to_string(),
                };
                if !seen.contains(&s) {
                    seen.push(s);
                }
            }
            return (!seen.is_empty()).then(|| Value::String(seen.join(",")));
        }
        // Stay integral if all inputs are integers (except for the mean).
        let (mut all_int, mut n) = (true, 0usize);
        let (mut isum, mut fsum) = (0i64, 0.0f64);
        let (mut iprod, mut fprod) = (1i64, 1.0f64);
        let (mut imin, mut imax) = (i64::MAX, i64::MIN);
        let (mut fmin, mut fmax) = (f64::INFINITY, f64::NEG_INFINITY);
        for v in values {
            let f = match v {
                Value::Int(i) => {
                    isum = isum.saturating_add(*i);
                    iprod = iprod.saturating_mul(*i);
                    imin = imin.min(*i);
                    imax = imax.max(*i);
                    *i as f64
                }
                Value::Double(d) => {
                    all_int = false;
                    *d
                }
                _ => continue,
            };
            n += 1;
            fsum += f;
            fprod *= f;
            fmin = fmin.min(f);
            fmax = fmax.max(f);
        }
        if n == 0 {
            return None;
        }
        Some(match (self, all_int) {
            (Self::Sum, true) => Value::Int(isum),
            (Self::Sum, false) => Value::Double(fsum),
            (Self::Mean, _) => Value::Double(fsum / n as f64),
            (Self::Min, true) => Value::Int(imin),
            (Self::Min, false) => Value::Double(fmin),
            (Self::Max, true) => Value::Int(imax),
            (Self::Max, false) => Value::Double(fmax),
            (Self::Product, true) => Value::Int(iprod),
            (Self::Product, false) => Value::Double(fprod),
            (Self::Comma | Self::Concat | Self::Arbitrary | Self::ArbitraryNonNull, _) => {
                unreachable!()
            }
        })
    }
}

/// Thins points packed closer than 1 px (on a 256 px tile) down to `n^(1/gamma)` per group of n
/// (tippecanoe's `-g` / `--gamma`; gamma 2 turns a group of 100 into 10). Points are sorted in
/// Morton order and a point within 1 px of the previous one joins its group; survivors are evenly
/// spaced within the group, so the result does not depend on input order. Multipoints count by
/// their first point. Returns the number dropped.
pub fn gamma_thin(features: &mut Vec<TileFeature>, gamma: f64) -> usize {
    if gamma <= 0.0 || !gamma.is_finite() {
        return 0;
    }
    let mut pts: Vec<(u64, [i32; 2], u64, usize)> = features
        .iter()
        .enumerate()
        .filter_map(|(i, f)| match &f.geometry {
            TileGeometry::Point(ps) => ps.first().map(|p| (morton_i(*p), *p, f.id, i)),
            _ => None,
        })
        .collect();
    pts.sort_unstable();
    let px2 = PX * PX;
    let mut drop = vec![false; features.len()];
    let mut dropped = 0;
    let mut start = 0;
    for k in 1..=pts.len() {
        let close = k < pts.len() && {
            let (a, b) = (pts[k - 1].1, pts[k].1);
            let (dx, dy) = ((a[0] - b[0]) as f64, (a[1] - b[1]) as f64);
            dx * dx + dy * dy < px2
        };
        if close {
            continue;
        }
        let n = k - start;
        if n > 1 {
            let keep = ((n as f64).powf(1.0 / gamma).ceil() as usize).clamp(1, n);
            let mut kept = vec![false; n];
            for j in 0..keep {
                kept[j * n / keep] = true;
            }
            for (j, k) in kept.iter().enumerate() {
                if !k {
                    drop[pts[start + j].3] = true;
                    dropped += 1;
                }
            }
        }
        start = k;
    }
    if dropped > 0 {
        let mut i = 0;
        features.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
    }
    dropped
}

fn morton_i(p: [i32; 2]) -> u64 {
    fn spread(v: u64) -> u64 {
        let mut v = v & 0xffff_ffff;
        v = (v | (v << 16)) & 0x0000_ffff_0000_ffff;
        v = (v | (v << 8)) & 0x00ff_00ff_00ff_00ff;
        v = (v | (v << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        v = (v | (v << 2)) & 0x3333_3333_3333_3333;
        v = (v | (v << 1)) & 0x5555_5555_5555_5555;
        v
    }
    let x = (p[0] as i64 + (1 << 31)) as u64;
    let y = (p[1] as i64 + (1 << 31)) as u64;
    spread(x) | (spread(y) << 1)
}

/// Stores in `attr` the number of points (including itself) within `radius_px` (on a 256 px tile)
/// of each point (tippecanoe's `--calculate-feature-density`). Only points in this tile and its
/// buffer are counted, so keep the radius at most the layer buffer for values to agree across tile
/// edges. Multipoints count by their first point, counting each of their points.
pub fn point_density(tile: TileCoord, radius_px: f64, attr: &str, features: &mut [TileFeature]) {
    if radius_px <= 0.0 {
        return;
    }
    let world = |p: [i32; 2]| -> [f64; 2] {
        [
            tile.x as f64 * 256.0 + p[0] as f64 / PX,
            tile.y as f64 * 256.0 + p[1] as f64 / PX,
        ]
    };
    let cell = |p: [f64; 2]| {
        (
            (p[0] / radius_px).floor() as i64,
            (p[1] / radius_px).floor() as i64,
        )
    };
    let mut grid: HashMap<(i64, i64), Vec<[f64; 2]>> = HashMap::new();
    for f in features.iter() {
        if let TileGeometry::Point(ps) = &f.geometry {
            for p in ps {
                let w = world(*p);
                grid.entry(cell(w)).or_default().push(w);
            }
        }
    }
    let r2 = radius_px * radius_px;
    for f in features.iter_mut() {
        let TileGeometry::Point(ps) = &f.geometry else {
            continue;
        };
        let Some(p) = ps.first() else {
            continue;
        };
        let w = world(*p);
        let (cx, cy) = cell(w);
        let mut n = 0i64;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for q in grid.get(&(cx + dx, cy + dy)).into_iter().flatten() {
                    let (ex, ey) = (q[0] - w[0], q[1] - w[1]);
                    if ex * ex + ey * ey <= r2 {
                        n += 1;
                    }
                }
            }
        }
        f.attrs.retain(|(k, _)| k != attr);
        f.attrs.push((attr.to_string(), Value::Int(n)));
    }
}

/// Clusters point features. Non-points and multipoints are left as is.
/// Returns how many features were removed.
pub fn cluster_points(
    tile: TileCoord,
    opts: &ClusterOptions,
    features: &mut Vec<TileFeature>,
) -> usize {
    let d = opts.distance_px;
    if d <= 0.0 {
        return 0;
    }
    // World coordinates of a point, in pixels.
    let world = |f: &TileFeature| -> Option<[f64; 2]> {
        match &f.geometry {
            TileGeometry::Point(ps) if ps.len() == 1 => Some([
                tile.x as f64 * 256.0 + ps[0][0] as f64 / PX,
                tile.y as f64 * 256.0 + ps[0][1] as f64 / PX,
            ]),
            _ => None,
        }
    };
    let pos: Vec<Option<[f64; 2]>> = features.iter().map(world).collect();
    let inside: Vec<bool> = features
        .iter()
        .map(|f| match &f.geometry {
            TileGeometry::Point(ps) if ps.len() == 1 => {
                let [x, y] = ps[0];
                (0..EXTENT as i32).contains(&x) && (0..EXTENT as i32).contains(&y)
            }
            _ => false,
        })
        .collect();
    let cell = |p: [f64; 2]| ((p[0] / d).floor() as i64, (p[1] / d).floor() as i64);
    let mut grid: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    for (i, p) in pos.iter().enumerate() {
        if let Some(p) = p {
            grid.entry(cell(*p)).or_default().push(i);
        }
    }
    let n = features.len();
    // taken: already absorbed into some cluster. members: points absorbed by each cluster head.
    let mut taken = vec![false; n];
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); n];
    let d2 = d * d;
    for i in 0..n {
        let Some(p) = pos[i] else { continue };
        if taken[i] {
            continue;
        }
        taken[i] = true;
        let (cx, cy) = cell(p);
        for gx in cx - 1..=cx + 1 {
            for gy in cy - 1..=cy + 1 {
                let Some(list) = grid.get(&(gx, gy)) else {
                    continue;
                };
                for &j in list {
                    if taken[j] || inside[j] != inside[i] {
                        continue;
                    }
                    let q = pos[j].unwrap();
                    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
                    if dx * dx + dy * dy <= d2 {
                        taken[j] = true;
                        members[i].push(j);
                    }
                }
            }
        }
    }
    let mut keep = vec![true; n];
    for i in 0..n {
        if members[i].is_empty() {
            continue;
        }
        for &j in &members[i] {
            keep[j] = false;
        }
        let count = members[i].len() + 1;
        let mut sums: Vec<(String, Value)> = Vec::new();
        for (key, how) in &opts.accumulate {
            let values = std::iter::once(&i).chain(&members[i]).map(|&k| {
                features[k]
                    .attrs
                    .iter()
                    .find(|(a, _)| a == key)
                    .map(|a| &a.1)
            });
            if let Some(v) = how.apply_opt(values) {
                sums.push((key.clone(), v));
            }
        }
        let f = &mut features[i];
        for (k, v) in sums
            .into_iter()
            .chain([(opts.count.clone(), Value::Int(count as i64))])
        {
            match f.attrs.iter_mut().find(|(a, _)| *a == k) {
                Some(a) => a.1 = v,
                None => f.attrs.push((k, v)),
            }
        }
    }
    let before = features.len();
    let mut it = keep.into_iter();
    features.retain(|_| it.next().unwrap());
    before - features.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: i32, y: i32, pop: i64) -> TileFeature {
        TileFeature {
            id: 0,
            sort_key: 0,
            attrs: vec![("pop".into(), Value::Int(pop))],
            geometry: TileGeometry::Point(vec![[x, y]]),
        }
    }

    #[test]
    fn gamma_thins_tight_clumps() {
        // A group of 100 points within 1 px, plus one distant point.
        let mut fs: Vec<TileFeature> = (0..100)
            .map(|i| point(1000 + i % 10, 1000 + i / 10, i as i64))
            .collect();
        fs.push(point(3000, 3000, 999));
        let dropped = gamma_thin(&mut fs, 2.0);
        assert_eq!(dropped, 90);
        assert_eq!(fs.len(), 11);
        let mut again = fs.clone();
        assert_eq!(gamma_thin(&mut again, 0.0), 0);
    }

    #[test]
    fn point_density_counts_neighbours() {
        let px = PX as i32;
        let tile = TileCoord { z: 5, x: 10, y: 12 };
        let mut fs = vec![
            point(10 * px, 10 * px, 1),
            point(12 * px, 10 * px, 2),
            point(10 * px, 15 * px, 3),
            point(200 * px, 200 * px, 4),
            // Buffer points are counted too.
            point(-2 * px, 10 * px, 5),
        ];
        point_density(tile, 13.0, "density", &mut fs);
        let d: Vec<Value> = fs
            .iter()
            .map(|f| {
                f.attrs
                    .iter()
                    .find(|(k, _)| k == "density")
                    .unwrap()
                    .1
                    .clone()
            })
            .collect();
        assert_eq!(
            d,
            [4, 3, 4, 1, 3].map(Value::Int).to_vec(),
            "radius 13 px (the edge counts)"
        );
    }

    #[test]
    fn nearby_points_become_one() {
        let px = PX as i32;
        let tile = TileCoord { z: 5, x: 10, y: 12 };
        let mut fs = vec![
            point(10 * px, 10 * px, 1),
            point(12 * px, 10 * px, 2),
            point(10 * px, 15 * px, 3),
            point(200 * px, 200 * px, 4),
            TileFeature {
                geometry: TileGeometry::Line(vec![vec![[0, 0], [px, px]]]),
                ..point(0, 0, 5)
            },
        ];
        let opts = ClusterOptions {
            distance_px: 8.0,
            count: "point_count".into(),
            accumulate: vec![("pop".into(), Accumulate::Sum)],
        };
        assert_eq!(cluster_points(tile, &opts, &mut fs), 2);
        assert_eq!(fs.len(), 3);
        // Count and sum go on the first point's position and attributes.
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Point(vec![[10 * px, 10 * px]])
        );
        assert_eq!(
            fs[0].attrs,
            vec![
                ("pop".to_string(), Value::Int(6)),
                ("point_count".to_string(), Value::Int(3))
            ]
        );
        assert_eq!(fs[1].attrs.len(), 1);
        assert!(matches!(fs[2].geometry, TileGeometry::Line(_)));
    }

    #[test]
    fn accumulate_kinds() {
        let ints = [Value::Int(3), Value::Int(1), Value::Int(2)];
        let mixed = [Value::Int(1), Value::Double(2.5), Value::from("x")];
        let ap = |a: Accumulate, vs: &[Value]| a.apply(vs.iter());
        let three = [Value::Int(2), Value::Int(3), Value::from("x")];
        assert_eq!(ap(Accumulate::Product, &three), Some(Value::Int(6)));
        assert_eq!(ap(Accumulate::Concat, &three), Some(Value::from("23x")));
        assert_eq!(
            Accumulate::ArbitraryNonNull.apply_opt([None, Some(&three[1])].into_iter()),
            Some(Value::Int(3))
        );
        assert_eq!(
            Accumulate::Arbitrary.apply_opt([None, Some(&three[1])].into_iter()),
            None
        );
        assert_eq!(ap(Accumulate::Sum, &ints), Some(Value::Int(6)));
        assert_eq!(ap(Accumulate::Mean, &ints), Some(Value::Double(2.0)));
        assert_eq!(ap(Accumulate::Min, &ints), Some(Value::Int(1)));
        assert_eq!(ap(Accumulate::Max, &ints), Some(Value::Int(3)));
        assert_eq!(ap(Accumulate::Sum, &mixed), Some(Value::Double(3.5)));
        assert_eq!(ap(Accumulate::Max, &mixed), Some(Value::Double(2.5)));
        assert_eq!(ap(Accumulate::Min, &[Value::from("x")]), None);
        assert_eq!(
            ap(
                Accumulate::Comma,
                &[Value::from("a"), Value::Int(1), Value::from("a")]
            ),
            Some(Value::from("a,1"))
        );
    }

    #[test]
    fn inside_and_buffer_points_stay_apart() {
        let px = PX as i32;
        let tile = TileCoord { z: 5, x: 10, y: 12 };
        let mut fs = vec![point(-px, 10 * px, 1), point(px, 10 * px, 2)];
        let opts = ClusterOptions {
            distance_px: 8.0,
            count: "n".into(),
            accumulate: vec![],
        };
        assert_eq!(cluster_points(tile, &opts, &mut fs), 0);
    }

    #[test]
    fn many_points_in_one_spot() {
        let tile = TileCoord { z: 0, x: 0, y: 0 };
        let mut fs: Vec<_> = (0..1000)
            .map(|i| point(100 + i % 7, 100, i as i64))
            .collect();
        let opts = ClusterOptions {
            distance_px: 1.0,
            count: "n".into(),
            accumulate: vec![],
        };
        cluster_points(tile, &opts, &mut fs);
        assert_eq!(fs.len(), 1);
        assert_eq!(fs[0].attrs[1], ("n".to_string(), Value::Int(1000)));
    }
}
