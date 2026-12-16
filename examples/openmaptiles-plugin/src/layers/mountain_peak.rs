//! mountain_peak: peak, volcano and saddle points, ridge and cliff lines
//!
//! Source: planetiler-openmaptiles `layers/MountainPeak.java` (BSD-3-Clause),
//! OpenMapTiles `layers/mountain_peak` (CC-BY 4.0)
//!
//! Peaks are ordered by importance (has name / wikipedia) and elevation; up to z13 at most 5 are
//! kept per 100 px grid cell, and the order within the cell becomes rank. To keep ranks consistent
//! with neighboring tiles, points are emitted with a large buffer (100 px) for counting, and
//! post-processing removes those more than 64 px outside the tile.

use std::sync::{Arc, OnceLock};

use planetore_core::{
    Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord, TileFeature,
    TileGeometry,
};

use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, LabelGrid, elevation_attrs, inside_tile_buffer, names, new_feature, non_empty,
    parse_meters, point_in_polygon, rank_in_label_grid,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 64.0;
/// Emit buffer, large so that grid counts agree between neighboring tiles
const RENDER_BUFFER: f64 = 100.0;

pub struct MountainPeak {
    id: LayerId,
    shared: Arc<Shared>,
    /// United States extent (elevations customarily in feet; gets customary_ft)
    united_states: OnceLock<Geometry>,
}

/// Peak sort key (lower = first = more important). Name and wikipedia raise the priority; ties
/// go to the higher peak.
fn peak_sort_key(meters: Option<f64>, has_wikipedia: bool, has_name: bool) -> i32 {
    let v = meters.map_or(0, |m| m as i32)
        + if has_wikipedia { 10_000 } else { 0 }
        + if has_name { 10_000 } else { 0 };
    // Java's setSortKeyDescending
    -1 - v
}

/// Rank of ridges / cliffs (lower with name and wikipedia)
fn ridge_rank(has_wikipedia: bool, has_name: bool) -> i64 {
    3 - has_wikipedia as i64 - has_name as i64
}

impl MountainPeak {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "mountain_peak",
            "Natural peaks",
            (0, 14),
            &[
                ("class", "String"),
                ("ele", "Number"),
                ("ele_ft", "Number"),
                ("customary_ft", "Number"),
                ("rank", "Number"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            united_states: OnceLock::new(),
        }
    }

    fn in_area_using_feet(&self, g: &Geometry) -> bool {
        let (Some(us), Geometry::Point(ps)) = (self.united_states.get(), g) else {
            return false;
        };
        ps.iter().any(|p| point_in_polygon(*p, us))
    }
}

impl OmtLayer for MountainPeak {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        // The ne_10m_admin_0_countries Shapefile has uppercase column names
        if table == "ne_10m_admin_0_countries"
            && f.tag("iso_a2").or(f.tag("ISO_A2")) == Some("US")
            && let Some(g) = f.geometry_as(GeometryType::Polygon)
        {
            let _ = self.united_states.set(g);
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let Some(natural) = f.tag("natural") else {
            return;
        };
        let has_name = non_empty(f.tag("name")).is_some();
        let has_wikipedia = non_empty(f.tag("wikipedia")).is_some();
        match natural {
            // osm_peak_point table
            "peak" | "volcano" | "saddle" if f.can_be(GeometryType::Point) => {
                let meters = parse_meters(f.tag("ele"));
                if !(meters.is_some_and(|m| m.abs() < 10_000.0) || has_name) {
                    return;
                }
                let Some(g) = f.geometry_as(GeometryType::Point) else {
                    return;
                };
                let feet = self.in_area_using_feet(&g);
                out.push(
                    new_feature(self.id, f, g)
                        .attr("class", natural)
                        .attrs(names(f, &self.shared))
                        .attrs(meters.map(elevation_attrs).unwrap_or_default())
                        .sort_key(peak_sort_key(meters, has_wikipedia, has_name))
                        .min_zoom(7)
                        .buffer(RENDER_BUFFER)
                        .attr("customary_ft", feet.then_some(1i64)),
                );
            }
            // osm_mountain_linestring table
            "ridge" | "cliff" | "arete" if f.can_be(GeometryType::Line) => {
                let Some(g) = f.geometry_as(GeometryType::Line) else {
                    return;
                };
                let rank = ridge_rank(has_wikipedia, has_name);
                out.push(
                    new_feature(self.id, f, g)
                        .attr("class", natural)
                        .attr("rank", rank)
                        .attrs(names(f, &self.shared))
                        .sort_key(rank as i32)
                        .min_zoom(13)
                        .buffer(RENDER_BUFFER),
                );
            }
            _ => {}
        }
    }

    fn label_grid(&self) -> Option<LabelGrid> {
        Some(LabelGrid {
            max_zoom: 13,
            size_px: 100.0,
            limit: |_| 5,
        })
    }

    fn postprocess(&self, _: TileCoord, features: &mut Vec<TileFeature>, groups: &[Option<u64>]) {
        // Rank within the large buffer first, then drop points outside the regular buffer
        rank_in_label_grid(features, groups);
        features.retain(|f| match &f.geometry {
            TileGeometry::Point(ps) => ps.iter().all(|p| inside_tile_buffer(*p, BUFFER)),
            _ => true,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering() {
        // A named peak comes before a taller unnamed one
        let named = peak_sort_key(Some(500.0), false, true);
        let tall = peak_sort_key(Some(3000.0), false, false);
        assert!(named < tall);
        // Otherwise equal: the higher one comes first
        assert!(peak_sort_key(Some(2000.0), false, true) < named);
        assert_eq!(ridge_rank(true, true), 1);
        assert_eq!(ridge_rank(false, false), 3);
    }
}
