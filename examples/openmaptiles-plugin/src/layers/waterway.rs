//! waterway: rivers, canals and other waterway lines
//!
//! Source: planetiler-openmaptiles `layers/Waterway.java` (BSD-3-Clause),
//! OpenMapTiles `layers/waterway` (CC-BY 4.0)
//!
//! - z3-5: Natural Earth rivers (ne_110m / ne_50m_rivers_lake_centerlines)
//! - z6-8: member ways of OSM river relations (named waterway=river); relations whose total
//!   length is too short are dropped in post-processing
//! - z9+: OSM river ways (named rivers from z9, others from z12-14 by type)
//!
//! At low zooms, lines with identical attributes (name) are merged before short ones are dropped.
//! So that lines reach beyond the tile before merging, z9-11 use a larger buffer, and parts far
//! from the tile are removed after merging.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use planetore_core::geom::PX;
use planetore_core::measure::length;
use planetore_core::merge::merge_lines_loop;
use planetore_core::{
    ElementKind, Feature, GeometryType, LayerId, LayerRegistry, RelationInfo, SourceFeature,
    TileCoord, TileFeature, Value,
};

use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, brunnel, meters_to_px, meters_to_world, names, names_from, new_feature, non_empty,
    parse_bool, remove_attr,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;
const TEMP_REL_ID: &str = "_relid";

/// Minimum line length per zoom (meters): relation length at z6-8, merged length at z9-11.
/// Also the buffer width at z9-11 (Java's MIN_PIXEL_LENGTHS)
fn min_length_meters(z: u8) -> Option<f64> {
    Some(match z {
        6 => 500_000.0,
        7 => 400_000.0,
        8 => 300_000.0,
        9 => 8_000.0,
        10 => 4_000.0,
        11 => 1_000.0,
        _ => return None,
    })
}

/// Min zoom per type (named rivers: 9)
fn class_min_zoom(waterway: &str) -> u8 {
    match waterway {
        "river" | "canal" => 12,
        "stream" | "drain" | "ditch" => 13,
        _ => 14,
    }
}

/// A river relation
struct RiverRelation {
    id: i64,
    names: Vec<(String, Value)>,
    /// Total length of member ways (world coordinates, f64 bits)
    length: AtomicU64,
}

impl RiverRelation {
    fn add_length(&self, len: f64) {
        let _ = self
            .length
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |b| {
                Some((f64::from_bits(b) + len).to_bits())
            });
    }
    fn length(&self) -> f64 {
        f64::from_bits(self.length.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
struct Relations {
    rels: Vec<Arc<RiverRelation>>,
    /// Way ID -> relations having the way as main stream (empty role or main_stream)
    ways: planetore_core::fasthash::HashMap<i64, Vec<Arc<RiverRelation>>>,
}

pub struct Waterway {
    id: LayerId,
    shared: Arc<Shared>,
    /// Collected in the first pass
    building: Mutex<Relations>,
    /// Moved from `building` at the start of the second pass (read-only afterwards, so lock-free)
    relations: OnceLock<Relations>,
    /// Relation ID -> relation (post-processing looks up lengths)
    by_id: OnceLock<HashMap<i64, Arc<RiverRelation>>>,
}

impl Waterway {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "waterway",
            "OpenStreetMap waterways for higher zoom levels (z9 and more) and Natural Earth rivers \
             and lake centerlines for low zoom levels (z3 - z8).",
            (0, 14),
            &[
                ("class", "String"),
                ("brunnel", "String"),
                ("intermittent", "Number"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            building: Mutex::new(Relations::default()),
            relations: OnceLock::new(),
            by_id: OnceLock::new(),
        }
    }

    fn relations(&self) -> &Relations {
        self.relations
            .get_or_init(|| std::mem::take(&mut *self.building.lock().unwrap()))
    }

    fn relation_length(&self, rel_id: i64) -> Option<f64> {
        let by_id = self.by_id.get_or_init(|| {
            self.relations()
                .rels
                .iter()
                .map(|r| (r.id, r.clone()))
                .collect()
        });
        by_id.get(&rel_id).map(|r| r.length())
    }

    /// z6-8: member ways of river relations
    fn process_relation_member(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if f.kind != ElementKind::Way || !f.can_be(GeometryType::Line) {
            return;
        }
        let rels = self.relations();
        if rels.ways.is_empty() {
            return;
        }
        let Some(members) = rels.ways.get(&f.id) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        let len = length(&g);
        for r in members {
            r.add_length(len);
            out.push(
                new_feature(self.id, f, g.clone())
                    .attr(TEMP_REL_ID, r.id)
                    .buffer(BUFFER)
                    .attr("class", "river")
                    .attrs(r.names.clone())
                    .zoom_range(6, 8)
                    .min_pixel_size(0.0),
            );
        }
    }
}

/// Merges lines with identical attributes, then drops lines shorter than `min_length` (extent
/// units) and removes parts far from the tile (Java's FeatureMerge.mergeLineStrings).
///
/// The core `merge_lines` keeps short lines connected at both ends, but Java drops by length only
/// (so stubs of tributaries near their confluence do not remain).
fn merge_and_drop_short(features: &mut Vec<TileFeature>, min_length: f64, tolerance: f64) {
    merge_lines_loop(features, |_| min_length, tolerance, BUFFER * PX);
}

impl OmtLayer for Waterway {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if f.tag("featurecla") != Some("River") {
            return;
        }
        let (min, max) = match table {
            "ne_110m_rivers_lake_centerlines" => (3, 3),
            "ne_50m_rivers_lake_centerlines" => (4, 5),
            _ => return,
        };
        let Some(g) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        out.push(
            Feature::new(self.id, f.feature_id(), g)
                .buffer(BUFFER)
                .attr("class", "river")
                .zoom_range(min, max),
        );
    }

    fn wants_relations(&self) -> bool {
        true
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        let tag = |k: &str| rel.tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        if tag("waterway") != Some("river") || non_empty(tag("name")).is_none() {
            return;
        }
        let r = Arc::new(RiverRelation {
            id: rel.id,
            names: names_from(|k| non_empty(tag(k)), rel.tags, &self.shared),
            length: AtomicU64::new(0f64.to_bits()),
        });
        let mut b = self.building.lock().unwrap();
        b.rels.push(r.clone());
        for m in rel.members {
            if m.kind == ElementKind::Way && (m.role.is_empty() || m.role == "main_stream") {
                let v = b.ways.entry(m.id).or_default();
                // Count a way only once even if it appears twice in the same relation
                if !v.iter().any(|x| x.id == r.id) {
                    v.push(r.clone());
                }
            }
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        self.process_relation_member(f, out);

        // z9+: osm_waterway_linestring table
        let Some(waterway) = f.tag("waterway") else {
            return;
        };
        if !matches!(waterway, "stream" | "river" | "canal" | "drain" | "ditch")
            || !f.can_be(GeometryType::Line)
        {
            return;
        }
        let Some(g) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        let important = waterway == "river" && non_empty(f.tag("name")).is_some();
        let min_zoom = if important {
            9
        } else {
            class_min_zoom(waterway)
        };
        let base = new_feature(self.id, f, g)
            .attr("class", waterway)
            .attrs(names(f, &self.shared))
            .attr_from(
                "brunnel",
                brunnel(
                    parse_bool(f.tag("bridge")),
                    parse_bool(f.tag("tunnel")),
                    false,
                ),
                12,
            )
            .attr_from("intermittent", parse_bool(f.tag("intermittent")) as i64, 12)
            // At low zooms, post-processing merges first and then drops by length
            .min_pixel_size_up_to(11, 0.0);
        // z9-11 have per-zoom buffers (Java's setBufferPixelOverrides), so emit per zoom range
        let max = self.shared.max_zoom;
        let mut z = min_zoom;
        while z <= max {
            let (buffer, hi) = match min_length_meters(z) {
                // z9 and z10 share the same width (px)
                Some(m) if z >= 9 => (meters_to_px(m, z), if z <= 10 { 10 } else { 11 }),
                _ => (BUFFER, max),
            };
            let hi = hi.min(max);
            out.push(base.clone().buffer(buffer).zoom_range(z, hi));
            z = hi + 1;
        }
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        let z = tile.z;
        let tolerance = 0.1 * PX;
        if (6..=8).contains(&z) {
            // Drop ways of river relations that are too short
            let min_len = meters_to_world(min_length_meters(z).unwrap_or(0.0));
            features.retain_mut(|f| match remove_attr(f, TEMP_REL_ID) {
                Some(Value::Int(rel)) => self.relation_length(rel).unwrap_or(0.0) >= min_len,
                _ => true,
            });
            merge_and_drop_short(features, PX, tolerance);
        } else if (9..=11).contains(&z) {
            let min_px = min_length_meters(z).map_or(0.0, |m| meters_to_px(m, z));
            merge_and_drop_short(features, min_px * PX, tolerance);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds() {
        // 8 km at z9 is about 26 px
        let px = meters_to_px(min_length_meters(9).unwrap(), 9);
        assert!((px - 26.17).abs() < 0.01, "{px}");
        assert_eq!(min_length_meters(12), None);
        assert_eq!(class_min_zoom("river"), 12);
        assert_eq!(class_min_zoom("ditch"), 13);
    }
}
