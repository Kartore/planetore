//! park: national parks, nature reserves etc. and their name labels
//!
//! Source: planetiler-openmaptiles `layers/Park.java` (BSD-3-Clause),
//! OpenMapTiles `layers/park` (CC-BY 4.0)
//!
//! Polygons from z4 (class and names from z5). Named polygons also get a label point inside the
//! polygon. Larger areas get labels at lower zooms; the order within each 100 px grid cell becomes
//! rank.

use std::sync::Arc;

use planetore_core::measure::{area, point_on_surface};
use planetore_core::merge::{PolygonMerge, merge_polygons};
use planetore_core::{
    Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord, TileFeature,
    Value,
};

use super::{add_name_fields, register};
use crate::coalesce;
use crate::util::{
    FeatureExt, LabelGrid, names, names_without_translations, new_feature, non_empty, parse_bool,
    set_attr,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;
/// Label point buffer (large so that grid counts agree between neighboring tiles)
const LABEL_BUFFER: f64 = 256.0;
/// Earth's circumference (meters)
const EARTH_CIRCUMFERENCE: f64 = 40_075_016.685_578_49;
/// Areas (world coordinates) below this sort equally (about 1 px at z14)
const SMALLEST_PARK_WORLD_AREA: f64 = 1.0 / (1u64 << 52) as f64;
/// Number of area sort levels. Java's `1 << (SORT_KEY_BITS - 2) - 1` is `1 << 20` due to operator
/// precedence
const AREA_LEVELS: i64 = 1 << 20;

/// Area in world coordinates of a 70,000 m² square at the equator
fn world_area_for_70k_square_meters() -> f64 {
    (70_000f64.sqrt() / EARTH_CIRCUMFERENCE).powi(2)
}

/// protect_class → class
fn protect_class(v: &str) -> Option<&'static str> {
    Some(match v {
        "1a" | "3" | "5" => "conservation",
        "1b" => "wilderness_preserve",
        "2" => "national_park",
        "4" => "wildlife_refuge",
        "6" => "sustainable",
        _ => return None,
    })
}

/// Whether the feature would be in imposm3's osm_park_polygon table
fn in_table(f: &SourceFeature<'_>) -> bool {
    f.tag("leisure") == Some("nature_reserve")
        || matches!(
            f.tag("boundary"),
            Some("national_park" | "protected_area" | "aboriginal_lands")
        )
        || matches!(
            f.tag("historic"),
            Some("archaeological_site" | "battlefield" | "district")
        )
}

/// Park class
pub fn park_class<'a>(f: &SourceFeature<'a>) -> &'a str {
    let t = |k: &str| non_empty(f.tag(k));
    if parse_bool(f.tag("maritime")) {
        "marine"
    } else if f.tag("boundary") == Some("national_park") {
        "national_park"
    } else if f.tag("boundary") == Some("protected_area") {
        coalesce!(
            t("protected_area"),
            t("protect_class").and_then(protect_class),
            t("protection_title"),
            Some("protected_area")
        )
        .unwrap_or("protected_area")
    } else if f.tag("leisure") == Some("nature_reserve") {
        "nature_reserve"
    } else if f.tag("leisure") == Some("recreation_ground") {
        "recreation_ground"
    } else if t("historic").is_some() {
        "historic"
    } else {
        "nature_reserve"
    }
}

/// Min zoom of the label: SQL's `area > 70000*2^(20-zoom_level)` solved for the zoom
pub fn min_zoom_for_area(world_area: f64) -> u8 {
    let z = (20.0 - (world_area / world_area_for_70k_square_meters()).log2()).floor();
    if z.is_nan() {
        return 14;
    }
    z.clamp(5.0, 14.0) as u8
}

/// Label sort key (lower first): national parks, then those with wikipedia / wikidata, then by
/// larger area (matches Planetiler's SortKey.orderByTruesFirst().thenByTruesFirst().thenByLog())
pub fn label_sort_key(national_park: bool, wiki: bool, world_area: f64) -> i32 {
    let start = 1f64.ln();
    let end = SMALLEST_PARK_WORLD_AREA.ln();
    let v = world_area.clamp(SMALLEST_PARK_WORLD_AREA, 1.0).ln();
    let level = (((v - start) / (end - start)) * AREA_LEVELS as f64) as i64;
    let level = level.clamp(0, AREA_LEVELS - 1);
    let key = ((!national_park) as i64 * 2 + (!wiki) as i64) * AREA_LEVELS + level;
    key as i32
}

pub struct Park {
    id: LayerId,
    shared: Arc<Shared>,
}

impl Park {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "park",
            "The park layer contains large area features from OpenStreetMap tagged with \
             boundary=national_park, boundary=protected_area, or leisure=nature_reserve.",
            (4, 14),
            &[("class", "String"), ("rank", "Number")],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
        }
    }
}

impl OmtLayer for Park {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !f.can_be(GeometryType::Polygon) || !in_table(f) {
            return;
        }
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let class = park_class(f);
        let has_name = f.tag("name").is_some();
        let label = has_name.then(|| (area(&g), point_on_surface(&g)));

        let mut outline = new_feature(self.id, f, g)
            .buffer(BUFFER)
            .attr_from("class", class, 5)
            .min_pixel_size(2.0)
            .min_zoom(4);
        let Some((world_area, point)) = label else {
            out.push(outline);
            return;
        };
        // Polygons only get names without translations
        for (k, v) in names_without_translations(f) {
            outline = outline.attr_from(&k, v, 5);
        }
        out.push(outline);

        let Some(p) = point else {
            return;
        };
        let wiki = f.has_tag("wikipedia") || f.has_tag("wikidata");
        out.push(
            new_feature(self.id, f, Geometry::Point(vec![p]))
                .buffer(LABEL_BUFFER)
                .attr("class", class)
                .attrs(names(f, &self.shared))
                .sort_key(label_sort_key(class == "national_park", wiki, world_area))
                .min_zoom(min_zoom_for_area(world_area)),
        );
    }

    fn label_grid(&self) -> Option<LabelGrid> {
        // The grid only counts (for rank), it does not thin
        Some(LabelGrid {
            max_zoom: 14,
            size_px: 100.0,
            limit: |_| 0,
        })
    }

    fn postprocess(
        &self,
        tile: TileCoord,
        features: &mut Vec<TileFeature>,
        groups: &[Option<u64>],
    ) {
        // rank = order within the grid cell (features arrive in sort order)
        let mut counts: std::collections::HashMap<u64, i64> = std::collections::HashMap::new();
        for (f, g) in features.iter_mut().zip(groups) {
            if let Some(g) = g {
                let n = counts.entry(*g).or_default();
                *n += 1;
                set_attr(f, "rank", Value::Int(*n));
            }
        }
        if tile.z <= 4 {
            merge_polygons(
                features,
                &PolygonMerge {
                    min_area: 0.0,
                    min_hole_area: 0.0,
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::{ElementKind, ReadyGeometry};

    fn class(tags: &[(&str, &str)]) -> String {
        let g = ReadyGeometry(Geometry::Point(vec![[0.0, 0.0]]));
        let f = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags,
            geometry: &g,
        };
        park_class(&f).to_string()
    }

    #[test]
    fn classes() {
        assert_eq!(class(&[("boundary", "national_park")]), "national_park");
        assert_eq!(
            class(&[("boundary", "national_park"), ("maritime", "yes")]),
            "marine"
        );
        assert_eq!(
            class(&[("boundary", "protected_area"), ("protect_class", "1b")]),
            "wilderness_preserve"
        );
        assert_eq!(
            class(&[("boundary", "protected_area"), ("protect_class", "99")]),
            "protected_area"
        );
        assert_eq!(
            class(&[
                ("boundary", "protected_area"),
                ("protection_title", "鳥獣保護区")
            ]),
            "鳥獣保護区"
        );
        assert_eq!(class(&[("historic", "battlefield")]), "historic");
        assert_eq!(class(&[("boundary", "aboriginal_lands")]), "nature_reserve");
    }

    #[test]
    fn zoom_and_order() {
        let w = world_area_for_70k_square_meters();
        // A 70,000 m² park would start at z20 (clamped to z14); over 2^6 times that, z13
        assert_eq!(min_zoom_for_area(w), 14);
        assert_eq!(min_zoom_for_area(w * 60.0), 14);
        assert_eq!(min_zoom_for_area(w * 70.0), 13);
        assert_eq!(min_zoom_for_area(1.0), 5);
        assert!(label_sort_key(true, false, 1e-12) < label_sort_key(false, true, 1e-3));
        assert!(label_sort_key(false, true, 1e-12) < label_sort_key(false, false, 1e-3));
        assert!(label_sort_key(false, false, 1e-6) < label_sort_key(false, false, 1e-9));
    }
}
