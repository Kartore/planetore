//! planetore plugin producing an OpenMapTiles-compatible schema
//!
//! A Rust port of the Java implementation in
//! [openmaptiles/planetiler-openmaptiles](https://github.com/openmaptiles/planetiler-openmaptiles)
//! (BSD-3-Clause, © MapTiler.com & OpenMapTiles contributors). Layer definitions (which tags map
//! to which class, from which zoom) follow the [OpenMapTiles](https://github.com/openmaptiles/openmaptiles)
//! schema (CC-BY 4.0). Maps using tiles made with this plugin must credit "© OpenMapTiles" and
//! "© OpenStreetMap contributors". Full license text: `LICENSE-planetiler-openmaptiles.md`.
//!
//! Usage from a schema YAML:
//!
//! ```yaml
//! plugins:
//!   - name: openmaptiles
//!     # In read order (Natural Earth lakes and cities first, to be matched with OSM features)
//!     sources: [natural_earth, water_polygons, lake_centerlines, osm]
//!     languages: [en, ja]          # languages for name:xx (default: all OpenMapTiles languages)
//!     exclude_layers: [housenumber] # layers to omit (or pick layers with layers: [...])
//!     building_merge_z13: false     # same-named Planetiler argument (see the table below)
//! ```
//!
//! These planetiler-openmaptiles arguments are supported with the same names and defaults:
//!
//! | Name | Default | Description |
//! |---|---|---|
//! | `building_merge_z13` | true | Merge nearby buildings at z13 (false skips the costliest step) |
//! | `building_hide_outlines_with_parts` | false | hide_3d on buildings mostly covered by parts |
//! | `boundary_country_names` | true | Add left/right countries (adm0_l / adm0_r) to borders |
//! | `boundary_osm_only` | false | Only OSM boundaries, no Natural Earth even at low zooms |
//! | `transportation_z13_paths` | false | Emit unnamed path / track from z13 too |
//! | `transportation_name_brunnel` | false | Add brunnel to transportation_name (merges less) |
//! | `transportation_name_size_for_shield` | false | Keep lines with a ref from 6 px (for shields) |
//! | `transportation_name_limit_merge` | false | Don't merge different route relations or ramps |
//! | `transportation_name_minor_refs` | false | Without a ref, use refs of routes without network |
//! | `transliterate` | false | Transliterate name into name:latin if no Latin name (core Planetiler) |
//!
//! Source roles are determined by name (`osm` / `natural_earth` / `water_polygons` /
//! `lake_centerlines`). Map differently named sources with e.g. `source_roles: {osm: hokkaido}`.

pub mod layers;
pub mod util;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use planetore_core::{
    Feature, FinishedFeature, LayerId, LayerInfo, LayerRegistry, Plugin, RelationInfo,
    SourceFeature, TileCoord, TileFeature,
};
use serde::Deserialize;

pub use util::LabelGrid;

/// Role of a source
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Osm,
    NaturalEarth,
    WaterPolygons,
    LakeCenterlines,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Roles {
    #[serde(default = "default_osm")]
    osm: String,
    #[serde(default = "default_ne")]
    natural_earth: String,
    #[serde(default = "default_water")]
    water_polygons: String,
    #[serde(default = "default_lakes")]
    lake_centerlines: String,
}

fn default_osm() -> String {
    "osm".into()
}
fn default_ne() -> String {
    "natural_earth".into()
}
fn default_water() -> String {
    "water_polygons".into()
}
fn default_lakes() -> String {
    "lake_centerlines".into()
}

impl Default for Roles {
    fn default() -> Self {
        Self {
            osm: default_osm(),
            natural_earth: default_ne(),
            water_polygons: default_water(),
            lake_centerlines: default_lakes(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    source_roles: Roles,
    #[serde(default)]
    languages: Option<Vec<String>>,
    #[serde(default)]
    layers: Option<Vec<String>>,
    #[serde(default)]
    exclude_layers: Vec<String>,
    // planetiler-openmaptiles arguments (Options), listed inline because flatten does not work
    // together with deny_unknown_fields
    building_merge_z13: Option<bool>,
    building_hide_outlines_with_parts: Option<bool>,
    boundary_country_names: Option<bool>,
    boundary_osm_only: Option<bool>,
    transportation_z13_paths: Option<bool>,
    transportation_name_brunnel: Option<bool>,
    transportation_name_size_for_shield: Option<bool>,
    transportation_name_limit_merge: Option<bool>,
    transportation_name_minor_refs: Option<bool>,
    // Core Planetiler argument
    transliterate: Option<bool>,
}

impl Config {
    fn options(&self) -> Options {
        let d = Options::default();
        Options {
            building_merge_z13: self.building_merge_z13.unwrap_or(d.building_merge_z13),
            building_hide_outlines_with_parts: self
                .building_hide_outlines_with_parts
                .unwrap_or(d.building_hide_outlines_with_parts),
            boundary_country_names: self
                .boundary_country_names
                .unwrap_or(d.boundary_country_names),
            boundary_osm_only: self.boundary_osm_only.unwrap_or(d.boundary_osm_only),
            transportation_z13_paths: self
                .transportation_z13_paths
                .unwrap_or(d.transportation_z13_paths),
            transportation_name_brunnel: self
                .transportation_name_brunnel
                .unwrap_or(d.transportation_name_brunnel),
            transportation_name_size_for_shield: self
                .transportation_name_size_for_shield
                .unwrap_or(d.transportation_name_size_for_shield),
            transportation_name_limit_merge: self
                .transportation_name_limit_merge
                .unwrap_or(d.transportation_name_limit_merge),
            transportation_name_minor_refs: self
                .transportation_name_minor_refs
                .unwrap_or(d.transportation_name_minor_refs),
            transliterate: self.transliterate.unwrap_or(d.transliterate),
        }
    }
}

/// planetiler-openmaptiles arguments (same names and defaults)
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Merge nearby buildings at z13
    pub building_merge_z13: bool,
    /// Set hide_3d on buildings mostly covered by building:part
    pub building_hide_outlines_with_parts: bool,
    /// Add left/right countries to country borders
    pub boundary_country_names: bool,
    /// Use only OSM boundaries, even at low zooms
    pub boundary_osm_only: bool,
    /// Emit unnamed path / track from z13 too
    pub transportation_z13_paths: bool,
    /// Add brunnel to transportation_name
    pub transportation_name_brunnel: bool,
    /// Keep lines with a ref if they are at least 6 px long
    pub transportation_name_size_for_shield: bool,
    /// Don't merge lines of different route relations, or ramps with non-ramps
    pub transportation_name_limit_merge: bool,
    /// Also use refs of route relations without network
    pub transportation_name_minor_refs: bool,
    /// Transliterate name into name:latin when there is no Latin name (Planetiler's `--transliterate`)
    pub transliterate: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            building_merge_z13: true,
            building_hide_outlines_with_parts: false,
            boundary_country_names: true,
            boundary_osm_only: false,
            transportation_z13_paths: false,
            transportation_name_brunnel: false,
            transportation_name_size_for_shield: false,
            transportation_name_limit_merge: false,
            transportation_name_minor_refs: false,
            transliterate: false,
        }
    }
}

/// Settings shared by all layer implementations
#[derive(Debug, Clone)]
pub struct Shared {
    /// Languages for `name:xx`
    pub languages: Vec<String>,
    pub max_zoom: u8,
    /// Name of the Natural Earth source (for emitting its features in [`OmtLayer::finish_source`])
    pub natural_earth_source: String,
    pub options: Options,
}

/// One OpenMapTiles layer (corresponds to a handler of Planetiler's `ForwardingProfile`)
///
/// All methods are called concurrently from multiple threads.
pub trait OmtLayer: Send + Sync {
    /// Layer that features are emitted to
    fn id(&self) -> LayerId;

    /// Whether OSM relation preprocessing is needed
    fn wants_relations(&self) -> bool {
        false
    }
    fn preprocess_relation(&self, _rel: &RelationInfo<'_>) {}

    /// OSM elements (nodes, ways, multipolygons)
    fn process_osm(&self, _f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {}
    /// Natural Earth features; `table` is the table name (e.g. "ne_10m_lakes")
    fn process_natural_earth(&self, _table: &str, _f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {
    }
    /// Water polygons from osmdata.openstreetmap.de
    fn process_water_polygon(&self, _f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {}
    /// Lake centerlines from osm-lakelines
    fn process_lake_centerline(&self, _f: &SourceFeature<'_>, _out: &mut Vec<Feature>) {}

    /// Called when a source has been fully read (`source` is its name, `role` its role)
    fn finish_source(&self, _source: &str, _role: Role, _out: &mut Vec<FinishedFeature>) {}

    /// Label thinning grid (applies to point features only)
    fn label_grid(&self) -> Option<LabelGrid> {
        None
    }

    /// Layer post-processing. `groups` holds each feature's grid cell (when
    /// [`OmtLayer::label_grid`] is set). Attributes starting with `_` are removed afterwards
    /// (use them as temporaries for post-processing).
    fn postprocess(
        &self,
        _tile: TileCoord,
        _features: &mut Vec<TileFeature>,
        _groups: &[Option<u64>],
    ) {
    }
}

/// The OpenMapTiles plugin
pub struct OpenMapTiles {
    roles: Roles,
    layers: Vec<Arc<dyn OmtLayer>>,
    /// Layer name -> index into `layers` (post-processing looks layers up by name)
    by_name: HashMap<String, usize>,
    grids: HashMap<LayerId, LabelGrid>,
}

impl OpenMapTiles {
    /// Creates the plugin and registers its layers in `registry`
    pub fn new(
        options: &serde_json::Map<String, serde_json::Value>,
        registry: &mut LayerRegistry,
        max_zoom: u8,
    ) -> Result<Self> {
        let config: Config = serde_json::from_value(serde_json::Value::Object(options.clone()))
            .context("openmaptiles plugin options")?;
        let shared = Arc::new(Shared {
            languages: config
                .languages
                .clone()
                .unwrap_or_else(|| util::OMT_LANGUAGES.iter().map(|s| s.to_string()).collect()),
            max_zoom,
            natural_earth_source: config.source_roles.natural_earth.clone(),
            options: config.options(),
        });
        for n in config.layers.iter().flatten().chain(&config.exclude_layers) {
            if !layers::NAMES.contains(&n.as_str()) {
                bail!("openmaptiles: unknown layer '{n}'");
            }
        }
        let wanted = |name: &str| {
            config
                .layers
                .as_ref()
                .is_none_or(|l| l.iter().any(|n| n == name))
                && !config.exclude_layers.iter().any(|n| n == name)
        };
        let made = layers::create(&shared, registry, &wanted)?;
        let mut by_name = HashMap::new();
        let mut grids = HashMap::new();
        for (i, l) in made.iter().enumerate() {
            by_name.insert(registry.get(l.id()).name.clone(), i);
            if let Some(g) = l.label_grid() {
                grids.insert(l.id(), g);
            }
        }
        Ok(Self {
            roles: config.source_roles,
            layers: made,
            by_name,
            grids,
        })
    }

    fn role(&self, source: &str) -> Option<Role> {
        let r = &self.roles;
        if source == r.osm {
            Some(Role::Osm)
        } else if source == r.natural_earth {
            Some(Role::NaturalEarth)
        } else if source == r.water_polygons {
            Some(Role::WaterPolygons)
        } else if source == r.lake_centerlines {
            Some(Role::LakeCenterlines)
        } else {
            None
        }
    }
}

impl Plugin for OpenMapTiles {
    /// Tile x/y only matter for the label grid (points), which does not affect fully covered tiles
    fn fill_tiles_ignore_position(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "openmaptiles"
    }

    /// Water polygons from z6 (fills the sea in edge tiles beyond the extent). Like Planetiler,
    /// Natural Earth is only read where it intersects the extent's bbox (so countries and lakes
    /// outside the extent do not show at low zooms)
    fn source_min_zoom(&self, source: &str) -> Option<u8> {
        match self.role(source)? {
            Role::WaterPolygons => Some(6),
            _ => None,
        }
    }

    fn wants_relations(&self) -> bool {
        self.layers.iter().any(|l| l.wants_relations())
    }

    fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        if self.role(rel.source) != Some(Role::Osm) {
            return;
        }
        for l in &self.layers {
            if l.wants_relations() {
                l.preprocess_relation(rel);
            }
        }
    }

    fn process_feature(&self, f: &SourceFeature<'_>, out: &mut Vec<Feature>) {
        let Some(role) = self.role(f.source) else {
            return;
        };
        for l in &self.layers {
            match role {
                Role::Osm => l.process_osm(f, out),
                Role::NaturalEarth => l.process_natural_earth(f.source_layer.unwrap_or(""), f, out),
                Role::WaterPolygons => l.process_water_polygon(f, out),
                Role::LakeCenterlines => l.process_lake_centerline(f, out),
            }
        }
    }

    fn finish_source(&self, source: &str, out: &mut Vec<FinishedFeature>) {
        let Some(role) = self.role(source) else {
            return;
        };
        for l in &self.layers {
            l.finish_source(source, role, out);
        }
    }

    fn postprocess_layer(
        &self,
        tile: TileCoord,
        info: &LayerInfo,
        features: &mut Vec<TileFeature>,
    ) {
        let Some(&i) = self.by_name.get(&info.name) else {
            return;
        };
        let l = &self.layers[i];
        let groups = util::apply_label_grid(tile, self.grids.get(&l.id()), features);
        l.postprocess(tile, features, &groups);
        for f in features.iter_mut() {
            f.attrs.retain(|(k, _)| !k.starts_with('_'));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(j: serde_json::Value) -> Result<Config, serde_json::Error> {
        serde_json::from_value(j)
    }

    #[test]
    fn options_default_like_planetiler() {
        let o = config(serde_json::json!({})).unwrap().options();
        assert!(o.building_merge_z13 && o.boundary_country_names);
        assert!(!o.building_hide_outlines_with_parts);
        assert!(!o.boundary_osm_only && !o.transportation_z13_paths);
        let o = config(serde_json::json!({
            "building_merge_z13": false,
            "transportation_z13_paths": true,
            "boundary_osm_only": true,
        }))
        .unwrap()
        .options();
        assert!(!o.building_merge_z13 && o.transportation_z13_paths && o.boundary_osm_only);
        assert!(o.boundary_country_names);
        let o = config(serde_json::json!({
            "transportation_name_brunnel": true,
            "transportation_name_limit_merge": true,
        }))
        .unwrap()
        .options();
        assert!(o.transportation_name_brunnel && o.transportation_name_limit_merge);
        assert!(!o.transportation_name_size_for_shield && !o.transportation_name_minor_refs);
        // Unknown arguments are an error
        let e = config(serde_json::json!({"transportation_name_abbreviate": true})).unwrap_err();
        assert!(e.to_string().contains("unknown field"), "{e}");
    }
}
