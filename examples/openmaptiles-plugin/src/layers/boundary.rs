//! boundary: country, state and municipal boundary lines
//!
//! Source: planetiler-openmaptiles `layers/Boundary.java` (BSD-3-Clause),
//! OpenMapTiles `layers/boundary` (CC-BY 4.0)
//!
//! Low zooms (z0-4) use Natural Earth lines; from z4, OSM boundary=administrative relations.
//! 1. The first OSM pass collects admin_level etc. of the relations
//! 2. Member ways (untagged ones included) are emitted with the lowest admin_level of their relations
//! 3. Ways belonging to country relations (with ISO3166-1:alpha3) are held back; after OSM is read,
//!    country polygons are assembled and the ways are emitted with left/right countries
//!    (adm0_l / adm0_r)

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use planetore_core::geom::{PX, Point};
use planetore_core::measure::{IndexedRings, assemble_rings, line_sides};
use planetore_core::merge::merge_lines_loop;
use planetore_core::{
    ElementKind, Feature, FinishedFeature, Geometry, GeometryType, LayerId, LayerRegistry,
    RelationInfo, SourceFeature, TileCoord, TileFeature, feature_id,
};

use super::{add_name_fields, register};
use crate::util::{FeatureExt, meters_to_world, names, ne_tag, new_feature, parse_bool};
use crate::{OmtLayer, Role, Shared};

const BUFFER: f64 = 4.0;
/// Offset from the line of the points used to find the left/right country (10 m)
fn country_test_offset() -> f64 {
    meters_to_world(10.0)
}
const COUNTRY_KE: &str = "Kenya";
const COUNTRY_SS: &str = "South Sudan";

/// Relation info collected in the first pass
#[derive(Debug, Clone)]
struct BoundaryRelation {
    id: i64,
    admin_level: i64,
    disputed: bool,
    name: Option<String>,
    claimed_by: Option<String>,
}

#[derive(Default)]
struct Relations {
    rels: Vec<BoundaryRelation>,
    /// Way ID -> relations it belongs to (indices into `rels`)
    by_way: planetore_core::fasthash::HashMap<i64, Vec<u32>>,
    /// Relation ID -> ISO3166-1:alpha3
    region_names: HashMap<i64, String>,
}

/// A way belonging to a country relation (emitted after OSM is fully read)
struct Component {
    way_id: i64,
    admin_level: i64,
    disputed: bool,
    maritime: bool,
    min_zoom: u8,
    line: Vec<Point>,
    regions: Vec<i64>,
    claimed_by: Option<String>,
    name: Option<String>,
}

#[derive(Default)]
struct Countries {
    components: Vec<Component>,
    /// Country relation ID -> member way lines (assembled into polygons)
    region_lines: HashMap<i64, Vec<Vec<Point>>>,
}

pub struct Boundary {
    id: LayerId,
    shared: Arc<Shared>,
    /// Boundary relations collected in the first pass
    building: Mutex<Relations>,
    /// Read-only from the second pass on, so moved here for lock-free lookup (every way looks it
    /// up, so even RwLock reads would contend between threads)
    relations: OnceLock<Relations>,
    countries: Mutex<Countries>,
}

/// Whether the boundary is disputed
fn is_disputed<'a>(get: impl Fn(&str) -> Option<&'a str>) -> bool {
    parse_bool(get("disputed"))
        || parse_bool(get("dispute"))
        || get("border_status") == Some("dispute")
        || get("disputed_by").is_some()
        || get("claimed_by").is_some()
}

/// disputed_name: removes " at ", whitespace and "Extentof"
fn edit_name(name: Option<&str>) -> Option<String> {
    name.map(|n| {
        n.replace(" at ", "")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .replace("Extentof", "")
    })
}

/// Rounds to an integer (Planetiler's `Parse.parseRoundInt`)
fn parse_round_int(v: Option<&str>) -> Option<i64> {
    let f: f64 = v?.trim().parse().ok()?;
    f.is_finite().then(|| f.round() as i64)
}

/// Min zoom of OSM boundary lines. `osm_only`: use only OSM even at low zooms
/// (`boundary_osm_only`)
fn osm_min_zoom(admin_level: i64, maritime: bool, osm_only: bool) -> u8 {
    let mut z = if maritime && admin_level == 2 {
        4
    } else if admin_level <= 4 {
        5
    } else if admin_level <= 6 {
        9
    } else if admin_level <= 8 {
        11
    } else {
        12
    };
    if osm_only && admin_level <= 4 {
        z = if admin_level == 2 {
            if maritime { 4 } else { 0 }
        } else {
            1
        };
    }
    z
}

/// Natural Earth table -> (admin_level, min zoom, max zoom)
fn ne_info(table: &str, f: &SourceFeature<'_>, disputed: bool) -> Option<(i64, u8, u8)> {
    match table {
        "ne_110m_admin_0_boundary_lines_land" => Some((2, 0, 0)),
        "ne_50m_admin_0_boundary_lines_land" => Some((2, 1, 3)),
        "ne_10m_admin_0_boundary_lines_land" => {
            let mut ss_ke = false;
            if disputed {
                let left = ne_tag(f, "adm0_left");
                let right = ne_tag(f, "adm0_right");
                if left == Some(COUNTRY_SS) {
                    ss_ke = right == Some(COUNTRY_KE);
                } else if left == Some(COUNTRY_KE) {
                    ss_ke = right == Some(COUNTRY_SS);
                }
            }
            if ss_ke {
                Some((2, 1, 4))
            } else if ne_tag(f, "featurecla") == Some("Lease limit") {
                None
            } else {
                Some((2, 4, 4))
            }
        }
        "ne_10m_admin_1_states_provinces_lines" => {
            let min_zoom: Option<f64> = ne_tag(f, "min_zoom").and_then(|v| v.trim().parse().ok());
            match min_zoom {
                Some(z) if z <= 7.0 => Some((4, 1, 4)),
                Some(z) if z <= 7.7 => Some((4, 4, 4)),
                _ => None,
            }
        }
        _ => None,
    }
}

impl Boundary {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "boundary",
            "Contains administrative boundaries as linestrings and aboriginal lands as polygons.",
            (0, 14),
            &[
                ("class", "String"),
                ("name", "String"),
                ("admin_level", "Number"),
                ("adm0_l", "String"),
                ("adm0_r", "String"),
                ("disputed", "Number"),
                ("disputed_name", "String"),
                ("claimed_by", "String"),
                ("maritime", "Number"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            building: Mutex::new(Relations::default()),
            relations: OnceLock::new(),
            countries: Mutex::new(Countries::default()),
        }
    }

    fn relations(&self) -> &Relations {
        self.relations
            .get_or_init(|| std::mem::take(&mut *self.building.lock().unwrap()))
    }

    /// A boundary way (member of a boundary=administrative relation)
    fn process_way(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let rels = self.relations();
        let Some(idx) = rels.by_way.get(&f.id) else {
            return;
        };
        // Planetiler visits relations in read order (by ID); they were collected in parallel, so
        // sort by ID again
        let mut infos: Vec<&BoundaryRelation> =
            idx.iter().map(|&i| &rels.rels[i as usize]).collect();
        infos.sort_by_key(|r| r.id);
        let mut min_level = i64::MAX;
        let mut disputed_name: Option<&str> = None;
        let mut claimed_by: Option<&str> = None;
        let mut region_ids: Vec<i64> = Vec::new();
        let mut disputed = false;
        // Use the lowest admin_level among the way's boundaries; disputed if any of them is
        for rel in &infos {
            disputed |= rel.disputed;
            min_level = min_level.min(rel.admin_level);
            if rel.disputed {
                disputed_name = disputed_name.or(rel.name.as_deref());
                claimed_by = claimed_by.or(rel.claimed_by.as_deref());
            }
            if min_level == 2
                && rels.region_names.contains_key(&rel.id)
                && !region_ids.contains(&rel.id)
            {
                region_ids.push(rel.id);
            }
        }
        if min_level > 10 {
            return;
        }
        let way_disputed = is_disputed(|k| f.tag(k));
        disputed |= way_disputed;
        if way_disputed {
            disputed_name = disputed_name.or(f.tag("name"));
            claimed_by = claimed_by.or(f.tag("claimed_by"));
        }
        let maritime = parse_bool(f.tag("maritime"))
            || f.tag("natural") == Some("coastline")
            || f.tag("boundary_type") == Some("maritime");
        let min_zoom = osm_min_zoom(min_level, maritime, self.shared.options.boundary_osm_only);
        let Some(Geometry::Line(mut lines)) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        // Left/right countries (Planetiler's `boundary_country_names`)
        if self.shared.options.boundary_country_names && !region_ids.is_empty() {
            // Emitted later, once the left/right countries are known
            let Some(line) = lines.pop().filter(|l| l.len() >= 2) else {
                return;
            };
            let level2: Vec<i64> = infos
                .iter()
                .filter(|r| r.admin_level <= 2)
                .map(|r| r.id)
                .collect();
            let mut c = self.countries.lock().unwrap();
            for r in level2 {
                c.region_lines.entry(r).or_default().push(line.clone());
            }
            c.components.push(Component {
                way_id: f.id,
                admin_level: min_level,
                disputed,
                maritime,
                min_zoom,
                line,
                regions: region_ids,
                claimed_by: claimed_by.map(str::to_string),
                name: disputed_name.map(str::to_string),
            });
            return;
        }
        out.push(
            new_feature(self.id, f, Geometry::Line(lines))
                .buffer(BUFFER)
                .attr("admin_level", min_level)
                .attr("disputed", disputed as i64)
                .attr("maritime", maritime as i64)
                .min_pixel_size(0.0)
                .min_zoom(min_zoom)
                .attr("claimed_by", claimed_by)
                .attr("disputed_name", edit_name(disputed_name)),
        );
    }
}

impl OmtLayer for Boundary {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        // Use only OSM even at low zooms (Planetiler's `boundary_osm_only`)
        if self.shared.options.boundary_osm_only {
            return;
        }
        let disputed = ne_tag(f, "featurecla").is_some_and(|v| v.starts_with("Disputed"));
        let Some((level, min, max)) = ne_info(table, f, disputed) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        out.push(
            Feature::new(self.id, f.feature_id(), g)
                .buffer(BUFFER)
                .zoom_range(min, max)
                .min_pixel_size(0.0)
                .attr("admin_level", level)
                .attr("maritime", 0i64)
                .attr("disputed", disputed as i64),
        );
    }

    fn wants_relations(&self) -> bool {
        true
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        let get = |k: &str| rel.tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        if get("type") != Some("boundary")
            || get("admin_level").is_none()
            || get("boundary") != Some("administrative")
        {
            return;
        }
        let Some(level) = parse_round_int(get("admin_level")) else {
            return;
        };
        if !(2..=10).contains(&level) {
            return;
        }
        let disputed = is_disputed(get);
        let code = get("ISO3166-1:alpha3");
        let info = BoundaryRelation {
            id: rel.id,
            admin_level: level,
            disputed,
            name: get("name").map(str::to_string),
            claimed_by: if disputed {
                get("claimed_by").map(str::to_string)
            } else {
                None
            },
        };
        let mut rels = self.building.lock().unwrap();
        if let Some(c) = code {
            rels.region_names.insert(rel.id, c.to_string());
        }
        let i = rels.rels.len() as u32;
        rels.rels.push(info);
        for m in rel.members {
            if m.kind == ElementKind::Way {
                let v = rels.by_way.entry(m.id).or_default();
                if !v.contains(&i) {
                    v.push(i);
                }
            }
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        // Indigenous lands (boundary=aboriginal_lands polygons)
        if f.tag("boundary") == Some("aboriginal_lands")
            && f.tag("type") == Some("boundary")
            && f.can_be(GeometryType::Polygon)
            && let Some(g) = f.geometry_as(GeometryType::Polygon)
        {
            out.push(
                new_feature(self.id, f, g)
                    .buffer(BUFFER)
                    .attrs(names(f, &self.shared))
                    .attr("class", f.tag("boundary"))
                    .min_pixel_size_up_to(13, 4.0)
                    .min_zoom(4),
            );
        }
        if f.kind == ElementKind::Way && f.can_be(GeometryType::Line) {
            self.process_way(f, out);
        }
    }

    fn finish_source(&self, source: &str, role: Role, out: &mut Vec<FinishedFeature>) {
        if role != Role::Osm {
            return;
        }
        let Countries {
            components,
            region_lines,
        } = std::mem::take(&mut *self.countries.lock().unwrap());
        let region_names = &self.relations().region_names;
        // Country polygons (sets of closed rings), indexed: every country border tests points
        // against them
        let polygons: HashMap<i64, IndexedRings> = region_lines
            .into_iter()
            .filter_map(|(id, lines)| {
                let rings = assemble_rings(lines);
                if rings.is_empty() {
                    log::debug!("boundary: cannot form a closed polygon for relation {id}");
                    None
                } else {
                    Some((id, IndexedRings::new(rings)))
                }
            })
            .collect();
        for c in components {
            let mut f = Feature::new(
                self.id,
                feature_id(ElementKind::Way, c.way_id),
                Geometry::Line(vec![c.line.clone()]),
            )
            .buffer(BUFFER)
            .attr("admin_level", c.admin_level)
            .attr("disputed", c.disputed as i64)
            .attr("maritime", c.maritime as i64)
            .attr("claimed_by", c.claimed_by.as_deref())
            .attr(
                "disputed_name",
                if c.disputed {
                    edit_name(c.name.as_deref())
                } else {
                    None
                },
            )
            .min_pixel_size(0.0)
            .min_zoom(c.min_zoom);
            if c.admin_level == 2 && !c.disputed {
                // Only undisputed country borders get left/right countries, from z5
                let (left, right) = bordering_regions(&polygons, &c.regions, &c.line);
                f = f
                    .attr_from(
                        "adm0_l",
                        left.and_then(|id| region_names.get(&id))
                            .map(String::as_str),
                        5,
                    )
                    .attr_from(
                        "adm0_r",
                        right
                            .and_then(|id| region_names.get(&id))
                            .map(String::as_str),
                        5,
                    );
            }
            out.push(FinishedFeature {
                source: source.to_string(),
                feature: f,
            });
        }
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        // Merge lines with identical attributes; only drop those shorter than 1/16 px
        let tolerance = if tile.z >= self.shared.max_zoom {
            0.0625
        } else {
            0.1
        };
        merge_lines_loop(features, |_| 0.0625 * PX, tolerance * PX, BUFFER * PX);
    }
}

/// Countries (relation IDs) on the left and right of a line
fn bordering_regions(
    polygons: &HashMap<i64, IndexedRings>,
    regions: &[i64],
    line: &[Point],
) -> (Option<i64>, Option<i64>) {
    let valid: Vec<(i64, &IndexedRings)> = regions
        .iter()
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .filter_map(|r| polygons.get(&r).map(|g| (r, g)))
        .collect();
    let (left, right) = line_sides(&valid, line, country_test_offset());
    if !valid.is_empty() && line.len() >= 2 && left.is_none() && right.is_none() {
        let ids: Vec<i64> = valid.iter().map(|v| v.0).collect();
        log::debug!("boundary: no left or right country for a border of {ids:?}");
    }
    (left, right)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_levels() {
        assert_eq!(edit_name(Some("Extent of Dokdo")).as_deref(), Some("Dokdo"));
        assert_eq!(
            edit_name(Some("Line at Demchok")).as_deref(),
            Some("LineDemchok")
        );
        assert_eq!(parse_round_int(Some("4")), Some(4));
        assert_eq!(parse_round_int(Some("x")), None);
        assert_eq!(osm_min_zoom(2, true, false), 4);
        assert_eq!(osm_min_zoom(2, false, false), 5);
        assert_eq!(osm_min_zoom(4, false, false), 5);
        assert_eq!(osm_min_zoom(6, false, false), 9);
        assert_eq!(osm_min_zoom(7, false, false), 11);
        assert_eq!(osm_min_zoom(10, false, false), 12);
        // boundary_osm_only: country borders from z0, states from z1
        assert_eq!(osm_min_zoom(2, false, true), 0);
        assert_eq!(osm_min_zoom(2, true, true), 4);
        assert_eq!(osm_min_zoom(4, false, true), 1);
        assert_eq!(osm_min_zoom(6, false, true), 9);
        assert!(is_disputed(|k| (k == "claimed_by").then_some("JP")));
        assert!(is_disputed(|k| (k == "border_status").then_some("dispute")));
        assert!(!is_disputed(|k| (k == "disputed").then_some("no")));
    }

    #[test]
    fn left_and_right() {
        // A square country made of two ways; check the sides of its bottom edge
        let a = [0.0, 0.0];
        let b = [1.0, 0.0];
        let c = [1.0, 1.0];
        let d = [0.0, 1.0];
        let rings = assemble_rings(vec![vec![a, b, c], vec![a, d, c]]);
        assert_eq!(rings.len(), 1);
        let mut polygons = HashMap::new();
        polygons.insert(7, IndexedRings::new(rings));
        // a -> b (y points down): the square is on the +y side of this line
        let (l, r) = bordering_regions(&polygons, &[7], &[a, b]);
        let inside_is_left =
            planetore_core::measure::point_along_offset(&[a, b], 0.5, -1e-3)[1] > 0.0;
        if inside_is_left {
            assert_eq!((l, r), (Some(7), None));
        } else {
            assert_eq!((l, r), (None, Some(7)));
        }
    }
}
