//! place: name points for continents, countries, states, municipalities, settlements and islands
//!
//! Source: planetiler-openmaptiles `layers/Place.java` (BSD-3-Clause),
//! OpenMapTiles `layers/place` (CC-BY 4.0)
//!
//! Positions and names come from OSM. Natural Earth country / state polygons and city points are
//! read first (sources are read natural_earth -> osm) and matched against OSM points to determine
//! rank and min zoom. Cities without a Natural Earth match get their rank from their order within
//! the tile's label grid cell (post-processing).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use planetore_core::geom::Point;
use planetore_core::measure::{area, point_on_surface};
use planetore_core::{
    ElementKind, Feature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature, TileCoord,
    TileFeature, Value,
};

use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, LabelGrid, SortKey, attr, meters_to_world, names, ne_tag, new_feature, non_empty,
    parse_long, polygon_contains, polygon_distance, set_attr,
};
use crate::{OmtLayer, Shared};

const BUFFER: f64 = 256.0;
/// Minimum island area (1/16 px square at z14)
const MIN_ISLAND_WORLD_AREA: f64 = 1.0 / 4_503_599_627_370_496.0; // 4^-26
const MAX_CITY_POPULATION: f64 = 100_000_000.0;
/// Label grid (up to z12, 128 px)
const LABEL_GRID_MAX_ZOOM: u8 = 12;
const LABEL_GRID_SIZE: f64 = 128.0;
/// Temporary attributes for post-processing: features using the label grid (cities) and features
/// subject to the per-cell limit (cities without rank)
const GRID_ATTR: &str = "_grid";
const LIMIT_ATTR: &str = "_limit";

/// Max cities without rank kept per grid cell (`LABEL_GRID_LIMITS`)
fn label_grid_limit(z: u8) -> usize {
    match z {
        0..=8 => 4,
        9 => 8,
        10 => 12,
        11..=12 => 14,
        _ => 0,
    }
}

/// Area -> rank (`AREA_RANKS`: applies when the area is at most this)
fn area_rank(world_area: f64) -> i64 {
    let sq = |m2: f64| meters_to_world(m2.sqrt()).powi(2);
    if world_area <= sq(1_000_000.0) {
        6
    } else if world_area <= sq(15_000_000.0) {
        5
    } else if world_area <= sq(40_000_000.0) {
        4
    } else if world_area <= sq(160_000_000.0) {
        3
    } else if world_area <= sq(640_000_000.0) {
        2
    } else {
        1
    }
}

/// Order of place values (lower takes precedence)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PlaceType {
    City,
    Town,
    Village,
    Hamlet,
    Suburb,
    Quarter,
    Neighbourhood,
    IsolatedDwelling,
    Unknown,
}

impl PlaceType {
    fn from_name(s: &str) -> Self {
        match s {
            "city" => Self::City,
            "town" => Self::Town,
            "village" => Self::Village,
            "hamlet" => Self::Hamlet,
            "suburb" => Self::Suburb,
            "quarter" => Self::Quarter,
            "neighbourhood" => Self::Neighbourhood,
            "isolated_dwelling" => Self::IsolatedDwelling,
            _ => Self::Unknown,
        }
    }
}

/// City sort key: rank ascending, place ascending, population descending, name length ascending
fn city_sort_key(rank: Option<i64>, place: PlaceType, population: i64, name: &str) -> i32 {
    // Java's String.length() (UTF-16 code units)
    let len = name.encode_utf16().count().min(i32::MAX as usize) as i32;
    SortKey::new()
        .then_by_int(
            rank.map_or(15, |r| r.clamp(i32::MIN as i64, i32::MAX as i64) as i32),
            0,
            15,
        )
        .then_by_int(place as i32, 0, 15)
        // FeatureGroup.SORT_KEY_BITS = 22, hence 1 << 8 levels
        .then_by_log(population as f64, MAX_CITY_POPULATION, 1.0, 1 << 8)
        .then_by_int(len, 0, 31)
        .get()
}

/// Min zoom of a city
fn city_min_zoom(rank: Option<i64>, place: PlaceType) -> u8 {
    match rank {
        Some(1) => 2,
        Some(r) if r <= 8 => (r - 1).max(3) as u8,
        _ if place <= PlaceType::Town => 7,
        _ if place <= PlaceType::Village => 8,
        _ if place <= PlaceType::Suburb => 11,
        _ => 14,
    }
}

/// Natural Earth country / state polygon
struct NeRegion {
    name: Option<String>,
    rank: i64,
}

/// Natural Earth city point
struct NeCity {
    point: Point,
    name: Option<String>,
    wikidata: Option<String>,
    scale_rank: i64,
    /// Lowercased names (name / namealt / meganame / name_en / nameascii)
    names: Vec<String>,
}

/// Polygon index (Planetiler's `PolygonIndex`), one entry per polygon
#[derive(Default)]
struct PolygonIndex {
    items: Vec<([f64; 4], Vec<Vec<Point>>, usize)>,
    data: Vec<NeRegion>,
}

impl PolygonIndex {
    fn put(&mut self, g: Geometry, data: NeRegion) {
        let Geometry::Polygon(polys) = g else {
            return;
        };
        let i = self.data.len();
        self.data.push(data);
        for p in polys {
            let Some(b) = Geometry::Polygon(vec![p.clone()]).bbox() else {
                continue;
            };
            self.items.push((b, p, i));
        }
    }

    fn candidates(&self, p: Point) -> impl Iterator<Item = &([f64; 4], Vec<Vec<Point>>, usize)> {
        self.items
            .iter()
            .filter(move |(b, _, _)| p[0] >= b[0] && p[0] <= b[2] && p[1] >= b[1] && p[1] <= b[3])
    }

    /// The first polygon containing the point
    fn get_only_containing(&self, p: Point) -> Option<&NeRegion> {
        self.candidates(p)
            .find(|(_, rings, _)| polygon_contains(rings, p))
            .map(|(_, _, i)| &self.data[*i])
    }

    /// A polygon containing the point, else the nearest one whose bbox contains it. If only one
    /// bbox matches, it is returned without a containment test (same as Planetiler).
    fn get(&self, p: Point) -> Option<&NeRegion> {
        let c: Vec<_> = self.candidates(p).collect();
        if c.len() == 1 {
            return Some(&self.data[c[0].2]);
        }
        if let Some((_, _, i)) = c.iter().find(|(_, rings, _)| polygon_contains(rings, p)) {
            return Some(&self.data[*i]);
        }
        c.iter()
            .map(|(_, rings, i)| (polygon_distance(rings, p), *i))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| &self.data[i])
    }
}

#[derive(Default)]
struct NaturalEarth {
    countries: PolygonIndex,
    states: PolygonIndex,
    cities: Vec<NeCity>,
    /// Grid cell -> indices into `cities`
    city_grid: HashMap<(i64, i64), Vec<usize>>,
}

impl NaturalEarth {
    fn city_cell(p: Point) -> (i64, i64) {
        let s = city_join_distance();
        ((p[0] / s).floor() as i64, (p[1] / s).floor() as i64)
    }

    /// Cities within `dist` of the point (in read order)
    fn cities_within(&self, p: Point, dist: f64) -> Vec<&NeCity> {
        let (cx, cy) = Self::city_cell(p);
        let mut idx: Vec<usize> = (cx - 1..=cx + 1)
            .flat_map(|x| (cy - 1..=cy + 1).map(move |y| (x, y)))
            .filter_map(|c| self.city_grid.get(&c))
            .flatten()
            .copied()
            .filter(|&i| {
                let q = self.cities[i].point;
                ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt() <= dist
            })
            .collect();
        idx.sort_unstable();
        idx.into_iter().map(|i| &self.cities[i]).collect()
    }
}

/// Max distance for matching cities (50 km)
fn city_join_distance() -> f64 {
    meters_to_world(50_000.0)
}

pub struct Place {
    id: LayerId,
    shared: Arc<Shared>,
    ne: RwLock<NaturalEarth>,
}

impl Place {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "place",
            "The place layer consists out of countries, states, cities and islands.",
            (0, 14),
            &[
                ("class", "String"),
                ("rank", "Number"),
                ("capital", "Number"),
                ("iso_a2", "String"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            ne: RwLock::new(NaturalEarth::default()),
        }
    }

    fn point_feature(&self, f: &SourceFeature<'_>, g: Geometry) -> Feature {
        new_feature(self.id, f, g)
            .buffer(BUFFER)
            .attrs(names(f, &self.shared))
    }

    fn continent(&self, f: &SourceFeature<'_>, p: Point, out: &mut Vec<Feature>) {
        out.push(
            self.point_feature(f, Geometry::Point(vec![p]))
                .attr("class", "continent")
                .attr("rank", 1i64)
                .zoom_range(0, 3),
        );
    }

    fn country(&self, f: &SourceFeature<'_>, p: Point, out: &mut Vec<Feature>) {
        let Some(iso_a2) = non_empty(f.tag("country_code_iso3166_1_alpha_2"))
            .or(non_empty(f.tag("ISO3166-1:alpha2")))
            .or(non_empty(f.tag("ISO3166-1")))
        else {
            return;
        };
        // rank of the Natural Earth country if any, else 6 (after clamping)
        let mut rank = 7;
        let mut feature = self.point_feature(f, Geometry::Point(vec![p]));
        if let Some(c) = self.ne.read().unwrap().countries.get(p) {
            if !has_attr(&feature, "name_en") {
                feature = feature.attr("name_en", c.name.as_deref());
            }
            rank = c.rank;
        }
        let rank = rank.clamp(1, 6);
        out.push(
            feature
                .attr("iso_a2", iso_a2)
                .attr("class", "country")
                .attr("rank", rank)
                .min_zoom((rank - 1) as u8)
                .sort_key(rank as i32),
        );
    }

    fn state(&self, f: &SourceFeature<'_>, p: Point, out: &mut Vec<Feature>) {
        // Only emit states contained in a Natural Earth state (only large ones are indexed)
        let ne = self.ne.read().unwrap();
        let Some(state) = ne.states.get_only_containing(p) else {
            return;
        };
        let mut feature = self.point_feature(f, Geometry::Point(vec![p]));
        if !has_attr(&feature, "name_en") {
            feature = feature.attr("name_en", state.name.as_deref());
        }
        let rank = state.rank.clamp(1, 6);
        out.push(
            feature
                .attr("class", f.tag("place"))
                .attr("rank", rank)
                .min_zoom(2)
                .sort_key(rank as i32),
        );
    }

    fn island_polygon(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let Some(g) = f.geometry_as(GeometryType::Polygon) else {
            return;
        };
        let a = area(&g);
        let Some(p) = point_on_surface(&g) else {
            return;
        };
        let rank = area_rank(a);
        let min_zoom = if rank <= 3 {
            8
        } else if rank <= 4 {
            9
        } else {
            10
        };
        out.push(
            self.point_feature(f, Geometry::Point(vec![p]))
                .attr("class", "island")
                .attr("rank", rank)
                .min_zoom(min_zoom)
                .sort_key(
                    SortKey::new()
                        .then_by_log_max(a, 1.0, MIN_ISLAND_WORLD_AREA)
                        .get(),
                ),
        );
    }

    /// Finds a nearby Natural Earth city with the same name or wikidata and derives rank from its
    /// scalerank
    fn city_rank(&self, f: &SourceFeature<'_>, p: Point) -> Option<i64> {
        let raw_name = f.tag("name").unwrap_or("");
        let name = raw_name.to_lowercase();
        let name_en = f.tag("name:en").unwrap_or("").to_lowercase();
        let normalized = planetore_core::names::strip_accents(raw_name);
        let wikidata = f.tag("wikidata").unwrap_or("");
        let ne = self.ne.read().unwrap();
        ne.cities_within(p, city_join_distance())
            .into_iter()
            .find(|c| {
                c.wikidata.as_deref() == Some(wikidata)
                    || c.names.contains(&name)
                    || c.names.contains(&name_en)
                    || c.name.as_deref() == Some(normalized.as_str())
            })
            .map(|c| {
                if c.scale_rank <= 5 {
                    c.scale_rank + 1
                } else {
                    c.scale_rank
                }
            })
    }

    fn city(&self, f: &SourceFeature<'_>, p: Point, place: &str, out: &mut Vec<Feature>) {
        // Only large settlements are matched with Natural Earth cities to appear at low zooms
        let rank = if matches!(place, "city" | "town" | "village") {
            self.city_rank(f, p)
        } else {
            None
        };
        let place_type = PlaceType::from_name(place);
        let population = parse_long(f.tag("population")).unwrap_or(0);
        let mut feature = self
            .point_feature(f, Geometry::Point(vec![p]))
            .attr("class", place)
            .attr("rank", rank)
            .min_zoom(city_min_zoom(rank, place_type))
            .sort_key(city_sort_key(
                rank,
                place_type,
                population,
                f.tag("name").unwrap_or(""),
            ))
            .attr(GRID_ATTR, 1i64);
        if rank.is_none() {
            feature = feature.attr(LIMIT_ATTR, 1i64);
        }
        let capital = match f.tag("capital") {
            Some("2" | "yes") => Some(2i64),
            Some("3") => Some(3),
            Some("4") => Some(4),
            Some("5") => Some(5),
            Some("6") => Some(6),
            _ => None,
        };
        out.push(feature.attr("capital", capital));
    }
}

fn has_attr(f: &Feature, key: &str) -> bool {
    f.attrs.iter().any(|a| a.key == key)
}

impl OmtLayer for Place {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_natural_earth(&self, table: &str, f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
        // Kept for deciding rank and min zoom of OSM features
        let long = |k: &str| parse_long(ne_tag(f, k)).unwrap_or(0) as f64;
        let double = |k: &str| ne_tag(f, k).and_then(|v| v.trim().parse::<f64>().ok());
        let avg_rank =
            |ranks: &[f64]| (ranks.iter().sum::<f64>() / ranks.len() as f64).ceil() as i64;
        match table {
            "ne_10m_admin_0_countries" => {
                let Some(g) = f.geometry_as(GeometryType::Polygon) else {
                    return;
                };
                let region = NeRegion {
                    name: ne_tag(f, "name").map(str::to_string),
                    rank: avg_rank(&[long("scalerank"), long("labelrank")]),
                };
                self.ne.write().unwrap().countries.put(g, region);
            }
            "ne_10m_admin_1_states_provinces" => {
                let (Some(scalerank), Some(labelrank)) = (double("scalerank"), double("labelrank"))
                else {
                    return;
                };
                if scalerank > 6.0 || labelrank > 7.0 {
                    return;
                }
                let Some(g) = f.geometry_as(GeometryType::Polygon) else {
                    return;
                };
                let region = NeRegion {
                    name: ne_tag(f, "name").map(str::to_string),
                    rank: avg_rank(&[scalerank, labelrank, long("datarank")]),
                };
                self.ne.write().unwrap().states.put(g, region);
            }
            "ne_10m_populated_places" => {
                let Some(Geometry::Point(ps)) = f.geometry_as(GeometryType::Point) else {
                    return;
                };
                let Some(&point) = ps.first() else {
                    return;
                };
                let mut names: Vec<String> =
                    ["name", "namealt", "meganame", "name_en", "nameascii"]
                        .iter()
                        .filter_map(|k| ne_tag(f, k))
                        .map(str::to_lowercase)
                        .collect();
                names.sort();
                names.dedup();
                let city = NeCity {
                    point,
                    name: ne_tag(f, "name").map(str::to_string),
                    wikidata: ne_tag(f, "wikidataid").map(str::to_string),
                    scale_rank: parse_long(ne_tag(f, "scalerank")).unwrap_or(0),
                    names,
                };
                let mut ne = self.ne.write().unwrap();
                let i = ne.cities.len();
                ne.cities.push(city);
                ne.city_grid
                    .entry(NaturalEarth::city_cell(point))
                    .or_default()
                    .push(i);
            }
            _ => {}
        }
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        // From polygons: islands and indigenous lands
        if f.can_be(GeometryType::Polygon) {
            if f.tag("place") == Some("island") && non_empty(f.tag("name")).is_some() {
                self.island_polygon(f, out);
            }
            if f.tag("boundary") == Some("aboriginal_lands")
                && f.tag("type") == Some("boundary")
                && let Some(g) = f.geometry_as(GeometryType::Polygon)
                && let Some(p) = point_on_surface(&g)
            {
                let rank = area_rank(area(&g));
                let min_zoom = if rank <= 4 { rank as u8 + 5 } else { 10 };
                out.push(
                    self.point_feature(f, Geometry::Point(vec![p]))
                        .attr("class", f.tag("boundary"))
                        .attr("rank", rank)
                        .min_zoom(min_zoom),
                );
            }
        }
        // From points (imposm3 points are nodes only)
        if f.kind != ElementKind::Node || !f.can_be(GeometryType::Point) {
            return;
        }
        let Some(place) = f.tag("place") else {
            return;
        };
        if non_empty(f.tag("name")).is_none() {
            return;
        }
        let Some(Geometry::Point(ps)) = f.geometry_as(GeometryType::Point) else {
            return;
        };
        let Some(&p) = ps.first() else {
            return;
        };
        match place {
            "continent" => self.continent(f, p, out),
            "country" => self.country(f, p, out),
            "state" | "province" => self.state(f, p, out),
            "island" => out.push(
                self.point_feature(f, Geometry::Point(vec![p]))
                    .attr("class", "island")
                    .attr("rank", 7i64)
                    .min_zoom(12),
            ),
            "city" | "town" | "village" | "hamlet" | "borough" | "suburb" | "quarter"
            | "neighbourhood" | "isolated_dwelling" => self.city(f, p, place, out),
            _ => {}
        }
    }

    fn label_grid(&self) -> Option<LabelGrid> {
        // Only the cell IDs are used; the limit depends on the feature, so postprocess applies it
        Some(LabelGrid {
            max_zoom: LABEL_GRID_MAX_ZOOM,
            size_px: LABEL_GRID_SIZE,
            limit: |_| 0,
        })
    }

    fn postprocess(
        &self,
        tile: TileCoord,
        features: &mut Vec<TileFeature>,
        groups: &[Option<u64>],
    ) {
        // Only cities use the grid; other features (and z13+) are counted as a single group
        let group_of = |f: &TileFeature, g: Option<u64>| {
            if attr(f, GRID_ATTR).is_some() {
                g
            } else {
                None
            }
        };
        // Drop cities without rank beyond the per-cell limit (all grid features count toward it)
        let limit = label_grid_limit(tile.z);
        let mut counts: HashMap<u64, usize> = HashMap::new();
        let mut keep = Vec::with_capacity(features.len());
        let mut kept_groups = Vec::with_capacity(features.len());
        for (f, &g) in features.iter().zip(groups) {
            let g = group_of(f, g);
            if let Some(cell) = g {
                let n = counts.entry(cell).or_default();
                if limit > 0 && attr(f, LIMIT_ATTR).is_some() && *n >= limit {
                    keep.push(false);
                    continue;
                }
                *n += 1;
            }
            keep.push(true);
            kept_groups.push(g);
        }
        let mut it = keep.iter();
        features.retain(|_| *it.next().unwrap());
        // Features without rank get 10 + their order within the cell
        let mut grid_ranks: HashMap<Option<u64>, i64> = HashMap::new();
        for (f, g) in features.iter_mut().zip(kept_groups) {
            let r = grid_ranks.entry(g).or_insert(1);
            let gridrank = *r;
            *r += 1;
            if attr(f, "rank").is_none() {
                set_attr(f, "rank", Value::Int(10 + gridrank));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_and_zooms() {
        assert_eq!(area_rank(0.0), 6);
        assert_eq!(area_rank(meters_to_world(2000.0).powi(2)), 5);
        assert_eq!(area_rank(meters_to_world(30_000.0).powi(2)), 1);
        assert_eq!(city_min_zoom(Some(1), PlaceType::City), 2);
        assert_eq!(city_min_zoom(Some(3), PlaceType::City), 3);
        assert_eq!(city_min_zoom(Some(7), PlaceType::Town), 6);
        assert_eq!(city_min_zoom(Some(9), PlaceType::Town), 7);
        assert_eq!(city_min_zoom(None, PlaceType::Village), 8);
        assert_eq!(city_min_zoom(None, PlaceType::Hamlet), 11);
        assert_eq!(city_min_zoom(None, PlaceType::Suburb), 11);
        assert_eq!(city_min_zoom(None, PlaceType::Quarter), 14);
        assert_eq!(city_min_zoom(None, PlaceType::Unknown), 14);
        assert_eq!(label_grid_limit(4), 4);
        assert_eq!(label_grid_limit(12), 14);
        assert_eq!(label_grid_limit(13), 0);
    }

    #[test]
    fn sort_keys() {
        // rank -> place -> population (larger first) -> name length
        let a = city_sort_key(Some(3), PlaceType::City, 0, "x");
        let b = city_sort_key(Some(4), PlaceType::City, 10_000_000, "x");
        assert!(a < b);
        let c = city_sort_key(None, PlaceType::City, 0, "x");
        let d = city_sort_key(None, PlaceType::Town, 1_000_000, "x");
        assert!(c < d);
        let e = city_sort_key(None, PlaceType::Town, 1_000_000, "x");
        let f = city_sort_key(None, PlaceType::Town, 1_000, "x");
        assert!(e < f);
        let g = city_sort_key(None, PlaceType::Town, 1_000, "ab");
        assert!(f < g);
        // Same value as Planetiler (no rank, UNKNOWN, population 0, empty name -> maximum)
        assert_eq!(
            city_sort_key(None, PlaceType::Unknown, 0, ""),
            15 * 16 * 256 * 32 + 8 * 256 * 32 + 255 * 32 - (1 << 21)
        );
        // Island sort keys are equal regardless of area (behavior of Planetiler's SortKey.orderByLog)
        let island = |a: f64| {
            SortKey::new()
                .then_by_log_max(a, 1.0, MIN_ISLAND_WORLD_AREA)
                .get()
        };
        assert_eq!(island(1e-10), island(1e-15));
    }

    #[test]
    fn grid_ranks_and_limits() {
        let shared = Arc::new(Shared {
            languages: vec![],
            max_zoom: 14,
            natural_earth_source: "natural_earth".into(),
            options: Default::default(),
        });
        let mut registry = LayerRegistry::new();
        let layer = Place::new(&shared, &mut registry);
        let feat = |rank: Option<i64>, city: bool| {
            let mut attrs = vec![("class".to_string(), Value::from("town"))];
            if let Some(r) = rank {
                attrs.push(("rank".into(), Value::Int(r)));
            }
            if city {
                attrs.push((GRID_ATTR.into(), Value::Int(1)));
                if rank.is_none() {
                    attrs.push((LIMIT_ATTR.into(), Value::Int(1)));
                }
            }
            TileFeature {
                id: 0,
                sort_key: 0,
                attrs,
                geometry: planetore_core::TileGeometry::Point(vec![[0, 0]]),
            }
        };
        // z8: up to 4 per cell; cities with rank count too (but are never dropped)
        let mut fs = vec![
            feat(Some(5), true),
            feat(None, true),
            feat(None, true),
            feat(None, true),
            feat(None, true),
            feat(Some(2), false),
        ];
        let groups = vec![Some(1), Some(1), Some(1), Some(1), Some(1), Some(1)];
        layer.postprocess(TileCoord::new(8, 0, 0), &mut fs, &groups);
        let ranks: Vec<i64> = fs
            .iter()
            .map(|f| match attr(f, "rank") {
                Some(Value::Int(r)) => *r,
                _ => -1,
            })
            .collect();
        // 1 city with rank + 3 without = 4; non-grid features such as islands are counted separately
        assert_eq!(ranks, vec![5, 12, 13, 14, 2]);
    }
}
