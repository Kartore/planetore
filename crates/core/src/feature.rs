//! Input features ([`SourceFeature`]) and tile features ([`Feature`]).

use crate::geom::{Geometry, GeometryType, TileGeometry};
use crate::measure;

/// Attribute value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    Int(i64),
    Double(f64),
    Bool(bool),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Value::String(_) => "String",
            Value::Int(_) | Value::Double(_) => "Number",
            Value::Bool(_) => "Boolean",
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Value::Double(v)
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::String(s) => write!(f, "{s:?}"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Double(v) => write!(f, "{v}"),
            Value::Bool(v) => write!(f, "{v}"),
        }
    }
}

/// Attribute. Omitted from tiles below `min_zoom`.
#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    pub key: String,
    pub value: Value,
    pub min_zoom: u8,
}

/// Layer index (position in `LayerRegistry`).
pub type LayerId = u16;

/// Kind of input element; becomes the last digit of the feature ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElementKind {
    Node = 1,
    Way = 2,
    Relation = 3,
    Other = 0,
}

/// Feature ID: `OSM ID * 10 + kind` (node 1 / way 2 / relation 3 / other 0).
pub fn feature_id(kind: ElementKind, id: i64) -> u64 {
    (id.unsigned_abs())
        .wrapping_mul(10)
        .wrapping_add(kind as u64)
}

/// Marks a feature written without an ID (`$id: null` in the layer's `tile_attributes`).
pub const NO_ID: u64 = u64::MAX;

/// ID of a feature merged from two or more features: the kind digit is set to 0 (it maps to no
/// single input element; same as Planetiler's `FeatureMerge.makeMergedId`).
pub fn merged_id(id: u64) -> u64 {
    if id == NO_ID {
        return NO_ID;
    }
    id / 10 * 10
}

/// Tile feature, produced by plugins or the schema from an input feature.
#[derive(Debug, Clone)]
pub struct Feature {
    pub layer: LayerId,
    pub id: u64,
    pub geometry: Geometry,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Order within the layer (smaller is drawn first).
    pub sort_key: i32,
    pub attrs: Vec<Attr>,
    /// Width kept outside the tile, in pixels on a 256 px tile.
    pub buffer_px: f64,
    /// Lines and polygons smaller than this (pixels) are dropped; 1/16 of it at the max zoom.
    pub min_pixel_size: f64,
    /// Per-zoom override of `min_pixel_size`: `(z, px)` pairs; the first entry with zoom <= z wins.
    pub min_pixel_size_thresholds: Vec<(u8, f64)>,
    /// Instead of dropping lines/polygons below `min_pixel_size`, keep them as a `min_pixel_size`
    /// segment/square with probability proportional to length/area, so the distribution of small
    /// features stays visible at low zooms (tippecanoe's tiny polygon reduction).
    pub keep_small: bool,
    /// Do not simplify polygons while slicing; they are simplified per tile with shared borders
    /// aligned (layer `shared_borders`).
    pub shared_borders: bool,
    /// Do not simplify lines while slicing; they are simplified per tile keeping points shared with
    /// other lines (layer `shared_nodes`, tippecanoe's `--no-simplification-of-shared-nodes`).
    pub shared_nodes: bool,
    /// Simplify with Visvalingam-Whyatt instead of Douglas-Peucker (tippecanoe's `--visvalingam`).
    pub visvalingam: bool,
    /// Simplify polygons only outward, so adjacent polygons never open gaps.
    pub outward_only: bool,
    /// Whether to clip to tiles (default: clip; layer `clip`).
    pub clip: crate::geom::ClipMode,
    /// Simplification tolerance in pixels; `tolerance_px_at_max_zoom` is used at the max zoom.
    pub tolerance_px: f64,
    pub tolerance_px_at_max_zoom: f64,
    /// Per-zoom override of `tolerance_px` (same form as `min_pixel_size_thresholds`).
    pub tolerance_thresholds: Vec<(u8, f64)>,
    /// Attribute that receives the point count after per-zoom simplification (Planetiler's
    /// `setNumPointsAttr`). Meant as a temporary attribute used and removed by layer post-processing.
    pub num_points_attr: Option<String>,
}

impl Feature {
    pub fn new(layer: LayerId, id: u64, geometry: Geometry) -> Self {
        Self {
            layer,
            id,
            geometry,
            min_zoom: 0,
            max_zoom: 14,
            sort_key: 0,
            attrs: Vec::new(),
            buffer_px: 4.0,
            min_pixel_size: 1.0,
            min_pixel_size_thresholds: Vec::new(),
            keep_small: false,
            shared_borders: false,
            shared_nodes: false,
            visvalingam: false,
            outward_only: false,
            clip: crate::geom::ClipMode::Clip,
            tolerance_px: 0.1,
            tolerance_px_at_max_zoom: 0.0625,
            tolerance_thresholds: Vec::new(),
            num_points_attr: None,
        }
    }

    pub fn with_attr(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.attrs.push(Attr {
            key: key.to_string(),
            value: value.into(),
            min_zoom: 0,
        });
        self
    }
}

/// Builds an input feature's geometry lazily.
///
/// OSM ways have no geometry until node coordinates are looked up; building it on demand avoids
/// lookups for elements rejected by the tag filters.
pub trait GeometrySource {
    fn can_be_point(&self) -> bool {
        false
    }
    fn can_be_line(&self) -> bool {
        false
    }
    fn can_be_polygon(&self) -> bool {
        false
    }
    /// As a point (a node's position; a representative point for ways and areas in the future).
    fn point(&self) -> Option<Geometry> {
        None
    }
    fn line(&self) -> Option<Geometry> {
        None
    }
    fn polygon(&self) -> Option<Geometry> {
        None
    }
    /// Bounding box in world coordinates. By default builds a polygon, line or point and measures it.
    fn bbox(&self) -> Option<[f64; 4]> {
        self.polygon()
            .or_else(|| self.line())
            .or_else(|| self.point())
            .and_then(|g| g.bbox())
    }
}

/// Input whose geometry is already built (external data etc.).
pub struct ReadyGeometry(pub Geometry);

impl GeometrySource for ReadyGeometry {
    fn bbox(&self) -> Option<[f64; 4]> {
        self.0.bbox()
    }
    fn can_be_point(&self) -> bool {
        matches!(self.0, Geometry::Point(_))
    }
    fn can_be_line(&self) -> bool {
        matches!(self.0, Geometry::Line(_))
    }
    fn can_be_polygon(&self) -> bool {
        matches!(self.0, Geometry::Polygon(_))
    }
    fn point(&self) -> Option<Geometry> {
        self.can_be_point().then(|| self.0.clone())
    }
    fn line(&self) -> Option<Geometry> {
        self.can_be_line().then(|| self.0.clone())
    }
    fn polygon(&self) -> Option<Geometry> {
        self.can_be_polygon().then(|| self.0.clone())
    }
}

/// Input feature.
pub struct SourceFeature<'a> {
    /// Name in the schema's `sources`.
    pub source: &'a str,
    /// Table name within the source (file name without extension for multi-file sources, table name
    /// for GeoPackage). Used to tell Natural Earth tables apart.
    pub source_layer: Option<&'a str>,
    pub kind: ElementKind,
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    /// Parallel to `tags`: whether the value comes from a string column of a typed format (kept as a
    /// string even if it looks numeric). Empty means unknown (`all_attributes` infers from values).
    pub text_tags: &'a [bool],
    pub geometry: &'a dyn GeometrySource,
}

impl<'a> SourceFeature<'a> {
    pub fn tag(&self, key: &str) -> Option<&'a str> {
        self.tags.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn has_tag(&self, key: &str) -> bool {
        self.tag(key).is_some()
    }

    pub fn feature_id(&self) -> u64 {
        feature_id(self.kind, self.id)
    }

    /// Label point: a point's position, an interior point for polygons, the vertex nearest the
    /// centroid for lines.
    pub fn label_point(&self) -> Option<Geometry> {
        let g = if self.geometry.can_be_point() {
            self.geometry.point()?
        } else if self.geometry.can_be_polygon() {
            self.geometry.polygon()?
        } else {
            self.geometry.line()?
        };
        match g {
            Geometry::Point(_) => Some(g),
            _ => measure::point_on_surface(&g).map(|p| Geometry::Point(vec![p])),
        }
    }

    pub fn can_be(&self, t: GeometryType) -> bool {
        match t {
            GeometryType::Point => self.geometry.can_be_point(),
            GeometryType::Line => self.geometry.can_be_line(),
            GeometryType::Polygon => self.geometry.can_be_polygon(),
        }
    }

    pub fn geometry_as(&self, t: GeometryType) -> Option<Geometry> {
        match t {
            GeometryType::Point => self.geometry.point(),
            GeometryType::Line => self.geometry.line(),
            GeometryType::Polygon => self.geometry.polygon(),
        }
    }
}

/// Member of an OSM relation.
#[derive(Debug, Clone)]
pub struct RelationMember<'a> {
    pub kind: ElementKind,
    pub id: i64,
    pub role: &'a str,
}

/// Information passed to relation preprocessing (first pass).
pub struct RelationInfo<'a> {
    pub source: &'a str,
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    pub members: &'a [RelationMember<'a>],
}

/// Feature after tiling (used in tile assembly).
#[derive(Debug, Clone, PartialEq)]
pub struct TileFeature {
    pub id: u64,
    pub sort_key: i32,
    pub attrs: Vec<(String, Value)>,
    pub geometry: TileGeometry,
}

/// Features of one layer in a tile.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerData {
    pub layer: LayerId,
    pub features: Vec<TileFeature>,
}
