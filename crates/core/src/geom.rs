//! Geometry: projection, simplification, and slicing into tiles.
//!
//! Three coordinate systems are used:
//! - lon/lat (input)
//! - world: Web Mercator normalized to `[0, 1]` (origin at top left, y down)
//! - pixel: world coordinates times `2^z * EXTENT` at zoom z; tile (x, y) covers
//!   `[x*EXTENT, (x+1)*EXTENT)`

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::f64::consts::PI;

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::{IntOverlayOptions, Overlay};
use i_overlay::i_float::int::point::IntPoint;

/// MVT extent (coordinate width of one tile).
pub const EXTENT: u32 = 4096;
/// Width in extent units of one pixel on a 256 px tile.
pub const PX: f64 = EXTENT as f64 / 256.0;
/// Maximum latitude representable in Web Mercator.
pub const MAX_LAT: f64 = 85.051_128_779_806_59;

/// A point in world or pixel coordinates.
pub type Point = [f64; 2];
/// An integer point in tile coordinates.
pub type IPoint = [i32; 2];

/// How far beyond the top/bottom of the world to project (world units). Like Planetiler, latitudes
/// beyond ±85.05° map outside the world (y = -0.1 to 1.1), so polygons covering the poles (e.g.
/// ocean) reach the buffers of the top and bottom edge tiles.
pub const WORLD_Y_OVERFLOW: f64 = 0.1;

pub fn lonlat_to_world(lon: f64, lat: f64) -> Point {
    let x = (lon + 180.0) / 360.0;
    let s = lat.clamp(-89.9, 89.9).to_radians().sin();
    let y = 0.5 - ((1.0 + s) / (1.0 - s)).ln() / (4.0 * PI);
    [
        x.clamp(0.0, 1.0),
        y.clamp(-WORLD_Y_OVERFLOW, 1.0 + WORLD_Y_OVERFLOW),
    ]
}

pub fn world_to_lonlat(p: Point) -> (f64, f64) {
    let lon = p[0] * 360.0 - 180.0;
    let n = PI - 2.0 * PI * p[1];
    let lat = n.sinh().atan().to_degrees();
    (lon, lat)
}

/// Feature geometry (world coordinates).
#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    /// MultiPoint
    Point(Vec<Point>),
    /// MultiLineString
    Line(Vec<Vec<Point>>),
    /// MultiPolygon. In each polygon the first ring is the exterior, the rest are holes.
    Polygon(Vec<Vec<Vec<Point>>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeometryType {
    Point = 1,
    Line = 2,
    Polygon = 3,
}

impl Geometry {
    pub fn geometry_type(&self) -> GeometryType {
        match self {
            Geometry::Point(_) => GeometryType::Point,
            Geometry::Line(_) => GeometryType::Line,
            Geometry::Polygon(_) => GeometryType::Polygon,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Geometry::Point(p) => p.is_empty(),
            Geometry::Line(l) => l.is_empty(),
            Geometry::Polygon(p) => p.is_empty(),
        }
    }

    /// `[min_x, min_y, max_x, max_y]`
    pub fn bbox(&self) -> Option<[f64; 4]> {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let mut add = |p: &Point| {
            b[0] = b[0].min(p[0]);
            b[1] = b[1].min(p[1]);
            b[2] = b[2].max(p[0]);
            b[3] = b[3].max(p[1]);
        };
        match self {
            Geometry::Point(ps) => ps.iter().for_each(&mut add),
            Geometry::Line(ls) => ls.iter().flatten().for_each(&mut add),
            // Holes are inside the exterior ring, so only it determines the bbox.
            Geometry::Polygon(ps) => ps
                .iter()
                .filter_map(|p| p.first())
                .flatten()
                .for_each(&mut add),
        }
        (b[0] <= b[2]).then_some(b)
    }
}

/// Geometry in integer tile coordinates. The origin is the tile's top left; coordinates may extend
/// into the buffer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TileGeometry {
    Point(Vec<IPoint>),
    Line(Vec<Vec<IPoint>>),
    /// Rings per polygon. Rings are closed (first point equals last).
    Polygon(Vec<Vec<Vec<IPoint>>>),
}

impl TileGeometry {
    pub fn geometry_type(&self) -> GeometryType {
        match self {
            TileGeometry::Point(_) => GeometryType::Point,
            TileGeometry::Line(_) => GeometryType::Line,
            TileGeometry::Polygon(_) => GeometryType::Polygon,
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            TileGeometry::Point(p) => p.is_empty(),
            TileGeometry::Line(l) => l.is_empty(),
            TileGeometry::Polygon(p) => p.is_empty(),
        }
    }
}

/// Twice the ring area (clockwise is positive with y pointing down).
pub fn ring_area2(ring: &[IPoint]) -> i128 {
    // i128: two i32 coordinates give products up to 2^62, and their difference can exceed i64
    // for arbitrary tile coordinates (e.g. a damaged MVT tile). Tile-sized coordinates are far
    // below that, but the decoder accepts any i32.
    let mut a = 0i128;
    for w in ring.windows(2) {
        a += i128::from(w[0][0]) * i128::from(w[1][1]) - i128::from(w[1][0]) * i128::from(w[0][1]);
    }
    a
}

thread_local! {
    static OVERLAY: RefCell<Overlay<i32>> = RefCell::new(Overlay::new_custom(
        256,
        IntOverlayOptions {
            ogc: true,
            ..Default::default()
        },
        Default::default(),
    ));
}

/// Closed ring -> i_overlay contour (open), oriented to match `positive`.
fn to_contour(ring: &[IPoint], positive: bool) -> Vec<IntPoint> {
    let pts = &ring[..ring.len() - 1];
    let it = pts.iter().map(|p| IntPoint::new(p[0], p[1]));
    if (ring_area2(ring) > 0) == positive {
        it.collect()
    } else {
        it.rev().collect()
    }
}

fn from_shapes(shapes: Vec<Vec<Vec<IntPoint>>>) -> Vec<Vec<Vec<IPoint>>> {
    shapes
        .into_iter()
        .filter_map(|shape| {
            let rings: Vec<Vec<IPoint>> = shape
                .into_iter()
                .filter(|c| c.len() >= 3)
                .map(|c| {
                    let mut r: Vec<IPoint> = c.iter().map(|p| [p.x, p.y]).collect();
                    r.push(r[0]);
                    r
                })
                .collect();
            (!rings.is_empty()).then_some(rings)
        })
        .collect()
}

/// Re-fills tile-coordinate polygons into valid (OGC) polygons.
///
/// Orients exteriors positive and holes negative and fills where the winding number is positive.
/// Fixes self-intersections, overlapping exteriors, and holes extending outside the exterior.
/// Parts inverted by self-intersection (e.g. twists from simplifying thin polygons) are dropped
/// (JTS `buffer(0)`, i.e. same as Planetiler). Returns `None` for a single exterior without
/// intersections. Passing polygons of several features yields their union.
pub fn fix_polygons(polys: &[Vec<Vec<IPoint>>]) -> Option<Vec<Vec<Vec<IPoint>>>> {
    // Most are small simple rings (building slices), which i_overlay leaves alone too.
    if let [poly] = polys
        && let [ring] = poly.as_slice()
        && simple_ring(ring)
    {
        return None;
    }
    OVERLAY.with_borrow_mut(|ov| {
        if let [poly] = polys
            && let [ring] = poly.as_slice()
        {
            let c = to_contour(ring, true);
            return ov.simplify_contour(&c, FillRule::Positive).map(from_shapes);
        }
        let contours: Vec<Vec<IntPoint>> = polys
            .iter()
            .flat_map(|p| {
                p.iter()
                    .enumerate()
                    .filter(|(_, r)| r.len() >= 4)
                    .map(|(i, r)| to_contour(r, i == 0))
            })
            .collect();
        Some(from_shapes(
            ov.simplify_source(&contours, FillRule::Positive),
        ))
    })
}

/// Rings with more points go to i_overlay in [`fix_polygons`].
const SIMPLE_RING_MAX_POINTS: usize = 64;

/// Whether a closed ring of up to [`SIMPLE_RING_MAX_POINTS`] points is one that i_overlay keeps as
/// it is: no repeated points, no collinear neighbors, and no edges meeting other than neighbors
/// at their shared point. Larger rings are left to i_overlay (`false`).
fn simple_ring(ring: &[IPoint]) -> bool {
    let n = ring.len().wrapping_sub(1);
    if !(3..=SIMPLE_RING_MAX_POINTS).contains(&n) || ring[0] != ring[n] {
        return false;
    }
    const MAX: i32 = 1 << 28;
    if ring.iter().any(|p| p[0].abs() > MAX || p[1].abs() > MAX) {
        return false;
    }
    let p = |i: usize| [ring[i][0] as i64, ring[i][1] as i64];
    let orient = |a: [i64; 2], b: [i64; 2], c: [i64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    if (0..n).any(|i| orient(p((i + n - 1) % n), p(i), p(i + 1)) == 0) {
        return false;
    }
    let on = |q: [i64; 2], a: [i64; 2], b: [i64; 2]| {
        q[0] >= a[0].min(b[0])
            && q[0] <= a[0].max(b[0])
            && q[1] >= a[1].min(b[1])
            && q[1] <= a[1].max(b[1])
    };
    for i in 0..n {
        let (a, b) = (p(i), p(i + 1));
        for j in i + 2..n {
            if i == 0 && j == n - 1 {
                continue;
            }
            let (c, d) = (p(j), p(j + 1));
            if a[0].max(b[0]) < c[0].min(d[0])
                || c[0].max(d[0]) < a[0].min(b[0])
                || a[1].max(b[1]) < c[1].min(d[1])
                || c[1].max(d[1]) < a[1].min(b[1])
            {
                continue;
            }
            let (o1, o2, o3, o4) = (
                orient(a, b, c),
                orient(a, b, d),
                orient(c, d, a),
                orient(c, d, b),
            );
            if (o1 == 0 && on(c, a, b))
                || (o2 == 0 && on(d, a, b))
                || (o3 == 0 && on(a, c, d))
                || (o4 == 0 && on(b, c, d))
            {
                return false;
            }
            if (o1 > 0) != (o2 > 0)
                && (o3 > 0) != (o4 > 0)
                && o1 != 0
                && o2 != 0
                && o3 != 0
                && o4 != 0
            {
                return false;
            }
        }
    }
    true
}

/// Contours of tile polygons: exteriors positive, holes negative (rings with fewer than 4 points
/// are skipped).
fn polygon_contours(polys: &[Vec<Vec<IPoint>>]) -> Vec<Vec<IntPoint>> {
    polys
        .iter()
        .flat_map(|p| {
            p.iter()
                .enumerate()
                .filter(|(_, r)| r.len() >= 4)
                .map(|(i, r)| to_contour(r, i == 0))
        })
        .collect()
}

/// Parts of tile polygons `subject` outside the polygons `clip` (valid OGC polygons; overlapping
/// polygons within `subject` or `clip` count as their union).
pub fn polygon_difference(
    subject: &[Vec<Vec<IPoint>>],
    clip: &[Vec<Vec<IPoint>>],
) -> Vec<Vec<Vec<IPoint>>> {
    use i_overlay::core::overlay::ShapeType;
    use i_overlay::core::overlay_rule::OverlayRule;
    OVERLAY.with_borrow_mut(|ov| {
        ov.clear();
        ov.add_source(&polygon_contours(subject), ShapeType::Subject);
        ov.add_source(&polygon_contours(clip), ShapeType::Clip);
        from_shapes(ov.overlay(OverlayRule::Difference, FillRule::Positive))
    })
}

/// Parts of tile lines outside the polygons `clip` (stretches along a polygon's boundary count as
/// inside).
pub fn lines_outside(lines: &[Vec<IPoint>], clip: &[Vec<Vec<IPoint>>]) -> Vec<Vec<IPoint>> {
    use i_overlay::string::clip::{ClipRule, IntClip};
    let paths: Vec<Vec<IntPoint>> = lines
        .iter()
        .filter(|l| l.len() >= 2)
        .map(|l| l.iter().map(|p| IntPoint::new(p[0], p[1])).collect())
        .collect();
    let rule = ClipRule {
        invert: true,
        boundary_included: false,
    };
    polygon_contours(clip)
        .clip_paths(&paths, FillRule::Positive, rule)
        .into_iter()
        .filter(|p| p.len() >= 2)
        .map(|p| p.iter().map(|q| [q.x, q.y]).collect())
        .collect()
}

fn ring_area_f(ring: &[Point]) -> f64 {
    let mut a = 0.0;
    for w in ring.windows(2) {
        a += w[0][0] * w[1][1] - w[1][0] * w[0][1];
    }
    a / 2.0
}

fn line_length(line: &[Point]) -> f64 {
    line.windows(2)
        .map(|w| ((w[1][0] - w[0][0]).powi(2) + (w[1][1] - w[0][1]).powi(2)).sqrt())
        .sum()
}

fn seg_dist2(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let (mut x, mut y) = (a[0], a[1]);
    if len2 > 0.0 {
        let t = ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2;
        if t > 1.0 {
            x = b[0];
            y = b[1];
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }
    (p[0] - x).powi(2) + (p[1] - y).powi(2)
}

/// Visvalingam-Whyatt simplification (endpoints always kept). Removes points whose triangle with
/// their neighbors has area below `tolerance` squared, smallest first (a neighbor's effective area
/// never drops below that of a removed point). Keeps at least `min_points` points (4 for rings,
/// 2 for lines). Equivalent to tippecanoe's `--visvalingam`.
pub fn simplify_visvalingam(points: &[Point], tolerance: f64, min_points: usize) -> Vec<Point> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let n = points.len();
    if n <= min_points.max(2) || tolerance <= 0.0 {
        return points.to_vec();
    }
    let threshold = tolerance * tolerance;
    let area = |a: Point, b: Point, c: Point| {
        ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0
    };
    let mut prev: Vec<usize> = (0..n).map(|i| i.wrapping_sub(1)).collect();
    let mut next: Vec<usize> = (1..=n).collect();
    let mut eff = vec![f64::INFINITY; n];
    // Min-heap of (area, index). Areas are ordered by bits: non-negative f64 bits sort like values.
    let mut heap = BinaryHeap::new();
    for i in 1..n - 1 {
        eff[i] = area(points[i - 1], points[i], points[i + 1]);
        heap.push(Reverse((eff[i].to_bits(), i)));
    }
    let mut removed = vec![false; n];
    let mut left = n;
    let mut floor = 0.0f64;
    while let Some(Reverse((bits, i))) = heap.pop() {
        let a = f64::from_bits(bits);
        if removed[i] || a != eff[i] {
            continue;
        }
        if a >= threshold || left <= min_points {
            break;
        }
        floor = floor.max(a);
        removed[i] = true;
        left -= 1;
        let (p, q) = (prev[i], next[i]);
        next[p] = q;
        prev[q] = p;
        for j in [p, q] {
            if j == 0 || j == n - 1 {
                continue;
            }
            let e = area(points[prev[j]], points[j], points[next[j]]).max(floor);
            eff[j] = e;
            heap.push(Reverse((e.to_bits(), j)));
        }
    }
    points
        .iter()
        .zip(removed)
        .filter_map(|(p, r)| (!r).then_some(*p))
        .collect()
}

/// Douglas-Peucker simplification (endpoints always kept).
pub fn simplify(points: &[Point], tolerance: f64) -> Vec<Point> {
    simplify_forced(points, tolerance, 0)
}

/// Simplifies a polygon ring, keeping at least 2 interior points so it never collapses to a line
/// (same as Planetiler's `DouglasPeuckerSimplifier`: buildings smaller than the tolerance survive
/// as triangles or quads, so the min-size filter decides whether to drop them).
pub fn simplify_ring(points: &[Point], tolerance: f64) -> Vec<Point> {
    if points.len() <= 4 {
        return points.to_vec();
    }
    simplify_forced(points, tolerance, 2)
}

/// Simplifies a polygon ring only outward: a point is removed only if it lies inside the new edge,
/// so adjacent polygons overlap instead of leaving gaps. `exterior` selects the direction (holes
/// shrink).
pub fn simplify_ring_outward(points: &[Point], tolerance: f64, exterior: bool) -> Vec<Point> {
    if points.len() <= 4 {
        return points.to_vec();
    }
    let s = ring_area_f(points).signum();
    simplify_forced_side(points, tolerance, 2, Some(if exterior { s } else { -s }))
}

/// `forced`: number of interior points kept even within tolerance (the farthest point of the first
/// span, then the farthest of its left span).
fn simplify_forced(points: &[Point], tolerance: f64, forced: i32) -> Vec<Point> {
    simplify_forced_side(points, tolerance, forced, None)
}

#[derive(Default)]
struct SimplifyScratch {
    keep: Vec<bool>,
    stack: Vec<(usize, usize, i32)>,
    sig_stack: Vec<(usize, usize, i32, f64)>,
}

thread_local! {
    static SIMPLIFY_SCRATCH: std::cell::RefCell<SimplifyScratch> =
        std::cell::RefCell::new(SimplifyScratch::default());
}

/// With `side = Some(s)`, points where the cross product of edge a->b and p times s is negative
/// (removing them would shrink the polygon) are always kept.
fn simplify_forced_side(
    points: &[Point],
    tolerance: f64,
    forced: i32,
    side: Option<f64>,
) -> Vec<Point> {
    if points.len() <= 2 || (tolerance <= 0.0 && forced == 0) {
        return points.to_vec();
    }
    let n = points.len();
    let sq = tolerance.max(0.0).powi(2);
    SIMPLIFY_SCRATCH.with_borrow_mut(|scratch| {
        let keep = &mut scratch.keep;
        keep.clear();
        keep.resize(n, false);
        keep[0] = true;
        keep[n - 1] = true;
        let stack = &mut scratch.stack;
        stack.clear();
        stack.push((0usize, n - 1, forced));
        while let Some((first, last, forced)) = stack.pop() {
            let force = forced > 0;
            let mut max = if force { -1.0 } else { sq };
            let mut index = 0;
            // Even within tolerance, split at the farthest point outside the edge (where removal
            // shrinks).
            let mut outside = -1.0;
            let mut outside_index = 0;
            for i in first + 1..last {
                let (a, b, p) = (points[first], points[last], points[i]);
                let d = seg_dist2(p, a, b);
                if d > max {
                    max = d;
                    index = i;
                }
                if let Some(sg) = side {
                    let cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
                    if cross * sg < 0.0 && d > outside {
                        outside = d;
                        outside_index = i;
                    }
                }
            }
            if !force && max <= sq && outside >= 0.0 {
                max = f64::INFINITY;
                index = outside_index;
            }
            if force || max > sq {
                keep[index] = true;
                if index - first > 1 {
                    stack.push((first, index, forced - 1));
                }
                if last - index > 1 {
                    stack.push((index, last, forced - 2));
                }
            }
        }
        points
            .iter()
            .zip(keep.iter())
            .filter_map(|(p, k)| (*k).then_some(*p))
            .collect()
    })
}

/// Computes, per point, the squared Douglas-Peucker tolerance at which it is kept: for squared
/// tolerance `sq`, points with value > `sq` are exactly those [`simplify_forced`] keeps. Split
/// points do not depend on the tolerance, and a point survives iff its distance and those of all
/// ancestor splits exceed the tolerance, so the value is the min with the parent's. Endpoints and
/// `forced` points get infinity.
fn simplify_significance_into(points: &[Point], forced: i32, sig: &mut Vec<f64>) {
    sig.clear();
    sig.resize(points.len(), 0.0);
    if let Some(s) = sig.first_mut() {
        *s = f64::INFINITY;
    }
    if let Some(s) = sig.last_mut() {
        *s = f64::INFINITY;
    }
    if points.len() <= 2 {
        return;
    }
    SIMPLIFY_SCRATCH.with_borrow_mut(|scratch| {
        let stack = &mut scratch.sig_stack;
        stack.clear();
        stack.push((0usize, points.len() - 1, forced, f64::INFINITY));
        while let Some((first, last, forced, parent)) = stack.pop() {
            let mut max = -1.0;
            let mut index = 0;
            for i in first + 1..last {
                let d = seg_dist2(points[i], points[first], points[last]);
                if d > max {
                    max = d;
                    index = i;
                }
            }
            let v = if forced > 0 { parent } else { max.min(parent) };
            sig[index] = v;
            if index - first > 1 {
                stack.push((first, index, forced - 1, v));
            }
            if last - index > 1 {
                stack.push((index, last, forced - 2, v));
            }
        }
    });
}

/// Per-line/ring `simplify_significance` of a feature, computed in world coordinates and reused
/// across zooms. Scales are powers of 2, so world and per-zoom distances compare exactly.
#[derive(Default)]
struct PartSig {
    sig: Vec<f64>,
    generation: u32,
}

pub struct SimplifyCache {
    parts: Vec<PartSig>,
    generation: u32,
}

impl Default for SimplifyCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SimplifyCache {
    pub fn new() -> Self {
        Self {
            parts: Vec::new(),
            generation: 1,
        }
    }

    /// Starts a new feature: cached significance values are invalidated but their buffers are kept.
    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            for p in &mut self.parts {
                p.generation = 0;
            }
            self.generation = 1;
        }
    }

    /// Simplifies line/ring `part` (`world` in world coordinates) given as `scaled` at scale
    /// `scale` with tolerance `tolerance`. `forced` is as in [`simplify_forced`].
    fn simplify(
        &mut self,
        part: usize,
        world: &[Point],
        scaled: &[Point],
        scale: f64,
        tolerance: f64,
        forced: i32,
    ) -> Vec<Point> {
        if scaled.len() <= 2 || (tolerance <= 0.0 && forced == 0) {
            return scaled.to_vec();
        }
        if self.parts.len() <= part {
            self.parts.resize_with(part + 1, PartSig::default);
        }
        let p = &mut self.parts[part];
        if p.generation != self.generation {
            simplify_significance_into(world, forced, &mut p.sig);
            p.generation = self.generation;
        }
        let sig = &p.sig;
        let sq = tolerance.max(0.0).powi(2) / (scale * scale);
        scaled
            .iter()
            .zip(sig.iter())
            .filter_map(|(p, v)| (*v > sq).then_some(*p))
            .collect()
    }
}

/// Options for slicing into tiles (in extent units).
#[derive(Debug, Clone, Copy)]
pub struct SliceOptions {
    /// Width kept outside the tile.
    pub buffer: f64,
    /// Simplification tolerance.
    pub tolerance: f64,
    /// Simplify with Visvalingam-Whyatt instead of Douglas-Peucker (removes points whose triangle
    /// area is below the tolerance squared).
    pub visvalingam: bool,
    /// Simplify polygons only outward.
    pub outward: bool,
    /// Whether to clip features to tiles.
    pub clip: ClipMode,
    /// Lines/polygons smaller than this are dropped (length for lines, sqrt of area for polygons).
    pub min_size: f64,
    /// With `Some(id)`, instead of dropping lines/polygons smaller than `min_size`, keep them with
    /// probability proportional to their length/area as a `min_size` segment or `min_size` square,
    /// roughly preserving total length/area (like tippecanoe's tiny polygon reduction). `id` is the
    /// feature ID mixed into the keep decision.
    pub keep_small: Option<u64>,
    /// Extent of tiles to emit (world `[min_x, min_y, max_x, max_y]`); `None` for all.
    pub bounds: Option<[f64; 4]>,
}

/// How features are clipped to tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipMode {
    /// Clip outside the tile buffer (default).
    #[default]
    Clip,
    /// Do not clip; emit the whole feature to every tile it touches (tippecanoe's `--no-clipping`).
    NoClip,
    /// Do not clip; emit the whole feature to one tile per zoom, the one with its first vertex
    /// (tippecanoe's `--no-duplication`).
    SingleTile,
}

/// Range of tiles at zoom `z` touching a world-coordinate extent (inclusive).
pub fn tile_bounds(b: &[f64; 4], z: u8) -> (u32, u32, u32, u32) {
    let n = (1u64 << z) as f64;
    let max = (1u32 << z) - 1;
    let lo = |v: f64| ((v * n).floor().max(0.0) as u32).min(max);
    // An extent ending exactly on a tile edge does not include the next tile.
    let hi = |v: f64, l: u32| (((v * n).ceil() as u32).saturating_sub(1)).clamp(l, max);
    let (x0, y0) = (lo(b[0]), lo(b[1]));
    (x0, hi(b[2], x0), y0, hi(b[3], y0))
}

/// Geometry in pixel coordinates (intermediate during slicing).
#[derive(Debug, Clone)]
enum PxGeom {
    Points(Vec<Point>),
    Lines(Vec<Vec<Point>>),
    Polygons(Vec<Vec<Vec<Point>>>),
}

impl PxGeom {
    fn first_point(&self) -> Option<Point> {
        match self {
            PxGeom::Points(p) => p.first().copied(),
            PxGeom::Lines(ls) => ls.first().and_then(|l| l.first()).copied(),
            PxGeom::Polygons(ps) => ps
                .first()
                .and_then(|rs| rs.first())
                .and_then(|r| r.first())
                .copied(),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            PxGeom::Points(p) => p.is_empty(),
            PxGeom::Lines(l) => l.is_empty(),
            PxGeom::Polygons(p) => p.is_empty(),
        }
    }

    fn bbox(&self) -> [f64; 4] {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let mut add = |p: &Point| {
            b[0] = b[0].min(p[0]);
            b[1] = b[1].min(p[1]);
            b[2] = b[2].max(p[0]);
            b[3] = b[3].max(p[1]);
        };
        match self {
            PxGeom::Points(ps) => ps.iter().for_each(&mut add),
            PxGeom::Lines(ls) => ls.iter().flatten().for_each(&mut add),
            // The exterior rings suffice.
            PxGeom::Polygons(ps) => ps
                .iter()
                .filter_map(|p| p.first())
                .flatten()
                .for_each(&mut add),
        }
        b
    }

    /// Shifted by `dx` along x.
    fn shifted(&self, dx: f64) -> PxGeom {
        let m = |p: &Point| [p[0] + dx, p[1]];
        match self {
            PxGeom::Points(ps) => PxGeom::Points(ps.iter().map(m).collect()),
            PxGeom::Lines(ls) => {
                PxGeom::Lines(ls.iter().map(|l| l.iter().map(m).collect()).collect())
            }
            PxGeom::Polygons(ps) => PxGeom::Polygons(
                ps.iter()
                    .map(|p| p.iter().map(|r| r.iter().map(m).collect()).collect())
                    .collect(),
            ),
        }
    }

    fn num_points(&self) -> usize {
        match self {
            PxGeom::Points(ps) => ps.len(),
            PxGeom::Lines(ls) => ls.iter().map(Vec::len).sum(),
            PxGeom::Polygons(ps) => ps.iter().flatten().map(Vec::len).sum(),
        }
    }

    /// Keeps only the part where the `axis` coordinate is within `[k1, k2]`.
    fn clip(&self, k1: f64, k2: f64, axis: usize) -> PxGeom {
        match self {
            PxGeom::Points(ps) => PxGeom::Points(
                ps.iter()
                    .filter(|p| p[axis] >= k1 && p[axis] <= k2)
                    .copied()
                    .collect(),
            ),
            PxGeom::Lines(ls) => {
                let mut out = Vec::new();
                for l in ls {
                    clip_line(l, k1, k2, axis, false, &mut out);
                }
                out.retain(|l| l.len() >= 2);
                PxGeom::Lines(out)
            }
            PxGeom::Polygons(ps) => {
                let mut out = Vec::new();
                for poly in ps {
                    let mut rings = Vec::with_capacity(poly.len());
                    for (i, ring) in poly.iter().enumerate() {
                        let mut tmp = Vec::with_capacity(1);
                        clip_line(ring, k1, k2, axis, true, &mut tmp);
                        match tmp.pop() {
                            Some(r) if r.len() >= 4 => rings.push(r),
                            _ if i == 0 => break,
                            _ => {}
                        }
                    }
                    if !rings.is_empty() {
                        out.push(rings);
                    }
                }
                PxGeom::Polygons(out)
            }
        }
    }
}

/// Clips a geometry to the box `[x0, y0, x1, y1]` (same coordinate system); `None` if empty.
pub fn clip_to_box(g: &Geometry, b: [f64; 4]) -> Option<Geometry> {
    let band = |g: Geometry, k1: f64, k2: f64, axis: usize| -> Geometry {
        match g {
            Geometry::Point(ps) => Geometry::Point(
                ps.into_iter()
                    .filter(|p| p[axis] >= k1 && p[axis] <= k2)
                    .collect(),
            ),
            Geometry::Line(ls) => {
                let mut out = Vec::new();
                for l in &ls {
                    clip_line(l, k1, k2, axis, false, &mut out);
                }
                out.retain(|l| l.len() >= 2);
                Geometry::Line(out)
            }
            Geometry::Polygon(ps) => {
                let mut out = Vec::new();
                for poly in &ps {
                    let mut rings = Vec::with_capacity(poly.len());
                    for (i, ring) in poly.iter().enumerate() {
                        let mut tmp = Vec::with_capacity(1);
                        clip_line(ring, k1, k2, axis, true, &mut tmp);
                        match tmp.pop() {
                            Some(r) if r.len() >= 4 => rings.push(r),
                            _ if i == 0 => break,
                            _ => {}
                        }
                    }
                    if !rings.is_empty() {
                        out.push(rings);
                    }
                }
                Geometry::Polygon(out)
            }
        }
    };
    let g = band(g.clone(), b[0], b[2], 0);
    let g = band(g, b[1], b[3], 1);
    (!g.is_empty()).then_some(g)
}

fn intersect(a: Point, b: Point, k: f64, axis: usize) -> Point {
    let t = (k - a[axis]) / (b[axis] - a[axis]);
    let mut p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    p[axis] = k;
    p
}

/// Clips a line (or ring) to the axis-aligned band `[k1, k2]` (same method as geojson-vt).
fn clip_line(
    geom: &[Point],
    k1: f64,
    k2: f64,
    axis: usize,
    is_polygon: bool,
    out: &mut Vec<Vec<Point>>,
) {
    if geom.is_empty() {
        return;
    }
    let mut slice: Vec<Point> = Vec::new();
    for w in geom.windows(2) {
        let (pa, pb) = (w[0], w[1]);
        let (a, b) = (pa[axis], pb[axis]);
        let mut exited = false;
        if a < k1 {
            if b > k1 {
                slice.push(intersect(pa, pb, k1, axis));
            }
        } else if a > k2 {
            if b < k2 {
                slice.push(intersect(pa, pb, k2, axis));
            }
        } else {
            slice.push(pa);
        }
        if b < k1 && a >= k1 {
            slice.push(intersect(pa, pb, k1, axis));
            exited = true;
        }
        if b > k2 && a <= k2 {
            slice.push(intersect(pa, pb, k2, axis));
            exited = true;
        }
        if !is_polygon && exited {
            out.push(std::mem::take(&mut slice));
        }
    }
    let last = geom[geom.len() - 1];
    if last[axis] >= k1 && last[axis] <= k2 {
        slice.push(last);
    }
    if is_polygon && slice.len() >= 3 && slice[0] != slice[slice.len() - 1] {
        slice.push(slice[0]);
    }
    if !slice.is_empty() {
        out.push(slice);
    }
}

fn dedup_round(points: &[Point], ox: f64, oy: f64) -> Vec<IPoint> {
    let mut out: Vec<IPoint> = Vec::with_capacity(points.len());
    for p in points {
        let q = [(p[0] - ox).round() as i32, (p[1] - oy).round() as i32];
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    out
}

fn to_tile(geom: &PxGeom, x: u32, y: u32) -> Option<TileGeometry> {
    let (ox, oy) = (x as f64 * EXTENT as f64, y as f64 * EXTENT as f64);
    let g = match geom {
        PxGeom::Points(ps) => TileGeometry::Point(
            ps.iter()
                .map(|p| [(p[0] - ox).round() as i32, (p[1] - oy).round() as i32])
                .collect(),
        ),
        PxGeom::Lines(ls) => TileGeometry::Line(
            ls.iter()
                .map(|l| dedup_round(l, ox, oy))
                .filter(|l| l.len() >= 2)
                .collect(),
        ),
        PxGeom::Polygons(ps) => {
            let mut polys = Vec::new();
            for poly in ps {
                let mut rings = Vec::new();
                for (i, ring) in poly.iter().enumerate() {
                    let r = dedup_round(ring, ox, oy);
                    let ok = r.len() >= 4 && ring_area2(&r) != 0;
                    if ok {
                        rings.push(r);
                    } else if i == 0 {
                        break;
                    }
                }
                if !rings.is_empty() {
                    polys.push(rings);
                }
            }
            if let Some(fixed) = fix_polygons(&polys) {
                polys = fixed;
            }
            TileGeometry::Polygon(polys)
        }
    };
    (!g.is_empty()).then_some(g)
}

/// Slices a world-coordinate geometry into tiles at zoom `z`.
///
/// `emit` is called with `(x, y, geometry)` for each tile.
pub fn slice_to_tiles(
    geometry: &Geometry,
    z: u8,
    opts: &SliceOptions,
    emit: impl FnMut(u32, u32, TileGeometry),
) {
    slice_to_tiles_with(geometry, z, opts, |_| {}, emit);
}

/// Same as [`slice_to_tiles`], but first passes the simplified point count to `simplified`
/// (including ring closing points and, for polygons, rings dropped as too small; same as
/// Planetiler's `setNumPointsAttr`).
pub fn slice_to_tiles_with(
    geometry: &Geometry,
    z: u8,
    opts: &SliceOptions,
    simplified: impl FnOnce(usize),
    emit: impl FnMut(u32, u32, TileGeometry),
) {
    slice_to_tiles_fill(geometry, z, opts, simplified, emit, None);
}

/// Same as [`slice_to_tiles_with`], but with `fill`, a polygon covering a range of 2+ tiles calls
/// `fill` once with `(x0, x1, y0, y1)` instead of `emit` per tile. Each such tile's geometry is
/// [`fill_square`].
pub fn slice_to_tiles_fill(
    geometry: &Geometry,
    z: u8,
    opts: &SliceOptions,
    simplified: impl FnOnce(usize),
    emit: impl FnMut(u32, u32, TileGeometry),
    fill: Option<&mut dyn FnMut(u32, u32, u32, u32)>,
) {
    slice_to_tiles_cached(geometry, z, opts, simplified, emit, fill, None);
}

/// Turns a too-small polygon (pixel-coordinate exterior `ring`, before simplification) into a
/// `size` square with probability proportional to its area. The square is centered on the mean of
/// the ring points and has the ring's winding. `scale` maps world to pixel coordinates.
fn small_square(ring: &[Point], size: f64, scale: f64, id: u64) -> Option<Vec<Point>> {
    let area = ring_area_f(ring);
    if size <= 0.0 || area == 0.0 || ring.len() < 2 {
        return None;
    }
    let pts = &ring[..ring.len() - 1];
    let n = pts.len() as f64;
    let c = [
        pts.iter().map(|p| p[0]).sum::<f64>() / n,
        pts.iter().map(|p| p[1]).sum::<f64>() / n,
    ];
    if crate::thin::spread_value([c[0] / scale, c[1] / scale], id) >= area.abs() / (size * size) {
        return None;
    }
    let h = size / 2.0;
    let mut sq = vec![
        [c[0] - h, c[1] - h],
        [c[0] + h, c[1] - h],
        [c[0] + h, c[1] + h],
        [c[0] - h, c[1] + h],
        [c[0] - h, c[1] - h],
    ];
    if (ring_area_f(&sq) > 0.0) != (area > 0.0) {
        sq.reverse();
    }
    Some(sq)
}

/// Turns a too-short line (pixel coordinates, before simplification) into a segment of length
/// `size` with probability proportional to its length, oriented start to end and centered on their
/// midpoint.
fn small_segment(line: &[Point], size: f64, scale: f64, id: u64) -> Option<Vec<Point>> {
    let len = line_length(line);
    let (Some(a), Some(b)) = (line.first(), line.last()) else {
        return None;
    };
    if size <= 0.0 || len == 0.0 {
        return None;
    }
    let c = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    if crate::thin::spread_value([c[0] / scale, c[1] / scale], id) >= len / size {
        return None;
    }
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let d = dx.hypot(dy);
    let (ux, uy) = if d > 0.0 {
        (dx / d, dy / d)
    } else {
        (1.0, 0.0)
    };
    let h = size / 2.0;
    Some(vec![
        [c[0] - ux * h, c[1] - uy * h],
        [c[0] + ux * h, c[1] + uy * h],
    ])
}

thread_local! {
    /// Reusable buffer for world-to-pixel scaled coordinates, one per slicing thread.
    static SLICE_SCALED: RefCell<Vec<Point>> = const { RefCell::new(Vec::new()) };
}

/// Same as [`slice_to_tiles_fill`]. When slicing one feature at several zooms, pass `cache` to
/// reuse simplification work across zooms (same result).
pub fn slice_to_tiles_cached(
    geometry: &Geometry,
    z: u8,
    opts: &SliceOptions,
    simplified: impl FnOnce(usize),
    mut emit: impl FnMut(u32, u32, TileGeometry),
    mut fill: Option<&mut dyn FnMut(u32, u32, u32, u32)>,
    mut cache: Option<&mut SimplifyCache>,
) -> usize {
    let scale = (1u64 << z) as f64 * EXTENT as f64;
    // Lines/polygons dropped as smaller than min_size (including those kept by keep_small).
    let mut small = 0;
    let sc = |p: &Point| [p[0] * scale, p[1] * scale];
    let tol = opts.tolerance;
    // Point count for polygons, including dropped rings; for points and lines, the sliced
    // geometry's.
    let mut all_points = 0;
    let px = match geometry {
        Geometry::Point(ps) => PxGeom::Points(ps.iter().map(sc).collect()),
        Geometry::Line(ls) => {
            let mut out = Vec::with_capacity(ls.len());
            for (part, l) in ls.iter().enumerate() {
                SLICE_SCALED.with_borrow_mut(|scaled| {
                    scaled.clear();
                    scaled.extend(l.iter().map(sc));
                    // Length is measured after simplification (same as Planetiler). Simplification
                    // only shortens lines, so drop those already too short before simplifying.
                    let kept = line_length(scaled) >= opts.min_size && {
                        let s = match cache.as_deref_mut() {
                            _ if opts.visvalingam => simplify_visvalingam(scaled, tol, 2),
                            Some(c) => c.simplify(part, l, scaled, scale, tol, 0),
                            None => simplify(scaled, tol),
                        };
                        let ok = s.len() >= 2
                            && (opts.min_size <= 0.0 || line_length(&s) >= opts.min_size);
                        if ok {
                            out.push(s);
                        }
                        ok
                    };
                    if !kept {
                        small += 1;
                        if let Some(id) = opts.keep_small
                            && let Some(seg) = small_segment(scaled, opts.min_size, scale, id)
                        {
                            out.push(seg);
                        }
                    }
                });
            }
            PxGeom::Lines(out)
        }
        Geometry::Polygon(ps) => {
            let mut out = Vec::with_capacity(ps.len());
            let min_area = opts.min_size * opts.min_size;
            let mut part = 0;
            for poly in ps {
                let mut rings = Vec::with_capacity(poly.len());
                let mut outer_kept = true;
                for (i, ring) in poly.iter().enumerate() {
                    SLICE_SCALED.with_borrow_mut(|scaled| {
                        scaled.clear();
                        scaled.extend(ring.iter().map(sc));
                        // Size is measured after simplification (same as Planetiler); thin polygons
                        // collapse and shrink. Short rings that are not simplified are used as is
                        // (the unsimplified ring feeds keep_small).
                        let (s, has_original) = match cache.as_deref_mut() {
                            _ if opts.outward && scaled.len() > 4 => {
                                (simplify_ring_outward(scaled, tol, i == 0), true)
                            }
                            _ if opts.visvalingam && scaled.len() > 4 => {
                                (simplify_visvalingam(scaled, tol, 4), true)
                            }
                            Some(_) if scaled.len() <= 4 => (scaled.clone(), false),
                            Some(c) => (c.simplify(part, ring, scaled, scale, tol, 2), true),
                            None => (simplify_ring(scaled, tol), true),
                        };
                        // Count points of dropped rings too (Planetiler counts the geometry before
                        // dropping).
                        all_points += s.len();
                        if !outer_kept {
                            return;
                        }
                        if s.len() >= 4 && ring_area_f(&s).abs() >= min_area {
                            rings.push(s);
                        } else if i == 0 {
                            outer_kept = false;
                            small += 1;
                            if let Some(id) = opts.keep_small
                                && let Some(sq) = small_square(
                                    if has_original { scaled } else { &s },
                                    opts.min_size,
                                    scale,
                                    id,
                                )
                            {
                                rings.push(sq);
                            }
                        }
                    });
                    part += 1;
                }
                if !rings.is_empty() {
                    out.push(rings);
                }
            }
            PxGeom::Polygons(out)
        }
    };
    let (x0, x1, y0, y1) = match &opts.bounds {
        Some(b) => tile_bounds(b, z),
        None => (0, (1u32 << z) - 1, 0, (1u32 << z) - 1),
    };
    simplified(match px {
        PxGeom::Polygons(_) => all_points,
        _ => px.num_points(),
    });
    if opts.clip != ClipMode::Clip {
        // Emit the unclipped shape to every tile that clipping would produce a fragment for.
        let mut tiles: Vec<(u32, u32)> = Vec::new();
        slice_rec(
            px.clone(),
            x0,
            x1,
            y0,
            y1,
            opts.buffer,
            &mut |x, y, _| tiles.push((x, y)),
            &mut None,
        );
        tiles.sort_unstable();
        tiles.dedup();
        if opts.clip == ClipMode::SingleTile && tiles.len() > 1 {
            let e = EXTENT as f64;
            let first = px.first_point().map(|p| {
                (
                    ((p[0] / e).floor().max(0.0) as u32).clamp(x0, x1),
                    ((p[1] / e).floor().max(0.0) as u32).clamp(y0, y1),
                )
            });
            let pick = first.filter(|t| tiles.contains(t)).unwrap_or(tiles[0]);
            tiles = vec![pick];
        }
        for (x, y) in tiles {
            if let Some(g) = to_tile(&px, x, y) {
                emit(x, y, g);
            }
        }
        return small;
    }
    // Features near the ±180° lines (left/right world edges) are also copied into the buffer of the
    // tiles at the opposite edge (same as Planetiler), so no seams show at the antimeridian.
    let last = (1u32 << z) - 1;
    let b = px.bbox();
    let to_right = x1 == last && b[0] < opts.buffer;
    let to_left = x0 == 0 && b[2] > scale - opts.buffer;
    if !px.is_empty() && (to_right || to_left) {
        // Edge column tiles are emitted after merging fragments, so they are not reported as fills.
        // Inner columns stay fill ranges (world-covering polygons and large oceans across the edge
        // do not become per-tile records).
        let edge: RefCell<BTreeMap<(u32, u32), TileGeometry>> = RefCell::new(BTreeMap::new());
        let keep = |x: u32, y: u32, g: TileGeometry| match edge.borrow_mut().entry((x, y)) {
            Entry::Vacant(v) => {
                v.insert(g);
            }
            Entry::Occupied(mut o) => {
                let a = std::mem::replace(o.get_mut(), TileGeometry::Point(Vec::new()));
                *o.get_mut() = combine(a, g);
            }
        };
        if to_right {
            slice_rec(
                px.shifted(scale),
                last,
                last,
                y0,
                y1,
                opts.buffer,
                &mut |x, y, g| keep(x, y, g),
                &mut None,
            );
        }
        if to_left {
            slice_rec(
                px.shifted(-scale),
                0,
                0,
                y0,
                y1,
                opts.buffer,
                &mut |x, y, g| keep(x, y, g),
                &mut None,
            );
        }
        let mut inner_fill = fill.map(|fill| {
            move |fx0: u32, fx1: u32, fy0: u32, fy1: u32| {
                // Edge columns merge the square with fragments; the remaining inner columns become
                // a fill range.
                let (mut i0, mut i1) = (fx0 as i64, fx1 as i64);
                for (col, at_edge) in [(0, fx0 == 0), (last, fx1 == last)] {
                    if at_edge {
                        for y in fy0..=fy1 {
                            keep(col, y, fill_square(opts.buffer));
                        }
                    }
                }
                if fx0 == 0 {
                    i0 = 1;
                }
                if fx1 == last {
                    i1 = last as i64 - 1;
                }
                if i0 <= i1 {
                    fill(i0 as u32, i1 as u32, fy0, fy1);
                }
            }
        });
        slice_rec(
            px,
            x0,
            x1,
            y0,
            y1,
            opts.buffer,
            &mut |x, y, g| {
                if x == 0 || x == last {
                    keep(x, y, g);
                } else {
                    emit(x, y, g);
                }
            },
            &mut inner_fill
                .as_mut()
                .map(|f| f as &mut dyn FnMut(u32, u32, u32, u32)),
        );
        for ((x, y), g) in edge.into_inner() {
            emit(x, y, g);
        }
        return small;
    }
    slice_rec(px, x0, x1, y0, y1, opts.buffer, &mut emit, &mut fill);
    small
}

/// Merges two fragments of the same feature (polygons are unioned, removing the shared edge).
fn combine(a: TileGeometry, b: TileGeometry) -> TileGeometry {
    match (a, b) {
        (TileGeometry::Point(mut a), TileGeometry::Point(b)) => {
            a.extend(b);
            TileGeometry::Point(a)
        }
        (TileGeometry::Line(mut a), TileGeometry::Line(b)) => {
            a.extend(b);
            TileGeometry::Line(a)
        }
        (TileGeometry::Polygon(mut a), TileGeometry::Polygon(b)) => {
            a.extend(b);
            match fix_polygons(&a) {
                Some(u) => TileGeometry::Polygon(u),
                None => TileGeometry::Polygon(a),
            }
        }
        (a, _) => a,
    }
}

/// Geometry of a fully covered tile (the whole tile square including the buffer).
pub fn fill_square(buffer: f64) -> TileGeometry {
    let lo = (-buffer).round() as i32;
    let hi = (EXTENT as f64 + buffer).round() as i32;
    TileGeometry::Polygon(vec![vec![vec![
        [lo, lo],
        [hi, lo],
        [hi, hi],
        [lo, hi],
        [lo, lo],
    ]]])
}

/// Range of tiles (with buffer) touching `[lo, hi]`. With `closed`, includes those exactly on the
/// buffer's outer edge (points; same as Planetiler). Lines and polygons only touching an edge are
/// not emitted there.
fn tile_range(lo: f64, hi: f64, buffer: f64, t0: u32, t1: u32, closed: bool) -> Option<(u32, u32)> {
    let e = EXTENT as f64;
    let a = if closed {
        ((lo - buffer) / e).ceil() - 1.0
    } else {
        ((lo - buffer) / e).floor()
    }
    .max(t0 as f64);
    let b = ((hi + buffer) / e).floor().min(t1 as f64);
    (a <= b).then_some((a as u32, b as u32))
}

/// Whether the polygon is a single rectangle covering the whole tile range (with buffer).
fn fills_window(geom: &PxGeom, x0: u32, x1: u32, y0: u32, y1: u32, buffer: f64) -> bool {
    let PxGeom::Polygons(ps) = geom else {
        return false;
    };
    let [poly] = ps.as_slice() else {
        return false;
    };
    let [ring] = poly.as_slice() else {
        return false;
    };
    let e = EXTENT as f64;
    let w = [
        x0 as f64 * e - buffer,
        y0 as f64 * e - buffer,
        (x1 + 1) as f64 * e + buffer,
        (y1 + 1) as f64 * e + buffer,
    ];
    // All vertices on the window edges and area equal to the window means it is the window.
    let eps = 1e-6;
    let on_edge = |p: &Point| {
        ((p[0] - w[0]).abs() < eps || (p[0] - w[2]).abs() < eps)
            || ((p[1] - w[1]).abs() < eps || (p[1] - w[3]).abs() < eps)
    };
    let area = (w[2] - w[0]) * (w[3] - w[1]);
    ring.iter().all(on_edge) && (ring_area_f(ring).abs() - area).abs() <= area * 1e-9
}

/// Slices by recursively halving the tile range. The parent has already clipped outside the range.
#[allow(clippy::too_many_arguments)]
fn slice_rec(
    geom: PxGeom,
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
    buffer: f64,
    emit: &mut impl FnMut(u32, u32, TileGeometry),
    fill: &mut Option<&mut dyn FnMut(u32, u32, u32, u32)>,
) {
    if geom.is_empty() {
        return;
    }
    let b = geom.bbox();
    let closed = matches!(geom, PxGeom::Points(_));
    let Some((x0, x1)) = tile_range(b[0], b[2], buffer, x0, x1, closed) else {
        return;
    };
    let Some((y0, y1)) = tile_range(b[1], b[3], buffer, y0, y1, closed) else {
        return;
    };
    let e = EXTENT as f64;
    if (x0 != x1 || y0 != y1) && fills_window(&geom, x0, x1, y0, y1, buffer) {
        // A polygon covering the whole range (e.g. ocean): emit the same square to all tiles, no
        // more clipping.
        if let Some(fill) = fill {
            fill(x0, x1, y0, y1);
            return;
        }
        let square = fill_square(buffer);
        for x in x0..=x1 {
            for y in y0..=y1 {
                emit(x, y, square.clone());
            }
        }
        return;
    }
    if x0 == x1 && y0 == y1 {
        // Usually the bbox already fits one tile (with buffer), so no clipping is needed. With a
        // narrowed `--bounds` it may not, so clip only then.
        let w = [
            x0 as f64 * e - buffer,
            y0 as f64 * e - buffer,
            (x0 + 1) as f64 * e + buffer,
            (y0 + 1) as f64 * e + buffer,
        ];
        let geom = if b[0] < w[0] || b[2] > w[2] || b[1] < w[1] || b[3] > w[3] {
            geom.clip(w[0], w[2], 0).clip(w[1], w[3], 1)
        } else {
            geom
        };
        if let Some(g) = to_tile(&geom, x0, y0) {
            emit(x0, y0, g);
        }
        return;
    }
    if x1 - x0 >= y1 - y0 {
        let mid = x0 + (x1 - x0) / 2;
        let left = geom.clip(x0 as f64 * e - buffer, (mid + 1) as f64 * e + buffer, 0);
        let right = geom.clip(
            (mid + 1) as f64 * e - buffer,
            (x1 + 1) as f64 * e + buffer,
            0,
        );
        drop(geom);
        slice_rec(left, x0, mid, y0, y1, buffer, emit, fill);
        slice_rec(right, mid + 1, x1, y0, y1, buffer, emit, fill);
    } else {
        let mid = y0 + (y1 - y0) / 2;
        let top = geom.clip(y0 as f64 * e - buffer, (mid + 1) as f64 * e + buffer, 1);
        let bottom = geom.clip(
            (mid + 1) as f64 * e - buffer,
            (y1 + 1) as f64 * e + buffer,
            1,
        );
        drop(geom);
        slice_rec(top, x0, x1, y0, mid, buffer, emit, fill);
        slice_rec(bottom, x0, x1, mid + 1, y1, buffer, emit, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visvalingam_removes_small_triangles() {
        let pts: Vec<Point> = vec![
            [0.0, 0.0],
            [10.0, 0.5],
            [20.0, 0.0],
            [30.0, 10.0],
            [40.0, 0.0],
        ];
        // Triangle areas: 5 at [10, 0.5] and 100 at [30, 10]; only the one below 3² = 9 is removed.
        assert_eq!(
            simplify_visvalingam(&pts, 3.0, 2),
            vec![[0.0, 0.0], [20.0, 0.0], [30.0, 10.0], [40.0, 0.0]]
        );
        assert_eq!(
            simplify_visvalingam(&pts, 100.0, 2),
            vec![[0.0, 0.0], [40.0, 0.0]]
        );
        // Rings keep at least 4 points.
        let ring: Vec<Point> = vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.0, 11.0],
            [0.0, 10.0],
            [0.0, 0.0],
        ];
        assert_eq!(simplify_visvalingam(&ring, 100.0, 4).len(), 4);
        assert_eq!(simplify_visvalingam(&pts, 0.0, 2), pts);
    }

    fn opts() -> SliceOptions {
        SliceOptions {
            buffer: 64.0,
            tolerance: 0.0,
            visvalingam: false,
            outward: false,
            clip: ClipMode::Clip,
            min_size: 0.0,
            keep_small: None,
            bounds: None,
        }
    }

    #[test]
    fn projection_roundtrip() {
        for (lon, lat) in [(141.35, 43.06), (-180.0, 0.0), (0.0, -60.0), (139.7, 35.68)] {
            let w = lonlat_to_world(lon, lat);
            let (lon2, lat2) = world_to_lonlat(w);
            assert!((lon - lon2).abs() < 1e-9 && (lat - lat2).abs() < 1e-9);
        }
        assert_eq!(lonlat_to_world(0.0, 0.0), [0.5, 0.5]);
    }

    /// Simplification reused across zooms keeps the same points as simplifying per zoom.
    #[test]
    fn cached_simplify_matches_per_zoom_simplify() {
        // Deterministic xorshift PRNG.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        for case in 0..300 {
            let n = 3 + (rnd() * 60.0) as usize;
            let (cx, cy) = (rnd(), rnd());
            let spread = 10f64.powf(-1.0 - rnd() * 5.0);
            let mut pts: Vec<Point> = (0..n)
                .map(|_| {
                    // Include duplicate and collinear points.
                    let q = (rnd() * 8.0).floor() / 8.0;
                    [cx + spread * q, cy + spread * rnd()]
                })
                .collect();
            if case % 3 == 0 {
                pts.push(pts[0]);
            }
            let mut cache = SimplifyCache::new();
            let mut ring_cache = SimplifyCache::new();
            for z in [0u8, 3, 7, 10, 12, 13, 14] {
                let scale = (1u64 << z) as f64 * EXTENT as f64;
                let scaled: Vec<Point> = pts.iter().map(|p| [p[0] * scale, p[1] * scale]).collect();
                for tol in [0.0, 0.5, 1.0, 4.0, 16.0, 100.0] {
                    assert_eq!(
                        cache.simplify(0, &pts, &scaled, scale, tol, 0),
                        simplify(&scaled, tol),
                        "case {case} z {z} tol {tol}"
                    );
                    if scaled.len() > 4 {
                        assert_eq!(
                            ring_cache.simplify(0, &pts, &scaled, scale, tol, 2),
                            simplify_ring(&scaled, tol),
                            "ring case {case} z {z} tol {tol}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn simplify_keeps_corners() {
        let pts = vec![[0.0, 0.0], [1.0, 0.1], [2.0, 0.0], [2.0, 5.0]];
        assert_eq!(
            simplify(&pts, 0.5),
            vec![[0.0, 0.0], [2.0, 0.0], [2.0, 5.0]]
        );
        assert_eq!(simplify(&pts, 0.01).len(), 4);
    }

    #[test]
    fn outward_simplification_only_grows() {
        // Exterior (either winding): inward notches are filled, outward points kept.
        let ring = vec![
            [0.0, 0.0],
            [5.0, 0.5],
            [10.0, 0.0],
            [10.5, 5.0],
            [10.0, 10.0],
            [0.0, 10.0],
            [0.0, 0.0],
        ];
        for r in [ring.clone(), ring.iter().rev().copied().collect::<Vec<_>>()] {
            let s = simplify_ring_outward(&r, 2.0, true);
            assert!(s.contains(&[10.5, 5.0]), "{s:?}");
            assert!(!s.contains(&[5.0, 0.5]), "{s:?}");
            assert!(ring_area_f(&s).abs() >= ring_area_f(&r).abs());
            // Holes shrink instead (outward points removed, inward notches kept).
            let h = simplify_ring_outward(&r, 2.0, false);
            assert!(h.contains(&[5.0, 0.5]), "{h:?}");
            assert!(!h.contains(&[10.5, 5.0]), "{h:?}");
        }
    }

    #[test]
    fn simplify_ring_keeps_small_rings() {
        // A square smaller than the tolerance keeps 2 interior points (same as Planetiler).
        let sq = vec![[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 3.0], [0.0, 0.0]];
        assert_eq!(simplify(&sq, 4.0).len(), 3);
        assert_eq!(
            simplify_ring(&sq, 4.0),
            vec![[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [0.0, 0.0]]
        );
        let mut many: Vec<Point> = (0..16)
            .map(|i| {
                let a = i as f64 / 16.0 * std::f64::consts::TAU;
                [2.0 * a.cos(), 2.0 * a.sin()]
            })
            .collect();
        many.push(many[0]);
        let s = simplify_ring(&many, 4.0);
        assert_eq!(s.len(), 4);
        assert!(ring_area_f(&s).abs() > 0.0);
    }

    #[test]
    fn line_across_tiles() {
        // A line crossing from the top-left to the top-right tile at zoom 1.
        let g = Geometry::Line(vec![vec![[0.1, 0.25], [0.9, 0.25]]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &opts(), |x, y, g| tiles.push((x, y, g)));
        tiles.sort_by_key(|t| (t.0, t.1));
        assert_eq!(tiles.len(), 2);
        assert_eq!(
            tiles[0],
            (
                0,
                0,
                TileGeometry::Line(vec![vec![[819, 2048], [4096 + 64, 2048]]])
            )
        );
        assert_eq!(
            tiles[1],
            (
                1,
                0,
                TileGeometry::Line(vec![vec![[-64, 2048], [3277, 2048]]])
            )
        );
    }

    #[test]
    fn line_leaving_and_reentering() {
        // A line leaving tile 0/0 and coming back is split into 2 lines.
        let g = Geometry::Line(vec![vec![[0.1, 0.1], [0.1, 0.9], [0.2, 0.9], [0.2, 0.1]]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &opts(), |x, y, g| tiles.push((x, y, g)));
        let t00 = tiles.iter().find(|t| t.0 == 0 && t.1 == 0).unwrap();
        match &t00.2 {
            TileGeometry::Line(ls) => assert_eq!(ls.len(), 2),
            _ => panic!(),
        }
        assert_eq!(tiles.len(), 2);
    }

    #[test]
    fn polygon_covering_tiles() {
        // A square fully covering 4 tiles at zoom 2.
        let ring = vec![
            [0.25, 0.25],
            [0.75, 0.25],
            [0.75, 0.75],
            [0.25, 0.75],
            [0.25, 0.25],
        ];
        let g = Geometry::Polygon(vec![vec![ring]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 2, &opts(), |x, y, g| tiles.push((x, y, g)));
        tiles.sort_by_key(|t| (t.0, t.1));
        let coords: Vec<_> = tiles.iter().map(|t| (t.0, t.1)).collect();
        // Surrounding tiles get the buffer part too.
        assert!(coords.contains(&(1, 1)) && coords.contains(&(2, 2)));
        for (x, y, g) in &tiles {
            let TileGeometry::Polygon(ps) = g else {
                panic!()
            };
            assert_eq!(ps.len(), 1);
            if (1..=2).contains(x) && (1..=2).contains(y) {
                let area = ring_area2(&ps[0][0]).abs();
                assert!(area > 4096 * 4096 * 2, "tile {x}/{y} area {area}");
            }
        }
    }

    #[test]
    fn covering_polygon_fills_tiles() {
        // A square slightly larger than the middle 4×4 tiles at zoom 4 (edge tiles partly covered).
        let ring = vec![
            [0.24, 0.24],
            [0.76, 0.24],
            [0.76, 0.76],
            [0.24, 0.76],
            [0.24, 0.24],
        ];
        let g = Geometry::Polygon(vec![vec![ring]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 4, &opts(), |x, y, g| tiles.push((x, y, g)));
        let full = TileGeometry::Polygon(vec![vec![vec![
            [-64, -64],
            [4160, -64],
            [4160, 4160],
            [-64, 4160],
            [-64, -64],
        ]]]);
        let mut n_full = 0;
        for (x, y, g) in &tiles {
            let TileGeometry::Polygon(ps) = g else {
                panic!()
            };
            let inner = (4..=11).contains(x) && (4..=11).contains(y);
            if inner {
                // Inner tiles are fully covered (vertex order does not matter).
                assert_eq!(ring_area2(&ps[0][0]).abs(), 2 * 4224 * 4224, "{x}/{y}");
                n_full += 1;
            }
            if g == &full {
                assert!(inner, "{x}/{y}");
            }
        }
        assert_eq!(n_full, 64);
        let fast = tiles.iter().filter(|t| t.2 == full).count();
        assert!(fast >= 32, "only {fast} tiles took the fast path");
        assert_eq!(tiles.len(), 100);
    }

    /// keep_small: too-small polygons become 1 px squares with probability proportional to area, so
    /// the square count approximates the total area (px²), and polygons kept at one zoom are kept
    /// at higher zooms. Too-short lines likewise become 1 px segments by length.
    #[test]
    fn keep_small_keeps_the_total_area() {
        let z = 10;
        let scale = (1u64 << z) as f64 * EXTENT as f64;
        let px = PX / scale;
        // 4000 polygons of 0.3 px square (0.09 px²) around the center of tile 512/512.
        let mut seed = 12345u64;
        let mut rnd = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let base = 512.0 / 1024.0;
        let shapes: Vec<Geometry> = (0..4000)
            .map(|_| {
                let (x, y) = (
                    base + (64.0 + rnd() * 128.0) * px,
                    base + (64.0 + rnd() * 128.0) * px,
                );
                let d = 0.3 * px;
                Geometry::Polygon(vec![vec![vec![
                    [x, y],
                    [x + d, y],
                    [x + d, y + d],
                    [x, y + d],
                    [x, y],
                ]]])
            })
            .collect();
        let kept = |z: u8, keep: bool| -> Vec<usize> {
            let mut out = Vec::new();
            for (i, g) in shapes.iter().enumerate() {
                let o = SliceOptions {
                    min_size: PX,
                    keep_small: keep.then_some(i as u64),
                    ..opts()
                };
                let mut n = 0;
                slice_to_tiles(g, z, &o, |_, _, t| {
                    if let TileGeometry::Polygon(ps) = t {
                        for p in &ps {
                            assert_eq!(ring_area2(&p[0]).abs(), 2 * 16 * 16);
                        }
                        n += ps.len();
                    }
                });
                if n > 0 {
                    out.push(i);
                }
            }
            out
        };
        assert!(kept(z, false).is_empty());
        let at_z = kept(z, true);
        // Expected 4000 × 0.09 = 360.
        assert!((300..420).contains(&at_z.len()), "{}", at_z.len());
        let below = kept(z - 1, true);
        assert!((70..110).contains(&below.len()), "{}", below.len());
        assert!(below.iter().all(|i| at_z.contains(i)));

        // Lines: 2000 lines of 0.25 px -> about 500 segments of 1 px.
        let lines: Vec<Geometry> = (0..2000)
            .map(|_| {
                let (x, y) = (
                    base + (64.0 + rnd() * 128.0) * px,
                    base + (64.0 + rnd() * 128.0) * px,
                );
                Geometry::Line(vec![vec![[x, y], [x + 0.25 * px, y]]])
            })
            .collect();
        let mut n = 0;
        for (i, g) in lines.iter().enumerate() {
            let o = SliceOptions {
                min_size: PX,
                keep_small: Some(i as u64),
                ..opts()
            };
            slice_to_tiles(g, z, &o, |_, _, t| {
                if let TileGeometry::Line(ls) = t {
                    for l in &ls {
                        let len = ((l[1][0] - l[0][0]) as f64).hypot((l[1][1] - l[0][1]) as f64);
                        assert!((len - 16.0).abs() <= 1.5, "{len}");
                    }
                    n += ls.len();
                }
            });
        }
        assert!((420..580).contains(&n), "{n}");
    }

    #[test]
    fn bounds_limit_the_tiles() {
        assert_eq!(tile_bounds(&[0.0, 0.0, 1.0, 1.0], 2), (0, 3, 0, 3));
        assert_eq!(tile_bounds(&[0.3, 0.3, 0.5, 0.6], 2), (1, 1, 1, 2));
        let ring = vec![[0.1, 0.1], [0.9, 0.1], [0.9, 0.9], [0.1, 0.9], [0.1, 0.1]];
        let g = Geometry::Polygon(vec![vec![ring]]);
        let o = SliceOptions {
            bounds: Some([0.3, 0.3, 0.5, 0.6]),
            ..opts()
        };
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 2, &o, |x, y, _| tiles.push((x, y)));
        tiles.sort();
        assert_eq!(tiles, vec![(1, 1), (1, 2)]);
    }

    #[test]
    fn small_features_are_dropped() {
        let g = Geometry::Line(vec![vec![[0.5, 0.5], [0.500001, 0.5]]]);
        let mut n = 0;
        let o = SliceOptions {
            min_size: 16.0,
            keep_small: None,
            ..opts()
        };
        slice_to_tiles(&g, 4, &o, |_, _, _| n += 1);
        assert_eq!(n, 0);

        // Length is measured after simplification (same as Planetiler): a 100-unit line at z0 with
        // a 10-unit zigzag is longer than 100 before, but exactly 100 after simplifying with
        // tolerance 4.
        let e = EXTENT as f64;
        let p = |x: f64, y: f64| [0.25 + x / e, 0.25 + y / e];
        let zig = Geometry::Line(vec![vec![p(0.0, 0.0), p(50.0, 3.0), p(100.0, 0.0)]]);
        let count = |min_size: f64, tolerance: f64| {
            let o = SliceOptions {
                min_size,
                tolerance,
                ..opts()
            };
            let mut n = 0;
            slice_to_tiles(&zig, 0, &o, |_, _, _| n += 1);
            n
        };
        assert_eq!(count(100.1, 0.0), 1);
        assert_eq!(count(100.1, 4.0), 0);
        assert_eq!(count(99.9, 4.0), 1);
    }

    #[test]
    fn features_at_the_antimeridian_wrap_into_the_other_edge() {
        // A short line starting at the left edge (-180°); also copied into the buffer of the z1
        // right edge tile (x = 1).
        let line = Geometry::Line(vec![vec![[0.0, 0.2], [0.01, 0.2]]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&line, 1, &opts(), |x, y, g| tiles.push((x, y, g)));
        tiles.sort_by_key(|t| (t.0, t.1));
        assert_eq!(tiles.len(), 2);
        assert_eq!((tiles[0].0, tiles[0].1), (0, 0));
        let TileGeometry::Line(ls) = &tiles[1].2 else {
            panic!("{:?}", tiles[1]);
        };
        assert_eq!((tiles[1].0, tiles[1].1), (1, 0));
        // In the right edge tile: outside 4096 (the tile's right edge), within the 64 buffer.
        assert_eq!(ls[0].first().map(|p| p[0]), Some(4096));
        assert_eq!(ls[0].last().map(|p| p[0]), Some(4096 + 64));

        // World-covering polygon: the z0 tile is one square out to the buffer (no seam edge
        // remains).
        let world = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.25],
            [1.0, 0.25],
            [1.0, 0.75],
            [0.0, 0.75],
            [0.0, 0.25],
        ]]]);
        let mut out = Vec::new();
        slice_to_tiles(&world, 0, &opts(), |x, y, g| out.push((x, y, g)));
        assert_eq!(out.len(), 1);
        let TileGeometry::Polygon(ps) = &out[0].2 else {
            panic!("{:?}", out[0]);
        };
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].len(), 1);
        let xs: Vec<i32> = ps[0][0].iter().map(|p| p[0]).collect();
        assert_eq!(xs.iter().min(), Some(&-64));
        assert_eq!(xs.iter().max(), Some(&(4096 + 64)));
        assert_eq!(ps[0][0].len(), 5);

        // Features away from the edges are not copied.
        let mid = Geometry::Line(vec![vec![[0.4, 0.2], [0.6, 0.2]]]);
        let mut n = 0;
        slice_to_tiles(&mid, 1, &opts(), |_, _, _| n += 1);
        assert_eq!(n, 2);
    }

    /// Polygons crossing ±180° still emit inner columns as fill ranges; expanding the ranges gives
    /// the same tiles as slicing without fill.
    #[test]
    fn antimeridian_polygons_still_fill_inner_columns() {
        let world = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.25],
            [1.0, 0.25],
            [1.0, 0.75],
            [0.0, 0.75],
            [0.0, 0.25],
        ]]]);
        let left = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.3],
            [0.4, 0.3],
            [0.4, 0.6],
            [0.0, 0.6],
            [0.0, 0.3],
        ]]]);
        for g in [&world, &left] {
            let mut filled = 0;
            for z in 1..=6 {
                let mut plain = Vec::new();
                slice_to_tiles(g, z, &opts(), |x, y, t| plain.push((x, y, t)));
                let mut out = Vec::new();
                let mut rects = Vec::new();
                slice_to_tiles_fill(
                    g,
                    z,
                    &opts(),
                    |_| {},
                    |x, y, t| out.push((x, y, t)),
                    Some(&mut |x0, x1, y0, y1| rects.push((x0, x1, y0, y1))),
                );
                let last = (1u32 << z) - 1;
                for &(x0, x1, y0, y1) in &rects {
                    // Edge columns are merged with fragments, so they are never in a range.
                    assert!(x0 > 0 && x1 < last, "z{z} {x0}..{x1}");
                    for x in x0..=x1 {
                        for y in y0..=y1 {
                            out.push((x, y, fill_square(opts().buffer)));
                        }
                    }
                }
                filled += rects.len();
                plain.sort_by_key(|t| (t.0, t.1));
                out.sort_by_key(|t| (t.0, t.1));
                assert_eq!(plain.len(), out.len(), "z{z}");
                for (a, b) in plain.iter().zip(&out) {
                    assert_eq!((a.0, a.1), (b.0, b.1), "z{z}");
                    let (TileGeometry::Polygon(pa), TileGeometry::Polygon(pb)) = (&a.2, &b.2)
                    else {
                        panic!("z{z} {a:?} {b:?}");
                    };
                    let area = |ps: &Vec<Vec<Vec<IPoint>>>| -> i128 {
                        ps.iter().flatten().map(|r| ring_area2(r)).sum()
                    };
                    assert_eq!(area(pa).abs(), area(pb).abs(), "z{z} {}/{}", a.0, a.1);
                }
            }
            assert!(filled > 0, "{g:?}: no fill");
        }
    }

    fn closed(pts: &[IPoint]) -> Vec<IPoint> {
        let mut r = pts.to_vec();
        r.push(pts[0]);
        r
    }

    #[test]
    fn valid_polygons_are_left_alone() {
        let sq = closed(&[[0, 0], [10, 0], [10, 10], [0, 10]]);
        let rev: Vec<IPoint> = sq.iter().rev().copied().collect();
        assert_eq!(fix_polygons(&[vec![sq]]), None);
        assert_eq!(fix_polygons(&[vec![rev]]), None);
    }

    #[test]
    fn simple_rings_are_those_i_overlay_keeps() {
        // Random rings on a small grid (many touching, collinear and repeated points): whenever
        // simple_ring skips i_overlay, i_overlay would have kept the ring.
        let mut x = 99u64;
        let mut next = |m: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % m
        };
        let (mut simple, mut kept) = (0, 0);
        for _ in 0..200_000 {
            let n = 3 + next(8) as usize;
            let grid = 3 + next(6) as i32;
            let pts: Vec<IPoint> = (0..n)
                .map(|_| {
                    [
                        next(grid as u64) as i32 * 7 - 9,
                        next(grid as u64) as i32 * 5 + 3,
                    ]
                })
                .collect();
            let ring = closed(&pts);
            if ring_area2(&ring) == 0 {
                continue;
            }
            let slow = OVERLAY.with_borrow_mut(|ov| {
                ov.simplify_contour(&to_contour(&ring, true), FillRule::Positive)
            });
            kept += slow.is_none() as usize;
            if simple_ring(&ring) {
                simple += 1;
                assert_eq!(slow, None, "{ring:?}");
            }
        }
        // Nearly all rings i_overlay keeps take the fast path.
        assert!(simple * 100 >= kept * 95, "{simple} of {kept}");
    }

    #[test]
    fn twisted_part_is_dropped() {
        // Figure-eight from a large triangle with a small twisted tip: the inverted small triangle
        // is dropped.
        let bow = closed(&[[0, 0], [12, 12], [12, 8], [0, 20]]);
        let fixed = fix_polygons(&[vec![bow]]).unwrap();
        assert_eq!(fixed.len(), 1);
        // The triangle (0,0)-(10,10)-(0,20) (intersection at (10, 10)).
        assert_eq!(ring_area2(&fixed[0][0]).abs(), 2 * 100);
    }

    #[test]
    fn hole_outside_outer_is_not_filled() {
        let outer = closed(&[[0, 0], [10, 0], [10, 10], [0, 10]]);
        let hole = closed(&[[8, 4], [14, 4], [14, 6], [8, 6]]);
        let fixed = fix_polygons(&[vec![outer, hole]]).unwrap();
        let area: i128 = fixed.iter().map(|p| ring_area2(&p[0]).abs()).sum();
        assert_eq!(area, 2 * (100 - 4));
    }

    #[test]
    fn overlapping_outers_are_merged_and_holes_kept() {
        let a = closed(&[[0, 0], [10, 0], [10, 10], [0, 10]]);
        let b = closed(&[[5, 0], [15, 0], [15, 10], [5, 10]]);
        // A hole stays a hole even with the same winding as the exterior.
        let hole = closed(&[[1, 1], [3, 1], [3, 3], [1, 3]]);
        let fixed = fix_polygons(&[vec![a, hole], vec![b]]).unwrap();
        assert_eq!(fixed.len(), 1);
        assert_eq!(fixed[0].len(), 2);
        assert_eq!(ring_area2(&fixed[0][0]).abs(), 2 * 150);
        assert_eq!(ring_area2(&fixed[0][1]).abs(), 2 * 4);
    }

    #[test]
    fn bounds_clip_to_one_tile() {
        // Bounds emitting only the top-left z1 tile, with a line extending into the top-right tile.
        let g = Geometry::Line(vec![vec![[0.1, 0.25], [0.9, 0.25]]]);
        let o = SliceOptions {
            bounds: Some([0.0, 0.0, 0.4, 0.4]),
            ..opts()
        };
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &o, |x, y, g| tiles.push((x, y, g)));
        assert_eq!(tiles.len(), 1);
        let TileGeometry::Line(ls) = &tiles[0].2 else {
            panic!()
        };
        let max_x = ls.iter().flatten().map(|p| p[0]).max().unwrap();
        assert_eq!(max_x, EXTENT as i32 + 64);
    }

    #[test]
    fn point_on_buffer_edge_is_included() {
        // At z1, a point 64 px (exactly the buffer) left of tile (1, 0)'s left edge is in tile (1,
        // 0) too.
        let e = EXTENT as f64;
        let g = Geometry::Point(vec![[(e - 64.0) / (2.0 * e), 0.25]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &opts(), |x, y, _| tiles.push((x, y)));
        tiles.sort();
        assert_eq!(tiles, vec![(0, 0), (1, 0)]);
        // Same for the right edge.
        let g = Geometry::Point(vec![[(e + 64.0) / (2.0 * e), 0.25]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &opts(), |x, y, _| tiles.push((x, y)));
        tiles.sort();
        assert_eq!(tiles, vec![(0, 0), (1, 0)]);
    }

    #[test]
    fn point_in_buffer_goes_to_neighbors() {
        let g = Geometry::Point(vec![[0.5 + 1e-6, 0.25]]);
        let mut tiles = Vec::new();
        slice_to_tiles(&g, 1, &opts(), |x, y, _| tiles.push((x, y)));
        tiles.sort();
        assert_eq!(tiles, vec![(0, 0), (1, 0)]);
    }

    #[test]
    fn num_points_include_rings_too_small_to_keep() {
        // Squares in z0 world coordinates: a large polygon (with a hole) and a small one that is
        // dropped.
        let sq =
            |x: f64, y: f64, s: f64| vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]];
        let g = Geometry::Polygon(vec![
            vec![sq(0.1, 0.1, 0.5), sq(0.2, 0.2, 0.0001)],
            vec![sq(0.8, 0.8, 0.0001)],
        ]);
        let o = SliceOptions {
            min_size: 4.0 * PX,
            keep_small: None,
            ..opts()
        };
        let mut n = None;
        let mut rings = 0;
        slice_to_tiles_with(
            &g,
            0,
            &o,
            |c| n = Some(c),
            |_, _, t| {
                if let TileGeometry::Polygon(p) = t {
                    rings += p.iter().map(Vec::len).sum::<usize>();
                }
            },
        );
        // Only the large exterior is emitted, but all 3 rings (5 points each) are counted (same as
        // Planetiler).
        assert_eq!(rings, 1);
        assert_eq!(n, Some(15));
    }
}
