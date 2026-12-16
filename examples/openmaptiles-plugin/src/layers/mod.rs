//! OpenMapTiles layers
//!
//! One file per layer, each ported from `layers/*.java` in planetiler-openmaptiles.
//! `aeroway` is simple enough to live in the schema YAML (examples/openmaptiles-plugin/schema.yaml).

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use planetore_core::{LayerId, LayerInfo, LayerRegistry};

use crate::{OmtLayer, Shared};

pub mod aerodrome_label;
pub mod boundary;
pub mod building;
pub mod housenumber;
pub mod landcover;
pub mod landuse;
pub mod mountain_peak;
pub mod park;
pub mod place;
pub mod poi;
pub mod transportation;
pub mod transportation_name;
pub mod water;
pub mod water_name;
pub mod waterway;

/// Layers produced by this plugin (in OpenMapTiles order)
pub const NAMES: &[&str] = &[
    "water",
    "waterway",
    "landcover",
    "landuse",
    "mountain_peak",
    "park",
    "boundary",
    "transportation",
    "building",
    "water_name",
    "transportation_name",
    "place",
    "housenumber",
    "poi",
    "aerodrome_label",
];

/// Registers a layer
pub fn register(
    registry: &mut LayerRegistry,
    name: &str,
    description: &str,
    zooms: (u8, u8),
    fields: &[(&str, &str)],
    max_zoom: u8,
) -> LayerId {
    let mut info = LayerInfo::new(name);
    info.description = description.to_string();
    info.min_zoom = zooms.0.min(max_zoom);
    info.max_zoom = zooms.1.min(max_zoom);
    info.fields = fields
        .iter()
        .map(|(k, t)| (k.to_string(), t.to_string()))
        .collect::<BTreeMap<_, _>>();
    registry.add(info)
}

/// Field types of the name attributes (as produced by `util::names`)
pub fn name_fields(shared: &Shared) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = [
        "name",
        "name_en",
        "name_de",
        "name:latin",
        "name:nonlatin",
        "name_int",
    ]
    .iter()
    .map(|k| (k.to_string(), "String".to_string()))
    .collect();
    for l in &shared.languages {
        v.push((format!("name:{l}"), "String".into()));
    }
    v
}

/// Adds the name attributes to a layer's field types
pub fn add_name_fields(registry: &mut LayerRegistry, id: LayerId, shared: &Shared) {
    let info = registry.get_mut(id);
    for (k, t) in name_fields(shared) {
        info.fields.insert(k, t);
    }
}

/// Creates and registers the layers for which `wanted` returns true
pub fn create(
    shared: &Arc<Shared>,
    registry: &mut LayerRegistry,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<Arc<dyn OmtLayer>>> {
    let mut out: Vec<Arc<dyn OmtLayer>> = Vec::new();
    // Registration order is the layer order in tiles (OpenMapTiles order)
    let mut transportation_done = false;
    for name in NAMES.iter().copied().filter(|n| wanted(n)) {
        let layer: Arc<dyn OmtLayer> = match name {
            // transportation_name shares transportation's route table and classification, so
            // both are created together
            "transportation" | "transportation_name" => {
                if !transportation_done {
                    transportation::create(shared, registry, wanted, &mut out);
                    transportation_done = true;
                }
                continue;
            }
            "landuse" => Arc::new(landuse::Landuse::new(shared, registry)),
            "park" => Arc::new(park::Park::new(shared, registry)),
            "building" => Arc::new(building::Building::new(shared, registry)),
            "housenumber" => Arc::new(housenumber::Housenumber::new(shared, registry)),
            "aerodrome_label" => Arc::new(aerodrome_label::AerodromeLabel::new(shared, registry)),
            "water" => Arc::new(water::Water::new(shared, registry)),
            "waterway" => Arc::new(waterway::Waterway::new(shared, registry)),
            "landcover" => Arc::new(landcover::Landcover::new(shared, registry)),
            "mountain_peak" => Arc::new(mountain_peak::MountainPeak::new(shared, registry)),
            "boundary" => Arc::new(boundary::Boundary::new(shared, registry)),
            "water_name" => Arc::new(water_name::WaterName::new(shared, registry)),
            "place" => Arc::new(place::Place::new(shared, registry)),
            "poi" => Arc::new(poi::Poi::new(shared, registry)),
            _ => unreachable!("{name}"),
        };
        out.push(layer);
    }
    Ok(out)
}
