//! transportation: road, railway, ferry and aerialway lines, plus pedestrian areas, piers etc.
//!
//! Source: planetiler-openmaptiles `layers/Transportation.java` (BSD-3-Clause),
//! OpenMapTiles `layers/transportation` (CC-BY 4.0)
//!
//! Each road class (motorway / trunk / ... / path) has its own min zoom. Route relations
//! (route=road / hiking) containing each road are collected in the first OSM pass and used for
//! national networks (network) and for deciding which motorways / trunks appear at low zooms.
//! Names are emitted by the transportation_name layer ([`super::transportation_name`]), which
//! also uses this file's [`Routes`] and classification.
//!
//! Post-processing merges lines with identical attributes per tile (oneway roads only along their
//! direction).

use std::cmp::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use planetore_core::geom::PX;
use planetore_core::measure::{NearArea, length};
use planetore_core::merge::{join_directed_features, merge_lines_loop};
use planetore_core::{
    ElementKind, Feature, Geometry, GeometryType, LayerId, LayerRegistry, RelationInfo,
    SourceFeature, TileCoord, TileFeature, Value,
};

use super::{register, transportation_name};
use crate::util::{
    FeatureExt, brunnel, min_zoom_for_length, new_feature, non_empty, parse_bool, parse_direction,
    parse_long, set_attr,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 4.0;
/// Temporary attribute that keeps oneway roads from being merged (Java's LIMIT_MERGE_TAG)
const LIMIT_MERGE_TAG: &str = "_limit_merge";
/// Earth's circumference at the equator (meters, GeoUtils.WORLD_CIRCUMFERENCE_METERS)
const WORLD_CIRCUMFERENCE_METERS: f64 = 40_075_016.685_578_49;
/// Trunks shorter than this (world coordinates) appear from z5 and are classed motorway up to z5.
/// Java compares z0 pixels (metersToPixelAtEquator(0, 500)) with a world-coordinate length, so in
/// practice every trunk shorter than about 128 km at the equator qualifies. Kept as is to match Java.
const TRUNK_Z0_UPGRADE_LENGTH: f64 = 500.0 * 256.0 / WORLD_CIRCUMFERENCE_METERS;
/// Min zoom per road class (MINZOOMS; path / track are decided in [`Routes::min_zoom_and_class`])
const MINZOOMS: &[(&str, u8)] = &[
    ("path", 14),
    ("track", 14),
    ("service", 13),
    ("minor", 13),
    ("raceway", 12),
    ("tertiary", 11),
    ("busway", 11),
    ("bus_guideway", 11),
    ("secondary", 9),
    ("primary", 7),
    ("trunk", 6),
    ("motorway", 4),
];
/// Zoom meaning "never emit" (Java's Integer.MAX_VALUE)
pub const NEVER: u8 = u8::MAX;

/// Pixels at zoom z for `meters` at the equator (GeoUtils.metersToPixelAtEquator)
pub fn meters_to_px(z: u8, meters: f64) -> f64 {
    meters * 256.0 * (1u64 << z) as f64 / WORLD_CIRCUMFERENCE_METERS
}

/// Lines shorter than this (px) are dropped after merging in post-processing (MIN_LENGTH)
fn min_length_px(z: u8) -> f64 {
    let meters = match z {
        0..=4 => 1_000.0,
        5 => 500.0,
        6 => 100.0,
        7 => 50.0,
        _ => return 0.0,
    };
    meters_to_px(z, meters)
}

/// Planetiler's simplification tolerance (px, PlanetilerConfig.tolerance)
pub fn tolerance_px(z: u8, max_zoom: u8) -> f64 {
    if z >= max_zoom { 0.0625 } else { 0.1 }
}

/// Java's String.length() (UTF-16 code units)
pub fn java_len(s: &str) -> usize {
    s.encode_utf16().count()
}

// ---------------------------------------------------------------------------
// Line ordering (imposm3 wayzorder)

/// Sort order of line features (Planetiler's Parse.wayzorder, imposm3 wayzorder):
/// layer * 10 + road type rank (railways 7), -10 for tunnels, +10 for bridges
pub fn way_zorder(sf: &SourceFeature<'_>) -> i32 {
    let rank = match sf.tag("highway") {
        Some(
            "minor" | "road" | "unclassified" | "residential" | "tertiary_link" | "secondary_link"
            | "primary_link" | "trunk_link" | "motorway_link",
        ) => 3,
        Some("tertiary") => 4,
        Some("secondary") => 5,
        Some("primary") => 6,
        Some("trunk") => 8,
        Some("motorway") => 9,
        _ if sf.has_tag("railway") => 7,
        _ => 0,
    };
    let z = parse_long(sf.tag("layer")).unwrap_or(0).saturating_mul(10)
        + rank
        + if parse_bool(sf.tag("tunnel")) { -10 } else { 0 }
        + if parse_bool(sf.tag("bridge")) { 10 } else { 0 };
    if z.abs() < 10_000 { z as i32 } else { 0 }
}

// ---------------------------------------------------------------------------
// Route relations

/// Road network type (RouteNetwork). Declaration order is route priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RouteNetwork {
    UsInterstate,
    UsHighway,
    UsState,
    CaTranscanada,
    CaProvincialArterial,
    CaProvincial,
    GbMotorway,
    GbTrunk,
    GbPrimary,
    IeMotorway,
    IeNational,
    IeRegional,
    ERoad,
    ARoad,
}

impl RouteNetwork {
    /// Value of the `network` attribute
    pub fn name(self) -> &'static str {
        use RouteNetwork::*;
        match self {
            UsInterstate => "us-interstate",
            UsHighway => "us-highway",
            UsState => "us-state",
            CaTranscanada => "ca-transcanada",
            CaProvincialArterial => "ca-provincial-arterial",
            CaProvincial => "ca-provincial",
            GbMotorway => "gb-motorway",
            GbTrunk => "gb-trunk",
            GbPrimary => "gb-primary",
            IeMotorway => "ie-motorway",
            IeNational => "ie-national",
            IeRegional => "ie-regional",
            ERoad => "e-road",
            ARoad => "a-road",
        }
    }

    /// network of routes inferred from ref instead of relations (Great Britain, Ireland)
    fn network(self) -> Option<&'static str> {
        use RouteNetwork::*;
        Some(match self {
            GbMotorway => "omt-gb-motorway",
            GbTrunk => "omt-gb-trunk",
            GbPrimary => "omt-gb-primary",
            IeMotorway => "omt-ie-motorway",
            IeNational => "omt-ie-national",
            IeRegional => "omt-ie-regional",
            _ => return None,
        })
    }

    /// Networks whose trunks appear from z5 (Z5_TRUNK_BY_NETWORK)
    fn z5_trunk(self) -> bool {
        use RouteNetwork::*;
        matches!(
            self,
            CaTranscanada
                | CaProvincialArterial
                | UsInterstate
                | UsHighway
                | GbMotorway
                | GbTrunk
                | IeMotorway
                | IeNational
                | ERoad
                | ARoad
        )
    }

    /// Networks whose motorways start at z5 (Z5_MOTORWAYS_BY_NETWORK)
    fn z5_motorway(self) -> bool {
        matches!(self, RouteNetwork::GbTrunk | RouteNetwork::UsHighway)
    }
}

/// Route relation info used when processing roads (RouteRelation)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRelation {
    /// ref (empty if missing)
    pub ref_: String,
    pub network: Option<String>,
    pub name: Option<String>,
    pub colour: Option<String>,
    pub network_type: Option<RouteNetwork>,
    /// 1: international / national / regional hiking network, 2: local network or with colour /
    /// symbol, 3: others
    pub rank: i8,
    pub id: i64,
}

/// Route order: network type, network, ref length, ref (RELATION_ORDERING), then relation ID
fn relation_order(a: &RouteRelation, b: &RouteRelation) -> Ordering {
    let nt = |r: &RouteRelation| r.network_type.map_or(u32::MAX, |n| n as u32);
    nt(a)
        .cmp(&nt(b))
        .then_with(|| {
            a.network
                .as_deref()
                .unwrap_or("")
                .cmp(b.network.as_deref().unwrap_or(""))
        })
        .then_with(|| java_len(&a.ref_).cmp(&java_len(&b.ref_)))
        .then_with(|| a.ref_.cmp(&b.ref_))
        // Java breaks ties by relation read order (nondeterministic); we use the ID instead
        .then_with(|| a.id.cmp(&b.id))
}

/// Reads route=road / hiking relations (preprocessOsmRelation)
pub fn route_relation(id: i64, tags: &[(&str, &str)]) -> Option<RouteRelation> {
    let tag = |k: &str| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
    if !matches!(tag("route"), Some("road" | "hiking")) {
        return None;
    }
    let network = tag("network");
    let ref_ = tag("ref");
    let name = non_empty(tag("name"));
    let colour = non_empty(tag("colour")).or(non_empty(tag("ref:colour")));
    let network_type = network.and_then(|n| network_type(n, ref_));
    let rank = match network.unwrap_or("") {
        "iwn" | "nwn" | "rwn" => 1,
        "lwn" => 2,
        _ if tag("osmc:symbol").is_some() || tag("colour").is_some() => 2,
        _ => 3,
    };
    (network.is_some() || rank < 3).then(|| RouteRelation {
        ref_: ref_.unwrap_or("").to_string(),
        network: network.map(str::to_string),
        name: name.map(str::to_string),
        colour: colour.map(str::to_string),
        network_type,
        rank,
        id,
    })
}

/// Network type from the network tag (and ref); North America only (GB / Ireland use ref)
fn network_type(network: &str, ref_: Option<&str>) -> Option<RouteNetwork> {
    use RouteNetwork::*;
    let n: Vec<u16> = network.encode_utf16().collect();
    let r = ref_.unwrap_or("");
    let has_ref = ref_.is_some();
    Some(if network == "US:I" {
        UsInterstate
    } else if network == "US:US" {
        UsHighway
    } else if n.len() == 5 && network.starts_with("US:") {
        UsState
    } else if network.starts_with("CA:transcanada") {
        CaTranscanada
    } else if network == "CA:QC:A"
        || (network == "CA:MB:PTH" && r == "75")
        || (network == "CA:AB:primary" && matches!(r, "2" | "3" | "4"))
        || (network == "CA:BC" && matches!(r, "3" | "5" | "99"))
    {
        CaProvincialArterial
    } else if network == "CA:ON:primary" {
        if (has_ref && java_len(r) == 3 && r.starts_with('4')) || r == "QEW" {
            CaProvincialArterial
        } else {
            CaProvincial
        }
    } else if network.starts_with("CA:")
        && (n.len() == 5 || (n.len() >= 6 && n[5] == u16::from(b':')))
    {
        // SQL: LIKE 'CA:__' OR LIKE 'CA:__:%'
        CaProvincial
    } else {
        return None;
    })
}

/// British ref (M1, A1(M), ...): the matching prefix
fn gb_ref(r: &str) -> Option<&str> {
    let mut it = r.char_indices();
    let (_, c) = it.next()?;
    if !matches!(c, 'A' | 'B' | 'M') {
        return None;
    }
    let end = it
        .find(|(_, c)| !(c.is_ascii_digit() || matches!(c, 'A' | 'B' | 'M' | '(' | ')')))
        .map_or(r.len(), |(i, _)| i);
    (end > 1).then(|| &r[..end])
}

/// Irish ref (M50, N7, ...): the matching prefix
fn ie_ref(r: &str) -> Option<&str> {
    let mut it = r.char_indices();
    let (_, c) = it.next()?;
    if !matches!(c, 'M' | 'N' | 'R' | 'L') {
        return None;
    }
    let end = it
        .find(|(_, c)| !c.is_ascii_digit())
        .map_or(r.len(), |(i, _)| i);
    (end > 1).then(|| &r[..end])
}

type RouteTable = planetore_core::fasthash::HashMap<i64, Vec<Arc<RouteRelation>>>;

/// Route relation table plus the GB / Ireland extents; shared by transportation and
/// transportation_name
#[derive(Default)]
pub struct Routes {
    /// Collected in the first pass: way ID -> routes containing the way
    building: Mutex<RouteTable>,
    /// Read in the second pass (moved from `building` on first access; the second pass starts only
    /// after the first has finished)
    frozen: OnceLock<RouteTable>,
    great_britain: OnceLock<NearArea>,
    ireland: OnceLock<NearArea>,
    /// Emit unnamed path / track from z13 too (Planetiler's `transportation_z13_paths`)
    z13_paths: bool,
}

impl Routes {
    pub fn new(z13_paths: bool) -> Self {
        Self {
            z13_paths,
            ..Self::default()
        }
    }

    /// Relation preprocessing (first OSM pass)
    pub fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        let Some(r) = route_relation(rel.id, rel.tags) else {
            return;
        };
        let r = Arc::new(r);
        let mut table = self.building.lock().unwrap();
        for m in rel.members.iter().filter(|m| m.kind == ElementKind::Way) {
            let list = table.entry(m.id).or_default();
            if !list.iter().any(|x| Arc::ptr_eq(x, &r)) {
                list.push(r.clone());
            }
        }
    }

    fn table(&self) -> &RouteTable {
        self.frozen
            .get_or_init(|| std::mem::take(&mut *self.building.lock().unwrap()))
    }

    /// Keeps the extents of Great Britain and Ireland (buffered by 10 km) from Natural Earth
    /// country polygons
    pub fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>) {
        if table != "ne_10m_admin_0_countries" {
            return;
        }
        let slot = match f.tag("iso_a2") {
            Some("GB") => &self.great_britain,
            Some("IE") => &self.ireland,
            _ => return,
        };
        if let Some(g) = f.geometry_as(GeometryType::Polygon)
            && let Some(area) = NearArea::new(&g, meters_to_px(0, 10_000.0) / 256.0)
        {
            let _ = slot.set(area);
        }
    }

    /// Routes containing the road, deduplicated and in priority order (getRouteRelations).
    /// In Great Britain and Ireland they are inferred from ref instead of relations.
    pub fn route_relations(
        &self,
        way_id: i64,
        h: &Highway<'_>,
        line: &Geometry,
    ) -> Vec<Arc<RouteRelation>> {
        let mut out: Vec<Arc<RouteRelation>> = Vec::new();
        if let Some(list) = self.table().get(&way_id) {
            out.extend(list.iter().cloned());
        }
        if let Some(r) = h.ref_ {
            let highway = h.highway.unwrap_or("");
            if let Some(m) = gb_ref(r)
                && self.great_britain.get().is_some_and(|a| a.intersects(line))
            {
                let nt = match highway {
                    "motorway" => Some(RouteNetwork::GbMotorway),
                    "trunk" => Some(RouteNetwork::GbTrunk),
                    "primary" | "secondary" => Some(RouteNetwork::GbPrimary),
                    _ => None,
                };
                out.push(Arc::new(inferred_route(m, nt)));
            }
            if let Some(m) = ie_ref(r)
                && self.ireland.get().is_some_and(|a| a.intersects(line))
            {
                let nt = match highway {
                    "motorway" => RouteNetwork::IeMotorway,
                    "trunk" | "primary" => RouteNetwork::IeNational,
                    _ => RouteNetwork::IeRegional,
                };
                out.push(Arc::new(inferred_route(m, Some(nt))));
            }
        }
        out.sort_by(|a, b| relation_order(a, b));
        out
    }

    /// Min zoom of the road and the class override for z5 and below (getMinzoomAndClass).
    /// A zoom of [`NEVER`] means the road is not emitted.
    pub fn min_zoom_and_class(
        &self,
        h: &Highway<'_>,
        class: &str,
        relations: &[Arc<RouteRelation>],
        line: &Geometry,
    ) -> (u8, Option<String>) {
        let route_rank = relations.iter().map(|r| r.rank).fold(3, |a, b| a.min(b));
        let highway = h.highway.unwrap_or("");
        let mut class_override = None;
        let mut min_zoom = if h.man_made == Some("pier") {
            13
        } else if matches!(highway, "residential" | "unclassified") {
            12
        } else {
            let base = class.replace("_construction", "");
            match base.as_str() {
                "service" => {
                    if matches!(service(h.service), Some("parking_aisle" | "driveway")) {
                        14
                    } else {
                        13
                    }
                }
                "track" | "path" => {
                    if route_rank == 1 {
                        12
                    } else if self.z13_paths
                        || non_empty(h.name).is_some()
                        || route_rank <= 2
                        || non_empty(h.sac_scale).is_some()
                    {
                        13
                    } else {
                        14
                    }
                }
                "trunk" => {
                    // Trunks in a major national network from z5
                    let mut z5_trunk = highway == "trunk"
                        && relations
                            .iter()
                            .filter_map(|r| r.network_type)
                            .any(RouteNetwork::z5_trunk);
                    // Short trunks appear from z5 and are classed motorway up to z5 so they connect
                    // with the surrounding motorways
                    if length(line) < TRUNK_Z0_UPGRADE_LENGTH {
                        z5_trunk = true;
                        class_override = Some(class.replace(&base, "motorway"));
                    }
                    if z5_trunk && motorway_with_network_for_z4(relations) {
                        class_override = None;
                        min_zoom_of("motorway")
                    } else if z5_trunk {
                        5
                    } else {
                        min_zoom_of("trunk")
                    }
                }
                "motorway" => {
                    let without_network = relations.iter().all(|r| r.network_type.is_none());
                    if without_network || motorway_with_network_for_z4(relations) {
                        min_zoom_of("motorway")
                    } else {
                        5
                    }
                }
                other => min_zoom_of(other),
            }
        };
        if is_link(h.highway) || is_link(h.construction) {
            min_zoom = min_zoom.max(9);
        }
        (min_zoom, class_override)
    }
}

/// Route inferred from ref in Great Britain / Ireland
fn inferred_route(r: &str, nt: Option<RouteNetwork>) -> RouteRelation {
    RouteRelation {
        ref_: r.to_string(),
        network: nt.and_then(RouteNetwork::network).map(str::to_string),
        name: None,
        colour: None,
        network_type: nt,
        rank: -1,
        id: 0,
    }
}

fn min_zoom_of(class: &str) -> u8 {
    MINZOOMS
        .iter()
        .find(|(c, _)| *c == class)
        .map_or(NEVER, |(_, z)| *z)
}

/// Whether any route is in a major national network other than gb-trunk and us-highway
/// (isMotorwayWithNetworkForZ4)
fn motorway_with_network_for_z4(relations: &[Arc<RouteRelation>]) -> bool {
    relations
        .iter()
        .filter_map(|r| r.network_type)
        .any(|n| !n.z5_motorway() && n.z5_trunk())
}

// ---------------------------------------------------------------------------
// Road tags and classification

/// A row of imposm3's osm_highway_linestring table (Tables.OsmHighwayLinestring)
pub struct Highway<'a> {
    pub highway: Option<&'a str>,
    pub construction: Option<&'a str>,
    pub tracktype: Option<&'a str>,
    pub ref_: Option<&'a str>,
    pub z_order: i32,
    pub layer: i64,
    pub indoor: bool,
    pub name: Option<&'a str>,
    pub is_tunnel: bool,
    pub is_bridge: bool,
    pub is_ramp: bool,
    pub is_ford: bool,
    pub oneway: i64,
    pub is_area: bool,
    pub service: Option<&'a str>,
    pub access: Option<&'a str>,
    pub toll: bool,
    pub public_transport: Option<&'a str>,
    pub man_made: Option<&'a str>,
    pub bicycle: Option<&'a str>,
    pub foot: Option<&'a str>,
    pub horse: Option<&'a str>,
    pub mtb_scale: Option<&'a str>,
    pub sac_scale: Option<&'a str>,
    pub operator: Option<&'a str>,
    pub informal: Option<&'a str>,
    pub surface: Option<&'a str>,
    pub expressway: bool,
}

impl<'a> Highway<'a> {
    /// Reads the element if it belongs in osm_highway_linestring (the caller checks geometry type)
    pub fn from_tags(f: &SourceFeature<'a>) -> Option<Self> {
        let highway = f.tag("highway");
        let public_transport = f.tag("public_transport");
        let man_made = f.tag("man_made");
        let service = f.tag("service");
        let matched = matches!(
            highway,
            Some(
                "motorway"
                    | "motorway_link"
                    | "trunk"
                    | "trunk_link"
                    | "primary"
                    | "primary_link"
                    | "secondary"
                    | "secondary_link"
                    | "tertiary"
                    | "tertiary_link"
                    | "unclassified"
                    | "residential"
                    | "living_street"
                    | "road"
                    | "pedestrian"
                    | "path"
                    | "footway"
                    | "cycleway"
                    | "steps"
                    | "bridleway"
                    | "corridor"
                    | "service"
                    | "track"
                    | "raceway"
                    | "busway"
                    | "bus_guideway"
                    | "construction"
            )
        ) || public_transport == Some("platform")
            || man_made == Some("pier")
            || matches!(service, Some("driveway" | "parking_aisle"));
        if !matched {
            return None;
        }
        Some(Self {
            highway,
            construction: f.tag("construction"),
            tracktype: f.tag("tracktype"),
            ref_: f.tag("ref"),
            z_order: way_zorder(f),
            layer: parse_long(f.tag("layer")).unwrap_or(0),
            indoor: parse_bool(f.tag("indoor")),
            name: f.tag("name"),
            is_tunnel: parse_bool(f.tag("tunnel")),
            is_bridge: parse_bool(f.tag("bridge")),
            is_ramp: parse_bool(f.tag("ramp")),
            is_ford: parse_bool(f.tag("ford")),
            oneway: parse_direction(f.tag("oneway")),
            is_area: parse_bool(f.tag("area")),
            service,
            access: f.tag("access"),
            toll: parse_bool(f.tag("toll")),
            public_transport,
            man_made,
            bicycle: f.tag("bicycle"),
            foot: f.tag("foot"),
            horse: f.tag("horse"),
            mtb_scale: f.tag("mtb:scale"),
            sac_scale: f.tag("sac_scale"),
            operator: f.tag("operator"),
            informal: f.tag("informal"),
            surface: f.tag("surface"),
            expressway: parse_bool(f.tag("expressway")),
        })
    }
}

fn is_path_value(v: &str) -> bool {
    matches!(
        v,
        "pedestrian" | "path" | "footway" | "cycleway" | "steps" | "bridleway" | "corridor"
    )
}

/// Road class (first match in FieldMappings.Class). Without highway or public_transport,
/// man_made=bridge / pier is used as the class directly.
pub fn highway_class(
    highway: Option<&str>,
    public_transport: Option<&str>,
    construction: Option<&str>,
    man_made: Option<&str>,
) -> Option<&'static str> {
    let hw = highway.unwrap_or("");
    let pt = public_transport.unwrap_or("");
    if hw.is_empty() && pt.is_empty() {
        return match man_made {
            Some("bridge") => Some("bridge"),
            Some("pier") => Some("pier"),
            _ => None,
        };
    }
    let platform = pt == "platform";
    Some(match hw {
        "motorway" | "motorway_link" => "motorway",
        "trunk" | "trunk_link" => "trunk",
        "primary" | "primary_link" => "primary",
        "secondary" | "secondary_link" => "secondary",
        "tertiary" | "tertiary_link" => "tertiary",
        "unclassified" | "residential" | "living_street" | "road" => "minor",
        _ if is_path_value(hw) || platform => "path",
        "service" => "service",
        "track" => "track",
        "raceway" => "raceway",
        "busway" => "busway",
        "bus_guideway" => "bus_guideway",
        "shipway" => "ferry",
        "construction" => match construction.unwrap_or("") {
            "motorway" | "motorway_link" => "motorway_construction",
            "trunk" | "trunk_link" => "trunk_construction",
            "primary" | "primary_link" => "primary_construction",
            "secondary" | "secondary_link" => "secondary_construction",
            "tertiary" | "tertiary_link" => "tertiary_construction",
            "" | "unclassified" | "residential" | "living_street" | "road" => "minor_construction",
            c if is_path_value(c) => "path_construction",
            "service" => "service_construction",
            "track" => "track_construction",
            "raceway" => "raceway_construction",
            _ => return None,
        },
        _ => return None,
    })
}

/// subclass for the path class: the public_transport or highway value
pub fn highway_subclass<'a>(
    class: &str,
    public_transport: Option<&'a str>,
    highway: Option<&'a str>,
) -> Option<&'a str> {
    (class == "path")
        .then(|| non_empty(public_transport).or(highway))
        .flatten()
}

pub fn is_footway_or_steps(highway: Option<&str>) -> bool {
    matches!(highway, Some("footway" | "steps"))
}

pub fn is_link(highway: Option<&str>) -> bool {
    highway.is_some_and(|h| h.ends_with("_link"))
}

fn service(v: Option<&str>) -> Option<&str> {
    v.filter(|v| {
        matches!(
            *v,
            "spur" | "yard" | "siding" | "crossover" | "driveway" | "alley" | "parking_aisle"
        )
    })
}

fn surface(v: Option<&str>) -> Option<&'static str> {
    match v? {
        "paved" | "asphalt" | "cobblestone" | "concrete" | "concrete:lanes" | "concrete:plates"
        | "metal" | "paving_stones" | "sett" | "unhewn_cobblestone" | "wood" | "grade1" => {
            Some("paved")
        }
        "unpaved" | "compacted" | "dirt" | "earth" | "fine_gravel" | "grass" | "grass_paver"
        | "gravel" | "gravel_turf" | "ground" | "ice" | "mud" | "pebblestone" | "salt" | "sand"
        | "snow" | "woodchips" | "rock" | "clay" | "laterite" => Some("unpaved"),
        _ => None,
    }
}

fn access(v: Option<&str>) -> Option<&'static str> {
    matches!(v, Some("private" | "no")).then_some("no")
}

/// official for paths etc.: 0 if informal=yes, 1 if informal=no or there is an operator
fn official(h: &Highway<'_>) -> Option<i64> {
    if !matches!(
        h.highway,
        Some("path" | "footway" | "cycleway" | "bridleway")
    ) {
        return None;
    }
    if h.informal == Some("yes") {
        Some(0)
    } else if h.informal == Some("no") || non_empty(h.operator).is_some() {
        Some(1)
    } else {
        None
    }
}

fn railway_class(railway: &str) -> Option<&'static str> {
    match railway {
        "rail" | "narrow_gauge" | "preserved" | "funicular" => Some("rail"),
        "subway" | "light_rail" | "monorail" | "tram" => Some("transit"),
        _ => None,
    }
}

/// None for 0 (Utils.nullIfLong)
fn non_zero(v: i64) -> Option<i64> {
    (v != 0).then_some(v)
}

/// Zoom at which the line reaches `px` pixels, clamped to [lo, hi] (setAttrWithMinSize)
fn min_zoom_for_size(len: f64, px: f64, lo: u8, hi: u8) -> u8 {
    min_zoom_for_length(len, px, 14).clamp(lo, hi)
}

// ---------------------------------------------------------------------------
// Layer

pub struct Transportation {
    id: LayerId,
    shared: Arc<Shared>,
    routes: Arc<Routes>,
}

/// Creates transportation and transportation_name. The route relation table is created even for
/// transportation_name alone (transportation_name then does the preprocessing).
pub fn create(
    shared: &Arc<Shared>,
    registry: &mut LayerRegistry,
    wanted: &dyn Fn(&str) -> bool,
    out: &mut Vec<Arc<dyn OmtLayer>>,
) {
    let with_layer = wanted("transportation");
    let with_names = wanted("transportation_name");
    if !with_layer && !with_names {
        return;
    }
    let routes = Arc::new(Routes::new(shared.options.transportation_z13_paths));
    if with_layer {
        out.push(Arc::new(Transportation::new(
            shared,
            registry,
            routes.clone(),
        )));
    }
    if with_names {
        out.push(Arc::new(transportation_name::TransportationName::new(
            shared,
            registry,
            routes,
            !with_layer,
        )));
    }
}

impl Transportation {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry, routes: Arc<Routes>) -> Self {
        let id = register(
            registry,
            "transportation",
            "Roads or railways, ferries, aerialways and paths (without names).",
            (4, 14),
            &[
                ("class", "String"),
                ("subclass", "String"),
                ("network", "String"),
                ("brunnel", "String"),
                ("oneway", "Number"),
                ("ramp", "Number"),
                ("service", "String"),
                ("access", "String"),
                ("toll", "Number"),
                ("expressway", "Number"),
                ("layer", "Number"),
                ("level", "Number"),
                ("indoor", "Number"),
                ("bicycle", "String"),
                ("foot", "String"),
                ("horse", "String"),
                ("mtb_scale", "String"),
                ("official", "Number"),
                ("surface", "String"),
            ],
            shared.max_zoom,
        );
        Self {
            id,
            shared: shared.clone(),
            routes,
        }
    }

    fn highway_line(&self, f: &SourceFeature<'_>, h: &Highway<'_>, out: &mut Vec<Feature>) {
        if h.is_area {
            return;
        }
        let Some(class) = highway_class(h.highway, h.public_transport, h.construction, h.man_made)
        else {
            return;
        };
        // Closed piers are areas (emitted as polygons, not lines)
        let closed_pier = h.man_made == Some("pier") && !f.can_be(GeometryType::Polygon);
        let Some(line) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        if closed_pier && is_closed(&line) {
            return;
        }
        let relations = self.routes.route_relations(f.id, h, &line);
        let network_type = relations.first().and_then(|r| r.network_type);
        let (min_zoom, class_override) =
            self.routes.min_zoom_and_class(h, class, &relations, &line);
        if min_zoom > self.shared.max_zoom {
            return;
        }
        let len = length(&line);
        let highway_ramp = is_link(h.highway);
        let ramp_above_z12 = highway_ramp || h.is_ramp;
        let expressway = h.expressway && h.highway != Some("motorway") && !ramp_above_z12;
        let mut feature = new_feature(self.id, f, line)
            .buffer(BUFFER)
            .attr("class", class)
            .attr(
                "subclass",
                highway_subclass(class, h.public_transport, h.highway),
            )
            .attr("network", network_type.map(RouteNetwork::name))
            .attr_from(
                "brunnel",
                brunnel(h.is_bridge, h.is_tunnel, h.is_ford),
                min_zoom_for_size(len, 4.0, 4, 12),
            )
            .attr_from("expressway", expressway.then_some(1i64), 8)
            .attr_from(
                "layer",
                non_zero(h.layer),
                min_zoom_for_size(len, 4.0, 9, 12),
            )
            .attr_from("bicycle", non_empty(h.bicycle), 9)
            .attr_from("foot", non_empty(h.foot), 9)
            .attr_from("horse", non_empty(h.horse), 9)
            .attr_from("mtb_scale", non_empty(h.mtb_scale), 9)
            .attr_from("official", official(h), 9)
            .attr_from("access", access(h.access), 9)
            .attr_from("toll", h.toll.then_some(1i64), 9);
        // ramp: from z12 also ramp=yes, at z9-11 only *_link (roads starting at z12 get it from
        // their first zoom)
        feature = if min_zoom >= 12 {
            feature.attr("ramp", ramp_above_z12.then_some(1i64))
        } else if highway_ramp {
            feature.attr_from("ramp", 1i64, 9)
        } else {
            feature.attr_from("ramp", h.is_ramp.then_some(1i64), 12)
        };
        feature = feature
            .attr_from("service", service(h.service), 12)
            .attr_from("oneway", non_zero(h.oneway), 12)
            .attr_from("surface", surface(h.surface.or(h.tracktype)), 12)
            .min_pixel_size(0.0)
            .sort_key(h.z_order)
            .min_zoom(min_zoom);
        if is_footway_or_steps(h.highway) {
            feature = feature
                .attr("level", parse_long(f.tag("level")))
                .attr("indoor", h.indoor.then_some(1i64));
        }
        // Short trunks: emitted as motorway up to z5
        if let Some(c) = class_override
            && min_zoom <= 5
        {
            let low = feature.clone().max_zoom(5).attr("class", c);
            out.push(low);
            feature = feature.min_zoom(6);
        }
        out.push(feature);
    }

    fn railway(&self, f: &SourceFeature<'_>, railway: &str, out: &mut Vec<Feature>) {
        let Some(class) = railway_class(railway) else {
            return;
        };
        let Some(line) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        let service_tag = non_empty(f.tag("service"));
        let min_zoom = if service_tag.is_some() {
            14
        } else {
            match railway {
                "rail" if f.tag("usage") == Some("main") => 8,
                "rail" | "narrow_gauge" => 10,
                "light_rail" => 11,
                _ => 14,
            }
        };
        out.push(
            new_feature(self.id, f, line)
                .buffer(BUFFER)
                .attr("class", class)
                .attr("subclass", railway)
                .attr("service", service(service_tag))
                .attr("ramp", parse_bool(f.tag("ramp")).then_some(1i64))
                .attr_from("brunnel", brunnel_of(f), 10)
                .attr_from("layer", non_zero(layer_of(f)), 9)
                .sort_key(way_zorder(f))
                .min_pixel_size(0.0)
                .min_zoom(min_zoom),
        );
    }

    fn aerialway(&self, f: &SourceFeature<'_>, aerialway: &str, out: &mut Vec<Feature>) {
        let Some(line) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        out.push(
            new_feature(self.id, f, line)
                .buffer(BUFFER)
                .attr("class", "aerialway")
                .attr("subclass", aerialway)
                .attr("service", service(f.tag("service")))
                .attr("oneway", non_zero(parse_direction(f.tag("oneway"))))
                .attr("ramp", parse_bool(f.tag("ramp")).then_some(1i64))
                .attr("brunnel", brunnel_of(f))
                .attr("layer", non_zero(layer_of(f)))
                .sort_key(way_zorder(f))
                .min_pixel_size(0.0)
                .min_zoom(12),
        );
    }

    fn shipway(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let Some(line) = f.geometry_as(GeometryType::Line) else {
            return;
        };
        out.push(
            new_feature(self.id, f, line)
                .buffer(BUFFER)
                .attr("class", "ferry")
                .attr("service", service(f.tag("service")))
                .attr("ramp", parse_bool(f.tag("ramp")).then_some(1i64))
                .attr("brunnel", brunnel_of(f))
                .attr("layer", non_zero(layer_of(f)))
                .sort_key(way_zorder(f))
                .min_pixel_size(0.0)
                .min_zoom(4)
                // Equivalent of the length filter in the OpenMapTiles SQL (32 px)
                .min_pixel_size_up_to(10, 32.0),
        );
    }

    /// Pedestrian areas, platforms, bridges and piers (osm_highway_polygon)
    fn highway_polygon(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let highway = f.tag("highway");
        let public_transport = f.tag("public_transport");
        let man_made = f.tag("man_made");
        let matched = highway.is_some_and(|h| {
            matches!(
                h,
                "path" | "cycleway" | "bridleway" | "footway" | "corridor" | "pedestrian" | "steps"
            )
        }) || public_transport == Some("platform")
            || matches!(man_made, Some("bridge" | "pier"));
        if !matched {
            return;
        }
        let layer = layer_of(f);
        // Closed ways only with area=yes (multipolygons always); underground areas are excluded
        let bridge_or_pier = matches!(man_made, Some("bridge" | "pier"));
        if !(bridge_or_pier || (!f.can_be(GeometryType::Line) && layer >= 0)) {
            return;
        }
        let Some(class) = highway_class(highway, public_transport, None, man_made) else {
            return;
        };
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        out.push(
            new_feature(self.id, f, g)
                .buffer(BUFFER)
                .attr("class", class)
                .attr(
                    "subclass",
                    highway_subclass(class, public_transport, highway),
                )
                .attr("brunnel", brunnel(man_made == Some("bridge"), false, false))
                .attr("layer", non_zero(layer))
                .sort_key(way_zorder(f))
                .min_zoom(13),
        );
    }
}

fn is_closed(g: &Geometry) -> bool {
    match g {
        Geometry::Line(ls) => ls.len() == 1 && ls[0].len() >= 2 && ls[0].first() == ls[0].last(),
        _ => false,
    }
}

fn layer_of(f: &SourceFeature<'_>) -> i64 {
    parse_long(f.tag("layer")).unwrap_or(0)
}

fn brunnel_of(f: &SourceFeature<'_>) -> Option<&'static str> {
    brunnel(
        parse_bool(f.tag("bridge")),
        parse_bool(f.tag("tunnel")),
        parse_bool(f.tag("ford")),
    )
}

/// Aerialway type (osm_aerialway_linestring)
pub fn aerialway_of<'a>(f: &SourceFeature<'a>) -> Option<&'a str> {
    f.tag("aerialway").filter(|a| {
        matches!(
            *a,
            "chair_lift"
                | "drag_lift"
                | "platter"
                | "t-bar"
                | "gondola"
                | "cable_car"
                | "j-bar"
                | "mixed_lift"
        )
    })
}

impl OmtLayer for Transportation {
    fn id(&self) -> LayerId {
        self.id
    }

    fn wants_relations(&self) -> bool {
        true
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        self.routes.preprocess_relation(rel);
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        self.routes.process_natural_earth(table, f);
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        if f.tags.is_empty() {
            return;
        }
        if f.can_be(GeometryType::Line) {
            if let Some(h) = Highway::from_tags(f) {
                self.highway_line(f, &h, out);
            }
            if let Some(r) = f.tag("railway") {
                self.railway(f, r, out);
            }
            if let Some(a) = aerialway_of(f) {
                self.aerialway(f, a, out);
            }
            if f.tag("route") == Some("ferry") {
                self.shipway(f, out);
            }
        }
        if f.can_be(GeometryType::Polygon) {
            self.highway_polygon(f, out);
        }
    }

    fn postprocess(&self, tile: TileCoord, features: &mut Vec<TileFeature>, _: &[Option<u64>]) {
        // Planetiler merges lines with equal attributes even if z_order differs; features are
        // already sorted, so the sort key can be zeroed
        for f in features.iter_mut() {
            f.sort_key = 0;
        }
        // Oneway roads: first join only direction-preserving runs (end meets the next start, with
        // exactly one line ending and one starting there), then exclude them from the
        // direction-agnostic merge. Planetiler does not merge oneway roads at all
        // ("TODO merge preserving oneway instead ignoring").
        let directed = join_directed_features(features, |f| {
            matches!(crate::util::attr(f, "oneway"), Some(Value::Int(1 | -1)))
        });
        let mut oneway_id = 0;
        for (f, d) in features.iter_mut().zip(directed) {
            if d {
                oneway_id += 1;
                set_attr(f, LIMIT_MERGE_TAG, Value::Int(oneway_id));
            }
        }
        let min_length = min_length_px(tile.z) * PX;
        merge_lines_loop(
            features,
            |_| min_length,
            tolerance_px(tile.z, self.shared.max_zoom) * PX,
            BUFFER * PX,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags_feature<'a>(
        tags: &'a [(&'a str, &'a str)],
        g: &'a planetore_core::ReadyGeometry,
    ) -> SourceFeature<'a> {
        SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Way,
            id: 1,
            tags,
            geometry: g,
        }
    }

    #[test]
    fn classes() {
        assert_eq!(
            highway_class(Some("motorway_link"), None, None, None),
            Some("motorway")
        );
        assert_eq!(
            highway_class(Some("living_street"), None, None, None),
            Some("minor")
        );
        assert_eq!(
            highway_class(Some("service"), Some("platform"), None, None),
            Some("path")
        );
        assert_eq!(
            highway_class(Some("construction"), None, None, None),
            Some("minor_construction")
        );
        assert_eq!(
            highway_class(Some("construction"), None, Some("trunk_link"), None),
            Some("trunk_construction")
        );
        assert_eq!(
            highway_class(
                Some("construction"),
                Some("platform"),
                Some("motorway"),
                None
            ),
            Some("path")
        );
        assert_eq!(
            highway_class(Some("construction"), None, Some("steps"), None),
            Some("path_construction")
        );
        assert_eq!(highway_class(None, None, None, Some("pier")), Some("pier"));
        assert_eq!(highway_class(Some("x"), None, None, Some("pier")), None);
        assert_eq!(
            highway_subclass("path", Some(""), Some("steps")),
            Some("steps")
        );
        assert_eq!(
            highway_subclass("path", Some("platform"), Some("steps")),
            Some("platform")
        );
        assert_eq!(highway_subclass("minor", None, Some("road")), None);
    }

    #[test]
    fn zorder() {
        let g = planetore_core::ReadyGeometry(Geometry::Line(vec![vec![[0.0, 0.0], [1.0, 1.0]]]));
        let z = |tags: &[(&str, &str)]| way_zorder(&tags_feature(tags, &g));
        assert_eq!(z(&[("highway", "motorway")]), 9);
        assert_eq!(
            z(&[("highway", "primary"), ("bridge", "yes"), ("layer", "1")]),
            26
        );
        assert_eq!(z(&[("railway", "rail"), ("tunnel", "yes")]), -3);
        assert_eq!(z(&[("highway", "path"), ("railway", "rail")]), 7);
        assert_eq!(z(&[("highway", "path")]), 0);
    }

    #[test]
    fn route_relations() {
        let r =
            route_relation(5, &[("route", "road"), ("network", "US:I"), ("ref", "90")]).unwrap();
        assert_eq!(r.network_type, Some(RouteNetwork::UsInterstate));
        assert_eq!(r.rank, 3);
        let r = route_relation(
            5,
            &[
                ("route", "road"),
                ("network", "CA:ON:primary"),
                ("ref", "401"),
            ],
        )
        .unwrap();
        assert_eq!(r.network_type, Some(RouteNetwork::CaProvincialArterial));
        let r = route_relation(5, &[("route", "road"), ("network", "CA:NS:R")]).unwrap();
        assert_eq!(r.network_type, Some(RouteNetwork::CaProvincial));
        let r = route_relation(5, &[("route", "road"), ("network", "US:NY")]).unwrap();
        assert_eq!(r.network_type, Some(RouteNetwork::UsState));
        let r = route_relation(5, &[("route", "hiking"), ("network", "lwn")]).unwrap();
        assert_eq!((r.rank, r.network_type), (2, None));
        // Ignored without network or colour
        assert!(route_relation(5, &[("route", "hiking"), ("ref", "1")]).is_none());
        assert!(route_relation(5, &[("route", "hiking"), ("colour", "red")]).is_some());
        assert!(route_relation(5, &[("route", "bus"), ("network", "x")]).is_none());

        let mk = |nt: Option<RouteNetwork>, network: &str, r: &str| RouteRelation {
            ref_: r.into(),
            network: Some(network.into()),
            name: None,
            colour: None,
            network_type: nt,
            rank: 3,
            id: 0,
        };
        let mut v = [
            mk(None, "JP:national", "229"),
            mk(None, "JP:national", "5"),
            mk(Some(RouteNetwork::UsHighway), "US:US", "1"),
            mk(None, "JP:hokkaido", "1000"),
        ];
        v.sort_by(relation_order);
        let refs: Vec<&str> = v.iter().map(|r| r.ref_.as_str()).collect();
        assert_eq!(refs, ["1", "1000", "5", "229"]);
    }

    #[test]
    fn uk_refs() {
        assert_eq!(gb_ref("A1(M)"), Some("A1(M)"));
        assert_eq!(gb_ref("M25;A1"), Some("M25"));
        assert_eq!(gb_ref("A"), None);
        assert_eq!(gb_ref("C12"), None);
        assert_eq!(ie_ref("N7a"), Some("N7"));
        assert_eq!(ie_ref("R1"), Some("R1"));
        assert_eq!(ie_ref("RX"), None);
    }

    #[test]
    fn min_zooms() {
        let routes = Routes::new(false);
        let g = planetore_core::ReadyGeometry(Geometry::Line(vec![vec![[0.0, 0.0], [0.5, 0.0]]]));
        let short = Geometry::Line(vec![vec![[0.0, 0.0], [0.001, 0.0]]]);
        let long = Geometry::Line(vec![vec![[0.0, 0.0], [0.5, 0.0]]]);
        let mz = |tags: &[(&str, &str)], line: &Geometry, rels: &[Arc<RouteRelation>]| {
            let f = tags_feature(tags, &g);
            let h = Highway::from_tags(&f).unwrap();
            let class =
                highway_class(h.highway, h.public_transport, h.construction, h.man_made).unwrap();
            routes.min_zoom_and_class(&h, class, rels, line)
        };
        assert_eq!(mz(&[("highway", "motorway")], &long, &[]), (4, None));
        assert_eq!(mz(&[("highway", "motorway_link")], &long, &[]), (9, None));
        assert_eq!(mz(&[("highway", "trunk")], &long, &[]), (6, None));
        assert_eq!(
            mz(&[("highway", "trunk")], &short, &[]),
            (5, Some("motorway".to_string()))
        );
        assert_eq!(
            mz(
                &[("highway", "construction"), ("construction", "trunk")],
                &short,
                &[]
            ),
            (5, Some("motorway_construction".to_string()))
        );
        let us = Arc::new(RouteRelation {
            ref_: "90".into(),
            network: Some("US:I".into()),
            name: None,
            colour: None,
            network_type: Some(RouteNetwork::UsInterstate),
            rank: 3,
            id: 1,
        });
        assert_eq!(
            mz(&[("highway", "trunk")], &long, std::slice::from_ref(&us)),
            (4, None)
        );
        let us_hw = Arc::new(RouteRelation {
            network_type: Some(RouteNetwork::UsHighway),
            ..(*us).clone()
        });
        assert_eq!(
            mz(
                &[("highway", "motorway")],
                &long,
                std::slice::from_ref(&us_hw)
            ),
            (5, None)
        );
        assert_eq!(mz(&[("highway", "trunk")], &long, &[us_hw]), (5, None));
        assert_eq!(mz(&[("highway", "residential")], &long, &[]), (12, None));
        assert_eq!(mz(&[("highway", "path")], &long, &[]), (14, None));
        // transportation_z13_paths: unnamed paths from z13 too
        let f = tags_feature(&[("highway", "path")], &g);
        let h = Highway::from_tags(&f).unwrap();
        assert_eq!(
            Routes::new(true).min_zoom_and_class(&h, "path", &[], &long),
            (13, None)
        );
        assert_eq!(
            mz(&[("highway", "path"), ("name", "x")], &long, &[]),
            (13, None)
        );
        assert_eq!(
            mz(
                &[("highway", "service"), ("service", "driveway")],
                &long,
                &[]
            ),
            (14, None)
        );
        assert_eq!(mz(&[("man_made", "pier")], &long, &[]), (13, None));
        assert_eq!(
            mz(
                &[("highway", "shipway"), ("service", "driveway")],
                &long,
                &[]
            )
            .0,
            NEVER
        );
    }
}
