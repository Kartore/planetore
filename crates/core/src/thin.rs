//! Thinning features of oversized tiles (`drop_as_needed`).
//!
//! When a tile exceeds the limit, features of thinnable layers are reduced by a fixed ratio and the
//! tile is rebuilt. Points are dropped where densest (sorted in Morton order, a point too close to
//! the last kept one is dropped; the same idea as tippecanoe's drop-densest-as-needed, so dense
//! areas still keep spaced-out points). Lines drop shortest first and polygons smallest first, with
//! ties broken by larger feature ID first, so the result does not depend on input order.

use crate::feature::{LayerData, TileFeature};
use crate::geom::{Point, TileGeometry};

/// Thins points at low zooms (tippecanoe's `--drop-rate` and `--base-zoom`): picks each point's
/// min zoom so that each zoom below `base_zoom` keeps `1 / rate` of the points of the zoom above
/// (all are kept at `base_zoom` and above).
///
/// Survivors are chosen by the bit-reversed Morton index of the point's world coordinates (nearby
/// points differ in the high bits), which spreads them out better than random choice even in dense
/// areas. Points closer than ~0.6 m (same position) are separated by feature ID. The result does
/// not depend on input order, and a point kept at one zoom is kept at all higher zooms.
pub fn drop_rate_min_zoom(p: Point, id: u64, rate: f64, base_zoom: u8) -> u8 {
    drop_rate_min_zoom_with(p, id, rate, base_zoom, 1.0)
}

/// [`drop_rate_min_zoom`] keeping `multiplier` times as many points per zoom (tippecanoe's
/// `--retain-points-multiplier`). 1 is equivalent; the kept set always includes the 1x set.
pub fn drop_rate_min_zoom_with(p: Point, id: u64, rate: f64, base_zoom: u8, multiplier: f64) -> u8 {
    if rate <= 1.0 || base_zoom == 0 {
        return 0;
    }
    let u = spread_value(p, id) / multiplier.max(1.0);
    // At zoom base_zoom - k the kept fraction is rate^-k; keep if u < rate^-k.
    let k = ((1.0 / u).ln() / rate.ln()).floor();
    base_zoom.saturating_sub(k.clamp(0.0, 255.0) as u8)
}

/// Value in (0, 1] from position `p` (world coordinates) and feature ID: the bit-reversed Morton
/// index of the point (nearby points differ in the high bits), so values spread out even in dense
/// areas. Deciding "keep fraction r" by `spread_value(p, id) < r` spreads survivors better than
/// random choice and does not depend on input order.
pub fn spread_value(p: Point, id: u64) -> f64 {
    // 26 bits per axis (~0.6 m at the equator); the 12 bits below are filled from the ID to separate
    // points at the same position (bit reversal makes the finest bits the most significant).
    let q = |v: f64| (v.clamp(0.0, 1.0) * ((1u32 << 26) - 1) as f64) as u32;
    let code = (morton32(q(p[0]), q(p[1])) << 12) | (splitmix64(id) & 0xfff);
    (code.reverse_bits() as f64 + 1.0) / (u64::MAX as f64 + 1.0)
}

/// Interleaves the bits of two 32-bit coordinates.
fn morton32(x: u32, y: u32) -> u64 {
    fn spread(v: u32) -> u64 {
        let mut v = v as u64;
        v = (v | (v << 16)) & 0x0000_ffff_0000_ffff;
        v = (v | (v << 8)) & 0x00ff_00ff_00ff_00ff;
        v = (v | (v << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
        v = (v | (v << 2)) & 0x3333_3333_3333_3333;
        v = (v | (v << 1)) & 0x5555_5555_5555_5555;
        v
    }
    spread(x) | (spread(y) << 1)
}

fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Which features to drop (or coalesce) in oversized tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinStrategy {
    /// Points where densest, lines shortest first, polygons smallest first (default).
    #[default]
    Auto,
    /// Points, lines and polygons where densest (by first vertex; tippecanoe's
    /// `--drop-densest-as-needed`).
    Densest,
    /// A fixed fraction of points, lines and polygons, evenly over space (tippecanoe's
    /// `--drop-fraction-as-needed`).
    Fraction,
    /// Lines shortest first, polygons smallest first; points have no size so behave as `Fraction`
    /// (tippecanoe's `--drop-smallest-as-needed`).
    Smallest,
}

impl ThinStrategy {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "auto" => Self::Auto,
            "densest" => Self::Densest,
            "fraction" => Self::Fraction,
            "smallest" => Self::Smallest,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Densest => "densest",
            Self::Fraction => "fraction",
            Self::Smallest => "smallest",
        }
    }
}

/// Reduces features of layers whose `strategy` is `Some` to the fraction `keep` (0..1) for points,
/// lines and polygons separately. Draw order of the remaining features is kept. Returns the
/// number dropped.
pub fn drop_features(
    layers: &mut [LayerData],
    strategy: impl Fn(&LayerData) -> Option<ThinStrategy>,
    keep: f64,
) -> usize {
    let mut dropped = 0;
    for l in layers.iter_mut() {
        let Some(s) = strategy(l) else {
            continue;
        };
        let gone = choose(&l.features, s, keep);
        dropped += gone.len();
        let mut drop = vec![false; l.features.len()];
        for i in gone {
            drop[i] = true;
        }
        let mut i = 0;
        l.features.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
    }
    dropped
}

/// Chooses features like `drop_features` but, instead of dropping them, appends their shape to the
/// nearest kept feature of the same kind (keeping that feature's attributes; tippecanoe's
/// `--coalesce-*-as-needed`). Returns the number coalesced.
pub fn coalesce_features(
    layers: &mut [LayerData],
    strategy: impl Fn(&LayerData) -> Option<ThinStrategy>,
    keep: f64,
) -> usize {
    let mut merged = 0;
    for l in layers.iter_mut() {
        let Some(s) = strategy(l) else {
            continue;
        };
        let gone = choose(&l.features, s, keep);
        if gone.is_empty() {
            continue;
        }
        let mut is_gone = vec![false; l.features.len()];
        for &i in &gone {
            is_gone[i] = true;
        }
        for kind in 0..3u8 {
            // Sort kept features by the Morton index of their representative point; for each dropped one,
            // look for a neighbour in that order.
            let mut kept: Vec<(u64, usize)> = (0..l.features.len())
                .filter(|&i| !is_gone[i] && kind_of(&l.features[i].geometry) == kind)
                .map(|i| (morton(first_point(&l.features[i].geometry)), i))
                .collect();
            if kept.is_empty() {
                // With nothing kept there is nothing to merge into, so keep the feature.
                for &i in &gone {
                    if kind_of(&l.features[i].geometry) == kind {
                        is_gone[i] = false;
                    }
                }
                continue;
            }
            kept.sort();
            for &i in &gone {
                if kind_of(&l.features[i].geometry) != kind {
                    continue;
                }
                let m = morton(first_point(&l.features[i].geometry));
                let k = kept.partition_point(|&(km, _)| km < m);
                let to = match (k.checked_sub(1).map(|j| kept[j]), kept.get(k)) {
                    (Some(a), Some(b)) => {
                        if m - a.0 <= b.0 - m {
                            a.1
                        } else {
                            b.1
                        }
                    }
                    (Some(a), None) => a.1,
                    (None, Some(b)) => b.1,
                    (None, None) => unreachable!(),
                };
                let g =
                    std::mem::replace(&mut l.features[i].geometry, TileGeometry::Point(Vec::new()));
                match (&mut l.features[to].geometry, g) {
                    (TileGeometry::Point(a), TileGeometry::Point(b)) => a.extend(b),
                    (TileGeometry::Line(a), TileGeometry::Line(b)) => a.extend(b),
                    (TileGeometry::Polygon(a), TileGeometry::Polygon(b)) => a.extend(b),
                    _ => unreachable!("same kind"),
                }
                merged += 1;
            }
        }
        let mut i = 0;
        l.features.retain(|_| {
            i += 1;
            !is_gone[i - 1]
        });
    }
    merged
}

/// Indices of features to drop to reduce points, lines and polygons to the fraction `keep`.
fn choose(features: &[TileFeature], s: ThinStrategy, keep: f64) -> Vec<usize> {
    let mut out = Vec::new();
    for kind in 0..3u8 {
        let group: Vec<usize> = (0..features.len())
            .filter(|&i| kind_of(&features[i].geometry) == kind)
            .collect();
        let n = group.len();
        let target = ((n as f64 * keep).ceil() as usize).min(n);
        if target == n {
            continue;
        }
        out.extend(match (s, kind) {
            (ThinStrategy::Auto, 0) | (ThinStrategy::Densest, _) => {
                thin_points(features, group, target)
            }
            (ThinStrategy::Fraction, _) | (ThinStrategy::Smallest, 0) => {
                drop_fraction(features, group, target)
            }
            (ThinStrategy::Auto | ThinStrategy::Smallest, _) => {
                drop_smallest(features, group, target)
            }
        });
    }
    out
}

/// Drops the largest bit-reversed Morton indices of the representative point (first vertex), so a
/// fixed fraction survives evenly over space.
fn drop_fraction(features: &[TileFeature], group: Vec<usize>, target: usize) -> Vec<usize> {
    let mut order: Vec<(u64, u64, usize)> = group
        .into_iter()
        .map(|i| {
            let f = &features[i];
            (
                morton(first_point(&f.geometry)).reverse_bits(),
                splitmix64(f.id),
                i,
            )
        })
        .collect();
    order.sort();
    order[target..].iter().map(|&(_, _, i)| i).collect()
}

fn first_point(g: &TileGeometry) -> [i32; 2] {
    match g {
        TileGeometry::Point(p) => p.first().copied(),
        TileGeometry::Line(ls) => ls.first().and_then(|l| l.first()).copied(),
        TileGeometry::Polygon(ps) => ps
            .first()
            .and_then(|rs| rs.first())
            .and_then(|r| r.first())
            .copied(),
    }
    .unwrap_or([0, 0])
}

fn kind_of(g: &TileGeometry) -> u8 {
    match g {
        TileGeometry::Point(_) => 0,
        TileGeometry::Line(_) => 1,
        TileGeometry::Polygon(_) => 2,
    }
}

/// Sorts features (by first vertex) in Morton order and drops points whose index is within a
/// threshold of the last kept one. The threshold is the smallest found by binary search that keeps
/// at most `target` (dense areas still keep spaced-out points).
fn thin_points(features: &[TileFeature], group: Vec<usize>, target: usize) -> Vec<usize> {
    let mut points: Vec<(u64, usize)> = group
        .into_iter()
        .map(|i| (morton(first_point(&features[i].geometry)), i))
        .collect();
    points.sort_by_key(|&(m, i)| (m, features[i].id, i));
    let kept = |gap: u64| -> usize {
        let mut last: Option<u64> = None;
        let mut n = 0;
        for &(m, _) in &points {
            if last.is_none_or(|l| m - l >= gap) {
                last = Some(m);
                n += 1;
            }
        }
        n
    };
    let (mut lo, mut hi) = (1u64, 1u64 << 62);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if kept(mid) <= target {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let mut last: Option<u64> = None;
    let mut out = Vec::new();
    let mut kept = 0;
    for &(m, i) in &points {
        if last.is_none_or(|l| m - l >= lo) {
            last = Some(m);
            kept += 1;
        } else {
            out.push(i);
        }
    }
    // When raising the threshold by one drops many (lots of points at the same position), add back
    // evenly spaced dropped points to reach exactly `target`.
    let back = target.saturating_sub(kept);
    if back > 0 {
        let n = out.len();
        let mut restore = vec![false; n];
        for k in 0..back {
            restore[k * n / back] = true;
        }
        let mut j = 0;
        out.retain(|_| {
            j += 1;
            !restore[j - 1]
        });
    }
    out
}

/// Drops lines shortest first and polygons smallest first (ties: larger feature ID first).
fn drop_smallest(features: &[TileFeature], group: Vec<usize>, target: usize) -> Vec<usize> {
    let size = |i: usize| crate::order::feature_size(&features[i].geometry);
    let sizes: Vec<f64> = group.iter().map(|&i| size(i)).collect();
    let mut order: Vec<usize> = (0..group.len()).collect();
    order.sort_by(|&a, &b| {
        sizes[a]
            .total_cmp(&sizes[b])
            .then(features[group[b]].id.cmp(&features[group[a]].id))
            .then(group[b].cmp(&group[a]))
    });
    let k = group.len() - target;
    let gone: Vec<usize> = order[..k].iter().map(|&o| group[o]).collect();
    gone
}

/// Offsets tile coordinates (within +-32768 including buffer) and interleaves them in 32 bits each.
fn morton(p: [i32; 2]) -> u64 {
    let x = (p[0].clamp(-(1 << 30), (1 << 30) - 1) + (1 << 30)) as u64;
    let y = (p[1].clamp(-(1 << 30), (1 << 30) - 1) + (1 << 30)) as u64;
    spread(x) | (spread(y) << 1)
}

fn spread(v: u64) -> u64 {
    let mut v = v & 0x7fff_ffff;
    v = (v | (v << 16)) & 0x0000_ffff_0000_ffff;
    v = (v | (v << 8)) & 0x00ff_00ff_00ff_00ff;
    v = (v | (v << 4)) & 0x0f0f_0f0f_0f0f_0f0f;
    v = (v | (v << 2)) & 0x3333_3333_3333_3333;
    v = (v | (v << 1)) & 0x5555_5555_5555_5555;
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_rate_keeps_the_expected_share() {
        // 200k points scattered near Sapporo (deterministic pseudo-random).
        let mut seed = 1u64;
        let mut next = || {
            seed = splitmix64(seed);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let pts: Vec<Point> = (0..200_000)
            .map(|_| [0.8926 + next() * 0.001, 0.3651 + next() * 0.001])
            .collect();
        let zooms: Vec<u8> = pts
            .iter()
            .enumerate()
            .map(|(i, p)| drop_rate_min_zoom(*p, i as u64, 2.5, 14))
            .collect();
        for k in 0..6u8 {
            let kept = zooms.iter().filter(|&&z| z <= 14 - k).count() as f64 / pts.len() as f64;
            let want = 2.5f64.powi(-(k as i32));
            assert!(
                (kept / want - 1.0).abs() < 0.05,
                "z{}: {kept} vs {want}",
                14 - k
            );
        }
        // Points at the same position are separated by ID.
        let same: Vec<u8> = (0..1000)
            .map(|i| drop_rate_min_zoom([0.5, 0.5], i, 2.5, 14))
            .collect();
        assert!(same.contains(&14) && same.iter().any(|&z| z < 13));
        // No thinning.
        assert_eq!(drop_rate_min_zoom([0.5, 0.5], 1, 1.0, 14), 0);
    }

    fn point(id: u64, x: i32, y: i32) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: Vec::new(),
            geometry: TileGeometry::Point(vec![[x, y]]),
        }
    }

    fn square_at(id: u64, x: i32, y: i32, size: i32) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: Vec::new(),
            geometry: TileGeometry::Polygon(vec![vec![vec![
                [x, y],
                [x + size, y],
                [x + size, y + size],
                [x, y + size],
                [x, y],
            ]]]),
        }
    }

    fn square(id: u64, size: i32) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: Vec::new(),
            geometry: TileGeometry::Polygon(vec![vec![vec![
                [0, 0],
                [size, 0],
                [size, size],
                [0, size],
                [0, 0],
            ]]]),
        }
    }

    #[test]
    fn drops_crowded_points_and_small_polygons() {
        // Four distant points, each with a close neighbour (the neighbours drop first).
        let mut features = Vec::new();
        for (i, (x, y)) in [(100, 100), (3000, 100), (100, 3000), (3000, 3000)]
            .into_iter()
            .enumerate()
        {
            features.push(point(i as u64 * 2, x, y));
            features.push(point(i as u64 * 2 + 1, x + 1, y));
        }
        features.push(square(100, 10));
        features.push(square(101, 1000));
        let mut layers = vec![LayerData { layer: 0, features }];
        let dropped = drop_features(&mut layers, |_| Some(ThinStrategy::Auto), 0.5);
        assert_eq!(dropped, 5);
        let points: Vec<[i32; 2]> = layers[0]
            .features
            .iter()
            .filter_map(|f| match &f.geometry {
                TileGeometry::Point(p) => Some(p[0]),
                _ => None,
            })
            .collect();
        // One point remains at each of the four spots.
        let mut spots: Vec<(i32, i32)> =
            points.iter().map(|p| (p[0] / 1000, p[1] / 1000)).collect();
        spots.sort();
        spots.dedup();
        assert_eq!(spots.len(), 4, "{points:?}");
        let polys: Vec<u64> = layers[0]
            .features
            .iter()
            .filter(|f| matches!(f.geometry, TileGeometry::Polygon(_)))
            .map(|f| f.id)
            .collect();
        assert_eq!(polys, [101]);
    }

    #[test]
    fn keeps_the_target_count_of_stacked_points() {
        // 100 points at the same position (a threshold alone keeps only one).
        let mut layers = vec![LayerData {
            layer: 0,
            features: (0..100).map(|i| point(i, 5, 5)).collect(),
        }];
        assert_eq!(
            drop_features(&mut layers, |_| Some(ThinStrategy::Auto), 0.4),
            60
        );
        assert_eq!(layers[0].features.len(), 40);
    }

    #[test]
    fn keeps_other_layers_and_order() {
        let mut layers = vec![
            LayerData {
                layer: 0,
                features: (0..10).map(|i| point(i, i as i32 * 100, 0)).collect(),
            },
            LayerData {
                layer: 1,
                features: (0..10).map(|i| point(i, i as i32, 0)).collect(),
            },
        ];
        drop_features(
            &mut layers,
            |l| (l.layer == 1).then_some(ThinStrategy::Auto),
            0.3,
        );
        assert_eq!(layers[0].features.len(), 10);
        assert_eq!(layers[1].features.len(), 3);
        let ids: Vec<u64> = layers[1].features.iter().map(|f| f.id).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
    }

    #[test]
    fn strategies_pick_different_features() {
        // 20 small dense polygons at the top left and 5 large scattered ones at the bottom right.
        let mut features: Vec<TileFeature> = (0..20)
            .map(|i| square_at(i, 10 + (i as i32 % 5) * 3, 10 + (i as i32 / 5) * 3, 2))
            .collect();
        features.extend((0..5).map(|i| square_at(100 + i, 2000 + i as i32 * 400, 2000, 300)));
        let run = |s: ThinStrategy| -> Vec<u64> {
            let mut layers = vec![LayerData {
                layer: 0,
                features: features.clone(),
            }];
            drop_features(&mut layers, |_| Some(s), 0.4);
            layers[0].features.iter().map(|f| f.id).collect()
        };
        // Smallest: the 5 large polygons survive.
        let smallest = run(ThinStrategy::Smallest);
        assert_eq!(smallest.len(), 10);
        assert!((100..105).all(|id| smallest.contains(&id)));
        // Densest: the scattered large polygons survive; the dense cluster is dropped from.
        let densest = run(ThinStrategy::Densest);
        assert_eq!(densest.len(), 10);
        assert!((100..105).all(|id| densest.contains(&id)), "{densest:?}");
        // Fraction: same count, different choice.
        let fraction = run(ThinStrategy::Fraction);
        assert_eq!(fraction.len(), 10);
        assert_ne!(fraction, smallest);
    }

    #[test]
    fn coalesce_moves_geometry_to_kept_features() {
        let mut layers = vec![LayerData {
            layer: 0,
            features: (0..100)
                .map(|i| point(i, (i as i32 % 10) * 50, (i as i32 / 10) * 50))
                .collect(),
        }];
        let merged = coalesce_features(&mut layers, |_| Some(ThinStrategy::Densest), 0.2);
        assert_eq!(merged, 80);
        assert_eq!(layers[0].features.len(), 20);
        let n: usize = layers[0]
            .features
            .iter()
            .map(|f| match &f.geometry {
                TileGeometry::Point(p) => p.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(n, 100, "every point is still there");
    }
}
