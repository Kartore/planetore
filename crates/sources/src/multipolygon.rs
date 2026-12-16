//! Builds polygons from multipolygon relations.
//!
//! 1. Join member ways by their end node IDs into closed rings (unclosed chains are dropped).
//! 2. Sort rings by area descending and make the smallest ring containing each one its parent.
//!    Even nesting depth means an outer ring, odd means a hole of the parent (islands inside holes
//!    become new outers).
//!
//! Member roles (outer / inner) are ignored so mis-tagged roles are resolved by containment. However,
//! when members are missing or a chain does not close (e.g. at extract edges), rings made only of
//! inner ways never become outers (with the outer missing, the hole would be filled instead).
//! Self-intersections and overlapping outers are fixed after tiling ([`planetore_core::geom`]).

use std::collections::HashMap;

use planetore_core::geom::Point;

/// A member way: end node IDs and coordinates (world coordinates).
#[derive(Debug, Clone)]
pub struct MemberWay {
    pub first: i64,
    pub last: i64,
    pub points: Vec<Point>,
    /// Role is inner.
    pub inner: bool,
}

/// Assembly result.
#[derive(Debug, Default)]
pub struct Assembled {
    /// Rings per polygon (outer first, then holes).
    pub polygons: Vec<Vec<Vec<Point>>>,
    /// Number of way chains that did not close.
    pub unclosed: usize,
}

/// Joins ways into closed rings. Also returns the number of chains that did not close.
pub fn build_rings(ways: &[MemberWay]) -> (Vec<Vec<Point>>, usize) {
    let (rings, _, unclosed) = build_rings_with_roles(ways);
    (rings, unclosed)
}

/// Like [`build_rings`], also returning whether each ring is made only of inner ways.
fn build_rings_with_roles(ways: &[MemberWay]) -> (Vec<Vec<Point>>, Vec<bool>, usize) {
    let mut rings = Vec::new();
    let mut inner_only = Vec::new();
    let mut ends: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut open = Vec::new();
    for (i, w) in ways.iter().enumerate() {
        if w.points.len() < 2 {
            continue;
        }
        if w.first == w.last {
            rings.push(w.points.clone());
            inner_only.push(w.inner);
        } else {
            ends.entry(w.first).or_default().push(i);
            ends.entry(w.last).or_default().push(i);
            open.push(i);
        }
    }
    let mut used = vec![false; ways.len()];
    let mut unclosed = 0;
    for &start in &open {
        if used[start] {
            continue;
        }
        used[start] = true;
        let w = &ways[start];
        let mut ring = w.points.clone();
        let mut all_inner = w.inner;
        let head = w.first;
        let mut tail = w.last;
        let closed = loop {
            if tail == head {
                break true;
            }
            let next = ends
                .get(&tail)
                .and_then(|c| c.iter().copied().find(|&j| !used[j]));
            let Some(j) = next else {
                break false;
            };
            used[j] = true;
            let w = &ways[j];
            all_inner &= w.inner;
            if w.first == tail {
                ring.extend_from_slice(&w.points[1..]);
                tail = w.last;
            } else {
                ring.extend(w.points[..w.points.len() - 1].iter().rev());
                tail = w.first;
            }
        };
        if closed {
            rings.push(ring);
            inner_only.push(all_inner);
        } else {
            unclosed += 1;
        }
    }
    (rings, inner_only, unclosed)
}

fn signed_area(ring: &[Point]) -> f64 {
    ring.windows(2)
        .map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1])
        .sum::<f64>()
        / 2.0
}

fn bbox(ring: &[Point]) -> [f64; 4] {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for p in ring {
        b[0] = b[0].min(p[0]);
        b[1] = b[1].min(p[1]);
        b[2] = b[2].max(p[0]);
        b[3] = b[3].max(p[1]);
    }
    b
}

fn bbox_contains(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3]
}

/// Whether the point is inside the ring (crossing number; points on the boundary may go either way).
fn point_in_ring(p: Point, ring: &[Point]) -> bool {
    let mut inside = false;
    for w in ring.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

/// Index that speeds up point-in-ring tests for large rings: edges bucketed by horizontal y strips.
struct StripIndex {
    y0: f64,
    height: f64,
    strips: Vec<Vec<u32>>,
}

/// Rings with more vertices than this get an index.
const INDEX_MIN_POINTS: usize = 256;

impl StripIndex {
    fn new(ring: &[Point], bbox: &[f64; 4]) -> Self {
        let n = ((ring.len() as f64).sqrt() as usize).max(1);
        let height = ((bbox[3] - bbox[1]) / n as f64).max(f64::MIN_POSITIVE);
        let mut strips = vec![Vec::new(); n];
        let strip = |y: f64| (((y - bbox[1]) / height) as usize).min(n - 1);
        for (i, w) in ring.windows(2).enumerate() {
            let (lo, hi) = (w[0][1].min(w[1][1]), w[0][1].max(w[1][1]));
            for s in &mut strips[strip(lo)..=strip(hi)] {
                s.push(i as u32);
            }
        }
        Self {
            y0: bbox[1],
            height,
            strips,
        }
    }

    fn contains(&self, p: Point, ring: &[Point]) -> bool {
        let n = self.strips.len();
        let k = (p[1] - self.y0) / self.height;
        if !(0.0..=n as f64).contains(&k) {
            return false;
        }
        let mut inside = false;
        for &i in &self.strips[(k as usize).min(n - 1)] {
            let (a, b) = (ring[i as usize], ring[i as usize + 1]);
            if (a[1] > p[1]) != (b[1] > p[1]) {
                let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                if p[0] < x {
                    inside = !inside;
                }
            }
        }
        inside
    }
}

/// Whether `inner` lies inside `outer`. Takes a majority vote over several edge midpoints so rings
/// that share vertices or edges are still classified.
fn ring_in_ring(inner: &[Point], outer: &[Point], index: Option<&StripIndex>) -> bool {
    let segs = inner.len() - 1;
    let samples = segs.min(5);
    let mut votes = 0;
    for k in 0..samples {
        let i = k * segs / samples;
        let (a, b) = (inner[i], inner[i + 1]);
        let m = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
        let inside = match index {
            Some(ix) => ix.contains(m, outer),
            None => point_in_ring(m, outer),
        };
        if inside {
            votes += 1;
        }
    }
    votes * 2 > samples
}

/// Builds polygons from ring nesting.
pub fn nest_rings(rings: Vec<Vec<Point>>) -> Vec<Vec<Vec<Point>>> {
    let n = rings.len();
    nest_rings_except(rings, &vec![false; n])
}

/// Builds polygons from ring nesting. When a `not_outer` ring would become an outer, that ring and
/// its holes are dropped (islands inside those holes are kept).
fn nest_rings_except(rings: Vec<Vec<Point>>, not_outer: &[bool]) -> Vec<Vec<Vec<Point>>> {
    struct R {
        pts: Vec<Point>,
        area: f64,
        bbox: [f64; 4],
        not_outer: bool,
    }
    let mut rs: Vec<R> = rings
        .into_iter()
        .zip(not_outer)
        .filter(|(r, _)| r.len() >= 4)
        .filter_map(|(pts, &not_outer)| {
            let area = signed_area(&pts).abs();
            (area > 0.0).then(|| R {
                bbox: bbox(&pts),
                area,
                pts,
                not_outer,
            })
        })
        .collect();
    // Stable sort keeps the original order for equal areas.
    rs.sort_by(|a, b| b.area.total_cmp(&a.area));
    let n = rs.len();
    let mut depth = vec![0usize; n];
    let mut parent = vec![usize::MAX; n];
    // Indexes for large rings (built only when a ring is tested repeatedly).
    let mut indexes: Vec<Option<StripIndex>> = (0..n).map(|_| None).collect();
    let mut uses = vec![0u32; n];
    for i in 0..n {
        // The parent is the first containing ring when scanning larger rings from smallest up.
        for j in (0..i).rev() {
            if !bbox_contains(&rs[j].bbox, &rs[i].bbox) {
                continue;
            }
            uses[j] += 1;
            if indexes[j].is_none() && uses[j] > 4 && rs[j].pts.len() > INDEX_MIN_POINTS {
                indexes[j] = Some(StripIndex::new(&rs[j].pts, &rs[j].bbox));
            }
            if ring_in_ring(&rs[i].pts, &rs[j].pts, indexes[j].as_ref()) {
                parent[i] = j;
                depth[i] = depth[j] + 1;
                break;
            }
        }
    }
    let mut polygon_of = vec![usize::MAX; n];
    let mut polygons: Vec<Vec<Vec<Point>>> = Vec::new();
    let mut taken: Vec<Option<R>> = rs.into_iter().map(Some).collect();
    for i in 0..n {
        let r = taken[i].take().unwrap();
        if depth[i].is_multiple_of(2) {
            if !r.not_outer {
                polygon_of[i] = polygons.len();
                polygons.push(vec![r.pts]);
            }
        } else if let Some(p) = polygons.get_mut(polygon_of[parent[i]]) {
            p.push(r.pts);
        }
    }
    polygons
}

/// Builds polygons from member ways. `incomplete` means members are missing (then, and when a chain
/// does not close, rings made only of inner ways never become outers).
pub fn assemble(ways: &[MemberWay], incomplete: bool) -> Assembled {
    let (rings, inner_only, unclosed) = build_rings_with_roles(ways);
    let not_outer = if incomplete || unclosed > 0 {
        inner_only
    } else {
        vec![false; rings.len()]
    };
    Assembled {
        polygons: nest_rings_except(rings, &not_outer),
        unclosed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_index_matches_plain_test() {
        // Jagged star-shaped ring (2000 vertices).
        let n = 2000;
        let mut ring: Vec<Point> = (0..n)
            .map(|i| {
                let a = i as f64 / n as f64 * std::f64::consts::TAU;
                let r = if i % 2 == 0 {
                    1.0
                } else {
                    0.6 + 0.3 * ((i * 7) % 5) as f64 / 5.0
                };
                [r * a.cos(), r * a.sin()]
            })
            .collect();
        ring.push(ring[0]);
        let ix = StripIndex::new(&ring, &bbox(&ring));
        let mut seed = 12345u64;
        for _ in 0..20000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let x = ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.4 - 1.2;
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let y = ((seed >> 11) as f64 / (1u64 << 53) as f64) * 2.4 - 1.2;
            assert_eq!(
                ix.contains([x, y], &ring),
                point_in_ring([x, y], &ring),
                "{x} {y}"
            );
        }
    }

    fn way(first: i64, last: i64, pts: &[[f64; 2]]) -> MemberWay {
        MemberWay {
            first,
            last,
            points: pts.to_vec(),
            inner: false,
        }
    }

    fn square(x: f64, y: f64, s: f64) -> Vec<Point> {
        vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]
    }

    #[test]
    fn joins_open_ways_in_any_direction() {
        // A square split into 3 ways, one reversed.
        let ways = vec![
            way(1, 2, &[[0.0, 0.0], [1.0, 0.0]]),
            way(3, 2, &[[1.0, 1.0], [1.0, 0.0]]),
            way(3, 1, &[[1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]),
            // Unclosed chain.
            way(10, 11, &[[5.0, 5.0], [6.0, 5.0]]),
        ];
        let (rings, unclosed) = build_rings(&ways);
        assert_eq!(unclosed, 1);
        assert_eq!(rings.len(), 1);
        let r = &rings[0];
        assert_eq!(r.len(), 5);
        assert_eq!(r.first(), r.last());
        assert!((signed_area(r).abs() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn nesting_decides_outer_and_inner() {
        // Outer, hole, island in the hole, and a separate outer. Roles are ignored, so order is
        // arbitrary.
        let rings = vec![
            square(2.0, 2.0, 2.0),  // island in the hole
            square(0.0, 0.0, 10.0), // outer
            square(20.0, 0.0, 1.0), // separate outer
            square(1.0, 1.0, 5.0),  // hole
        ];
        let polys = nest_rings(rings);
        assert_eq!(polys.len(), 3);
        assert_eq!(polys[0].len(), 2, "outer with one hole");
        assert_eq!(polys[0][0], square(0.0, 0.0, 10.0));
        assert_eq!(polys[0][1], square(1.0, 1.0, 5.0));
        assert_eq!(polys[1], vec![square(2.0, 2.0, 2.0)]);
        assert_eq!(polys[2], vec![square(20.0, 0.0, 1.0)]);
    }

    #[test]
    fn hole_touching_the_outer_ring() {
        // A hole sharing an edge with the outer is still a hole.
        let outer = square(0.0, 0.0, 4.0);
        let hole = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0], [0.0, 0.0]];
        let polys = nest_rings(vec![hole.clone(), outer.clone()]);
        assert_eq!(polys, vec![vec![outer, hole]]);
    }

    #[test]
    fn incomplete_relation_keeps_closed_rings_but_not_lone_holes() {
        let closed = |id: i64, r: Vec<Point>, inner: bool| MemberWay {
            first: id,
            last: id,
            points: r,
            inner,
        };
        // The outer is cut at the extract edge and does not close; the inner and a separate outer
        // are closed.
        let ways = vec![
            MemberWay {
                first: 1,
                last: 2,
                points: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]],
                inner: false,
            },
            closed(3, square(2.0, 2.0, 2.0), true),
            closed(4, square(20.0, 0.0, 1.0), false),
        ];
        let a = assemble(&ways, false);
        assert_eq!(a.unclosed, 1);
        // A ring made only of holes does not become an outer.
        assert_eq!(a.polygons, vec![vec![square(20.0, 0.0, 1.0)]]);

        // A closed outer with its holes is assembled even if other members are missing.
        let ways = vec![
            closed(5, square(0.0, 0.0, 10.0), false),
            closed(3, square(2.0, 2.0, 2.0), true),
        ];
        let a = assemble(&ways, true);
        assert_eq!(
            a.polygons,
            vec![vec![square(0.0, 0.0, 10.0), square(2.0, 2.0, 2.0)]]
        );
        // Without missing members roles are ignored (a mis-tagged inner becomes an outer).
        let ways = vec![closed(3, square(2.0, 2.0, 2.0), true)];
        assert_eq!(assemble(&ways, false).polygons.len(), 1);
        assert!(assemble(&ways, true).polygons.is_empty());
    }
}
