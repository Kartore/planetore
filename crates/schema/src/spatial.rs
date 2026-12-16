//! Spatial index over tables with geometry (`joins` with `geometry: true`), used by the expression
//! functions `within('table', 'col')` (polygon containing a point), `near('table', meters, 'col',
//! ...)` (nearby points) and `intersects('table', 'col', meters)` (polygon near a feature vertex).
//!
//! Rows keep their read order and lookups return the first matching row. Items go into a grid
//! (1/1024 of world coordinates); large polygons spanning many cells are kept apart and scanned.

use planetore_core::fasthash::HashMap;

use std::sync::{Arc, RwLock};

use planetore_core::geom::{Geometry, Point};
use planetore_core::measure::{NearArea, polygon_contains};

/// Attributes of one table row
pub type Row = Box<[(String, String)]>;

/// Per row, the buffered polygon (None for rows without a polygon)
type NearAreas = Arc<[Option<NearArea>]>;

const CELLS: f64 = 1024.0;
/// Polygons covering more cells than this are not put into the grid
const MAX_CELLS: i64 = 64;

enum Part {
    Point(Point),
    Polygon(Vec<Vec<Point>>),
}

struct Item {
    row: u32,
    bbox: [f64; 4],
    part: Part,
}

#[derive(Default)]
pub struct SpatialIndex {
    rows: Vec<Row>,
    /// Row geometries (used to measure polygon overlap)
    geoms: Vec<Option<Geometry>>,
    items: Vec<Item>,
    grid: HashMap<(i64, i64), Vec<u32>>,
    /// Large polygons (item indices)
    large: Vec<u32>,
    /// Buffered row polygons per `intersects` distance (as bits), built on first use
    near_areas: RwLock<Vec<(u64, NearAreas)>>,
}

fn cell(v: f64) -> i64 {
    (v * CELLS).floor() as i64
}

impl SpatialIndex {
    /// Builds the index from rows and geometries (lines are ignored)
    pub fn new(rows: impl IntoIterator<Item = (Row, Option<Geometry>)>) -> Self {
        let mut ix = SpatialIndex::default();
        for (row, g) in rows {
            let r = ix.rows.len() as u32;
            ix.rows.push(row);
            ix.geoms.push(g.clone());
            match g {
                Some(Geometry::Point(ps)) => {
                    for p in ps {
                        ix.push(Item {
                            row: r,
                            bbox: [p[0], p[1], p[0], p[1]],
                            part: Part::Point(p),
                        });
                    }
                }
                Some(Geometry::Polygon(polys)) => {
                    for rings in polys {
                        let Some(outer) = rings.first() else {
                            continue;
                        };
                        let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
                        for p in outer {
                            b = [
                                b[0].min(p[0]),
                                b[1].min(p[1]),
                                b[2].max(p[0]),
                                b[3].max(p[1]),
                            ];
                        }
                        if b[0] > b[2] {
                            continue;
                        }
                        ix.push(Item {
                            row: r,
                            bbox: b,
                            part: Part::Polygon(rings),
                        });
                    }
                }
                _ => {}
            }
        }
        ix
    }

    fn push(&mut self, item: Item) {
        let i = self.items.len() as u32;
        let b = item.bbox;
        let (x0, y0, x1, y1) = (cell(b[0]), cell(b[1]), cell(b[2]), cell(b[3]));
        if (x1 - x0 + 1) * (y1 - y0 + 1) > MAX_CELLS {
            self.large.push(i);
        } else {
            for x in x0..=x1 {
                for y in y0..=y1 {
                    self.grid.entry((x, y)).or_default().push(i);
                }
            }
        }
        self.items.push(item);
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Indices of items that may touch `[x0, y0, x1, y1]` (read order, deduplicated)
    fn candidates(&self, b: [f64; 4]) -> Vec<u32> {
        let mut out: Vec<u32> = self.large.clone();
        for x in cell(b[0])..=cell(b[2]) {
            for y in cell(b[1])..=cell(b[3]) {
                if let Some(v) = self.grid.get(&(x, y)) {
                    out.extend_from_slice(v);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Row `i`
    pub fn row(&self, i: u32) -> &Row {
        &self.rows[i as usize]
    }

    /// Geometry of row `i`
    pub fn row_geometry(&self, i: u32) -> Option<&Geometry> {
        self.geoms[i as usize].as_ref()
    }

    /// Rows whose column equals `value` (read order)
    pub fn rows_where<'a>(
        &'a self,
        column: &'a str,
        value: &'a str,
    ) -> impl Iterator<Item = u32> + 'a {
        (0..self.rows.len() as u32)
            .filter(move |&i| field(&self.rows[i as usize], column) == Some(value))
    }

    /// Rows whose polygon bbox overlaps `[x0, y0, x1, y1]` (read order, deduplicated)
    pub fn overlapping(&self, b: [f64; 4]) -> Vec<u32> {
        let mut out: Vec<u32> = self
            .candidates(b)
            .into_iter()
            .map(|i| &self.items[i as usize])
            .filter(|it| {
                matches!(it.part, Part::Polygon(_))
                    && it.bbox[0] <= b[2]
                    && it.bbox[2] >= b[0]
                    && it.bbox[1] <= b[3]
                    && it.bbox[3] >= b[1]
            })
            .map(|it| it.row)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// First row where some vertex of the feature lies inside the polygon or within `dist` (world
    /// coordinates) of its boundary ([`NearArea::intersects`])
    pub fn intersecting(&self, g: &Geometry, dist: f64) -> Option<&Row> {
        let b = g.bbox()?;
        let rows = self.overlapping([b[0] - dist, b[1] - dist, b[2] + dist, b[3] + dist]);
        if rows.is_empty() {
            return None;
        }
        let areas = self.near_areas(dist);
        rows.into_iter()
            .find(|&r| areas[r as usize].as_ref().is_some_and(|a| a.intersects(g)))
            .map(|r| &self.rows[r as usize])
    }

    fn near_areas(&self, dist: f64) -> NearAreas {
        let key = dist.to_bits();
        let found =
            |v: &[(u64, NearAreas)]| v.iter().find(|(k, _)| *k == key).map(|(_, a)| a.clone());
        if let Some(a) = found(&self.near_areas.read().unwrap_or_else(|e| e.into_inner())) {
            return a;
        }
        let mut w = self.near_areas.write().unwrap_or_else(|e| e.into_inner());
        if let Some(a) = found(&w) {
            return a;
        }
        let areas: NearAreas = self
            .geoms
            .iter()
            .map(|g| g.as_ref().and_then(|g| NearArea::new(g, dist)))
            .collect();
        w.push((key, areas.clone()));
        areas
    }

    /// First row whose polygon contains the point
    pub fn within(&self, p: Point) -> Option<&Row> {
        self.candidates([p[0], p[1], p[0], p[1]])
            .into_iter()
            .map(|i| &self.items[i as usize])
            .find(|it| match &it.part {
                Part::Polygon(rings) => {
                    p[0] >= it.bbox[0]
                        && p[0] <= it.bbox[2]
                        && p[1] >= it.bbox[1]
                        && p[1] <= it.bbox[3]
                        && polygon_contains(rings, p)
                }
                Part::Point(_) => false,
            })
            .map(|it| &self.rows[it.row as usize])
    }

    /// First point row within `dist` (world coordinates) of `p` for which `accept` is true
    pub fn near(&self, p: Point, dist: f64, accept: impl Fn(&Row) -> bool) -> Option<&Row> {
        let d2 = dist * dist;
        self.candidates([p[0] - dist, p[1] - dist, p[0] + dist, p[1] + dist])
            .into_iter()
            .map(|i| &self.items[i as usize])
            .filter(|it| match &it.part {
                Part::Point(q) => (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) <= d2,
                Part::Polygon(_) => false,
            })
            .map(|it| &self.rows[it.row as usize])
            .find(|r| accept(r))
    }
}

/// Value of a column in the row
pub fn field<'a>(row: &'a Row, name: &str) -> Option<&'a str> {
    row.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str) -> Row {
        vec![("name".to_string(), name.to_string())].into_boxed_slice()
    }

    #[test]
    fn within_and_near() {
        let sq = |x: f64, y: f64, s: f64| {
            Geometry::Polygon(vec![vec![vec![
                [x, y],
                [x + s, y],
                [x + s, y + s],
                [x, y + s],
                [x, y],
            ]]])
        };
        let ix = SpatialIndex::new(vec![
            (row("big"), Some(sq(0.0, 0.0, 0.5))),
            (row("small"), Some(sq(0.1, 0.1, 0.001))),
            (row("a"), Some(Geometry::Point(vec![[0.3, 0.3]]))),
            (row("b"), Some(Geometry::Point(vec![[0.3001, 0.3]]))),
            (row("none"), None),
        ]);
        assert_eq!(ix.len(), 5);
        let name = |r: Option<&Row>| r.and_then(|r| field(r, "name")).map(str::to_string);
        // The first containing polygon in read order
        assert_eq!(name(ix.within([0.1005, 0.1005])), Some("big".into()));
        assert_eq!(name(ix.within([0.9, 0.9])), None);
        assert_eq!(
            name(ix.near([0.3, 0.30005], 0.001, |_| true)),
            Some("a".into())
        );
        assert_eq!(
            name(ix.near([0.3, 0.30005], 0.001, |r| field(r, "name") == Some("b"))),
            Some("b".into())
        );
        assert_eq!(name(ix.near([0.31, 0.3], 0.001, |_| true)), None);
        // Bbox overlap (point rows are excluded)
        assert_eq!(ix.overlapping([0.09, 0.09, 0.2, 0.2]), vec![0, 1]);
        assert_eq!(ix.overlapping([0.6, 0.6, 0.7, 0.7]), Vec::<u32>::new());
        assert_eq!(ix.rows_where("name", "small").collect::<Vec<_>>(), vec![1]);
        assert!(ix.row_geometry(4).is_none());
    }
}
