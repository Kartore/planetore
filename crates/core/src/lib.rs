//! Core of planetore: pipeline, external sort, MVT and PMTiles.
//!
//! Flow: source ([`pipeline::Source`]) -> features from plugins ([`plugin::Plugin`])
//! -> cut into tiles per zoom ([`render`]) -> external sort ([`sorter`])
//! -> tile assembly (post-processing, [`mvt`]) -> [`pmtiles`] output

pub mod cleanup;
pub mod cluster;
pub mod extract;
pub mod fasthash;
pub mod feature;
pub mod files;
pub mod fill;
pub mod geom;
pub mod incremental;
pub mod join;
pub mod label;
pub mod limit;
pub mod loopmerge;
pub mod mask;
pub mod mbtiles;
pub mod measure;
pub mod merge;
pub mod mlt;
pub mod mvt;
pub mod names;
pub mod order;
pub mod output;
pub mod paths;
pub mod pipeline;
pub mod plugin;
pub mod pmtiles;
pub mod progress;
pub mod prune;
pub mod record;
pub mod render;
pub mod sorter;
pub mod stats;
pub mod thin;
pub mod tileid;
pub mod translit;
pub mod varint;
pub mod wikidata;

pub use feature::{
    Attr, ElementKind, Feature, GeometrySource, LayerData, LayerId, ReadyGeometry, RelationInfo,
    RelationMember, SourceFeature, TileFeature, Value, feature_id,
};
pub use geom::{Geometry, GeometryType, TileGeometry};
pub use pipeline::{
    AssembleTimes, BuildOptions, BuildStats, FeatureWorker, Pipeline, Source, SourceContext,
};
/// Label text processing, for plugins that provide a morphological analyzer
/// ([`Plugin::tokenizer`])
pub use planetore_text as text;
pub use plugin::{
    FinishedFeature, LayerInfo, LayerRegistry, Plugin, TilePatch, Tokenizer, TokenizerOpener,
    TokenizerRequest,
};
pub use tileid::TileCoord;
