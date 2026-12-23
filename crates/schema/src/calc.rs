//! `${...}` expressions (arithmetic, comparison, functions) and their evaluation context
//!
//! ```yaml
//! ele_ft: ${round(meters(ele) * 3.2808399)}
//! min_zoom: ${if(population > 100000, 8, 10)}
//! include_when: ${num(admin_level) <= 4 and not has(maritime)}
//! ```
//!
//! - Names are tag values (strings). `:` and `.` are allowed in names, as in `name:en`; tags
//!   containing `-` and the like need `tag('ISO3166-1')`
//! - Names starting with `$` are feature properties: `$id` (original ID), `$kind` (node / way /
//!   relation / empty), `$source`, `$source_layer`, `$area` (polygon area, square meters),
//!   `$length` (line length, meters)
//! - Values are strings, numbers, booleans and null. Missing tags, failed conversions etc. give
//!   null
//! - Arithmetic (`+ - * / %`) and ordering comparisons are numeric: strings are used as numbers
//!   if they parse, otherwise null. `==` / `!=` compare as numbers if both sides parse as
//!   numbers, otherwise as strings
//! - `and` / `or` / `not` (`&&` / `||` / `!`). null, false, 0 and the empty string are false,
//!   everything else true

use std::cell::{Cell, OnceCell, RefCell};

use anyhow::{Context, Result, anyhow, bail};
use planetore_core::geom::Geometry;
use planetore_core::measure::{area, length};
use planetore_core::{ElementKind, GeometryType, SourceFeature, Value};

use std::sync::Arc;

use crate::collect::{CollectTable, coord_key};
use crate::expr::{JoinTable, Joins, key_string};
use crate::relations::{Membership, RelationStore};

/// Length of the equator in meters
const WORLD_CIRCUMFERENCE_METERS: f64 = 40_075_016.685_578_49;

// ---------------------------------------------------------------------------
// Context

/// Tag name in a condition or expression, with its bit in [`Ctx`]'s mask of the tags present.
/// Most lookups are for tags the feature does not have; the mask answers them without comparing
/// names.
#[derive(Debug, Clone, PartialEq)]
pub struct TagKey {
    name: Box<str>,
    bit: u64,
}

impl TagKey {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            bit: tag_bit(name),
        }
    }
}

impl std::ops::Deref for TagKey {
    type Target = str;
    fn deref(&self) -> &str {
        &self.name
    }
}

/// Values a string is looked for in. A mask of their [`tag_bit`]s rejects most others without
/// comparing strings.
#[derive(Debug, Clone, PartialEq)]
pub struct ValueSet {
    values: Vec<String>,
    mask: u64,
}

impl ValueSet {
    pub fn new(values: Vec<String>) -> Self {
        let mask = values.iter().fold(0, |m, v| m | tag_bit(v));
        Self { values, mask }
    }

    pub fn has(&self, v: &str) -> bool {
        // Comparing a single value is as quick as its mask
        (self.values.len() == 1 || self.mask & tag_bit(v) != 0)
            && self.values.iter().any(|x| x == v)
    }
}

impl std::ops::Deref for ValueSet {
    type Target = [String];
    fn deref(&self) -> &[String] {
        &self.values
    }
}

/// One of 64 bits, from the length and three bytes of a tag name
fn tag_bit(name: &str) -> u64 {
    let b = name.as_bytes();
    let Some(&last) = b.last() else {
        return 1;
    };
    let h = u64::from(b[0])
        | u64::from(b[b.len() / 2]) << 8
        | u64::from(last) << 16
        | (b.len() as u64) << 24;
    1 << (h.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58)
}

/// Context for evaluating expressions on one input feature. Geometries and relation memberships
/// are computed lazily.
pub struct Ctx<'r, 'a> {
    pub f: &'r SourceFeature<'a>,
    /// [`tag_bit`]s of the feature's tags
    tag_mask: u64,
    rels: Option<&'r RelationStore>,
    /// Geometry type of the rule being evaluated (read by `$area` / `$length` / `size_zoom`)
    geometry_type: Cell<Option<GeometryType>>,
    geoms: [OnceCell<Option<Geometry>>; 3],
    label: OnceCell<Option<Geometry>>,
    innermost: OnceCell<Option<Geometry>>,
    centroids: [OnceCell<Option<Geometry>>; 2],
    memberships: OnceCell<Vec<Membership>>,
    /// Results of [`Node::Memo`] by slot (few per feature, so scanned)
    memo: RefCell<Vec<(u32, Option<Value>)>>,
    /// Zoom when evaluated at the tile stage (`$zoom`)
    zoom: Option<u8>,
    /// Overlap area when collecting with collect's `each: overlaps` (`$overlap_area`)
    overlap_area: Option<f64>,
}

impl<'r, 'a> Ctx<'r, 'a> {
    pub fn with_zoom(mut self, z: u8) -> Self {
        self.zoom = Some(z);
        self
    }

    pub fn new(f: &'r SourceFeature<'a>) -> Self {
        Self {
            f,
            tag_mask: f.tags.iter().fold(0, |m, (k, _)| m | tag_bit(k)),
            rels: None,
            geometry_type: Cell::new(None),
            geoms: Default::default(),
            label: OnceCell::new(),
            innermost: OnceCell::new(),
            centroids: Default::default(),
            zoom: None,
            memberships: OnceCell::new(),
            memo: RefCell::new(Vec::new()),
            overlap_area: None,
        }
    }

    /// Value of a tag
    #[inline]
    pub fn tag(&self, key: &TagKey) -> Option<&'a str> {
        if self.tag_mask & key.bit == 0 {
            return None;
        }
        self.f.tag(&key.name)
    }

    /// Fixes the relation memberships (when collect's `each: relations` visits them one by one)
    pub fn with_memberships(self, ms: Vec<Membership>) -> Self {
        let _ = self.memberships.set(ms);
        self
    }

    pub fn with_overlap_area(mut self, a: f64) -> Self {
        self.overlap_area = Some(a);
        self
    }

    pub fn with_relations(mut self, rels: Option<&'r RelationStore>) -> Self {
        self.rels = rels;
        self
    }

    /// Geometry type of the rule about to be evaluated (`None` for the representative point)
    pub fn set_geometry_type(&self, t: Option<GeometryType>) {
        self.geometry_type.set(t);
    }

    pub fn geometry(&self, t: GeometryType) -> Option<&Geometry> {
        self.geoms[t as usize - 1]
            .get_or_init(|| self.f.geometry_as(t))
            .as_ref()
    }

    pub fn label_point(&self) -> Option<&Geometry> {
        self.label.get_or_init(|| self.f.label_point()).as_ref()
    }

    /// Point inside a polygon farthest from its edges (polylabel), or the representative point
    /// for non-polygons. `precision` is in world coordinates (0 to 1).
    pub fn innermost_point(&self, precision: f64) -> Option<&Geometry> {
        self.innermost
            .get_or_init(|| {
                if self.f.can_be(GeometryType::Point) || !self.f.can_be(GeometryType::Polygon) {
                    return self.label_point().cloned();
                }
                let g = self.geometry(GeometryType::Polygon)?;
                planetore_core::measure::innermost_point(g, precision)
                    .map(|p| Geometry::Point(vec![p]))
            })
            .as_ref()
    }

    /// Centroid (with `if_convex`, only for convex polygons; otherwise the representative
    /// point). Points give themselves; without a polygon, computed from lines.
    pub fn centroid(&self, if_convex: bool) -> Option<&Geometry> {
        self.centroids[if_convex as usize]
            .get_or_init(|| {
                let t = if self.f.can_be(GeometryType::Point) {
                    GeometryType::Point
                } else if self.f.can_be(GeometryType::Polygon) {
                    GeometryType::Polygon
                } else {
                    GeometryType::Line
                };
                let g = self.geometry(t)?;
                if matches!(g, Geometry::Point(_)) {
                    return Some(g.clone());
                }
                let p = if if_convex && t == GeometryType::Polygon {
                    planetore_core::measure::centroid_if_convex(g)
                } else if if_convex {
                    return self.label_point().cloned();
                } else {
                    planetore_core::measure::centroid(g)
                }?;
                Some(Geometry::Point(vec![p]))
            })
            .as_ref()
    }

    /// Point for spatial lookups: the point itself for point features, otherwise the
    /// representative point
    pub(crate) fn point(&self) -> Option<planetore_core::geom::Point> {
        let g = if self.f.can_be(GeometryType::Point) && !self.f.can_be(GeometryType::Line) {
            self.geometry(GeometryType::Point)
        } else {
            self.label_point()
        };
        match g? {
            Geometry::Point(ps) => ps.first().copied(),
            _ => None,
        }
    }

    /// Geometry to measure: of the rule's type, otherwise the first available of polygon, line
    fn measured(&self) -> Option<&Geometry> {
        let t = match self.geometry_type.get() {
            Some(t) => t,
            None if self.f.can_be(GeometryType::Polygon) => GeometryType::Polygon,
            None if self.f.can_be(GeometryType::Line) => GeometryType::Line,
            None => GeometryType::Point,
        };
        if !self.f.can_be(t) {
            return None;
        }
        self.geometry(t)
    }

    pub(crate) fn memberships(&self) -> &[Membership] {
        self.memberships.get_or_init(|| match self.rels {
            Some(r) if self.f.kind != ElementKind::Other => r.memberships(self.f.kind, self.f.id),
            _ => Vec::new(),
        })
    }

    pub(crate) fn relations(&self) -> Option<&RelationStore> {
        self.rels
    }
}

/// Factor converting world-coordinate lengths to meters at the geometry's middle latitude
fn meters_per_world(g: &Geometry) -> Option<f64> {
    let b = g.bbox()?;
    let y = (b[1] + b[3]) / 2.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * y)).sinh().atan();
    Some(WORLD_CIRCUMFERENCE_METERS * lat.cos())
}

/// Size of a geometry in world coordinates: sqrt of area for polygons, length for lines, 0 for
/// points
fn world_size(g: &Geometry) -> f64 {
    match g {
        Geometry::Polygon(_) => area(g).sqrt(),
        Geometry::Line(_) => length(g),
        Geometry::Point(_) => 0.0,
    }
}

/// Smallest zoom at which size `size` (world coordinates) reaches `px` pixels (99 if none)
pub fn size_zoom(size: f64, px: f64) -> i64 {
    (0..=30)
        .find(|&z| size * 256.0 * (1u64 << z) as f64 >= px)
        .unwrap_or(99)
}

// ---------------------------------------------------------------------------
// Values

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Double(d) => Some(*d),
        Value::Bool(b) => Some(*b as i64 as f64),
        Value::String(s) => num_str(s),
    }
}

fn num_str(s: &str) -> Option<f64> {
    let s = s.trim();
    // Most strings compared are words; finite numbers can only start like this
    if !matches!(s.as_bytes().first(), Some(b'0'..=b'9' | b'+' | b'-' | b'.')) {
        return None;
    }
    s.parse::<f64>().ok().filter(|d| d.is_finite())
}

/// Converts numbers with integral values to integers
fn number(d: f64) -> Option<Value> {
    if !d.is_finite() {
        None
    } else if d.fract() == 0.0 && d.abs() < 9e15 {
        Some(Value::Int(d as i64))
    } else {
        Some(Value::Double(d))
    }
}

fn int_value(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        other => num(other)
            .filter(|d| d.abs() < 9e15)
            .map(|d| d.round() as i64),
    }
}

pub fn truthy(v: &Option<Value>) -> bool {
    v.as_ref().is_some_and(truthy_value)
}

fn truthy_value(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Double(d) => *d != 0.0,
        Value::String(s) => !s.is_empty(),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Int(i) => i.to_string(),
        Value::Double(d) => d.to_string(),
        Value::Bool(b) => b.to_string(),
    }
}

/// Reads a length or height in meters: "12", "12.5 m", "3 km", "100 ft", "6'2\"", etc.
pub fn parse_meters(s: &str) -> Option<f64> {
    let mut s = std::borrow::Cow::Borrowed(s.trim());
    if s.contains(',') {
        s = s.replace(',', ".").into();
    }
    if s.is_empty() {
        return None;
    }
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
    let n: f64 = s[..end].trim().parse().ok()?;
    let mul = match s[end..].trim().to_ascii_lowercase().as_str() {
        "" | "m" | "meter" | "meters" | "metre" | "metres" => 1.0,
        "km" => 1000.0,
        "mi" => 1609.344,
        "ft" | "feet" | "foot" => 0.3048,
        "nmi" => 1852.0,
        _ => return None,
    };
    let m = n * mul;
    m.is_finite().then_some(m)
}

/// Reads a leading integer ("12;13" -> 12, "-1" -> -1)
fn parse_leading_int(s: &str) -> Option<i64> {
    let s = s.trim();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map(|(i, _)| i)
        .unwrap_or(s.len());
    s[..end].parse().ok()
}

// ---------------------------------------------------------------------------
// Syntax tree

#[derive(Debug, Clone, Copy, PartialEq)]
enum Var {
    Id,
    Kind,
    Source,
    SourceLayer,
    Area,
    WorldArea,
    Length,
    WorldLength,
    Zoom,
    Coord,
    OverlapArea,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Func {
    Tag,
    Has,
    Coalesce,
    If,
    Num,
    Int,
    Str,
    Bool,
    Meters,
    LeadingInt,
    Round,
    Floor,
    Ceil,
    Abs,
    Min,
    Max,
    Clamp,
    Log,
    Log10,
    Sqrt,
    Lower,
    Upper,
    Concat,
    Replace,
    StartsWith,
    EndsWith,
    Contains,
    Len,
    Utf16Len,
    In,
    Split,
    SizeZoom,
    IsLatin,
    RemoveLatin,
    StripAccents,
    Transliterate,
    WikidataName,
    Trim,
    RelCount,
    RelMin,
    RelMax,
    RelFirst,
    RelAny,
    RelList,
    RelGet,
    Hash,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Ln,
    Log2,
    Exp,
    Pi,
    E,
    Interpolate,
    InterpolateExp,
    Step,
    TypeOf,
    IndexOf,
    Slice,
}

/// Feature property names (for typo suggestions)
const VARIABLES: &[&str] = &[
    "$id",
    "$kind",
    "$source",
    "$source_layer",
    "$area",
    "$world_area",
    "$length",
    "$world_length",
    "$zoom",
    "$coord",
    "$overlap_area",
    "$closed",
];

/// Function names (for typo suggestions)
const FUNC_NAMES: &[&str] = &[
    "tag",
    "has",
    "coalesce",
    "if",
    "num",
    "int",
    "str",
    "bool",
    "meters",
    "leading_int",
    "round",
    "floor",
    "ceil",
    "abs",
    "min",
    "max",
    "clamp",
    "log",
    "log10",
    "sqrt",
    "lower",
    "upper",
    "concat",
    "replace",
    "starts_with",
    "ends_with",
    "contains",
    "len",
    "utf16_len",
    "in",
    "split",
    "size_zoom",
    "is_latin",
    "remove_latin",
    "transliterate",
    "wikidata_name",
    "trim",
    "rel_count",
    "rel_min",
    "rel_max",
    "rel_first",
    "rel_any",
    "rel_list",
    "rel_get",
    "join",
    "within",
    "near",
    "intersects",
    "agg",
    "side",
    "segment",
    "romanize",
    "regex",
    "hash",
    "sin",
    "cos",
    "tan",
    "asin",
    "acos",
    "atan",
    "atan2",
    "pow",
    "ln",
    "log2",
    "exp",
    "pi",
    "e",
    "interpolate",
    "interpolate_exp",
    "step",
    "typeof",
    "index_of",
    "slice",
];

impl Func {
    fn from_name(s: &str) -> Option<(Func, usize, usize)> {
        use Func::*;
        // (function, min arg count, max arg count)
        Some(match s {
            "tag" => (Tag, 1, 1),
            "has" => (Has, 1, 1),
            "coalesce" => (Coalesce, 1, usize::MAX),
            "if" => (If, 2, 3),
            "num" => (Num, 1, 1),
            "int" => (Int, 1, 1),
            "str" => (Str, 1, 1),
            "bool" => (Bool, 1, 1),
            "meters" => (Meters, 1, 1),
            "leading_int" => (LeadingInt, 1, 1),
            "round" => (Round, 1, 1),
            "floor" => (Floor, 1, 1),
            "ceil" => (Ceil, 1, 1),
            "abs" => (Abs, 1, 1),
            "min" => (Min, 1, usize::MAX),
            "max" => (Max, 1, usize::MAX),
            "clamp" => (Clamp, 3, 3),
            "log" => (Log, 1, 1),
            "log10" => (Log10, 1, 1),
            "sqrt" => (Sqrt, 1, 1),
            "lower" => (Lower, 1, 1),
            "upper" => (Upper, 1, 1),
            "concat" => (Concat, 1, usize::MAX),
            "replace" => (Replace, 3, 3),
            "starts_with" => (StartsWith, 2, 2),
            "ends_with" => (EndsWith, 2, 2),
            "contains" => (Contains, 2, 2),
            "len" => (Len, 1, 1),
            "utf16_len" => (Utf16Len, 1, 1),
            "in" => (In, 2, usize::MAX),
            "split" => (Split, 3, 3),
            "size_zoom" => (SizeZoom, 1, 1),
            "is_latin" => (IsLatin, 1, 1),
            "remove_latin" => (RemoveLatin, 1, 1),
            "strip_accents" => (StripAccents, 1, 1),
            "transliterate" => (Transliterate, 1, 1),
            "wikidata_name" => (WikidataName, 1, 1),
            "trim" => (Trim, 1, 1),
            "rel_count" => (RelCount, 1, 2),
            "rel_min" => (RelMin, 2, 3),
            "rel_max" => (RelMax, 2, 3),
            "rel_first" => (RelFirst, 2, 3),
            "rel_any" => (RelAny, 2, 3),
            "rel_list" => (RelList, 3, 4),
            "rel_get" => (RelGet, 3, 4),
            "hash" => (Hash, 1, 1),
            "sin" => (Sin, 1, 1),
            "cos" => (Cos, 1, 1),
            "tan" => (Tan, 1, 1),
            "asin" => (Asin, 1, 1),
            "acos" => (Acos, 1, 1),
            "atan" => (Atan, 1, 1),
            "atan2" => (Atan2, 2, 2),
            "pow" => (Pow, 2, 2),
            "ln" => (Ln, 1, 1),
            "log2" => (Log2, 1, 1),
            "exp" => (Exp, 1, 1),
            "pi" => (Pi, 0, 0),
            "e" => (E, 0, 0),
            "interpolate" => (Interpolate, 5, usize::MAX),
            "interpolate_exp" => (InterpolateExp, 6, usize::MAX),
            "step" => (Step, 2, usize::MAX),
            "typeof" => (TypeOf, 1, 1),
            "index_of" => (IndexOf, 2, 2),
            "slice" => (Slice, 2, 3),
            _ => return None,
        })
    }

    fn is_relation(self) -> bool {
        use Func::*;
        matches!(
            self,
            RelCount | RelMin | RelMax | RelFirst | RelAny | RelList | RelGet
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Lit(Option<Value>),
    Tag(TagKey),
    Var(Var),
    Not(Box<Node>),
    Neg(Box<Node>),
    Bin(Op, Box<Node>, Box<Node>),
    Call(Func, Vec<Node>),
    /// `join('table', key, 'column')`
    Join(Arc<JoinTable>, Box<Node>, String),
    /// `within('table', 'column')`
    Within(Arc<JoinTable>, String),
    /// `near('table', meters, 'column', 'compare column', value, ...)`
    Near(Arc<JoinTable>, Box<Node>, String, Vec<(String, Node)>),
    /// `intersects('table', 'column'[, meters])`
    Intersects(Arc<JoinTable>, String, Box<Node>),
    /// `agg('table', key)` (collect table)
    Agg(Arc<CollectTable>, Box<Node>),
    /// `side('table', 'left' / 'right', meters)`
    Side(Arc<CollectTable>, bool, Option<Box<Node>>),
    /// `segment(string)` (inserts U+200B at word boundaries)
    Segment(crate::expr::SegmenterRef, Box<Node>),
    /// `romanize(name[, reading])`
    Romanize(crate::expr::SegmenterRef, Box<Node>, Option<Box<Node>>),
    /// `regex(string, 'pattern')`
    Regex(Box<Node>, Re),
    // The rest is only in [`Calc::fast`]
    /// `in(value, ...)` with only constants
    InSet(Box<Node>, ValueSet),
    /// Chain of `if`s comparing one tag with constants
    Switch(Box<Switch>),
    /// Expression that occurs several times in the rules, evaluated once per feature (slot)
    Memo(u32, Box<Node>),
}

#[derive(Debug, Clone, PartialEq)]
struct Switch {
    key: TagKey,
    /// Index into `arms` by tag value
    by_value: planetore_core::fasthash::HashMap<String, u32>,
    arms: Vec<Node>,
    default: Node,
}

impl Switch {
    fn pick(&self, ctx: &Ctx<'_, '_>) -> &Node {
        ctx.tag(&self.key)
            .and_then(|v| self.by_value.get(v))
            .map_or(&self.default, |&i| &self.arms[i as usize])
    }
}

/// The tag and values a condition compares, if it holds for exactly these
fn compared(n: &Node) -> Option<(&TagKey, Vec<&str>)> {
    match n {
        // Numeric constants also equal other spellings of the number
        Node::Bin(Op::Eq, a, b) => match (&**a, &**b) {
            (Node::Tag(k), Node::Lit(Some(Value::String(v)))) if num_str(v).is_none() => {
                Some((k, vec![v]))
            }
            _ => None,
        },
        Node::InSet(a, set) => match &**a {
            Node::Tag(k) => Some((k, set.iter().map(String::as_str).collect())),
            _ => None,
        },
        _ => None,
    }
}

/// Rewrites a tree into one that gives the same values faster
fn optimize(n: &mut Node) {
    const MIN_ARMS: usize = 3;
    n.children_mut().into_iter().for_each(optimize);
    if let Node::Call(Func::In, args) = n
        && args[1..].iter().all(|a| matches!(a, Node::Lit(_)))
    {
        // null equals nothing
        let values = args[1..]
            .iter()
            .filter_map(|a| match a {
                Node::Lit(v) => v.as_ref().map(text),
                _ => None,
            })
            .collect();
        *n = Node::InSet(Box::new(args.swap_remove(0)), ValueSet::new(values));
        return;
    }
    // Children come first, so the rest of a chain may already be a switch
    let mut by_value = planetore_core::fasthash::HashMap::default();
    let mut arms = Vec::new();
    let mut key: Option<TagKey> = None;
    let mut rest = Some(&*n);
    while let Some(Node::Call(Func::If, args)) = rest {
        let Some((k, values)) = compared(&args[0]) else {
            break;
        };
        if key.as_ref().is_some_and(|key| key != k) {
            break;
        }
        key.get_or_insert_with(|| k.clone());
        for v in values {
            by_value.entry(v.to_string()).or_insert(arms.len() as u32);
        }
        arms.push(args[1].clone());
        rest = args.get(2);
    }
    let Some(key) = key else {
        return;
    };
    let default = match rest {
        Some(Node::Switch(s)) if s.key == key => {
            for (v, i) in &s.by_value {
                by_value.entry(v.clone()).or_insert(arms.len() as u32 + i);
            }
            arms.extend(s.arms.iter().cloned());
            s.default.clone()
        }
        Some(d) => d.clone(),
        None => Node::Lit(None),
    };
    if arms.len() >= MIN_ARMS {
        *n = Node::Switch(Box::new(Switch {
            key,
            by_value,
            arms,
            default,
        }));
    }
}

impl Node {
    fn children_mut(&mut self) -> Vec<&mut Node> {
        match self {
            Node::Lit(_) | Node::Tag(_) | Node::Var(_) | Node::Within(..) => Vec::new(),
            Node::Not(a)
            | Node::Neg(a)
            | Node::Join(_, a, _)
            | Node::Agg(_, a)
            | Node::Segment(_, a)
            | Node::Regex(a, _)
            | Node::Intersects(_, _, a)
            | Node::InSet(a, _)
            | Node::Memo(_, a) => vec![&mut **a],
            Node::Bin(_, a, b) => vec![&mut **a, &mut **b],
            Node::Romanize(_, a, b) => std::iter::once(a).chain(b).map(|x| &mut **x).collect(),
            Node::Side(_, _, d) => d.iter_mut().map(|x| &mut **x).collect(),
            Node::Near(_, d, _, pairs) => std::iter::once(&mut **d)
                .chain(pairs.iter_mut().map(|(_, v)| v))
                .collect(),
            Node::Call(_, args) => args.iter_mut().collect(),
            Node::Switch(s) => s.arms.iter_mut().chain([&mut s.default]).collect(),
        }
    }

    /// Whether the node itself (not its children) depends on more than the feature, such as the
    /// geometry type of the rule
    fn varies(&self) -> bool {
        match self {
            Node::Var(v) => !matches!(
                v,
                Var::Id | Var::Kind | Var::Source | Var::SourceLayer | Var::Closed | Var::Coord
            ),
            Node::Call(f, _) => *f == Func::SizeZoom,
            Node::Side(..) | Node::Intersects(..) => true,
            _ => false,
        }
    }
}

/// Finds the expressions that occur several times in a set of rules, and has each evaluated once
/// per feature ([`Node::Memo`]). Every expression is passed to [`Memos::count`], then to
/// [`Memos::apply`].
#[derive(Default)]
pub struct Memos {
    /// Occurrences and, from the first use on, the slot
    seen: planetore_core::fasthash::HashMap<String, (u32, Option<u32>)>,
    slots: u32,
}

impl Memos {
    /// Smaller expressions are as quick to evaluate as to look up
    const MIN_NODES: usize = 5;

    pub fn count(&mut self, c: &mut Calc) {
        self.count_node(&mut c.fast);
    }

    /// Size of the tree and whether it varies
    fn count_node(&mut self, n: &mut Node) -> (usize, bool) {
        let (mut size, mut varies) = (1, n.varies());
        for c in n.children_mut() {
            let (s, v) = self.count_node(c);
            size += s;
            varies |= v;
        }
        if size >= Self::MIN_NODES && !varies {
            self.seen.entry(format!("{n:?}")).or_default().0 += 1;
        }
        (size, varies)
    }

    pub fn apply(&mut self, c: &mut Calc) {
        self.apply_node(&mut c.fast);
    }

    fn apply_node(&mut self, n: &mut Node) {
        if let Some((2.., slot)) = self.seen.get_mut(&format!("{n:?}")) {
            let slot = *slot.get_or_insert_with(|| {
                self.slots += 1;
                self.slots
            });
            let node = std::mem::replace(n, Node::Lit(None));
            *n = Node::Memo(slot, Box::new(node));
            return;
        }
        n.children_mut()
            .into_iter()
            .for_each(|c| self.apply_node(c));
    }
}

/// Result of a [`Node::Memo`], through `f` to copy only what is needed
fn memo<T>(slot: u32, n: &Node, ctx: &Ctx<'_, '_>, f: impl Fn(&Option<Value>) -> T) -> T {
    if let Some((_, v)) = ctx.memo.borrow().iter().find(|(s, _)| *s == slot) {
        return f(v);
    }
    let v = eval(n, ctx);
    let out = f(&v);
    ctx.memo.borrow_mut().push((slot, v));
    out
}

/// Regex compiled at parse time (compared by its pattern string)
#[derive(Clone)]
pub struct Re(Arc<regex::Regex>);

impl std::fmt::Debug for Re {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Regex({:?})", self.0.as_str())
    }
}

impl PartialEq for Re {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_str() == other.0.as_str()
    }
}

/// `${...}` expression
#[derive(Debug, Clone, PartialEq)]
pub struct Calc {
    src: String,
    /// As written; what the expression reads is found here
    root: Node,
    /// What is evaluated
    fast: Node,
}

/// Body of a `${...}` expression. If not closed with `}`, returns everything from `${` so that
/// parsing fails instead of silently treating it as a plain string.
pub fn calc_source(s: &str) -> Option<&str> {
    let t = s.trim();
    let r = t.strip_prefix("${")?;
    Some(r.strip_suffix('}').unwrap_or(t))
}

/// Expression as shown in errors, truncated if long
fn shorten(src: &str) -> String {
    const MAX: usize = 120;
    match src.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}...", &src[..i]),
        None => src.to_string(),
    }
}

impl Calc {
    pub fn parse(src: &str) -> Result<Calc> {
        Self::parse_with(src, &Joins::new())
    }

    /// `joins` are the tables available to `join('table', key, 'column')`
    pub fn parse_with(src: &str, joins: &Joins) -> Result<Calc> {
        if src.starts_with("${") {
            bail!("'{src}' is missing the closing '}}'");
        }
        Self::parse_inner(src, joins).with_context(|| format!("${{{}}}", shorten(src)))
    }

    fn parse_inner(src: &str, joins: &Joins) -> Result<Calc> {
        let tokens = lex(src)?;
        let mut p = Parser {
            tokens,
            pos: 0,
            joins,
            nest: 0,
            depth: 0,
        };
        let root = p.expr(0)?;
        if p.pos != p.tokens.len() {
            bail!("unexpected '{}'", p.tokens[p.pos]);
        }
        check(&root)?;
        let mut fast = root.clone();
        optimize(&mut fast);
        Ok(Calc {
            src: src.to_string(),
            root,
            fast,
        })
    }

    pub fn eval(&self, ctx: &Ctx<'_, '_>) -> Option<Value> {
        eval(&self.fast, ctx)
    }

    /// Relation definition names used by the expression
    pub fn relation_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_relations(&self.root, &mut out);
        out
    }

    /// Feature tag names read by the expression (`name`, `tag('name')`)
    pub fn tag_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_tags(&self.root, &mut out);
        out
    }

    /// Whether the expression uses `wikidata_name` (to warn, since it is null without a
    /// translations file)
    pub fn uses_wikidata(&self) -> bool {
        any_node(&self.root, &|n| {
            matches!(n, Node::Call(Func::WikidataName, _))
        })
    }

    /// `collect` tables used by the expression (`agg` / `side`)
    pub fn collect_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_tables(&self.root, &mut out);
        out
    }

    /// The value if the expression is constant (for checking numeric ranges)
    pub fn constant(&self) -> Option<Option<Value>> {
        match &self.root {
            Node::Lit(v) => Some(v.clone()),
            _ => None,
        }
    }

    /// Guessed type for vector_layers
    pub fn field_type(&self) -> &'static str {
        fn ty(n: &Node) -> &'static str {
            use Func::*;
            match n {
                Node::Lit(Some(v)) => v.type_name(),
                Node::Neg(_) => "Number",
                Node::Not(_) => "Boolean",
                Node::Bin(op, ..) => match op {
                    Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem => "Number",
                    Op::And | Op::Or => "Boolean",
                    _ => "Boolean",
                },
                Node::Var(
                    Var::Id
                    | Var::Area
                    | Var::WorldArea
                    | Var::WorldLength
                    | Var::Length
                    | Var::Zoom
                    | Var::OverlapArea,
                ) => "Number",
                Node::Agg(t, _) => t.field_type(),
                Node::Side(..) => "String",
                Node::Call(f, args) => match f {
                    Num | Int | Meters | LeadingInt | Round | Floor | Ceil | Abs | Min | Max
                    | Clamp | Log | Log10 | Sqrt | Len | Utf16Len | SizeZoom | RelCount
                    | RelMin | RelMax => "Number",
                    Has | Bool | StartsWith | EndsWith | Contains | In | RelAny | IsLatin => {
                        "Boolean"
                    }
                    If => args.get(1).map(ty).unwrap_or("String"),
                    Coalesce => args.first().map(ty).unwrap_or("String"),
                    _ => "String",
                },
                _ => "String",
            }
        }
        ty(&self.root)
    }
}

impl std::fmt::Display for Calc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "${{{}}}", self.src)
    }
}

fn collect_relations(n: &Node, out: &mut Vec<String>) {
    match n {
        Node::Call(f, args) => {
            if f.is_relation()
                && let Some(Node::Lit(Some(Value::String(s)))) = args.first()
                && !out.contains(s)
            {
                out.push(s.clone());
            }
            for a in args {
                collect_relations(a, out);
            }
        }
        Node::Not(a)
        | Node::Neg(a)
        | Node::Join(_, a, _)
        | Node::Agg(_, a)
        | Node::Segment(_, a)
        | Node::Regex(a, _)
        | Node::Intersects(_, _, a)
        | Node::Romanize(_, a, None) => collect_relations(a, out),
        Node::Romanize(_, a, Some(b)) => {
            collect_relations(a, out);
            collect_relations(b, out);
        }
        Node::Side(t, _, d) => {
            if let Some(r) = t.relation()
                && !out.iter().any(|x| x == r)
            {
                out.push(r.to_string());
            }
            if let Some(d) = d {
                collect_relations(d, out);
            }
        }
        Node::Near(_, d, _, pairs) => {
            collect_relations(d, out);
            pairs.iter().for_each(|(_, v)| collect_relations(v, out));
        }
        Node::Bin(_, a, b) => {
            collect_relations(a, out);
            collect_relations(b, out);
        }
        _ => {}
    }
}

/// Names of `collect` tables used by the expression
fn collect_tables(n: &Node, out: &mut Vec<String>) {
    let mut push = |name: &str| {
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    };
    match n {
        Node::Agg(t, a) => {
            push(&t.name);
            collect_tables(a, out);
        }
        Node::Side(t, _, d) => {
            push(&t.name);
            if let Some(d) = d {
                collect_tables(d, out);
            }
        }
        Node::Call(_, args) => args.iter().for_each(|a| collect_tables(a, out)),
        Node::Not(a)
        | Node::Neg(a)
        | Node::Join(_, a, _)
        | Node::Segment(_, a)
        | Node::Regex(a, _)
        | Node::Intersects(_, _, a)
        | Node::Romanize(_, a, None) => collect_tables(a, out),
        Node::Romanize(_, a, Some(b)) => {
            collect_tables(a, out);
            collect_tables(b, out);
        }
        Node::Near(_, d, _, pairs) => {
            collect_tables(d, out);
            pairs.iter().for_each(|(_, v)| collect_tables(v, out));
        }
        Node::Bin(_, a, b) => {
            collect_tables(a, out);
            collect_tables(b, out);
        }
        _ => {}
    }
}

/// Whether any node in the expression satisfies `p`
fn any_node(n: &Node, p: &dyn Fn(&Node) -> bool) -> bool {
    if p(n) {
        return true;
    }
    match n {
        Node::Lit(_) | Node::Tag(_) | Node::Var(_) | Node::Within(..) => false,
        Node::InSet(..) | Node::Switch(_) | Node::Memo(..) => {
            unreachable!("not in the tree as written")
        }
        Node::Not(a)
        | Node::Neg(a)
        | Node::Join(_, a, _)
        | Node::Agg(_, a)
        | Node::Segment(_, a)
        | Node::Regex(a, _)
        | Node::Intersects(_, _, a)
        | Node::Romanize(_, a, None) => any_node(a, p),
        Node::Romanize(_, a, Some(b)) | Node::Bin(_, a, b) => any_node(a, p) || any_node(b, p),
        Node::Call(_, args) => args.iter().any(|a| any_node(a, p)),
        Node::Side(_, _, d) => d.as_ref().is_some_and(|d| any_node(d, p)),
        Node::Near(_, d, _, pairs) => any_node(d, p) || pairs.iter().any(|(_, v)| any_node(v, p)),
    }
}

/// Tag names read by the expression (arguments of relation functions are relation columns and
/// do not count)
fn collect_tags(n: &Node, out: &mut Vec<String>) {
    let mut push = |name: &str| {
        if !out.iter().any(|x| x == name) {
            out.push(name.to_string());
        }
    };
    match n {
        Node::Tag(k) => push(k),
        Node::Call(Func::Tag, args) => {
            if let Some(Node::Lit(Some(Value::String(k)))) = args.first() {
                push(k);
            }
        }
        Node::Call(f, _) if f.is_relation() => {}
        Node::Call(Func::WikidataName, args) => {
            push("wikidata");
            args.iter().for_each(|a| collect_tags(a, out));
        }
        Node::Call(_, args) => args.iter().for_each(|a| collect_tags(a, out)),
        Node::Not(a)
        | Node::Neg(a)
        | Node::Join(_, a, _)
        | Node::Agg(_, a)
        | Node::Segment(_, a)
        | Node::Regex(a, _)
        | Node::Intersects(_, _, a)
        | Node::Romanize(_, a, None) => collect_tags(a, out),
        Node::Romanize(_, a, Some(b)) | Node::Bin(_, a, b) => {
            collect_tags(a, out);
            collect_tags(b, out);
        }
        Node::Side(_, _, Some(d)) => collect_tags(d, out),
        Node::Near(_, d, _, pairs) => {
            collect_tags(d, out);
            pairs.iter().for_each(|(_, v)| collect_tags(v, out));
        }
        _ => {}
    }
}

/// Checks function arguments that must be names (string constants)
fn check(n: &Node) -> Result<()> {
    match n {
        Node::Call(f, args) => {
            if f.is_relation() {
                // The first two (one for rel_count) and the value of the final condition are
                // names
                let named = match f {
                    Func::RelCount => 1,
                    _ => 2,
                };
                for (i, a) in args.iter().enumerate() {
                    let is_where = match f {
                        Func::RelCount => i == 1,
                        Func::RelList | Func::RelGet => i == 3,
                        _ => i == 2,
                    };
                    if (i < named || is_where) && !matches!(a, Node::Lit(Some(Value::String(_)))) {
                        bail!(
                            "the relation functions take names as quoted strings: rel_min('admin', 'level')"
                        );
                    }
                }
            }
            args.iter().try_for_each(check)
        }
        Node::Not(a)
        | Node::Neg(a)
        | Node::Join(_, a, _)
        | Node::Agg(_, a)
        | Node::Segment(_, a)
        | Node::Regex(a, _)
        | Node::Intersects(_, _, a)
        | Node::Romanize(_, a, None) => check(a),
        Node::Romanize(_, a, Some(b)) => {
            check(a)?;
            check(b)
        }
        Node::Side(_, _, Some(d)) => check(d),
        Node::Near(_, d, _, pairs) => {
            check(d)?;
            pairs.iter().try_for_each(|(_, v)| check(v))
        }
        Node::Bin(_, a, b) => {
            check(a)?;
            check(b)
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Lexer and parser

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Sym(&'static str),
}

impl std::fmt::Display for Tok {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Tok::Num(n) => write!(f, "{n}"),
            Tok::Str(s) => write!(f, "'{s}'"),
            Tok::Ident(s) => write!(f, "{s}"),
            Tok::Sym(s) => write!(f, "{s}"),
        }
    }
}

const SYMBOLS: &[&str] = &[
    "==", "!=", "<=", ">=", "&&", "||", "+", "-", "*", "/", "%", "<", ">", "!", "(", ")", ",",
];

fn lex(src: &str) -> Result<Vec<Tok>> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit()))
        {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || ((chars[i] == 'e' || chars[i] == 'E')
                        && chars
                            .get(i + 1)
                            .is_some_and(|c| c.is_ascii_digit() || *c == '-')))
            {
                if chars[i] == 'e' || chars[i] == 'E' {
                    i += 1;
                }
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            out.push(Tok::Num(
                s.parse().map_err(|_| anyhow!("bad number '{s}'"))?,
            ));
        } else if c == '\'' || c == '"' {
            let mut s = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => bail!("unterminated string"),
                    Some('\\') => {
                        s.push(*chars.get(i + 1).ok_or_else(|| anyhow!("bad escape"))?);
                        i += 2;
                    }
                    Some(ch) if *ch == c => {
                        i += 1;
                        break;
                    }
                    Some(ch) => {
                        s.push(*ch);
                        i += 1;
                    }
                }
            }
            out.push(Tok::Str(s));
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || matches!(chars[i], '_' | '$' | ':' | '.'))
            {
                i += 1;
            }
            out.push(Tok::Ident(chars[start..i].iter().collect()));
        } else {
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect();
            let sym = SYMBOLS
                .iter()
                .find(|s| rest.starts_with(**s))
                .ok_or_else(|| anyhow!("unexpected '{c}'"))?;
            out.push(Tok::Sym(sym));
            i += sym.chars().count();
        }
    }
    Ok(out)
}

struct Parser<'j> {
    tokens: Vec<Tok>,
    pos: usize,
    joins: &'j Joins,
    /// Current nesting of expr / unary
    nest: usize,
    /// Depth of the last returned node
    depth: usize,
}

/// Limit on expression tree depth and parse nesting; evaluation and drop are recursive, so too
/// deep a tree would overflow the stack
const MAX_DEPTH: usize = 200;

fn binary_op(t: &Tok) -> Option<(Op, u8)> {
    let name = match t {
        Tok::Sym(s) => *s,
        Tok::Ident(s) if s == "and" => "&&",
        Tok::Ident(s) if s == "or" => "||",
        _ => return None,
    };
    // (operator, binding power)
    Some(match name {
        "||" => (Op::Or, 1),
        "&&" => (Op::And, 2),
        "==" => (Op::Eq, 4),
        "!=" => (Op::Ne, 4),
        "<" => (Op::Lt, 4),
        "<=" => (Op::Le, 4),
        ">" => (Op::Gt, 4),
        ">=" => (Op::Ge, 4),
        "+" => (Op::Add, 5),
        "-" => (Op::Sub, 5),
        "*" => (Op::Mul, 6),
        "/" => (Op::Div, 6),
        "%" => (Op::Rem, 6),
        _ => return None,
    })
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Result<Tok> {
        let t = self
            .tokens
            .get(self.pos)
            .cloned()
            .ok_or_else(|| anyhow!("unexpected end of expression"))?;
        self.pos += 1;
        Ok(t)
    }

    fn expect(&mut self, s: &str) -> Result<()> {
        match self.next()? {
            Tok::Sym(x) if x == s => Ok(()),
            t => bail!("expected '{s}', got '{t}'"),
        }
    }

    /// Increments nesting (the caller restores it)
    fn enter(&mut self) -> Result<()> {
        self.nest += 1;
        if self.nest > MAX_DEPTH {
            bail!("expression is nested too deeply (more than {MAX_DEPTH} levels)");
        }
        Ok(())
    }

    /// Sets the node depth from its children's depth
    fn set_depth(&mut self, children: usize) -> Result<()> {
        self.depth = children + 1;
        if self.depth > MAX_DEPTH {
            bail!(
                "expression is nested too deeply (more than {MAX_DEPTH} levels; split long chains with parentheses)"
            );
        }
        Ok(())
    }

    fn expr(&mut self, min_bp: u8) -> Result<Node> {
        self.enter()?;
        let r = self.expr_inner(min_bp);
        self.nest -= 1;
        r
    }

    fn expr_inner(&mut self, min_bp: u8) -> Result<Node> {
        let mut lhs = self.unary()?;
        let mut d = self.depth;
        while let Some((op, bp)) = self.peek().and_then(binary_op) {
            if bp < min_bp {
                break;
            }
            self.pos += 1;
            let rhs = self.expr(bp + 1)?;
            self.set_depth(d.max(self.depth))?;
            d = self.depth;
            lhs = Node::Bin(op, Box::new(lhs), Box::new(rhs));
        }
        self.depth = d;
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Node> {
        self.enter()?;
        let r = self.unary_inner();
        self.nest -= 1;
        r
    }

    fn unary_inner(&mut self) -> Result<Node> {
        match self.peek() {
            Some(Tok::Sym("!")) => {
                self.pos += 1;
                // not binds weaker than comparisons and stronger than and
                let e = self.expr(3)?;
                self.set_depth(self.depth)?;
                Ok(Node::Not(Box::new(e)))
            }
            Some(Tok::Ident(s)) if s == "not" => {
                self.pos += 1;
                let e = self.expr(3)?;
                self.set_depth(self.depth)?;
                Ok(Node::Not(Box::new(e)))
            }
            Some(Tok::Sym("-")) => {
                self.pos += 1;
                let e = self.unary()?;
                self.set_depth(self.depth)?;
                Ok(Node::Neg(Box::new(e)))
            }
            _ => self.primary(),
        }
    }

    /// `join('table', key, 'column')`: table name and column are string constants
    fn join(&self, args: Vec<Node>) -> Result<Node> {
        let [table, key, field]: [Node; 3] = args
            .try_into()
            .map_err(|a: Vec<Node>| anyhow!("join() takes 3 arguments, got {}", a.len()))?;
        let (Node::Lit(Some(Value::String(table))), Node::Lit(Some(Value::String(field)))) =
            (table, field)
        else {
            bail!(
                "join() takes the join and the column as quoted strings: join('stats', code, 'pop')"
            );
        };
        Ok(Node::Join(self.table(&table, false)?, Box::new(key), field))
    }

    fn table(&self, name: &str, spatial: bool) -> Result<Arc<JoinTable>> {
        let t = self.joins.get(name).ok_or_else(|| {
            anyhow!(
                "unknown join '{name}'{} (define it under 'joins:'; joins: {})",
                crate::did_you_mean(name, self.joins.keys().map(String::as_str)),
                self.joins.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
        if spatial {
            if !t.with_geometry {
                bail!("join '{name}' needs 'geometry: true' for within() / near()");
            }
            t.mark_spatial();
        }
        Ok(t.clone())
    }

    /// `within('table', 'column')`: column of the first polygon in the table containing the
    /// feature's point
    fn within(&self, args: Vec<Node>) -> Result<Node> {
        match args.as_slice() {
            [
                Node::Lit(Some(Value::String(t))),
                Node::Lit(Some(Value::String(f))),
            ] => Ok(Node::Within(self.table(t, true)?, f.clone())),
            _ => bail!(
                "within() takes the join and the column as quoted strings: within('countries', 'iso')"
            ),
        }
    }

    /// `intersects('table', 'column'[, meters])`: column of the first row with any feature vertex
    /// inside the polygon or within the distance of its boundary
    fn intersects(&self, args: Vec<Node>) -> Result<Node> {
        let usage = "intersects() takes the join and the column as quoted strings, and optionally a distance in meters: intersects('countries', 'iso_a2', 10000)";
        let mut it = args.into_iter();
        let (
            Some(Node::Lit(Some(Value::String(t)))),
            Some(Node::Lit(Some(Value::String(f)))),
            dist,
            None,
        ) = (it.next(), it.next(), it.next(), it.next())
        else {
            bail!("{usage}");
        };
        let dist = dist.unwrap_or(Node::Lit(Some(Value::Int(0))));
        Ok(Node::Intersects(self.table(&t, true)?, f, Box::new(dist)))
    }

    /// `near('table', meters, 'column', 'compare column', value, ...)`: column of the first row
    /// in the table whose point is within the distance of the feature's point and where any
    /// compare column equals the value (case-insensitive; any row if no compare columns)
    fn near(&self, args: Vec<Node>) -> Result<Node> {
        let usage = "near() takes the join, a distance in meters, the column, then pairs of a quoted column and a value: near('cities', 50000, 'rank', 'name', name)";
        if args.len() < 3 || args.len().is_multiple_of(2) {
            bail!("{usage}");
        }
        let mut it = args.into_iter();
        let (
            Some(Node::Lit(Some(Value::String(t)))),
            Some(dist),
            Some(Node::Lit(Some(Value::String(f)))),
        ) = (it.next(), it.next(), it.next())
        else {
            bail!("{usage}");
        };
        let mut pairs = Vec::new();
        while let (Some(c), Some(v)) = (it.next(), it.next()) {
            let Node::Lit(Some(Value::String(c))) = c else {
                bail!("{usage}");
            };
            pairs.push((c, v));
        }
        Ok(Node::Near(self.table(&t, true)?, Box::new(dist), f, pairs))
    }

    fn collect_table(&self, name: &str) -> Result<Arc<CollectTable>> {
        self.joins.collects.get(name).cloned().ok_or_else(|| {
            anyhow!(
                "unknown collect '{name}'{} (define it under 'collect:'; collect: {})",
                crate::did_you_mean(name, self.joins.collects.keys().map(String::as_str)),
                self.joins
                    .collects
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }

    /// `agg('table', key)`: value from a collect table
    fn agg(&self, args: Vec<Node>) -> Result<Node> {
        let [table, key]: [Node; 2] = args
            .try_into()
            .map_err(|a: Vec<Node>| anyhow!("agg() takes 2 arguments, got {}", a.len()))?;
        let Node::Lit(Some(Value::String(table))) = table else {
            bail!("agg() takes the collect as a quoted string: agg('river_length', key)");
        };
        Ok(Node::Agg(self.collect_table(&table)?, Box::new(key)))
    }

    /// `segment(string)`: inserts line break opportunities (U+200B) at word boundaries (the
    /// schema's `segmenter:`)
    fn segment(&self, args: Vec<Node>) -> Result<Node> {
        let [text]: [Node; 1] = args
            .try_into()
            .map_err(|a: Vec<Node>| anyhow!("segment() takes 1 argument, got {}", a.len()))?;
        let s = self.joins.segmenter.clone().ok_or_else(|| {
            anyhow!(
                "segment() needs a segmenter (add 'segmenter: {{dictionary: ...}}' to the schema)"
            )
        })?;
        Ok(Node::Segment(s, Box::new(text)))
    }

    /// `regex(string, 'pattern')`: first match (or its first group if any); null if no match
    fn regex(args: Vec<Node>) -> Result<Node> {
        let [text, pattern]: [Node; 2] = args
            .try_into()
            .map_err(|a: Vec<Node>| anyhow!("regex() takes 2 arguments, got {}", a.len()))?;
        let Node::Lit(Some(Value::String(pattern))) = pattern else {
            bail!("regex() takes the pattern as a quoted string: regex(ref, '^[ABM][0-9]+')");
        };
        let re = regex::Regex::new(&pattern).map_err(|e| anyhow!("regex(): {e}"))?;
        Ok(Node::Regex(Box::new(text), Re(Arc::new(re))))
    }

    /// `romanize(name[, reading])`: romanizes a Japanese name (dictionary from the schema's
    /// `segmenter:`, spelling from `romanize:`)
    fn romanize(&self, args: Vec<Node>) -> Result<Node> {
        if !(1..=2).contains(&args.len()) {
            bail!("romanize() takes 1 or 2 arguments, got {}", args.len());
        }
        let s = self.joins.segmenter.clone().ok_or_else(|| {
            anyhow!(
                "romanize() needs a segmenter (add 'segmenter: {{dictionary: ...}}' to the schema)"
            )
        })?;
        let mut args = args.into_iter();
        let name = args.next().unwrap();
        Ok(Node::Romanize(s, Box::new(name), args.next().map(Box::new)))
    }

    /// `side('table', 'left' / 'right', meters)`: value of the polygon (from a `reduce: rings`
    /// table) on the left or right of the line
    fn side(&self, args: Vec<Node>) -> Result<Node> {
        let usage = "side() takes a collect with reduce: rings, 'left' or 'right', and optionally a distance in meters: side('countries', 'left')";
        if !(2..=3).contains(&args.len()) {
            bail!("{usage}");
        }
        let mut it = args.into_iter();
        let (Some(Node::Lit(Some(Value::String(t)))), Some(Node::Lit(Some(Value::String(dir))))) =
            (it.next(), it.next())
        else {
            bail!("{usage}");
        };
        let left = match dir.as_str() {
            "left" => true,
            "right" => false,
            _ => bail!("{usage}"),
        };
        let table = self.collect_table(&t)?;
        if table.reduce != crate::collect::Reduce::Rings || table.relation().is_none() {
            bail!("side() needs a collect with each: relations and reduce: rings ('{t}' is not)");
        }
        Ok(Node::Side(table, left, it.next().map(Box::new)))
    }

    fn primary(&mut self) -> Result<Node> {
        // Leaves have depth 1; parentheses keep the inner depth, calls are one deeper than args
        self.depth = 1;
        match self.next()? {
            Tok::Num(n) => Ok(Node::Lit(number(n))),
            Tok::Str(s) => Ok(Node::Lit(Some(Value::String(s)))),
            Tok::Sym("(") => {
                let e = self.expr(0)?;
                self.expect(")")?;
                Ok(e)
            }
            Tok::Ident(name) => {
                if matches!(self.peek(), Some(Tok::Sym("("))) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    let mut d = 0;
                    if !matches!(self.peek(), Some(Tok::Sym(")"))) {
                        loop {
                            args.push(self.expr(0)?);
                            d = d.max(self.depth);
                            match self.next()? {
                                Tok::Sym(",") => continue,
                                Tok::Sym(")") => break,
                                t => bail!("expected ',' or ')', got '{t}'"),
                            }
                        }
                    } else {
                        self.pos += 1;
                    }
                    self.set_depth(d)?;
                    match name.as_str() {
                        "join" => return self.join(args),
                        "within" => return self.within(args),
                        "near" => return self.near(args),
                        "intersects" => return self.intersects(args),
                        "agg" => return self.agg(args),
                        "side" => return self.side(args),
                        "segment" => return self.segment(args),
                        "romanize" => return self.romanize(args),
                        "regex" => return Self::regex(args),
                        _ => {}
                    }
                    let (f, lo, hi) = Func::from_name(&name).ok_or_else(|| {
                        anyhow!(
                            "unknown function '{name}'{}",
                            crate::did_you_mean(&name, FUNC_NAMES.iter().copied())
                        )
                    })?;
                    if args.len() < lo || args.len() > hi {
                        bail!(
                            "{name}() takes {lo}{} arguments, got {}",
                            if hi == lo {
                                String::new()
                            } else if hi == usize::MAX {
                                " or more".into()
                            } else {
                                format!(" to {hi}")
                            },
                            args.len()
                        );
                    }
                    // `tag('name')` is the tag itself
                    if let (Func::Tag, [Node::Lit(Some(Value::String(k)))]) = (f, &args[..]) {
                        return Ok(Node::Tag(TagKey::new(k)));
                    }
                    return Ok(Node::Call(f, args));
                }
                Ok(match name.as_str() {
                    "true" => Node::Lit(Some(Value::Bool(true))),
                    "false" => Node::Lit(Some(Value::Bool(false))),
                    "null" => Node::Lit(None),
                    "$id" => Node::Var(Var::Id),
                    "$kind" => Node::Var(Var::Kind),
                    "$source" => Node::Var(Var::Source),
                    "$source_layer" => Node::Var(Var::SourceLayer),
                    "$area" => Node::Var(Var::Area),
                    "$world_area" => Node::Var(Var::WorldArea),
                    "$zoom" => Node::Var(Var::Zoom),
                    "$length" => Node::Var(Var::Length),
                    "$world_length" => Node::Var(Var::WorldLength),
                    "$coord" => Node::Var(Var::Coord),
                    "$overlap_area" => Node::Var(Var::OverlapArea),
                    "$closed" => Node::Var(Var::Closed),
                    s if s.starts_with('$') => bail!(
                        "unknown variable '{s}'{} ({})",
                        crate::did_you_mean(s, VARIABLES.iter().copied()),
                        VARIABLES.join(" / ")
                    ),
                    "and" | "or" | "not" => bail!("unexpected '{name}'"),
                    _ => Node::Tag(TagKey::new(&name)),
                })
            }
            t => bail!("unexpected '{t}'"),
        }
    }
}

// ---------------------------------------------------------------------------
// Evaluation

/// Value used only for comparison or truthiness; tags and literals are borrowed, not copied
/// (avoids allocating a string for every `highway == 'motorway'`, which YAML schemas are full of)
enum Ev<'x> {
    Str(&'x str),
    Val(std::borrow::Cow<'x, Value>),
}

impl Ev<'_> {
    fn num(&self) -> Option<f64> {
        match self {
            Ev::Str(s) => num_str(s),
            Ev::Val(v) => num(v),
        }
    }

    fn text(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Ev::Str(s) => (*s).into(),
            Ev::Val(v) => match v.as_ref() {
                Value::String(s) => s.as_str().into(),
                other => text(other).into(),
            },
        }
    }

    fn truthy(&self) -> bool {
        match self {
            Ev::Str(s) => !s.is_empty(),
            Ev::Val(v) => truthy_value(v),
        }
    }

    /// The value if it is a string
    fn as_str(&self) -> Option<&str> {
        match self {
            Ev::Str(s) => Some(s),
            Ev::Val(v) => v.as_str(),
        }
    }

    /// `==` of two values that are not null: as numbers if both are, otherwise as strings
    fn equals(&self, other: &Ev<'_>) -> bool {
        // Equal strings are equal either way, so numbers are parsed only when they differ
        if let (Some(a), Some(b)) = (self.as_str(), other.as_str()) {
            return a == b || num_str(b).is_some_and(|q| num_str(a) == Some(q));
        }
        match (self.num(), other.num()) {
            (Some(p), Some(q)) => p == q,
            _ => self.text() == other.text(),
        }
    }
}

fn eval_ev<'x, 'a: 'x>(n: &'x Node, ctx: &Ctx<'_, 'a>) -> Option<Ev<'x>> {
    match n {
        Node::Lit(v) => v.as_ref().map(|v| Ev::Val(std::borrow::Cow::Borrowed(v))),
        Node::Tag(k) => ctx.tag(k).map(Ev::Str),
        Node::Call(Func::If, args) => eval_ev(if_branch(args, ctx)?, ctx),
        Node::Call(Func::Coalesce, args) => args
            .iter()
            .find_map(|x| eval_ev(x, ctx).filter(|v| v.as_str() != Some(""))),
        Node::Switch(s) => eval_ev(s.pick(ctx), ctx),
        _ => eval(n, ctx).map(|v| Ev::Val(std::borrow::Cow::Owned(v))),
    }
}

/// The argument `if(cond, a, b)` evaluates to (`None` without `b`)
fn if_branch<'x>(args: &'x [Node], ctx: &Ctx<'_, '_>) -> Option<&'x Node> {
    if test(&args[0], ctx) {
        args.get(1)
    } else {
        args.get(2)
    }
}

/// Whether the value is truthy, without building it for conditions
fn test(n: &Node, ctx: &Ctx<'_, '_>) -> bool {
    match n {
        Node::Not(a) => !test(a, ctx),
        Node::Bin(Op::And, a, b) => test(a, ctx) && test(b, ctx),
        Node::Bin(Op::Or, a, b) => test(a, ctx) || test(b, ctx),
        Node::Bin(op @ (Op::Eq | Op::Ne), a, b) => {
            let eq = match (eval_ev(a, ctx), eval_ev(b, ctx)) {
                (None, None) => true,
                (Some(x), Some(y)) => x.equals(&y),
                _ => false,
            };
            eq == (*op == Op::Eq)
        }
        Node::Call(Func::Has, args) => {
            eval_ev(&args[0], ctx).is_some_and(|v| v.as_str() != Some(""))
        }
        Node::Call(Func::Bool, args) => eval_ev(&args[0], ctx).is_some_and(|v| match v.as_str() {
            Some(s) => !matches!(s, "" | "0" | "false" | "no"),
            None => v.truthy(),
        }),
        Node::Call(Func::In, args) => {
            let Some(x) = eval_ev(&args[0], ctx) else {
                return false;
            };
            let t = x.text();
            args[1..].iter().any(|a| match a {
                Node::Lit(Some(Value::String(s))) => *s == *t,
                _ => eval_ev(a, ctx).is_some_and(|v| v.text() == t),
            })
        }
        Node::InSet(a, set) => eval_ev(a, ctx).is_some_and(|v| set.has(&v.text())),
        Node::Switch(s) => test(s.pick(ctx), ctx),
        Node::Memo(slot, a) => memo(*slot, a, ctx, truthy),
        _ => eval_ev(n, ctx).is_some_and(|v| v.truthy()),
    }
}

fn eval(n: &Node, ctx: &Ctx<'_, '_>) -> Option<Value> {
    match n {
        Node::Lit(v) => v.clone(),
        Node::Tag(k) => ctx.tag(k).map(Value::from),
        Node::Var(v) => match v {
            Var::Id => Some(Value::Int(ctx.f.id)),
            Var::Kind => Some(Value::from(match ctx.f.kind {
                ElementKind::Node => "node",
                ElementKind::Way => "way",
                ElementKind::Relation => "relation",
                ElementKind::Other => "",
            })),
            Var::Source => Some(Value::from(ctx.f.source)),
            Var::Closed => Some(Value::Bool(ctx.f.can_be(GeometryType::Polygon))),
            Var::SourceLayer => ctx.f.source_layer.map(Value::from),
            Var::Area => {
                let g = ctx.measured()?;
                if !matches!(g, Geometry::Polygon(_)) {
                    return None;
                }
                let m = meters_per_world(g)?;
                number(area(g) * m * m)
            }
            Var::Zoom => ctx.zoom.map(|z| Value::Int(z as i64)),
            Var::OverlapArea => ctx.overlap_area.and_then(number),
            Var::Coord => {
                if !ctx.f.can_be(GeometryType::Point) {
                    return None;
                }
                match ctx.geometry(GeometryType::Point)? {
                    Geometry::Point(ps) if ps.len() == 1 => Some(Value::String(coord_key(ps[0]))),
                    _ => None,
                }
            }
            Var::WorldArea => {
                let g = ctx.measured()?;
                if !matches!(g, Geometry::Polygon(_)) {
                    return None;
                }
                number(area(g) * WORLD_CIRCUMFERENCE_METERS * WORLD_CIRCUMFERENCE_METERS)
            }
            Var::Length | Var::WorldLength => {
                // Without a fixed type (collect etc.), closed ways are also measured as lines
                let g = match ctx.geometry_type.get() {
                    None if ctx.f.can_be(GeometryType::Line) => ctx.geometry(GeometryType::Line)?,
                    _ => ctx.measured()?,
                };
                if !matches!(g, Geometry::Line(_)) {
                    return None;
                }
                let scale = if *v == Var::Length {
                    meters_per_world(g)?
                } else {
                    WORLD_CIRCUMFERENCE_METERS
                };
                number(length(g) * scale)
            }
        },
        Node::Not(_) => Some(Value::Bool(test(n, ctx))),
        Node::Neg(a) => number(-eval_ev(a, ctx)?.num()?),
        Node::Bin(op, a, b) => match op {
            Op::And | Op::Or | Op::Eq | Op::Ne => Some(Value::Bool(test(n, ctx))),
            _ => {
                let l = eval_ev(a, ctx)?.num()?;
                let r = eval_ev(b, ctx)?.num()?;
                match op {
                    Op::Add => number(l + r),
                    Op::Sub => number(l - r),
                    Op::Mul => number(l * r),
                    Op::Div => (r != 0.0).then(|| number(l / r)).flatten(),
                    Op::Rem => (r != 0.0).then(|| number(l % r)).flatten(),
                    Op::Lt => Some(Value::Bool(l < r)),
                    Op::Le => Some(Value::Bool(l <= r)),
                    Op::Gt => Some(Value::Bool(l > r)),
                    Op::Ge => Some(Value::Bool(l >= r)),
                    _ => unreachable!(),
                }
            }
        },
        Node::Call(Func::Has | Func::Bool | Func::In, _) | Node::InSet(..) => {
            Some(Value::Bool(test(n, ctx)))
        }
        Node::Switch(s) => eval(s.pick(ctx), ctx),
        Node::Memo(slot, a) => memo(*slot, a, ctx, Option::clone),
        Node::Call(f, args) => call(*f, args, ctx),
        Node::Join(t, key, field) => {
            let key = key_string(eval(key, ctx)?);
            t.get(&key, field).map(Value::from)
        }
        Node::Within(t, field) => {
            let p = ctx.point()?;
            crate::spatial::field(t.spatial()?.within(p)?, field).map(Value::from)
        }
        Node::Agg(t, key) => {
            let key = key_string(eval(key, ctx)?);
            t.get(&key)?.value.clone()
        }
        Node::Regex(text, re) => {
            let t = eval_ev(text, ctx)?;
            let t = t.text();
            let c = re.0.captures(&t)?;
            let m = c.get(1).or_else(|| c.get(0))?;
            Some(Value::String(m.as_str().to_string()))
        }
        Node::Segment(s, text) => match eval(text, ctx)? {
            Value::String(t) => Some(Value::String(s.segment(&t).into_owned())),
            v => Some(v),
        },
        Node::Romanize(s, name, reading) => {
            let Value::String(name) = eval(name, ctx)? else {
                return None;
            };
            let reading = match reading.as_ref().and_then(|r| eval(r, ctx)) {
                Some(Value::String(r)) if !r.is_empty() => Some(r),
                _ => None,
            };
            s.romanize(&name, reading.as_deref()).map(Value::String)
        }
        Node::Side(t, left, dist) => {
            let d = match dist {
                Some(d) => num(&eval(d, ctx)?)?,
                None => 10.0,
            };
            t.side(ctx, *left, d)
        }
        Node::Intersects(t, field, dist) => {
            let d = num(&eval(dist, ctx)?)? / WORLD_CIRCUMFERENCE_METERS;
            let g = ctx.measured()?;
            let row = t.spatial()?.intersecting(g, d.max(0.0))?;
            crate::spatial::field(row, field).map(Value::from)
        }
        Node::Near(t, dist, field, pairs) => {
            let p = ctx.point()?;
            let d = num(&eval(dist, ctx)?)? / WORLD_CIRCUMFERENCE_METERS;
            let wants: Vec<(&str, Option<String>)> = pairs
                .iter()
                .map(|(c, v)| {
                    let v = eval(v, ctx).map(|v| key_string(v).to_lowercase());
                    (c.as_str(), v.filter(|v| !v.is_empty()))
                })
                .collect();
            let row = t.spatial()?.near(p, d, |row| {
                wants.is_empty()
                    || wants
                        .iter()
                        .any(|(c, v)| match (v, crate::spatial::field(row, c)) {
                            (Some(v), Some(x)) => x.to_lowercase() == *v,
                            _ => false,
                        })
            })?;
            crate::spatial::field(row, field).map(Value::from)
        }
    }
}

fn arg_str(args: &[Node], i: usize, ctx: &Ctx<'_, '_>) -> Option<String> {
    args.get(i).and_then(|a| eval(a, ctx)).map(|v| text(&v))
}

fn lit_str(n: &Node) -> &str {
    match n {
        Node::Lit(Some(Value::String(s))) => s,
        _ => "",
    }
}

fn call(f: Func, args: &[Node], ctx: &Ctx<'_, '_>) -> Option<Value> {
    use Func::*;
    let a = |i: usize| eval(&args[i], ctx);
    // Arguments only compared or read as strings borrow tags and literals instead of copying
    let e = |i: usize| args.get(i).and_then(|x| eval_ev(x, ctx));
    let n = |i: usize| e(i).and_then(|v| v.num());
    match f {
        Tag => {
            let k = e(0)?;
            ctx.f.tag(&k.text()).map(Value::from)
        }
        Has | Bool | In => unreachable!("evaluated by test"),
        Coalesce => args
            .iter()
            .find_map(|x| eval(x, ctx).filter(|v| !matches!(v, Value::String(s) if s.is_empty()))),
        If => eval(if_branch(args, ctx)?, ctx),
        Num => number(n(0)?),
        Int => a(0).and_then(|v| int_value(&v)).map(Value::Int),
        Str => a(0).map(|v| Value::String(text(&v))),
        Meters => number(parse_meters(&e(0)?.text())?),
        LeadingInt => parse_leading_int(&e(0)?.text()).map(Value::Int),
        Round => number(n(0)?.round()),
        Floor => number(n(0)?.floor()),
        Ceil => number(n(0)?.ceil()),
        Abs => number(n(0)?.abs()),
        Min | Max => {
            let vals: Vec<f64> = (0..args.len()).filter_map(n).collect();
            let v = if f == Min {
                vals.into_iter().reduce(f64::min)
            } else {
                vals.into_iter().reduce(f64::max)
            };
            number(v?)
        }
        Clamp => number(n(0)?.clamp(n(1)?, n(2)?.max(n(1)?))),
        Log => number(n(0)?.ln()),
        Log10 => number(n(0)?.log10()),
        Sqrt => number(n(0)?.sqrt()),
        Lower => Some(Value::String(e(0)?.text().to_lowercase())),
        Upper => Some(Value::String(e(0)?.text().to_uppercase())),
        Concat => {
            let s: String = (0..args.len())
                .filter_map(|i| a(i).map(|v| text(&v)))
                .collect();
            Some(Value::String(s))
        }
        Replace => {
            let s = text(&a(0)?);
            let from = arg_str(args, 1, ctx)?;
            let to = arg_str(args, 2, ctx).unwrap_or_default();
            if from.is_empty() {
                return Some(Value::String(s));
            }
            Some(Value::String(s.replace(&from, &to)))
        }
        StartsWith => Some(Value::Bool(e(0)?.text().starts_with(&*e(1)?.text()))),
        EndsWith => Some(Value::Bool(e(0)?.text().ends_with(&*e(1)?.text()))),
        Contains => Some(Value::Bool(e(0)?.text().contains(&*e(1)?.text()))),
        Len => Some(Value::Int(e(0)?.text().chars().count() as i64)),
        Utf16Len => Some(Value::Int(e(0)?.text().encode_utf16().count() as i64)),
        Split => {
            let s = e(0)?;
            let s = s.text();
            let sep = e(1)?;
            let sep = sep.text();
            let i = int_value(&a(2)?)?;
            if sep.is_empty() || i < 0 {
                return None;
            }
            s.split(&*sep)
                .nth(i as usize)
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(Value::from)
        }
        SizeZoom => {
            let px = n(0)?;
            let g = ctx.measured()?;
            Some(Value::Int(size_zoom(world_size(g), px)))
        }
        IsLatin => Some(Value::Bool(planetore_core::names::contains_only_latin(
            Some(&text(&a(0)?)),
        ))),
        RemoveLatin => Some(Value::String(planetore_core::names::remove_latin(&text(
            &a(0)?,
        )))),
        StripAccents => Some(Value::String(planetore_core::names::strip_accents(&text(
            &a(0)?,
        )))),
        Transliterate => planetore_core::translit::transliterate(&text(&a(0)?)).map(Value::String),
        WikidataName => {
            let lang = text(&a(0)?);
            let id = planetore_core::wikidata::parse_qid(ctx.f.tag("wikidata")?)?;
            planetore_core::wikidata::global()?
                .get(id, &lang)
                .map(|s| Value::String(s.to_string()))
        }
        Trim => Some(Value::String(text(&a(0)?).trim().to_string())),
        RelCount | RelMin | RelMax | RelFirst | RelAny | RelList | RelGet => {
            relation_call(f, args, ctx)
        }
        Hash => Some(Value::Int(hash53(&e(0)?.text()) as i64)),
        Sin => number(n(0)?.sin()),
        Cos => number(n(0)?.cos()),
        Tan => number(n(0)?.tan()),
        Asin => number(n(0)?.asin()),
        Acos => number(n(0)?.acos()),
        Atan => number(n(0)?.atan()),
        Atan2 => number(n(0)?.atan2(n(1)?)),
        Pow => number(n(0)?.powf(n(1)?)),
        Ln => number(n(0)?.ln()),
        Log2 => number(n(0)?.log2()),
        Exp => number(n(0)?.exp()),
        Pi => number(std::f64::consts::PI),
        E => number(std::f64::consts::E),
        Interpolate | InterpolateExp => {
            // interpolate(x, x0, y0, x1, y1, ...) / interpolate_exp(base, x, x0, y0, ...)
            let (base, first) = if f == InterpolateExp {
                (n(0)?, 1)
            } else {
                (1.0, 0)
            };
            let x = n(first)?;
            let stops: Vec<(f64, f64)> = args[first + 1..]
                .chunks(2)
                .filter(|c| c.len() == 2)
                .enumerate()
                .map(|(i, _)| Some((n(first + 1 + 2 * i)?, n(first + 2 + 2 * i)?)))
                .collect::<Option<_>>()?;
            number(interpolate(&stops, x, base)?)
        }
        Step => {
            // step(x, y0, x1, y1, ...): y0 if x < x1, otherwise the value of the last step <= x
            let x = n(0)?;
            let mut out = 1;
            let mut i = 2;
            while i + 1 < args.len() {
                if x >= n(i)? {
                    out = i + 1;
                } else {
                    break;
                }
                i += 2;
            }
            a(out)
        }
        TypeOf => Some(Value::from(match a(0) {
            None => "null",
            Some(Value::String(_)) => "string",
            Some(Value::Bool(_)) => "boolean",
            Some(_) => "number",
        })),
        IndexOf => {
            let s = e(0)?.text().to_string();
            let t = e(1)?.text().to_string();
            Some(Value::Int(match s.find(&t) {
                Some(b) => s[..b].chars().count() as i64,
                None => -1,
            }))
        }
        Slice => {
            let s = e(0)?.text().to_string();
            let len = s.chars().count() as i64;
            let at = |v: i64| if v < 0 { (len + v).max(0) } else { v.min(len) };
            let start = at(int_value(&a(1)?)?);
            let end = match args.get(2) {
                Some(_) => at(int_value(&a(2)?)?),
                None => len,
            };
            Some(Value::String(
                s.chars()
                    .skip(start as usize)
                    .take((end - start).max(0) as usize)
                    .collect(),
            ))
        }
    }
}

/// 53-bit hash of a string (FNV-1a; fits losslessly in a JavaScript number)
pub fn hash53(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h & ((1u64 << 53) - 1)
}

/// Interpolates between stops (linear if `base` is 1, exponential otherwise; same formula as
/// MapLibre's interpolate)
fn interpolate(stops: &[(f64, f64)], x: f64, base: f64) -> Option<f64> {
    let first = stops.first()?;
    let last = stops.last()?;
    if x <= first.0 {
        return Some(first.1);
    }
    if x >= last.0 {
        return Some(last.1);
    }
    let i = stops.windows(2).position(|w| x < w[1].0)?;
    let ((x0, y0), (x1, y1)) = (stops[i], stops[i + 1]);
    let d = x1 - x0;
    let t = if d <= 0.0 {
        0.0
    } else if (base - 1.0).abs() < 1e-12 {
        (x - x0) / d
    } else {
        (base.powf(x - x0) - 1.0) / (base.powf(d) - 1.0)
    };
    Some(y0 + (y1 - y0) * t)
}

fn relation_call(f: Func, args: &[Node], ctx: &Ctx<'_, '_>) -> Option<Value> {
    use Func::*;
    let store = ctx.relations()?;
    // Most features are in no relation; only these have a value then
    if ctx.memberships().is_empty() && !matches!(f, RelCount | RelAny) {
        return None;
    }
    let def = store.def_index(lit_str(&args[0]))?;
    let value = match f {
        RelCount => None,
        _ => Some(store.value_index(def, lit_str(&args[1]))?),
    };
    let where_arg = match f {
        RelCount => args.get(1),
        RelList | RelGet => args.get(3),
        _ => args.get(2),
    };
    let cond = match where_arg {
        Some(w) => Some(store.value_index(def, lit_str(w))?),
        None => None,
    };
    // Relations of this definition that match the condition, in order
    let rels = ctx
        .memberships()
        .iter()
        .filter(|m| m.def == def)
        .map(|m| store.record(def, m.record))
        .filter(|r| cond.is_none_or(|c| truthy(&r[c])));
    let values = || {
        let v = value.unwrap();
        rels.clone().filter_map(move |r| r[v].clone())
    };
    match f {
        RelCount => Some(Value::Int(rels.count() as i64)),
        RelMin => number(values().filter_map(|v| num(&v)).reduce(f64::min)?),
        RelMax => number(values().filter_map(|v| num(&v)).reduce(f64::max)?),
        RelFirst => values().next(),
        RelAny => Some(Value::Bool(
            rels.clone().any(|r| truthy(&r[value.unwrap()])),
        )),
        RelList => {
            let sep = arg_str(args, 2, ctx).unwrap_or_else(|| ";".into());
            let mut seen: Vec<String> = Vec::new();
            for v in values() {
                let t = text(&v);
                if !t.is_empty() && !seen.contains(&t) {
                    seen.push(t);
                }
            }
            (!seen.is_empty()).then(|| Value::String(seen.join(&sep)))
        }
        RelGet => {
            let i = int_value(&eval(&args[2], ctx)?)?;
            if i < 0 {
                return None;
            }
            let mut seen: Vec<String> = Vec::new();
            for v in values() {
                let t = text(&v);
                if !t.is_empty() && !seen.contains(&t) {
                    seen.push(t);
                }
            }
            seen.into_iter().nth(i as usize).map(Value::String)
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::ReadyGeometry;

    fn eval_with(src: &str, tags: &[(&str, &str)], g: Geometry) -> Option<Value> {
        let g = ReadyGeometry(g);
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: Some("ne_10m_lakes"),
            kind: ElementKind::Way,
            id: 42,
            tags,
            geometry: &g,
        };
        let c = Calc::parse(src).unwrap();
        c.eval(&Ctx::new(&sf))
    }

    fn ev(src: &str, tags: &[(&str, &str)]) -> Option<Value> {
        eval_with(src, tags, Geometry::Point(vec![[0.5, 0.5]]))
    }

    #[test]
    fn too_deep_expressions_are_errors_not_crashes() {
        let deep = [
            format!("{}1{}", "(".repeat(20_000), ")".repeat(20_000)),
            format!("{}1", "-".repeat(50_000)),
            format!("{}x", "not ".repeat(20_000)),
            format!("{}1{}", "abs(".repeat(5_000), ")".repeat(5_000)),
            vec!["1"; 100_000].join(" + "),
            vec!["x"; 100_000].join(" || "),
        ];
        for src in &deep {
            let e = Calc::parse(src).expect_err("too deep");
            assert!(
                e.root_cause().to_string().contains("nested too deeply"),
                "{e:#}"
            );
            assert!(e.to_string().len() < 200, "{e}");
        }
    }

    #[test]
    fn expressions_up_to_the_limit_parse_and_evaluate() {
        let chain = vec!["1"; MAX_DEPTH].join(" + ");
        assert_eq!(ev(&chain, &[]), Some(Value::Int(MAX_DEPTH as i64)));
        assert!(Calc::parse(&vec!["1"; MAX_DEPTH + 1].join(" + ")).is_err());
        // Long chains can be written by splitting with parentheses
        let part = vec!["1"; MAX_DEPTH - 1].join(" + ");
        let split = format!("({part}) + ({part})");
        assert_eq!(
            ev(&split, &[]),
            Some(Value::Int(2 * (MAX_DEPTH as i64 - 1)))
        );
        let calls = format!("{}1{}", "abs(".repeat(90), ")".repeat(90));
        assert_eq!(ev(&calls, &[]), Some(Value::Int(1)));
    }

    #[test]
    fn arithmetic_and_comparison() {
        assert_eq!(ev("1 + 2 * 3", &[]), Some(Value::Int(7)));
        assert_eq!(ev("(1 + 2) * 3", &[]), Some(Value::Int(9)));
        assert_eq!(ev("7 / 2", &[]), Some(Value::Double(3.5)));
        assert_eq!(ev("-ele + 1", &[("ele", "10")]), Some(Value::Int(-9)));
        assert_eq!(ev("ele * 2", &[("ele", "x")]), None);
        assert_eq!(ev("ele * 2", &[]), None);
        assert_eq!(ev("1 / 0", &[]), None);
        assert_eq!(
            ev("admin_level <= 4", &[("admin_level", "4")]),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ev("highway == 'primary'", &[("highway", "primary")]),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ev("layer == 1", &[("layer", "1.0")]),
            Some(Value::Bool(true))
        );
        assert_eq!(ev("name != null", &[]), Some(Value::Bool(false)));
        assert_eq!(
            ev(
                "bool(bridge) and not bool(tunnel) || false",
                &[("bridge", "yes"), ("tunnel", "no")]
            ),
            Some(Value::Bool(true))
        );
        assert_eq!(ev("!has(name) && 1 < 2", &[]), Some(Value::Bool(true)));
        assert_eq!(ev("not 1 == 2", &[]), Some(Value::Bool(true)));
        assert_eq!(ev("name:en", &[("name:en", "A")]), Some(Value::from("A")));
        assert_eq!(
            ev("tag('ISO3166-1')", &[("ISO3166-1", "JP")]),
            Some(Value::from("JP"))
        );
    }

    /// The rewritten tree gives the values of the tree as written, also when they are memoized
    #[test]
    fn optimized_expressions_keep_their_meaning() {
        let srcs = [
            "if(k == 'a', 1, if(k == 'b', x, if(in(k, 'c', 'a', 'd'), 3, if(k == 'e', 4))))",
            "if(k == 'a', 1, if(k == 'b', x, if(in(k, 'c', 'a', 'd'), 3, if(has(x), 5, 6))))",
            "if(k == 'a', 1, if(k == '1', 2, if(k == 'b', 3, if(k == 'c', 4, if(k == 'd', 5)))))",
            "if(k == 'a', '', if(k == 'b', null, if(k == 'c', 0, x))) == x",
            "if(k == 'a', 1, if(x == 'a', 2, if(k == 'b', 3, if(k == 'c', 4, if(k == 'd', 5)))))",
            "in(k, 1, 'a', null, 2.5, true)",
            "in(num(k), 1, '2.5') or in(x, 'x', 'y')",
            "not if(k == 'a', 0, if(k == 'b', 'q', if(k == 'c', '', 1)))",
            "coalesce(if(k == 'a', '', if(k == 'b', null, if(k == 'c', x))), 'z')",
        ];
        let mut calcs: Vec<Calc> = srcs
            .iter()
            .chain(&srcs)
            .map(|s| Calc::parse(s).unwrap())
            .collect();
        assert!(matches!(calcs[0].fast, Node::Switch(_)));
        assert!(matches!(calcs[5].fast, Node::InSet(..)));
        let plain = calcs.clone();
        let mut memos = Memos::default();
        calcs.iter_mut().for_each(|c| memos.count(c));
        calcs.iter_mut().for_each(|c| memos.apply(c));
        assert!(matches!(calcs[0].fast, Node::Memo(..)));
        for k in [
            None,
            Some(""),
            Some("a"),
            Some("b"),
            Some("c"),
            Some("d"),
            Some("e"),
            Some("1"),
            Some("1.0"),
            Some("2.5"),
            Some("true"),
        ] {
            for x in [None, Some(""), Some("x"), Some("a"), Some("0")] {
                let tags: Vec<(&str, &str)> = [("k", k), ("x", x)]
                    .into_iter()
                    .filter_map(|(n, v)| Some((n, v?)))
                    .collect();
                let g = planetore_core::ReadyGeometry(Geometry::Point(vec![[0.5, 0.5]]));
                let sf = SourceFeature {
                    text_tags: &[],
                    source: "osm",
                    source_layer: None,
                    kind: ElementKind::Node,
                    id: 1,
                    tags: &tags,
                    geometry: &g,
                };
                let ctx = Ctx::new(&sf);
                for (c, p) in calcs.iter().zip(&plain) {
                    let want = eval(&p.root, &ctx);
                    assert_eq!(p.eval(&ctx), want, "{p} {tags:?}");
                    assert_eq!(c.eval(&ctx), want, "memo {p} {tags:?}");
                    assert_eq!(test(&c.fast, &ctx), truthy(&want), "test {p} {tags:?}");
                }
            }
        }
    }

    /// Sizes depend on the geometry type of the rule, so they are not shared between rules
    #[test]
    fn varying_expressions_are_not_memoized() {
        for src in ["if(size_zoom(4) > 3, 1, 2) + 1", "round($area / 2 + 1) + 1"] {
            let mut c = [Calc::parse(src).unwrap(), Calc::parse(src).unwrap()];
            let before = c.clone();
            let mut memos = Memos::default();
            c.iter_mut().for_each(|c| memos.count(c));
            c.iter_mut().for_each(|c| memos.apply(c));
            assert_eq!(c, before);
        }
    }

    /// Tags sharing a mask bit, and names that differ only where the bit does not look
    #[test]
    fn tag_mask_never_hides_a_tag() {
        let names: Vec<String> = (0..500).map(|i| format!("k{i}:x")).collect();
        for w in names.chunks(3) {
            let tags: Vec<(&str, &str)> = w.iter().map(|k| (k.as_str(), k.as_str())).collect();
            for k in &names {
                let want = w.contains(k).then(|| Value::from(k.as_str()));
                assert_eq!(ev(&format!("tag('{k}')"), &tags), want, "{k}");
                assert_eq!(ev(k, &tags), want, "{k}");
            }
        }
        assert_eq!(ev("tag('')", &[("", "x")]), Some(Value::from("x")));
    }

    /// Expressions that only compare, test truthiness or read strings borrow tags and literals;
    /// mixing numbers, strings, empty values and null must give the same results as with owned
    /// values
    #[test]
    fn borrowed_comparisons_keep_their_meaning() {
        let t = |src: &str, tags: &[(&str, &str)]| ev(src, tags);
        let b = |v: bool| Some(Value::Bool(v));
        let tags = [
            ("n", "1.0"),
            ("e", ""),
            ("w", "no"),
            ("z", "0"),
            ("s", "a;b"),
            ("k", "name"),
            ("name", "X"),
        ];
        for (src, want) in [
            ("n == 1", b(true)),
            ("n == '1'", b(true)),
            ("n != 1", b(false)),
            ("n == 'a'", b(false)),
            ("e == ''", b(true)),
            ("e == null", b(false)),
            ("missing == null", b(true)),
            ("missing == ''", b(false)),
            ("1 == true", b(true)),
            ("'true' == true", b(true)),
            ("w and n", b(true)),
            ("e or z", b(true)),
            ("e or 0", b(false)),
            ("not e", b(true)),
            ("not ''", b(true)),
            ("not 'x'", b(false)),
            ("has(e)", b(false)),
            ("has(missing)", b(false)),
            ("has(0)", b(true)),
            ("bool(w)", b(false)),
            ("bool(z)", b(false)),
            ("bool(n)", b(true)),
            ("bool(0)", b(false)),
            ("bool(2)", b(true)),
            ("bool(missing)", b(false)),
            ("in(n, 2, '1.0')", b(true)),
            ("in(n, 1)", b(false)),
            ("in(missing, 1)", b(false)),
            ("in(n, 1.5, k, name, '1.0')", b(true)),
            ("n == ' 1 '", b(true)),
            ("n == '+1'", b(true)),
            ("'inf' == 'infinity'", b(false)),
            ("'.5' == '0.50'", b(true)),
            ("if(e, 'a', name) == 'X'", b(true)),
            ("if(e, 'a') == null", b(true)),
            ("coalesce(missing, e, name) == 'X'", b(true)),
            ("coalesce(missing, e) == null", b(true)),
            ("bool(if(w, 'no', 1))", b(false)),
            ("has(coalesce(e, 0))", b(true)),
            ("-n < if(w, z)", b(true)),
            ("(missing < 1) == null", b(true)),
            ("contains(s, ';')", b(true)),
            ("starts_with(1.5, 1)", b(true)),
            ("if(e, 1, 2)", Some(Value::Int(2))),
            ("if(w, 1, 2)", Some(Value::Int(1))),
            ("split(s, ';', 1)", Some(Value::from("b"))),
            ("tag(k)", Some(Value::from("X"))),
            ("lower(name)", Some(Value::from("x"))),
            ("len(n)", Some(Value::Int(3))),
            ("num(n) + 1", Some(Value::Int(2))),
        ] {
            assert_eq!(t(src, &tags), want, "{src}");
        }
    }

    #[test]
    fn errors_name_the_expression() {
        for (src, msg) in [
            ("coalesce(name, 1", "unexpected end of expression"),
            ("name +", "unexpected end of expression"),
            ("'abc", "unterminated string"),
            ("name # 1", "unexpected '#'"),
            ("name 1", "unexpected '1'"),
        ] {
            let e = Calc::parse(src).unwrap_err();
            let chain: Vec<String> = e.chain().map(|c| c.to_string()).collect();
            assert_eq!(chain, [format!("${{{src}}}"), msg.to_string()], "{src}");
        }
    }

    #[test]
    fn math_and_interpolation_functions() {
        let tags = [("name", "Main Street"), ("pop", "1000"), ("x", "3")];
        let d = |src: &str| match ev(src, &tags) {
            Some(Value::Double(v)) => v,
            Some(Value::Int(v)) => v as f64,
            o => panic!("{src}: {o:?}"),
        };
        assert!((d("sin(pi() / 2)") - 1.0).abs() < 1e-12);
        assert!((d("cos(0)") - 1.0).abs() < 1e-12);
        assert!((d("atan2(1, 1)") - std::f64::consts::FRAC_PI_4).abs() < 1e-12);
        assert!((d("ln(e())") - 1.0).abs() < 1e-12);
        assert_eq!(d("pow(2, 10)"), 1024.0);
        assert_eq!(d("log2(8)"), 3.0);
        assert_eq!(d("interpolate(x, 0, 0, 10, 100)"), 30.0);
        assert_eq!(d("interpolate(20, 0, 0, 10, 100)"), 100.0);
        assert_eq!(d("interpolate(-1, 0, 5, 10, 100)"), 5.0);
        let v = d("interpolate_exp(2, 1, 0, 0, 2, 3)");
        assert!((v - 1.0).abs() < 1e-12, "{v}");
        assert_eq!(d("step(x, 0, 2, 10, 5, 20)"), 10.0);
        assert_eq!(d("step(1, 0, 2, 10, 5, 20)"), 0.0);
        assert_eq!(d("step(9, 0, 2, 10, 5, 20)"), 20.0);
        assert_eq!(ev("typeof(name)", &tags), Some(Value::from("string")));
        assert_eq!(ev("typeof(1)", &tags), Some(Value::from("number")));
        assert_eq!(ev("typeof(missing)", &tags), Some(Value::from("null")));
        assert_eq!(ev("index_of(name, 'Street')", &tags), Some(Value::Int(5)));
        assert_eq!(ev("index_of(name, 'Road')", &tags), Some(Value::Int(-1)));
        assert_eq!(ev("slice(name, 0, 4)", &tags), Some(Value::from("Main")));
        assert_eq!(ev("slice(name, -6)", &tags), Some(Value::from("Street")));
        let h = ev("hash(name)", &tags);
        assert_eq!(h, ev("hash('Main Street')", &tags));
        assert!(matches!(h, Some(Value::Int(v)) if (0..1 << 53).contains(&v)));
    }

    #[test]
    fn utf16_len_counts_like_java() {
        let tags = [("name", "住𠮷道")];
        assert_eq!(ev("len(name)", &tags), Some(Value::Int(3)));
        assert_eq!(ev("utf16_len(name)", &tags), Some(Value::Int(4)));
        assert_eq!(ev("utf16_len(12)", &[]), Some(Value::Int(2)));
        assert_eq!(ev("utf16_len(missing)", &[]), None);
    }

    #[test]
    fn regex() {
        let tags = [("ref", "A1(M);M25"), ("ie", "N7a"), ("n", "12")];
        // First match
        assert_eq!(
            ev("regex(ref, '^[ABM][0-9ABM()]+')", &tags),
            Some(Value::from("A1(M)"))
        );
        assert_eq!(
            ev("regex(ie, '^[MNRL][0-9]+')", &tags),
            Some(Value::from("N7"))
        );
        // First group if there is one
        assert_eq!(ev("regex(ref, ';([A-Z])')", &tags), Some(Value::from("M")));
        // No match / missing value
        assert_eq!(ev("regex(ie, '^[ABM][0-9]+')", &tags), None);
        assert_eq!(ev("regex(missing, '.')", &tags), None);
        // Numbers are matched as strings too
        assert_eq!(ev("regex(n, '^1')", &tags), Some(Value::from("1")));
        assert_eq!(ev("has(regex(ref, 'M2'))", &tags), Some(Value::Bool(true)));
        // The pattern must be a valid quoted string
        let e = format!("{:#}", Calc::parse("regex(ref, ref)").unwrap_err());
        assert!(e.contains("quoted string"), "{e}");
        let e = format!("{:#}", Calc::parse("regex(ref, '(')").unwrap_err());
        assert!(e.contains("regex()"), "{e}");
    }

    #[test]
    fn strip_accents() {
        let tags = [("name", "Hakodaté"), ("ja", "札幌")];
        assert_eq!(
            ev("strip_accents(name)", &tags),
            Some(Value::from("Hakodate"))
        );
        assert_eq!(ev("strip_accents('Łódź')", &[]), Some(Value::from("Lodz")));
        assert_eq!(ev("strip_accents(ja)", &tags), Some(Value::from("札幌")));
        assert_eq!(ev("strip_accents(missing)", &[]), None);
    }

    #[test]
    fn wikidata_name() {
        // Translations are global to the process, so use an ID nobody else uses
        let mut t = planetore_core::wikidata::Translations::default();
        t.insert(987_654_321, vec![("en".into(), "Wiki".into())], 0);
        planetore_core::wikidata::set_global(t);
        let tags = [("name", "名前"), ("wikidata", "Q987654321")];
        assert_eq!(ev("wikidata_name('en')", &tags), Some(Value::from("Wiki")));
        assert_eq!(ev("wikidata_name('de')", &tags), None);
        assert_eq!(ev("wikidata_name('en')", &[("name", "x")]), None);
        assert_eq!(
            ev(
                "coalesce(tag('name:en'), wikidata_name('en'), name)",
                &[("name", "x"), ("wikidata", "Q1")]
            ),
            Some(Value::from("x"))
        );
        let c = Calc::parse("coalesce(name, wikidata_name('en'))").unwrap();
        assert_eq!(c.tag_names(), ["name", "wikidata"]);
        assert!(c.uses_wikidata());
        assert!(
            Calc::parse("concat(name, '/', upper(wikidata_name('en')))")
                .unwrap()
                .uses_wikidata()
        );
        assert!(
            !Calc::parse("coalesce(name, wikidata)")
                .unwrap()
                .uses_wikidata()
        );
    }

    #[test]
    fn functions() {
        assert_eq!(
            ev("round(meters(ele) * 3.2808399)", &[("ele", "1000 m")]),
            Some(Value::Int(3281))
        );
        assert_eq!(
            ev("meters(h)", &[("h", "6'0\"")]),
            Some(Value::Double(1.8288))
        );
        assert_eq!(
            ev("coalesce(name:ja, name)", &[("name", "N"), ("name:ja", "")]),
            Some(Value::from("N"))
        );
        assert_eq!(
            ev("if(x > 1, 'big', 'small')", &[("x", "3")]),
            Some(Value::from("big"))
        );
        assert_eq!(ev("if(x > 1, 'big')", &[("x", "0")]), None);
        assert_eq!(ev("int('2.6')", &[]), Some(Value::Int(3)));
        assert_eq!(
            ev("leading_int(level)", &[("level", "12;13")]),
            Some(Value::Int(12))
        );
        assert_eq!(ev("max(1, x, 3)", &[("x", "5")]), Some(Value::Int(5)));
        assert_eq!(ev("min(1, x)", &[]), Some(Value::Int(1)));
        assert_eq!(ev("clamp(x, 0, 10)", &[("x", "-3")]), Some(Value::Int(0)));
        assert_eq!(
            ev("in(highway, 'a', 'b')", &[("highway", "b")]),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ev("split(ref, ';', 1)", &[("ref", "E5;E5A")]),
            Some(Value::from("E5A"))
        );
        assert_eq!(
            ev("concat(a, '-', b)", &[("a", "x"), ("b", "y")]),
            Some(Value::from("x-y"))
        );
        assert_eq!(
            ev("replace(n, ' at ', '')", &[("n", "a at b")]),
            Some(Value::from("ab"))
        );
        assert_eq!(
            ev("starts_with(t, 'Disputed')", &[("t", "Disputed (x)")]),
            Some(Value::Bool(true))
        );
        assert_eq!(ev("len('札幌')", &[]), Some(Value::Int(2)));
        assert_eq!(ev("$id * 10", &[]), Some(Value::Int(420)));
        assert_eq!(ev("$kind", &[]), Some(Value::from("way")));
        assert_eq!(
            ev("$source_layer == 'ne_10m_lakes'", &[]),
            Some(Value::Bool(true))
        );
    }

    #[test]
    fn sizes() {
        // 1/1024 square near the equator (about 39 km square)
        let d = 1.0 / 1024.0;
        let sq = Geometry::Polygon(vec![vec![vec![
            [0.5, 0.5],
            [0.5 + d, 0.5],
            [0.5 + d, 0.5 + d],
            [0.5, 0.5 + d],
            [0.5, 0.5],
        ]]]);
        let a = eval_with("$area", &[], sq.clone())
            .and_then(|v| num(&v))
            .unwrap();
        let side = WORLD_CIRCUMFERENCE_METERS * d;
        assert!((a / (side * side) - 1.0).abs() < 1e-3, "{a}");
        // 256/1024 = 0.25 pixels at z0; 4 pixels at z4
        assert_eq!(
            eval_with("size_zoom(4)", &[], sq.clone()),
            Some(Value::Int(4))
        );
        assert_eq!(
            eval_with("$closed", &[], sq.clone()),
            Some(Value::Bool(true))
        );
        assert_eq!(ev("$closed", &[]), Some(Value::Bool(false)));
        assert_eq!(eval_with("$length", &[], sq), None);
        let line = Geometry::Line(vec![vec![[0.5, 0.5], [0.5 + d, 0.5]]]);
        let l = eval_with("$length", &[], line)
            .and_then(|v| num(&v))
            .unwrap();
        assert!((l / side - 1.0).abs() < 1e-3);
    }

    #[test]
    fn errors() {
        assert!(Calc::parse("1 +").is_err());
        assert!(Calc::parse("foo(1)").is_err());
        assert!(Calc::parse("round(1, 2)").is_err());
        assert!(Calc::parse("$nope").is_err());
        assert!(Calc::parse("'abc").is_err());
        assert!(Calc::parse("rel_min(admin, 'level')").is_err());
        assert!(Calc::parse("1 2").is_err());
        assert!(Calc::parse("join('t', code, 'x')").is_err());
        assert_eq!(
            ev("is_latin(name)", &[("name", "Sapporo")]),
            Some(Value::Bool(true))
        );
        assert_eq!(
            ev("is_latin(name)", &[("name", "札幌 Sapporo")]),
            Some(Value::Bool(false))
        );
        assert_eq!(
            ev("remove_latin(name)", &[("name", "札幌 Sapporo")]),
            Some(Value::from("札幌"))
        );
        assert_eq!(
            ev("transliterate(name)", &[("name", "Южно-Сахалинск")]),
            Some(Value::from("Yuzhno-Sakhalinsk"))
        );
        assert_eq!(ev("transliterate(name)", &[("name", "札幌")]), None);
        assert_eq!(ev("trim(' a ')", &[]), Some(Value::from("a")));
        assert_eq!(calc_source(" ${a + 1} "), Some("a + 1"));
    }

    #[test]
    fn intersects_with_a_distance() {
        let t = Arc::new(JoinTable::new("c", "src", "iso").with_geometry(true));
        let sq = |x0: f64, x1: f64| {
            Some(Geometry::Polygon(vec![vec![vec![
                [x0, 0.4],
                [x1, 0.4],
                [x1, 0.6],
                [x0, 0.6],
                [x0, 0.4],
            ]]]))
        };
        let row = |iso: &str| vec![("iso".to_string(), iso.to_string())];
        let joins = Joins::from([("c".to_string(), t.clone())]);
        // Rows of spatial tables are loaded once an expression is known to use them (builds the
        // index)
        Calc::parse_with("intersects('c', 'iso')", &joins).unwrap();
        t.set_rows_with_geometry(vec![
            (row("GB"), sq(0.4, 0.6)),
            (row("IE"), sq(0.7, 0.8)),
            (row("XX"), None),
        ])
        .unwrap();
        let km = 1000.0 / WORLD_CIRCUMFERENCE_METERS;
        let on = |line: Vec<[f64; 2]>, src: &str| {
            let g = ReadyGeometry(Geometry::Line(vec![line]));
            let sf = SourceFeature {
                text_tags: &[],
                source: "osm",
                source_layer: None,
                kind: ElementKind::Way,
                id: 1,
                tags: &[],
                geometry: &g,
            };
            Calc::parse_with(src, &joins).unwrap().eval(&Ctx::new(&sf))
        };
        let inside = vec![[0.5, 0.5], [0.55, 0.5]];
        assert_eq!(
            on(inside.clone(), "intersects('c', 'iso')"),
            Some(Value::from("GB"))
        );
        // Outside the polygon, 5 km from its boundary
        let near_gb = vec![[0.6 + 5.0 * km, 0.5], [0.6 + 6.0 * km, 0.5]];
        assert_eq!(on(near_gb.clone(), "intersects('c', 'iso')"), None);
        assert_eq!(on(near_gb.clone(), "intersects('c', 'iso', 4000)"), None);
        assert_eq!(
            on(near_gb, "intersects('c', 'iso', 10000)"),
            Some(Value::from("GB"))
        );
        // A line touching two polygons gets the first row in the table
        let both = vec![[0.5, 0.5], [0.75, 0.5]];
        assert_eq!(on(both, "intersects('c', 'iso')"), Some(Value::from("GB")));
        let ie = vec![[0.75, 0.5], [0.9, 0.5]];
        assert_eq!(
            on(ie, "intersects('c', 'iso', 10000)"),
            Some(Value::from("IE"))
        );
        // Vertices are tested, so a line crossing a polygon without a vertex inside misses
        let across = vec![[0.3, 0.5], [0.65, 0.5]];
        assert_eq!(on(across, "intersects('c', 'iso')"), None);
        // Non-spatial table, bad arguments
        let plain = Arc::new(JoinTable::new("p", "src", "id"));
        let pj = Joins::from([("p".to_string(), plain)]);
        assert!(Calc::parse_with("intersects('p', 'id')", &pj).is_err());
        let e = format!(
            "{:#}",
            Calc::parse_with("intersects('c')", &joins).unwrap_err()
        );
        assert!(e.contains("intersects() takes"), "{e}");
        assert!(Calc::parse_with("intersects('c', iso)", &joins).is_err());
    }

    #[test]
    fn joins_and_world_area() {
        let t = Arc::new(JoinTable::new("t", "src", "code"));
        t.set_rows(vec![vec![
            ("code".into(), "7".into()),
            ("rank".into(), "3".into()),
        ]])
        .unwrap();
        let joins = Joins::from([("t".to_string(), t.clone())]);
        let g = ReadyGeometry(Geometry::Point(vec![[0.5, 0.5]]));
        let sf = SourceFeature {
            text_tags: &[],
            source: "osm",
            source_layer: None,
            kind: ElementKind::Node,
            id: 7,
            tags: &[("code", "7")],
            geometry: &g,
        };
        let ev = |src: &str| Calc::parse_with(src, &joins).unwrap().eval(&Ctx::new(&sf));
        assert_eq!(ev("join('t', code, 'rank') + 1"), Some(Value::Int(4)));
        assert_eq!(ev("join('t', $id, 'rank')"), Some(Value::from("3")));
        assert_eq!(ev("join('t', 'nope', 'rank')"), None);
        assert_eq!(
            ev("coalesce(join('t', code, 'zz'), 0)"),
            Some(Value::Int(0))
        );
        assert!(Calc::parse_with("join('u', code, 'rank')", &joins).is_err());
        assert!(Calc::parse_with("join('t', code, rank)", &joins).is_err());

        // Spatial table
        let g = Arc::new(JoinTable::new("g", "src", "id").with_geometry(true));
        let joins = Joins::from([("g".to_string(), g.clone())]);
        let within = Calc::parse_with("within('g', 'name')", &joins).unwrap();
        let near = Calc::parse_with(
            "near('g', 1000, 'rank', 'name', lower(name), 'wd', wikidata)",
            &joins,
        )
        .unwrap();
        let near_any = Calc::parse_with("near('g', 1000, 'name')", &joins).unwrap();
        assert!(
            Calc::parse_with(
                "within('t', 'x')",
                &Joins::from([("t".to_string(), t.clone())])
            )
            .is_err()
        );
        assert!(Calc::parse_with("near('g', 1000, 'rank', 'name')", &joins).is_err());
        let row = |id: &str, name: &str, rank: &str| {
            vec![
                ("id".to_string(), id.to_string()),
                ("name".to_string(), name.to_string()),
                ("rank".to_string(), rank.to_string()),
                ("wd".to_string(), format!("Q{id}")),
            ]
        };
        let m = 1.0 / WORLD_CIRCUMFERENCE_METERS;
        g.set_rows_with_geometry(vec![
            (
                row("1", "Area", "0"),
                Some(Geometry::Polygon(vec![vec![vec![
                    [0.4, 0.4],
                    [0.6, 0.4],
                    [0.6, 0.6],
                    [0.4, 0.6],
                    [0.4, 0.4],
                ]]])),
            ),
            (
                row("2", "Other", "5"),
                Some(Geometry::Point(vec![[0.5 + 300.0 * m, 0.5]])),
            ),
            (
                row("3", "Town", "3"),
                Some(Geometry::Point(vec![[0.5 + 600.0 * m, 0.5]])),
            ),
            (
                row("4", "Far", "1"),
                Some(Geometry::Point(vec![[0.5 + 3000.0 * m, 0.5]])),
            ),
        ])
        .unwrap();
        let g0 = ReadyGeometry(Geometry::Point(vec![[0.5, 0.5]]));
        let at = |tags: &[(&str, &str)], c: &Calc| {
            let sf = SourceFeature {
                text_tags: &[],
                source: "osm",
                source_layer: None,
                kind: ElementKind::Node,
                id: 1,
                tags,
                geometry: &g0,
            };
            c.eval(&Ctx::new(&sf))
        };
        assert_eq!(at(&[], &within), Some(Value::from("Area")));
        assert_eq!(at(&[("name", "TOWN")], &near), Some(Value::from("3")));
        assert_eq!(at(&[("wikidata", "Q2")], &near), Some(Value::from("5")));
        assert_eq!(at(&[("name", "Far")], &near), None);
        assert_eq!(at(&[], &near), None);
        assert_eq!(at(&[], &near_any), Some(Value::from("Other")));

        // 1-degree square on the equator: area without latitude correction
        let d = 1.0 / 360.0;
        let sq = Geometry::Polygon(vec![vec![vec![
            [0.5, 0.5],
            [0.5 + d, 0.5],
            [0.5 + d, 0.5 + d],
            [0.5, 0.5 + d],
            [0.5, 0.5],
        ]]]);
        let Some(Value::Double(a)) = eval_with("$world_area", &[], sq) else {
            panic!()
        };
        let side = WORLD_CIRCUMFERENCE_METERS / 360.0;
        assert!((a / (side * side) - 1.0).abs() < 1e-9, "{a}");
        assert_eq!(calc_source("a"), None);
        assert_eq!(calc_source("a ${b}"), None);
        // An unclosed expression is a parse error, not a plain string
        let open = calc_source("${1 + ").unwrap();
        let e = Calc::parse(open).expect_err("unclosed");
        assert!(e.to_string().contains("missing the closing '}'"), "{e}");
        assert!(Calc::parse(calc_source("${name").unwrap()).is_err());
    }
}
