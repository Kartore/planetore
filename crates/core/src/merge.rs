//! Layer post-processing helpers: join lines and merge polygons with identical attributes.
//!
//! At low zooms, lines split into short ways (e.g. roads) vanish one by one as too small, and
//! borders between adjacent polygons become visible. Within one layer of one tile, features with
//! the same attributes and sort_key are merged into one. A merged feature's ID is the first
//! member's ID with the type digit set to 0 ([`merged_id`], same as Planetiler); single-member
//! groups keep their ID.
//!
//! Lengths, areas and tolerances are in tile coordinates (extent units).

use crate::fasthash::{HashMap, HashSet};

use crate::feature::Value;
use crate::feature::{TileFeature, merged_id};
use crate::geom::{
    EXTENT, GeometryType, IPoint, Point, TileGeometry, fix_polygons, ring_area2, simplify,
};
use crate::record::encode_attrs;
use i_overlay::i_float::int::point::IntPoint;

/// Line merge options (extent units).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMerge {
    /// Drop lines shorter than this after joining.
    pub min_length: f64,
    /// Simplification tolerance after joining.
    pub tolerance: f64,
}

/// Polygon merge options (extent units squared).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolygonMerge {
    /// Drop polygons whose exterior area is below this after merging.
    pub min_area: f64,
    /// Fill (drop) holes smaller than this after merging.
    pub min_hole_area: f64,
}

/// ID of a group of `n` features ([`merged_id`] if 2 or more).
fn group_id(first: u64, n: usize) -> u64 {
    if n > 1 { merged_id(first) } else { first }
}

/// Writes the grouping key (attributes and sort order) into `k`.
fn group_key_into(k: &mut Vec<u8>, f: &TileFeature) {
    k.clear();
    k.extend_from_slice(&f.sort_key.to_le_bytes());
    encode_attrs(k, f.attrs.iter().map(|(k, v)| (k.as_str(), v)));
}

/// Groups `ty` features by attributes and merges each group with `merge`, placing the result at
/// the first member's position. A group is removed if `merge` returns `None` (e.g. all too small).
fn merge_groups(
    features: &mut Vec<TileFeature>,
    ty: GeometryType,
    mut merge: impl FnMut(Vec<TileGeometry>) -> Option<TileGeometry>,
) {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_key: HashMap<Vec<u8>, usize> = HashMap::default();
    let mut group_of = vec![usize::MAX; features.len()];
    let mut key = Vec::new();
    for (i, f) in features.iter().enumerate() {
        if f.geometry.geometry_type() != ty {
            continue;
        }
        group_key_into(&mut key, f);
        let g = match by_key.get(&key) {
            Some(&g) => g,
            None => {
                let g = groups.len();
                groups.push(Vec::new());
                by_key.insert(key.clone(), g);
                g
            }
        };
        groups[g].push(i);
        group_of[i] = g;
    }
    if groups.is_empty() {
        return;
    }
    let old = std::mem::take(features);
    let mut slots: Vec<Option<TileFeature>> = old.into_iter().map(Some).collect();
    let mut merged: Vec<Option<TileFeature>> = groups
        .iter()
        .map(|members| {
            let first = slots[members[0]].as_ref().unwrap();
            let mut out = TileFeature {
                id: group_id(first.id, members.len()),
                sort_key: first.sort_key,
                attrs: first.attrs.clone(),
                geometry: TileGeometry::Point(Vec::new()),
            };
            let geoms = members
                .iter()
                .map(|&i| {
                    std::mem::replace(
                        &mut slots[i].as_mut().unwrap().geometry,
                        TileGeometry::Point(Vec::new()),
                    )
                })
                .collect();
            out.geometry = merge(geoms)?;
            Some(out)
        })
        .collect();
    for (i, slot) in slots.into_iter().enumerate() {
        let g = group_of[i];
        if g == usize::MAX {
            features.extend(slot);
        } else if groups[g][0] == i {
            features.extend(merged[g].take());
        }
    }
}

pub fn line_length(l: &[IPoint]) -> f64 {
    l.windows(2)
        .map(|w| {
            let dx = (w[1][0] - w[0][0]) as f64;
            let dy = (w[1][1] - w[0][1]) as f64;
            (dx * dx + dy * dy).sqrt()
        })
        .sum()
}

/// Joins lines only at endpoints where exactly 2 lines meet (never at junctions of 3 or more).
pub fn join_lines(lines: Vec<Vec<IPoint>>) -> Vec<Vec<IPoint>> {
    let lines: Vec<Vec<IPoint>> = lines.into_iter().filter(|l| l.len() >= 2).collect();
    let mut ends: HashMap<IPoint, Vec<usize>> = HashMap::default();
    for (i, l) in lines.iter().enumerate() {
        ends.entry(l[0]).or_default().push(i);
        ends.entry(l[l.len() - 1]).or_default().push(i);
    }
    let mut used = vec![false; lines.len()];
    let mut out = Vec::new();
    let extend = |chain: &mut Vec<IPoint>, used: &mut Vec<bool>| loop {
        let end = chain[chain.len() - 1];
        let at = &ends[&end];
        if at.len() != 2 {
            break;
        }
        let Some(&j) = at.iter().find(|&&j| !used[j]) else {
            break;
        };
        used[j] = true;
        let l = &lines[j];
        if l[0] == end {
            chain.extend_from_slice(&l[1..]);
        } else {
            chain.extend(l[..l.len() - 1].iter().rev());
        }
    };
    for i in 0..lines.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let mut chain = lines[i].clone();
        extend(&mut chain, &mut used);
        chain.reverse();
        extend(&mut chain, &mut used);
        chain.reverse();
        out.push(chain);
    }
    out
}

/// Computes chains joining directed lines (e.g. one-way roads) preserving direction: line j
/// follows line i only if i ends where j starts and exactly one line ends and one starts there
/// (no joining at opposite-direction meetings, junctions of 3+, or immediate U-turns). Returns
/// chains of line indices, ordered by their first line.
fn directed_chains(lines: &[&[IPoint]]) -> Vec<Vec<usize>> {
    let mut starts: HashMap<IPoint, Vec<usize>> = HashMap::default();
    let mut ends: HashMap<IPoint, Vec<usize>> = HashMap::default();
    for (i, l) in lines.iter().enumerate() {
        starts.entry(l[0]).or_default().push(i);
        ends.entry(l[l.len() - 1]).or_default().push(i);
    }
    // At point p, line a ends and line b starts, and no other line starts or ends there. Do not
    // join if b immediately doubles back (e.g. where both directions of a road overlap).
    let link = |p: IPoint| -> Option<(usize, usize)> {
        match (ends.get(&p)?.as_slice(), starts.get(&p)?.as_slice()) {
            (&[a], &[b]) if a != b && lines[a][lines[a].len() - 2] != lines[b][1] => Some((a, b)),
            _ => None,
        }
    };
    let next = |i: usize| link(lines[i][lines[i].len() - 1]).map(|(_, b)| b);
    let prev = |i: usize| link(lines[i][0]).map(|(a, _)| a);
    let mut used = vec![false; lines.len()];
    let mut out = Vec::new();
    for i in 0..lines.len() {
        if used[i] {
            continue;
        }
        // Walk backwards as far as possible to find the head (start at i if it is a loop).
        let mut head = i;
        let mut steps = 0;
        while let Some(p) = prev(head) {
            if p == i || steps > lines.len() {
                head = i;
                break;
            }
            if used[p] {
                break;
            }
            head = p;
            steps += 1;
        }
        let mut chain = vec![head];
        used[head] = true;
        // A self-intersecting line may be cut there and reversed by a later undirected merge, so do
        // not join a line that revisits a point (closing a loop exactly at the first point is
        // fine).
        let mut seen: HashSet<IPoint> = lines[head].iter().copied().collect();
        let mut at = head;
        while let Some(n) = next(at) {
            let l = lines[n];
            let closes = l[l.len() - 1] == lines[head][0];
            let body = &l[1..l.len() - usize::from(closes)];
            if used[n] || body.iter().any(|q| seen.contains(q)) {
                break;
            }
            seen.extend(body.iter().copied());
            used[n] = true;
            chain.push(n);
            at = n;
            if closes {
                break;
            }
        }
        out.push(chain);
    }
    out
}

/// Joins directed lines (e.g. one-way roads) preserving direction. A line is joined to one
/// starting at its end only if exactly one line ends and one starts there (no joining at
/// opposite-direction meetings or junctions of 3+).
pub fn join_directed(lines: Vec<Vec<IPoint>>) -> Vec<Vec<IPoint>> {
    let lines: Vec<Vec<IPoint>> = lines.into_iter().filter(|l| l.len() >= 2).collect();
    let refs: Vec<&[IPoint]> = lines.iter().map(|l| l.as_slice()).collect();
    directed_chains(&refs)
        .into_iter()
        .map(|chain| concat_chain(chain.iter().map(|&i| refs[i])))
        .collect()
}

fn concat_chain<'a>(parts: impl Iterator<Item = &'a [IPoint]>) -> Vec<IPoint> {
    let mut out: Vec<IPoint> = Vec::new();
    for l in parts {
        let skip = usize::from(!out.is_empty());
        out.extend_from_slice(&l[skip..]);
    }
    out
}

/// Joins line features for which `directed(feature)` is true, among those with the same attributes
/// and sort_key, preserving direction by the rules of [`join_directed`]; each joined line becomes
/// one feature (with the ID of its first part's feature, placed at the group's first position).
/// Other features are left as is.
///
/// Returns, per output feature, whether it is a directed line. Putting each directed line in its
/// own group in later undirected merges (e.g. [`merge_lines_loop`]) keeps directions from mixing.
pub fn join_directed_features(
    features: &mut Vec<TileFeature>,
    directed: impl Fn(&TileFeature) -> bool,
) -> Vec<bool> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_key: HashMap<(Vec<u8>, i64), usize> = HashMap::default();
    let mut group_of = vec![usize::MAX; features.len()];
    for (i, f) in features.iter().enumerate() {
        if !matches!(f.geometry, TileGeometry::Line(_)) || !directed(f) {
            continue;
        }
        let mut key = Vec::new();
        encode_attrs(&mut key, f.attrs.iter().map(|(k, v)| (k.as_str(), v)));
        let g = *by_key.entry((key, f.sort_key as i64)).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
        group_of[i] = g;
    }
    if groups.is_empty() {
        return vec![false; features.len()];
    }
    let mut joined: Vec<Vec<TileFeature>> = groups
        .iter()
        .map(|members| {
            // (line, feature index)
            let mut parts: Vec<(&[IPoint], usize)> = Vec::new();
            for &i in members {
                if let TileGeometry::Line(ls) = &features[i].geometry {
                    parts.extend(
                        ls.iter()
                            .filter(|l| l.len() >= 2)
                            .map(|l| (l.as_slice(), i)),
                    );
                }
            }
            let refs: Vec<&[IPoint]> = parts.iter().map(|p| p.0).collect();
            directed_chains(&refs)
                .into_iter()
                .map(|chain| {
                    let first = &features[parts[chain[0]].1];
                    // Only lines joined from 2+ features get the merged feature ID.
                    let from = parts[chain[0]].1;
                    let joined = chain.iter().any(|&k| parts[k].1 != from);
                    TileFeature {
                        id: group_id(first.id, if joined { 2 } else { 1 }),
                        sort_key: first.sort_key,
                        attrs: first.attrs.clone(),
                        geometry: TileGeometry::Line(vec![concat_chain(
                            chain.iter().map(|&k| parts[k].0),
                        )]),
                    }
                })
                .collect()
        })
        .collect();
    let mut out = Vec::with_capacity(features.len());
    let mut flags = Vec::with_capacity(features.len());
    for (i, f) in std::mem::take(features).into_iter().enumerate() {
        let g = group_of[i];
        if g == usize::MAX {
            out.push(f);
            flags.push(false);
        } else if groups[g][0] == i {
            let fs = std::mem::take(&mut joined[g]);
            flags.extend(std::iter::repeat_n(true, fs.len()));
            out.extend(fs);
        }
    }
    *features = out;
    flags
}

/// Joins lines with identical attributes, simplifies them, and drops short ones.
///
/// Only isolated and dead-end lines (where an endpoint meets no other line of the layer) are
/// dropped. Short sections between lines with other attributes (e.g. bridges) are kept so they do
/// not leave gaps.
pub fn merge_lines(features: &mut Vec<TileFeature>, opts: &LineMerge) {
    let mut degree: HashMap<IPoint, u32> = HashMap::default();
    if opts.min_length > 0.0 {
        for f in features.iter() {
            if let TileGeometry::Line(ls) = &f.geometry {
                for l in ls.iter().filter(|l| l.len() >= 2) {
                    *degree.entry(l[0]).or_default() += 1;
                    *degree.entry(l[l.len() - 1]).or_default() += 1;
                }
            }
        }
    }
    let connected = |p: &IPoint| degree.get(p).is_some_and(|&d| d >= 2);
    merge_groups(features, GeometryType::Line, |geoms| {
        let lines: Vec<Vec<IPoint>> = geoms
            .into_iter()
            .flat_map(|g| match g {
                TileGeometry::Line(ls) => ls,
                _ => Vec::new(),
            })
            .collect();
        let mut out = Vec::new();
        for l in join_lines(lines) {
            let closed = l[0] == l[l.len() - 1];
            let joined_both_ends = !closed && connected(&l[0]) && connected(&l[l.len() - 1]);
            if !joined_both_ends && line_length(&l) < opts.min_length {
                continue;
            }
            let l = if opts.tolerance > 0.0 && l.len() > 2 {
                let pts: Vec<Point> = l.iter().map(|p| [p[0] as f64, p[1] as f64]).collect();
                simplify(&pts, opts.tolerance)
                    .iter()
                    .map(|p| [p[0] as i32, p[1] as i32])
                    .collect()
            } else {
                l
            };
            if l.len() >= 2 {
                out.push(l);
            }
        }
        (!out.is_empty()).then_some(TileGeometry::Line(out))
    });
}

/// Joins lines with identical attributes only where exactly 2 ends meet (as [`merge_lines`]),
/// simplifies, then drops lines shorter than `min_length(attrs)` even if connected to others, and
/// removes detail beyond `buffer` outside the tile. A direct port of Planetiler's
/// FeatureMerge.mergeLineStrings (Apache-2.0), as used by planetiler-openmaptiles' waterway layer.
///
/// Unlike [`merge_label_lines`], does not split 4-way junctions into 2 pairs or snap nearby ends.
/// Length, tolerance and buffer are in extent units.
pub fn merge_lines_drop_short(
    features: &mut Vec<TileFeature>,
    min_length: impl Fn(&[(String, Value)]) -> f64,
    tolerance: f64,
    buffer: f64,
) {
    merge_lines(
        features,
        &LineMerge {
            min_length: 0.0,
            tolerance,
        },
    );
    features.retain_mut(|f| {
        let TileGeometry::Line(ls) = &mut f.geometry else {
            return true;
        };
        let limit = min_length(&f.attrs);
        let kept: Vec<Vec<IPoint>> = std::mem::take(ls)
            .into_iter()
            .filter(|l| line_length(l) >= limit)
            .flat_map(|l| {
                if buffer.is_finite() {
                    remove_detail_outside_tile(&l, buffer)
                } else {
                    vec![l]
                }
            })
            .collect();
        *ls = kept;
        !ls.is_empty()
    });
}

/// Key of the leftmost edge of a ring: the overlay sorts edges by their smaller endpoint and then
/// the larger one, and extracts shapes in that order.
fn leftmost_link(ring: &[IPoint]) -> ([i32; 2], [i32; 2]) {
    let n = ring.len().saturating_sub(1);
    if n == 0 {
        return ([i32::MAX; 2], [i32::MAX; 2]);
    }
    let mut ai = 0;
    for i in 1..n {
        if ring[i] < ring[ai] {
            ai = i;
        }
    }
    let prev = ring[(ai + n - 1) % n];
    let next = ring[(ai + 1) % n];
    (ring[ai], if prev < next { prev } else { next })
}

/// Normalizes a valid single ring the way the overlay's union does: drops duplicate and collinear
/// vertices, orients it positive and starts it at the predecessor of the smallest vertex.
fn normalize_union_ring(ring: &[IPoint]) -> Option<Vec<IPoint>> {
    if ring.len() < 4 || ring[0] != ring[ring.len() - 1] {
        return None;
    }
    let mut pts: Vec<IPoint> = ring[..ring.len() - 1].to_vec();
    loop {
        pts.dedup();
        while pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
            pts.pop();
        }
        if pts.len() < 3 {
            return None;
        }
        let n = pts.len();
        let mut out = Vec::with_capacity(n);
        let mut changed = false;
        for i in 0..n {
            let prev = pts[(i + n - 1) % n];
            let cur = pts[i];
            let next = pts[(i + 1) % n];
            let cross = (cur[0] - prev[0]) as i64 * (next[1] - cur[1]) as i64
                - (cur[1] - prev[1]) as i64 * (next[0] - cur[0]) as i64;
            if cross == 0 {
                changed = true;
            } else {
                out.push(cur);
            }
        }
        pts = out;
        if !changed {
            break;
        }
    }
    let mut r = pts;
    r.push(r[0]);
    let area = ring_area2(&r);
    if area == 0 {
        return None;
    }
    if area < 0 {
        r.reverse();
    }
    let n = r.len() - 1;
    let mut ai = 0;
    for i in 1..n {
        if r[i] < r[ai] {
            ai = i;
        }
    }
    let bi = (ai + n - 1) % n;
    let mut out: Vec<IPoint> = (0..n).map(|k| r[(bi + k) % n]).collect();
    out.push(out[0]);
    Some(out)
}

/// Unions a group of valid polygons with identical attributes. Polygons whose bounding boxes
/// overlap no other polygon's cannot touch or overlap them, so single-ring ones are normalized
/// without the overlay; only the remaining polygons (including any with holes) go through it
/// together. Shapes are re-sorted into the overlay's leftmost-link order.
fn merge_polygon_group(polys: Vec<Vec<Vec<IPoint>>>) -> Vec<Vec<Vec<IPoint>>> {
    let count = polys.len();
    let mut boxes = Vec::with_capacity(count);
    let mut valid = Vec::with_capacity(count);
    for poly in &polys {
        if let Some(r) = poly.first()
            && !r.is_empty()
        {
            let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            for q in r {
                b = [
                    b[0].min(q[0]),
                    b[1].min(q[1]),
                    b[2].max(q[0]),
                    b[3].max(q[1]),
                ];
            }
            boxes.push(b);
            valid.push(true);
        } else {
            boxes.push([0; 4]);
            valid.push(false);
        }
    }
    let mut overlap: Vec<bool> = valid.iter().map(|v| !v).collect();
    let mut order: Vec<usize> = (0..count).filter(|&i| valid[i]).collect();
    order.sort_unstable_by_key(|&i| boxes[i][0]);
    let mut active: Vec<usize> = Vec::new();
    for &i in &order {
        let bi = boxes[i];
        active.retain(|&j| boxes[j][2] >= bi[0]);
        for &j in &active {
            if overlap[i] && overlap[j] {
                continue;
            }
            let bj = boxes[j];
            if bj[1] <= bi[3] && bj[3] >= bi[1] {
                overlap[i] = true;
                overlap[j] = true;
            }
        }
        active.push(i);
    }
    let mut out: Vec<Vec<Vec<IPoint>>> = Vec::with_capacity(count);
    let mut overlay_polys: Vec<Vec<Vec<IPoint>>> = Vec::new();
    for (i, poly) in polys.into_iter().enumerate() {
        if !overlap[i]
            && poly.len() == 1
            && let Some(r) = normalize_union_ring(&poly[0])
        {
            out.push(vec![r]);
        } else {
            overlay_polys.push(poly);
        }
    }
    if !overlay_polys.is_empty() {
        out.extend(fix_polygons(&overlay_polys).unwrap_or(overlay_polys));
    }
    out.sort_by_key(|p| {
        p.first()
            .map_or(([i32::MAX; 2], [i32::MAX; 2]), |r| leftmost_link(r))
    });
    out
}

/// Merges polygons with identical attributes (removing overlaps and shared edges) and drops small
/// polygons and holes.
pub fn merge_polygons(features: &mut Vec<TileFeature>, opts: &PolygonMerge) {
    merge_groups(features, GeometryType::Polygon, |geoms| {
        let n = geoms.len();
        let polys: Vec<Vec<Vec<IPoint>>> = geoms
            .into_iter()
            .flat_map(|g| match g {
                TileGeometry::Polygon(ps) => ps,
                _ => Vec::new(),
            })
            .collect();
        // A single polygon was already fixed when sliced into tiles; nothing to merge.
        let polys = if n > 1 && polys.len() > 1 {
            merge_polygon_group(polys)
        } else if n > 1 {
            fix_polygons(&polys).unwrap_or(polys)
        } else {
            polys
        };
        let out: Vec<Vec<Vec<IPoint>>> = polys
            .into_iter()
            .filter(|p| (ring_area2(&p[0]).abs() as f64) / 2.0 >= opts.min_area)
            .map(|mut p| {
                let mut i = 0;
                p.retain(|r| {
                    i += 1;
                    i == 1 || (ring_area2(r).abs() as f64) / 2.0 >= opts.min_hole_area
                });
                p
            })
            .collect();
        (!out.is_empty()).then_some(TileGeometry::Polygon(out))
    });
}

// ---------------------------------------------------------------------------
// Multi-feature merging and nearby polygon merging (Planetiler's FeatureMerge.mergeMultiPolygon /
// mergeNearbyPolygons)

/// Combines `ty` features with identical attributes into one multi-feature without unioning
/// (Planetiler's `FeatureMerge.mergeMultiPoint` / `mergeMultiPolygon`).
///
/// Overlaps and borders are kept. Groups by attributes only, ignoring sort_key. The result is
/// placed at the group's first feature, keeping its sort_key, with that feature's [`merged_id`].
pub fn merge_multi(features: &mut Vec<TileFeature>, ty: crate::GeometryType) {
    merge_multi_where(features, |_, f| f.geometry.geometry_type() == ty);
}

/// [`merge_multi`] for points, lines and polygons alike, limited to features for which
/// `mergeable(original index, feature)` is true (grouped by geometry type and attributes).
pub fn merge_multi_where(
    features: &mut Vec<TileFeature>,
    mergeable: impl Fn(usize, &TileFeature) -> bool,
) {
    let mut first_of: HashMap<Vec<u8>, usize> = HashMap::default();
    let mut out: Vec<TileFeature> = Vec::with_capacity(features.len());
    let mut key = Vec::new();
    for (i, f) in features.drain(..).enumerate() {
        if !mergeable(i, &f) {
            out.push(f);
            continue;
        }
        // Value holds f64 and is not Hash; key on the geometry type plus the encoded attribute
        // bytes.
        key.clear();
        key.push(f.geometry.geometry_type() as u8);
        encode_attrs(&mut key, f.attrs.iter().map(|(k, v)| (k.as_str(), v)));
        match first_of.get(&key) {
            Some(&i) => {
                out[i].id = merged_id(out[i].id);
                match (&mut out[i].geometry, f.geometry) {
                    (TileGeometry::Point(a), TileGeometry::Point(b)) => a.extend(b),
                    (TileGeometry::Line(a), TileGeometry::Line(b)) => a.extend(b),
                    (TileGeometry::Polygon(a), TileGeometry::Polygon(b)) => a.extend(b),
                    _ => {}
                }
            }
            None => {
                first_of.insert(key.clone(), out.len());
                out.push(f);
            }
        }
    }
    *features = out;
}

/// One polygon in tile coordinates (exterior and holes; rings are closed).
type TilePolygon = Vec<Vec<[i32; 2]>>;

/// Polygons in one feature from which [`merge_nearby_polygons`] merges clusters in parallel.
const PARALLEL_MERGE_POLYGONS: usize = 1000;

/// Merges nearby polygons (an approximation of Planetiler's `FeatureMerge.mergeNearbyPolygons`).
///
/// Polygons with identical attributes within `dist` (extent units) of each other form clusters;
/// clusters of 2+ are buffered by `dist`, unioned, and shrunk by the same amount (polygons less
/// than `2 * dist` apart join). Then polygons with exterior area below `min_area` and holes below
/// `min_hole_area` are dropped (extent units squared). Polygons far from others are unchanged.
/// Groups by attributes only, ignoring sort_key.
pub fn merge_nearby_polygons(
    features: &mut Vec<TileFeature>,
    min_area: f64,
    min_hole_area: f64,
    dist: f64,
) {
    merge_multi(features, GeometryType::Polygon);
    features.retain_mut(|f| {
        let TileGeometry::Polygon(polys) = &mut f.geometry else {
            return true;
        };
        let polys = std::mem::take(polys);
        let n = polys.len();
        let clusters = clusters_by_proximity(polys, dist);
        // A dense tile (a city's z13 buildings) takes seconds alone; merge its clusters in parallel
        // so that idle threads help instead of waiting for it. Output order is kept.
        let merged: Vec<TilePolygon> = if n >= PARALLEL_MERGE_POLYGONS {
            let points = |c: &Vec<TilePolygon>| c.iter().flatten().map(Vec::len).sum::<usize>();
            let parts = map_helped(clusters, points, move |c| merge_cluster(c, dist));
            parts.into_iter().flatten().collect()
        } else {
            clusters
                .into_iter()
                .flat_map(|c| merge_cluster(c, dist))
                .collect()
        };
        let out: Vec<TilePolygon> = merged
            .into_iter()
            .filter(|p| (ring_area2(&p[0]).abs() as f64) / 2.0 >= min_area)
            .map(|mut p| {
                let mut i = 0;
                p.retain(|r| {
                    i += 1;
                    i == 1 || (ring_area2(r).abs() as f64) / 2.0 >= min_hole_area
                });
                p
            })
            .collect();
        f.geometry = TileGeometry::Polygon(out);
        !f.geometry.is_empty()
    });
}

/// Grows, unions and shrinks a cluster of 2+ polygons (see [`merge_nearby_polygons`]).
fn merge_cluster(cluster: Vec<TilePolygon>, dist: f64) -> Vec<TilePolygon> {
    if cluster.len() > 1 && dist > 0.0 {
        // Simplification and integer rounding can make edges cross, so re-fill to make them valid
        // (Planetiler fixes every polygon with snapAndFixPolygon before encoding).
        let shapes = grow_and_shrink(&cluster, dist);
        fix_polygons(&shapes).unwrap_or(shapes)
    } else {
        cluster
    }
}

/// Maps `items` with `f` in parallel and in order: this thread works through them, costliest
/// first, while idle pool threads help. Unlike `par_iter`, it never picks up unrelated pool work
/// while it waits for its helpers (rayon would have it finish that first, so a tile that all
/// writing waits for could wait for others' tiles); it waits at most for the items in progress.
fn map_helped<T, R, F>(items: Vec<T>, cost: impl Fn(&T) -> usize, f: F) -> Vec<R>
where
    T: Send + 'static,
    R: Send + 'static,
    F: Fn(T) -> R + Send + Sync + 'static,
{
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    struct Shared<T, R, F> {
        items: Vec<Mutex<Option<T>>>,
        order: Vec<usize>,
        next: AtomicUsize,
        results: Vec<Mutex<Option<std::thread::Result<R>>>>,
        /// Items not done (counted without a lock: every item of a dense tile passes here, and a
        /// shared lock was contended), and the time helpers spent on items.
        left: AtomicUsize,
        helped_nanos: AtomicU64,
        /// Signals that `left` reached 0 (locked only then and by the waiting thread).
        done: (Mutex<()>, Condvar),
        f: F,
    }
    impl<T, R, F: Fn(T) -> R> Shared<T, R, F> {
        /// Does items until none are left to claim.
        fn work(&self, helper: bool) {
            loop {
                let k = self.next.fetch_add(1, Ordering::Relaxed);
                let Some(&i) = self.order.get(k) else { return };
                let item = self.items[i].lock().unwrap().take().expect("claimed once");
                let t = Instant::now();
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.f)(item)));
                if helper {
                    self.helped_nanos
                        .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                *self.results[i].lock().unwrap() = Some(r);
                // AcqRel: the waiting thread sees every result once it sees 0.
                if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                    // Under the lock, so the waiting thread is either before its check or
                    // already waiting.
                    let _g = self.done.0.lock().unwrap();
                    self.done.1.notify_all();
                }
            }
        }
    }

    let n = items.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_cached_key(|&i| std::cmp::Reverse(cost(&items[i])));
    let shared = Arc::new(Shared {
        items: items.into_iter().map(|t| Mutex::new(Some(t))).collect(),
        order,
        next: AtomicUsize::new(0),
        results: (0..n).map(|_| Mutex::new(None)).collect(),
        left: AtomicUsize::new(n),
        helped_nanos: AtomicU64::new(0),
        done: (Mutex::new(()), Condvar::new()),
        f,
    });
    // Helpers that start after all is claimed return at once.
    for _ in 0..rayon::current_num_threads()
        .saturating_sub(1)
        .min(n.saturating_sub(1))
    {
        let shared = shared.clone();
        rayon::spawn(move || shared.work(true));
    }
    shared.work(false);
    let t = Instant::now();
    let mut g = shared.done.0.lock().unwrap();
    while shared.left.load(Ordering::Acquire) > 0 {
        g = shared.done.1.wait(g).unwrap();
    }
    drop(g);
    let helped = Duration::from_nanos(shared.helped_nanos.load(Ordering::Relaxed));
    crate::pipeline::credit_stage(helped, t.elapsed());
    shared
        .results
        .iter()
        .map(|r| match r.lock().unwrap().take().expect("all done") {
            Ok(r) => r,
            Err(panic) => std::panic::resume_unwind(panic),
        })
        .collect()
}

/// Clusters polygons within `dist` of each other (union-find; bboxes prune candidates before
/// measuring distance).
fn clusters_by_proximity(polys: Vec<TilePolygon>, dist: f64) -> Vec<Vec<TilePolygon>> {
    let n = polys.len();
    if n <= 1 {
        return vec![polys];
    }
    let d = dist.ceil() as i32;
    let bbox: Vec<[i32; 4]> = polys
        .iter()
        .map(|p| {
            let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            for q in p.iter().take(1).flatten() {
                b = [
                    b[0].min(q[0]),
                    b[1].min(q[1]),
                    b[2].max(q[0]),
                    b[3].max(q[1]),
                ];
            }
            b
        })
        .collect();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    // Candidates are pairs whose bboxes, extended by d to the right and bottom, overlap. Find them
    // in a grid of cells about twice the mean spacing (a city tile has tens of thousands of
    // buildings): each pair is tested in the cell holding the top-left of the overlap.
    let ext: Vec<[i32; 4]> = bbox
        .iter()
        .map(|b| [b[0], b[1], b[2].saturating_add(d), b[3].saturating_add(d)])
        .collect();
    let all = ext
        .iter()
        .fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |a, b| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        });
    let (w, h) = (
        (all[2] - all[0]) as f64 + 1.0,
        (all[3] - all[1]) as f64 + 1.0,
    );
    let cell = ((w * h / n as f64).sqrt() * 2.0).max(16.0);
    let cols = ((w / cell).ceil() as usize).clamp(1, 4096);
    let rows = ((h / cell).ceil() as usize).clamp(1, 4096);
    let col = |x: i32| (((x - all[0]) as f64 / cell) as usize).min(cols - 1);
    let row = |y: i32| (((y - all[1]) as f64 / cell) as usize).min(rows - 1);
    let mut cells: Vec<Vec<usize>> = vec![Vec::new(); cols * rows];
    for (i, e) in ext.iter().enumerate() {
        for r in row(e[1])..=row(e[3]) {
            for c in col(e[0])..=col(e[2]) {
                cells[r * cols + c].push(i);
            }
        }
    }
    for (k, list) in cells.iter().enumerate() {
        for (a, &i) in list.iter().enumerate() {
            let b = ext[i];
            for &j in &list[a + 1..] {
                let c = ext[j];
                if c[0] > b[2] || b[0] > c[2] || c[1] > b[3] || b[1] > c[3] {
                    continue;
                }
                if row(b[1].max(c[1])) * cols + col(b[0].max(c[0])) != k {
                    continue;
                }
                let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                if ri != rj && polygons_within(&polys[i], &polys[j], dist) {
                    parent[ri] = rj;
                }
            }
        }
    }
    let mut index: HashMap<usize, usize> = HashMap::default();
    let mut out: Vec<Vec<TilePolygon>> = Vec::new();
    for (i, p) in polys.into_iter().enumerate() {
        let r = find(&mut parent, i);
        let k = *index.entry(r).or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[k].push(p);
    }
    out
}

/// Whether two polygons are within `dist` (also true if they overlap or one contains the other;
/// JTS `isWithinDistance`).
fn polygons_within(a: &TilePolygon, b: &TilePolygon, dist: f64) -> bool {
    let (Some(oa), Some(ob)) = (a.first(), b.first()) else {
        return false;
    };
    // One lies inside the other's exterior.
    if oa.first().is_some_and(|p| point_in_ring(*p, ob))
        || ob.first().is_some_and(|p| point_in_ring(*p, oa))
    {
        return true;
    }
    let d2 = dist * dist;
    let bb = ring_bbox(ob);
    let near = |s: [i32; 4], b: [i32; 4]| {
        let gx = (b[0] - s[2]).max(s[0] - b[2]).max(0) as f64;
        let gy = (b[1] - s[3]).max(s[1] - b[3]).max(0) as f64;
        gx * gx + gy * gy <= d2
    };
    for ra in a {
        for sa in ra.windows(2) {
            let ba = seg_bbox(sa[0], sa[1]);
            if !near(ba, bb) {
                continue;
            }
            for rb in b {
                for sb in rb.windows(2) {
                    if near(ba, seg_bbox(sb[0], sb[1]))
                        && seg_seg_dist2(sa[0], sa[1], sb[0], sb[1]) <= d2
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn ring_bbox(r: &[IPoint]) -> [i32; 4] {
    r.iter()
        .fold([i32::MAX, i32::MAX, i32::MIN, i32::MIN], |b, q| {
            [
                b[0].min(q[0]),
                b[1].min(q[1]),
                b[2].max(q[0]),
                b[3].max(q[1]),
            ]
        })
}

fn seg_bbox(a: IPoint, b: IPoint) -> [i32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[0].max(b[0]),
        a[1].max(b[1]),
    ]
}

/// Whether a point is inside a closed ring (boundary points are unspecified).
fn point_in_ring(p: IPoint, ring: &[IPoint]) -> bool {
    let (x, y) = (p[0] as f64, p[1] as f64);
    let mut inside = false;
    for w in ring.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let t = (y - a[1] as f64) / (b[1] - a[1]) as f64;
            if x < a[0] as f64 + t * (b[0] - a[0]) as f64 {
                inside = !inside;
            }
        }
    }
    inside
}

/// Squared distance between two segments.
fn seg_seg_dist2(a: IPoint, b: IPoint, c: IPoint, d: IPoint) -> f64 {
    let cross = |o: IPoint, p: IPoint, q: IPoint| {
        (p[0] - o[0]) as i64 * (q[1] - o[1]) as i64 - (p[1] - o[1]) as i64 * (q[0] - o[0]) as i64
    };
    let (d1, d2) = (cross(a, b, c), cross(a, b, d));
    let (d3, d4) = (cross(c, d, a), cross(c, d, b));
    if ((d1 > 0 && d2 < 0) || (d1 < 0 && d2 > 0)) && ((d3 > 0 && d4 < 0) || (d3 < 0 && d4 > 0)) {
        return 0.0;
    }
    let f = |p: IPoint| [p[0] as f64, p[1] as f64];
    let (a, b, c, d) = (f(a), f(b), f(c), f(d));
    point_seg_dist2(a, c, d)
        .min(point_seg_dist2(b, c, d))
        .min(point_seg_dist2(c, a, b))
        .min(point_seg_dist2(d, a, b))
}

fn point_seg_dist2(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - dx * t).powi(2) + (p[1] - a[1] - dy * t).powi(2)
}

/// Simplification tolerance after [`grow_and_shrink`] (extent units; 0.1 px).
const SIMPLIFY_AFTER_MERGE: f64 = 0.1 * crate::geom::PX;

/// Integer scale for coordinates while growing and shrinking polygons (1/16 extent unit).
const OUTLINE_SCALE: f64 = 16.0;

/// Point count from which the union of grown polygons uses i_overlay's Frag intersection solver.
/// Tuned against the default (Auto) per group size on Tokyo z13 buildings (Frag is ~10% slower for
/// groups under 64 polygons).
const FRAG_MIN_POINTS: usize = 600;

/// Minimum interior angle kept as a mitre; i_overlay cuts off sharper corners.
const MITER_MIN_ANGLE: f64 = std::f64::consts::PI / 8.0;

/// Grows a convex ring without holes (closed) outward by `dist` with mitre corners. Returns `None`
/// (leave it to i_overlay) if it is not convex, has sharp corners, or has very slight turns. The
/// returned ring is open with positive area.
fn grow_convex_ring(ring: &[IPoint], dist: f64) -> Option<Vec<[f64; 2]>> {
    // Remove consecutive duplicates (and the closing point).
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(ring.len());
    for q in &ring[..ring.len().checked_sub(1)?] {
        let q = [q[0] as f64, q[1] as f64];
        if pts.last() != Some(&q) {
            pts.push(q);
        }
    }
    while pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return None;
    }
    if ring_area2(ring) < 0 {
        pts.reverse();
    }
    // Outward unit normals of edges (to the right of travel for positive area).
    let normals: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = dx.hypot(dy);
            [dy / len, -dx / len]
        })
        .collect();
    // i_overlay does not mitre turns under 5° (it connects the adjacent edge ends directly), so
    // leave those to it. Sharp corners (interior angle < MITER_MIN_ANGLE) are cut off too, so leave
    // them as well.
    let min_turn = 5f64.to_radians() + 1e-3;
    let max_turn = std::f64::consts::PI - MITER_MIN_ANGLE - 1e-3;
    let mut total = 0.0;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (a, b) = (normals[(i + n - 1) % n], normals[i]);
        let cross = a[0] * b[1] - a[1] * b[0];
        let dot = a[0] * b[0] + a[1] * b[1];
        let turn = cross.atan2(dot);
        if !(min_turn..=max_turn).contains(&turn) {
            return None;
        }
        total += turn;
        let k = dist / (1.0 + dot);
        out.push([pts[i][0] + (a[0] + b[0]) * k, pts[i][1] + (a[1] + b[1]) * k]);
    }
    // Total turning must be 2π (excludes shapes that wind twice, like stars).
    ((total - 2.0 * std::f64::consts::PI).abs() < 1e-6).then_some(out)
}

/// Offsets an open ring by `dist` to the left of travel. Exteriors (`outer`) are oriented to
/// positive area and holes to negative first, so exteriors shrink and holes grow. Computes the same
/// shape as i_overlay's outline (mitre, sharp corners cut at MITER_MIN_ANGLE) as intersections of
/// the offset edge lines. Short edges that collapse while offsetting are removed in collapse order,
/// joining their neighbors. Returns `None` when this method cannot handle the ring (it vanishes,
/// inverts, ...). Does not check edges crossing each other ([`shrink_shape`] does).
fn offset_ring(ring: &[[f64; 2]], dist: f64, outer: bool) -> Option<Vec<[f64; 2]>> {
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(ring.len());
    for &q in ring {
        if pts.last() != Some(&q) {
            pts.push(q);
        }
    }
    while pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    let n = pts.len();
    if n < 3 {
        return None;
    }
    let area2: f64 = (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    if area2 == 0.0 {
        return None;
    }
    if (area2 < 0.0) == outer {
        pts.reverse();
    }
    // Edge i is pts[i] -> pts[i+1]; u is its direction, nrm the inward unit normal (left of
    // travel).
    let mut u = Vec::with_capacity(n);
    for i in 0..n {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        u.push([dx / len, dy / len]);
    }
    let nrm: Vec<[f64; 2]> = u.iter().map(|d| [-d[1], d[0]]).collect();
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let dot = |a: [f64; 2], b: [f64; 2]| a[0] * b[0] + a[1] * b[1];
    // Sharp reflex corners (right turns) turning more than π - MITER_MIN_ANGLE (dot of directions
    // below -cos).
    let sharp = -MITER_MIN_ANGLE.cos();
    let clip = 1.0 / (MITER_MIN_ANGLE / 2.0).tan();
    // Join between edge i and edge j (the next remaining edge): (end of i, start of j) at offset t.
    let join = |i: usize, j: usize, t: f64| -> Option<([f64; 2], [f64; 2])> {
        let adjacent = (i + 1) % n == j;
        let c = cross(u[i], u[j]);
        let oi = [pts[i][0] + nrm[i][0] * t, pts[i][1] + nrm[i][1] * t];
        let oj = [pts[j][0] + nrm[j][0] * t, pts[j][1] + nrm[j][1] * t];
        if c < 0.0 && !adjacent {
            return None;
        }
        if c < 0.0 && dot(u[i], u[j]) < sharp {
            // Sharp reflex corner: cut the mitre at clip * t from the corner.
            let p = pts[j];
            let a = [p[0] + nrm[i][0] * t, p[1] + nrm[i][1] * t];
            let b = [p[0] + nrm[j][0] * t, p[1] + nrm[j][1] * t];
            let e = clip * t;
            return Some((
                [a[0] + u[i][0] * e, a[1] + u[i][1] * e],
                [b[0] - u[j][0] * e, b[1] - u[j][1] * e],
            ));
        }
        if c.abs() < 1e-9 {
            // Join parallel edges only if they point the same way on the same line (a collapsed
            // edge between them left a flat wall).
            let gap = [pts[j][0] - pts[i][0], pts[j][1] - pts[i][1]];
            if dot(u[i], u[j]) < 0.0 || (!adjacent && cross(gap, u[i]).abs() > 1e-6) {
                return None;
            }
            return Some((oj, oj));
        }
        let k = cross([oj[0] - oi[0], oj[1] - oi[1]], u[j]) / c;
        let q = [oi[0] + u[i][0] * k, oi[1] + u[i][1] * k];
        Some((q, q))
    };
    let mut act: Vec<usize> = (0..n).collect();
    let (start, end) = loop {
        let m = act.len();
        if m < 3 {
            return None;
        }
        let mut start = vec![[0.0; 2]; m];
        let mut end = vec![[0.0; 2]; m];
        let mut start0 = vec![[0.0; 2]; m];
        let mut end0 = vec![[0.0; 2]; m];
        for k in 0..m {
            let p = (k + m - 1) % m;
            let (e, s) = join(act[p], act[k], dist)?;
            let (e0, s0) = join(act[p], act[k], 0.0)?;
            (end[p], start[k], end0[p], start0[k]) = (e, s, e0, s0);
        }
        // Remove the edge that collapses first among those reversed at the final offset.
        let mut first: Option<(f64, usize)> = None;
        for k in 0..m {
            let d = u[act[k]];
            let l1 = dot([end[k][0] - start[k][0], end[k][1] - start[k][1]], d);
            if l1 > 0.0 {
                continue;
            }
            let l0 = dot([end0[k][0] - start0[k][0], end0[k][1] - start0[k][1]], d);
            let at = if l0 > l1 { l0 / (l0 - l1) } else { 0.0 };
            if first.is_none_or(|(t, _)| at < t) {
                first = Some((at, k));
            }
        }
        match first {
            Some((_, k)) => {
                act.remove(k);
            }
            None => break (start, end),
        }
    };
    let m = act.len();
    let mut out = Vec::with_capacity(m + 4);
    for (k, &s) in start.iter().enumerate() {
        let e = end[(k + m - 1) % m];
        if e != s {
            out.push(e);
        }
        out.push(s);
    }
    let len = out.len();
    let area: f64 = (0..len).map(|i| cross(out[i], out[(i + 1) % len])).sum();
    ((area > 0.0) == outer && area != 0.0).then_some(out)
}

/// Shrinks a union result (exterior and holes, open rings) inward by `dist` (exterior shrinks,
/// holes grow), ring by ring with [`offset_ring`]. Returns `None` (leave it to i_overlay) when this
/// cannot handle it (a ring splits, rings cross, a hole leaves the exterior, ...). The returned
/// exterior has positive area and holes negative.
fn shrink_shape(shape: &[Vec<[f64; 2]>], dist: f64) -> Option<Vec<Vec<[f64; 2]>>> {
    // Brute-force edge crossing checks are too slow for large shapes; leave those to i_overlay.
    const MAX_POINTS: usize = 200;
    if shape.iter().map(Vec::len).sum::<usize>() > MAX_POINTS {
        return None;
    }
    let rings: Vec<Vec<[f64; 2]>> = shape
        .iter()
        .enumerate()
        .map(|(i, r)| offset_ring(r, dist, i == 0))
        .collect::<Option<_>>()?;
    // Offset edges must not cross (adjacent edges of the same ring share an end and are skipped).
    let side = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| {
        (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
    };
    let crosses = |a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]| {
        if a[0].max(b[0]) < c[0].min(d[0])
            || c[0].max(d[0]) < a[0].min(b[0])
            || a[1].max(b[1]) < c[1].min(d[1])
            || c[1].max(d[1]) < a[1].min(b[1])
        {
            return false;
        }
        side(a, b, c) * side(a, b, d) <= 0.0 && side(c, d, a) * side(c, d, b) <= 0.0
    };
    for (ri, r) in rings.iter().enumerate() {
        let len = r.len();
        for i in 0..len {
            let (a, b) = (r[i], r[(i + 1) % len]);
            for j in i + 2..len {
                if !(i == 0 && j == len - 1) && crosses(a, b, r[j], r[(j + 1) % len]) {
                    return None;
                }
            }
            for s in &rings[ri + 1..] {
                let sl = s.len();
                if (0..sl).any(|j| crosses(a, b, s[j], s[(j + 1) % sl])) {
                    return None;
                }
            }
        }
    }
    // Rings do not cross, so one point decides containment: holes are inside the exterior and not
    // inside other holes.
    for (k, h) in rings.iter().enumerate().skip(1) {
        if !point_in_ring_f(h[0], &rings[0])
            || point_in_ring_f(rings[0][0], h)
            || rings[1..]
                .iter()
                .enumerate()
                .any(|(l, o)| l + 1 != k && point_in_ring_f(h[0], o))
        {
            return None;
        }
    }
    // Every part of the shrunk shape must be at least dist from the original boundary (true for
    // mitre shrinking). Catches shapes that should split at a thin neck but were joined by removing
    // collapsed edges.
    let limit = dist * (1.0 - 1e-9) - 1e-9;
    let limit2 = limit * limit;
    let segs = |rs: &[Vec<[f64; 2]>]| -> Vec<([f64; 2], [f64; 2], [f64; 4])> {
        rs.iter()
            .flat_map(|r| {
                let n = r.len();
                (0..n).map(move |i| {
                    let (a, b) = (r[i], r[(i + 1) % n]);
                    (
                        a,
                        b,
                        [
                            a[0].min(b[0]),
                            a[1].min(b[1]),
                            a[0].max(b[0]),
                            a[1].max(b[1]),
                        ],
                    )
                })
            })
            .collect()
    };
    let (outs, ins) = (segs(&rings), segs(shape));
    for &(a, b, ob) in &outs {
        for &(c, d, ib) in &ins {
            if ob[2] + limit < ib[0]
                || ib[2] + limit < ob[0]
                || ob[3] + limit < ib[1]
                || ib[3] + limit < ob[1]
            {
                continue;
            }
            if crosses(a, b, c, d)
                || seg_dist2(a, c, d) < limit2
                || seg_dist2(b, c, d) < limit2
                || seg_dist2(c, a, b) < limit2
                || seg_dist2(d, a, b) < limit2
            {
                return None;
            }
        }
    }
    Some(rings)
}

/// Turns to the left under this (in a ring offset to the left) join the offset edges at the
/// intersection of their lines; sharper ones go through the original corner (see [`shrink_raw`]).
const RAW_SLIGHT_TURN: f64 = 15.0 * std::f64::consts::PI / 180.0;

/// Shrinks a union result (exterior and holes, open rings) like [`shrink_shape`] for the shapes it
/// leaves: large ones, ones splitting at a neck, rings meeting. Each ring is replaced by its raw
/// offset ([`raw_offset`]); where the raw rings wind positively is the shrunk shape, found by
/// [`positive_area`]. `None` where that cannot handle it. Unlike offset_ring, edges reversing
/// between a reflex and a convex corner are kept, so tiny zigzags (from rounding the union) can
/// cut a longer mitre notch, as i_overlay's do at notches.
fn shrink_raw(shape: &[Vec<[f64; 2]>], dist: f64) -> Option<Vec<Vec<Vec<[f64; 2]>>>> {
    let raw = raw_offset(shape, dist, 0)?;
    let boxes: Vec<[i64; 4]> = raw.iter().map(|r| int_bbox(r)).collect();
    positive_area(&raw, &overlapping(&boxes), &mut None)
}

/// Bbox (`[min x, min y, max x, max y]`) of a ring.
fn int_bbox(r: &[[i64; 2]]) -> [i64; 4] {
    r.iter()
        .fold([i64::MAX, i64::MAX, i64::MIN, i64::MIN], |b, q| {
            [
                b[0].min(q[0]),
                b[1].min(q[1]),
                b[2].max(q[0]),
                b[3].max(q[1]),
            ]
        })
}

/// A perturbation for corner or edge `k` of a raw offset, 8 to 1031 in [`positive_area`]'s units
/// (under 0.02 extent units): spread widely so that walls of neighbors on one line (and on 45°
/// lines, common in rounded small buildings) rarely end up on one line or touching.
fn perturbation(k: usize, kind: u64) -> f64 {
    let h = (k as u64 ^ kind << 40).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (8 + (h >> 54)) as f64
}

/// Turns under this away from a growing offset join the offset edge ends directly, like
/// i_overlay (see [`grow_convex_ring`]).
const RAW_BEVEL_TURN: f64 = 5.0 * std::f64::consts::PI / 180.0;

/// The raw offset (Clipper's method) of each ring of a shape (exterior and holes; open or closed
/// rings) by `dist` inward (negative: outward), in [`positive_area`]'s units: offset edges joined
/// by the mitre at corners turning away from the offset (cut at sharp ones) and through the
/// original corner at ones turning into it, so the region swept by each edge is a full strip.
/// Where the result winds positively is the offset shape. `salt` varies the perturbation. `None`
/// for degenerate rings or reversing corners.
fn raw_offset(shape: &[Vec<[f64; 2]>], dist: f64, salt: usize) -> Option<Vec<Vec<[i64; 2]>>> {
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let dot = |a: [f64; 2], b: [f64; 2]| a[0] * b[0] + a[1] * b[1];
    let sharp = -MITER_MIN_ANGLE.cos();
    let clip = 1.0 / (MITER_MIN_ANGLE / 2.0).tan();
    let slight = RAW_SLIGHT_TURN.cos();
    let bevel = RAW_BEVEL_TURN.cos();
    // 1 offsetting to the left (inward), -1 to the right.
    let side = dist.signum();
    // positive_area's units over extent units.
    let scale = OUTLINE_SCALE * PERTURB as f64;
    let max = (1i64 << 17) * PERTURB;
    let mut raw: Vec<Vec<[i64; 2]>> = Vec::with_capacity(shape.len());
    let mut corners = salt * 7;
    for (ri, ring) in shape.iter().enumerate() {
        let mut pts: Vec<[f64; 2]> = Vec::with_capacity(ring.len());
        for &q in ring {
            if pts.last() != Some(&q) {
                pts.push(q);
            }
        }
        while pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        let n = pts.len();
        if n < 3 {
            return None;
        }
        // Exteriors positive, holes negative: the shape is on the left of travel.
        let area2: f64 = (0..n).map(|i| cross(pts[i], pts[(i + 1) % n])).sum();
        if area2 == 0.0 {
            return None;
        }
        if (area2 > 0.0) != (ri == 0) {
            pts.reverse();
        }
        let mut u = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = dx.hypot(dy);
            u.push([dx / len, dy / len]);
        }
        // Each edge's offset differs by a few units of the perturbation, so that walls on one line
        // (on either side of a notch) are not offset onto one line; edges continuing almost
        // straight keep the amount, or their offset lines would meet far away.
        let mut extra = vec![0.0; n];
        let straight = 5f64.to_radians().cos();
        let first = (1..=n)
            .find(|&k| dot(u[k - 1], u[k % n]) < straight)
            .unwrap_or(0)
            % n;
        for j in 0..n {
            let k = (first + j) % n;
            let prev = (k + n - 1) % n;
            extra[k] = if j > 0 && dot(u[prev], u[k]) >= straight {
                extra[prev]
            } else {
                corners += 1;
                perturbation(corners, 0) / scale
            };
        }
        let off = |i: usize, p: [f64; 2]| {
            let t = dist + side * extra[i];
            [p[0] - u[i][1] * t, p[1] + u[i][0] * t]
        };
        let mut out: Vec<[i64; 2]> = Vec::with_capacity(n * 2);
        let mut push = |q: [f64; 2]| {
            let q = [(q[0] * scale).round() as i64, (q[1] * scale).round() as i64];
            if q[0].abs() > max || q[1].abs() > max {
                return false;
            }
            if out.last() != Some(&q) {
                out.push(q);
            }
            true
        };
        for k in 0..n {
            let i = (k + n - 1) % n;
            let (c, d) = (cross(u[i], u[k]), dot(u[i], u[k]));
            let p = pts[k];
            let (e, s) = (off(i, p), off(k, p));
            let ok = if c * side > 0.0 && d <= slight {
                // Into the offset: through the corner, moved out by a few units of the
                // perturbation (different per corner) so that such detours along one wall are
                // not collinear.
                corners += 1;
                let m = perturbation(corners, 1) / scale;
                let q = [
                    p[0] + (u[i][0] - u[k][0]) * m,
                    p[1] + (u[i][1] - u[k][1]) * m,
                ];
                push(e) && push(q) && push(s)
            } else if c * side < 0.0 && d < sharp {
                // Sharp corner away from the offset: mitre cut at clip * dist from the corner.
                let t = clip * dist.abs();
                push([e[0] + u[i][0] * t, e[1] + u[i][1] * t])
                    && push([s[0] - u[k][0] * t, s[1] - u[k][1] * t])
            } else if c.abs() < 1e-12 {
                d >= 0.0 && push(e) && push(s)
            } else if side < 0.0 && c * side < 0.0 && d > bevel {
                // Growing: join the ends of a slight turn directly.
                push(e) && push(s)
            } else {
                // Mitre: where the offset lines meet.
                let t = cross([s[0] - e[0], s[1] - e[1]], u[k]) / c;
                push([e[0] + u[i][0] * t, e[1] + u[i][1] * t])
            };
            if !ok {
                return None;
            }
        }
        while out.len() > 1 && out.first() == out.last() {
            out.pop();
        }
        if out.len() < 3 {
            return None;
        }
        raw.push(out);
    }
    Some(raw)
}

/// Squared distance from point p to segment ab.
fn seg_dist2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (ex, ey) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    ex * ex + ey * ey
}

/// Whether a point is inside an open ring (even-odd rule).
fn point_in_ring_f(p: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = ring.len();
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + n - 1) % n]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
    }
    inside
}

/// For each bbox (`[min x, min y, max x, max y]`), the others it overlaps, ascending: sweeps over
/// x in bands of y, as dense blocks group thousands of rings (a sweep over the whole height keeps
/// hundreds of them active).
fn overlapping(boxes: &[[i64; 4]]) -> Near {
    let apart = |a: [i64; 4], b: [i64; 4]| a[2] < b[0] || b[2] < a[0] || a[3] < b[1] || b[3] < a[1];
    let n = boxes.len();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    if n < 2 {
        return Near::from_pairs(n, &mut pairs);
    }
    let lo = boxes.iter().map(|b| b[1]).min().unwrap_or(0);
    let hi = boxes.iter().map(|b| b[3]).max().unwrap_or(0);
    // About as many bands as rings along y in a square block.
    let bands = (n.isqrt() / 2).clamp(1, 256) as i64;
    let span = hi - lo + 1;
    let band = |y: i64| ((y - lo) as i128 * bands as i128 / span as i128) as usize;
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by_key(|&r| boxes[r][0]);
    // Boxes per band, by min x.
    let mut start = vec![0usize; bands as usize + 1];
    for b in boxes {
        for k in band(b[1])..=band(b[3]) {
            start[k + 1] += 1;
        }
    }
    for k in 0..bands as usize {
        start[k + 1] += start[k];
    }
    let mut fill = start.clone();
    let mut members = vec![0usize; start[bands as usize]];
    for &r in &order {
        let b = boxes[r];
        for k in band(b[1])..=band(b[3]) {
            members[fill[k]] = r;
            fill[k] += 1;
        }
    }
    // Boxes reaching the sweep line, with their rings; those left behind are dropped while testing.
    let mut active: Vec<([i64; 4], usize)> = Vec::new();
    for k in 0..bands as usize {
        active.clear();
        for &r in &members[start[k]..start[k + 1]] {
            let b = boxes[r];
            let mut kept = 0;
            for m in 0..active.len() {
                let (c, s) = active[m];
                if c[2] < b[0] {
                    continue;
                }
                active[kept] = (c, s);
                kept += 1;
                // A pair overlapping in several bands counts in the band of its overlap's min y.
                if !apart(b, c) && band(b[1].max(c[1])) == k {
                    pairs.push((r, s));
                }
            }
            active.truncate(kept);
            active.push((b, r));
        }
    }
    Near::from_pairs(n, &mut pairs)
}

/// For each of `n` rings, the rings it may meet, ascending (all lists in one buffer).
struct Near {
    start: Vec<usize>,
    list: Vec<usize>,
}

impl Near {
    /// From unordered pairs (each listed once), consumed.
    fn from_pairs(n: usize, pairs: &mut Vec<(usize, usize)>) -> Near {
        let mut start = vec![0usize; n + 1];
        for &(a, b) in pairs.iter() {
            start[a + 1] += 1;
            start[b + 1] += 1;
        }
        for k in 0..n {
            start[k + 1] += start[k];
        }
        let mut fill = start.clone();
        let mut list = vec![0usize; start[n]];
        for &(a, b) in pairs.iter() {
            list[fill[a]] = b;
            fill[a] += 1;
            list[fill[b]] = a;
            fill[b] += 1;
        }
        pairs.clear();
        for k in 0..n {
            list[start[k]..start[k + 1]].sort_unstable();
        }
        Near { start, list }
    }
}

impl std::ops::Index<usize> for Near {
    type Output = [usize];
    fn index(&self, r: usize) -> &[usize] {
        &self.list[self.start[r]..self.start[r + 1]]
    }
}

/// A ring's edges ordered by their least x, to find those meeting a box.
#[derive(Clone)]
struct EdgeIndex {
    /// Edge bboxes (`[min x, min y, max x, max y]`) and edge numbers, by min x.
    edges: Vec<([i64; 4], usize)>,
    /// Widest edge.
    width: i64,
}

impl EdgeIndex {
    fn new(ring: &[[i64; 2]]) -> EdgeIndex {
        let n = ring.len();
        let mut edges: Vec<([i64; 4], usize)> = (0..n)
            .map(|i| {
                let (a, b) = (ring[i], ring[(i + 1) % n]);
                (
                    [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[0].max(b[0]),
                        a[1].max(b[1]),
                    ],
                    i,
                )
            })
            .collect();
        edges.sort_unstable_by_key(|e| e.0[0]);
        let width = edges.iter().map(|e| e.0[2] - e.0[0]).max().unwrap_or(0);
        EdgeIndex { edges, width }
    }

    /// Appends the edges whose bbox meets `b` (touching included), ascending.
    fn find(&self, b: [i64; 4], out: &mut Vec<usize>) {
        let from = self
            .edges
            .partition_point(|e| e.0[0] < b[0].saturating_sub(self.width));
        let start = out.len();
        for (e, i) in &self.edges[from..] {
            if e[0] > b[2] {
                break;
            }
            if e[2] >= b[0] && e[1] <= b[3] && b[1] <= e[3] {
                out.push(*i);
            }
        }
        out[start..].sort_unstable();
    }
}

/// Points from which [`positive_area`] finds a ring's crossings by a sweep or an [`EdgeIndex`]
/// rather than testing all pairs of edges.
const SWEEP_MIN_POINTS: usize = 64;

/// Scale of [`positive_area`]'s coordinates over 1/OUTLINE_SCALE units.
const PERTURB: i64 = 4096;

/// Unions grown rings (open, integers in 1/OUTLINE_SCALE units; exteriors with positive area,
/// holes negative) without i_overlay, about 3-5 times faster on z13 buildings (i_overlay's setup
/// dominates small groups, and its sweep slows on dense blocks of thousands of buildings). Cuts
/// each edge at intersections and links the parts on the boundary of the area with positive
/// winding (rings may cross themselves). `raw` holds the [`raw_offset`] by `-dist` of each of
/// `shapes`; rings still touching after the slight growth are perturbed again a few times. Returns
/// `None` (leave it to i_overlay) for rings that keep touching, or zero-width spikes. The result is
/// rounded to 1/OUTLINE_SCALE units like i_overlay; exteriors have positive area, holes negative,
/// and coordinates are divided by OUTLINE_SCALE.
fn union_rings(
    rings: &[Vec<IntPoint>],
    shapes: &[Vec<Vec<[f64; 2]>>],
    raw: Vec<Vec<Vec<[i64; 2]>>>,
    dist: f64,
) -> Option<Vec<Vec<Vec<[f64; 2]>>>> {
    // Max coordinate such that orientation tests (products of differences) fit in i64 after scaling
    // by PERTURB.
    const MAX_COORD: i32 = 1 << 17;
    if rings.iter().any(|r| r.len() < 3)
        || rings
            .iter()
            .flatten()
            .any(|q| q.x.abs() > MAX_COORD || q.y.abs() > MAX_COORD)
    {
        return None;
    }
    // Collinear edges and vertices on edges are common when growing adjacent buildings. Avoid them
    // by scaling coordinates by PERTURB and growing each ring by a slightly different amount (8-519
    // in 1/PERTURB units, under 0.001 px), spread widely so that a corner of one ring rarely lands
    // on another's edge. Growing rather than shifting means exactly touching rings overlap and
    // join.
    // Largest move of a corner relative to the growth (the mitre of a 162° turn, 1 + dot = 0.05).
    const MAX_SHIFT: f64 = 6.324_555_320_336_759;
    // Rings whose bboxes (widened by the growth, under 1 unit) overlap, in positive_area's units;
    // `raw` rings (already in them) follow `rings`, widened by RAW_SLACK so that they stay valid
    // when a shape's offset is perturbed again.
    let wide: Vec<[i64; 4]> = rings
        .iter()
        .map(|r| {
            r.iter()
                .fold([i64::MAX, i64::MAX, i64::MIN, i64::MIN], |b, q| {
                    let (x, y) = (q.x as i64, q.y as i64);
                    [
                        b[0].min(x - 1),
                        b[1].min(y - 1),
                        b[2].max(x + 1),
                        b[3].max(y + 1),
                    ]
                })
                .map(|v| v * PERTURB)
        })
        .chain(raw.iter().flatten().map(|r| {
            let b = int_bbox(r);
            [
                b[0] - RAW_SLACK,
                b[1] - RAW_SLACK,
                b[2] + RAW_SLACK,
                b[3] + RAW_SLACK,
            ]
        }))
        .collect();
    let near = overlapping(&wide);
    // Growth per ring. Neighbors growing by the same amount leave aligned walls (common in blocks
    // of buildings) exactly collinear, so take another amount where an earlier neighbor has it.
    let pick = |k: usize, m: usize| {
        let h = ((k + m * 211) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        8 + (h >> 55) as i64
    };
    let mut grow: Vec<i64> = Vec::with_capacity(rings.len());
    for k in 0..rings.len() {
        let nk = &near[k];
        let taken = |e: i64| nk.iter().take_while(|&&j| j < k).any(|&j| grow[j] == e);
        let e = (0..64)
            .map(|m| pick(k, m))
            .find(|&e| !taken(e))
            .unwrap_or(pick(k, 0));
        grow.push(e);
    }
    let grow_ring = |r: &[IntPoint], eps: i64| -> Option<Vec<[i64; 2]>> {
        let eps = eps as f64;
        let n = r.len();
        let unit = |a: IntPoint, b: IntPoint| {
            let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
            let len = dx.hypot(dy);
            // Outward direction for a positive-area ring (right of travel).
            [dy / len, -dx / len]
        };
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = (unit(r[(i + n - 1) % n], r[i]), unit(r[i], r[(i + 1) % n]));
            let dot = a[0] * b[0] + a[1] * b[1];
            // Leave reversing corners to i_overlay (including NaN from zero-length edges).
            if (1.0 + dot).partial_cmp(&1e-6) != Some(std::cmp::Ordering::Greater) {
                return None;
            }
            // The mitre of a sharp corner (narrow notches are common in grown building outlines)
            // reaches far; limit the move to that of a 162° turn (under 0.8 units). The ring still
            // contains the original.
            let k = eps / (1.0 + dot) * (MAX_SHIFT / (2.0 / (1.0 + dot)).sqrt()).min(1.0);
            out.push([
                r[i].x as i64 * PERTURB + ((a[0] + b[0]) * k).round() as i64,
                r[i].y as i64 * PERTURB + ((a[1] + b[1]) * k).round() as i64,
            ]);
        }
        Some(out)
    };
    let mut pts: Vec<Vec<[i64; 2]>> = Vec::with_capacity(wide.len());
    for (r, &e) in rings.iter().zip(&grow) {
        pts.push(grow_ring(r, e)?);
    }
    // The shape of each raw ring, and each shape's first ring.
    let mut owner = Vec::with_capacity(wide.len() - rings.len());
    let mut first = Vec::with_capacity(raw.len());
    for (s, r) in raw.into_iter().enumerate() {
        first.push(pts.len());
        owner.extend(std::iter::repeat_n(s, r.len()));
        pts.extend(r);
    }
    // Rings may still touch where coordinates coincide exactly (such as walls on one line offset by
    // the same amount). Perturb one of the two again (alternating) and retry.
    let mut tries = vec![0; shapes.len()];
    for attempt in 0..UNION_ATTEMPTS {
        let mut touching = None;
        if let Some(u) = positive_area(&pts, &near, &mut touching) {
            return Some(u);
        }
        let (a, b) = touching?;
        if attempt + 1 == UNION_ATTEMPTS {
            break;
        }
        let r = if attempt % 2 == 0 { b } else { a };
        if r < rings.len() {
            let taken =
                |e: i64| e == grow[r] || near[r].iter().any(|&j| j < rings.len() && grow[j] == e);
            let e = (64..128)
                .map(|m| pick(r, m + attempt * 64))
                .find(|&e| !taken(e))?;
            grow[r] = e;
            pts[r] = grow_ring(&rings[r], e)?;
        } else {
            let s = owner[r - rings.len()];
            tries[s] += 1;
            let new = raw_offset(&shapes[s], -dist, raw_salt(s, tries[s]))?;
            for (i, ring) in new.into_iter().enumerate() {
                let (b, w) = (int_bbox(&ring), wide[first[s] + i]);
                if b[0] < w[0] || b[1] < w[1] || b[2] > w[2] || b[3] > w[3] {
                    return None;
                }
                pts[first[s] + i] = ring;
            }
        }
    }
    None
}

/// How often [`union_rings`] perturbs touching rings again before giving up.
const UNION_ATTEMPTS: usize = 6;

/// Slack around raw offset rings' bboxes in [`union_rings`], in [`positive_area`]'s units (1
/// extent unit): another perturbation moves corners far less (the perturbation's 1031 units
/// spread over a mitre of a 5° turn are about 12k).
const RAW_SLACK: i64 = OUTLINE_SCALE as i64 * PERTURB;

/// The salt of [`raw_offset`] for shape `k` of a group in its `attempt`th perturbation.
fn raw_salt(k: usize, attempt: usize) -> usize {
    1 + k * 13 + attempt * 0x10_0000
}

/// The boundary of where `pts` (rings in 1/(OUTLINE_SCALE·PERTURB) units, perturbed so that no
/// vertex lies on another edge) wind positively, as shapes (exterior positive, holes negative)
/// rounded to 1/OUTLINE_SCALE units and in extent units. `near[r]` lists the rings whose bbox may
/// meet ring r's, ascending. Rings may cross themselves and each other. `None` where an edge
/// touches another (then `touching` names their rings) or a corner reverses.
fn positive_area(
    pts: &[Vec<[i64; 2]>],
    near: &Near,
    touching: &mut Option<(usize, usize)>,
) -> Option<Vec<Vec<Vec<[f64; 2]>>>> {
    AREA_SCRATCH.with_borrow_mut(|scratch| {
        let out = positive_area_in(pts, near, touching, scratch);
        scratch.trim();
        out
    })
}

/// Working buffers of [`positive_area`], kept per thread (it runs for many small groups, and
/// allocating them each time was a few percent of building merge time).
#[derive(Default)]
struct AreaScratch {
    bbox: Vec<[i64; 4]>,
    offs: Vec<usize>,
    verts: Vec<[f64; 2]>,
    eboxes: Vec<[i64; 4]>,
    splits: Vec<(usize, f64, usize, i32)>,
    sorted: Vec<(usize, f64, usize, i32)>,
    order: Vec<usize>,
    active: Vec<usize>,
    pairs: Vec<(usize, usize)>,
    found: Vec<usize>,
    js: Vec<usize>,
    cand: Vec<usize>,
    start: Vec<usize>,
    fill: Vec<usize>,
    next: Vec<usize>,
    used: Vec<bool>,
    ring: Vec<[i64; 2]>,
}

impl AreaScratch {
    /// Frees buffers grown by a very large group.
    fn trim(&mut self) {
        const KEEP: usize = 1 << 16;
        if self.verts.capacity() > KEEP || self.splits.capacity() > KEEP {
            *self = AreaScratch::default();
        }
    }
}

thread_local! {
    static AREA_SCRATCH: std::cell::RefCell<AreaScratch> = Default::default();
}

fn positive_area_in(
    pts: &[Vec<[i64; 2]>],
    near: &Near,
    touching: &mut Option<(usize, usize)>,
    scratch: &mut AreaScratch,
) -> Option<Vec<Vec<Vec<[f64; 2]>>>> {
    let AreaScratch {
        bbox,
        offs,
        verts,
        eboxes,
        splits,
        sorted,
        order,
        active,
        pairs,
        found,
        js,
        cand,
        start,
        fill,
        next,
        used,
        ring,
    } = scratch;
    for v in [
        &mut *offs,
        &mut *order,
        &mut *active,
        &mut *found,
        &mut *js,
        &mut *cand,
    ] {
        v.clear();
    }
    bbox.clear();
    verts.clear();
    eboxes.clear();
    splits.clear();
    pairs.clear();
    let total: usize = pts.iter().map(Vec::len).sum();
    let apart = |a: [i64; 4], b: [i64; 4]| a[2] < b[0] || b[2] < a[0] || a[3] < b[1] || b[3] < a[1];
    let orient = |a: [i64; 2], b: [i64; 2], c: [i64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    for r in pts {
        let n = r.len();
        let area2: i128 = (0..n)
            .map(|i| orient(r[0], r[i], r[(i + 1) % n]) as i128)
            .sum();
        if area2 == 0 {
            return None;
        }
        let mut b = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
        for q in r {
            b = [
                b[0].min(q[0]),
                b[1].min(q[1]),
                b[2].max(q[0]),
                b[3].max(q[1]),
            ];
        }
        bbox.push(b);
    }
    // Vertices: the original points (point i of ring r is offs[r] + i) followed by intersections.
    // Edge offs[r] + i runs from point i to the next.
    // Edge bboxes (`eboxes`), indexed like the edges.
    for r in pts {
        offs.push(verts.len());
        verts.extend(r.iter().map(|q| [q[0] as f64, q[1] as f64]));
        let n = r.len();
        eboxes.extend((0..n).map(|i| {
            let (a, b) = (r[i], r[(i + 1) % n]);
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[0].max(b[0]),
                a[1].max(b[1]),
            ]
        }));
    }
    // Intersections: (edge, position along it, vertex, change in the other ring's winding: +1
    // passing to the left of its edge, -1 to the right).
    // Tests edge i of ring r1 against edge j of ring r2 (i < j in one ring), whose bboxes
    // overlap, recording a crossing. `None` where they touch.
    let mut test = |r1: usize, i: usize, r2: usize, j: usize| -> Option<()> {
        let (p1, p2) = (&pts[r1], &pts[r2]);
        let n1 = p1.len();
        let (a, b) = (p1[i], p1[(i + 1) % n1]);
        let (c, d) = (p2[j], p2[(j + 1) % p2.len()]);
        let (o1, o2) = (orient(a, b, c), orient(a, b, d));
        if r1 == r2 && (j == i + 1 || (i == 0 && j == n1 - 1)) {
            // Adjacent edges share one point; leave reversing or collinear continuations to
            // i_overlay.
            if (if j == i + 1 { o2 } else { o1 }) == 0 {
                *touching = Some((r1, r1));
                return None;
            }
            return Some(());
        }
        let (o3, o4) = (orient(c, d, a), orient(c, d, b));
        if o1 == 0 || o2 == 0 || o3 == 0 || o4 == 0 {
            // A zero puts an endpoint on the other edge's line. Segments meet only crossing
            // properly (all nonzero) or with an endpoint on the other segment: leave touching to
            // i_overlay, and go on when the point lies beyond the segment (such as walls on one
            // line on either side of a notch).
            let on = |p: [i64; 2], q: [i64; 2], r: [i64; 2]| {
                p[0] >= q[0].min(r[0])
                    && p[0] <= q[0].max(r[0])
                    && p[1] >= q[1].min(r[1])
                    && p[1] <= q[1].max(r[1])
            };
            let touch = (o1 == 0 && on(c, a, b))
                || (o2 == 0 && on(d, a, b))
                || (o3 == 0 && on(a, c, d))
                || (o4 == 0 && on(b, c, d));
            if touch {
                *touching = Some((r1, r2));
                return None;
            }
            return Some(());
        }
        if (o1 > 0) == (o2 > 0) || (o3 > 0) == (o4 > 0) {
            return Some(());
        }
        let t = o3 as f64 / (o3 - o4) as f64;
        let u = o1 as f64 / (o1 - o2) as f64;
        let v = verts.len();
        verts.push([
            a[0] as f64 + t * (b[0] - a[0]) as f64,
            a[1] as f64 + t * (b[1] - a[1]) as f64,
        ]);
        // Rings have positive area, so crossing to the left of the other edge enters the other
        // ring.
        splits.push((offs[r1] + i, t, v, if o4 > 0 { 1 } else { -1 }));
        splits.push((offs[r2] + j, u, v, if o2 > 0 { 1 } else { -1 }));
        Some(())
    };
    // Large rings' edges by x, built when first needed.
    let mut xindex: Vec<Option<EdgeIndex>> = vec![None; pts.len()];
    fn index<'a>(
        r: usize,
        xindex: &'a mut [Option<EdgeIndex>],
        pts: &[Vec<[i64; 2]>],
    ) -> &'a EdgeIndex {
        xindex[r].get_or_insert_with(|| EdgeIndex::new(&pts[r]))
    }
    for (r1, p1) in pts.iter().enumerate() {
        let n1 = p1.len();
        let e1 = &eboxes[offs[r1]..offs[r1] + n1];
        // The ring itself, then overlapping later rings (the order of a scan over all pairs, which
        // numbers the intersections and so decides where output rings start).
        if n1 >= SWEEP_MIN_POINTS {
            // Large rings (offsets of dense blocks) against themselves: pairs of edges whose
            // bboxes overlap from a sweep over x, in scan order.
            let boxes = e1;
            order.clear();
            order.extend(0..n1);
            order.sort_unstable_by_key(|&i| boxes[i][0]);
            active.clear();
            pairs.clear();
            for &i in order.iter() {
                let b = boxes[i];
                active.retain(|&j| boxes[j][2] >= b[0]);
                for &j in active.iter() {
                    let c = boxes[j];
                    if c[1] <= b[3] && b[1] <= c[3] {
                        pairs.push((i.min(j), i.max(j)));
                    }
                }
                active.push(i);
            }
            pairs.sort_unstable();
            for &(i, j) in pairs.iter() {
                test(r1, i, r1, j)?;
            }
        } else {
            for i in 0..n1 {
                for j in i + 1..n1 {
                    if !apart(e1[i], e1[j]) {
                        test(r1, i, r1, j)?;
                    }
                }
            }
        }
        for r2 in near[r1].iter().copied().filter(|&r2| r2 > r1) {
            let n2 = pts[r2].len();
            let e2 = &eboxes[offs[r2]..offs[r2] + n2];
            // Edges of r1 meeting r2's bbox, ascending.
            let is = &mut *found;
            is.clear();
            if n1 >= SWEEP_MIN_POINTS {
                index(r1, &mut xindex, pts).find(bbox[r2], is);
            } else {
                is.extend((0..n1).filter(|&i| !apart(e1[i], bbox[r2])));
            }
            if is.is_empty() {
                continue;
            }
            if n2 < SWEEP_MIN_POINTS {
                // Only r2's edges meeting r1's bbox can meet r1's edges.
                cand.clear();
                cand.extend((0..n2).filter(|&j| !apart(e2[j], bbox[r1])));
            }
            for &i in is.iter() {
                if n2 >= SWEEP_MIN_POINTS {
                    js.clear();
                    index(r2, &mut xindex, pts).find(e1[i], js);
                    for &j in js.iter() {
                        test(r1, i, r2, j)?;
                    }
                } else {
                    for &j in cand.iter() {
                        if !apart(e1[i], e2[j]) {
                            test(r1, i, r2, j)?;
                        }
                    }
                }
            }
        }
    }
    // Order by edge, then position along it: bucket by edge (a few splits each), then sort.
    {
        start.clear();
        start.resize(total + 1, 0);
        for s in splits.iter() {
            start[s.0 + 1] += 1;
        }
        for e in 0..total {
            start[e + 1] += start[e];
        }
        fill.clear();
        fill.extend_from_slice(start);
        sorted.clear();
        sorted.resize(splits.len(), (0, 0.0, 0, 0));
        for s in splits.iter() {
            sorted[fill[s.0]] = *s;
            fill[s.0] += 1;
        }
        for e in 0..total {
            let part = &mut sorted[start[e]..start[e + 1]];
            if part.len() > 1 {
                part.sort_unstable_by(|x, y| x.1.total_cmp(&y.1));
            }
        }
        std::mem::swap(splits, sorted);
    }
    // Winding number of all rings just right of the start of ring r's first edge: at a point P
    // beside the edge's midpoint M (coordinates doubled to stay integers), P = M + δ·n for the
    // edge's right normal n and an infinitesimal δ, less the crossings before the midpoint. `None`
    // if that is undecided (an edge along n through M).
    let start_winding = |r: usize| -> Option<i32> {
        let p = &pts[r];
        let (a, b) = (p[0], p[1]);
        let m = [a[0] + b[0], a[1] + b[1]];
        let nrm = [b[1] - a[1], a[0] - b[0]];
        // Whether a (doubled) y is at most P's.
        let below = |y: i64| y < m[1] || (y == m[1] && nrm[1] >= 0);
        // Side of P relative to c -> d: positive left.
        let side = |c: [i64; 2], d: [i64; 2]| {
            let (ex, ey) = ((d[0] - c[0]) as i128, (d[1] - c[1]) as i128);
            let o = 2 * ex * (m[1] - 2 * c[1]) as i128 - 2 * ey * (m[0] - 2 * c[0]) as i128;
            if o != 0 {
                o.signum()
            } else {
                (ex * nrm[1] as i128 - ey * nrm[0] as i128).signum()
            }
        };
        let mut w = 0;
        for s in std::iter::once(r).chain(near[r].iter().copied()) {
            let bb = bbox[s];
            if m[0] > 2 * bb[2] || m[1] < 2 * bb[1] - 1 || m[1] > 2 * bb[3] + 1 {
                continue;
            }
            let q = &pts[s];
            let n = q.len();
            for i in 0..n {
                let (c, d) = (q[i], q[(i + 1) % n]);
                let (cb, db) = (below(2 * c[1]), below(2 * d[1]));
                if cb == db {
                    continue;
                }
                match side(c, d) {
                    0 => return None,
                    o if cb && o > 0 => w += 1,
                    o if db && o < 0 => w -= 1,
                    _ => {}
                }
            }
        }
        Some(w)
    };
    // Cut edges at intersections, keep the parts on the boundary, and link start to end. The
    // winding just right of each part is computed at each ring's start and updated at each
    // intersection; a part is on the boundary of the area with positive winding where it is 0 (its
    // left has 1). Self-intersecting rings work too.
    next.clear();
    next.resize(verts.len(), usize::MAX);
    let mut kept = 0;
    let mut k = 0;
    for (r, p) in pts.iter().enumerate() {
        let n = p.len();
        let first = offs[r];
        let before_mid: i32 = splits[k..]
            .iter()
            .take_while(|s| s.0 == first && s.1 < 0.5)
            .map(|s| s.3)
            .sum();
        let start = start_winding(r)? - before_mid;
        let mut d = start;
        for i in 0..n {
            let e = offs[r] + i;
            let mut u = e;
            loop {
                let (v, delta) = match splits.get(k) {
                    Some(&(se, _, v, delta)) if se == e => {
                        k += 1;
                        (v, delta)
                    }
                    _ => (offs[r] + (i + 1) % n, 0),
                };
                if d == 0 {
                    if next[u] != usize::MAX {
                        return None;
                    }
                    next[u] = v;
                    kept += 1;
                }
                d += delta;
                u = v;
                if delta == 0 {
                    break;
                }
            }
        }
        if d != start {
            return None;
        }
    }
    // b lies between a and c, and a -> b -> c is straight.
    let straight = |a: [i64; 2], b: [i64; 2], c: [i64; 2]| {
        orient(a, b, c) == 0 && (b[0] - a[0]) * (c[0] - b[0]) + (b[1] - a[1]) * (c[1] - b[1]) > 0
    };
    used.clear();
    used.resize(verts.len(), false);
    let mut outers: Vec<(f64, Vec<[f64; 2]>)> = Vec::new();
    let mut holes: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut walked = 0;
    for start in 0..verts.len() {
        if next[start] == usize::MAX || used[start] {
            continue;
        }
        // Round to integers in 1/OUTLINE_SCALE units like i_overlay, removing duplicate and
        // collinear points (this removes the tiny edges from the growth perturbation; without
        // rounding i_overlay's outline can return odd shapes).
        ring.clear();
        let mut v = start;
        let mut len = 0;
        while !used[v] {
            used[v] = true;
            len += 1;
            let q = [
                (verts[v][0] / PERTURB as f64).round() as i64,
                (verts[v][1] / PERTURB as f64).round() as i64,
            ];
            ring.push(q);
            // Remove points equal to the previous one or continuing straight. Keep reversals (thin
            // slits whose width rounded to 0): slits are boundary too and open up when shrinking
            // (as in JTS and i_overlay).
            while ring.len() >= 2 && ring[ring.len() - 1] == ring[ring.len() - 2] {
                ring.pop();
            }
            while ring.len() >= 3 {
                let m = ring.len();
                if !straight(ring[m - 3], ring[m - 2], ring[m - 1]) {
                    break;
                }
                ring.remove(m - 2);
            }
            v = next[v];
            if v == usize::MAX {
                return None;
            }
        }
        if v != start {
            return None;
        }
        walked += len;
        // Clean up around the start point the same way.
        loop {
            let m = ring.len();
            if m < 3 {
                break;
            }
            if ring[m - 1] == ring[0] || straight(ring[m - 2], ring[m - 1], ring[0]) {
                ring.pop();
            } else if straight(ring[m - 1], ring[0], ring[1]) {
                ring.remove(0);
            } else {
                break;
            }
        }
        if ring.len() < 3 {
            continue;
        }
        let n = ring.len();
        let area2: i128 = (0..n)
            .map(|i| orient(ring[0], ring[i], ring[(i + 1) % n]) as i128)
            .sum();
        if area2 == 0 {
            continue;
        }
        let area = area2 as f64;
        let ring: Vec<[f64; 2]> = ring
            .iter()
            .map(|q| [q[0] as f64 / OUTLINE_SCALE, q[1] as f64 / OUTLINE_SCALE])
            .collect();
        if area > 0.0 {
            outers.push((area, ring));
        } else {
            holes.push(ring);
        }
    }
    if walked != kept {
        return None;
    }
    // Each hole goes into the smallest exterior containing it.
    if holes.is_empty() {
        return Some(outers.into_iter().map(|(_, r)| vec![r]).collect());
    }
    let mut order: Vec<usize> = (0..outers.len()).collect();
    order.sort_by(|&a, &b| outers[a].0.total_cmp(&outers[b].0));
    let outer_bbox: Vec<[f64; 4]> = outers
        .iter()
        .map(|(_, r)| {
            r.iter()
                .fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, q| {
                    [
                        b[0].min(q[0]),
                        b[1].min(q[1]),
                        b[2].max(q[0]),
                        b[3].max(q[1]),
                    ]
                })
        })
        .collect();
    let mut shapes: Vec<Vec<Vec<[f64; 2]>>> = outers.into_iter().map(|(_, r)| vec![r]).collect();
    for h in holes {
        let p = h[0];
        let k = *order.iter().find(|&&k| {
            let b = outer_bbox[k];
            p[0] >= b[0]
                && p[0] <= b[2]
                && p[1] >= b[1]
                && p[1] <= b[3]
                && point_in_ring_f(p, &shapes[k][0])
        })?;
        shapes[k].push(h);
    }
    Some(shapes)
}

fn grow_and_shrink(polys: &[TilePolygon], dist: f64) -> Vec<TilePolygon> {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::core::overlay::Overlay;
    use i_overlay::core::solver::Solver;
    use i_overlay::mesh::float::outline::offset::OutlineOffset;
    use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};

    // Keep mitre corners (Planetiler's JTS buffer is mitre too). Bevel is about 20% faster but
    // trims building corners, adds vertices, and fills reflex corners between buildings, adding ~3%
    // area.
    let join = LineJoin::Miter(MITER_MIN_ANGLE);
    // Fix the integer scale at 1/16 unit (by default i_overlay picks the largest i32 scale for the
    // bbox). Output is rounded to integer extent units, so this is precise enough and ~15% faster
    // due to fewer tiny intersections (z13 building merging is 90% of tile assembly CPU in a Japan
    // OMT build).
    let outline = |shapes: &Vec<Vec<Vec<[f64; 2]>>>, d: f64| {
        let style = OutlineStyle::new(d).line_join(join.clone());
        shapes
            .outline_fixed_scale(&style, OUTLINE_SCALE)
            .unwrap_or_else(|_| shapes.outline(&style))
    };
    // Grow: convex hole-free polygons (most buildings) just need their corners pushed out, so
    // compute them here. (i_overlay's outline resolves overlaps per contour and is slow for many
    // small polygons.)
    let mut grown: Vec<Vec<IntPoint>> = Vec::new();
    let mut rest: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    let to_int = |q: [f64; 2]| {
        IntPoint::new(
            (q[0] * OUTLINE_SCALE).round() as i32,
            (q[1] * OUTLINE_SCALE).round() as i32,
        )
    };
    for p in polys {
        if let [ring] = p.as_slice()
            && let Some(g) = grow_convex_ring(ring, dist)
        {
            grown.push(g.into_iter().map(to_int).collect());
            continue;
        }
        if p.first().is_none_or(|r| r.len() < 4) {
            continue;
        }
        // i_overlay contours are open (first point not repeated). Pass exteriors positive and holes
        // negative: tile polygons may be inconsistently oriented, and a reversed exterior would be
        // treated as a hole and vanish.
        rest.push(
            p.iter()
                .enumerate()
                .filter(|(_, r)| r.len() >= 4)
                .map(|(i, r)| {
                    let pts = r[..r.len() - 1].iter().map(|q| [q[0] as f64, q[1] as f64]);
                    if (ring_area2(r) > 0) == (i == 0) {
                        pts.collect()
                    } else {
                        pts.rev().collect()
                    }
                })
                .collect(),
        );
    }
    // The others grow by their raw offset, which the union resolves (rings winding over themselves
    // included); i_overlay grows only those it cannot handle.
    let mut raw: Vec<Vec<Vec<[i64; 2]>>> = Vec::new();
    let mut raw_shapes: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    let mut slow: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    for shape in rest {
        // Perturbed differently per polygon, so that walls of neighbors on one line are not
        // offset onto one line.
        match raw_offset(&shape, -dist, raw_salt(raw_shapes.len(), 0)) {
            Some(r) => {
                raw.push(r);
                raw_shapes.push(shape);
            }
            None => slow.push(shape),
        }
    }
    if !slow.is_empty() {
        grown.extend(
            outline(&slow, dist)
                .into_iter()
                .flatten()
                .map(|c| c.into_iter().map(to_int).collect()),
        );
    }
    // Union the grown polygons with union_rings (all but 0.4% of Tokyo z13 building groups). For
    // the rest, i_overlay's Frag solver is faster for groups with many points (dense blocks), the
    // default for smaller ones.
    let united = union_rings(&grown, &raw_shapes, raw, dist);
    let grown: Vec<Vec<Vec<[f64; 2]>>> = match united {
        Some(u) => u,
        None => {
            if !raw_shapes.is_empty() {
                grown.extend(
                    outline(&raw_shapes, dist)
                        .into_iter()
                        .flatten()
                        .map(|c| c.into_iter().map(to_int).collect()),
                );
            }
            let points: usize = grown.iter().map(Vec::len).sum();
            let solver = if points >= FRAG_MIN_POINTS {
                Solver::FRAG
            } else {
                Solver::AUTO
            };
            Overlay::new_custom(grown.len(), Default::default(), solver)
                .simplify_source(&grown, FillRule::Positive)
                .into_iter()
                .map(|shape| {
                    shape
                        .into_iter()
                        .map(|c| {
                            c.into_iter()
                                .map(|q| [q.x as f64 / OUTLINE_SCALE, q.y as f64 / OUTLINE_SCALE])
                                .collect()
                        })
                        .collect()
                })
                .collect()
        }
    };
    // Shrink: per union result, intersect the offset edge lines (i_overlay's outline resolves
    // overlaps per shape and is slow; this handles 70% of Hokkaido z13 buildings). Most of the
    // rest (splitting at necks, rings meeting, large blocks) take the raw offset; only shapes
    // neither can handle go to i_overlay (2% of the points of Tokyo z13 buildings).
    let mut shrunk: Vec<Vec<Vec<[f64; 2]>>> = Vec::with_capacity(grown.len());
    let mut rest: Vec<Vec<Vec<[f64; 2]>>> = Vec::new();
    for shape in grown {
        if let Some(s) = shrink_shape(&shape, dist) {
            shrunk.push(s);
        } else if let Some(s) = shrink_raw(&shape, dist) {
            shrunk.extend(s);
        } else {
            rest.push(shape);
        }
    }
    if !rest.is_empty() {
        shrunk.extend(outline(&rest, -dist));
    }

    shrunk
        .into_iter()
        .map(|shape| {
            shape
                .into_iter()
                .filter(|c| c.len() >= 3)
                .filter_map(|mut c| {
                    // Growing and shrinking adds tiny vertices at corners; simplify at 0.1 px.
                    c.push(c[0]);
                    let c = simplify(&c, SIMPLIFY_AFTER_MERGE);
                    (c.len() >= 4).then(|| {
                        c.iter()
                            .map(|q| [q[0].round() as i32, q[1].round() as i32])
                            .collect::<Vec<[i32; 2]>>()
                    })
                })
                .collect::<TilePolygon>()
        })
        .filter(|p| !p.is_empty())
        .collect()
}

// Label line merging (ported from planetiler-openmaptiles' transportation_name; BSD-3-Clause).

/// Joins lines with identical attributes with [`crate::loopmerge::loop_line_merge`] (Planetiler's
/// `FeatureMerge.mergeLineStrings`: collapses small loops such as dual carriageways, drops stubs,
/// and joins straight continuations at junctions), drops lines shorter than `min_length(attrs)`,
/// and removes detail beyond `buffer` outside the tile.
///
/// Groups by attributes only, ignoring sort_key. The result is placed at the group's first
/// feature, keeping its sort_key, with [`merged_id`] when 2+ were merged. Length, tolerance and
/// buffer are in extent units.
pub fn merge_lines_loop(
    features: &mut Vec<TileFeature>,
    min_length: impl Fn(&[(String, Value)]) -> f64,
    tolerance: f64,
    buffer: f64,
) {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_key: HashMap<Vec<u8>, usize> = HashMap::default();
    let mut group_of = vec![usize::MAX; features.len()];
    for (i, f) in features.iter().enumerate() {
        if !matches!(f.geometry, TileGeometry::Line(_)) {
            continue;
        }
        let mut key = Vec::new();
        encode_attrs(&mut key, f.attrs.iter().map(|(k, v)| (k.as_str(), v)));
        let g = *by_key.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
        group_of[i] = g;
    }
    if groups.is_empty() {
        return;
    }
    let mut slots: Vec<Option<TileFeature>> =
        std::mem::take(features).into_iter().map(Some).collect();
    let mut merged: Vec<Option<TileFeature>> = groups
        .iter()
        .map(|members| {
            let first = slots[members[0]].as_ref().unwrap();
            let limit = min_length(&first.attrs);
            // A single line with nothing to clip, drop or simplify is kept as is (same shortcut as
            // the Java code).
            if members.len() == 1 && buffer <= 0.0 && limit <= 0.0 && tolerance < 0.0 {
                return slots[members[0]].take();
            }
            let (id, sort_key, attrs) = (
                group_id(first.id, members.len()),
                first.sort_key,
                first.attrs.clone(),
            );
            let mut lines: Vec<Vec<IPoint>> = Vec::new();
            for &i in members {
                if let Some(TileFeature {
                    geometry: TileGeometry::Line(ls),
                    ..
                }) = slots[i].as_mut()
                {
                    lines.append(ls);
                }
            }
            let merged = crate::loopmerge::loop_line_merge(
                lines,
                &crate::loopmerge::LoopMerge {
                    min_length: limit,
                    loop_min_length: limit,
                    // 0.5 px
                    stub_min_length: limit.min(0.5 * crate::geom::PX),
                    tolerance,
                    merge_strokes: true,
                },
            );
            let mut out = Vec::new();
            for l in merged {
                if buffer.is_finite() && buffer >= 0.0 {
                    out.extend(remove_detail_outside_tile(&l, buffer));
                } else {
                    out.push(l);
                }
            }
            (!out.is_empty()).then_some(TileFeature {
                id,
                sort_key,
                attrs,
                geometry: TileGeometry::Line(out),
            })
        })
        .collect();
    for (i, slot) in slots.iter_mut().enumerate() {
        let g = group_of[i];
        if g == usize::MAX {
            features.extend(slot.take());
        } else if groups[g][0] == i {
            features.extend(merged[g].take());
        }
    }
}

/// Merging for label lines. Joins lines with identical attributes (not at junctions of 3+), drops
/// lines shorter than `min_length(attrs)`, simplifies, and removes detail beyond `buffer` outside
/// the tile (Planetiler's FeatureMerge.mergeLineStrings).
///
/// Unlike core's `merge_lines`, joins across different sort_keys and also drops short lines
/// connected to others (so names are not placed on lines too short to fit them). Length is
/// measured on lines clipped with a wide buffer (at z6-11 as wide as MIN_LENGTH); only the part
/// within a narrow buffer (8 px) is output. Length, tolerance and buffer are in extent units.
pub fn merge_label_lines(
    features: &mut Vec<TileFeature>,
    min_length: impl Fn(&[(String, Value)]) -> f64,
    tolerance: f64,
    buffer: f64,
    snap: i32,
) {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut by_key: HashMap<Vec<u8>, usize> = HashMap::default();
    let mut group_of = vec![usize::MAX; features.len()];
    for (i, f) in features.iter().enumerate() {
        if !matches!(f.geometry, TileGeometry::Line(_)) {
            continue;
        }
        let mut key = Vec::new();
        encode_attrs(&mut key, f.attrs.iter().map(|(k, v)| (k.as_str(), v)));
        let g = *by_key.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
        group_of[i] = g;
    }
    if groups.is_empty() {
        return;
    }
    let mut slots: Vec<Option<TileFeature>> =
        std::mem::take(features).into_iter().map(Some).collect();
    let mut merged: Vec<Option<TileFeature>> = groups
        .iter()
        .map(|members| {
            let mut lines: Vec<Vec<IPoint>> = Vec::new();
            for &i in members {
                if let Some(TileFeature {
                    geometry: TileGeometry::Line(ls),
                    ..
                }) = slots[i].as_mut()
                {
                    lines.append(ls);
                }
            }
            let first = slots[members[0]].as_ref().unwrap();
            let limit = min_length(&first.attrs);
            let mut out = Vec::new();
            for l in join_lines_collapsed(lines, snap) {
                if line_length_hypot(&l) < limit {
                    continue;
                }
                let l = if l.len() > 2 && tolerance > 0.0 {
                    let pts: Vec<Point> = l.iter().map(|p| [p[0] as f64, p[1] as f64]).collect();
                    simplify(&pts, tolerance)
                        .iter()
                        .map(|p| [p[0] as i32, p[1] as i32])
                        .collect()
                } else {
                    l
                };
                out.extend(remove_detail_outside_tile(&l, buffer));
            }
            (!out.is_empty()).then(|| TileFeature {
                id: group_id(first.id, members.len()),
                sort_key: first.sort_key,
                attrs: first.attrs.clone(),
                geometry: TileGeometry::Line(out),
            })
        })
        .collect();
    for (i, slot) in slots.iter_mut().enumerate() {
        let g = group_of[i];
        if g == usize::MAX {
            features.extend(slot.take());
        } else if groups[g][0] == i {
            features.extend(merged[g].take());
        }
    }
}

/// Joins lines where 2 endpoints meet, never at junctions of 3+ (JTS LineMerger).
///
/// Planetiler keeps fine coordinates during post-processing, but here they are rounded to integer
/// extent units, so at low zooms the endpoints of both directions of a road (e.g. around bridges)
/// land on the same or adjacent points and look like junctions. To undo this:
/// - where 4 ends meet and split into 2 straight pairs, each pair is joined
/// - ends not joined at a single point are grouped with ends at nearby points within `snap`
///   (Chebyshev distance) and joined by the same rules (2 ends join, 4 ends split into 2 pairs)
pub fn join_lines_collapsed(lines: Vec<Vec<IPoint>>, snap: i32) -> Vec<Vec<IPoint>> {
    let lines: Vec<Vec<IPoint>> = lines.into_iter().filter(|l| l.len() >= 2).collect();
    let n_ends = lines.len() * 2;
    // End: line index × 2 + (0: start, 1: end).
    let point_of = |e: usize| {
        let l = &lines[e / 2];
        if e.is_multiple_of(2) {
            l[0]
        } else {
            l[l.len() - 1]
        }
    };
    // Unit direction from an end into its line, using a point at least 4 away to reduce rounding
    // effects.
    let dir_of = |e: usize| {
        let l = &lines[e / 2];
        let p = point_of(e);
        let mut it: Box<dyn Iterator<Item = &IPoint>> = if e.is_multiple_of(2) {
            Box::new(l.iter().skip(1))
        } else {
            Box::new(l.iter().rev().skip(1))
        };
        let mut q = p;
        for &r in &mut it {
            q = r;
            if ((q[0] - p[0]) as f64).hypot((q[1] - p[1]) as f64) >= 4.0 {
                break;
            }
        }
        let (dx, dy) = ((q[0] - p[0]) as f64, (q[1] - p[1]) as f64);
        let len = dx.hypot(dy);
        if len > 0.0 {
            [dx / len, dy / len]
        } else {
            [0.0, 0.0]
        }
    };
    // End -> partner end it joins.
    let mut partner = vec![usize::MAX; n_ends];
    // Join a group of 2 ends, or split 4 ends into 2 straight pairs.
    let pair_up = |ends: &[usize], partner: &mut Vec<usize>| match *ends {
        [a, b] => {
            partner[a] = b;
            partner[b] = a;
        }
        [a, b, c, d] => {
            // Smaller when the directions are opposite (continuing straight).
            let straight = |x: usize, y: usize| {
                let (u, v) = (dir_of(x), dir_of(y));
                u[0] * v[0] + u[1] * v[1]
            };
            let best = [[(a, b), (c, d)], [(a, c), (b, d)], [(a, d), (b, c)]]
                .into_iter()
                .map(|pairs| {
                    let worst = pairs
                        .iter()
                        .map(|&(x, y)| straight(x, y))
                        .fold(f64::MIN, f64::max);
                    (worst, pairs)
                })
                .min_by(|x, y| x.0.total_cmp(&y.0));
            // If any pair turns by more than 45°, treat it as a normal junction and do not join.
            if let Some((worst, pairs)) = best
                && worst < -std::f64::consts::FRAC_1_SQRT_2
            {
                for (x, y) in pairs {
                    if x / 2 != y / 2 {
                        partner[x] = y;
                        partner[y] = x;
                    }
                }
            }
        }
        _ => {}
    };
    // First, ends meeting at the same point.
    let mut at: HashMap<IPoint, Vec<usize>> = HashMap::default();
    for e in 0..n_ends {
        at.entry(point_of(e)).or_default().push(e);
    }
    for ends in at.values() {
        pair_up(ends, &mut partner);
    }
    // Then group remaining ends with ends at nearby points within `snap` (split apart by rounding).
    if snap > 0 {
        let mut left: HashMap<IPoint, Vec<usize>> = HashMap::default();
        for e in (0..n_ends).filter(|&e| partner[e] == usize::MAX) {
            left.entry(point_of(e)).or_default().push(e);
        }
        let mut seen: HashSet<IPoint> = HashSet::default();
        let mut keys: Vec<IPoint> = left.keys().copied().collect();
        keys.sort();
        for p in keys {
            if !seen.insert(p) {
                continue;
            }
            // Collect the group by walking neighbors from p.
            let mut group = vec![p];
            let mut i = 0;
            while i < group.len() {
                let q = group[i];
                for dx in -snap..=snap {
                    for dy in -snap..=snap {
                        let r = [q[0] + dx, q[1] + dy];
                        if left.contains_key(&r) && seen.insert(r) {
                            group.push(r);
                        }
                    }
                }
                i += 1;
            }
            if group.len() > 1 {
                let ends: Vec<usize> = group.iter().flat_map(|q| left[q].iter().copied()).collect();
                pair_up(&ends, &mut partner);
            }
        }
    }
    let mut used = vec![false; lines.len()];
    let mut out = Vec::new();
    // Follow lines from end `start`.
    let walk = |start: usize, used: &mut Vec<bool>| -> Vec<IPoint> {
        let mut chain: Vec<IPoint> = Vec::new();
        let mut e = start;
        loop {
            let i = e / 2;
            if used[i] {
                break;
            }
            used[i] = true;
            let l = &lines[i];
            // When joined at the same point, drop the duplicate point.
            let skip = usize::from(chain.last() == Some(&point_of(e)));
            if e.is_multiple_of(2) {
                chain.extend_from_slice(&l[skip..]);
            } else {
                chain.extend(l.iter().rev().skip(skip));
            }
            // Continue to the partner of the opposite end.
            match partner[e ^ 1] {
                usize::MAX => break,
                next => e = next,
            }
        }
        chain
    };
    // Start from dead ends; remaining loops start anywhere.
    for e in 0..n_ends {
        if partner[e] == usize::MAX && !used[e / 2] {
            out.push(walk(e, &mut used));
        }
    }
    for i in 0..lines.len() {
        if !used[i] {
            out.push(walk(i * 2, &mut used));
        }
    }
    out
}

/// Removes segments that do not touch the tile frame extended by `buffer`
/// (FeatureMerge.removeDetailOutsideTile). The first segment after leaving the frame is kept.
pub fn remove_detail_outside_tile(l: &[IPoint], buffer: f64) -> Vec<Vec<IPoint>> {
    let (lo, hi) = (-buffer, EXTENT as f64 + buffer);
    let inside = |a: IPoint, b: IPoint| {
        let (x0, x1) = (a[0].min(b[0]) as f64, a[0].max(b[0]) as f64);
        let (y0, y1) = (a[1].min(b[1]) as f64, a[1].max(b[1]) as f64);
        x1 >= lo && x0 <= hi && y1 >= lo && y0 <= hi
    };
    let mut out = Vec::new();
    let mut cur: Vec<IPoint> = Vec::new();
    let mut was_in = false;
    for w in l.windows(2) {
        let now_in = inside(w[0], w[1]);
        if now_in || was_in {
            cur.push(w[0]);
        } else if !cur.is_empty() {
            // Two consecutive outside segments end the current part.
            let done = std::mem::take(&mut cur);
            if done.len() >= 2 {
                out.push(done);
            }
        }
        was_in = now_in;
    }
    if was_in && let Some(&last) = l.last() {
        cur.push(last);
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

fn line_length_hypot(l: &[IPoint]) -> f64 {
    l.windows(2)
        .map(|w| ((w[1][0] - w[0][0]) as f64).hypot((w[1][1] - w[0][1]) as f64))
        .sum()
}

/// Neighbors of a point (up to 2 are remembered; a 3rd makes it a node).
#[derive(Default)]
struct Neighbors {
    a: Option<IPoint>,
    b: Option<IPoint>,
    many: bool,
}

impl Neighbors {
    fn add(&mut self, q: IPoint) {
        if self.a == Some(q) || self.b == Some(q) {
            return;
        }
        if self.a.is_none() {
            self.a = Some(q);
        } else if self.b.is_none() {
            self.b = Some(q);
        } else {
            self.many = true;
        }
    }

    fn is_node(&self) -> bool {
        self.many || self.b.is_none()
    }
}

/// Ring points without the closing point and consecutive duplicates.
fn open_ring(ring: &[IPoint]) -> Vec<IPoint> {
    let mut pts = ring.to_vec();
    pts.dedup();
    while pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    pts
}

/// Simplifies a node-to-node chain, oriented from the smaller end point (for closed chains, the
/// smaller of the 2nd and second-to-last points), so the same chain held in reverse by an adjacent
/// polygon keeps the same points. With `ring`, keeps at least 2 interior points.
fn simplify_chain(chain: &[IPoint], tolerance: f64, ring: bool, visvalingam: bool) -> Vec<IPoint> {
    let n = chain.len();
    let forward = match chain[0].cmp(&chain[n - 1]) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => n < 3 || chain[1] <= chain[n - 2],
    };
    let mut p: Vec<Point> = chain.iter().map(|q| [q[0] as f64, q[1] as f64]).collect();
    if !forward {
        p.reverse();
    }
    let mut s = if visvalingam {
        crate::geom::simplify_visvalingam(&p, tolerance, if ring { 4 } else { 2 })
    } else if ring {
        crate::geom::simplify_ring(&p, tolerance)
    } else {
        simplify(&p, tolerance)
    };
    if !forward {
        s.reverse();
    }
    s.iter().map(|q| [q[0] as i32, q[1] as i32]).collect()
}

/// Simplifies one ring chain by chain between nodes; `None` if it collapses.
fn simplify_shared_ring(
    ring: &[IPoint],
    nbrs: &HashMap<IPoint, Neighbors>,
    tolerance: f64,
    visvalingam: bool,
) -> Option<Vec<IPoint>> {
    let mut pts = open_ring(ring);
    if pts.len() < 3 {
        return None;
    }
    let is_node = |p: &IPoint| nbrs.get(p).is_none_or(Neighbors::is_node);
    let nodes = pts.iter().filter(|p| is_node(p)).count();
    // A ring without nodes (no shared border, or the whole ring is shared) starts at its smallest
    // point.
    let start = pts
        .iter()
        .position(is_node)
        .unwrap_or_else(|| (0..pts.len()).min_by_key(|&i| pts[i]).unwrap());
    pts.rotate_left(start);
    pts.push(pts[0]);
    let mut out = vec![pts[0]];
    let mut a = 0;
    for b in 1..pts.len() {
        if b == pts.len() - 1 || is_node(&pts[b]) {
            let s = simplify_chain(&pts[a..=b], tolerance, nodes <= 1, visvalingam);
            out.extend_from_slice(&s[1..]);
            a = b;
        }
    }
    (out.len() >= 4 && ring_area2(&out) != 0).then_some(out)
}

/// Simplifies polygons keeping borders between adjacent polygons aligned (tippecanoe's
/// `--detect-shared-borders`).
///
/// Ring points whose neighbor count is not 2 (where 3+ polygons meet, or ends of shared borders)
/// are kept as nodes, and each node-to-node chain is simplified with Douglas-Peucker. A border
/// shared by 2 polygons is the same chain of points, so simplifying it in a canonical direction
/// keeps the same points and leaves no gaps or overlaps. More points remain than with per-polygon
/// simplification (nodes are always kept). Twisted results are fixed and collapsed ones removed.
/// `tolerance` is in extent units. With `visvalingam`, chains use Visvalingam-Whyatt.
pub fn simplify_shared_borders(features: &mut Vec<TileFeature>, tolerance: f64, visvalingam: bool) {
    if tolerance <= 0.0 {
        return;
    }
    let mut nbrs: HashMap<IPoint, Neighbors> = HashMap::default();
    for f in features.iter() {
        let TileGeometry::Polygon(polys) = &f.geometry else {
            continue;
        };
        for ring in polys.iter().flatten() {
            let pts = open_ring(ring);
            if pts.len() < 3 {
                continue;
            }
            for (i, p) in pts.iter().enumerate() {
                let e = nbrs.entry(*p).or_default();
                e.add(pts[(i + pts.len() - 1) % pts.len()]);
                e.add(pts[(i + 1) % pts.len()]);
            }
        }
    }
    for f in features.iter_mut() {
        let TileGeometry::Polygon(polys) = &f.geometry else {
            continue;
        };
        let mut out: Vec<Vec<Vec<IPoint>>> = Vec::with_capacity(polys.len());
        for poly in polys {
            let mut rings = Vec::with_capacity(poly.len());
            for (i, ring) in poly.iter().enumerate() {
                match simplify_shared_ring(ring, &nbrs, tolerance, visvalingam) {
                    Some(r) => rings.push(r),
                    None if i == 0 => break,
                    None => {}
                }
            }
            if !rings.is_empty() {
                out.push(rings);
            }
        }
        if let Some(fixed) = fix_polygons(&out) {
            out = fixed;
        }
        f.geometry = TileGeometry::Polygon(out);
    }
    features.retain(|f| !f.geometry.is_empty());
}

/// Simplifies lines keeping points shared with other lines (or other parts of the same line)
/// (tippecanoe's `--no-simplification-of-shared-nodes`).
///
/// Points occurring 2+ times and line endpoints are kept as nodes, and each node-to-node chain is
/// simplified. Junction points survive, and shared sections are simplified in a canonical direction
/// so overlapping lines keep the same points. `tolerance` is in extent units.
pub fn simplify_shared_nodes(features: &mut Vec<TileFeature>, tolerance: f64, visvalingam: bool) {
    if tolerance <= 0.0 {
        return;
    }
    let mut count: HashMap<IPoint, u32> = HashMap::default();
    for f in features.iter() {
        if let TileGeometry::Line(lines) = &f.geometry {
            for p in lines.iter().flatten() {
                *count.entry(*p).or_default() += 1;
            }
        }
    }
    for f in features.iter_mut() {
        let TileGeometry::Line(lines) = &mut f.geometry else {
            continue;
        };
        for l in lines.iter_mut() {
            if l.len() <= 2 {
                continue;
            }
            let mut out = vec![l[0]];
            let mut a = 0;
            for b in 1..l.len() {
                if b == l.len() - 1 || count.get(&l[b]).is_some_and(|&c| c >= 2) {
                    let s = simplify_chain(&l[a..=b], tolerance, false, visvalingam);
                    out.extend_from_slice(&s[1..]);
                    a = b;
                }
            }
            *l = out;
        }
        lines.retain(|l| l.len() >= 2 && l.iter().any(|p| *p != l[0]));
    }
    features.retain(|f| !f.geometry.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::Value;

    fn line(id: u64, class: &str, pts: &[IPoint]) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("class".into(), Value::from(class))],
            geometry: TileGeometry::Line(vec![pts.to_vec()]),
        }
    }

    fn square(x: i32, y: i32, s: i32) -> Vec<IPoint> {
        vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]
    }

    fn poly(id: u64, class: &str, rings: Vec<Vec<IPoint>>) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: vec![("class".into(), Value::from(class))],
            geometry: TileGeometry::Polygon(vec![rings]),
        }
    }

    #[test]
    fn directed_lines_keep_their_direction() {
        let j = join_directed(vec![
            // 1 -> 2 -> 3 join (given out of order).
            vec![[10, 0], [20, 0]],
            vec![[0, 0], [10, 0]],
            vec![[20, 0], [30, 0]],
            // Lines meeting head-on are not joined.
            vec![[40, 0], [30, 0]],
        ]);
        assert_eq!(
            j,
            vec![
                vec![[0, 0], [10, 0], [20, 0], [30, 0]],
                vec![[40, 0], [30, 0]]
            ]
        );
        // Not joined at a fork (one line splitting into two).
        let j = join_directed(vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [20, 0]],
            vec![[10, 0], [10, 10]],
        ]);
        assert_eq!(j.len(), 3);
        // A loop becomes one line.
        let j = join_directed(vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [10, 10]],
            vec![[10, 10], [0, 0]],
        ]);
        assert_eq!(j, vec![vec![[0, 0], [10, 0], [10, 10], [0, 0]]]);
        // Not joined with a line that doubles back.
        let j = join_directed(vec![vec![[0, 0], [10, 0]], vec![[10, 0], [0, 0]]]);
        assert_eq!(j.len(), 2);
        // Not joined with a line that revisits a point (a figure 6).
        let j = join_directed(vec![
            vec![[0, 0], [10, 0], [10, 10], [5, 10]],
            vec![[5, 10], [10, 0], [20, 0]],
        ]);
        assert_eq!(j.len(), 2);
    }

    #[test]
    fn directed_features_are_joined_per_attributes() {
        let oneway = |f: &TileFeature| f.attrs.iter().any(|(k, _)| k == "oneway");
        let with_oneway = |mut f: TileFeature| {
            f.attrs.push(("oneway".into(), Value::Int(1)));
            f
        };
        let mut fs = vec![
            line(1, "a", &[[0, 0], [10, 0]]),
            with_oneway(line(2, "a", &[[10, 0], [20, 0]])),
            with_oneway(line(3, "b", &[[20, 0], [30, 0]])),
            with_oneway(line(4, "a", &[[0, 10], [10, 0]])),
            with_oneway(line(5, "a", &[[20, 0], [30, 10]])),
        ];
        let flags = join_directed_features(&mut fs, oneway);
        assert_eq!(flags, vec![false, true, true]);
        let ids: Vec<u64> = fs.iter().map(|f| f.id).collect();
        // Group a at position 2 (4 -> 2 -> 5 as one line, ID of 4 with the type digit zeroed); b as
        // is.
        assert_eq!(ids, vec![1, merged_id(4), 3]);
        assert_eq!(
            fs[1].geometry,
            TileGeometry::Line(vec![vec![[0, 10], [10, 0], [20, 0], [30, 10]]])
        );
    }

    /// Features merged from 2+ get the ID with the type digit set to 0; single-member groups keep
    /// their ID (Planetiler's makeMergedId).
    #[test]
    fn merged_features_get_ids_ending_in_zero() {
        assert_eq!(merged_id(123_452), 123_450);
        let mut fs = vec![
            line(4_562, "a", &[[0, 0], [10, 0]]),
            line(7_892, "a", &[[10, 0], [20, 0]]),
            line(1_233, "b", &[[0, 5], [10, 5]]),
        ];
        merge_lines(
            &mut fs,
            &LineMerge {
                min_length: 0.0,
                tolerance: 0.0,
            },
        );
        assert_eq!(
            fs.iter().map(|f| f.id).collect::<Vec<_>>(),
            vec![4_560, 1_233]
        );
        let mut fs = vec![
            poly(31, "a", vec![square(0, 0, 10)]),
            poly(42, "a", vec![square(50, 0, 10)]),
            poly(53, "b", vec![square(0, 50, 10)]),
        ];
        merge_multi(&mut fs, GeometryType::Polygon);
        assert_eq!(fs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![30, 53]);
    }

    #[test]
    fn lines_are_joined_at_simple_ends() {
        let mut fs = vec![
            line(1, "a", &[[0, 0], [10, 0]]),
            // Joined even when reversed.
            line(2, "a", &[[20, 0], [10, 0]]),
            line(3, "b", &[[20, 0], [30, 0]]),
            line(4, "a", &[[20, 0], [20, 10]]),
            // An isolated short line is dropped.
            line(5, "a", &[[100, 100], [101, 100]]),
        ];
        let opts = LineMerge {
            min_length: 5.0,
            tolerance: 0.0,
        };
        merge_lines(&mut fs, &opts);
        assert_eq!(fs.len(), 2);
        assert_eq!(fs[0].id, merged_id(1));
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Line(vec![vec![[0, 0], [10, 0], [20, 0], [20, 10]]])
        );
        assert_eq!(fs[1].id, 3);
    }

    #[test]
    fn short_links_between_other_lines_are_kept() {
        let mut fs = vec![
            line(1, "road", &[[0, 0], [100, 0]]),
            // Short bridge: kept because both ends connect to roads with other attributes.
            line(2, "bridge", &[[100, 0], [102, 0]]),
            line(3, "road", &[[102, 0], [200, 0]]),
            // Short dead-end stub: dropped.
            line(4, "stub", &[[200, 0], [200, 2]]),
        ];
        merge_lines(
            &mut fs,
            &LineMerge {
                min_length: 5.0,
                tolerance: 0.0,
            },
        );
        assert_eq!(
            fs.iter().map(|f| f.id).collect::<Vec<_>>(),
            vec![merged_id(1), 2]
        );
    }

    #[test]
    fn three_way_junctions_are_not_joined() {
        let lines = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [20, 0]],
            vec![[10, 0], [10, 10]],
        ];
        assert_eq!(join_lines(lines.clone()), lines);
    }

    #[test]
    fn merged_lines_are_simplified() {
        let mut fs = vec![
            line(1, "a", &[[0, 0], [10, 1]]),
            line(2, "a", &[[10, 1], [20, 0]]),
        ];
        merge_lines(
            &mut fs,
            &LineMerge {
                min_length: 0.0,
                tolerance: 2.0,
            },
        );
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Line(vec![vec![[0, 0], [20, 0]]])
        );
    }

    #[test]
    fn polygons_are_unioned() {
        let mut fs = vec![
            poly(1, "a", vec![square(0, 0, 10)]),
            poly(2, "b", vec![square(100, 100, 10)]),
            // Shares an edge with 1.
            poly(3, "a", vec![square(10, 0, 10)]),
            // Small polygon is dropped.
            poly(4, "a", vec![square(50, 50, 2)]),
            line(5, "a", &[[0, 0], [10, 0]]),
        ];
        merge_polygons(
            &mut fs,
            &PolygonMerge {
                min_area: 10.0,
                min_hole_area: 0.0,
            },
        );
        assert_eq!(
            fs.iter().map(|f| f.id).collect::<Vec<_>>(),
            vec![merged_id(1), 2, 5]
        );
        let TileGeometry::Polygon(ps) = &fs[0].geometry else {
            panic!()
        };
        assert_eq!(ps.len(), 1);
        assert_eq!(ring_area2(&ps[0][0]).abs(), 2 * 200);
        // One rectangle results: 4 vertices (5 when closed).
        assert_eq!(ps[0][0].len(), 5);
    }

    #[test]
    fn small_holes_are_filled() {
        let mut fs = vec![
            poly(1, "a", vec![square(0, 0, 100), square(10, 10, 2)]),
            poly(2, "a", vec![square(200, 0, 100), square(210, 10, 20)]),
        ];
        merge_polygons(
            &mut fs,
            &PolygonMerge {
                min_area: 0.0,
                min_hole_area: 10.0,
            },
        );
        let TileGeometry::Polygon(ps) = &fs[0].geometry else {
            panic!()
        };
        assert_eq!(ps.len(), 2);
        let holes: usize = ps.iter().map(|p| p.len() - 1).sum();
        assert_eq!(holes, 1);
    }

    #[test]
    fn drop_short_with_simple_join() {
        // A cross with 4 ends at (100, 100): simple joining does not join, so all 4 short lines
        // drop.
        let cross = || {
            vec![
                line(1, "a", &[[50, 100], [100, 100]]),
                line(2, "a", &[[100, 100], [150, 100]]),
                line(3, "a", &[[100, 50], [100, 100]]),
                line(4, "a", &[[100, 100], [100, 150]]),
            ]
        };
        let mut fs = cross();
        merge_lines_drop_short(&mut fs, |_| 80.0, 0.0, f64::INFINITY);
        assert!(fs.is_empty());
        // Collapsed joining pairs the straight continuations, leaving 2 lines.
        let mut fs = cross();
        merge_label_lines(&mut fs, |_| 80.0, 0.0, f64::INFINITY, 0);
        let TileGeometry::Line(ls) = &fs[0].geometry else {
            panic!()
        };
        assert_eq!(ls.len(), 2);

        // Joined at a 2-end point; parts far from the tile are removed.
        let mut fs = vec![
            line(1, "a", &[[100, 100], [200, 100]]),
            line(2, "a", &[[200, 100], [-9000, 100], [-9000, 9000]]),
        ];
        merge_lines_drop_short(&mut fs, |_| 150.0, 0.0, 64.0);
        let TileGeometry::Line(ls) = &fs[0].geometry else {
            panic!()
        };
        assert_eq!(ls, &vec![vec![[100, 100], [200, 100], [-9000, 100]]]);
    }

    #[test]
    fn nearby_polygons_are_grouped_by_distance() {
        let sq = |x, y, s| vec![square(x, y, s)];
        // Two diagonally placed squares: bbox gap 6, but corner distance 6√2 ≈ 8.5.
        assert!(!polygons_within(&sq(0, 0, 100), &sq(106, 106, 100), 8.0));
        assert!(polygons_within(&sq(0, 0, 100), &sq(106, 106, 100), 9.0));
        // Facing edges.
        assert!(polygons_within(&sq(0, 0, 100), &sq(106, 50, 100), 6.0));
        assert!(!polygons_within(&sq(0, 0, 100), &sq(106, 50, 100), 5.9));
        // Containment and crossing exteriors.
        assert!(polygons_within(&sq(0, 0, 100), &sq(40, 40, 10), 1.0));
        assert!(polygons_within(&sq(40, 40, 10), &sq(0, 0, 100), 1.0));
        assert!(polygons_within(
            &vec![vec![[0, 40], [100, 40], [100, 60], [0, 60], [0, 40]]],
            &vec![vec![[40, 0], [60, 0], [60, 100], [40, 100], [40, 0]]],
            1.0
        ));

        // Polygons far from others are unchanged (the diagonal pair does not cluster).
        let mut fs = vec![poly(1, "a", sq(0, 0, 100)), poly(2, "a", sq(106, 106, 100))];
        merge_nearby_polygons(&mut fs, 1.0, 1.0, 8.0);
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Polygon(vec![sq(0, 0, 100), sq(106, 106, 100)])
        );
    }

    #[test]
    fn convex_rings_are_grown_with_mitre_corners() {
        // A square's corners move √2 × dist at 45° (oriented to positive area).
        let r = [[0, 0], [0, 10], [10, 10], [10, 0], [0, 0]];
        let mut g = grow_convex_ring(&r, 2.0).unwrap();
        g.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(
            g,
            vec![[-2.0, -2.0], [-2.0, 12.0], [12.0, -2.0], [12.0, 12.0]]
        );
        // Concave shapes, sharp corners and near-straight corners are left to i_overlay.
        let l = [[0, 0], [10, 0], [10, 5], [5, 5], [5, 10], [0, 10], [0, 0]];
        assert!(grow_convex_ring(&l, 2.0).is_none());
        assert!(grow_convex_ring(&[[0, 0], [100, 10], [0, 20], [0, 0]], 2.0).is_none());
        let nearly_straight = [[0, 0], [50, 1], [100, 0], [100, 100], [0, 100], [0, 0]];
        assert!(grow_convex_ring(&nearly_straight, 2.0).is_none());
    }

    #[test]
    fn shapes_are_shrunk_like_i_overlay() {
        use i_overlay::mesh::float::outline::offset::OutlineOffset;
        use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};
        let area = |r: &[[f64; 2]]| {
            (0..r.len())
                .map(|i| {
                    let (a, b) = (r[i], r[(i + 1) % r.len()]);
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f64>()
                / 2.0
        };
        let check = |shape: Vec<Vec<[f64; 2]>>, dist: f64| {
            let fast = shrink_shape(&shape, dist)
                .unwrap_or_else(|| panic!("should handle shape {shape:?}"));
            let style = OutlineStyle::new(-dist).line_join(LineJoin::Miter(MITER_MIN_ANGLE));
            // i_overlay's outline takes exteriors positive and holes negative (as union results
            // are).
            let oriented: Vec<Vec<[f64; 2]>> = shape
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    if (area(r) > 0.0) == (i == 0) {
                        r.clone()
                    } else {
                        r.iter().rev().copied().collect()
                    }
                })
                .collect();
            let slow = vec![oriented]
                .outline_fixed_scale(&style, OUTLINE_SCALE)
                .unwrap();
            assert_eq!(slow.len(), 1, "{shape:?}");
            assert_eq!(fast.len(), slow[0].len());
            for (f, s) in fast.iter().zip(&slow[0]) {
                assert!((area(f) - area(s)).abs() < 0.2, "{f:?} {s:?}");
            }
            fast
        };
        // A square shrinks uniformly.
        let sq = vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]];
        let mut r = check(sq.clone(), 1.0).remove(0);
        r.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(r, vec![[1.0, 1.0], [1.0, 9.0], [9.0, 1.0], [9.0, 9.0]]);
        // Reflex corners are mitred; a reversed ring gives the same result.
        let l = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 5.0],
            [5.0, 5.0],
            [5.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![l.clone()], 1.0);
        check(vec![l.iter().rev().copied().collect()], 1.0);
        // Short edges that collapse when shrinking (including ones whose neighbors become
        // collinear).
        let chamfer = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [10.0, 9.8],
            [9.8, 10.0],
            [0.0, 10.0],
        ];
        check(vec![chamfer], 1.0);
        let step = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [10.2, 4.2],
            [10.0, 4.4],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![step], 1.0);
        let notch = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [9.5, 4.0],
            [9.5, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![notch], 1.0);
        // Sharp reflex corners get a cut mitre.
        let v = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.5, 10.0],
            [5.0, 5.0],
            [4.5, 10.0],
            [0.0, 10.0],
        ];
        assert_eq!(check(vec![v], 0.5)[0].len(), 8);
        // Holes grow.
        let hole = vec![[8.0, 8.0], [8.0, 12.0], [12.0, 12.0], [12.0, 8.0]];
        let window = vec![
            vec![[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]],
            hole.clone(),
        ];
        let w = check(window, 1.0);
        assert_eq!((area(&w[0]), area(&w[1])), (324.0, -36.0));
        // Left to i_overlay: reflex corners at the base of small bumps (neighbors of a collapsed
        // edge joined by reflex corners), splitting at a neck, holes reaching the exterior,
        // vanishing shapes.
        let bump = vec![vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [10.5, 4.0],
            [10.5, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ]];
        assert!(shrink_shape(&bump, 1.0).is_none());
        let dumbbell = vec![vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [20.0, 4.0],
            [20.0, 0.0],
            [30.0, 0.0],
            [30.0, 10.0],
            [20.0, 10.0],
            [20.0, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ]];
        assert!(shrink_shape(&dumbbell, 1.0).is_none());
        let thin_wall = vec![
            sq[0].clone(),
            vec![[1.5, 1.5], [1.5, 8.5], [8.5, 8.5], [8.5, 1.5]],
        ];
        assert!(shrink_shape(&thin_wall, 1.0).is_none());
        assert!(shrink_shape(&sq, 6.0).is_none());
    }

    #[test]
    fn shapes_are_grown_raw_like_i_overlay() {
        use i_overlay::mesh::float::outline::offset::OutlineOffset;
        use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};
        let area = |r: &[[f64; 2]]| {
            (0..r.len())
                .map(|i| {
                    let (a, b) = (r[i], r[(i + 1) % r.len()]);
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f64>()
                / 2.0
        };
        let measure = |shapes: &[Vec<Vec<[f64; 2]>>]| {
            let total: f64 = shapes.iter().flatten().map(|r| area(r)).sum();
            (total, shapes.len())
        };
        // Grown by raw_offset and united by union_rings, as grow_and_shrink does.
        let check = |shape: Vec<Vec<[f64; 2]>>, dist: f64| {
            let raw = raw_offset(&shape, -dist, 1)
                .unwrap_or_else(|| panic!("should handle shape {shape:?}"));
            let fast = union_rings(&[], std::slice::from_ref(&shape), vec![raw], dist)
                .unwrap_or_else(|| panic!("should unite shape {shape:?}"));
            let style = OutlineStyle::new(dist).line_join(LineJoin::Miter(MITER_MIN_ANGLE));
            let oriented: Vec<Vec<[f64; 2]>> = shape
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    if (area(r) > 0.0) == (i == 0) {
                        r.clone()
                    } else {
                        r.iter().rev().copied().collect()
                    }
                })
                .collect();
            let slow = vec![oriented]
                .outline_fixed_scale(&style, OUTLINE_SCALE)
                .unwrap();
            let ((a, n), (b, m)) = (measure(&fast), measure(&slow));
            assert!(n == m && (a - b).abs() < 0.3, "{fast:?} {slow:?}");
            fast
        };
        // Reflex corners (through the corner), either orientation, a closed ring.
        let l = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 5.0],
            [5.0, 5.0],
            [5.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![l.clone()], 1.0);
        check(vec![l.iter().rev().copied().collect()], 1.0);
        let mut closed = l.clone();
        closed.push(l[0]);
        check(vec![closed], 1.0);
        // A sharp corner is cut; a narrow notch fills in.
        let spike = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.0, 1.0],
            [0.0, 10.0],
        ];
        check(vec![spike], 0.5);
        let notch = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [5.0, 4.0],
            [5.0, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        assert_eq!(check(vec![notch], 1.0)[0].len(), 1);
        // Courtyards shrink, small ones vanish.
        let sq = vec![[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]];
        let yard = vec![
            sq.clone(),
            vec![[5.0, 5.0], [5.0, 15.0], [15.0, 15.0], [15.0, 5.0]],
        ];
        assert_eq!(check(yard, 1.0)[0].len(), 2);
        let small = vec![sq, vec![[9.0, 9.0], [9.0, 11.0], [11.0, 11.0], [11.0, 9.0]]];
        assert_eq!(check(small, 1.5)[0].len(), 1);
    }

    #[test]
    fn shapes_are_shrunk_raw_like_i_overlay() {
        use i_overlay::mesh::float::outline::offset::OutlineOffset;
        use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};
        let area = |r: &[[f64; 2]]| {
            (0..r.len())
                .map(|i| {
                    let (a, b) = (r[i], r[(i + 1) % r.len()]);
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f64>()
                / 2.0
        };
        // Total area (holes negative) and number of parts.
        let measure = |shapes: &[Vec<Vec<[f64; 2]>>]| {
            let total: f64 = shapes.iter().flatten().map(|r| area(r)).sum();
            (total, shapes.len())
        };
        let check = |shape: Vec<Vec<[f64; 2]>>, dist: f64| {
            let raw =
                shrink_raw(&shape, dist).unwrap_or_else(|| panic!("should handle shape {shape:?}"));
            for s in &raw {
                assert!(area(&s[0]) > 0.0 && s[1..].iter().all(|h| area(h) < 0.0));
            }
            let style = OutlineStyle::new(-dist).line_join(LineJoin::Miter(MITER_MIN_ANGLE));
            let oriented: Vec<Vec<[f64; 2]>> = shape
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    if (area(r) > 0.0) == (i == 0) {
                        r.clone()
                    } else {
                        r.iter().rev().copied().collect()
                    }
                })
                .collect();
            let slow = vec![oriented]
                .outline_fixed_scale(&style, OUTLINE_SCALE)
                .unwrap();
            let ((a, n), (b, m)) = (measure(&raw), measure(&slow));
            assert!(n == m && (a - b).abs() < 0.2, "{raw:?} {slow:?}");
            n
        };
        let sq = vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]];
        assert_eq!(check(sq.clone(), 1.0), 1);
        // Reflex corners (mitred, a sharp one cut), in either orientation.
        let l = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 5.0],
            [5.0, 5.0],
            [5.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![l.clone()], 1.0);
        check(vec![l.iter().rev().copied().collect()], 1.0);
        let v = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.5, 10.0],
            [5.0, 5.0],
            [4.5, 10.0],
            [0.0, 10.0],
        ];
        check(vec![v], 0.5);
        // Collinear walls on either side of a notch and of a bump.
        let notch = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [9.5, 4.0],
            [9.5, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![notch], 1.0);
        let bump = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [10.5, 4.0],
            [10.5, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ];
        check(vec![bump], 1.0);
        // Holes grow.
        let window = vec![
            sq[0].clone(),
            vec![[4.0, 4.0], [4.0, 6.0], [6.0, 6.0], [6.0, 4.0]],
        ];
        check(window, 1.0);
        // Splitting at a neck, a U whose arms stay apart, and vanishing (the hole meets the
        // exterior; the whole shape).
        let dumbbell = vec![vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 4.0],
            [20.0, 4.0],
            [20.0, 0.0],
            [30.0, 0.0],
            [30.0, 10.0],
            [20.0, 10.0],
            [20.0, 5.0],
            [10.0, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
        ]];
        assert_eq!(check(dumbbell, 1.0), 2);
        let u = vec![vec![
            [0.0, 0.0],
            [30.0, 0.0],
            [30.0, 20.0],
            [20.0, 20.0],
            [20.0, 6.0],
            [10.0, 6.0],
            [10.0, 20.0],
            [0.0, 20.0],
        ]];
        assert_eq!(check(u, 2.0), 1);
        let thin_wall = vec![
            sq[0].clone(),
            vec![[1.5, 1.5], [1.5, 8.5], [8.5, 8.5], [8.5, 1.5]],
        ];
        assert_eq!(check(thin_wall, 1.0), 0);
        assert_eq!(check(sq, 6.0), 0);
    }

    #[test]
    fn helped_map_keeps_order_and_panics() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let items: Vec<u64> = (0..500).collect();
        let out = pool.install(|| map_helped(items, |&i| (i % 7) as usize, |i| i * 2));
        assert_eq!(out, (0..500).map(|i| i * 2).collect::<Vec<_>>());
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pool.install(|| map_helped((0..50).collect(), |_| 0, |i: u32| assert!(i != 30)))
        }));
        assert!(r.is_err());
    }

    #[test]
    fn rings_are_unioned_like_i_overlay() {
        use i_overlay::core::fill_rule::FillRule;
        use i_overlay::core::overlay::Overlay;
        let ring = |pts: &[[i32; 2]]| -> Vec<IntPoint> {
            pts.iter().map(|q| IntPoint::new(q[0], q[1])).collect()
        };
        let rect = |x: i32, y: i32, w: i32, h: i32| {
            ring(&[[x, y], [x + w, y], [x + w, y + h], [x, y + h]])
        };
        let area = |r: &[[f64; 2]]| {
            (0..r.len())
                .map(|i| {
                    let (a, b) = (r[i], r[(i + 1) % r.len()]);
                    a[0] * b[1] - b[0] * a[1]
                })
                .sum::<f64>()
                / 2.0
        };
        // Per polygon (exterior area, hole areas), sorted.
        let summary = |shapes: &[Vec<Vec<[f64; 2]>>]| {
            let mut v: Vec<(i64, Vec<i64>)> = shapes
                .iter()
                .map(|s| {
                    let a = |r: &Vec<[f64; 2]>| (area(r) * 256.0).round() as i64;
                    let mut holes: Vec<i64> = s[1..].iter().map(a).collect();
                    holes.sort();
                    (a(&s[0]), holes)
                })
                .collect();
            v.sort();
            v
        };
        let check = |rings: Vec<Vec<IntPoint>>| {
            let fast = union_rings(&rings, &[], Vec::new(), 0.0)
                .unwrap_or_else(|| panic!("should handle rings {rings:?}"));
            let slow: Vec<Vec<Vec<[f64; 2]>>> = Overlay::new(16)
                .simplify_source(&rings, FillRule::Positive)
                .into_iter()
                .map(|s| {
                    s.into_iter()
                        .map(|c| {
                            c.into_iter()
                                .map(|q| [q.x as f64 / OUTLINE_SCALE, q.y as f64 / OUTLINE_SCALE])
                                .collect()
                        })
                        .collect()
                })
                .collect();
            assert_eq!(summary(&fast), summary(&slow), "{rings:?}");
            fast
        };
        // Two overlapping, two apart, and one contained.
        assert_eq!(
            check(vec![rect(0, 0, 100, 100), rect(50, 30, 100, 100)]).len(),
            1
        );
        assert_eq!(
            check(vec![rect(0, 0, 100, 100), rect(200, 0, 100, 100)]).len(),
            2
        );
        assert_eq!(
            check(vec![rect(0, 0, 100, 100), rect(20, 20, 10, 10)]).len(),
            1
        );
        // Four rectangles enclosing a courtyard make a hole (including collinear edges).
        let court = check(vec![
            rect(0, 0, 100, 20),
            rect(80, 0, 20, 100),
            rect(0, 80, 100, 20),
            rect(0, 0, 20, 100),
        ]);
        assert_eq!(court.len(), 1);
        assert_eq!(court[0].len(), 2);
        // Two exactly touching (shared edge) join; side by side with collinear top edges also
        // become one.
        assert_eq!(
            check(vec![rect(0, 0, 100, 100), rect(100, 0, 100, 100)]).len(),
            1
        );
        let row = check(vec![
            rect(0, 0, 100, 100),
            rect(90, 0, 100, 100),
            rect(180, 0, 100, 100),
        ]);
        assert_eq!(row.len(), 1);
        assert_eq!(row[0][0].len(), 4);
        // Crossing diagonally.
        check(vec![
            ring(&[[0, 0], [100, 10], [90, 110], [-10, 100]]),
            ring(&[[50, -20], [160, 40], [100, 150], [0, 60]]),
        ]);
        // A hole (negative ring) inside its exterior, partly covered by another ring, and a ring
        // inside the hole.
        let holed = check(vec![
            rect(0, 0, 300, 300),
            ring(&[[100, 100], [100, 200], [200, 200], [200, 100]]),
            rect(150, 120, 100, 30),
            rect(120, 160, 20, 20),
        ]);
        assert_eq!(holed.len(), 2);
        assert_eq!(holed.iter().map(Vec::len).sum::<usize>(), 3);
        // A narrow notch (reflex corners turning over 170°) next to another ring.
        check(vec![
            ring(&[
                [0, 0],
                [200, 0],
                [200, 100],
                [105, 100],
                [101, 10],
                [97, 100],
                [0, 100],
            ]),
            rect(150, 50, 100, 100),
        ]);
        // Walls on one line on either side of a spike, and a ring on that line beyond the ring.
        check(vec![
            ring(&[
                [0, 0],
                [300, 0],
                [300, 100],
                [200, 100],
                [150, 160],
                [100, 100],
                [0, 100],
            ]),
            rect(400, 50, 100, 100),
        ]);
        // A block of hundreds of rectangles with aligned walls, touching and overlapping.
        let block: Vec<Vec<IntPoint>> = (0..20)
            .flat_map(|i| (0..20).map(move |j| (i, j)))
            .filter(|(i, j)| (i * 7 + j * 3) % 11 != 0)
            .map(|(i, j)| rect(i * 100, j * 100, 100 + (i + j) % 3 * 10, 100))
            .collect();
        assert!(block.iter().map(Vec::len).sum::<usize>() > 1000);
        check(block);
        // Self-intersecting rings: a bow tie (one lobe has negative winding), a ring winding twice
        // around part of itself, and one overlapping another ring.
        check(vec![ring(&[[0, 0], [100, 100], [100, 0], [0, 100]])]);
        check(vec![ring(&[
            [0, 0],
            [300, 0],
            [300, 300],
            [100, 300],
            [100, 100],
            [200, 100],
            [200, 200],
            [0, 200],
        ])]);
        check(vec![
            ring(&[[0, 0], [300, 0], [300, 100], [50, 100], [50, 300], [0, 300]]),
            ring(&[[20, 20], [400, 50], [20, 80]]),
            rect(150, 50, 300, 200),
        ]);
        // Zero-width spikes are left to i_overlay.
        assert!(
            union_rings(
                &[ring(&[
                    [0, 0],
                    [100, 0],
                    [100, 100],
                    [50, 100],
                    [50, 200],
                    [50, 100],
                    [0, 100]
                ])],
                &[],
                Vec::new(),
                0.0
            )
            .is_none()
        );
    }

    #[test]
    fn close_buildings_are_joined() {
        // Two squares 2 apart, grown and shrunk by 3, become one with sharp corners.
        let sq = |x, y, s| vec![square(x, y, s)];
        let mut fs = vec![poly(1, "a", sq(0, 0, 100)), poly(2, "a", sq(102, 0, 100))];
        merge_nearby_polygons(&mut fs, 1.0, 1.0, 3.0);
        let TileGeometry::Polygon(ps) = &fs[0].geometry else {
            panic!()
        };
        assert_eq!(ps.len(), 1);
        assert_eq!(ring_area2(&ps[0][0]).abs(), 2 * 202 * 100);
    }
    #[test]
    fn shared_nodes_stay() {
        // Two lines cross at (50, 2), a point simplification would remove from either line.
        let mut fs = vec![
            line(1, "a", &[[0, 0], [25, 1], [50, 2], [75, 1], [100, 0]]),
            line(2, "b", &[[50, -40], [51, -20], [50, 2], [49, 20], [50, 40]]),
        ];
        let mut plain = fs.clone();
        simplify_shared_nodes(&mut fs, 8.0, false);
        for f in &fs {
            let TileGeometry::Line(ls) = &f.geometry else {
                unreachable!()
            };
            assert!(ls[0].contains(&[50, 2]), "{:?}", ls[0]);
            assert!(ls[0].len() < 5);
        }
        // Simplifying without shared nodes loses the crossing.
        for f in plain.iter_mut() {
            let TileGeometry::Line(ls) = &mut f.geometry else {
                unreachable!()
            };
            let p: Vec<Point> = ls[0].iter().map(|q| [q[0] as f64, q[1] as f64]).collect();
            ls[0] = simplify(&p, 8.0)
                .iter()
                .map(|q| [q[0] as i32, q[1] as i32])
                .collect();
            assert!(!ls[0].contains(&[50, 2]));
        }
        // Visvalingam keeps the crossing too.
        let mut v = vec![
            line(1, "a", &[[0, 0], [25, 1], [50, 2], [75, 1], [100, 0]]),
            line(2, "b", &[[50, -40], [51, -20], [50, 2], [49, 20], [50, 40]]),
        ];
        simplify_shared_nodes(&mut v, 8.0, true);
        for f in &v {
            let TileGeometry::Line(ls) = &f.geometry else {
                unreachable!()
            };
            assert!(ls[0].contains(&[50, 2]));
        }
    }

    #[test]
    fn shared_borders_stay_shared() {
        // Left and right polygons share a finely zigzagged border near x = 100.
        let zig: Vec<IPoint> = (0..=40).map(|i| [100 + (i % 2) * 3, i * 5]).collect();
        let mut left = vec![[0, 0]];
        left.extend(zig.iter().copied());
        left.extend([[0, 200], [0, 0]]);
        let mut right: Vec<IPoint> = zig.iter().rev().copied().collect();
        right.extend([[300, 0], [300, 300], [100, 300]]);
        right.push(right[0]);
        // Orient both polygons (positive exterior).
        let fix = |r: Vec<IPoint>| {
            if ring_area2(&r) < 0 {
                r.into_iter().rev().collect()
            } else {
                r
            }
        };
        let (left, right) = (fix(left), fix(right));
        let area = |fs: &[TileFeature]| -> i128 {
            fs.iter()
                .map(|f| match &f.geometry {
                    TileGeometry::Polygon(ps) => ps.iter().flatten().map(|r| ring_area2(r)).sum(),
                    _ => 0,
                })
                .sum()
        };
        let mut fs = vec![poly(1, "a", vec![left]), poly(2, "b", vec![right])];
        let before = area(&fs);
        simplify_shared_borders(&mut fs, 8.0, false);
        assert_eq!(fs.len(), 2);
        // The zigzag is removed.
        for f in &fs {
            let TileGeometry::Polygon(ps) = &f.geometry else {
                unreachable!()
            };
            assert!(ps[0][0].len() < 10, "{:?}", ps[0][0]);
        }
        // No gaps or overlaps: the sum of areas equals the union's area and the original sum.
        let union = match fix_polygons(&[
            match &fs[0].geometry {
                TileGeometry::Polygon(p) => p[0].clone(),
                _ => unreachable!(),
            },
            match &fs[1].geometry {
                TileGeometry::Polygon(p) => p[0].clone(),
                _ => unreachable!(),
            },
        ]) {
            Some(u) => u,
            None => unreachable!(),
        };
        // One polygon without holes (gaps).
        assert_eq!(union.len(), 1, "{union:?}");
        assert_eq!(union[0].len(), 1, "{union:?}");
        let union_area: i128 = union.iter().flatten().map(|r| ring_area2(r)).sum();
        assert_eq!(union_area, area(&fs));
        assert_eq!(area(&fs), before);
    }
}
