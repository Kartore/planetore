//! Plugin hooks.
//!
//! Hooks: relation preprocessing / feature processing / patch / layer post-processing / tile
//! post-processing / morphological analyzer. All default to no-ops. The schema YAML also runs as a
//! plugin implementing this trait.

use std::collections::BTreeMap;

use crate::feature::{Feature, LayerData, LayerId, RelationInfo, SourceFeature, TileFeature};
use crate::tileid::TileCoord;
pub use planetore_text::{Tokenizer, TokenizerOpener, TokenizerRequest};

/// Layer definition (also the PMTiles metadata `vector_layers`).
#[derive(Debug, Clone, PartialEq)]
pub struct LayerInfo {
    pub name: String,
    pub description: String,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Attribute name -> type ("String" / "Number" / "Boolean").
    pub fields: BTreeMap<String, String>,
    /// Also collect attribute names and types from emitted features into `fields`, when rules cannot
    /// determine them (`all_attributes`).
    pub fields_from_data: bool,
    /// Thin this layer's features when a tile exceeds
    /// [`crate::pipeline::BuildOptions::max_tile_bytes`].
    pub drop_as_needed: bool,
    /// When a tile exceeds the limit, merge this layer's features with equal attributes into
    /// multi-features before thinning (like tippecanoe's `--coalesce-densest-as-needed`; also at the
    /// max zoom).
    pub coalesce_as_needed: bool,
    /// Which features `drop_as_needed` drops first (default: dense points, small lines/polygons).
    pub drop_strategy: crate::thin::ThinStrategy,
    /// When a tile exceeds the limit, merge this layer's features into the shape of a nearby kept
    /// feature instead of dropping them (keeping that feature's attributes; tippecanoe's
    /// `--coalesce-{densest,fraction,smallest}-as-needed`). Like `drop_as_needed`, not at the max zoom.
    pub coalesce_strategy: Option<crate::thin::ThinStrategy>,
    /// MVT layer extent (default 4096; smaller values coarsen coordinates to save size).
    pub extent: u32,
}

impl LayerInfo {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            description: String::new(),
            min_zoom: 0,
            max_zoom: 14,
            fields: BTreeMap::new(),
            fields_from_data: false,
            drop_as_needed: false,
            coalesce_as_needed: false,
            drop_strategy: crate::thin::ThinStrategy::Auto,
            coalesce_strategy: None,
            extent: crate::geom::EXTENT,
        }
    }
}

/// Layer list. MVT layers are written in this order.
#[derive(Debug, Clone, Default)]
pub struct LayerRegistry {
    layers: Vec<LayerInfo>,
}

impl LayerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a layer, or returns the index of an existing one with the same name.
    pub fn add(&mut self, info: LayerInfo) -> LayerId {
        if let Some(id) = self.id(&info.name) {
            return id;
        }
        assert!(self.layers.len() < 4096, "too many layers");
        self.layers.push(info);
        (self.layers.len() - 1) as LayerId
    }

    pub fn id(&self, name: &str) -> Option<LayerId> {
        self.layers
            .iter()
            .position(|l| l.name == name)
            .map(|i| i as LayerId)
    }

    pub fn get(&self, id: LayerId) -> &LayerInfo {
        &self.layers[id as usize]
    }

    pub fn get_mut(&mut self, id: LayerId) -> &mut LayerInfo {
        &mut self.layers[id as usize]
    }

    pub fn iter(&self) -> impl Iterator<Item = &LayerInfo> {
        self.layers.iter()
    }

    pub fn len(&self) -> usize {
        self.layers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }
}

/// Feature emitted by [`Plugin::finish_source`].
#[derive(Debug, Clone)]
pub struct FinishedFeature {
    /// Source the feature is attributed to.
    pub source: String,
    pub feature: Feature,
}

/// Changes to one tile's patch-targeted features, made by [`Plugin::patch_tile`].
pub trait TilePatch {
    /// Patches one targeted feature (e.g. cuts its geometry); returns `false` to delete it.
    fn apply(&self, feature: &mut TileFeature) -> bool;
}

/// Plugin, compiled in as Rust code.
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;

    /// Whether relation preprocessing (OSM first pass) is needed. The first pass is skipped if no
    /// plugin needs it.
    fn wants_relations(&self) -> bool {
        false
    }

    /// Relation preprocessing. Plugins keep the results themselves (called from multiple threads).
    fn preprocess_relation(&self, _relation: &RelationInfo<'_>) {}

    /// Morphological analyzer for the schema's `segmenter: {engine: NAME}` when NAME is not built
    /// in (sudachi, lindera). Return `None` for engines this plugin does not provide; the opener
    /// runs on another thread. Called once, after the plugins are created
    fn tokenizer(&self, _request: &TokenizerRequest) -> Option<TokenizerOpener> {
        None
    }

    /// Lowest zoom at which this source emits features (`None` if it emits none or it is unknown).
    /// Used to fill edge tiles of `--bounds` beyond the bounds: external data is read over the bounds
    /// expanded to the tiles they touch at this zoom (cutting ocean polygons at the bbox would cut the
    /// sea off in edge tiles). If every plugin returns `None`, only features touching the bbox are read.
    fn source_min_zoom(&self, _source: &str) -> Option<u8> {
        None
    }

    /// Feature processing: emits tile features from an input feature.
    fn process_feature(&self, _feature: &SourceFeature<'_>, _out: &mut Vec<Feature>) {}

    /// Called when a source has been fully read. Emit features here that need the whole source first
    /// (e.g. Natural Earth lakes tagged with OSM IDs). Sources are read in definition order.
    fn finish_source(&self, _source: &str, _out: &mut Vec<FinishedFeature>) {}

    /// Called after all sources are read (after `finish_source`). Emit features here that need data
    /// collected from several sources.
    fn finish_all(&self, _out: &mut Vec<FinishedFeature>) {}

    /// Patch: whether features that `source` emits into `layer` are targets of this plugin's
    /// [`Self::patch_tile`]. Asked once per source and layer while reading; the answer is stored with
    /// the feature's records (at most the first 64 plugins can patch).
    fn patch_targets(&self, _source: &str, _layer: &LayerInfo) -> bool {
        false
    }

    /// Whole-feature patch: whether features that `source` emits into `layer` are checked with
    /// [`Self::patch_keep`] before tiling. Asked once per source and layer while reading.
    fn patch_checks(&self, _source: &str, _layer: &LayerInfo) -> bool {
        false
    }

    /// Whether to keep a feature [`Self::patch_checks`] selected (world coordinates, before
    /// tiling). `false` leaves it out of every tile at every zoom.
    fn patch_keep(&self, _feature: &Feature) -> bool {
        true
    }

    /// Whether this plugin may change tile `tile` (a cheap test, e.g. against a bounding box). Tiles
    /// no plugin changes are assembled exactly as without patches.
    fn patch_touches(&self, _tile: TileCoord) -> bool {
        false
    }

    /// Patch for tile `tile`, applied to the targeted features right after decoding (before layer
    /// post-processing). Called only when [`Self::patch_touches`] is true; `None` leaves the tile as
    /// is.
    fn patch_tile(&self, _tile: TileCoord) -> Option<Box<dyn TilePatch + '_>> {
        None
    }

    /// Layer post-processing: fixes the features of one layer in one tile together (line merging
    /// etc.).
    fn postprocess_layer(
        &self,
        _tile: TileCoord,
        _layer: &LayerInfo,
        _features: &mut Vec<TileFeature>,
    ) {
    }

    /// Tile post-processing: fixes a tile looking at all its layers.
    fn postprocess_tile(&self, _tile: TileCoord, _layers: &mut Vec<LayerData>) {}

    /// Whether, for full tiles (only rectangle polygons), the post-processing
    /// result depends only on zoom and features, not on the tile's x/y. If every plugin returns
    /// `true`, such tiles (most of the planet's ocean) reuse one assembled result.
    fn fill_tiles_ignore_position(&self) -> bool {
        false
    }

    /// For `build --explain`: how this feature is handled (which rules matched, where it was
    /// rejected), one line each. Empty if there is nothing to say.
    fn explain(&self, _feature: &SourceFeature<'_>) -> Vec<String> {
        Vec::new()
    }
}
