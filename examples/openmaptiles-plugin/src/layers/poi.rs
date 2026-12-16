//! poi: points for shops, facilities, stations, bus stops etc.
//!
//! Source: planetiler-openmaptiles `layers/Poi.java` (BSD-3-Clause),
//! OpenMapTiles `layers/poi` (CC-BY 4.0)
//!
//! Emitted from OSM nodes and polygons (polygons at the centroid if convex, else at a point inside).
//! class derives from subclass (the tag value) via FieldMappings.Class; features are ordered by
//! class importance and whether they have a name. rank is the order within the 64 px label grid
//! cell. In each group of stops sharing uic_ref, name, network and operator, one representative
//! gets agg_stop=1 (emitted after OSM is fully read).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use planetore_core::measure::{area, centroid_if_convex};
use planetore_core::{
    Feature, FinishedFeature, Geometry, GeometryType, LayerId, LayerRegistry, SourceFeature,
    TileCoord, TileFeature,
};

use super::{add_name_fields, register};
use crate::util::{
    FeatureExt, LabelGrid, min_zoom_for_source_size, names_from, new_feature, non_empty,
    parse_bool, parse_long, rank_in_label_grid,
};
use crate::{OmtLayer, Role, Shared};

const BUFFER: f64 = 64.0;

/// Tables osm_poi_point / osm_poi_polygon (imposm3 mapping).
/// The first matching key becomes mapping_key and its value the subclass.
const MAPPING: &[(&str, &[&str])] = &[
    ("aerialway", &["station"]),
    (
        "amenity",
        &[
            "arts_centre",
            "atm",
            "bank",
            "bar",
            "bbq",
            "bicycle_parking",
            "bicycle_rental",
            "biergarten",
            "bus_station",
            "cafe",
            "charging_station",
            "cinema",
            "clinic",
            "college",
            "community_centre",
            "courthouse",
            "dentist",
            "doctors",
            "drinking_water",
            "fast_food",
            "ferry_terminal",
            "fire_station",
            "food_court",
            "fuel",
            "grave_yard",
            "hospital",
            "ice_cream",
            "kindergarten",
            "library",
            "marketplace",
            "motorcycle_parking",
            "nightclub",
            "nursing_home",
            "parking",
            "pharmacy",
            "place_of_worship",
            "police",
            "parcel_locker",
            "post_box",
            "post_office",
            "prison",
            "pub",
            "public_building",
            "recycling",
            "restaurant",
            "school",
            "shelter",
            "swimming_pool",
            "taxi",
            "telephone",
            "theatre",
            "toilets",
            "townhall",
            "university",
            "veterinary",
            "waste_basket",
        ],
    ),
    (
        "barrier",
        &[
            "bollard",
            "border_control",
            "cycle_barrier",
            "gate",
            "lift_gate",
            "sally_port",
            "stile",
            "toll_booth",
        ],
    ),
    ("building", &["dormitory"]),
    ("highway", &["bus_stop"]),
    ("historic", &["monument", "castle", "ruins"]),
    (
        "landuse",
        &[
            "basin",
            "brownfield",
            "cemetery",
            "reservoir",
            "winter_sports",
        ],
    ),
    (
        "leisure",
        &[
            "dog_park",
            "escape_game",
            "garden",
            "golf_course",
            "ice_rink",
            "hackerspace",
            "marina",
            "miniature_golf",
            "park",
            "pitch",
            "playground",
            "sports_centre",
            "stadium",
            "swimming_area",
            "swimming_pool",
            "water_park",
        ],
    ),
    (
        "office",
        &[
            "accountant",
            "advertising_agency",
            "architect",
            "association",
            "bail_bond_agent",
            "charity",
            "company",
            "construction_company",
            "consulting",
            "cooperative",
            "courier",
            "coworking",
            "diplomatic",
            "educational_institution",
            "employment_agency",
            "energy_supplier",
            "engineer",
            "estate_agent",
            "financial",
            "financial_advisor",
            "forestry",
            "foundation",
            "geodesist",
            "government",
            "graphic_design",
            "guide",
            "harbour_master",
            "health_insurance",
            "insurance",
            "interior_design",
            "it",
            "lawyer",
            "logistics",
            "marketing",
            "moving_company",
            "newspaper",
            "ngo",
            "notary",
            "physician",
            "political_party",
            "private_investigator",
            "property_management",
            "publisher",
            "quango",
            "religion",
            "research",
            "security",
            "surveyor",
            "tax_advisor",
            "taxi",
            "telecommunication",
            "therapist",
            "translator",
            "travel_agent",
            "tutoring",
            "union",
            "university",
            "water_utility",
            "web_design",
            "wedding_planner",
        ],
    ),
    (
        "railway",
        &[
            "halt",
            "station",
            "subway_entrance",
            "train_station_entrance",
            "tram_stop",
        ],
    ),
    (
        "shop",
        &[
            "accessories",
            "alcohol",
            "antiques",
            "art",
            "bag",
            "bakery",
            "beauty",
            "bed",
            "beverages",
            "bicycle",
            "books",
            "boutique",
            "butcher",
            "camera",
            "car",
            "car_repair",
            "car_parts",
            "carpet",
            "charity",
            "chemist",
            "chocolate",
            "clothes",
            "coffee",
            "computer",
            "confectionery",
            "convenience",
            "copyshop",
            "cosmetics",
            "deli",
            "delicatessen",
            "department_store",
            "doityourself",
            "dry_cleaning",
            "electronics",
            "erotic",
            "fabric",
            "florist",
            "frozen_food",
            "furniture",
            "garden_centre",
            "general",
            "gift",
            "greengrocer",
            "hairdresser",
            "hardware",
            "hearing_aids",
            "hifi",
            "ice_cream",
            "interior_decoration",
            "jewelry",
            "kiosk",
            "lamps",
            "laundry",
            "locksmith",
            "mall",
            "massage",
            "mobile_phone",
            "motorcycle",
            "music",
            "musical_instrument",
            "newsagent",
            "optician",
            "outdoor",
            "paint",
            "perfume",
            "perfumery",
            "pet",
            "photo",
            "second_hand",
            "shoes",
            "sports",
            "stationery",
            "supermarket",
            "tailor",
            "tattoo",
            "ticket",
            "tobacco",
            "toys",
            "travel_agency",
            "video",
            "video_games",
            "watches",
            "weapons",
            "wholesale",
            "wine",
        ],
    ),
    (
        "sport",
        &[
            "american_football",
            "archery",
            "athletics",
            "australian_football",
            "badminton",
            "baseball",
            "basketball",
            "beachvolleyball",
            "billiards",
            "bmx",
            "boules",
            "bowls",
            "boxing",
            "canadian_football",
            "canoe",
            "chess",
            "climbing",
            "climbing_adventure",
            "cricket",
            "cricket_nets",
            "croquet",
            "curling",
            "cycling",
            "disc_golf",
            "diving",
            "dog_racing",
            "equestrian",
            "fatsal",
            "field_hockey",
            "free_flying",
            "gaelic_games",
            "golf",
            "gymnastics",
            "handball",
            "hockey",
            "horse_racing",
            "horseshoes",
            "ice_hockey",
            "ice_stock",
            "judo",
            "karting",
            "korfball",
            "long_jump",
            "model_aerodrome",
            "motocross",
            "motor",
            "multi",
            "netball",
            "orienteering",
            "paddle_tennis",
            "paintball",
            "paragliding",
            "pelota",
            "racquet",
            "rc_car",
            "rowing",
            "rugby",
            "rugby_league",
            "rugby_union",
            "running",
            "sailing",
            "scuba_diving",
            "shooting",
            "shooting_range",
            "skateboard",
            "skating",
            "skiing",
            "soccer",
            "surfing",
            "swimming",
            "table_soccer",
            "table_tennis",
            "team_handball",
            "tennis",
            "toboggan",
            "volleyball",
            "water_ski",
            "yoga",
        ],
    ),
    (
        "zoo",
        &[
            "enclosure",
            "petting_zoo",
            "aviary",
            "wildlife_park",
            "birds",
            "safari_park",
            "butterfly",
            "falconry",
            "reptile",
            "terrarium",
        ],
    ),
    (
        "tourism",
        &[
            "alpine_hut",
            "aquarium",
            "artwork",
            "attraction",
            "bed_and_breakfast",
            "camp_site",
            "caravan_site",
            "chalet",
            "gallery",
            "guest_house",
            "hostel",
            "hotel",
            "information",
            "motel",
            "museum",
            "picnic_site",
            "theme_park",
            "viewpoint",
            "zoo",
        ],
    ),
    ("waterway", &["dock"]),
];

/// (mapping_key, subclass)
fn mapping<'a>(f: &SourceFeature<'a>) -> Option<(&'static str, &'a str)> {
    MAPPING.iter().find_map(|(k, values)| {
        let v = f.tag(k)?;
        values.contains(&v).then_some((*k, v))
    })
}

/// subclass -> class (FieldMappings.Class; first matching rule wins, else the subclass itself)
pub fn poi_class<'a>(subclass: &'a str, mapping_key: &str) -> &'a str {
    // Distinguish amenity=university from office=university, which share the subclass
    if mapping_key == "amenity" && subclass == "university" {
        return "college";
    }
    match subclass {
        "accessories"
        | "antiques"
        | "beauty"
        | "bed"
        | "boutique"
        | "camera"
        | "carpet"
        | "charity"
        | "chemist"
        | "chocolate"
        | "coffee"
        | "computer"
        | "convenience"
        | "confectionery"
        | "copyshop"
        | "cosmetics"
        | "garden_centre"
        | "doityourself"
        | "erotic"
        | "electronics"
        | "fabric"
        | "florist"
        | "frozen_food"
        | "furniture"
        | "video_games"
        | "video"
        | "general"
        | "gift"
        | "hardware"
        | "hearing_aids"
        | "hifi"
        | "interior_decoration"
        | "jewelry"
        | "kiosk"
        | "locksmith"
        | "lamps"
        | "mall"
        | "massage"
        | "motorcycle"
        | "mobile_phone"
        | "newsagent"
        | "optician"
        | "outdoor"
        | "paint"
        | "perfumery"
        | "perfume"
        | "pet"
        | "photo"
        | "second_hand"
        | "shoes"
        | "sports"
        | "stationery"
        | "tailor"
        | "tattoo"
        | "ticket"
        | "tobacco"
        | "toys"
        | "travel_agency"
        | "watches"
        | "weapons"
        | "wholesale" => "shop",
        "accountant"
        | "advertising_agency"
        | "architect"
        | "association"
        | "bail_bond_agent"
        | "company"
        | "construction_company"
        | "consulting"
        | "cooperative"
        | "courier"
        | "coworking"
        | "diplomatic"
        | "educational_institution"
        | "employment_agency"
        | "energy_supplier"
        | "engineer"
        | "estate_agent"
        | "financial"
        | "financial_advisor"
        | "forestry"
        | "foundation"
        | "geodesist"
        | "government"
        | "graphic_design"
        | "guide"
        | "harbour_master"
        | "health_insurance"
        | "insurance"
        | "interior_design"
        | "it"
        | "lawyer"
        | "logistics"
        | "marketing"
        | "moving_company"
        | "newspaper"
        | "ngo"
        | "notary"
        | "physician"
        | "political_party"
        | "private_investigator"
        | "property_management"
        | "publisher"
        | "quango"
        | "religion"
        | "research"
        | "security"
        | "surveyor"
        | "tax_advisor"
        | "taxi"
        | "telecommunication"
        | "therapist"
        | "translator"
        | "travel_agent"
        | "tutoring"
        | "union"
        | "university"
        | "water_utility"
        | "web_design"
        | "wedding_planner" => "office",
        "townhall" | "public_building" | "courthouse" | "community_centre" => "town_hall",
        "golf" | "golf_course" | "miniature_golf" => "golf",
        "fast_food" | "food_court" => "fast_food",
        "park" | "bbq" => "park",
        "bus_stop" | "bus_station" => "bus",
        "station" if mapping_key == "railway" => "railway",
        "halt" | "tram_stop" | "subway" => "railway",
        "station" if mapping_key == "aerialway" => "aerialway",
        "subway_entrance" | "train_station_entrance" => "entrance",
        "camp_site" | "caravan_site" => "campsite",
        "laundry" | "dry_cleaning" => "laundry",
        "supermarket" | "deli" | "delicatessen" | "department_store" | "greengrocer"
        | "marketplace" => "grocery",
        "books" | "library" => "library",
        "college" => "college",
        "hotel" | "motel" | "bed_and_breakfast" | "guest_house" | "hostel" | "chalet"
        | "alpine_hut" | "dormitory" => "lodging",
        "ice_cream" => "ice_cream",
        "post_box" | "post_office" | "parcel_locker" => "post",
        "cafe" => "cafe",
        "school" | "kindergarten" => "school",
        "alcohol" | "beverages" | "wine" => "alcohol_shop",
        "bar" | "nightclub" => "bar",
        "marina" | "dock" => "harbor",
        "car" | "car_repair" | "car_parts" => "car",
        "hospital" | "nursing_home" | "clinic" => "hospital",
        "grave_yard" | "cemetery" => "cemetery",
        "attraction" | "viewpoint" => "attraction",
        "biergarten" | "pub" => "beer",
        "music" | "musical_instrument" => "music",
        "american_football" | "stadium" | "soccer" => "stadium",
        "art" | "artwork" | "gallery" | "arts_centre" => "art_gallery",
        "bag" | "clothes" => "clothing_store",
        "swimming_area" | "swimming" => "swimming",
        "castle" | "ruins" => "castle",
        "atm" => "atm",
        "fuel" | "charging_station" => "fuel",
        // The Java table misspells it as "enclosure'", so enclosure never maps to zoo
        "zoo" | "petting_zoo" | "aviary" | "wildlife_park" | "birds" | "safari_park"
        | "butterfly" | "falconry" | "reptile" | "terrarium" => "zoo",
        _ => subclass,
    }
}

/// Class importance (lower first)
pub fn poi_class_rank(class: &str) -> i32 {
    match class {
        "hospital" => 20,
        "railway" => 40,
        "bus" => 50,
        "attraction" => 70,
        "harbor" => 75,
        "college" => 80,
        "school" => 85,
        "stadium" => 90,
        "zoo" => 95,
        "town_hall" => 100,
        "campsite" => 110,
        "cemetery" => 115,
        "park" => 120,
        "library" => 130,
        "police" => 135,
        "post" => 140,
        "golf" => 150,
        "shop" => 400,
        "grocery" => 500,
        "fast_food" => 600,
        "clothing_store" => 700,
        "bar" => 800,
        _ => 1_000,
    }
}

fn poi_min_zoom(subclass: &str, mapping_key: &str) -> u8 {
    let low = (subclass == "station" && mapping_key == "railway")
        || subclass == "halt"
        || subclass == "ferry_terminal";
    if low { 12 } else { 14 }
}

/// Subclass precedence when choosing the agg_stop representative
const AGG_STOP_SUBCLASS_ORDER: &[&str] = &["subway", "tram_stop", "bus_station", "bus_stop"];

fn agg_stop_order(subclass: &str) -> i32 {
    AGG_STOP_SUBCLASS_ORDER
        .iter()
        .position(|s| *s == subclass)
        .map_or(-1, |i| i as i32)
}

/// One stop of an agg_stop group (feature before agg_stop is set)
struct Stop {
    feature: Feature,
    subclass: String,
    id: i64,
    point: [f64; 2],
}

/// Group representative: among stops with the top subclass, the one nearest the group centroid
/// (smaller ID on ties)
fn nearest_stop(stops: &[Stop]) -> Option<usize> {
    let best = stops.iter().map(|s| agg_stop_order(&s.subclass)).min()?;
    let n = stops.len() as f64;
    let cx = stops.iter().map(|s| s.point[0]).sum::<f64>() / n;
    let cy = stops.iter().map(|s| s.point[1]).sum::<f64>() / n;
    let mut nearest: Option<(usize, f64)> = None;
    for (i, s) in stops.iter().enumerate() {
        if agg_stop_order(&s.subclass) != best {
            continue;
        }
        let d = ((s.point[0] - cx).powi(2) + (s.point[1] - cy).powi(2)).sqrt();
        let better = match nearest {
            None => true,
            Some((j, md)) => d < md || (d == md && s.id < stops[j].id),
        };
        if better {
            nearest = Some((i, d));
        }
    }
    nearest.map(|(i, _)| i)
}

pub struct Poi {
    id: LayerId,
    shared: Arc<Shared>,
    agg_stops: Mutex<HashMap<String, Vec<Stop>>>,
}

impl Poi {
    pub fn new(shared: &Arc<Shared>, registry: &mut LayerRegistry) -> Self {
        let id = register(
            registry,
            "poi",
            "Points of interests containing a of a variety of OpenStreetMap tags. Mostly contains \
             amenities, sport, shop and tourist POIs.",
            (0, 14),
            &[
                ("class", "String"),
                ("subclass", "String"),
                ("rank", "Number"),
                ("agg_stop", "Number"),
                ("level", "Number"),
                ("layer", "Number"),
                ("indoor", "Number"),
            ],
            shared.max_zoom,
        );
        add_name_fields(registry, id, shared);
        Self {
            id,
            shared: shared.clone(),
            agg_stops: Mutex::new(HashMap::new()),
        }
    }

    /// Builds the feature (Java's setupPoiFeature). `size` is the source polygon size
    /// (sqrt of area; 0 for points)
    fn setup(
        &self,
        f: &SourceFeature<'_>,
        mapping_key: &str,
        raw: &str,
        g: Geometry,
        size: f64,
    ) -> Feature {
        let mut raw_subclass = raw;
        if raw_subclass == "station" && f.tag("station") == Some("subway") {
            raw_subclass = "subway";
        }
        if raw_subclass == "station" && f.tag("funicular") == Some("yes") {
            raw_subclass = "halt";
        }

        // Unnamed ATMs are named after operator or network
        let mut name: Option<String> = non_empty(f.tag("name")).map(str::to_string);
        if raw_subclass == "atm" && name.is_none() {
            name = non_empty(f.tag("operator"))
                .or(non_empty(f.tag("network")))
                .map(str::to_string);
        }
        // Unnamed charging stations / parcel lockers are named brand or operator plus ref
        if matches!(raw_subclass, "charging_station" | "parcel_locker") && name.is_none() {
            let base = non_empty(f.tag("brand")).or(non_empty(f.tag("operator")));
            name = match (base, non_empty(f.tag("ref"))) {
                (Some(b), Some(r)) => Some(format!("{b} {r}")),
                (Some(b), None) => Some(b.to_string()),
                (None, Some(r)) => Some(r.to_string()),
                (None, None) => None,
            };
        }

        let subclass = match raw_subclass {
            "information" => non_empty(f.tag("information")),
            "place_of_worship" => non_empty(f.tag("religion")),
            "pitch" => non_empty(f.tag("sport")),
            s => Some(s),
        };
        let class = poi_class(raw_subclass, mapping_key);
        let rank_order = poi_class_rank(class) + if name.is_none() { 2000 } else { 0 };

        let mut min_zoom = poi_min_zoom(raw, mapping_key);
        if matches!(raw_subclass, "university" | "college") {
            // Universities of at least ~1/10 of a tile (80 px square) from z10
            min_zoom = 10.max(min_zoom_for_source_size(size, 80.0, 13));
        }

        let name_ref = name.as_deref();
        let names = names_from(
            |k| {
                if k == "name" {
                    name_ref
                } else {
                    non_empty(f.tag(k))
                }
            },
            f.tags,
            &self.shared,
        );
        let layer = parse_long(f.tag("layer")).unwrap_or(0);
        new_feature(self.id, f, g)
            .buffer(BUFFER)
            .attr("class", class)
            .attr("subclass", subclass)
            .attr("layer", (layer != 0).then_some(layer))
            .attr("level", parse_long(f.tag("level")))
            .attr("indoor", parse_bool(f.tag("indoor")).then_some(1i64))
            .attrs(names)
            .sort_key(rank_order)
            .min_zoom(min_zoom)
    }
}

impl OmtLayer for Poi {
    fn id(&self) -> LayerId {
        self.id
    }

    fn process_osm(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let is_point = f.can_be(GeometryType::Point);
        if !is_point && !f.can_be(GeometryType::Polygon) {
            return;
        }
        let Some((key, subclass)) = mapping(f) else {
            return;
        };
        if is_point {
            let Some(g) = f.geometry_as(GeometryType::Point) else {
                return;
            };
            let feature = self.setup(f, key, subclass, g.clone(), 0.0);
            match f.tag("uic_ref") {
                // Stop groups are emitted after OSM is read, once the representative is known
                Some(uic_ref) if AGG_STOP_SUBCLASS_ORDER.contains(&subclass) => {
                    let Geometry::Point(ps) = &g else {
                        return;
                    };
                    let Some(&point) = ps.first() else {
                        return;
                    };
                    let k = [
                        uic_ref,
                        non_empty(f.tag("name")).unwrap_or(""),
                        non_empty(f.tag("network")).unwrap_or(""),
                        non_empty(f.tag("operator")).unwrap_or(""),
                    ]
                    .concat();
                    self.agg_stops
                        .lock()
                        .unwrap()
                        .entry(k)
                        .or_default()
                        .push(Stop {
                            feature,
                            subclass: subclass.to_string(),
                            id: f.id,
                            point,
                        });
                }
                _ => out.push(feature),
            }
        } else {
            let Some(poly) = f.geometry_as(GeometryType::Polygon) else {
                return;
            };
            let Some(p) = centroid_if_convex(&poly) else {
                return;
            };
            let size = area(&poly).max(0.0).sqrt();
            out.push(self.setup(f, key, subclass, Geometry::Point(vec![p]), size));
        }
    }

    fn finish_source(&self, source: &str, role: Role, out: &mut Vec<FinishedFeature>) {
        if role != Role::Osm {
            return;
        }
        let sets = std::mem::take(&mut *self.agg_stops.lock().unwrap());
        for (_, mut stops) in sets {
            // Deterministic regardless of read order (which depends on threading)
            stops.sort_by_key(|s| s.feature.id);
            let nearest = if stops.len() == 1 {
                Some(0)
            } else {
                nearest_stop(&stops)
            };
            for (i, s) in stops.into_iter().enumerate() {
                let agg = (Some(i) == nearest).then_some(1i64);
                out.push(FinishedFeature {
                    source: source.to_string(),
                    feature: s.feature.attr("agg_stop", agg),
                });
            }
        }
    }

    fn label_grid(&self) -> Option<LabelGrid> {
        Some(LabelGrid {
            max_zoom: 14,
            size_px: 64.0,
            limit: |_| 0,
        })
    }

    fn postprocess(&self, _: TileCoord, features: &mut Vec<TileFeature>, groups: &[Option<u64>]) {
        rank_in_label_grid(features, groups);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(poi_class("university", "amenity"), "college");
        assert_eq!(poi_class("university", "office"), "office");
        assert_eq!(poi_class("station", "railway"), "railway");
        assert_eq!(poi_class("station", "aerialway"), "aerialway");
        assert_eq!(poi_class("subway", "railway"), "railway");
        assert_eq!(poi_class("charity", "shop"), "shop");
        assert_eq!(poi_class("taxi", "amenity"), "office");
        assert_eq!(poi_class("enclosure", "zoo"), "enclosure");
        assert_eq!(poi_class("restaurant", "amenity"), "restaurant");
        assert_eq!(poi_class("convenience", "shop"), "shop");
        assert_eq!(poi_class("hotel", "tourism"), "lodging");
        assert_eq!(poi_class_rank("hospital"), 20);
        assert_eq!(poi_class_rank("restaurant"), 1000);
        assert_eq!(poi_min_zoom("station", "railway"), 12);
        assert_eq!(poi_min_zoom("station", "aerialway"), 14);
        assert_eq!(poi_min_zoom("ferry_terminal", "amenity"), 12);
    }

    #[test]
    fn agg_stop_representative() {
        let stop = |subclass: &str, id: i64, x: f64| Stop {
            feature: Feature::new(0, id as u64, Geometry::Point(vec![[x, 0.0]])),
            subclass: subclass.into(),
            id,
            point: [x, 0.0],
        };
        // bus_station outranks bus_stop; picks the bus_station nearest the centroid (x=2)
        let stops = vec![
            stop("bus_stop", 1, 2.0),
            stop("bus_station", 2, 0.0),
            stop("bus_station", 3, 3.0),
            stop("bus_stop", 4, 3.0),
        ];
        assert_eq!(nearest_stop(&stops), Some(2));
        // On equal distance, the smaller ID
        let stops = vec![stop("bus_stop", 5, 0.0), stop("bus_stop", 4, 2.0)];
        assert_eq!(nearest_stop(&stops), Some(1));
    }
}
