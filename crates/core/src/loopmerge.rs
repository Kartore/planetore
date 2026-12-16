//! Line merging: cuts small loops, drops stubs, and at junctions joins the lines that continue
//! straightest.
//!
//! Port of Planetiler's `LoopLineMerger` (Apache-2.0,
//! <https://github.com/onthegomap/planetiler/blob/main/planetiler-core/src/main/java/com/onthegomap/planetiler/util/LoopLineMerger.java>),
//! which Planetiler's `FeatureMerge.mergeLineStrings` uses.
//!
//! 1. Split lines at points shared with other lines (or themselves)
//! 2. Join at points where exactly two lines meet
//! 3. For loops up to `loop_min_length`, keep only the shortest path between the ends (merging
//!    dual carriageways into one line)
//! 4. Drop dead-end stubs shorter than `stub_min_length`
//! 5. Simplify (points shared between lines stay fixed) and deduplicate identical lines
//! 6. Where three or more lines meet, join the straightest pairs first
//! 7. Drop lines shorter than `min_length`
//!
//! Coordinates are integer extent units (Planetiler's `TILE_PRECISION`, 1/16 px), so no rounding is
//! needed. Lengths and tolerances are in extent units too.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::fasthash::HashMap;

use crate::geom::IPoint;

#[derive(Debug, Clone, Copy)]
pub struct LoopMerge {
    /// Drop lines shorter than this (no dropping if <= 0).
    pub min_length: f64,
    /// Cut loops up to this length (no cutting if <= 0).
    pub loop_min_length: f64,
    /// Drop stubs shorter than this (no dropping if <= 0).
    pub stub_min_length: f64,
    /// Simplification tolerance (negative: no simplification; 0 still removes collinear points).
    pub tolerance: f64,
    /// Where three or more lines meet, join the straightest pairs.
    pub merge_strokes: bool,
}

impl Default for LoopMerge {
    /// Drops nothing and does not simplify (only joins).
    fn default() -> Self {
        Self {
            min_length: 0.0,
            loop_min_length: 0.0,
            stub_min_length: 0.0,
            tolerance: -1.0,
            merge_strokes: false,
        }
    }
}

/// Directed edge: edge pair index and direction (true = original line direction).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct E {
    p: usize,
    fwd: bool,
}

impl E {
    fn rev(self) -> E {
        E {
            p: self.p,
            fwd: !self.fwd,
        }
    }
}

struct Pair {
    /// Start/end nodes in the original line direction.
    a: usize,
    b: usize,
    coords: Vec<IPoint>,
    length: f64,
    /// Whether each direction has been removed.
    removed: [bool; 2],
}

struct Node {
    pt: IPoint,
    edges: Vec<E>,
}

struct Graph {
    nodes: Vec<Node>,
    pairs: Vec<Pair>,
    /// Node order (removed nodes are filtered out later).
    order: Vec<usize>,
}

fn dist(a: IPoint, b: IPoint) -> f64 {
    ((b[0] - a[0]) as f64).hypot((b[1] - a[1]) as f64)
}

fn length(l: &[IPoint]) -> f64 {
    l.windows(2).map(|w| dist(w[0], w[1])).sum()
}

/// Same as Planetiler's DouglasPeuckerSimplifier (tolerance 0 still removes collinear points).
fn simplify(l: &[IPoint], tolerance: f64) -> Vec<IPoint> {
    if l.len() <= 2 {
        return l.to_vec();
    }
    let sq = tolerance * tolerance.abs();
    let seg = |p: IPoint, a: IPoint, b: IPoint| {
        let (px, py) = (p[0] as f64, p[1] as f64);
        let (mut x, mut y) = (a[0] as f64, a[1] as f64);
        let (dx, dy) = (b[0] as f64 - x, b[1] as f64 - y);
        if dx != 0.0 || dy != 0.0 {
            let t = ((px - x) * dx + (py - y) * dy) / (dx * dx + dy * dy);
            if t > 1.0 {
                x = b[0] as f64;
                y = b[1] as f64;
            } else if t > 0.0 {
                x += dx * t;
                y += dy * t;
            }
        }
        (px - x).powi(2) + (py - y).powi(2)
    };
    let mut keep = vec![false; l.len()];
    keep[0] = true;
    keep[l.len() - 1] = true;
    let mut stack = vec![(0, l.len() - 1)];
    while let Some((first, last)) = stack.pop() {
        let mut max = sq;
        let mut index = None;
        for i in first + 1..last {
            let d = seg(l[i], l[first], l[last]);
            if d > max {
                max = d;
                index = Some(i);
            }
        }
        if let Some(i) = index {
            keep[i] = true;
            if i - first > 1 {
                stack.push((first, i));
            }
            if last - i > 1 {
                stack.push((i, last));
            }
        }
    }
    l.iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

impl Graph {
    fn from(&self, e: E) -> usize {
        let p = &self.pairs[e.p];
        if e.fwd { p.a } else { p.b }
    }

    fn to(&self, e: E) -> usize {
        self.from(e.rev())
    }

    fn len(&self, e: E) -> f64 {
        self.pairs[e.p].length
    }

    fn is_loop(&self, e: E) -> bool {
        let p = &self.pairs[e.p];
        p.a == p.b
    }

    fn removed(&self, e: E) -> bool {
        self.pairs[e.p].removed[e.fwd as usize]
    }

    /// Points of an edge, in its direction.
    fn coords(&self, e: E) -> Vec<IPoint> {
        let c = &self.pairs[e.p].coords;
        if e.fwd {
            c.clone()
        } else {
            c.iter().rev().copied().collect()
        }
    }

    fn same_coords(&self, x: E, y: E) -> bool {
        let (a, b) = (&self.pairs[x.p].coords, &self.pairs[y.p].coords);
        if a.len() != b.len() {
            return false;
        }
        if x.fwd == y.fwd {
            a == b
        } else {
            a.iter().eq(b.iter().rev())
        }
    }

    fn first_two(&self, e: E) -> (IPoint, IPoint) {
        let c = &self.pairs[e.p].coords;
        if e.fwd {
            (c[0], c[1])
        } else {
            (c[c.len() - 1], c[c.len() - 2])
        }
    }

    fn new_pair(&mut self, a: usize, b: usize, coords: Vec<IPoint>, length: f64) -> E {
        self.pairs.push(Pair {
            a,
            b,
            coords,
            length,
            removed: [false; 2],
        });
        E {
            p: self.pairs.len() - 1,
            fwd: true,
        }
    }

    /// Skips the edge if one with the same point sequence already exists.
    fn add_edge(&mut self, n: usize, e: E) {
        if self.nodes[n].edges.iter().any(|&o| self.same_coords(o, e)) {
            return;
        }
        self.nodes[n].edges.push(e);
    }

    fn remove_edge(&mut self, n: usize, e: E) {
        if let Some(i) = self.nodes[n].edges.iter().position(|&o| o == e) {
            self.nodes[n].edges.remove(i);
        }
    }

    fn remove(&mut self, e: E) {
        if !self.removed(e) {
            let (f, t) = (self.from(e), self.to(e));
            self.remove_edge(f, e);
            self.remove_edge(t, e.rev());
            self.pairs[e.p].removed[e.fwd as usize] = true;
        }
    }

    fn degree_two_merge_all(&mut self) {
        for i in 0..self.order.len() {
            let n = self.order[i];
            self.degree_two_merge(n);
        }
        let nodes = &self.nodes;
        self.order.retain(|&n| !nodes[n].edges.is_empty());
    }

    fn degree_two_merge(&mut self, n: usize) -> Option<E> {
        if let [a, b] = self.nodes[n].edges[..]
            && !self.is_loop(a)
            && !self.is_loop(b)
        {
            return Some(self.merge_two(n, a, b));
        }
        None
    }

    /// Joins edges `e1` and `e2` at node `n`, preserving the original line direction where possible.
    fn merge_two(&mut self, n: usize, e1: E, e2: E) -> E {
        let (a, b) = if e1.fwd { (e2, e1) } else { (e1, e2) };
        self.remove_edge(n, a);
        self.remove_edge(n, b);
        let mut coords = self.coords(a);
        coords.reverse();
        coords.extend(self.coords(b).into_iter().skip(1));
        let (ta, tb) = (self.to(a), self.to(b));
        let length = self.len(a) + self.len(b);
        let c = self.new_pair(ta, tb, coords, length);
        self.remove_edge(ta, a.rev());
        self.remove_edge(tb, b.rev());
        self.add_edge(ta, c);
        if ta != tb {
            self.add_edge(tb, c.rev());
        }
        c
    }

    fn stroke_merge(&mut self) {
        for i in 0..self.order.len() {
            let n = self.order[i];
            let edges = self.nodes[n].edges.clone();
            if edges.len() < 2 {
                continue;
            }
            let mut pairs: Vec<(E, E, f64)> = Vec::new();
            for (i, &a) in edges.iter().enumerate() {
                for &b in &edges[i + 1..] {
                    if a != b.rev() {
                        pairs.push((a, b, self.angle_between(a, b)));
                    }
                }
            }
            pairs.sort_by(|x, y| x.2.total_cmp(&y.2));
            let mut merged: Vec<E> = Vec::new();
            for &(a, b, _) in pairs.iter().rev() {
                if merged.contains(&a) || merged.contains(&b) {
                    continue;
                }
                let from = self.from(a);
                self.merge_two(from, a, b);
                merged.push(a);
                merged.push(b);
            }
        }
    }

    /// Angle between the outgoing directions of two edges (0..pi; pi means straight on).
    fn angle_between(&self, a: E, b: E) -> f64 {
        let ang = |e: E| {
            let (p, q) = self.first_two(e);
            ((q[1] - p[1]) as f64).atan2((q[0] - p[0]) as f64)
        };
        let mut d = ang(a) - ang(b);
        // JTS Angle.normalize: wrap into (-pi, pi].
        while d > std::f64::consts::PI {
            d -= 2.0 * std::f64::consts::PI;
        }
        while d <= -std::f64::consts::PI {
            d += 2.0 * std::f64::consts::PI;
        }
        d.abs()
    }

    fn break_loops(&mut self, loop_min_length: f64) {
        for i in 0..self.order.len() {
            let n = self.order[i];
            if self.nodes[n].edges.len() <= 1 {
                continue;
            }
            for current in self.nodes[n].edges.clone() {
                if !self.nodes[n].edges.contains(&current) {
                    continue;
                }
                let mut loops: Vec<(E, f64)> = Vec::new();
                for &other in &self.nodes[n].edges {
                    let d = self.len(other)
                        + self.shortest_distance(
                            self.to(other),
                            self.to(current),
                            self.from(current),
                            loop_min_length - self.len(other),
                        );
                    if d <= loop_min_length {
                        loops.push((other, d));
                    }
                }
                if loops.len() > 1 {
                    // Ties go to the earlier one (as Java's Stream.min).
                    let min = loops
                        .iter()
                        .enumerate()
                        .min_by(|x, y| x.1.1.total_cmp(&y.1.1).then(x.0.cmp(&y.0)))
                        .map(|(i, _)| i)
                        .unwrap();
                    for (j, &(e, _)) in loops.iter().enumerate() {
                        if j != min {
                            self.remove(e);
                        }
                    }
                }
            }
        }
    }

    /// Shortest path length from `start` to `end` avoiding `exclude` (A*). Paths longer than
    /// `max_length` are not explored.
    fn shortest_distance(&self, start: usize, end: usize, exclude: usize, max_length: f64) -> f64 {
        #[derive(PartialEq)]
        struct Cand(f64, f64, usize);
        impl Eq for Cand {}
        impl PartialOrd for Cand {
            fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
                Some(self.cmp(o))
            }
        }
        impl Ord for Cand {
            fn cmp(&self, o: &Self) -> Ordering {
                // Min-heap order.
                o.0.total_cmp(&self.0).then(o.2.cmp(&self.2))
            }
        }
        let end_pt = self.nodes[end].pt;
        let mut best: HashMap<usize, f64> = HashMap::default();
        let mut frontier = BinaryHeap::new();
        if exclude != start {
            frontier.push(Cand(dist(self.nodes[start].pt, end_pt), 0.0, start));
        }
        while let Some(Cand(_, length, cur)) = frontier.pop() {
            if cur == end {
                return length;
            }
            for &e in &self.nodes[cur].edges {
                let nb = self.to(e);
                if nb == exclude {
                    continue;
                }
                let nd = length + self.len(e);
                if nd < *best.get(&nb).unwrap_or(&f64::INFINITY) {
                    best.insert(nb, nd);
                    let total = nd + dist(self.nodes[nb].pt, end_pt);
                    if total <= max_length {
                        frontier.push(Cand(total, nd, nb));
                    }
                }
            }
        }
        f64::INFINITY
    }

    fn is_short_stub(&self, e: E, stub_min_length: f64) -> bool {
        !self.removed(e)
            && self.len(e) < stub_min_length
            && (self.nodes[self.from(e)].edges.len() == 1
                || self.nodes[self.to(e)].edges.len() == 1
                || self.is_loop(e))
    }

    fn remove_short_stubs(&mut self, stub_min_length: f64) {
        // Shortest first (ties in insertion order).
        #[derive(PartialEq)]
        struct Item(f64, u64, E);
        impl Eq for Item {}
        impl PartialOrd for Item {
            fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
                Some(self.cmp(o))
            }
        }
        impl Ord for Item {
            fn cmp(&self, o: &Self) -> Ordering {
                o.0.total_cmp(&self.0).then(o.1.cmp(&self.1))
            }
        }
        let mut seq = 0u64;
        let mut queue = BinaryHeap::new();
        let mut push = |q: &mut BinaryHeap<Item>, len: f64, e: E| {
            q.push(Item(len, seq, e));
            seq += 1;
        };
        for &n in &self.order {
            for &e in &self.nodes[n].edges {
                if self.is_short_stub(e, stub_min_length) {
                    push(&mut queue, self.len(e), e);
                }
            }
        }
        while let Some(Item(_, _, e)) = queue.pop() {
            if self.removed(e) {
                continue;
            }
            if self.is_short_stub(e, stub_min_length) {
                self.remove(e);
            }
            let (f, t) = (self.from(e), self.to(e));
            for (k, n) in [f, t].into_iter().enumerate() {
                if k == 1 && f == t {
                    break;
                }
                if let Some(m) = self.degree_two_merge(n) {
                    push(&mut queue, self.len(m), m);
                }
                if let [other] = self.nodes[n].edges[..]
                    && self.is_short_stub(other, stub_min_length)
                {
                    push(&mut queue, self.len(other), other);
                }
            }
        }
    }

    fn simplify_all(&mut self, tolerance: f64) {
        let mut to_remove = Vec::new();
        for &n in &self.order {
            for &e in &self.nodes[n].edges {
                if e.fwd {
                    let c = &mut self.pairs[e.p].coords;
                    *c = simplify(c, tolerance);
                    if c.len() < 2 || (c.len() == 2 && c[0] == c[1]) {
                        to_remove.push(e);
                    }
                }
            }
        }
        for e in to_remove {
            self.remove(e);
        }
    }

    fn remove_duplicates(&mut self) {
        for i in 0..self.order.len() {
            let n = self.order[i];
            let edges = self.nodes[n].edges.clone();
            let mut to_remove = Vec::new();
            for (i, &a) in edges.iter().enumerate() {
                for &b in &edges[i + 1..] {
                    if self.to(b) == self.to(a) && self.same_coords(a, b) {
                        to_remove.push(b);
                    }
                }
            }
            for e in to_remove {
                self.remove(e);
            }
        }
    }

    fn remove_short(&mut self, min_length: f64) {
        for i in 0..self.order.len() {
            let n = self.order[i];
            for e in self.nodes[n].edges.clone() {
                if self.len(e) < min_length {
                    self.remove(e);
                }
            }
        }
    }
}

/// Splits lines at interior points shared with other lines (or themselves).
fn node_lines(lines: Vec<Vec<IPoint>>) -> Vec<Vec<IPoint>> {
    let mut counts: HashMap<IPoint, u32> = HashMap::default();
    let mut deduped = Vec::with_capacity(lines.len());
    for l in lines {
        let mut s: Vec<IPoint> = Vec::with_capacity(l.len());
        for p in l {
            if s.last() != Some(&p) {
                s.push(p);
                *counts.entry(p).or_default() += 1;
            }
        }
        if s.len() >= 2 {
            deduped.push(s);
        }
    }
    let mut out = Vec::with_capacity(deduped.len());
    for l in deduped {
        let mut start = 0;
        for i in 1..l.len().saturating_sub(1) {
            if counts[&l[i]] > 1 {
                out.push(l[start..=i].to_vec());
                start = i;
            }
        }
        out.push(l[start..].to_vec());
    }
    out
}

/// Merges lines (steps in the [module docs](self)). Output keeps the original line direction where
/// possible.
pub fn loop_line_merge(lines: Vec<Vec<IPoint>>, opts: &LoopMerge) -> Vec<Vec<IPoint>> {
    let mut g = Graph {
        nodes: Vec::new(),
        pairs: Vec::new(),
        order: Vec::new(),
    };
    let mut at: HashMap<IPoint, usize> = HashMap::default();
    let mut node = |g: &mut Graph, p: IPoint| {
        *at.entry(p).or_insert_with(|| {
            g.nodes.push(Node {
                pt: p,
                edges: Vec::new(),
            });
            g.order.push(g.nodes.len() - 1);
            g.nodes.len() - 1
        })
    };
    for l in node_lines(lines) {
        let a = node(&mut g, l[0]);
        let b = node(&mut g, l[l.len() - 1]);
        let len = length(&l);
        let e = g.new_pair(a, b, l, len);
        g.add_edge(a, e);
        if a != b {
            g.add_edge(b, e.rev());
        }
    }
    g.degree_two_merge_all();
    if opts.loop_min_length > 0.0 {
        g.break_loops(opts.loop_min_length);
        g.degree_two_merge_all();
    }
    if opts.stub_min_length > 0.0 {
        g.remove_short_stubs(opts.stub_min_length);
    }
    if opts.tolerance >= 0.0 {
        g.simplify_all(opts.tolerance);
        g.remove_duplicates();
        g.degree_two_merge_all();
    }
    if opts.merge_strokes {
        g.stroke_merge();
        g.degree_two_merge_all();
    }
    if opts.min_length > 0.0 {
        g.remove_short(opts.min_length);
    }
    let mut out = Vec::new();
    for &n in &g.order {
        for &e in &g.nodes[n].edges {
            if e.fwd {
                out.push(g.pairs[e.p].coords.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(min: f64) -> LoopMerge {
        LoopMerge {
            min_length: min,
            loop_min_length: min,
            stub_min_length: min.min(8.0),
            tolerance: 0.0,
            merge_strokes: true,
        }
    }

    #[test]
    fn joins_at_shared_ends() {
        let out = loop_line_merge(
            vec![vec![[0, 0], [10, 0]], vec![[10, 0], [20, 0]]],
            &LoopMerge::default(),
        );
        assert_eq!(out, vec![vec![[0, 0], [10, 0], [20, 0]]]);
        // Joins even when directions are opposite.
        let out = loop_line_merge(
            vec![vec![[0, 0], [10, 0]], vec![[20, 0], [10, 0]]],
            &LoopMerge::default(),
        );
        assert_eq!(out.len(), 1);
        assert_eq!(length(&out[0]), 20.0);
    }

    #[test]
    fn collapses_dual_carriageway() {
        // Dual carriageway: two lines meeting at both ends (a loop) plus a continuing line.
        let lines = vec![
            vec![[0, 0], [100, 0]],
            vec![[100, 0], [150, 4], [200, 0]],
            vec![[200, 0], [150, -4], [100, 0]],
            vec![[200, 0], [300, 0]],
        ];
        let out = loop_line_merge(lines, &opts(150.0));
        assert_eq!(out.len(), 1, "{out:?}");
        assert!((length(&out[0]) - 300.0).abs() < 1.0);
        // Without loop cutting it does not become one line.
        let out = loop_line_merge(
            vec![
                vec![[0, 0], [100, 0]],
                vec![[100, 0], [150, 4], [200, 0]],
                vec![[200, 0], [150, -4], [100, 0]],
                vec![[200, 0], [300, 0]],
            ],
            &LoopMerge::default(),
        );
        assert!(out.len() > 1);
    }

    #[test]
    fn removes_stubs_and_short_lines() {
        let lines = vec![
            vec![[0, 0], [100, 0]],
            vec![[100, 0], [200, 0]],
            // Stub sticking out sideways.
            vec![[100, 0], [100, 5]],
            // Short isolated line.
            vec![[500, 500], [510, 500]],
        ];
        let out = loop_line_merge(lines, &opts(50.0));
        // Collinear points are removed by simplification.
        assert_eq!(out, vec![vec![[0, 0], [200, 0]]]);
    }

    #[test]
    fn strokes_follow_the_straightest_path() {
        // Cross: the two straight pairs are joined.
        let lines = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [20, 0]],
            vec![[10, -10], [10, 0]],
            vec![[10, 0], [10, 10]],
        ];
        let mut out = loop_line_merge(lines, &opts(0.0));
        out.sort();
        assert_eq!(
            out,
            vec![
                vec![[0, 0], [10, 0], [20, 0]],
                vec![[10, -10], [10, 0], [10, 10]]
            ]
        );
    }

    #[test]
    fn splits_at_shared_midpoints_and_simplifies() {
        // The second line starts at an interior point of the first.
        let lines = vec![vec![[0, 0], [5, 0], [10, 0]], vec![[5, 0], [5, 10]]];
        let mut out = loop_line_merge(
            lines,
            &LoopMerge {
                tolerance: 0.0,
                merge_strokes: true,
                ..Default::default()
            },
        );
        out.sort();
        // Collinear points are removed but the junction stays.
        assert_eq!(
            out,
            vec![vec![[0, 0], [5, 0], [10, 0]], vec![[5, 0], [5, 10]]]
        );
        assert_eq!(
            simplify(&[[0, 0], [5, 0], [10, 0]], 0.0),
            vec![[0, 0], [10, 0]]
        );
    }
}
