//! Mask polygons, in world coordinates and projected into one tile.

use planetore_core::TileCoord;
use planetore_core::geom::{EXTENT, Geometry, IPoint, Point, TileGeometry};

/// Mask polygons in world coordinates (their union is the masked area).
#[derive(Debug, Clone)]
pub struct Mask {
    polygons: Vec<Vec<Vec<Point>>>,
    bbox: [f64; 4],
    /// The mask on an integer grid over the whole world ([`WORLD_SCALE`]), for whole-feature tests.
    world: TileMask,
}

/// Integer units per world unit for whole-feature tests (about 4 cm at the equator; world y from
/// -0.1 to 1.1 still fits in i32).
const WORLD_SCALE: f64 = (1u64 << 30) as f64;

fn to_world_grid(p: &Point) -> IPoint {
    [
        (p[0] * WORLD_SCALE).round() as i32,
        (p[1] * WORLD_SCALE).round() as i32,
    ]
}

/// A path on the world grid, closed when `closed`.
fn world_path(pts: &[Point], closed: bool) -> Vec<IPoint> {
    let mut out: Vec<IPoint> = pts.iter().map(to_world_grid).collect();
    if closed && out.len() > 1 && out.first() != out.last() {
        out.push(out[0]);
    }
    out
}

/// How far around the tile the projected mask reaches, in extent units. Tile geometries keep a
/// buffer outside the tile; parts beyond this margin are treated as outside the mask.
const MARGIN: f64 = 4.0 * EXTENT as f64;

impl Mask {
    /// Mask from the polygons of `geometries` (points and lines are not areas and are skipped).
    /// `None` if there is no polygon.
    pub fn new(geometries: impl IntoIterator<Item = Geometry>) -> Option<Self> {
        let polygons: Vec<Vec<Vec<Point>>> = geometries
            .into_iter()
            .filter_map(|g| match g {
                Geometry::Polygon(ps) => Some(ps),
                _ => None,
            })
            .flatten()
            .filter(|p| p.first().is_some_and(|r| r.len() >= 4))
            .collect();
        let bbox = Geometry::Polygon(polygons.clone()).bbox()?;
        let world = TileMask::new(
            polygons
                .iter()
                .map(|p| p.iter().map(|r| world_path(r, true)).collect())
                .collect(),
        )?;
        Some(Self {
            polygons,
            bbox,
            world,
        })
    }

    /// Whether a whole feature (world coordinates) shares any point with the mask.
    pub fn intersects(&self, g: &Geometry) -> bool {
        let Some(b) = g.bbox() else {
            return false;
        };
        let m = &self.bbox;
        if b[2] < m[0] || b[0] > m[2] || b[3] < m[1] || b[1] > m[3] {
            return false;
        }
        let g = match g {
            Geometry::Point(ps) => TileGeometry::Point(ps.iter().map(to_world_grid).collect()),
            Geometry::Line(ls) => {
                TileGeometry::Line(ls.iter().map(|l| world_path(l, false)).collect())
            }
            Geometry::Polygon(ps) => TileGeometry::Polygon(
                ps.iter()
                    .map(|p| p.iter().map(|r| world_path(r, true)).collect())
                    .collect(),
            ),
        };
        self.world.intersects(&g)
    }

    /// `[min_x, min_y, max_x, max_y]` in world coordinates.
    pub fn bbox(&self) -> [f64; 4] {
        self.bbox
    }

    pub fn polygon_count(&self) -> usize {
        self.polygons.len()
    }

    /// Whether the tile's own extent (without buffer) overlaps the mask's bbox.
    pub fn touches(&self, tile: TileCoord) -> bool {
        let n = (1u64 << tile.z) as f64;
        let t = [
            tile.x as f64 / n,
            tile.y as f64 / n,
            (tile.x + 1) as f64 / n,
            (tile.y + 1) as f64 / n,
        ];
        let b = &self.bbox;
        t[0] <= b[2] && t[2] >= b[0] && t[1] <= b[3] && t[3] >= b[1]
    }

    /// The mask in the tile's integer coordinates, cut to the tile plus a margin. `None` if no part
    /// of the mask reaches that far.
    pub fn in_tile(&self, tile: TileCoord) -> Option<TileMask> {
        let n = (1u64 << tile.z) as f64;
        let e = EXTENT as f64;
        let to_tile = |p: &Point| {
            [
                (p[0] * n - tile.x as f64) * e,
                (p[1] * n - tile.y as f64) * e,
            ]
        };
        let rect = [-MARGIN, -MARGIN, e + MARGIN, e + MARGIN];
        let mut polygons = Vec::new();
        for poly in &self.polygons {
            let mut rings: Vec<Vec<IPoint>> = Vec::new();
            for (i, ring) in poly.iter().enumerate() {
                let pts: Vec<Point> = ring.iter().map(to_tile).collect();
                match clip_ring(&pts, &rect).and_then(|r| round_ring(&r)) {
                    Some(r) => rings.push(r),
                    // Without its exterior the polygon is outside; a lost hole just goes away.
                    None if i == 0 => break,
                    None => {}
                }
            }
            if !rings.is_empty() {
                polygons.push(rings);
            }
        }
        TileMask::new(polygons)
    }
}

/// Cuts a ring to an axis-aligned rectangle (Sutherland-Hodgman; parts outside collapse onto the
/// rectangle's edges, which keeps the filled area right).
fn clip_ring(ring: &[Point], r: &[f64; 4]) -> Option<Vec<Point>> {
    let mut pts: Vec<Point> = ring.to_vec();
    if pts.first() == pts.last() {
        pts.pop();
    }
    // Edges: (axis, bound, keep values >= bound)
    for (axis, bound, keep_above) in [
        (0, r[0], true),
        (0, r[2], false),
        (1, r[1], true),
        (1, r[3], false),
    ] {
        if pts.is_empty() {
            return None;
        }
        let inside = |p: &Point| {
            if keep_above {
                p[axis] >= bound
            } else {
                p[axis] <= bound
            }
        };
        let mut out = Vec::with_capacity(pts.len() + 4);
        for i in 0..pts.len() {
            let (a, b) = (pts[(i + pts.len() - 1) % pts.len()], pts[i]);
            let (ia, ib) = (inside(&a), inside(&b));
            if ia != ib {
                let t = (bound - a[axis]) / (b[axis] - a[axis]);
                let mut p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                p[axis] = bound;
                out.push(p);
            }
            if ib {
                out.push(b);
            }
        }
        pts = out;
    }
    (pts.len() >= 3).then_some(pts)
}

/// Rounds an open ring to integers, drops repeated points and closes it. `None` if it has no area.
fn round_ring(pts: &[Point]) -> Option<Vec<IPoint>> {
    let mut out: Vec<IPoint> = Vec::with_capacity(pts.len() + 1);
    for p in pts {
        let q = [p[0].round() as i32, p[1].round() as i32];
        if out.last() != Some(&q) {
            out.push(q);
        }
    }
    while out.len() > 1 && out.first() == out.last() {
        out.pop();
    }
    if out.len() < 3 {
        return None;
    }
    out.push(out[0]);
    (planetore_core::geom::ring_area2(&out) != 0).then_some(out)
}

/// Where a point lies relative to polygons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    Inside,
    Boundary,
    Outside,
}

/// Locates `p` against polygons (each: exterior then holes; their union counts).
pub fn locate(polygons: &[Vec<Vec<IPoint>>], p: IPoint) -> Location {
    let mut inside = false;
    for poly in polygons {
        match locate_polygon(poly, p) {
            Location::Boundary => return Location::Boundary,
            Location::Inside => inside = true,
            Location::Outside => {}
        }
    }
    if inside {
        Location::Inside
    } else {
        Location::Outside
    }
}

/// Locates `p` against one polygon (exterior then holes), by the parity of crossings of a ray
/// toward +x.
fn locate_polygon(rings: &[Vec<IPoint>], p: IPoint) -> Location {
    let mut odd = false;
    for ring in rings {
        for w in ring.windows(2) {
            let (a, b) = (w[0], w[1]);
            if on_segment(p, a, b) {
                return Location::Boundary;
            }
            // Half-open in y so a vertex on the ray counts once; the edge crosses the ray when
            // `p` lies left of its intersection with the edge's line.
            if (a[1] > p[1]) != (b[1] > p[1]) && (b[1] > a[1]) == (cross(a, b, p) > 0) {
                odd = !odd;
            }
        }
    }
    if odd {
        Location::Inside
    } else {
        Location::Outside
    }
}

fn cross(a: IPoint, b: IPoint, p: IPoint) -> i64 {
    (b[0] as i64 - a[0] as i64) * (p[1] as i64 - a[1] as i64)
        - (b[1] as i64 - a[1] as i64) * (p[0] as i64 - a[0] as i64)
}

fn on_segment(p: IPoint, a: IPoint, b: IPoint) -> bool {
    cross(a, b, p) == 0
        && p[0] >= a[0].min(b[0])
        && p[0] <= a[0].max(b[0])
        && p[1] >= a[1].min(b[1])
        && p[1] <= a[1].max(b[1])
}

/// Whether segments a-b and c-d share a point.
fn segments_meet(a: IPoint, b: IPoint, c: IPoint, d: IPoint) -> bool {
    let d1 = cross(c, d, a).signum();
    let d2 = cross(c, d, b).signum();
    let d3 = cross(a, b, c).signum();
    let d4 = cross(a, b, d).signum();
    if d1 * d2 < 0 && d3 * d4 < 0 {
        return true;
    }
    on_segment(a, c, d) || on_segment(b, c, d) || on_segment(c, a, b) || on_segment(d, a, b)
}

type IBox = [i32; 4];

fn bbox_of<'a>(pts: impl IntoIterator<Item = &'a IPoint>) -> Option<IBox> {
    let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
    for p in pts {
        b = [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ];
    }
    (b[0] <= b[2]).then_some(b)
}

fn boxes_meet(a: &IBox, b: &IBox) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// The mask projected into one tile.
#[derive(Debug, Clone)]
pub struct TileMask {
    polygons: Vec<Vec<Vec<IPoint>>>,
    /// All ring edges with their bboxes.
    edges: Vec<(IPoint, IPoint, IBox)>,
    bbox: IBox,
}

impl TileMask {
    pub fn new(polygons: Vec<Vec<Vec<IPoint>>>) -> Option<Self> {
        let bbox = bbox_of(polygons.iter().flatten().flatten())?;
        let edges = polygons
            .iter()
            .flatten()
            .flat_map(|r| r.windows(2))
            .map(|w| {
                let (a, b) = (w[0], w[1]);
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
            .collect();
        Some(Self {
            polygons,
            edges,
            bbox,
        })
    }

    pub fn polygons(&self) -> &[Vec<Vec<IPoint>>] {
        &self.polygons
    }

    pub fn locate(&self, p: IPoint) -> Location {
        if p[0] < self.bbox[0] || p[0] > self.bbox[2] || p[1] < self.bbox[1] || p[1] > self.bbox[3]
        {
            return Location::Outside;
        }
        locate(&self.polygons, p)
    }

    /// Whether the point is inside the mask or on its boundary.
    pub fn covers(&self, p: IPoint) -> bool {
        self.locate(p) != Location::Outside
    }

    /// Whether any segment of the path meets the mask's boundary.
    fn path_meets_boundary(&self, path: &[IPoint]) -> bool {
        path.windows(2).any(|w| {
            let (a, b) = (w[0], w[1]);
            let sb = [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[0].max(b[0]),
                a[1].max(b[1]),
            ];
            boxes_meet(&sb, &self.bbox)
                && self
                    .edges
                    .iter()
                    .any(|(c, d, eb)| boxes_meet(&sb, eb) && segments_meet(a, b, *c, *d))
        })
    }

    fn polygon_meets_boundary(&self, poly: &[Vec<IPoint>]) -> bool {
        poly.iter().any(|r| self.path_meets_boundary(r))
    }

    /// Whether some mask vertex lies inside or on the polygon (the mask may sit inside it).
    fn has_vertex_in(&self, poly: &[Vec<IPoint>]) -> bool {
        let Some(pb) = bbox_of(poly.iter().flatten()) else {
            return false;
        };
        self.polygons.iter().flatten().flatten().any(|&p| {
            p[0] >= pb[0]
                && p[0] <= pb[2]
                && p[1] >= pb[1]
                && p[1] <= pb[3]
                && locate_polygon(poly, p) != Location::Outside
        })
    }

    fn misses(&self, pts: &[IPoint]) -> bool {
        bbox_of(pts).is_none_or(|b| !boxes_meet(&b, &self.bbox))
    }

    /// Whether the geometry shares any point with the mask (inside or on its boundary).
    pub fn intersects(&self, g: &TileGeometry) -> bool {
        match g {
            TileGeometry::Point(ps) => ps.iter().any(|&p| self.covers(p)),
            TileGeometry::Line(ls) => ls.iter().any(|l| {
                !self.misses(l)
                    && (l.first().is_some_and(|&p| self.covers(p)) || self.path_meets_boundary(l))
            }),
            TileGeometry::Polygon(ps) => ps.iter().any(|poly| {
                let Some(ext) = poly.first() else {
                    return false;
                };
                !self.misses(ext)
                    && (ext.first().is_some_and(|&p| self.covers(p))
                        || self.polygon_meets_boundary(poly)
                        || self.has_vertex_in(poly))
            }),
        }
    }

    /// Removes the parts of the geometry inside the mask (its boundary counts as inside). Parts
    /// that do not meet the mask are kept as they are. Returns `false` if nothing is left.
    pub fn cut(&self, g: &mut TileGeometry) -> bool {
        match g {
            TileGeometry::Point(ps) => ps.retain(|&p| !self.covers(p)),
            TileGeometry::Line(ls) => {
                let mut out = Vec::with_capacity(ls.len());
                for l in ls.drain(..) {
                    if self.misses(&l) {
                        out.push(l);
                    } else if !self.path_meets_boundary(&l) {
                        // Wholly inside or wholly outside.
                        if !l.first().is_some_and(|&p| self.covers(p)) {
                            out.push(l);
                        }
                    } else {
                        out.extend(planetore_core::geom::lines_outside(
                            std::slice::from_ref(&l),
                            &self.polygons,
                        ));
                    }
                }
                *ls = out;
            }
            TileGeometry::Polygon(ps) => {
                let mut out = Vec::with_capacity(ps.len());
                for poly in ps.drain(..) {
                    let Some(ext) = poly.first() else {
                        continue;
                    };
                    if self.misses(ext) {
                        out.push(poly);
                    } else if !self.polygon_meets_boundary(&poly) && !self.has_vertex_in(&poly) {
                        // No crossing and no mask inside the polygon: wholly inside or outside.
                        if !ext.first().is_some_and(|&p| self.covers(p)) {
                            out.push(poly);
                        }
                    } else {
                        out.extend(planetore_core::geom::polygon_difference(
                            std::slice::from_ref(&poly),
                            &self.polygons,
                        ));
                    }
                }
                *ps = out;
            }
        }
        !g.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<IPoint> {
        vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]]
    }

    fn mask() -> TileMask {
        // 1000..3000 square with a hole 1800..2200
        TileMask::new(vec![vec![
            square(1000, 1000, 3000, 3000),
            square(1800, 1800, 2200, 2200),
        ]])
        .unwrap()
    }

    #[test]
    fn locates_points() {
        let m = mask();
        assert_eq!(m.locate([1500, 1500]), Location::Inside);
        assert_eq!(m.locate([2000, 2000]), Location::Outside, "in the hole");
        assert_eq!(m.locate([500, 1500]), Location::Outside);
        assert_eq!(m.locate([1000, 2500]), Location::Boundary);
        assert_eq!(m.locate([1800, 2000]), Location::Boundary);
    }

    #[test]
    fn cuts_points() {
        let m = mask();
        let mut g = TileGeometry::Point(vec![[1500, 1500], [500, 500], [1000, 1000]]);
        assert!(m.cut(&mut g));
        assert_eq!(g, TileGeometry::Point(vec![[500, 500]]));
        let mut g = TileGeometry::Point(vec![[1500, 1500]]);
        assert!(!m.cut(&mut g));
    }

    #[test]
    fn keeps_lines_outside_as_they_are() {
        let m = mask();
        let line = vec![[0, 0], [500, 900], [3500, 900]];
        let mut g = TileGeometry::Line(vec![line.clone()]);
        assert!(m.cut(&mut g));
        assert_eq!(g, TileGeometry::Line(vec![line]));
        assert!(!m.intersects(&TileGeometry::Line(vec![vec![[0, 0], [500, 900]]])));
    }

    #[test]
    fn cuts_lines_crossing_the_mask() {
        let m = mask();
        let mut g = TileGeometry::Line(vec![vec![[0, 1500], [4000, 1500]]]);
        assert!(m.intersects(&g));
        assert!(m.cut(&mut g));
        let TileGeometry::Line(ls) = &g else { panic!() };
        let mut ends: Vec<(i32, i32)> = ls
            .iter()
            .map(|l| {
                let xs: Vec<i32> = l.iter().map(|p| p[0]).collect();
                (*xs.iter().min().unwrap(), *xs.iter().max().unwrap())
            })
            .collect();
        ends.sort();
        assert_eq!(ends, vec![(0, 1000), (3000, 4000)]);
        // A line wholly inside goes away.
        let mut g = TileGeometry::Line(vec![vec![[1200, 1200], [1500, 1300]]]);
        assert!(!m.cut(&mut g));
        // One wholly inside the hole stays.
        let inner = vec![[1900, 1900], [2100, 2100]];
        let mut g = TileGeometry::Line(vec![inner.clone()]);
        assert!(m.cut(&mut g));
        assert_eq!(g, TileGeometry::Line(vec![inner]));
    }

    fn area(ps: &[Vec<Vec<IPoint>>]) -> i128 {
        ps.iter()
            .flatten()
            .map(|r| planetore_core::geom::ring_area2(r))
            .sum::<i128>()
            .abs()
            / 2
    }

    #[test]
    fn cuts_polygons() {
        let m = mask();
        // Overlaps the left half of the mask.
        let mut g = TileGeometry::Polygon(vec![vec![square(0, 0, 2000, 4000)]]);
        assert!(m.intersects(&g));
        assert!(m.cut(&mut g));
        let TileGeometry::Polygon(ps) = &g else {
            panic!()
        };
        // 2000x4000 minus the 1000x2000 masked strip (the hole's half 200x400 stays)
        assert_eq!(area(ps), 2000 * 4000 - 1000 * 2000 + 200 * 400);
        for p in ps.iter().flatten().flatten() {
            assert_ne!(m.locate(*p), Location::Inside);
        }
        // Wholly inside: gone. Wholly outside: unchanged.
        let mut g = TileGeometry::Polygon(vec![vec![square(1100, 1100, 1200, 1200)]]);
        assert!(!m.cut(&mut g));
        let outside = vec![vec![square(3500, 0, 4000, 500)]];
        let mut g = TileGeometry::Polygon(outside.clone());
        assert!(m.cut(&mut g));
        assert_eq!(g, TileGeometry::Polygon(outside));
    }

    #[test]
    fn cuts_a_polygon_around_the_mask() {
        let m = TileMask::new(vec![vec![square(1000, 1000, 2000, 2000)]]).unwrap();
        let mut g = TileGeometry::Polygon(vec![vec![square(0, 0, 4000, 4000)]]);
        assert!(m.intersects(&g));
        assert!(m.cut(&mut g));
        let TileGeometry::Polygon(ps) = &g else {
            panic!()
        };
        assert_eq!(area(ps), 4000 * 4000 - 1000 * 1000);
    }

    #[test]
    fn projects_into_tiles() {
        // A world-space square covering tile 2/1/1 and part of 2/2/1.
        let w = |x: f64, y: f64| [x, y];
        let ring = vec![
            w(0.2, 0.3),
            w(0.6, 0.3),
            w(0.6, 0.45),
            w(0.2, 0.45),
            w(0.2, 0.3),
        ];
        let mask = Mask::new([Geometry::Polygon(vec![vec![ring]])]).unwrap();
        assert!(mask.touches(TileCoord::new(2, 1, 1)));
        assert!(mask.touches(TileCoord::new(2, 2, 1)));
        assert!(!mask.touches(TileCoord::new(2, 3, 3)));
        let t = mask.in_tile(TileCoord::new(2, 1, 1)).unwrap();
        // The tile's own area (0..4096) lies inside the square.
        assert_eq!(t.locate([2048, 2048]), Location::Inside);
        let t = mask.in_tile(TileCoord::new(2, 2, 1)).unwrap();
        // x = 0.6 is 0.4 into tile x=2 (0.5..0.75 -> 0..4096)
        assert_eq!(t.locate([1000, 2048]), Location::Inside);
        assert_eq!(t.locate([2000, 2048]), Location::Outside);
        // Far tiles get nothing.
        assert!(mask.in_tile(TileCoord::new(10, 1000, 1000)).is_none());
    }

    #[test]
    fn clips_rings_to_a_rectangle() {
        let r = clip_ring(
            &[[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]],
            &[0.0, 0.0, 5.0, 5.0],
        )
        .unwrap();
        let ring = round_ring(&r).unwrap();
        assert_eq!(planetore_core::geom::ring_area2(&ring).abs(), 50);
        assert!(
            clip_ring(
                &[[20.0, 20.0], [30.0, 20.0], [30.0, 30.0]],
                &[0.0, 0.0, 5.0, 5.0]
            )
            .is_none()
        );
    }
}
