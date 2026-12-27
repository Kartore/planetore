//! Helpers shared by the layer implementations
//!
//! - Feature builders (a style close to Planetiler's `FeatureCollector`)
//! - Name attributes (port of `OmtLanguageUtils` and Planetiler's `LanguageUtils`)
//! - Tag value parsing (port of Planetiler's `Parse`)
//!
//! Source: `util/Utils.java` and `util/OmtLanguageUtils.java` from openmaptiles/planetiler-openmaptiles
//! (BSD-3-Clause). Behavior matches Planetiler's (Apache-2.0) `Parse` / `LanguageUtils`.

use planetore_core::geom::{Geometry, Point};
use planetore_core::{Attr, Feature, LayerId, SourceFeature, TileCoord, TileFeature, Value};

/// Values usable as attributes. `None` and empty strings add no attribute.
pub trait AttrValue {
    fn into_value(self) -> Option<Value>;
}

impl AttrValue for Value {
    fn into_value(self) -> Option<Value> {
        match &self {
            Value::String(s) if s.is_empty() => None,
            _ => Some(self),
        }
    }
}
impl AttrValue for &str {
    fn into_value(self) -> Option<Value> {
        (!self.is_empty()).then(|| Value::String(self.to_string()))
    }
}
impl AttrValue for String {
    fn into_value(self) -> Option<Value> {
        (!self.is_empty()).then_some(Value::String(self))
    }
}
impl AttrValue for &String {
    fn into_value(self) -> Option<Value> {
        self.as_str().into_value()
    }
}
impl AttrValue for i64 {
    fn into_value(self) -> Option<Value> {
        Some(Value::Int(self))
    }
}
impl AttrValue for i32 {
    fn into_value(self) -> Option<Value> {
        Some(Value::Int(self as i64))
    }
}
impl AttrValue for u8 {
    fn into_value(self) -> Option<Value> {
        Some(Value::Int(self as i64))
    }
}
impl AttrValue for f64 {
    fn into_value(self) -> Option<Value> {
        Some(Value::Double(self))
    }
}
impl AttrValue for bool {
    fn into_value(self) -> Option<Value> {
        Some(Value::Bool(self))
    }
}
impl<T: AttrValue> AttrValue for Option<T> {
    fn into_value(self) -> Option<Value> {
        self.and_then(AttrValue::into_value)
    }
}

/// Creates a feature in `layer` from a source feature (keeps the source feature ID)
pub fn new_feature(layer: LayerId, sf: &SourceFeature<'_>, geometry: Geometry) -> Feature {
    Feature::new(layer, sf.feature_id(), geometry)
}

/// Builder extension mirroring Planetiler's `FeatureCollector.Feature`
pub trait FeatureExt: Sized {
    fn zoom_range(self, min: u8, max: u8) -> Self;
    fn min_zoom(self, z: u8) -> Self;
    fn max_zoom(self, z: u8) -> Self;
    /// Sets an attribute (replacing the same key); `None` adds nothing
    fn attr(self, key: &str, v: impl AttrValue) -> Self;
    /// Attribute only present at zoom z and above
    fn attr_from(self, key: &str, v: impl AttrValue, z: u8) -> Self;
    fn attrs(self, attrs: Vec<(String, Value)>) -> Self;
    fn buffer(self, px: f64) -> Self;
    fn sort_key(self, key: i32) -> Self;
    /// Stores the per-zoom point count after simplification in temporary attribute `key`
    /// (`setNumPointsAttr`)
    fn num_points_attr(self, key: &str) -> Self;
    fn min_pixel_size(self, px: f64) -> Self;
    /// Minimum size of px at zoom z and below (`setMinPixelSizeBelowZoom`)
    fn min_pixel_size_up_to(self, z: u8, px: f64) -> Self;
    /// `(z, px)` thresholds: the first entry with zoom <= z applies (`setMinPixelSizeOverrides`)
    fn min_pixel_size_thresholds(self, t: &[(u8, f64)]) -> Self;
    /// Simplification tolerance below the max zoom
    fn tolerance(self, px: f64) -> Self;
    /// Simplification tolerance at zoom z and below (`setPixelToleranceBelowZoom`)
    fn tolerance_up_to(self, z: u8, px: f64) -> Self;
    /// Simplification tolerance at all zooms (`setPixelToleranceAtAllZooms`)
    fn tolerance_all(self, px: f64) -> Self;
}

impl FeatureExt for Feature {
    fn zoom_range(mut self, min: u8, max: u8) -> Self {
        self.min_zoom = min;
        self.max_zoom = max;
        self
    }
    fn min_zoom(mut self, z: u8) -> Self {
        self.min_zoom = z;
        self
    }
    fn max_zoom(mut self, z: u8) -> Self {
        self.max_zoom = z;
        self
    }
    fn attr(self, key: &str, v: impl AttrValue) -> Self {
        self.attr_from(key, v, 0)
    }
    fn attr_from(mut self, key: &str, v: impl AttrValue, z: u8) -> Self {
        self.attrs.retain(|a| a.key != key);
        if let Some(value) = v.into_value() {
            self.attrs.push(Attr {
                key: key.to_string(),
                value,
                min_zoom: z,
            });
        }
        self
    }
    fn attrs(mut self, attrs: Vec<(String, Value)>) -> Self {
        for (k, v) in attrs {
            self = self.attr(&k, v);
        }
        self
    }
    fn buffer(mut self, px: f64) -> Self {
        self.buffer_px = px;
        self
    }
    fn num_points_attr(mut self, key: &str) -> Self {
        self.num_points_attr = Some(key.to_string());
        self
    }
    fn sort_key(mut self, key: i32) -> Self {
        self.sort_key = key;
        self
    }
    fn min_pixel_size(mut self, px: f64) -> Self {
        self.min_pixel_size = px;
        self
    }
    fn min_pixel_size_up_to(mut self, z: u8, px: f64) -> Self {
        self.min_pixel_size_thresholds = vec![(z, px)];
        self
    }
    fn min_pixel_size_thresholds(mut self, t: &[(u8, f64)]) -> Self {
        let mut t = t.to_vec();
        t.sort_by_key(|(z, _)| *z);
        self.min_pixel_size_thresholds = t;
        self
    }
    fn tolerance(mut self, px: f64) -> Self {
        self.tolerance_px = px;
        self
    }
    fn tolerance_up_to(mut self, z: u8, px: f64) -> Self {
        self.tolerance_thresholds = vec![(z, px)];
        self
    }
    fn tolerance_all(mut self, px: f64) -> Self {
        self.tolerance_px = px;
        self.tolerance_px_at_max_zoom = px;
        self.tolerance_thresholds.clear();
        self
    }
}

// ---------------------------------------------------------------------------
// Tag value parsing (Planetiler's Parse)

/// True unless missing, empty, "0", "false" or "no"
pub fn parse_bool(v: Option<&str>) -> bool {
    !matches!(v, None | Some("" | "0" | "false" | "no"))
}

pub fn bool_int(v: Option<&str>) -> i64 {
    parse_bool(v) as i64
}

/// Oneway: yes / true / 1 -> 1, -1 / reverse -> -1, otherwise 0
pub fn parse_direction(v: Option<&str>) -> i64 {
    match v {
        Some("yes" | "true" | "1") => 1,
        Some("-1" | "reverse") => -1,
        _ => 0,
    }
}

/// Length or height in meters. Parses "12", "12.5 m", "3 km", "100 ft", "6'2\"", etc.
pub fn parse_meters(v: Option<&str>) -> Option<f64> {
    let s = v?.trim().replace(',', ".");
    if s.is_empty() {
        return None;
    }
    // Feet and inches: 6'2"
    if let Some((ft, rest)) = s.split_once('\'') {
        let ft: f64 = ft.trim().parse().ok()?;
        let inch = rest.trim().trim_end_matches('"').trim();
        let inch: f64 = if inch.is_empty() {
            0.0
        } else {
            inch.parse().ok()?
        };
        return Some((ft * 12.0 + inch) * 0.0254);
    }
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(s.len());
    let num: f64 = s[..end].trim().parse().ok()?;
    let unit = s[end..].trim().to_ascii_lowercase();
    let mul = match unit.as_str() {
        "" | "m" | "meter" | "meters" | "metre" | "metres" => 1.0,
        "km" => 1000.0,
        "mi" => 1609.344,
        "ft" | "feet" | "foot" => 0.3048,
        "nmi" => 1852.0,
        _ => return None,
    };
    let m = num * mul;
    m.is_finite().then_some(m)
}

/// "bridge" / "tunnel" / "ford"
pub fn brunnel(bridge: bool, tunnel: bool, ford: bool) -> Option<&'static str> {
    if bridge {
        Some("bridge")
    } else if tunnel {
        Some("tunnel")
    } else if ford {
        Some("ford")
    } else {
        None
    }
}

/// Elevation attributes: `ele` (meters, integer) and `ele_ft`
pub fn elevation_attrs(meters: f64) -> Vec<(String, Value)> {
    vec![
        ("ele".into(), Value::Int(meters.round() as i64)),
        (
            "ele_ft".into(),
            Value::Int((meters * 3.2808399).round() as i64),
        ),
    ]
}

/// Maps empty strings to None
pub fn non_empty(v: Option<&str>) -> Option<&str> {
    v.filter(|s| !s.is_empty())
}

/// The first `Some`
#[macro_export]
macro_rules! coalesce {
    ($($e:expr),+ $(,)?) => {{
        let mut v = None;
        $( if v.is_none() { v = $e; } )+
        v
    }};
}

// ---------------------------------------------------------------------------
// Name attributes

pub use planetore_core::names::{
    OMT_LANGUAGES, contains_only_latin, is_valid_name_tag, remove_latin,
};

/// Name attributes: name / name_en / name_de / name:latin / name:nonlatin / name_int plus
/// `name:xx` for each of `languages` (OmtLanguageUtils.getNames). With
/// `shared.options.transliterate`, name is transliterated when there is no Latin name.
pub fn names(sf: &SourceFeature<'_>, shared: &crate::Shared) -> Vec<(String, Value)> {
    names_from(|k| non_empty(sf.tag(k)), sf.tags, shared)
}

/// Name attributes without translations (name:xx) or transliteration
/// (OmtLanguageUtils.getNamesWithoutTranslations)
pub fn names_without_translations(sf: &SourceFeature<'_>) -> Vec<(String, Value)> {
    planetore_core::names::names_from(|k| non_empty(sf.tag(k)), sf.tags, &[])
}

/// Builds name attributes from a tag lookup function (a variant of [`names`] for substituting
/// name or reading tags from a relation)
pub fn names_from<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    tags: &[(&'a str, &'a str)],
    shared: &crate::Shared,
) -> Vec<(String, Value)> {
    planetore_core::names::names_from_opts(
        get,
        tags,
        &shared.languages,
        || None,
        shared.options.transliterate,
    )
}

// ---------------------------------------------------------------------------
// Zoom and size

/// Pixels at zoom z for a length in world coordinates
pub fn world_to_px(len: f64, z: u8) -> f64 {
    len * 256.0 * (1u64 << z) as f64
}

/// Lowest zoom (0..=max_zoom) at which length `len` (world coordinates) is at least `min_px` pixels
pub fn min_zoom_for_length(len: f64, min_px: f64, max_zoom: u8) -> u8 {
    (0..=max_zoom)
        .find(|&z| world_to_px(len, z) >= min_px)
        .unwrap_or(max_zoom)
}

/// Lowest zoom at which `area` (world coordinates squared) is at least a `min_px`-pixel square
pub fn min_zoom_for_area(area: f64, min_px: f64, max_zoom: u8) -> u8 {
    min_zoom_for_length(area.max(0.0).sqrt(), min_px, max_zoom)
}

// ---------------------------------------------------------------------------
// Label thinning (Planetiler's setPointLabelGridSizeAndLimit)

/// Grid-based label thinning settings
#[derive(Clone, Copy)]
pub struct LabelGrid {
    /// The grid applies up to this zoom
    pub max_zoom: u8,
    /// Cell size in pixels of a 256 px tile
    pub size_px: f64,
    /// Max features kept per cell, by zoom (0 = unlimited)
    pub limit: fn(u8) -> usize,
}

pub use planetore_core::label::grid_cell;

/// Assigns point features to grid cells and drops those beyond `limit` per cell (order is kept).
/// Returns the cell of each remaining feature (None for non-points and zooms without a grid).
pub fn apply_label_grid(
    tile: TileCoord,
    grid: Option<&LabelGrid>,
    features: &mut Vec<TileFeature>,
) -> Vec<Option<u64>> {
    match grid.filter(|g| tile.z <= g.max_zoom) {
        Some(g) => {
            planetore_core::label::apply_label_grid(tile, g.size_px, (g.limit)(tile.z), features)
        }
        None => vec![None; features.len()],
    }
}

pub use planetore_core::label::inside_tile_buffer;

/// String attribute value
pub fn attr_str<'a>(f: &'a TileFeature, key: &str) -> Option<&'a str> {
    f.attrs
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_str())
}

/// Attribute value
pub fn attr<'a>(f: &'a TileFeature, key: &str) -> Option<&'a Value> {
    f.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Sets an attribute (replacing the same key)
pub fn set_attr(f: &mut TileFeature, key: &str, v: Value) {
    if let Some(a) = f.attrs.iter_mut().find(|(k, _)| k == key) {
        a.1 = v;
    } else {
        f.attrs.push((key.to_string(), v));
    }
}

/// Removes an attribute
pub fn remove_attr(f: &mut TileFeature, key: &str) -> Option<Value> {
    let i = f.attrs.iter().position(|(k, _)| k == key)?;
    Some(f.attrs.remove(i).1)
}

// --- Added for boundary / place

/// Natural Earth column value, matching the column name case-insensitively (the Shapefiles mix
/// `NAME` / `name` by table; the SQLite version Planetiler reads is all lowercase)
pub fn ne_tag<'a>(sf: &SourceFeature<'a>, key: &str) -> Option<&'a str> {
    sf.tags
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| *v)
        .filter(|v| !v.is_empty())
}

/// Meters at the equator to world coordinates (Planetiler's `metersToPixelAtEquator(0, m) / 256`)
pub fn meters_to_world(m: f64) -> f64 {
    m / 40_075_016.685_578_49
}

pub use planetore_core::measure::{polygon_contains, polygon_distance, ring_contains};

/// Packs several values into a sort_key (port of Planetiler's `SortKey`).
/// Earlier values take precedence; at most 2^22 combinations.
#[derive(Debug, Clone, Copy)]
pub struct SortKey {
    possible: i64,
    result: i32,
}

impl SortKey {
    const MAX: i64 = (1 << 22) - 1;

    pub fn new() -> Self {
        Self {
            possible: 1,
            result: 0,
        }
    }

    /// Integer from `start` to `end` (`start > end` orders larger values first)
    pub fn then_by_int(self, value: i32, start: i32, end: i32) -> Self {
        if start > end {
            return self.then_by_int(start - value, end, start);
        }
        let levels = end + 1 - start;
        self.accumulate(value.clamp(start, end), start, levels)
    }

    /// Value from `start` to `end` bucketed logarithmically into `levels` (`start > end` orders
    /// larger values first)
    pub fn then_by_log(self, value: f64, start: f64, end: f64, levels: i32) -> Self {
        if start > end {
            return self.then_by_log(start / value, end, start, levels);
        }
        let v = value.clamp(start, end);
        let (v, s, e) = (v.ln(), start.ln(), end.ln());
        let i = (levels - 1).min(((v - s) / (e - s) * levels as f64).floor() as i32);
        self.accumulate(i, 0, levels)
    }

    /// `then_by_log` with the maximum number of levels (`SortKey.orderByLog(value, start, end)`)
    pub fn then_by_log_max(self, value: f64, start: f64, end: f64) -> Self {
        self.then_by_log(value, start, end, Self::MAX as i32)
    }

    fn accumulate(mut self, value: i32, start: i32, levels: i32) -> Self {
        self.possible *= levels as i64;
        debug_assert!(self.possible <= Self::MAX, "too many sort key levels");
        self.result = self.result * levels + value - start;
        self
    }

    pub fn get(self) -> i32 {
        self.result - (1 << 21)
    }
}

impl Default for SortKey {
    fn default() -> Self {
        Self::new()
    }
}

// --- Added for waterway / water_name / mountain_peak / poi

/// Earth's circumference at the equator in meters (Planetiler's GeoUtils.WORLD_CIRCUMFERENCE_METERS)
pub const WORLD_CIRCUMFERENCE_METERS: f64 = 40_075_016.685_578_49;

/// Pixels at zoom z for a length in meters at the equator (GeoUtils.metersToPixelAtEquator)
pub fn meters_to_px(m: f64, z: u8) -> f64 {
    world_to_px(meters_to_world(m), z)
}

/// Lowest zoom <= `max_below` at which a polygon's size (sqrt of area) reaches `min_px` pixels,
/// else `max_below + 1`. (With Planetiler's setMinPixelSizeBelowZoom on a point, the point is
/// judged by the size of its source polygon, and not at all at the max zoom.)
pub fn min_zoom_for_source_size(size: f64, min_px: f64, max_below: u8) -> u8 {
    (0..=max_below)
        .find(|&z| world_to_px(size, z) >= min_px)
        .unwrap_or(max_below + 1)
}

/// Integer (Planetiler's Parse.parseLongOrNull). Reads the leading number even when followed by
/// more text, as in "0;1" or "2-6" (like Java's NumberFormat.parse: "," grouping separators are
/// skipped and decimals truncated). None if it does not start with a number.
pub fn parse_long(v: Option<&str>) -> Option<i64> {
    let s = v?.trim();
    if let Ok(n) = s.parse::<i64>() {
        return Some(n);
    }
    let mut num = String::new();
    let mut chars = s.chars().peekable();
    if chars.peek() == Some(&'-') {
        num.push('-');
        chars.next();
    }
    let mut digits = false;
    let mut dot = false;
    for c in chars {
        match c {
            '0'..='9' => {
                digits = true;
                num.push(c);
            }
            ',' if !dot => {}
            '.' if !dot => {
                dot = true;
                num.push(c);
            }
            _ => break,
        }
    }
    if !digits {
        return None;
    }
    num.trim_end_matches('.')
        .parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map(|f| f as i64)
}

/// Whether a point lies inside a polygon, excluding holes (even-odd rule)
pub fn point_in_polygon(p: Point, g: &Geometry) -> bool {
    let Geometry::Polygon(polys) = g else {
        return false;
    };
    polys.iter().any(|poly| {
        let mut inside = false;
        for ring in poly {
            let n = ring.len();
            if n < 3 {
                continue;
            }
            let mut j = n - 1;
            for i in 0..n {
                let (a, b) = (ring[i], ring[j]);
                if (a[1] > p[1]) != (b[1] > p[1])
                    && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
                {
                    inside = !inside;
                }
                j = i;
            }
        }
        inside
    })
}

fn seg_distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    (x * x + y * y).sqrt()
}

/// Distance from a point to a geometry in world coordinates; 0 inside polygons
/// (JTS Geometry.distance)
pub fn distance_to(p: Point, g: &Geometry) -> f64 {
    let d2 = |q: &Point| ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt();
    let lines = |ls: &mut dyn Iterator<Item = &Vec<Point>>| {
        ls.flat_map(|l| l.windows(2).map(|w| seg_distance(p, w[0], w[1])))
            .fold(f64::INFINITY, f64::min)
    };
    match g {
        Geometry::Point(ps) => ps.iter().map(d2).fold(f64::INFINITY, f64::min),
        Geometry::Line(ls) => lines(&mut ls.iter()),
        Geometry::Polygon(ps) => {
            if point_in_polygon(p, g) {
                0.0
            } else {
                lines(&mut ps.iter().flatten())
            }
        }
    }
}

/// Sets `rank` to the 1-based rank within each label grid cell; features that already have
/// `rank` are only counted (postProcess of Poi / MountainPeak in planetiler-openmaptiles)
pub fn rank_in_label_grid(features: &mut [TileFeature], groups: &[Option<u64>]) {
    planetore_core::label::rank_in_label_grid(features, groups, "rank");
}

// --- Added for areas (landuse / park / building / housenumber / aerodrome_label)

pub use planetore_core::merge::{merge_multi, merge_nearby_polygons};

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::geom::EXTENT;

    #[test]
    fn parse() {
        assert!(parse_bool(Some("yes")) && parse_bool(Some("1")) && parse_bool(Some("x")));
        assert!(!parse_bool(Some("no")) && !parse_bool(Some("0")) && !parse_bool(None));
        assert_eq!(parse_long(Some("3")), Some(3));
        assert_eq!(parse_long(Some("-1.7")), Some(-1));
        assert_eq!(parse_long(Some("x")), None);
        assert_eq!(parse_meters(Some("1,5 km")), Some(1500.0));
        assert_eq!(parse_meters(Some("100 ft")).map(|v| v.round()), Some(30.0));
        assert_eq!(
            parse_meters(Some("2'")).map(|v| (v * 100.0).round()),
            Some(61.0)
        );
        assert_eq!(parse_meters(Some("abc")), None);
        assert_eq!(parse_direction(Some("-1")), -1);
        assert_eq!(parse_long(Some("0;1")), Some(0));
        assert_eq!(parse_long(Some("-1;0")), Some(-1));
        assert_eq!(parse_long(Some("1.5")), Some(1));
        assert_eq!(parse_long(Some("x1")), None);
        assert_eq!(parse_long(Some("-")), None);
    }

    #[test]
    fn latin_names() {
        assert!(contains_only_latin(Some("Sapporo Station")));
        assert!(contains_only_latin(Some("Müncheñ")));
        assert!(!contains_only_latin(Some("札幌")));
        assert_eq!(remove_latin("札幌 (Sapporo)"), "札幌");
        assert_eq!(remove_latin("Tokyo - 東京"), "東京");
        assert!(is_valid_name_tag("name:ja"));
        assert!(is_valid_name_tag("name:ja-Latn"));
        assert!(!is_valid_name_tag("name:zh_pinyin"));
        assert!(!is_valid_name_tag("name:ja_rm"));
        assert!(!is_valid_name_tag("name:etymology:wikidata"));
        assert!(!is_valid_name_tag("old_name:en"));
    }

    #[test]
    fn omt_names() {
        let tags = [
            ("name", "札幌"),
            ("name:en", "Sapporo"),
            ("name:ja", "札幌"),
            ("name:ko", "삿포로"),
        ];
        let langs = vec!["en".to_string(), "ja".to_string()];
        let n = planetore_core::names::names_from(
            |k| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v),
            &tags,
            &langs,
        );
        let get = |k: &str| {
            n.iter()
                .find(|(a, _)| a == k)
                .and_then(|(_, v)| v.as_str())
                .map(str::to_string)
        };
        assert_eq!(get("name").as_deref(), Some("札幌"));
        assert_eq!(get("name_en").as_deref(), Some("Sapporo"));
        assert_eq!(get("name_de").as_deref(), Some("札幌"));
        assert_eq!(get("name:latin").as_deref(), Some("Sapporo"));
        assert_eq!(get("name:nonlatin").as_deref(), Some("札幌"));
        assert_eq!(get("name_int").as_deref(), Some("Sapporo"));
        assert_eq!(get("name:ja").as_deref(), Some("札幌"));
        assert_eq!(get("name:ko"), None);
    }

    #[test]
    fn names_transliterate_only_when_asked() {
        let tags = [("name", "Холмск")];
        let get = |k: &str| tags.iter().find(|(a, _)| *a == k).map(|(_, v)| *v);
        let shared = |transliterate| crate::Shared {
            languages: vec![],
            max_zoom: 14,
            natural_earth_source: "natural_earth".into(),
            options: crate::Options {
                transliterate,
                ..Default::default()
            },
        };
        let latin = |n: Vec<(String, Value)>| {
            n.into_iter()
                .find(|(k, _)| k == "name:latin")
                .map(|(_, v)| v)
        };
        assert_eq!(latin(names_from(get, &tags, &shared(false))), None);
        assert_eq!(
            latin(names_from(get, &tags, &shared(true))),
            Some(Value::from("Kholmsk"))
        );
    }

    #[test]
    fn grid() {
        let t = TileCoord::new(1, 0, 0);
        // The top-left of a tile and the left edge of its right neighbor (seen from outside the
        // buffer) share a cell
        assert_eq!(grid_cell(t, [0, 0], 64.0), grid_cell(t, [100, 100], 64.0));
        let right = TileCoord::new(1, 1, 0);
        assert_eq!(
            grid_cell(t, [EXTENT as i32 + 10, 0], 64.0),
            grid_cell(right, [10, 0], 64.0)
        );
        assert_eq!(min_zoom_for_length(1.0 / 256.0, 1.0, 14), 0);
        assert_eq!(min_zoom_for_length(1.0 / 1024.0, 1.0, 14), 2);
    }
}

#[cfg(test)]
mod labels_tests {
    use super::*;

    #[test]
    fn distance_and_inside() {
        let sq = Geometry::Polygon(vec![vec![vec![
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
            [0.0, 0.0],
        ]]]);
        assert!(point_in_polygon([0.5, 0.5], &sq));
        assert_eq!(distance_to([0.5, 0.5], &sq), 0.0);
        assert!((distance_to([2.0, 0.5], &sq) - 1.0).abs() < 1e-12);
        assert!(!point_in_polygon([2.0, 0.5], &sq));
    }

    #[test]
    fn long_prefix() {
        assert_eq!(parse_long(Some("3")), Some(3));
        assert_eq!(parse_long(Some("0;1")), Some(0));
        assert_eq!(parse_long(Some("-1;0;1")), Some(-1));
        assert_eq!(parse_long(Some("21;22")), Some(21));
        assert_eq!(parse_long(Some("2.5")), Some(2));
        assert_eq!(parse_long(Some("level=0")), None);
        assert_eq!(parse_long(Some("-")), None);
        assert_eq!(parse_long(None), None);
    }

    #[test]
    fn source_size_zoom() {
        // A size of 1/256 is 1 px at z0 and 128 px at z7
        assert_eq!(min_zoom_for_source_size(1.0 / 256.0, 128.0, 13), 7);
        assert_eq!(min_zoom_for_source_size(0.0, 128.0, 13), 14);
    }
}

#[cfg(test)]
mod areas_tests {
    use super::*;

    #[test]
    fn nearby_polygons() {
        use planetore_core::TileGeometry;
        use planetore_core::feature::merged_id;
        let square = |x: i32, s: i32| vec![vec![[x, 0], [x + s, 0], [x + s, s], [x, s], [x, 0]]];
        let f = |id: u64, x: i32| TileFeature {
            id,
            sort_key: id as i32,
            attrs: vec![("class".into(), Value::String("residential".into()))],
            geometry: TileGeometry::Polygon(vec![square(x, 100)]),
        };
        let parts = |fs: &[TileFeature]| match &fs[0].geometry {
            TileGeometry::Polygon(p) => p.len(),
            _ => 0,
        };
        // Two squares 6 apart: merged with a buffer of 8, not with 2
        let mut fs = vec![f(1, 0), f(2, 106), f(3, 1000)];
        merge_nearby_polygons(&mut fs, 1.0, 1.0, 8.0);
        assert_eq!((fs.len(), parts(&fs), fs[0].id), (1, 2, merged_id(1)));
        let TileGeometry::Polygon(p) = &fs[0].geometry else {
            unreachable!()
        };
        let areas: Vec<i128> = p.iter().map(|q| ring_area2_abs(&q[0])).collect();
        // The squares plus the gap (corners stay sharp, so it is exactly a rectangle)
        let want = 2 * 206 * 100;
        assert!(areas.contains(&want), "{areas:?}");
        let mut fs = vec![f(1, 0), f(2, 106)];
        merge_nearby_polygons(&mut fs, 1.0, 1.0, 2.0);
        assert_eq!(parts(&fs), 2);
        // Small polygons are dropped
        let mut fs = vec![f(1, 0), f(2, 106)];
        merge_nearby_polygons(&mut fs, 15_000.0, 1.0, 8.0);
        assert_eq!(parts(&fs), 1);
        merge_nearby_polygons(&mut fs, 1e9, 1.0, 8.0);
        assert!(fs.is_empty());
    }

    fn ring_area2_abs(r: &[[i32; 2]]) -> i128 {
        planetore_core::geom::ring_area2(r).abs()
    }
}
