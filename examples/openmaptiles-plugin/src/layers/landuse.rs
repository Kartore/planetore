//! landuse: land use such as residential, commercial, schools and cemeteries
//!
//! Source: planetiler-openmaptiles `layers/Landuse.java` (BSD-3-Clause),
//! OpenMapTiles `layers/landuse` (CC-BY 4.0)
//!
//! z4-5 emit Natural Earth urban areas (ne_50m_urban_areas) as residential.
//! OSM residential and similar districts start at z6, everything else at z9.
//! Residential has many small polygons, so post-processing combines them per tile.

use std::sync::Arc;

use planetore_core::{
    Feature, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord, TileFeature,
};

use super::register;
use crate::coalesce;
use crate::util::{
    FeatureExt, attr_str, merge_multi, merge_nearby_polygons, new_feature, non_empty,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;
const RESIDENTIAL: &str = "residential";

/// Whether the feature would be in imposm3's osm_landuse_polygon table
fn in_table(f: &SourceFeature<'_>) -> bool {
    let any = |k: &str, values: &[&str]| f.tag(k).is_some_and(|v| values.contains(&v));
    any(
        "landuse",
        &[
            "railway",
            "cemetery",
            "military",
            "quarry",
            "residential",
            "commercial",
            "industrial",
            "garages",
            "retail",
        ],
    ) || any(
        "amenity",
        &[
            "bus_station",
            "school",
            "university",
            "kindergarten",
            "college",
            "library",
            "hospital",
            "grave_yard",
        ],
    ) || any("leisure", &["stadium", "pitch", "playground", "track"])
        || any("tourism", &["theme_park", "zoo"])
        || any("place", &["suburb", "quarter", "neighbourhood"])
        || any("waterway", &["dam"])
}

/// class: the first value of landuse -> amenity -> leisure -> tourism -> place -> waterway.
/// An earlier column wins even if it is not the tag that matched the table (same as Java).
pub fn class_of<'a>(f: &SourceFeature<'a>) -> Option<&'a str> {
    let t = |k: &str| non_empty(f.tag(k));
    let class = coalesce!(
        t("landuse"),
        t("amenity"),
        t("leisure"),
        t("tourism"),
        t("place"),
        t("waterway")
    )?;
    Some(if class == "grave_yard" {
        "cemetery"
    } else {
        class
    })
}

/// District classes shown from z6 (others from z9)
fn is_z6_class(class: &str) -> bool {
    matches!(
        class,
        "residential" | "suburb" | "quarter" | "neighbourhood"
    )
}

pub struct Landuse {
    id: LayerId,
}

impl Landuse {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "landuse",
            "Landuse is used to describe use of land by humans. At lower zoom levels this is \
             from Natural Earth data for residential (urban) areas and at higher zoom levels \
             mostly OSM `landuse` tags.",
            (4, 14),
            &[("class", "String")],
            shared.max_zoom,
        );
        Self { id }
    }
}

impl OmtLayer for Landuse {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if table != "ne_50m_urban_areas" {
            return;
        }
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let scalerank = f
            .tag("scalerank")
            .and_then(|v| v.trim().parse::<f64>().ok());
        let min = if scalerank.is_some_and(|r| r <= 2.0) {
            4
        } else {
            5
        };
        out.push(
            Feature::new(self.id, f.feature_id(), g)
                .buffer(BUFFER)
                .attr("class", RESIDENTIAL)
                .zoom_range(min, 5),
        );
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if !f.can_be(GeometryType::Polygon) || !in_table(f) {
            return;
        }
        let Some(class) = class_of(f) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let mut feature = new_feature(self.id, f, g)
            .buffer(BUFFER)
            .attr("class", class)
            .min_zoom(if is_z6_class(class) { 6 } else { 9 });
        feature = if class == RESIDENTIAL {
            // Keep small polygons; post-processing merges them
            feature.min_pixel_size(0.1).tolerance(0.25)
        } else {
            feature.min_pixel_size_thresholds(&[(6, 1.0), (7, 2.0), (13, 4.0)])
        };
        out.push(feature);
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        let (mut residential, rest): (Vec<_>, Vec<_>) = features
            .drain(..)
            .partition(|f| attr_str(f, "class") == Some(RESIDENTIAL));
        if tile.z <= 12 {
            // Merge nearby polygons; the buffer (px) is larger where NE (z5) hands over to OSM (z6)
            let px = planetore_core::geom::PX;
            let dist = match tile.z {
                ..=5 => 0.1,
                6 => 0.5,
                7 => 0.25,
                8 => 0.125,
                _ => 0.1,
            };
            merge_nearby_polygons(&mut residential, px * px, px * px, dist * px);
        } else {
            // z13-14: combine into one multipolygon without merging (shrinks heavy tiles)
            merge_multi(&mut residential, GeometryType::Polygon);
        }
        *features = rest;
        features.extend(residential);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::{ElementKind, Geometry, ReadyGeometry};

    fn class(tags: &[(&str, &str)]) -> Option<String> {
        let g = ReadyGeometry(Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 0.0],
        ]]]));
        let f = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags,
            geometry: &g,
        };
        in_table(&f)
            .then(|| class_of(&f))
            .flatten()
            .map(str::to_string)
    }

    #[test]
    fn classes() {
        assert_eq!(
            class(&[("landuse", "residential")]).as_deref(),
            Some("residential")
        );
        assert_eq!(
            class(&[("amenity", "grave_yard")]).as_deref(),
            Some("cemetery")
        );
        // Even when amenity matched the table, a landuse value becomes the class
        assert_eq!(
            class(&[("amenity", "school"), ("landuse", "grass")]).as_deref(),
            Some("grass")
        );
        assert_eq!(class(&[("place", "suburb")]).as_deref(), Some("suburb"));
        assert_eq!(class(&[("landuse", "grass")]), None);
        assert!(is_z6_class("neighbourhood") && !is_z6_class("school"));
    }
}
