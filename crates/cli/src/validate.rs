//! `planetore validate`: checks that output tiles follow the MVT spec
//!
//! Each distinct tile content is decompressed and checked once; problems are reported per kind
//! with counts and examples (tile, layer, feature ID). Checks:
//! - decompresses and decodes (commands, key and value indices)
//! - no two layers with the same name in a tile, no empty layers
//! - no features without points, lines under 2 points, rings under 4 points, zero-area rings
//! - outer rings are clockwise (positive area in MVT tile coordinates)
//! - ring edges do not cross (`--self-intersections`; also between a polygon's outer ring and
//!   holes)
//! - matches the metadata's `vector_layers` (undeclared layers and attributes, attribute types,
//!   layer zoom range), since style authors and tools such as `check-style` rely on the metadata

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use anyhow::{Result, bail};
use planetore_core::TileCoord;
use planetore_core::geom::{IPoint, TileGeometry, ring_area2};
use planetore_core::mvt::decode_tile;
use planetore_core::pmtiles::{COMPRESSION_GZIP, COMPRESSION_NONE, Entry, PmtilesReader};
use rayon::prelude::*;

/// Kind of problem
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Problem {
    Decode,
    DuplicateLayer,
    EmptyLayer,
    EmptyGeometry,
    ShortLine,
    ShortRing,
    ZeroAreaRing,
    CounterClockwiseExterior,
    SelfIntersection,
    UndeclaredLayer,
    LayerOutsideZooms,
    UndeclaredField,
    FieldType,
}

impl Problem {
    fn describe(self) -> &'static str {
        match self {
            Problem::Decode => "cannot be decoded",
            Problem::DuplicateLayer => "a layer appears twice in a tile",
            Problem::EmptyLayer => "layer without features",
            Problem::EmptyGeometry => "feature without points",
            Problem::ShortLine => "line with fewer than 2 points",
            Problem::ShortRing => "ring with fewer than 4 points",
            Problem::ZeroAreaRing => "ring with zero area",
            Problem::CounterClockwiseExterior => "exterior ring is not clockwise (positive area)",
            Problem::SelfIntersection => "ring edges cross each other",
            Problem::UndeclaredLayer => "layer is not in the metadata (vector_layers)",
            Problem::LayerOutsideZooms => "layer is outside its minzoom..maxzoom in the metadata",
            Problem::UndeclaredField => "field is not in the metadata (vector_layers fields)",
            Problem::FieldType => "value type differs from the metadata",
        }
    }

    /// Problems that can break rendering (the rest are warnings)
    pub fn is_error(self) -> bool {
        !matches!(
            self,
            Problem::EmptyLayer
                | Problem::ZeroAreaRing
                | Problem::LayerOutsideZooms
                | Problem::UndeclaredField
                | Problem::FieldType
        )
    }
}

/// Counts per kind and layer, with the first examples
#[derive(Default)]
pub struct Report {
    pub tiles: usize,
    pub contents: usize,
    pub found: BTreeMap<(Problem, String), (u64, String)>,
}

impl Report {
    pub fn errors(&self) -> u64 {
        self.found
            .iter()
            .filter(|((p, _), _)| p.is_error())
            .map(|(_, (n, _))| n)
            .sum()
    }

    /// `validate --json`
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "tiles": self.tiles,
            "contents": self.contents,
            "errors": self.errors(),
            "problems": self.found.iter().map(|((p, layer), (n, example))| serde_json::json!({
                "level": if p.is_error() { "error" } else { "warning" },
                "problem": p.describe(),
                "layer": layer,
                "count": n,
                "example": example,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn text(&self) -> String {
        let mut s = format!(
            "checked {} tiles ({} unique contents)\n",
            self.tiles, self.contents
        );
        if self.found.is_empty() {
            s.push_str("no problems found\n");
        }
        for ((p, layer), (n, example)) in &self.found {
            let level = if p.is_error() { "error" } else { "warning" };
            let _ = writeln!(
                s,
                "{level}: {} ({layer}): {n}, e.g. {example}",
                p.describe()
            );
        }
        s
    }
}

type Found = HashMap<(Problem, String), (u64, String)>;

/// (minzoom, maxzoom, attribute -> type (`String` / `Number` / `Boolean` etc.)) of a layer
type DeclaredLayer = (Option<u8>, Option<u8>, Option<HashMap<String, String>>);

/// What the metadata's `vector_layers` declares
#[derive(Default)]
pub struct Declared {
    layers: HashMap<String, DeclaredLayer>,
}

impl Declared {
    /// `None` without `vector_layers` (then tiles are not compared with the metadata)
    pub fn from_metadata(meta: &serde_json::Value) -> Option<Self> {
        let ls = meta.get("vector_layers")?.as_array()?;
        let mut layers = HashMap::new();
        for l in ls {
            let Some(id) = l.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            let zoom = |k: &str| l.get(k).and_then(|v| v.as_u64()).map(|z| z as u8);
            let fields = l.get("fields").and_then(|f| f.as_object()).map(|f| {
                f.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                    .collect()
            });
            layers.insert(id.to_string(), (zoom("minzoom"), zoom("maxzoom"), fields));
        }
        Some(Self { layers })
    }
}

fn note(found: &mut Found, p: Problem, layer: &str, example: impl FnOnce() -> String) {
    found
        .entry((p, layer.to_string()))
        .and_modify(|(n, _)| *n += 1)
        .or_insert_with(|| (1, example()));
}

/// Checks one decompressed tile; `zooms` is the zoom range of the tiles with this content
pub fn check_tile(
    mvt: &[u8],
    tile: TileCoord,
    zooms: (u8, u8),
    declared: Option<&Declared>,
    self_intersections: bool,
    found: &mut Found,
) {
    let layers = match decode_tile(mvt) {
        Ok(l) => l,
        Err(e) => {
            note(found, Problem::Decode, "-", || format!("{tile}: {e}"));
            return;
        }
    };
    let mut seen = std::collections::HashSet::new();
    for l in &layers {
        let name = l.name.as_str();
        if !seen.insert(name) {
            note(found, Problem::DuplicateLayer, name, || tile.to_string());
        }
        if l.features.is_empty() {
            note(found, Problem::EmptyLayer, name, || tile.to_string());
        }
        let fields = match declared.map(|d| d.layers.get(name)) {
            None => None,
            Some(None) => {
                note(found, Problem::UndeclaredLayer, name, || tile.to_string());
                None
            }
            Some(Some((min, max, fields))) => {
                if min.is_some_and(|m| zooms.0 < m) || max.is_some_and(|m| zooms.1 > m) {
                    note(found, Problem::LayerOutsideZooms, name, || {
                        format!(
                            "{tile} (declared z{}..{})",
                            min.unwrap_or(0),
                            max.unwrap_or(99)
                        )
                    });
                }
                fields.as_ref()
            }
        };
        for f in &l.features {
            let at = || match f.id {
                Some(id) => format!("{tile} id {id}"),
                None => tile.to_string(),
            };
            if let Some(fields) = fields {
                for (k, v) in &f.attrs {
                    let label = format!("{name}.{k}");
                    match fields.get(k) {
                        None => note(found, Problem::UndeclaredField, &label, at),
                        // Compare only for these three types (skip `Mixed` etc.)
                        Some(t)
                            if matches!(t.as_str(), "String" | "Number" | "Boolean")
                                && t != v.type_name() =>
                        {
                            note(found, Problem::FieldType, &label, || {
                                format!("{} is {} {v}", at(), v.type_name())
                            })
                        }
                        _ => {}
                    }
                }
            }
            match &f.geometry {
                TileGeometry::Point(ps) => {
                    if ps.is_empty() {
                        note(found, Problem::EmptyGeometry, name, at);
                    }
                }
                TileGeometry::Line(parts) => {
                    if parts.is_empty() {
                        note(found, Problem::EmptyGeometry, name, at);
                    }
                    if parts.iter().any(|p| p.len() < 2) {
                        note(found, Problem::ShortLine, name, at);
                    }
                }
                TileGeometry::Polygon(polys) => {
                    if polys.is_empty() {
                        note(found, Problem::EmptyGeometry, name, at);
                    }
                    for rings in polys {
                        for (i, ring) in rings.iter().enumerate() {
                            if ring.len() < 4 {
                                note(found, Problem::ShortRing, name, at);
                                continue;
                            }
                            let a = ring_area2(ring);
                            if a == 0 {
                                note(found, Problem::ZeroAreaRing, name, at);
                            } else if i == 0 && a < 0 {
                                note(found, Problem::CounterClockwiseExterior, name, at);
                            }
                        }
                        if self_intersections && rings_cross(rings) {
                            note(found, Problem::SelfIntersection, name, at);
                        }
                    }
                }
            }
        }
    }
}

fn orient(a: IPoint, b: IPoint, c: IPoint) -> i64 {
    let (ax, ay) = (a[0] as i64, a[1] as i64);
    ((b[0] as i64 - ax) * (c[1] as i64 - ay) - (b[1] as i64 - ay) * (c[0] as i64 - ax)).signum()
}

/// Whether two segments cross (an endpoint merely touching the other segment does not count;
/// collinear overlaps do)
fn segments_cross(a: IPoint, b: IPoint, c: IPoint, d: IPoint) -> bool {
    let (o1, o2, o3, o4) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    (o1 * o2 < 0 && o3 * o4 < 0) || collinear_overlap(a, b, c, d)
}

/// Collinear and overlapping by more than a point (for adjacent edges, the ring doubles back)
fn collinear_overlap(a: IPoint, b: IPoint, c: IPoint, d: IPoint) -> bool {
    if orient(a, b, c) != 0 || orient(a, b, d) != 0 {
        return false;
    }
    // Project onto the longer axis
    let axis = if (a[0] - b[0]).abs() >= (a[1] - b[1]).abs() {
        0
    } else {
        1
    };
    let (lo1, hi1) = (a[axis].min(b[axis]), a[axis].max(b[axis]));
    let (lo2, hi2) = (c[axis].min(d[axis]), c[axis].max(d[axis]));
    lo1.max(lo2) < hi1.min(hi2)
}

/// Whether any edges of a polygon's rings (outer and holes) cross. Edges are sorted by x range
/// and only edges with overlapping ranges are compared.
pub fn rings_cross(rings: &[Vec<IPoint>]) -> bool {
    // (min x, max x, ring, edge index, ring edge count)
    let mut segs = Vec::new();
    for (r, ring) in rings.iter().enumerate() {
        let n = ring.len().saturating_sub(1);
        for i in 0..n {
            let (a, b) = (ring[i], ring[i + 1]);
            if a == b {
                continue;
            }
            segs.push((a[0].min(b[0]), a[0].max(b[0]), r, i, n));
        }
    }
    segs.sort_unstable();
    for (k, &(_, xmax, r1, i1, n1)) in segs.iter().enumerate() {
        let (a, b) = (rings[r1][i1], rings[r1][i1 + 1]);
        for &(xmin2, _, r2, i2, _) in &segs[k + 1..] {
            if xmin2 > xmax {
                break;
            }
            let (c, d) = (rings[r2][i2], rings[r2][i2 + 1]);
            // Adjacent edges of a ring share an endpoint, so only check for doubling back
            let adjacent = r1 == r2 && (i1.abs_diff(i2) == 1 || i1.abs_diff(i2) == n1 - 1);
            if if adjacent {
                collinear_overlap(a, b, c, d)
            } else {
                segments_cross(a, b, c, d)
            } {
                return true;
            }
        }
    }
    false
}

/// Checks the tiles of a file, each distinct content once
pub fn validate(
    r: &PmtilesReader,
    zooms: Option<(u8, u8)>,
    self_intersections: bool,
) -> Result<Report> {
    let in_zoom = |z: u8| zooms.is_none_or(|(lo, hi)| lo <= z && z <= hi);
    // content -> (first tile with it in the zoom range, used as the example; min zoom; max zoom)
    let mut contents: BTreeMap<(u64, u32), (u64, u8, u8)> = BTreeMap::new();
    let mut tiles = 0usize;
    for e in r.entries()? {
        for id in e.tile_id..e.tile_id + e.run_length as u64 {
            let z = TileCoord::from_tile_id(id).z;
            if in_zoom(z) {
                tiles += 1;
                let c = contents.entry((e.offset, e.length)).or_insert((id, z, z));
                c.1 = c.1.min(z);
                c.2 = c.2.max(z);
            }
        }
    }
    let declared = Declared::from_metadata(&r.metadata()?);
    let compression = r.header.tile_compression;
    if compression != COMPRESSION_GZIP && compression != COMPRESSION_NONE {
        bail!("unsupported tile compression {compression}");
    }
    let list: Vec<_> = contents.into_iter().collect();
    let found = list
        .par_iter()
        .map(|&((offset, length), (id, zmin, zmax))| -> Result<Found> {
            let e = Entry {
                tile_id: id,
                offset,
                length,
                run_length: 1,
            };
            let d = r.entry_data(&e)?;
            let tile = TileCoord::from_tile_id(id);
            let mut found = Found::new();
            let mvt = match planetore_core::pmtiles::tile_as_mvt(&r.header, d) {
                Ok(m) => m,
                Err(e) => {
                    note(&mut found, Problem::Decode, "-", || {
                        format!("{tile}: {e:#}")
                    });
                    return Ok(found);
                }
            };
            check_tile(
                &mvt,
                tile,
                (zmin, zmax),
                declared.as_ref(),
                self_intersections,
                &mut found,
            );
            Ok(found)
        })
        .try_reduce(Found::new, |mut a, b| {
            for (k, (n, ex)) in b {
                a.entry(k)
                    .and_modify(|(m, first)| {
                        *m += n;
                        // Keep the first example in tile order (same output when run in parallel)
                        if ex < *first {
                            *first = ex.clone();
                        }
                    })
                    .or_insert((n, ex));
            }
            Ok(a)
        })?;
    Ok(Report {
        tiles,
        contents: list.len(),
        found: found.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::TileFeature;
    use planetore_core::mvt::encode_tile;

    fn tile_with(name: &str, g: TileGeometry) -> Vec<u8> {
        let f = [TileFeature {
            id: 7,
            sort_key: 0,
            attrs: Vec::new(),
            geometry: g,
        }];
        encode_tile([(name, &f[..])])
    }

    fn problems(mvt: &[u8]) -> Vec<Problem> {
        let mut found = Found::new();
        check_tile(mvt, TileCoord::new(1, 0, 0), (1, 1), None, true, &mut found);
        let mut ps: Vec<Problem> = found.keys().map(|(p, _)| *p).collect();
        ps.sort();
        ps
    }

    #[test]
    fn finds_problems() {
        let square = vec![[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]];
        assert!(
            problems(&tile_with(
                "a",
                TileGeometry::Polygon(vec![vec![square.clone()]])
            ))
            .is_empty()
        );
        // Figure eight (edges cross)
        let bowtie = vec![[0, 0], [10, 10], [10, 0], [0, 20], [0, 0]];
        assert_eq!(
            problems(&tile_with("a", TileGeometry::Polygon(vec![vec![bowtie]]))),
            [Problem::SelfIntersection]
        );
        // Hole sticking out of the outer ring
        let hole = vec![[5, 5], [5, 15], [15, 15], [15, 5], [5, 5]];
        assert_eq!(
            problems(&tile_with(
                "a",
                TileGeometry::Polygon(vec![vec![square.clone(), hole]])
            )),
            [Problem::SelfIntersection]
        );
        // Zero-area ring, short line, duplicate layer
        let flat = vec![[0, 0], [10, 0], [20, 0], [0, 0]];
        assert_eq!(
            problems(&tile_with("a", TileGeometry::Polygon(vec![vec![flat]]))),
            [Problem::ZeroAreaRing, Problem::SelfIntersection]
        );
        // One-point line (the encoder never writes one, so write the commands directly)
        assert_eq!(problems(&raw_tile(2, &[9, 2, 2])), [Problem::ShortLine]);
        let mut two = tile_with("a", TileGeometry::Point(vec![[1, 1]]));
        two.extend(tile_with("a", TileGeometry::Point(vec![[2, 2]])));
        assert_eq!(problems(&two), [Problem::DuplicateLayer]);
        assert_eq!(problems(&[0xff, 0xff]), [Problem::Decode]);
    }

    /// Tile with one feature of this type and commands in layer "a"
    fn raw_tile(gtype: u8, cmds: &[u32]) -> Vec<u8> {
        let mut g = Vec::new();
        for &v in cmds {
            planetore_core::varint::write_varint(&mut g, v as u64);
        }
        let mut f = vec![0x18, gtype, 0x22];
        planetore_core::varint::write_varint(&mut f, g.len() as u64);
        f.extend(g);
        let mut l = vec![0x0a, 1, b'a', 0x12];
        planetore_core::varint::write_varint(&mut l, f.len() as u64);
        l.extend(f);
        l.extend([0x28, 0x80, 0x20, 0x78, 2]);
        let mut t = vec![0x1a];
        planetore_core::varint::write_varint(&mut t, l.len() as u64);
        t.extend(l);
        t
    }

    #[test]
    fn compares_with_the_metadata() {
        let meta = serde_json::json!({"vector_layers": [
            {"id": "a", "minzoom": 2, "maxzoom": 5, "fields": {"class": "String", "rank": "Number", "m": "Mixed"}},
        ]});
        let declared = Declared::from_metadata(&meta).unwrap();
        let f = |attrs: Vec<(&str, planetore_core::Value)>| TileFeature {
            id: 7,
            sort_key: 0,
            attrs: attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            geometry: TileGeometry::Point(vec![[1, 1]]),
        };
        let check = |name: &str, feats: &[TileFeature], zooms: (u8, u8)| {
            let mut found = Found::new();
            let mvt = encode_tile([(name, feats)]);
            check_tile(
                &mvt,
                TileCoord::new(zooms.0, 0, 0),
                zooms,
                Some(&declared),
                false,
                &mut found,
            );
            let mut ps: Vec<(Problem, String)> = found.into_keys().collect();
            ps.sort();
            ps
        };
        let ok = [f(vec![
            ("class", "x".into()),
            ("rank", 1i64.into()),
            ("m", true.into()),
        ])];
        assert!(check("a", &ok, (2, 5)).is_empty());
        assert_eq!(
            check("a", &ok, (1, 5)),
            [(Problem::LayerOutsideZooms, "a".to_string())]
        );
        assert_eq!(
            check("b", &ok, (2, 2)),
            [(Problem::UndeclaredLayer, "b".to_string())]
        );
        let bad = [f(vec![("class", 3i64.into()), ("other", "y".into())])];
        assert_eq!(
            check("a", &bad, (3, 3)),
            [
                (Problem::UndeclaredField, "a.other".to_string()),
                (Problem::FieldType, "a.class".to_string()),
            ]
        );
    }

    #[test]
    fn counter_clockwise_exterior() {
        // The encoder fixes orientation, so write the commands directly:
        // MoveTo(0,0) LineTo(0,10)(10,10)(10,0) ClosePath (negative area in tile coordinates)
        let zz = |v: i32| ((v << 1) ^ (v >> 31)) as u32;
        let cmds = [
            9,
            zz(0),
            zz(0),
            (3 << 3) | 2,
            zz(0),
            zz(10),
            zz(10),
            zz(0),
            zz(0),
            zz(-10),
            15,
        ];
        assert_eq!(
            problems(&raw_tile(3, &cmds)),
            [Problem::CounterClockwiseExterior]
        );
    }
}
