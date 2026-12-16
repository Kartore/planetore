//! aerodrome_label: airport labels
//!
//! Source: planetiler-openmaptiles `layers/AerodromeLabel.java` (BSD-3-Clause),
//! OpenMapTiles `layers/aerodrome_label` (CC-BY 4.0)
//!
//! aeroway=aerodrome points and polygons (polygons placed at the centroid). International airports
//! with an IATA code from z8, others from z10.

use std::sync::Arc;

use planetore_core::measure::centroid;
use planetore_core::{Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature};

use super::{add_name_fields, register};
use crate::util::{FeatureExt, elevation_attrs, names, new_feature, non_empty, parse_meters};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 64.0;

/// Whether the value matches any pattern; `%...%` is a substring match (Planetiler's matchAny
/// wildcard)
fn matches_any(v: Option<&str>, patterns: &[&str]) -> bool {
    let Some(v) = v else {
        return false;
    };
    patterns.iter().any(|p| match p.strip_prefix('%') {
        Some(inner) => v.contains(inner.strip_suffix('%').unwrap_or(inner)),
        None => v == *p,
    })
}

/// class (FieldMappings.Class; the first matching rule wins)
///
/// The Java mapping looks up the imposm3 column name `aerodrome_type` as a tag key, so OSM's
/// `aerodrome:type` is never read. We do the same to match the reference (Java) output.
pub fn class_of(f: &SourceFeature<'_>) -> &'static str {
    let aerodrome = f.tag("aerodrome");
    let ty = f.tag("aerodrome_type");
    if matches_any(aerodrome, &["international"]) || matches_any(ty, &["international"]) {
        "international"
    } else if matches_any(aerodrome, &["public"]) || matches_any(ty, &["%public%", "civil"]) {
        "public"
    } else if matches_any(aerodrome, &["regional"]) || matches_any(ty, &["regional"]) {
        "regional"
    } else if matches_any(aerodrome, &["military"])
        || matches_any(ty, &["%military%"])
        || matches_any(f.tag("military"), &["airfield"])
    {
        "military"
    } else if matches_any(aerodrome, &["private"]) || matches_any(ty, &["private"]) {
        "private"
    } else {
        "other"
    }
}

pub struct AerodromeLabel {
    id: LayerId,
    shared: Arc<Shared>,
}

impl AerodromeLabel {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "aerodrome_label",
            "Aerodrome labels",
            (8, 14),
            &[
                ("class", "String"),
                ("iata", "String"),
                ("icao", "String"),
                ("ele", "Number"),
                ("ele_ft", "Number"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
        }
    }
}

impl OmtLayer for AerodromeLabel {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if f.tag("aeroway") != Some("aerodrome") {
            return;
        }
        let g = if f.can_be(GeometryType::Point) {
            f.geometry_as(GeometryType::Point)
        } else if f.can_be(GeometryType::Polygon) {
            f.geometry_as(GeometryType::Polygon)
                .and_then(|g| centroid(&g))
                .map(|p| Geometry::Point(vec![p]))
        } else {
            None
        };
        let Some(g) = g else {
            return;
        };
        let class = class_of(f);
        let iata = non_empty(f.tag("iata"));
        let important = iata.is_some() && class == "international";
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .min_zoom(if important { 8 } else { 10 })
                .attrs(names(f, &self.shared))
                .attrs(
                    parse_meters(f.tag("ele"))
                        .map(elevation_attrs)
                        .unwrap_or_default(),
                )
                .attr("iata", iata)
                .attr("icao", non_empty(f.tag("icao")))
                .attr("class", class),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::{ElementKind, ReadyGeometry};

    fn class(tags: &[(&str, &str)]) -> &'static str {
        let g = ReadyGeometry(Geometry::Point(vec![[0.0, 0.0]]));
        let f = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Node,
            id: 1,
            tags,
            geometry: &g,
        };
        class_of(&f)
    }

    #[test]
    fn classes() {
        assert_eq!(class(&[("aerodrome", "international")]), "international");
        assert_eq!(class(&[("aerodrome_type", "joint public")]), "public");
        assert_eq!(class(&[("aerodrome_type", "civil")]), "public");
        assert_eq!(class(&[("military", "airfield")]), "military");
        assert_eq!(
            class(&[("aerodrome", "private"), ("military", "airfield")]),
            "military"
        );
        assert_eq!(class(&[("aerodrome:type", "public")]), "other");
        assert_eq!(class(&[]), "other");
    }
}
