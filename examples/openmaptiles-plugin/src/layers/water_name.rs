//! water_name: names of oceans, bays, straits and lakes
//!
//! Source: planetiler-openmaptiles `layers/WaterName.java` (BSD-3-Clause),
//! OpenMapTiles `layers/water_name` (CC-BY 4.0)
//!
//! - Ocean / bay / strait points (OSM place=ocean/sea, natural=bay/strait nodes). Matched by name
//!   with Natural Earth marine regions (ne_10m_geography_marine_polys); if found, its scalerank
//!   becomes the min zoom
//! - Named water polygons (lakes, bays, seas): as a line if a lake centerline (osm-lakelines)
//!   exists, else as a point inside the polygon

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use planetore_core::measure::{area, point_on_surface};
use planetore_core::{Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature};

use super::water::is_water_polygon;
use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, distance_to, meters_to_world, min_zoom_for_source_size, names, new_feature,
    non_empty, parse_bool, parse_long,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 256.0;
const MINZOOM_BAY: u8 = 9;
const MINZOOM_LAKE: u8 = 3;
const MINZOOM_SEA_AND_OCEAN: u8 = 0;
/// Max distance for matching OSM points with Natural Earth marine regions (50 km)
const IMPORTANT_MARINE_REGIONS_JOIN_DISTANCE_M: f64 = 50_000.0;

/// A named Natural Earth marine region
struct MarineRegion {
    /// For duplicate names the smaller ID wins (independent of read order)
    id: i64,
    geometry: Geometry,
    scalerank: i64,
}

pub struct WaterName {
    id: LayerId,
    shared: Arc<Shared>,
    /// OSM ID -> lake centerline (lines with the same ID are combined)
    lake_centerlines: Mutex<HashMap<i64, Geometry>>,
    /// Lowercased name -> marine region (ordered map for prefix lookups)
    marine_regions: Mutex<BTreeMap<String, Arc<MarineRegion>>>,
}

/// Whether the feature would be in the osm_marine_point table
fn is_marine_point(f: &SourceFeature<'_>) -> bool {
    (matches!(f.tag("place"), Some("ocean" | "sea"))
        || matches!(f.tag("natural"), Some("bay" | "strait")))
        && non_empty(f.tag("name")).is_some()
        && f.can_be(GeometryType::Point)
}

/// Class of a polygon name and the min zoom for using the centerline
fn polygon_class(natural: Option<&str>, place: Option<&str>) -> (&'static str, u8) {
    if natural == Some("bay") {
        ("bay", MINZOOM_BAY)
    } else if place == Some("sea") {
        ("sea", MINZOOM_BAY)
    } else {
        ("lake", MINZOOM_LAKE)
    }
}

/// Min zoom of ocean / bay points (scalerank from Natural Earth, or OSM rank)
fn marine_min_zoom(place: Option<&str>, natural: Option<&str>, rank: Option<i64>) -> u8 {
    if place == Some("ocean") {
        0
    } else if let Some(r) = rank {
        r.clamp(0, 14) as u8
    } else if natural == Some("bay") {
        13
    } else {
        8
    }
}

impl WaterName {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "water_name",
            "Lake center lines for labelling lake bodies. This is based of the \
             [osm-lakelines](https://github.com/openmaptiles/osm-lakelines) project which derives \
             nice centerlines from OSM water bodies. Only the most important lakes contain labels.",
            (0, 14),
            &[("class", "String"), ("intermittent", "Number")],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            lake_centerlines: Mutex::new(HashMap::new()),
            marine_regions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Natural Earth marine region matching an OSM ocean / bay point (same name, within 50 km)
    fn important_marine_region(&self, f: &SourceFeature<'_>, p: [f64; 2]) -> Option<i64> {
        let regions = self.marine_regions.lock().unwrap();
        if regions.is_empty() {
            return None;
        }
        let name = f.tag("name").unwrap_or("").to_lowercase();
        let lower = |k: &str| f.tag(k).unwrap_or("").to_lowercase();
        let r = regions
            .get(&name)
            .or_else(|| regions.get(&lower("name:en")))
            .or_else(|| regions.get(&lower("name:es")))
            .or_else(|| {
                regions
                    .range(name.clone()..)
                    .next()
                    .filter(|(k, _)| k.starts_with(&name))
                    .map(|(_, v)| v)
            })?;
        (distance_to(p, &r.geometry) <= meters_to_world(IMPORTANT_MARINE_REGIONS_JOIN_DISTANCE_M))
            .then_some(r.scalerank)
    }

    fn base(&self, f: &SourceFeature<'_>, g: Geometry, class: &str, min_zoom: u8) -> Feature {
        new_feature(self.id, f, g)
            .attr("class", class)
            .buffer(BUFFER)
            .attrs(names(f, &self.shared))
            .attr("intermittent", parse_bool(f.tag("intermittent")) as i64)
            .min_zoom(min_zoom)
    }
}

impl OmtLayer for WaterName {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_lake_centerline(&self, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        let osm_id = parse_long(f.tag("OSM_ID").or(f.tag("osm_id"))).map_or(0, i64::abs);
        if osm_id == 0 {
            return;
        }
        let Some(Geometry::Line(mut g)) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        let mut lakes = self.lake_centerlines.lock().unwrap();
        match lakes.get_mut(&osm_id) {
            Some(Geometry::Line(old)) => {
                old.append(&mut g);
                // Deterministic order regardless of read order (which depends on threading)
                old.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            }
            _ => {
                lakes.insert(osm_id, Geometry::Line(g));
            }
        }
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        // Natural Earth marine regions are only used to look up zooms by name
        if table != "ne_10m_geography_marine_polys" {
            return;
        }
        let (Some(name), Some(scalerank)) = (f.tag("name"), parse_long(f.tag("scalerank"))) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let region = Arc::new(MarineRegion {
            id: f.id,
            geometry: g,
            scalerank,
        });
        let mut regions = self.marine_regions.lock().unwrap();
        match regions.get(&name.to_lowercase()) {
            Some(prev) if prev.id < region.id => {}
            _ => {
                regions.insert(name.to_lowercase(), region);
            }
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if is_marine_point(f) {
            let Some(g) = f.geometry_as(GeometryType::Point) else {
                return;
            };
            let Geometry::Point(ps) = &g else {
                return;
            };
            let Some(&p) = ps.first() else {
                return;
            };
            let class = non_empty(f.tag("natural")).or(non_empty(f.tag("place")));
            let rank = self
                .important_marine_region(f, p)
                .or_else(|| parse_long(f.tag("rank")));
            let min_zoom = marine_min_zoom(f.tag("place"), f.tag("natural"), rank);
            out.push(self.base(f, g, class.unwrap_or(""), min_zoom));
            return;
        }

        if !is_water_polygon(f) {
            return;
        }
        let Some(name) = non_empty(f.tag("name")) else {
            return;
        };
        if f.tag("leisure") == Some("swimming_pool") {
            return;
        }
        let place = f.tag("place");
        let (class, minzoom_cl) = polygon_class(f.tag("natural"), place);
        let centerline = self.lake_centerlines.lock().unwrap().get(&f.id).cloned();
        let has_centerline = centerline.is_some();
        if let Some(cl) = centerline {
            // Emit the lake centerline if present; lines too short for the name are hidden up to z13
            let px = 6.0 * name.encode_utf16().count() as f64;
            out.push(
                self.base(f, cl, class, minzoom_cl)
                    .min_pixel_size_up_to(13, px),
            );
        }
        let min_zoom = if matches!(place, Some("sea" | "ocean")) {
            MINZOOM_SEA_AND_OCEAN
        } else {
            MINZOOM_LAKE
        };
        if !has_centerline || min_zoom < minzoom_cl {
            // Without a centerline, a point inside the polygon; no point at zooms with a centerline
            let max_zoom = if has_centerline {
                minzoom_cl - 1
            } else {
                self.shared.max_zoom
            };
            let Some(poly) = f.geometry_as(GeometryType::Polygon) else {
                return;
            };
            let Some(p) = point_on_surface(&poly) else {
                return;
            };
            // From the zoom where the polygon is at least 1/4 of a tile (128 px a side); any size at z14
            let size_zoom = min_zoom_for_source_size(area(&poly).max(0.0).sqrt(), 128.0, 13);
            let min_zoom = min_zoom.max(size_zoom);
            if min_zoom <= max_zoom {
                out.push(
                    self.base(f, Geometry::Point(vec![p]), class, min_zoom)
                        .max_zoom(max_zoom),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_and_zooms() {
        assert_eq!(polygon_class(Some("bay"), None), ("bay", 9));
        assert_eq!(polygon_class(Some("water"), Some("sea")), ("sea", 9));
        assert_eq!(polygon_class(Some("water"), None), ("lake", 3));
        assert_eq!(marine_min_zoom(Some("ocean"), None, Some(5)), 0);
        assert_eq!(marine_min_zoom(Some("sea"), None, Some(3)), 3);
        assert_eq!(marine_min_zoom(None, Some("bay"), None), 13);
        assert_eq!(marine_min_zoom(None, Some("strait"), None), 8);
    }
}
