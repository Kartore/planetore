//! water: ocean, lake and river polygons
//!
//! Source: planetiler-openmaptiles `layers/Water.java` (BSD-3-Clause),
//! OpenMapTiles `layers/water` (CC-BY 4.0)
//!
//! Low zooms use Natural Earth oceans and large lakes; from z6, OSM water areas and the
//! osmdata.openstreetmap.de water polygons (built from coastlines). Natural Earth lakes get the ID
//! of the OSM lake matched by name or overlap (emitted after OSM is fully read).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use planetore_core::measure::{area, intersection_area};
use planetore_core::merge::{PolygonMerge, merge_polygons};
use planetore_core::{
    Feature, FinishedFeature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature,
    TileCoord, TileFeature,
};

use super::register;
use crate::util::{FeatureExt, brunnel, new_feature, non_empty, parse_bool};
use crate::{OmtLayer, Role, Shared};

const BUFFER: f64 = 4.0;
/// OSM lakes smaller than this are not matched to Natural Earth lakes (4^-20, a few px at z6)
const OSM_ID_MATCH_AREA_LIMIT: f64 = 9.094_947_017_729_282e-13;
/// Lake index grid (world coordinates divided into 256 cells per axis)
const GRID: f64 = 256.0;

struct LakeInfo {
    /// Natural Earth table and feature ID (so output order and IDs do not depend on read order)
    table: String,
    id: u64,
    min_zoom: u8,
    max_zoom: u8,
    geometry: Geometry,
    bbox: [f64; 4],
    /// (OSM ID, overlap area)
    osm: Mutex<(Option<i64>, f64)>,
}

#[derive(Default)]
struct Lakes {
    all: Vec<Arc<LakeInfo>>,
    /// Table -> name -> lake (the larger one for duplicate names)
    by_name: HashMap<String, HashMap<String, Arc<LakeInfo>>>,
    /// Grid cell -> lakes
    grid: HashMap<(i32, i32), Vec<Arc<LakeInfo>>>,
}

pub struct Water {
    id: LayerId,
    shared: Arc<Shared>,
    lakes: Mutex<Lakes>,
}

impl Water {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "water",
            "Water polygons representing oceans and lakes.",
            (0, 14),
            &[
                ("class", "String"),
                ("id", "Number"),
                ("intermittent", "Number"),
                ("brunnel", "String"),
            ],
            shared.max_zoom,
        );
        Self {
            id,
            shared: shared.clone(),
            lakes: Mutex::new(Lakes::default()),
        }
    }

    fn ne_feature(&self, id: u64, g: Geometry, min: u8, max: u8, class: &str) -> Feature {
        Feature::new(self.id, id, g)
            .buffer(BUFFER)
            .zoom_range(min, max)
            .attr("class", class)
    }

    /// Assigns the OSM lake's ID to the matching Natural Earth lake
    fn match_lake(&self, f: &SourceFeature<'_>, g: &Geometry) {
        if area(g) < OSM_ID_MATCH_AREA_LIMIT {
            return;
        }
        // Overlap areas are computed after releasing the index lock: they can take long (a lake
        // with many vertices), and every thread matching lakes would wait for it.
        for lake in self.candidates(f, g) {
            let a = intersection_area(&lake.geometry, g);
            if a > 0.0 {
                let mut o = lake.osm.lock().unwrap();
                // The OSM lake with the largest overlap; the smaller ID on ties
                if a > o.1 || (a == o.1 && o.0.is_some_and(|id| f.id < id)) {
                    *o = (Some(f.id), a);
                }
            }
        }
    }

    /// Natural Earth lakes the OSM lake may match: the ones with its name, else the ones whose
    /// bounding box overlaps its own
    fn candidates(&self, f: &SourceFeature<'_>, g: &Geometry) -> Vec<Arc<LakeInfo>> {
        let lakes = self.lakes.lock().unwrap();
        if lakes.all.is_empty() {
            return Vec::new();
        }
        if let Some(name) = non_empty(f.tag("name")) {
            let named: Vec<_> = lakes
                .by_name
                .values()
                .filter_map(|m| m.get(name).cloned())
                .collect();
            if !named.is_empty() {
                return named;
            }
        }
        let Some(b) = g.bbox() else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut found = Vec::new();
        for (cx, cy) in cells(&b) {
            for l in lakes.grid.get(&(cx, cy)).into_iter().flatten() {
                if seen.insert(Arc::as_ptr(l))
                    && l.bbox[0] <= b[2]
                    && l.bbox[2] >= b[0]
                    && l.bbox[1] <= b[3]
                    && l.bbox[3] >= b[1]
                {
                    found.push(l.clone());
                }
            }
        }
        found
    }
}

fn cells(b: &[f64; 4]) -> impl Iterator<Item = (i32, i32)> {
    let c = |v: f64| (v * GRID).floor().clamp(0.0, GRID - 1.0) as i32;
    let (x0, x1, y0, y1) = (c(b[0]), c(b[2]), c(b[1]), c(b[3]));
    (x0..=x1).flat_map(move |x| (y0..=y1).map(move |y| (x, y)))
}

/// Class of an OSM water area (FieldMappings.Class)
fn osm_class(f: &SourceFeature<'_>) -> &'static str {
    if f.tag("waterway") == Some("dock") {
        "dock"
    } else if matches!(
        f.tag("water"),
        Some("river" | "stream" | "canal" | "ditch" | "drain")
    ) {
        "river"
    } else if matches!(
        f.tag("water"),
        Some("pond" | "basin" | "wastewater" | "salt_pond")
    ) {
        "pond"
    } else if f.tag("leisure") == Some("swimming_pool") {
        "swimming_pool"
    } else {
        "lake"
    }
}

/// Whether the feature would be in imposm3's osm_water_polygon table
pub(crate) fn is_water_polygon(f: &SourceFeature<'_>) -> bool {
    let any = matches!(f.tag("landuse"), Some("reservoir" | "basin" | "salt_pond"))
        || f.tag("leisure") == Some("swimming_pool")
        || matches!(f.tag("natural"), Some("water" | "bay" | "spring"))
        || f.tag("waterway") == Some("dock")
        || matches!(
            f.tag("water"),
            Some(
                "river" | "stream" | "canal" | "ditch" | "drain" | "pond" | "basin" | "wastewater"
            )
        );
    any && f.tag("covered") != Some("yes") && f.can_be(GeometryType::Polygon)
}

impl OmtLayer for Water {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let ocean = match table {
            "ne_110m_ocean" => Some((0, 1)),
            "ne_50m_ocean" => Some((2, 4)),
            "ne_10m_ocean" => Some((5, 5)),
            _ => None,
        };
        if let Some((min, max)) = ocean {
            if let Some(g) = f.geometry_as(GeometryType::Polygon) {
                out.push(self.ne_feature(f.feature_id(), g, min, max, "ocean"));
            }
            return;
        }
        let (min_zoom, max_zoom) = match table {
            "ne_110m_lakes" => (0, 1),
            "ne_50m_lakes" => (2, 3),
            "ne_10m_lakes" => (4, 5),
            _ => return,
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let Some(bbox) = g.bbox() else {
            return;
        };
        let lake = Arc::new(LakeInfo {
            table: table.to_string(),
            id: f.feature_id(),
            min_zoom,
            max_zoom,
            geometry: g,
            bbox,
            osm: Mutex::new((None, 0.0)),
        });
        let mut lakes = self.lakes.lock().unwrap();
        lakes.all.push(lake.clone());
        for c in cells(&bbox) {
            lakes.grid.entry(c).or_default().push(lake.clone());
        }
        if let Some(name) = non_empty(f.tag("name")) {
            let m = lakes.by_name.entry(table.to_string()).or_default();
            // Same name: the larger one; same size: the smaller ID (independent of read order)
            let key = |l: &LakeInfo| (area(&l.geometry), std::cmp::Reverse(l.id));
            match m.get(name) {
                Some(prev) if key(prev) >= key(&lake) => {}
                _ => {
                    m.insert(name.to_string(), lake);
                }
            }
        }
    }

    fn process_water_polygon(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if let Some(g) = f.geometry_as(GeometryType::Polygon) {
            out.push(
                new_feature(self.id, f, g)
                    .buffer(BUFFER)
                    .attr("class", "ocean")
                    .min_zoom(6),
            );
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !is_water_polygon(f) || f.tag("natural") == Some("bay") {
            return;
        }
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        self.match_lake(f, &g);
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .min_pixel_size_up_to(11, 2.0)
                .min_zoom(6)
                .attr("id", f.id)
                .attr("intermittent", parse_bool(f.tag("intermittent")) as i64)
                .attr_from(
                    "brunnel",
                    brunnel(
                        parse_bool(f.tag("bridge")),
                        parse_bool(f.tag("tunnel")),
                        false,
                    ),
                    12,
                )
                .attr("class", osm_class(f)),
        );
    }

    fn finish_source(&self, _source: &str, role: Role, out: &mut Vec<FinishedFeature>) {
        if role != Role::Osm {
            return;
        }
        let mut lakes = self.lakes.lock().unwrap();
        let mut all = std::mem::take(&mut lakes.all);
        *lakes = Lakes::default();
        all.sort_by(|a, b| (&a.table, a.id).cmp(&(&b.table, b.id)));
        for l in &all {
            let osm_id = l.osm.lock().unwrap().0;
            let f = self
                .ne_feature(l.id, l.geometry.clone(), l.min_zoom, l.max_zoom, "lake")
                .attr("id", osm_id);
            out.push(FinishedFeature {
                source: self.shared.natural_earth_source.clone(),
                feature: f,
            });
        }
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        if features.len() > 1 {
            // Union overlapping polygons with equal attributes. Min area is the default 1 px²
            // (1/16 at the max zoom)
            let px = planetore_core::geom::PX;
            let min = if tile.z >= self.shared.max_zoom {
                1.0 / 16.0
            } else {
                1.0
            };
            merge_polygons(
                features,
                &PolygonMerge {
                    min_area: min * px * px,
                    min_hole_area: 0.0,
                },
            );
        }
    }
}
