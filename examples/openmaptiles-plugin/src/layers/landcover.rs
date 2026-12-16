//! landcover: land cover such as wood, grass, wetland, sand and ice
//!
//! Source: planetiler-openmaptiles `layers/Landcover.java` (BSD-3-Clause),
//! OpenMapTiles `layers/landcover` (CC-BY 4.0)
//!
//! Glaciers come from Natural Earth at low zooms; everything else from OSM, from z7. At z7-13,
//! polygons with few source vertices (small woods etc.) are merged with others having the same
//! attributes to reduce the number of tiny polygons.

use std::sync::Arc;

use planetore_core::merge::{PolygonMerge, merge_polygons};
use planetore_core::{
    Feature, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord, TileFeature, Value,
};

use super::register;
use crate::util::{FeatureExt, new_feature, remove_attr, set_attr};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;
const TEMP_NUM_POINTS: &str = "_numpoints";
const TEMP_GROUP: &str = "_group";

/// subclass -> class (FieldMappings.Class)
pub fn class_of(subclass: &str) -> Option<&'static str> {
    Some(match subclass {
        "farmland" | "farm" | "orchard" | "vineyard" | "plant_nursery" => "farmland",
        "glacier" | "ice_shelf" => "ice",
        "wood" | "forest" => "wood",
        "bare_rock" | "scree" => "rock",
        "fell" | "flowerbed" | "grassland" | "heath" | "scrub" | "shrubbery" | "tundra"
        | "grass" | "meadow" | "allotments" | "park" | "village_green" | "recreation_ground"
        | "garden" | "golf_course" => "grass",
        "wetland" | "bog" | "swamp" | "wet_meadow" | "marsh" | "reedbed" | "saltern"
        | "tidalflat" | "saltmarsh" | "mangrove" => "wetland",
        "beach" | "sand" | "dune" => "sand",
        _ => return None,
    })
}

/// imposm3's osm_landcover_polygon table: the matched tag value becomes the subclass
fn osm_subclass<'a>(f: &SourceFeature<'a>) -> Option<&'a str> {
    let checks: [(&str, &[&str]); 4] = [
        (
            "landuse",
            &[
                "allotments",
                "farm",
                "farmland",
                "orchard",
                "flowerbed",
                "plant_nursery",
                "vineyard",
                "grass",
                "grassland",
                "meadow",
                "forest",
                "village_green",
                "recreation_ground",
            ],
        ),
        (
            "natural",
            &[
                "wood",
                "wetland",
                "fell",
                "grassland",
                "heath",
                "scrub",
                "shrubbery",
                "tundra",
                "glacier",
                "bare_rock",
                "scree",
                "beach",
                "sand",
                "dune",
            ],
        ),
        ("leisure", &["park", "garden", "golf_course"]),
        (
            "wetland",
            &[
                "bog",
                "swamp",
                "wet_meadow",
                "marsh",
                "reedbed",
                "saltern",
                "tidalflat",
                "saltmarsh",
                "mangrove",
            ],
        ),
    ];
    checks.iter().find_map(|(k, values)| {
        let v = f.tag(k)?;
        values.contains(&v).then_some(v)
    })
}

pub struct Landcover {
    id: LayerId,
}

impl Landcover {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "landcover",
            "Landcover is used to describe the physical material at the surface of the earth.",
            (0, 14),
            &[("class", "String"), ("subclass", "String")],
            shared.max_zoom,
        );
        Self { id }
    }
}

impl OmtLayer for Landcover {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let (subclass, min, max) = match table {
            "ne_110m_glaciated_areas" => ("glacier", 0, 1),
            "ne_50m_glaciated_areas" => ("glacier", 2, 4),
            "ne_10m_glaciated_areas" => ("glacier", 5, 6),
            "ne_50m_antarctic_ice_shelves_polys" => ("ice_shelf", 2, 4),
            "ne_10m_antarctic_ice_shelves_polys" => ("ice_shelf", 5, 6),
            _ => return,
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .attr("class", class_of(subclass))
                .attr("subclass", subclass)
                .zoom_range(min, max),
        );
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !f.can_be(GeometryType::Polygon) {
            return;
        }
        let Some(subclass) = osm_subclass(f) else {
            return;
        };
        let Some(class) = class_of(subclass) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .min_pixel_size_thresholds(&[(13, 8.0), (10, 4.0), (9, 2.0)])
                // Coarser than the default 0.1 to shrink heavy z7-10 tiles
                .tolerance_up_to(10, 0.25)
                .attr("class", class)
                .attr("subclass", subclass)
                .num_points_attr(TEMP_NUM_POINTS)
                .min_zoom(7),
        );
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        let z = tile.z;
        if !(7..=13).contains(&z) {
            return;
        }
        // Merging only joins polygons with identical attributes, so a temporary attribute
        // splits them into merge groups
        let mut keep = Vec::new();
        let mut to_merge = Vec::new();
        for mut f in features.drain(..) {
            let n = remove_attr(&mut f, TEMP_NUM_POINTS);
            let wood = matches!(
                crate::util::attr_str(&f, "subclass"),
                Some("wood" | "forest")
            );
            let Some(Value::Int(n)) = n else {
                keep.push(f);
                continue;
            };
            if z >= 10 {
                if wood && n < 300 {
                    set_attr(&mut f, TEMP_GROUP, Value::String("<300".into()));
                    to_merge.push(f);
                } else {
                    keep.push(f);
                }
            } else if z >= 8 {
                if wood {
                    let g = if n < 300 { "<300" } else { ">300" };
                    set_attr(&mut f, TEMP_GROUP, Value::String(g.into()));
                    to_merge.push(f);
                } else {
                    keep.push(f);
                }
            } else {
                to_merge.push(f);
            }
        }
        let px = planetore_core::geom::PX;
        merge_polygons(
            &mut to_merge,
            &PolygonMerge {
                min_area: 4.0 * px * px,
                min_hole_area: 0.0,
            },
        );
        keep.extend(to_merge);
        *features = keep;
    }
}
