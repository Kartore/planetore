//! Geometry measurements and representative points (world coordinates).
//!
//! Areas and lengths are measured in world coordinates (`[0, 1]`). To convert to pixels at zoom z,
//! multiply lengths by `256 * 2^z` and areas by its square.

use std::borrow::Cow;

use crate::geom::{Geometry, Point, clip_to_box};

/// Signed ring area (clockwise is positive with y pointing down).
fn ring_area(ring: &[Point]) -> f64 {
    let mut a = 0.0;
    for w in ring.windows(2) {
        a += w[0][0] * w[1][1] - w[1][0] * w[0][1];
    }
    a / 2.0
}

/// Polygon area (holes subtracted). 0 for points and lines.
pub fn area(g: &Geometry) -> f64 {
    match g {
        Geometry::Polygon(ps) => ps.iter().map(|p| polygon_area(p)).sum(),
        _ => 0.0,
    }
}

fn polygon_area(rings: &[Vec<Point>]) -> f64 {
    let mut it = rings.iter();
    let Some(outer) = it.next() else {
        return 0.0;
    };
    let mut a = ring_area(outer).abs();
    for h in it {
        a -= ring_area(h).abs();
    }
    a.max(0.0)
}

fn line_length(l: &[Point]) -> f64 {
    l.windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}

/// Line length; outer ring perimeter for polygons, 0 for points.
pub fn length(g: &Geometry) -> f64 {
    match g {
        Geometry::Point(_) => 0.0,
        Geometry::Line(ls) => ls.iter().map(|l| line_length(l)).sum(),
        Geometry::Polygon(ps) => ps
            .iter()
            .filter_map(|p| p.first())
            .map(|r| line_length(r))
            .sum(),
    }
}

/// Centroid, weighted by area for polygons and by length for lines.
pub fn centroid(g: &Geometry) -> Option<Point> {
    match g {
        Geometry::Point(ps) => {
            if ps.is_empty() {
                return None;
            }
            let n = ps.len() as f64;
            let (x, y) = ps.iter().fold((0.0, 0.0), |(x, y), p| (x + p[0], y + p[1]));
            Some([x / n, y / n])
        }
        Geometry::Line(ls) => {
            let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
            for l in ls {
                for w in l.windows(2) {
                    let d = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                    sx += (w[0][0] + w[1][0]) / 2.0 * d;
                    sy += (w[0][1] + w[1][1]) / 2.0 * d;
                    sw += d;
                }
            }
            if sw > 0.0 {
                Some([sx / sw, sy / sw])
            } else {
                ls.iter().flatten().next().copied()
            }
        }
        Geometry::Polygon(ps) => {
            let (mut sx, mut sy, mut sa) = (0.0, 0.0, 0.0);
            // Regardless of ring orientation, weight the outer ring + and holes -.
            for p in ps {
                for (i, r) in p.iter().enumerate() {
                    let a = ring_area(r);
                    let (mut cx, mut cy) = (0.0, 0.0);
                    let o = r.first().copied().unwrap_or([0.0, 0.0]);
                    for w in r.windows(2) {
                        // Shift the origin to avoid cancellation.
                        let (x0, y0) = (w[0][0] - o[0], w[0][1] - o[1]);
                        let (x1, y1) = (w[1][0] - o[0], w[1][1] - o[1]);
                        let c = x0 * y1 - x1 * y0;
                        cx += (x0 + x1) * c;
                        cy += (y0 + y1) * c;
                    }
                    if a != 0.0 {
                        let cx = cx / (6.0 * a) + o[0];
                        let cy = cy / (6.0 * a) + o[1];
                        let w = if i == 0 { a.abs() } else { -a.abs() };
                        sx += cx * w;
                        sy += cy * w;
                        sa += w;
                    }
                }
            }
            if sa.abs() > 0.0 {
                Some([sx / sa, sy / sa])
            } else {
                ps.iter().flatten().flatten().next().copied()
            }
        }
    }
}

/// Representative point inside a polygon (for labels).
///
/// Same idea as JTS InteriorPointArea: per polygon, draw a horizontal line at the middle of the
/// bbox and take the midpoint of the longest interior section. For lines, the vertex nearest the
/// centroid; for points, the point nearest the centroid.
pub fn point_on_surface(g: &Geometry) -> Option<Point> {
    match g {
        Geometry::Point(ps) => {
            let c = centroid(g)?;
            nearest(ps.iter(), c)
        }
        Geometry::Line(ls) => {
            let c = centroid(g)?;
            // Prefer vertices other than the endpoints.
            let inner = ls
                .iter()
                .flat_map(|l| l.iter().skip(1).take(l.len().saturating_sub(2)));
            nearest(inner, c).or_else(|| nearest(ls.iter().flatten(), c))
        }
        Geometry::Polygon(ps) => {
            let mut best: Option<(f64, Point)> = None;
            for p in ps {
                if let Some((w, pt)) = widest_interior(p)
                    && best.is_none_or(|(bw, _)| w > bw)
                {
                    best = Some((w, pt));
                }
            }
            best.map(|(_, p)| p).or_else(|| centroid(g))
        }
    }
}

/// Point inside a polygon farthest from its edges (Mapbox's polylabel algorithm), to put labels in
/// the middle of elongated or intricate polygons.
///
/// The bbox is covered with square cells; cells are split into 4 in order of "distance from the
/// cell center to the edge + cell radius" (the best possible distance within the cell). Cells that
/// cannot beat the current best by at least `precision` are not split. Multipolygons are solved per
/// polygon, taking the farthest. Non-polygons fall back to [`point_on_surface`].
pub fn innermost_point(g: &Geometry, precision: f64) -> Option<Point> {
    let Geometry::Polygon(ps) = g else {
        return point_on_surface(g);
    };
    // Half the bbox's shorter side bounds the inscribed circle radius. Check large polygons first
    // and skip hopeless ones.
    let mut order: Vec<(f64, &Vec<Vec<Point>>)> = ps
        .iter()
        .filter_map(|p| {
            let (lo, hi) = bbox(p.first()?)?;
            Some(((hi[0] - lo[0]).min(hi[1] - lo[1]) / 2.0, p))
        })
        .collect();
    order.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut best: Option<(f64, Point)> = None;
    for (bound, p) in order {
        if best.is_some_and(|(d, _)| bound <= d) {
            break;
        }
        if let Some((d, pt)) = polylabel(p, precision)
            && best.is_none_or(|(bd, _)| d > bd)
        {
            best = Some((d, pt));
        }
    }
    best.map(|(_, p)| p).or_else(|| point_on_surface(g))
}

fn bbox(ring: &[Point]) -> Option<(Point, Point)> {
    let mut it = ring.iter();
    let f = *it.next()?;
    Some(it.fold((f, f), |(lo, hi), p| {
        (
            [lo[0].min(p[0]), lo[1].min(p[1])],
            [hi[0].max(p[0]), hi[1].max(p[1])],
        )
    }))
}

/// Distance from a point to the polygon edge (negative outside).
fn signed_distance(p: Point, rings: &[Vec<Point>]) -> f64 {
    let mut inside = false;
    let mut min = f64::INFINITY;
    for r in rings {
        for w in r.windows(2) {
            let (a, b) = (w[0], w[1]);
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
            {
                inside = !inside;
            }
            min = min.min(segment_distance2(p, a, b));
        }
    }
    let d = min.sqrt();
    if inside { d } else { -d }
}

fn segment_distance2(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut x, mut y) = (a[0], a[1]);
    if dx != 0.0 || dy != 0.0 {
        let t = ((p[0] - x) * dx + (p[1] - y) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            (x, y) = (b[0], b[1]);
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }
    (p[0] - x).powi(2) + (p[1] - y).powi(2)
}

/// polylabel of one polygon (distance to the edge, and the point).
fn polylabel(rings: &[Vec<Point>], precision: f64) -> Option<(f64, Point)> {
    use std::cmp::Ordering;
    use std::collections::BinaryHeap;
    /// (center, half size, distance to edge, best possible distance)
    struct Cell(Point, f64, f64, f64);
    impl PartialEq for Cell {
        fn eq(&self, o: &Self) -> bool {
            self.3 == o.3
        }
    }
    impl Eq for Cell {}
    impl PartialOrd for Cell {
        fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
            Some(self.cmp(o))
        }
    }
    impl Ord for Cell {
        fn cmp(&self, o: &Self) -> Ordering {
            self.3.total_cmp(&o.3)
        }
    }
    let cell = |c: Point, h: f64| {
        let d = signed_distance(c, rings);
        Cell(c, h, d, d + h * std::f64::consts::SQRT_2)
    };
    /// Cap on cells examined, so polygons with many vertices do not take too long.
    const MAX_CELLS: usize = 20_000;

    let (lo, hi) = bbox(rings.first()?)?;
    let size = (hi[0] - lo[0]).min(hi[1] - lo[1]);
    if size <= 0.0 {
        return Some((0.0, lo));
    }
    let precision = precision.max(size * 1e-9);
    let h = size / 2.0;
    let mut heap = BinaryHeap::new();
    let mut x = lo[0];
    while x < hi[0] {
        let mut y = lo[1];
        while y < hi[1] {
            heap.push(cell([x + h, y + h], h));
            y += size;
        }
        x += size;
    }
    // Start from the centroid and the bbox center.
    let mut best = cell([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0], 0.0);
    if let Some(c) = centroid(&Geometry::Polygon(vec![rings.to_vec()])) {
        let c = cell(c, 0.0);
        if c.2 > best.2 {
            best = c;
        }
    }
    let mut n = heap.len();
    while let Some(c) = heap.pop() {
        if c.2 > best.2 {
            best = Cell(c.0, 0.0, c.2, c.2);
        }
        if c.3 - best.2 <= precision || n >= MAX_CELLS {
            continue;
        }
        let h = c.1 / 2.0;
        for (dx, dy) in [(-h, -h), (h, -h), (-h, h), (h, h)] {
            heap.push(cell([c.0[0] + dx, c.0[1] + dy], h));
        }
        n += 4;
    }
    Some((best.2, best.0))
}

fn nearest<'a>(pts: impl Iterator<Item = &'a Point>, c: Point) -> Option<Point> {
    pts.min_by(|a, b| {
        let da = (a[0] - c[0]).powi(2) + (a[1] - c[1]).powi(2);
        let db = (b[0] - c[0]).powi(2) + (b[1] - c[1]).powi(2);
        da.total_cmp(&db)
    })
    .copied()
}

/// Longest interior section of a horizontal line through one polygon (length and midpoint).
fn widest_interior(rings: &[Vec<Point>]) -> Option<(f64, Point)> {
    let outer = rings.first()?;
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for p in outer {
        lo = lo.min(p[1]);
        hi = hi.max(p[1]);
    }
    if lo >= hi {
        return None;
    }
    let mid = (lo + hi) / 2.0;
    // A line at a vertex's height miscounts crossings, so pick the vertex-free height nearest the middle.
    let mut below = lo;
    let mut above = hi;
    for r in rings {
        for p in r {
            if p[1] <= mid && p[1] > below {
                below = p[1];
            }
            if p[1] > mid && p[1] < above {
                above = p[1];
            }
        }
    }
    let y = (below + above) / 2.0;
    let mut xs = Vec::new();
    for r in rings {
        for w in r.windows(2) {
            let (a, b) = (w[0], w[1]);
            if (a[1] <= y) != (b[1] <= y) {
                xs.push(a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
            }
        }
    }
    xs.sort_by(f64::total_cmp);
    xs.as_chunks::<2>()
        .0
        .iter()
        .map(|c| (c[1] - c[0], [(c[0] + c[1]) / 2.0, y]))
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

/// Area of the intersection of two polygons.
///
/// Only the parts inside both bounding boxes can overlap, so a polygon reaching beyond the other's
/// box is clipped to the common box first. Matching a small OSM lake against a large Natural Earth
/// lake (Smallwood Reservoir has 24k vertices) then overlays a few vertices instead of all of them.
pub fn intersection_area(a: &Geometry, b: &Geometry) -> f64 {
    use i_overlay::core::fill_rule::FillRule;
    use i_overlay::core::overlay_rule::OverlayRule;
    use i_overlay::float::single::SingleFloatOverlay;
    let (Geometry::Polygon(_), Geometry::Polygon(_)) = (a, b) else {
        return 0.0;
    };
    let (Some(ba), Some(bb)) = (a.bbox(), b.bbox()) else {
        return 0.0;
    };
    let common = [
        ba[0].max(bb[0]),
        ba[1].max(bb[1]),
        ba[2].min(bb[2]),
        ba[3].min(bb[3]),
    ];
    if common[0] >= common[2] || common[1] >= common[3] {
        return 0.0;
    }
    fn clip<'a>(g: &'a Geometry, b: &[f64; 4], to: [f64; 4]) -> Option<Cow<'a, Geometry>> {
        if b[0] >= to[0] && b[1] >= to[1] && b[2] <= to[2] && b[3] <= to[3] {
            Some(Cow::Borrowed(g))
        } else {
            clip_to_box(g, to).map(Cow::Owned)
        }
    }
    let (Some(a), Some(b)) = (clip(a, &ba, common), clip(b, &bb, common)) else {
        return 0.0;
    };
    let (Geometry::Polygon(pa), Geometry::Polygon(pb)) = (a.as_ref(), b.as_ref()) else {
        return 0.0;
    };
    let shapes = pa.overlay_as::<i64>(pb, OverlayRule::Intersect, FillRule::EvenOdd);
    // Result rings are not closed (the first point is not repeated).
    let closed = |r: &Vec<Point>| {
        let mut r = r.clone();
        if let Some(&p) = r.first() {
            r.push(p);
        }
        r
    };
    shapes
        .iter()
        .map(|s| polygon_area(&s.iter().map(closed).collect::<Vec<_>>()))
        .sum()
}

/// Whether a single hole-free polygon is convex (same as Planetiler's `GeoUtils.isConvex`).
///
/// Looks at the sign of the cross product of consecutive point triples; the polygon counts as
/// convex if the largest turn in the wrong direction is under 0.1% of the largest turn in the right
/// direction (tolerating rounding errors and dents small relative to the whole shape). From the
/// 10th point on, it compares each time the maximum is updated, to bail out early.
pub fn is_convex(g: &Geometry) -> bool {
    const THRESHOLD: f64 = 0.001;
    const MIN_POINTS_TO_CHECK: usize = 10;
    let Geometry::Polygon(ps) = g else {
        return false;
    };
    let [p] = ps.as_slice() else {
        return false;
    };
    let [ring] = p.as_slice() else {
        return false;
    };
    let size = ring.len();
    if size <= 3 {
        return false;
    }
    let c0 = ring[0];
    // First point that differs from the first point.
    let mut i = 1;
    let mut c1 = [f64::NAN, f64::NAN];
    while i < size {
        c1 = ring[i];
        if c1 != c0 {
            break;
        }
        i += 1;
    }
    let (mut dx1, mut dy1) = (c1[0] - c0[0], c1[1] - c0[1]);
    let (mut neg, mut pos) = (1e-20f64, 1e-20f64);
    let ratio = |neg: f64, pos: f64| if neg < pos { neg / pos } else { pos / neg };
    // The first iteration has c2 == c1 and a zero cross product (as in Planetiler). The last two
    // iterations wrap around to the 1st and 2nd points.
    while i <= size + 1 {
        // The last point of a closed ring equals the first, so wrap to the 1st point.
        let c2 = ring[if i < size { i } else { i + 1 - size }];
        let (dx2, dy2) = (c2[0] - c1[0], c2[1] - c1[1]);
        let z = dx1 * dy2 - dy1 * dx2;
        let mut changed = false;
        if z < 0.0 && z.abs() > neg {
            neg = z.abs();
            changed = true;
        } else if z > 0.0 && z.abs() > pos {
            pos = z.abs();
            changed = true;
        }
        if (i == MIN_POINTS_TO_CHECK || (i > MIN_POINTS_TO_CHECK && changed))
            && ratio(neg, pos) > THRESHOLD
        {
            return false;
        }
        c1 = c2;
        (dx1, dy1) = (dx2, dy2);
        i += 1;
    }
    ratio(neg, pos) < THRESHOLD
}

/// Centroid for convex polygons, otherwise an interior representative point (as Planetiler's
/// centroidIfConvex).
pub fn centroid_if_convex(g: &Geometry) -> Option<Point> {
    if is_convex(g) {
        centroid(g)
    } else {
        point_on_surface(g)
    }
}

/// Whether a ray from `p` to the right crosses the edge from `a` to `b` (one step of the even-odd
/// rule). Only edges with one end above `p` and the other at or below it can cross.
#[inline]
fn ray_crosses(a: Point, b: Point, p: Point) -> bool {
    (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
}

/// Whether a point is inside a ring (even-odd rule).
pub fn ring_contains(ring: &[Point], p: Point) -> bool {
    let mut inside = false;
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        if ray_crosses(ring[i], ring[j], p) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Rings prepared for many point tests ([`line_sides`] tests country polygons of millions of
/// vertices and thousands of islands for every border way). A point is inside if it is inside any
/// ring by the even-odd rule, exactly as [`ring_contains`] says for each ring: rings are filed by the
/// horizontal bands their y range touches and their edges likewise, so a test looks only at the
/// rings and edges of the band holding the point, with the same per-edge test.
#[derive(Debug, Clone, Default)]
pub struct IndexedRings {
    rings: Vec<IndexedRing>,
    /// Rings that can hold a point, by band
    by_band: YBands,
}

#[derive(Debug, Clone)]
struct IndexedRing {
    points: Vec<Point>,
    /// Lowest and highest y of the vertices
    y0: f64,
    y1: f64,
    /// Edge `i` joins `points[i]` and the point before it (the last point for `i == 0`), the pairs
    /// [`ring_contains`] tests. Edges of equal y, which never cross a ray, are left out.
    edges: YBands,
}

/// Items (rings, edges) filed by the horizontal bands their y ranges touch. Band numbers never
/// decrease with y, so an item filed in the bands from its lowest to its highest y is in the band of
/// every y in between.
#[derive(Debug, Clone, Default)]
struct YBands {
    y0: f64,
    band_height: f64,
    /// Items of band `b`: `items[starts[b]..starts[b + 1]]` (no bands if empty)
    starts: Vec<u32>,
    items: Vec<u32>,
}

impl YBands {
    const MAX_BANDS: usize = 1 << 16;

    /// `ranges()` gives each item with its lowest and highest y, all within `y0..=y1` (`y0 < y1`);
    /// `count` items, about `per_band` to a band.
    fn new<I: Iterator<Item = (u32, f64, f64)>>(
        y0: f64,
        y1: f64,
        count: usize,
        per_band: usize,
        ranges: impl Fn() -> I,
    ) -> Self {
        let mut s = Self {
            y0,
            band_height: 1.0,
            starts: Vec::new(),
            items: Vec::new(),
        };
        if count == 0 {
            return s;
        }
        // Fewer bands while items spanning many of them would be filed too many times
        let mut bands = (count / per_band).clamp(1, Self::MAX_BANDS);
        loop {
            s.band_height = (y1 - y0) / bands as f64;
            s.starts = vec![0; bands + 1];
            if bands == 1 {
                break;
            }
            if s.band_height > 0.0 {
                let filed: usize = ranges()
                    .map(|(_, lo, hi)| s.band(hi) - s.band(lo) + 1)
                    .sum();
                if filed <= 4 * count {
                    break;
                }
            }
            bands /= 2;
        }
        for (_, lo, hi) in ranges() {
            for b in s.band(lo)..=s.band(hi) {
                s.starts[b + 1] += 1;
            }
        }
        for b in 0..bands {
            s.starts[b + 1] += s.starts[b];
        }
        let mut next: Vec<u32> = s.starts[..bands].to_vec();
        s.items = vec![0; s.starts[bands] as usize];
        for (i, lo, hi) in ranges() {
            for b in s.band(lo)..=s.band(hi) {
                s.items[next[b] as usize] = i;
                next[b] += 1;
            }
        }
        s
    }

    /// Band of a y, clamped to the bands
    fn band(&self, y: f64) -> usize {
        let last = self.starts.len() - 2;
        let b = ((y - self.y0) / self.band_height).floor();
        if b <= 0.0 {
            0
        } else if b >= last as f64 {
            last
        } else {
            b as usize
        }
    }

    /// Items whose y range may hold `y`
    fn at(&self, y: f64) -> &[u32] {
        if self.starts.is_empty() {
            return &[];
        }
        let b = self.band(y);
        &self.items[self.starts[b] as usize..self.starts[b + 1] as usize]
    }
}

impl IndexedRings {
    pub fn new(rings: Vec<Vec<Point>>) -> Self {
        let rings: Vec<IndexedRing> = rings.into_iter().map(IndexedRing::new).collect();
        // Rings that can hold a point (3 or more points, not flat)
        let live = || {
            rings
                .iter()
                .enumerate()
                .filter(|(_, r)| r.points.len() >= 3 && r.y0 < r.y1)
                .map(|(i, r)| (i as u32, r.y0, r.y1))
        };
        let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
        for (_, lo, hi) in live() {
            y0 = y0.min(lo);
            y1 = y1.max(hi);
        }
        let by_band = YBands::new(y0, y1, live().count(), 2, live);
        Self { rings, by_band }
    }

    /// Number of rings
    pub fn len(&self) -> usize {
        self.rings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rings.is_empty()
    }

    /// Whether `p` is inside any ring (even-odd rule; the same as [`ring_contains`] on each ring)
    pub fn contains(&self, p: Point) -> bool {
        self.by_band
            .at(p[1])
            .iter()
            .any(|&i| self.rings[i as usize].contains(p))
    }
}

impl IndexedRing {
    fn new(points: Vec<Point>) -> Self {
        let n = points.len();
        let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
        for p in &points {
            y0 = y0.min(p[1]);
            y1 = y1.max(p[1]);
        }
        let edges = if n < 3 || y1 <= y0 {
            YBands::default()
        } else {
            // Edge i with its lowest and highest y, if it can cross a ray
            let edges = || {
                (0..n).filter_map(|i| {
                    let (a, b) = (points[i], points[if i == 0 { n - 1 } else { i - 1 }]);
                    (a[1] != b[1]).then(|| (i as u32, a[1].min(b[1]), a[1].max(b[1])))
                })
            };
            YBands::new(y0, y1, n, 8, edges)
        };
        Self {
            points,
            y0,
            y1,
            edges,
        }
    }

    fn contains(&self, p: Point) -> bool {
        // An edge can cross the ray only if one end is above p and the other at or below it
        if !(p[1] >= self.y0 && p[1] < self.y1) {
            return false;
        }
        let n = self.points.len();
        let mut inside = false;
        for &i in self.edges.at(p[1]) {
            let i = i as usize;
            let j = if i == 0 { n - 1 } else { i - 1 };
            if ray_crosses(self.points[i], self.points[j], p) {
                inside = !inside;
            }
        }
        inside
    }
}

/// Whether a point is inside a polygon (first ring outer, the rest holes).
pub fn polygon_contains(rings: &[Vec<Point>], p: Point) -> bool {
    match rings.split_first() {
        Some((outer, holes)) => {
            ring_contains(outer, p) && !holes.iter().any(|h| ring_contains(h, p))
        }
        None => false,
    }
}

/// Joins lines at their endpoints into closed rings (instead of JTS Polygonizer); unclosed ones are
/// discarded. Used to build country polygons from boundary relation member ways.
pub fn assemble_rings(lines: Vec<Vec<Point>>) -> Vec<Vec<Point>> {
    use std::collections::HashMap;
    let key = |p: &Point| (p[0].to_bits(), p[1].to_bits());
    let mut rings = Vec::new();
    let mut lines: Vec<Option<Vec<Point>>> = lines
        .into_iter()
        .filter(|l| l.len() >= 2)
        .map(Some)
        .collect();
    // Endpoint -> lines.
    let mut ends: HashMap<(u64, u64), Vec<usize>> = HashMap::new();
    for (i, l) in lines.iter().enumerate() {
        let l = l.as_ref().unwrap();
        ends.entry(key(&l[0])).or_default().push(i);
        ends.entry(key(&l[l.len() - 1])).or_default().push(i);
    }
    for start in 0..lines.len() {
        let Some(mut ring) = lines[start].take() else {
            continue;
        };
        let first = key(&ring[0]);
        loop {
            let last = key(&ring[ring.len() - 1]);
            if last == first && ring.len() >= 4 {
                rings.push(ring);
                break;
            }
            let next = ends
                .get(&last)
                .and_then(|v| v.iter().copied().find(|&j| lines[j].is_some()));
            let Some(j) = next else {
                break;
            };
            let mut l = lines[j].take().unwrap();
            if key(&l[0]) != last {
                l.reverse();
            }
            ring.extend_from_slice(&l[1..]);
        }
    }
    rings
}

/// Point offset by `offset` perpendicular to the segment at the midpoint of the segment at position
/// `ratio` along the line (Planetiler's `GeoUtils.pointAlongOffset`, JTS
/// `LineSegment.pointAlongOffset(0.5, offset)`).
pub fn point_along_offset(line: &[Point], ratio: f64, offset: f64) -> Point {
    let n = line.len();
    let i = ((n as f64 * ratio) as i64).clamp(0, n as i64 - 2) as usize;
    let (a, b) = (line[i], line[i + 1]);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let mid = [a[0] + 0.5 * dx, a[1] + 0.5 * dy];
    let len = (dx * dx + dy * dy).sqrt();
    if offset == 0.0 || len == 0.0 {
        return mid;
    }
    let (ux, uy) = (offset * dx / len, offset * dy / len);
    [mid[0] - uy, mid[1] + ux]
}

/// Polygons to the left and right of a line (country sides in Planetiler's Boundary). At 10 places
/// along the line, points offset by `offset` to the right and left are tested against candidate
/// polygons (inside if inside any ring); the most frequent hit wins (ties: smaller key). The one
/// chosen for the right is excluded from the left candidates. Returns `(left, right)`.
pub fn line_sides<K: Copy + Ord + std::hash::Hash>(
    regions: &[(K, &IndexedRings)],
    line: &[Point],
    offset: f64,
) -> (Option<K>, Option<K>) {
    use std::collections::HashMap;
    if regions.is_empty() || line.len() < 2 {
        return (None, None);
    }
    let mut rights = Vec::new();
    let mut lefts = Vec::new();
    let steps = 10;
    for i in 0..steps {
        let ratio = (i + 1) as f64 / (steps + 2) as f64;
        let right = point_along_offset(line, ratio, offset);
        let left = point_along_offset(line, ratio, -offset);
        for &(k, rings) in regions {
            if rings.contains(right) {
                rights.push(k);
            } else if rings.contains(left) {
                lefts.push(k);
            }
        }
    }
    let mode = |list: &[K]| -> Option<K> {
        let mut counts: HashMap<K, usize> = HashMap::new();
        for &v in list {
            *counts.entry(v).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
            .map(|(k, _)| k)
    };
    let right = mode(&rights);
    if let Some(r) = right {
        lefts.retain(|&v| v != r);
    }
    (mode(&lefts), right)
}

/// Distance from a point to the polygon boundary (0 inside).
pub fn polygon_distance(rings: &[Vec<Point>], p: Point) -> f64 {
    if polygon_contains(rings, p) {
        return 0.0;
    }
    let mut best = f64::INFINITY;
    for r in rings {
        for w in r.windows(2) {
            best = best.min(segment_distance(w[0], w[1], p));
        }
    }
    best
}

fn segment_distance(a: Point, b: Point, p: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (a[0] + t * dx, a[1] + t * dy);
    ((p[0] - x).powi(2) + (p[1] - y).powi(2)).sqrt()
}

/// A polygon grown by `distance`; tested by whether any vertex of a feature lies within it.
///
/// Approximates intersecting a line with the buffered polygon (JTS buffer) by checking whether a
/// vertex is inside the polygon or within `distance` of its boundary (only long segments crossing
/// the band without a vertex differ). Outer rings and holes are counted together with the even-odd
/// rule. Port of the country polygon grown by 10 km that planetiler-openmaptiles (BSD-3-Clause)
/// uses to identify UK and Ireland roads.
pub struct NearArea {
    /// Edges of outer rings and holes (world coordinates).
    edges: Vec<[[f64; 2]; 2]>,
    /// Bbox after growing.
    bbox: [f64; 4],
    /// Growth distance (world coordinates).
    distance: f64,
    /// y band -> edges touching that band (including the growth distance).
    bands: Vec<Vec<u32>>,
    band_height: f64,
}

impl NearArea {
    const BANDS: usize = 1024;

    /// Builds from a polygon (`Geometry::Polygon`); `None` otherwise.
    pub fn new(g: &Geometry, distance: f64) -> Option<Self> {
        let Geometry::Polygon(ps) = g else {
            return None;
        };
        let mut edges = Vec::new();
        for ring in ps.iter().flatten() {
            for w in ring.windows(2) {
                edges.push([w[0], w[1]]);
            }
        }
        let b = g.bbox()?;
        let bbox = [
            b[0] - distance,
            b[1] - distance,
            b[2] + distance,
            b[3] + distance,
        ];
        let band_height = ((bbox[3] - bbox[1]) / Self::BANDS as f64).max(f64::MIN_POSITIVE);
        let mut bands = vec![Vec::new(); Self::BANDS];
        let band = |y: f64| {
            ((y - bbox[1]) / band_height)
                .floor()
                .clamp(0.0, (Self::BANDS - 1) as f64) as usize
        };
        for (i, e) in edges.iter().enumerate() {
            let y0 = e[0][1].min(e[1][1]) - distance;
            let y1 = e[0][1].max(e[1][1]) + distance;
            for bucket in &mut bands[band(y0)..=band(y1)] {
                bucket.push(i as u32);
            }
        }
        Some(Self {
            edges,
            bbox,
            distance,
            bands,
            band_height,
        })
    }

    /// Whether a point is inside the grown area.
    pub fn contains(&self, p: [f64; 2]) -> bool {
        if p[0] < self.bbox[0] || p[0] > self.bbox[2] || p[1] < self.bbox[1] || p[1] > self.bbox[3]
        {
            return false;
        }
        let i = ((p[1] - self.bbox[1]) / self.band_height).floor() as usize;
        let Some(bucket) = self.bands.get(i.min(Self::BANDS - 1)) else {
            return false;
        };
        let d2 = self.distance * self.distance;
        let mut inside = false;
        for &e in bucket {
            let [a, b] = self.edges[e as usize];
            if seg_dist2(p, a, b) <= d2 {
                return true;
            }
            // Even-odd rule (count edges crossed by a ray to the right).
            if (a[1] > p[1]) != (b[1] > p[1]) {
                let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
                if x > p[0] {
                    inside = !inside;
                }
            }
        }
        inside
    }

    /// Whether any vertex of the feature is inside the grown area.
    pub fn intersects(&self, g: &Geometry) -> bool {
        match g {
            Geometry::Line(ls) => ls.iter().flatten().any(|p| self.contains(*p)),
            Geometry::Polygon(ps) => ps.iter().flatten().flatten().any(|p| self.contains(*p)),
            Geometry::Point(ps) => ps.iter().any(|p| self.contains(*p)),
        }
    }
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
    let (x, y) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    x * x + y * y
}

#[cfg(test)]
mod tests {
    #[test]
    fn innermost_point_is_far_from_the_edges() {
        use super::innermost_point;
        // L-shaped polygon: the representative point and centroid land near the corner, polylabel in the
        // middle of the thicker arm.
        let l = vec![vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 2.0],
            [2.0, 2.0],
            [2.0, 10.0],
            [0.0, 10.0],
            [0.0, 0.0],
        ]];
        let p = innermost_point(&Geometry::Polygon(vec![l]), 0.01).unwrap();
        let d = super::signed_distance(
            p,
            &[vec![
                [0.0, 0.0],
                [10.0, 0.0],
                [10.0, 2.0],
                [2.0, 2.0],
                [2.0, 10.0],
                [0.0, 10.0],
                [0.0, 0.0],
            ]],
        );
        assert!(d > 0.99, "{p:?} {d}");
        // Square with a hole: the hole is avoided.
        let sq = |a: f64, b: f64| vec![[a, a], [b, a], [b, b], [a, b], [a, a]];
        let holed = vec![sq(0.0, 10.0), sq(3.0, 7.0)];
        let p = innermost_point(&Geometry::Polygon(vec![holed.clone()]), 0.01).unwrap();
        assert!(super::signed_distance(p, &holed) > 1.4, "{p:?}");
        // Multipolygon: the larger part.
        let p = innermost_point(
            &Geometry::Polygon(vec![vec![sq(0.0, 1.0)], vec![sq(5.0, 9.0)]]),
            0.01,
        )
        .unwrap();
        assert!(
            (p[0] - 7.0).abs() < 0.05 && (p[1] - 7.0).abs() < 0.05,
            "{p:?}"
        );
        // Lines and points behave like point_on_surface.
        let line = Geometry::Line(vec![vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]]);
        assert_eq!(innermost_point(&line, 0.01), super::point_on_surface(&line));
    }

    use super::*;

    #[test]
    fn near_area() {
        let sq = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ]]]);
        let a = NearArea::new(&sq, 0.1).unwrap();
        assert!(a.contains([0.5, 0.5]));
        assert!(a.contains([1.05, 0.5]));
        assert!(!a.contains([1.2, 0.5]));
        assert!(!a.contains([-0.5, 0.5]));
    }

    fn square(x0: f64, y0: f64, s: f64) -> Vec<Point> {
        vec![
            [x0, y0],
            [x0 + s, y0],
            [x0 + s, y0 + s],
            [x0, y0 + s],
            [x0, y0],
        ]
    }

    #[test]
    fn rings_and_sides() {
        // A square built from two lines.
        let (a, b, c, d) = ([0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]);
        let rings = assemble_rings(vec![
            vec![a, b, c],
            vec![a, d, c],
            vec![[5.0, 5.0], [6.0, 6.0]],
        ]);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].len(), 5);
        // Square on the +y side of line a -> b (y points down).
        let square = IndexedRings::new(rings);
        let regions = [(7i64, &square)];
        let (l, r) = line_sides(&regions, &[a, b], 1e-3);
        let inside_is_left = point_along_offset(&[a, b], 0.5, -1e-3)[1] > 0.0;
        assert_eq!(
            (l, r),
            if inside_is_left {
                (Some(7), None)
            } else {
                (None, Some(7))
            }
        );
        // Two identical polygons: the smaller key wins.
        let regions = [(9i64, &square), (3i64, &square)];
        let (l, r) = line_sides(&regions, &[a, b], 1e-3);
        assert_eq!(l.or(r), Some(3));
        assert_eq!(line_sides::<i64>(&[], &[a, b], 1e-3), (None, None));
    }

    /// The banded index says what testing every ring with `ring_contains` says, also for points on
    /// vertices and edges, horizontal edges, unclosed and degenerate rings, and edges spanning many
    /// bands.
    #[test]
    fn indexed_rings_match_ring_contains() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut cases: Vec<Vec<Vec<Point>>> = Vec::new();
        // Star-shaped rings of many vertices, closed and not
        for &n in &[3usize, 10, 100, 5000] {
            for closed in [true, false] {
                let mut ring: Vec<Point> = (0..n)
                    .map(|i| {
                        let t = i as f64 / n as f64 * std::f64::consts::TAU;
                        let r = 0.5 + rnd();
                        [r * t.cos(), r * t.sin()]
                    })
                    .collect();
                if closed {
                    ring.push(ring[0]);
                }
                cases.push(vec![ring]);
            }
        }
        // Vertices on a coarse grid: horizontal edges, points exactly on vertices and edges
        let grid: Vec<Point> = (0..400)
            .map(|_| [(rnd() * 8.0).floor(), (rnd() * 8.0).floor()])
            .collect();
        cases.push(vec![grid.clone()]);
        // A comb whose teeth span the whole height (fewer bands), with a second, overlapping ring
        let mut comb = vec![[0.0, 0.0]];
        for i in 0..2000 {
            let x = i as f64;
            comb.extend([[x, 10.0], [x + 0.5, 10.0], [x + 0.5, 0.5], [x + 1.0, 0.5]]);
        }
        comb.push([2000.0, 0.0]);
        comb.push([0.0, 0.0]);
        cases.push(vec![comb, square(100.0, 2.0, 50.0)]);
        // Degenerate rings
        cases.push(vec![vec![[0.0, 0.0], [1.0, 1.0]]]);
        cases.push(vec![vec![[0.0, 1.0], [1.0, 1.0], [2.0, 1.0], [0.0, 1.0]]]);
        cases.push(vec![vec![[0.0, 0.0], [1.0, 1.0], [2.0, 2.0], [0.0, 0.0]]]);
        cases.push(Vec::new());
        for rings in cases {
            let indexed = IndexedRings::new(rings.clone());
            let all: Vec<Point> = rings.iter().flatten().copied().collect();
            let (mut lo, mut hi) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
            for p in &all {
                for k in 0..2 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            let mut points: Vec<Point> = all.clone();
            for w in all.windows(2) {
                points.push([(w[0][0] + w[1][0]) / 2.0, (w[0][1] + w[1][1]) / 2.0]);
                points.push([w[0][0] + rnd() * (w[1][0] - w[0][0]), w[1][1]]);
            }
            if lo[0].is_finite() {
                for _ in 0..5000 {
                    let r = |l: f64, h: f64, u: f64| l - 1.0 + u * (h - l + 2.0);
                    points.push([r(lo[0], hi[0], rnd()), r(lo[1], hi[1], rnd())]);
                }
            }
            points.push([0.5, 0.5]);
            for p in points {
                let want = rings.iter().any(|r| ring_contains(r, p));
                assert_eq!(indexed.contains(p), want, "{p:?} in {} rings", rings.len());
            }
        }
    }

    #[test]
    fn area_length_centroid() {
        let g = Geometry::Polygon(vec![vec![square(0.0, 0.0, 4.0), square(1.0, 1.0, 1.0)]]);
        assert!((area(&g) - 15.0).abs() < 1e-12);
        assert!((length(&g) - 16.0).abs() < 1e-12);
        let c = centroid(&Geometry::Polygon(vec![vec![square(2.0, 2.0, 2.0)]])).unwrap();
        assert!((c[0] - 3.0).abs() < 1e-12 && (c[1] - 3.0).abs() < 1e-12);
        // The hole shifts the centroid.
        let c = centroid(&g).unwrap();
        assert!(c[0] > 2.0 && c[1] > 2.0, "{c:?}");
        let l = Geometry::Line(vec![vec![[0.0, 0.0], [2.0, 0.0]]]);
        assert_eq!(centroid(&l).unwrap(), [1.0, 0.0]);
        assert_eq!(length(&l), 2.0);
    }

    #[test]
    fn overlap_area() {
        let a = Geometry::Polygon(vec![vec![square(0.0, 0.0, 2.0)]]);
        let b = Geometry::Polygon(vec![vec![square(1.0, 1.0, 2.0)]]);
        assert!((intersection_area(&a, &b) - 1.0).abs() < 1e-6);
        // Disjoint or only touching
        let c = Geometry::Polygon(vec![vec![square(2.0, 0.0, 1.0)]]);
        assert_eq!(intersection_area(&a, &c), 0.0);
        let d = Geometry::Polygon(vec![vec![square(5.0, 5.0, 1.0)]]);
        assert_eq!(intersection_area(&a, &d), 0.0);
    }

    /// Clipping the larger polygon to the common box gives the same area as overlaying it whole:
    /// a comb (concave, with a hole) against small squares inside, across and outside its teeth.
    #[test]
    fn overlap_area_of_a_large_concave_polygon() {
        let mut outer = vec![[0.0, 0.0]];
        for i in 0..50 {
            let x = i as f64 * 2.0;
            outer.extend([[x, 10.0], [x + 1.0, 10.0], [x + 1.0, 1.0], [x + 2.0, 1.0]]);
        }
        outer.extend([[100.0, 0.0], [0.0, 0.0]]);
        let hole = vec![
            [40.2, 0.2],
            [40.2, 0.8],
            [60.8, 0.8],
            [60.8, 0.2],
            [40.2, 0.2],
        ];
        let comb = Geometry::Polygon(vec![vec![outer, hole]]);
        let whole = |s: &Geometry| {
            use i_overlay::core::fill_rule::FillRule;
            use i_overlay::core::overlay_rule::OverlayRule;
            use i_overlay::float::single::SingleFloatOverlay;
            let (Geometry::Polygon(pa), Geometry::Polygon(pb)) = (&comb, s) else {
                unreachable!()
            };
            pa.overlay_as::<i64>(pb, OverlayRule::Intersect, FillRule::EvenOdd)
                .iter()
                .map(|s| {
                    let rings: Vec<Vec<Point>> = s
                        .iter()
                        .map(|r| {
                            let mut r = r.clone();
                            r.push(r[0]);
                            r
                        })
                        .collect();
                    polygon_area(&rings)
                })
                .sum::<f64>()
        };
        for (x, y, size) in [
            (0.5, 0.5, 3.0),
            (10.3, 2.0, 0.5),
            (11.2, 3.0, 0.5),
            (39.0, 0.0, 4.0),
            (50.0, 0.4, 0.3),
            (98.5, -1.0, 5.0),
            (-3.0, 4.0, 1.0),
        ] {
            let s = Geometry::Polygon(vec![vec![square(x, y, size)]]);
            let want = whole(&s);
            for got in [intersection_area(&comb, &s), intersection_area(&s, &comb)] {
                assert!((got - want).abs() < 1e-9, "{x},{y},{size}: {got} != {want}");
            }
        }
    }

    #[test]
    fn point_on_surface_is_inside() {
        // U shape: the centroid lies outside.
        let u = vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 3.0],
            [2.0, 3.0],
            [2.0, 0.0],
            [3.0, 0.0],
            [3.0, 4.0],
            [0.0, 4.0],
            [0.0, 0.0],
        ];
        let g = Geometry::Polygon(vec![vec![u]]);
        assert!(!is_convex(&g));
        let p = point_on_surface(&g).unwrap();
        let inside = (p[1] > 3.0 && p[1] < 4.0) || p[0] < 1.0 || p[0] > 2.0;
        assert!(inside, "{p:?}");
        let sq = Geometry::Polygon(vec![vec![square(0.0, 0.0, 2.0)]]);
        assert!(is_convex(&sq));
        assert_eq!(centroid_if_convex(&sq).unwrap(), [1.0, 1.0]);
        // A tiny dent along an edge (under 0.1% of the shape) still counts as convex (as in Planetiler).
        let dent = |d: f64| {
            Geometry::Polygon(vec![vec![vec![
                [0.0, 0.0],
                [1.0, d],
                [2.0, 0.0],
                [2.0, 2.0],
                [0.0, 2.0],
                [0.0, 0.0],
            ]]])
        };
        // Thin pentagon with a dent at the 4th corner (bicycle parking in Kyushu, way 46874649, tile
        // coordinates).
        let thin = Geometry::Polygon(vec![vec![vec![
            [3817.0, 971.0],
            [3938.0, 1065.0],
            [3928.0, 1077.0],
            [3897.0, 1050.0],
            [3810.0, 981.0],
            [3817.0, 971.0],
        ]]]);
        assert!(!is_convex(&thin));
        // A dent at the second point (ring[1]) is not missed.
        let mut rot: Vec<Point> = match &thin {
            Geometry::Polygon(p) => p[0][0][..5].to_vec(),
            _ => unreachable!(),
        };
        rot.rotate_left(2);
        rot.push(rot[0]);
        assert!(!is_convex(&Geometry::Polygon(vec![vec![rot]])));
        assert_eq!(centroid_if_convex(&thin).unwrap()[1], 1015.5);
        assert!(is_convex(&dent(0.0001)));
        assert!(!is_convex(&dent(0.1)));
        // Repeated points or reversed orientation give the same result.
        let rev = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [0.0, 0.0],
            [0.0, 2.0],
            [2.0, 2.0],
            [2.0, 0.0],
            [0.0, 0.0],
        ]]]);
        assert!(is_convex(&rev));
        // A 3-point unclosed line or fewer than a triangle is not convex.
        assert!(!is_convex(&Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [0.0, 0.0]
        ]]])));
    }
}
