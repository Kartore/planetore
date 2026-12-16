//! building: buildings
//!
//! Source: planetiler-openmaptiles `layers/Building.java` (BSD-3-Clause),
//! OpenMapTiles `layers/building` (CC-BY 4.0)
//!
//! z13-14. z14 carries 3D attributes (render_height / render_min_height), colour and hide_3d.
//! z13 has no attributes; post-processing merges buildings into block-like polygons (Java enables
//! building_merge_z13 by default).

use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};

use planetore_core::geom::fix_polygons;
use planetore_core::measure::{area, intersection_area};
use planetore_core::{
    ElementKind, Feature, Geometry, GeometryType, LayerId, LayerRegistry, RelationInfo,
    SourceFeature, TileCoord, TileFeature, TileGeometry, Value, feature_id,
};

use super::register;
use crate::coalesce;
use crate::util::{
    FeatureExt, merge_multi, merge_nearby_polygons, new_feature, non_empty, parse_meters,
    remove_attr, set_attr,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;

/// One polygon in tile coordinates (exterior ring and holes)
type Poly = Vec<Vec<[i32; 2]>>;
const TEMP_PART: &str = "_part";
/// Hide the building in 3D if building:part covers more than this fraction of its area
const MIN_PART_COVERAGE: f64 = 0.5;
/// Heights (meters) at or above this are treated as errors and omitted
const MAX_HEIGHT: i64 = 3660;

/// building:material -> colour
fn material_colour(material: &str) -> Option<&'static str> {
    Some(match material {
        "cement_block" => "#6a7880",
        "brick" | "traditional" | "masonry" | "Brick" => "#bd8161",
        "plaster" => "#dadbdb",
        "wood" => "#d48741",
        "concrete" => "#d3c2b0",
        "metal" | "steel" | "tin" => "#b7b1a6",
        "stone" | "sandstone" => "#b4a995",
        "mud" | "clay" => "#9d8b75",
        "glass" => "#5a81a0",
        "timber_framing" => "#b3b0a9",
        _ => return None,
    })
}

/// Whether the feature would be in imposm3's osm_building_polygon table
fn in_table(f: &SourceFeature<'_>) -> bool {
    let no = |k: &str| matches!(f.tag(k), Some("no" | "none" | "No"));
    // location=underground appears in both the include and exclude rules, so it ends up excluded
    (non_empty(f.tag("building:part")).is_some()
        || non_empty(f.tag("building")).is_some()
        || matches!(f.tag("aeroway"), Some("terminal" | "hangar")))
        && !no("building")
        && !no("building:part")
        && f.tag("man_made") != Some("bridge")
        && f.tag("location") != Some("underground")
}

/// Equivalent of Java's Double.parseDouble (surrounding whitespace allowed)
fn parse_double(v: Option<&str>) -> Option<f64> {
    v?.trim().parse::<f64>().ok()
}

/// 3D heights: (render_height, render_min_height); one level counts as 3.66 m
pub fn render_heights(f: &SourceFeature<'_>) -> (i64, i64) {
    let t = |k: &str| non_empty(f.tag(k));
    let height = parse_meters(coalesce!(t("height"), t("building:height")));
    let min_height = parse_meters(coalesce!(t("min_height"), t("building:min_height")));
    let levels = coalesce!(
        parse_double(f.tag("levels")),
        parse_double(f.tag("building:levels"))
    );
    let min_levels = coalesce!(
        parse_double(f.tag("min_level")),
        parse_double(f.tag("building:min_level"))
    );
    let h = height.or(levels.map(|l| l * 3.66)).unwrap_or(5.0).ceil() as i64;
    let min_h = min_height
        .or(min_levels.map(|l| l * 3.66))
        .unwrap_or(0.0)
        .floor() as i64;
    (h, min_h)
}

/// Colour from building:colour, else from building:material; lowercased
pub fn colour(f: &SourceFeature<'_>) -> Option<String> {
    let c = f
        .tag("building:colour")
        .or_else(|| f.tag("building:material").and_then(material_colour))?;
    Some(c.to_lowercase())
}

pub struct Building {
    id: LayerId,
    /// Members with role=outline of type=building relations (feature IDs)
    outlines: Mutex<HashSet<u64>>,
    /// Read-only from the second pass on, so moved here for lock-free lookup (every building looks
    /// it up, so even RwLock reads would contend between threads)
    frozen_outlines: OnceLock<HashSet<u64>>,
    /// Merge nearby buildings at z13 (Java's building_merge_z13, on by default)
    merge_z13: bool,
    /// Set hide_3d on buildings mostly covered by building:part
    /// (Java's building_hide_outlines_with_parts, off by default)
    hide_outlines_with_parts: bool,
}

impl Building {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "building",
            "All OSM Buildings. All building tags are imported (building=*). \
             Only buildings with tag location:underground are excluded.",
            (13, 14),
            &[
                ("render_height", "Number"),
                ("render_min_height", "Number"),
                ("colour", "String"),
                ("hide_3d", "Boolean"),
            ],
            shared.max_zoom,
        );
        Self {
            id,
            outlines: Mutex::new(HashSet::new()),
            frozen_outlines: OnceLock::new(),
            merge_z13: shared.options.building_merge_z13,
            hide_outlines_with_parts: shared.options.building_hide_outlines_with_parts,
        }
    }
}

impl OmtLayer for Building {
    fn id(&self) -> LayerId {
        self.id
    }

    fn wants_relations(&self) -> bool {
        true
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        if !rel
            .tags
            .iter()
            .any(|(k, v)| *k == "type" && *v == "building")
        {
            return;
        }
        let ids: Vec<u64> = rel
            .members
            .iter()
            .filter(|m| m.role == "outline")
            .map(|m| feature_id(m.kind, m.id))
            .collect();
        if !ids.is_empty() {
            self.outlines.lock().unwrap().extend(ids);
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !f.can_be(GeometryType::Polygon) || !in_table(f) {
            return;
        }
        let (render_height, render_min_height) = render_heights(f);
        if render_height >= MAX_HEIGHT || render_min_height >= MAX_HEIGHT {
            return;
        }
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let hide_3d = matches!(f.kind, ElementKind::Way | ElementKind::Relation)
            && self
                .frozen_outlines
                .get_or_init(|| std::mem::take(&mut *self.outlines.lock().unwrap()))
                .contains(&f.feature_id());
        let part = self.hide_outlines_with_parts && f.tag("building:part").is_some();
        let mut feature = new_feature(self.id, f, g)
            .buffer(BUFFER)
            .min_zoom(13)
            .min_pixel_size(2.0)
            .attr_from("render_height", render_height, 14)
            .attr_from("render_min_height", render_min_height, 14)
            .attr_from("colour", colour(f), 14)
            .attr_from("hide_3d", hide_3d.then_some(true), 14)
            .attr_from(TEMP_PART, part.then_some(true), 14)
            .sort_key(render_height as i32);
        if self.merge_z13 {
            // Keep small buildings from being dropped before the z13 merge
            feature = feature.min_pixel_size(0.1).tolerance(0.25);
        }
        out.push(feature);
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        if self.hide_outlines_with_parts && tile.z >= 14 {
            hide_outlines_covered_by_parts(features);
        }
        if self.merge_z13 && tile.z == 13 {
            // Merge buildings closer than 0.5 px into block-like polygons. z13 has no attributes,
            // so all buildings in the tile become one feature
            let px = planetore_core::geom::PX;
            merge_nearby_polygons(features, 4.0 * px * px, 4.0 * px * px, 0.5 * px);
        } else {
            // At z14, combine into one multipolygon without merging (shrinks tiles with many
            // small buildings)
            merge_multi(features, GeometryType::Polygon);
        }
    }
}

fn to_geometry(polys: &[Poly]) -> Geometry {
    Geometry::Polygon(
        polys
            .iter()
            .map(|p| {
                p.iter()
                    .map(|r| r.iter().map(|q| [q[0] as f64, q[1] as f64]).collect())
                    .collect()
            })
            .collect(),
    )
}

fn bbox_of(polys: &[Poly]) -> Option<[i32; 4]> {
    let mut it = polys.iter().filter_map(|p| p.first()).flatten();
    let first = it.next()?;
    let mut b = [first[0], first[1], first[0], first[1]];
    for q in it {
        b = [
            b[0].min(q[0]),
            b[1].min(q[1]),
            b[2].max(q[0]),
            b[3].max(q[1]),
        ];
    }
    Some(b)
}

/// Sets hide_3d on buildings mostly covered by building:part (under Simple 3D Buildings, the
/// outline of a building with parts is not used for 3D rendering)
fn hide_outlines_covered_by_parts(features: &mut [TileFeature]) {
    let is_part: Vec<bool> = features
        .iter_mut()
        .map(|f| remove_attr(f, TEMP_PART).is_some())
        .collect();
    let mut parts: Vec<([i32; 4], &Poly)> = Vec::new();
    for (f, _) in features.iter().zip(&is_part).filter(|(_, p)| **p) {
        if let TileGeometry::Polygon(ps) = &f.geometry {
            for p in ps {
                if let Some(b) = bbox_of(std::slice::from_ref(p)) {
                    parts.push((b, p));
                }
            }
        }
    }
    if parts.is_empty() {
        return;
    }
    let mut hide = Vec::new();
    for (i, f) in features.iter().enumerate() {
        if is_part[i] {
            continue;
        }
        if crate::util::attr(f, "hide_3d") == Some(&Value::Bool(true)) {
            continue;
        }
        let TileGeometry::Polygon(ps) = &f.geometry else {
            continue;
        };
        let Some(b) = bbox_of(ps) else {
            continue;
        };
        let nearby: Vec<Poly> = parts
            .iter()
            .filter(|(pb, _)| pb[0] <= b[2] && pb[2] >= b[0] && pb[1] <= b[3] && pb[3] >= b[1])
            .map(|(_, p)| (*p).clone())
            .collect();
        if nearby.is_empty() {
            continue;
        }
        let union = fix_polygons(&nearby).unwrap_or(nearby);
        let outline = to_geometry(ps);
        let a = area(&outline);
        if a > 0.0 && intersection_area(&outline, &to_geometry(&union)) / a > MIN_PART_COVERAGE {
            hide.push(i);
        }
    }
    for i in hide {
        set_attr(&mut features[i], "hide_3d", Value::Bool(true));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::ReadyGeometry;

    fn with<T>(tags: &[(&str, &str)], f: impl Fn(&SourceFeature<'_>) -> T) -> T {
        let g = ReadyGeometry(Geometry::Point(vec![[0.0, 0.0]]));
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags,
            geometry: &g,
        };
        f(&sf)
    }

    #[test]
    fn heights_and_colour() {
        assert_eq!(with(&[("building", "yes")], render_heights), (5, 0));
        assert_eq!(
            with(
                &[("building", "yes"), ("building:levels", "3")],
                render_heights
            ),
            (11, 0)
        );
        assert_eq!(
            with(
                &[
                    ("height", "12.2 m"),
                    ("min_height", "3.9"),
                    ("levels", "10")
                ],
                render_heights
            ),
            (13, 3)
        );
        // If height is unparsable, building:height is not consulted (same as Java)
        assert_eq!(
            with(
                &[("height", "tall"), ("building:height", "20")],
                render_heights
            ),
            (5, 0)
        );
        assert_eq!(with(&[("building:min_level", "2")], render_heights), (5, 7));
        assert_eq!(
            with(&[("building:material", "brick")], colour).as_deref(),
            Some("#bd8161")
        );
        assert_eq!(
            with(
                &[("building:colour", "Red"), ("building:material", "brick")],
                colour
            )
            .as_deref(),
            Some("red")
        );
        assert!(with(&[("building", "yes")], in_table));
        assert!(with(&[("building:part", "yes")], in_table));
        assert!(!with(&[("building", "no")], in_table));
        assert!(!with(
            &[("building", "yes"), ("location", "underground")],
            in_table
        ));
        assert!(with(&[("aeroway", "terminal")], in_table));
    }

    fn square(x: i32, y: i32, s: i32) -> Poly {
        vec![vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s], [x, y]]]
    }

    fn tf(id: u64, poly: Poly, part: bool) -> TileFeature {
        let mut attrs = vec![("render_height".to_string(), Value::Int(5))];
        if part {
            attrs.push((TEMP_PART.to_string(), Value::Bool(true)));
        }
        TileFeature {
            id,
            sort_key: 5,
            attrs,
            geometry: TileGeometry::Polygon(vec![poly]),
        }
    }

    #[test]
    fn outlines_with_parts() {
        let mut fs = vec![
            // 60x100 of a 100x100 outline covered by a part -> hidden
            tf(1, square(0, 0, 100), false),
            tf(
                2,
                vec![vec![[0, 0], [60, 0], [60, 100], [0, 100], [0, 0]]],
                true,
            ),
            // Only 1/4 of the outline covered -> unchanged
            tf(3, square(1000, 0, 100), false),
            tf(4, square(1000, 0, 50), true),
        ];
        hide_outlines_covered_by_parts(&mut fs);
        let hidden: Vec<u64> = fs
            .iter()
            .filter(|f| crate::util::attr(f, "hide_3d").is_some())
            .map(|f| f.id)
            .collect();
        assert_eq!(hidden, vec![1]);
        assert!(fs.iter().all(|f| crate::util::attr(f, TEMP_PART).is_none()));
    }
}
