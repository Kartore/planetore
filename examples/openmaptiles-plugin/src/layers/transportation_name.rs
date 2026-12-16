//! transportation_name: names and refs of roads, ferries and aerialways (lines), and motorway
//! junctions (points)
//!
//! Source: planetiler-openmaptiles `layers/TransportationName.java` (BSD-3-Clause),
//! OpenMapTiles `layers/transportation_name` (CC-BY 4.0)
//!
//! Uses the same road classification, min zooms and route relations as transportation
//! ([`super::transportation`]), so names never appear at zooms where the road is hidden.
//! Name lines should be as long as possible, so features are not filtered by length; post-processing
//! merges them first and then drops lines too short for their name.
//!
//! The Java settings (transportation_name_brunnel / _size_for_shield / _limit_merge / _minor_refs)
//! are available under the same names in the plugin config (all default to false).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use planetore_core::geom::{PX, Point};
use planetore_core::measure::length;
use planetore_core::merge::merge_lines_loop;
use planetore_core::{
    ElementKind, Feature, FinishedFeature, Geometry, GeometryType, LayerId, LayerRegistry,
    RelationInfo, SourceFeature, TileCoord, TileFeature, Value, feature_id,
};

use super::transportation::{
    Highway, NEVER, Routes, aerialway_of, highway_class, highway_subclass, is_footway_or_steps,
    is_link, java_len, meters_to_px, tolerance_px, way_zorder,
};
use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, brunnel, min_zoom_for_length, names, new_feature, non_empty, parse_long,
    remove_attr,
};
use crate::{OmtLayer, Role, Shared};

const BUFFER: f64 = 8.0;
/// With `transportation_name_limit_merge`, temporary attributes that split merge groups; removed
/// after merging
const LINK_TEMP_KEY: &str = "__islink";
const RELATION_ID_TEMP_KEY: &str = "__relid";
/// Number of route_N_* fields registered in the metadata (features may carry any number)
const ROUTE_FIELDS: usize = 8;

/// Lines shorter than this (meters, MIN_LENGTH) are dropped after merging; the first entry with
/// zoom >= z applies
fn min_length_meters(z: u8) -> Option<f64> {
    Some(match z {
        0..=7 => 20_000.0,
        8 => 14_000.0,
        9 => 8_000.0,
        10 => 4_000.0,
        11 => 2_000.0,
        _ => return None,
    })
}

/// Lines shorter than this (px) are dropped after merging; from z12 the name length decides
fn min_length_px(z: u8) -> Option<f64> {
    min_length_meters(z).map(|m| meters_to_px(z, m))
}

/// Per-zoom buffer (setBufferPixelOverrides(MIN_LENGTH))
fn buffer_px(z: u8) -> f64 {
    min_length_px(z).unwrap_or(BUFFER)
}

/// Line length (px) needed to fit the name (getMinLengthForName): 6 px per character of name (or
/// ref). With `size_for_shield`, 6 px for lines with a ref.
fn min_length_for_name(attrs: &[(String, Value)], size_for_shield: bool) -> f64 {
    let get = |k: &str| {
        attrs
            .iter()
            .find(|(a, _)| a == k)
            .and_then(|(_, v)| v.as_str())
    };
    if size_for_shield && get("ref").is_some() {
        return 6.0;
    }
    match get("name").or(get("ref")) {
        Some(s) => java_len(s) as f64 * 6.0,
        None => f64::MAX,
    }
}

/// Class of road a motorway junction connects to (HighwayClass); higher ranks higher
fn junction_rank(highway: &str) -> u8 {
    match highway {
        "motorway" => 6,
        "trunk" => 5,
        "primary" => 4,
        "secondary" => 3,
        "tertiary" => 2,
        "unclassified" => 1,
        _ => 0,
    }
}

fn junction_highway(rank: u8) -> Option<&'static str> {
    Some(match rank {
        6 => "motorway",
        5 => "trunk",
        4 => "primary",
        3 => "secondary",
        2 => "tertiary",
        1 => "unclassified",
        _ => return None,
    })
}

/// A highway=motorway_junction node
struct Junction {
    id: i64,
    point: Point,
    names: Vec<(String, Value)>,
    ref_: Option<String>,
    layer: i64,
    z_order: i32,
    /// Highest class of connected road (junction_rank)
    rank: AtomicU8,
}

/// Coordinates -> junctions (nodes and way vertices have identical coordinate values, so the bit
/// patterns are used as keys)
type JunctionTable = HashMap<[u64; 2], Vec<Arc<Junction>>>;

fn point_key(p: Point) -> [u64; 2] {
    [p[0].to_bits(), p[1].to_bits()]
}

pub struct TransportationName {
    id: LayerId,
    shared: Arc<Shared>,
    routes: Arc<Routes>,
    /// Without the transportation layer, this layer does the route relation preprocessing
    feeds_routes: bool,
    /// Collected while reading nodes
    junctions_building: Mutex<JunctionTable>,
    /// Looked up while reading ways (moved on first lookup; in PBF, nodes precede ways)
    junctions: OnceLock<JunctionTable>,
}

impl TransportationName {
    pub fn new(
        shared: &Arc<Shared>,
        registry: &mut LayerRegistry,
        routes: Arc<Routes>,
        feeds_routes: bool,
    ) -> Self {
        let mut fields = vec![
            ("ref", "String"),
            ("ref_length", "Number"),
            ("network", "String"),
            ("class", "String"),
            ("subclass", "String"),
            ("brunnel", "String"),
            ("level", "Number"),
            ("layer", "Number"),
            ("indoor", "Number"),
        ];
        let route_fields: Vec<String> = (1..=ROUTE_FIELDS)
            .flat_map(|i| ["network", "ref", "name", "colour"].map(|k| format!("route_{i}_{k}")))
            .collect();
        fields.extend(route_fields.iter().map(|k| (k.as_str(), "String")));
        let id = register(
            registry,
            "transportation_name",
            "Names, refs and networks of roads, ferries, aerialways and paths, \
             and motorway junctions.",
            (6, 14),
            &fields,
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            routes,
            feeds_routes,
            junctions_building: Mutex::new(HashMap::new()),
            junctions: OnceLock::new(),
        }
    }

    fn junctions(&self) -> &JunctionTable {
        self.junctions
            .get_or_init(|| std::mem::take(&mut *self.junctions_building.lock().unwrap()))
    }

    /// Records highway=motorway_junction nodes (preprocessOsmNode)
    fn add_junction(&self, f: &SourceFeature<'_>) {
        let Some(Geometry::Point(ps)) = f.geometry_as(GeometryType::Point) else {
            return;
        };
        let Some(&p) = ps.first() else {
            return;
        };
        let j = Arc::new(Junction {
            id: f.id,
            point: p,
            names: names(f, &self.shared),
            ref_: f.tag("ref").map(str::to_string),
            layer: parse_long(f.tag("layer")).unwrap_or(0),
            z_order: way_zorder(f),
            rank: AtomicU8::new(0),
        });
        self.junctions_building
            .lock()
            .unwrap()
            .entry(point_key(p))
            .or_default()
            .push(j);
    }

    /// Marks junctions on the road's vertices with the road class (preprocessOsmWay)
    fn mark_junctions(&self, f: &SourceFeature<'_>, rank: u8) {
        let table = self.junctions();
        if table.is_empty() {
            return;
        }
        let g = f
            .geometry_as(GeometryType::Line)
            .or_else(|| f.geometry_as(GeometryType::Polygon));
        let mut visit = |p: &Point| {
            for j in table.get(&point_key(*p)).into_iter().flatten() {
                j.rank.fetch_max(rank, Ordering::Relaxed);
            }
        };
        match g {
            Some(Geometry::Line(ls)) => ls.iter().flatten().for_each(&mut visit),
            Some(Geometry::Polygon(ps)) => ps.iter().flatten().flatten().for_each(&mut visit),
            _ => {}
        }
    }

    /// Emits one feature per zoom range, since the buffer varies by zoom
    fn push_with_buffers(&self, f: Feature, out: &mut Vec<Feature>) {
        let (lo, hi) = (f.min_zoom, f.max_zoom.min(self.shared.max_zoom));
        let mut start = lo;
        for z in lo..=hi {
            if z == hi || buffer_px(z + 1) != buffer_px(z) {
                out.push(f.clone().zoom_range(start, z).buffer(buffer_px(z).max(0.0)));
                start = z + 1;
            }
        }
    }

    fn highway_line(&self, f: &SourceFeature<'_>, h: &Highway<'_>, out: &mut Vec<Feature>) {
        let Some(line) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        let relations = self.routes.route_relations(f.id, h, &line);
        let first_with_network = relations.iter().find(|r| r.network_type.is_some());
        let mut ref_ = h.ref_;
        if let Some(r) = first_with_network
            && !r.ref_.is_empty()
        {
            ref_ = Some(r.ref_.as_str());
        }
        // transportation_name_minor_refs: without a ref, use the ref of any route
        if non_empty(ref_).is_none() && self.shared.options.transportation_name_minor_refs {
            ref_ = relations
                .iter()
                .map(|r| r.ref_.as_str())
                .find(|r| !r.is_empty())
                .or(ref_);
        }
        let name = non_empty(h.name);
        let ref_ = non_empty(ref_);
        let highway = non_empty(h.highway);
        let class = highway_class(h.highway, None, h.construction, h.man_made);
        let (Some(highway), Some(class)) = (highway, class) else {
            return;
        };
        if h.is_area || (name.is_none() && ref_.is_none()) {
            return;
        }
        let base = class.replace("_construction", "");
        let mut min_zoom = match base.as_str() {
            "trunk" => 8,
            "motorway" => 6,
            _ if is_link(Some(highway)) => 13,
            _ => 12,
        };
        // No name before the zoom at which the road appears
        let (road_zoom, _) = self.routes.min_zoom_and_class(h, class, &relations, &line);
        min_zoom = min_zoom.max(road_zoom);
        if road_zoom == NEVER || min_zoom > self.shared.max_zoom {
            return;
        }
        let network = first_with_network
            .and_then(|r| r.network_type)
            .map(|n| n.name())
            .or(ref_.map(|_| "road"));
        let len = length(&line);
        let mut feature = new_feature(self.id, f, line)
            .attrs(names(f, &self.shared))
            .attr("ref", ref_)
            .attr("ref_length", ref_.map(|r| java_len(r) as i64))
            .attr("network", network)
            .attr("class", class)
            .attr("subclass", highway_subclass(class, None, Some(highway)))
            .min_pixel_size(0.0)
            .sort_key(h.z_order)
            .min_zoom(min_zoom);
        // route_1_*, route_2_*, ...: identical routes are listed once
        let mut seen = HashSet::new();
        for r in &relations {
            let key = format!(
                "{}={}={}={}",
                r.network.as_deref().unwrap_or("null"),
                r.ref_,
                r.name.as_deref().unwrap_or(""),
                r.colour.as_deref().unwrap_or("")
            );
            if seen.insert(key) {
                let p = format!("route_{}_", seen.len());
                feature = feature
                    .attr(&format!("{p}network"), r.network.as_deref())
                    .attr(&format!("{p}ref"), non_empty(Some(r.ref_.as_str())))
                    .attr(&format!("{p}name"), r.name.as_deref())
                    .attr(&format!("{p}colour"), r.colour.as_deref());
            }
        }
        let opts = &self.shared.options;
        if opts.transportation_name_brunnel {
            // OMT: no brunnel if the line is shorter than 2% of the tile width (3 px)
            feature = feature.attr_from(
                "brunnel",
                brunnel(h.is_bridge, h.is_tunnel, h.is_ford),
                min_zoom_for_length(len, 3.0, 14).clamp(4, 12),
            );
        }
        // Each direction is often a separate relation, so merge per relation and per ramp / non-ramp
        if opts.transportation_name_limit_merge {
            feature = feature
                .attr(LINK_TEMP_KEY, Some(is_link(Some(highway)) as i64))
                .attr(RELATION_ID_TEMP_KEY, first_with_network.map(|r| r.id));
        }
        if is_footway_or_steps(Some(highway)) {
            feature = feature
                .attr_from("layer", (h.layer != 0).then_some(h.layer), 12)
                .attr_from("level", parse_long(f.tag("level")), 12)
                .attr_from("indoor", h.indoor.then_some(1i64), 12);
        }
        self.push_with_buffers(feature, out);
    }

    /// Named aerialways and ferry routes
    fn named_line(
        &self,
        f: &SourceFeature<'_>,
        class: &str,
        subclass: Option<&str>,
    ) -> Option<Feature> {
        non_empty(f.tag("name"))?;
        let line = f.geometry_as(GeometryType::Line)?;
        Some(
            new_feature(self.id, f, line)
                .attrs(names(f, &self.shared))
                .attr("class", class)
                .attr("subclass", subclass)
                .min_pixel_size(0.0)
                .sort_key(way_zorder(f))
                .min_zoom(12),
        )
    }
}

impl OmtLayer for TransportationName {
    fn id(&self) -> LayerId {
        self.id
    }

    fn wants_relations(&self) -> bool {
        self.feeds_routes
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        if self.feeds_routes {
            self.routes.preprocess_relation(rel);
        }
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        if self.feeds_routes {
            self.routes.process_natural_earth(table, f);
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if f.tags.is_empty() {
            return;
        }
        if f.kind == ElementKind::Node {
            if f.tag("highway") == Some("motorway_junction") && f.can_be(GeometryType::Point) {
                self.add_junction(f);
            }
            return;
        }
        if f.kind == ElementKind::Way
            && let Some(hw) = f.tag("highway")
        {
            let rank = junction_rank(hw);
            if rank > 0 {
                self.mark_junctions(f, rank);
            }
        }
        if !f.can_be(GeometryType::Line) {
            return;
        }
        if let Some(h) = Highway::from_tags(f) {
            self.highway_line(f, &h, out);
        }
        if let Some(a) = aerialway_of(f)
            && let Some(feat) = self.named_line(f, "aerialway", Some(a))
        {
            self.push_with_buffers(feat, out);
        }
        if f.tag("route") == Some("ferry")
            && let Some(feat) = self.named_line(f, "ferry", None)
        {
            self.push_with_buffers(feat, out);
        }
    }

    /// After OSM is read, emits junctions connected to roads as points
    fn finish_source(&self, source: &str, role: Role, out: &mut Vec<FinishedFeature>) {
        if role != Role::Osm {
            return;
        }
        let mut all: Vec<&Arc<Junction>> = self.junctions().values().flatten().collect();
        all.sort_by_key(|j| j.id);
        for j in all {
            let Some(highway) = junction_highway(j.rank.load(Ordering::Relaxed)) else {
                continue;
            };
            let feature = Feature::new(
                self.id,
                feature_id(ElementKind::Node, j.id),
                Geometry::Point(vec![j.point]),
            )
            .buffer(BUFFER)
            .attrs(j.names.clone())
            .attr("ref", j.ref_.as_deref())
            .attr("ref_length", j.ref_.as_deref().map(|r| java_len(r) as i64))
            .attr("class", highway_class(Some(highway), None, None, None))
            .attr("subclass", "junction")
            .attr("layer", (j.layer != 0).then_some(j.layer))
            .sort_key(-j.z_order)
            .min_zoom(10);
            out.push(FinishedFeature {
                source: source.to_string(),
                feature,
            });
        }
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        let tolerance = tolerance_px(tile.z, self.shared.max_zoom) * PX;
        let min_length = min_length_px(tile.z);
        let z14 = tile.z >= 14;
        let opts = &self.shared.options;
        let shield = opts.transportation_name_size_for_shield;
        merge_lines_loop(
            features,
            |attrs| {
                if z14 {
                    0.0
                } else if let Some(px) = min_length {
                    px * PX
                } else {
                    min_length_for_name(attrs, shield) * PX
                }
            },
            tolerance,
            BUFFER * PX,
        );
        if opts.transportation_name_limit_merge {
            for f in features.iter_mut() {
                remove_attr(f, LINK_TEMP_KEY);
                remove_attr(f, RELATION_ID_TEMP_KEY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::attr_str;
    use planetore_core::TileGeometry;
    use planetore_core::geom::{EXTENT, IPoint};
    use planetore_core::merge::{join_lines_collapsed, remove_detail_outside_tile};

    fn line(id: u64, name: &str, pts: &[IPoint]) -> TileFeature {
        TileFeature {
            id,
            sort_key: id as i32,
            attrs: vec![("name".into(), Value::from(name))],
            geometry: TileGeometry::Line(vec![pts.to_vec()]),
        }
    }

    #[test]
    fn buffers_by_zoom() {
        assert_eq!(buffer_px(12), 8.0);
        assert!((buffer_px(6) - 8.177).abs() < 0.01);
        assert!((buffer_px(9) - 26.17).abs() < 0.01);
        assert_eq!(min_length_px(12), None);
        let r229 = [("ref".into(), Value::from("229"))];
        assert_eq!(min_length_for_name(&r229, false), 18.0);
        assert_eq!(min_length_for_name(&r229, true), 6.0);
        let named = [("name".into(), Value::from("国道"))];
        assert_eq!(min_length_for_name(&named, true), 12.0);
        assert_eq!(min_length_for_name(&[], false), f64::MAX);
    }

    #[test]
    fn merge_drops_short_names() {
        let mut fs = vec![
            line(1, "国道", &[[0, 0], [10, 0]]),
            line(2, "国道", &[[10, 0], [30, 0]]),
            // Different name, so not merged; dropped as too short (despite touching other lines)
            line(3, "道", &[[30, 0], [35, 0]]),
            TileFeature {
                id: 4,
                sort_key: 0,
                attrs: vec![],
                geometry: TileGeometry::Point(vec![[1, 1]]),
            },
        ];
        merge_lines_loop(&mut fs, |a| min_length_for_name(a, false), 0.0, 128.0);
        assert_eq!(fs.len(), 2);
        assert_eq!(attr_str(&fs[0], "name"), Some("国道"));
        // Collinear points are removed by simplification
        assert_eq!(
            fs[0].geometry,
            TileGeometry::Line(vec![vec![[0, 0], [30, 0]]])
        );
        assert_eq!(fs[1].id, 4);
    }

    #[test]
    fn collapsed_ends_are_joined() {
        // Ends of both carriageways collapsed into one point: join the pairs that continue straight
        let lines = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [20, 0]],
            vec![[20, 1], [10, 0]],
            vec![[10, 0], [0, 1]],
        ];
        let mut out = join_lines_collapsed(lines, 0);
        out.sort();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|l| l.len() == 3));
        // No join at crossings (only right-angle pairs) or three-way junctions
        let cross = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [10, 10]],
            vec![[10, 0], [10, -10]],
        ];
        assert_eq!(join_lines_collapsed(cross.clone(), 0).len(), 3);
        assert_eq!(join_lines_collapsed(cross, 1).len(), 3);
        // Plain pairs: joined even with opposite direction; rings work too
        let simple = vec![vec![[0, 0], [10, 0]], vec![[20, 0], [10, 0]]];
        assert_eq!(
            join_lines_collapsed(simple, 0),
            vec![vec![[0, 0], [10, 0], [20, 0]]]
        );
        let ring = vec![vec![[0, 0], [10, 0], [10, 10]], vec![[10, 10], [0, 0]]];
        assert_eq!(join_lines_collapsed(ring, 0)[0].len(), 4);
        // Ends rounded to adjacent points are joined too (snap = 1)
        let near = vec![vec![[0, 0], [10, 0]], vec![[11, 1], [20, 1]]];
        assert_eq!(join_lines_collapsed(near.clone(), 0).len(), 2);
        assert_eq!(
            join_lines_collapsed(near, 1),
            vec![vec![[0, 0], [10, 0], [11, 1], [20, 1]]]
        );
    }

    #[test]
    fn detail_outside_is_removed() {
        let e = EXTENT as i32;
        // in -> out -> out -> out -> in: the first and last segments outside are kept
        let l = vec![
            [10, 10],
            [-200, 10],
            [-300, 10],
            [-300, 500],
            [-200, 500],
            [10, 500],
        ];
        assert_eq!(
            remove_detail_outside_tile(&l, 128.0),
            vec![vec![[10, 10], [-200, 10]], vec![[-200, 500], [10, 500]]]
        );
        assert_eq!(remove_detail_outside_tile(&[[0, 0], [e, e]], 0.0).len(), 1);
        assert!(remove_detail_outside_tile(&[[-500, 0], [-400, 0]], 128.0).is_empty());
    }

    #[test]
    fn junction_classes() {
        assert_eq!(junction_rank("trunk"), 5);
        assert_eq!(junction_rank("motorway_link"), 0);
        assert_eq!(
            highway_class(junction_highway(1), None, None, None),
            Some("minor")
        );
    }
}
