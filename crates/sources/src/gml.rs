//! GML reader, mainly for GSI's Fundamental Geospatial Data (FGD GML, JPGIS format).
//!
//! Each child of the root element (or of a container such as `gml:featureMember`) is read as one
//! feature:
//!
//! - Children containing GML geometry (`gml:Point` / `gml:LineString` / `gml:Curve` / `gml:Surface` /
//!   `gml:Polygon` and Multi* variants) become geometry, read from `gml:pos` / `gml:posList` /
//!   `gml:coordinates`
//! - Other children become attributes from their text (`<lfSpanFr><gml:timePosition>2017-03-03</...>`
//!   gives `lfSpanFr: 2017-03-03`). The feature's `gml:id` becomes `gml_id`
//! - The CRS comes from `srsName`. FGD's `fguuid:jgd2011.bl` / `fguuid:jgd2000.bl` are lat, lon
//!   order. URN / URL forms such as `urn:ogc:def:crs:EPSG::6668` follow the EPSG axis order
//!   (latitude first for geographic, X (north) first for Japan Plane Rectangular CS); the
//!   `EPSG:4326` form is lon first
//!
//! CityGML (e.g. PLATEAU 3D city models) is also read:
//!
//! - Children of `core:cityObjectMember` (`bldg:Building` etc.) become features
//!   (`app:appearanceMember` is skipped)
//! - Generic attributes such as `gen:stringAttribute name="..."` use `name` as the attribute name
//! - Nested attributes (e.g. inside `uro:buildingDetails`) become one attribute per innermost element
//!   with text, named after that element (repeated names are joined with `,`)
//! - Of the per-LOD geometries (`lod0FootPrint` / `lod0RoofEdge` / `lod1Solid` / `lod2MultiSurface`
//!   ...) only the lowest LOD is used (at LOD0, FootPrint before RoofEdge). For LOD1 and up, walls
//!   (surfaces with no area seen from above) are dropped; solids (`lod1Solid` etc.) further keep only
//!   the less common facing direction seen from above (the bottom) as the footprint
//! - Without `srsName`, the root `gml:Envelope`'s `srsName` / `srsDimension` is used
//! - Values with `codeSpace` (`<bldg:usage codeSpace="../../codelists/Building_usage.xml">401</...>`)
//!   are looked up as labels in the code list (`gml:Dictionary`) relative to the file, as are
//!   `uro:KeyValuePair` keys. `codelists: code` keeps codes; `both` also keeps the code as
//!   `<name>_code`
//!
//! Geometry referenced from other elements via xlink (e.g. JPGIS GML of national land data) is not
//! read.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;

use crate::external::{CodeLists, Crs, ExternalFeature, GeomBuilder, Geoms, Options};

const GML_NS: [&str; 2] = [
    "http://www.opengis.net/gml/3.2",
    "http://www.opengis.net/gml",
];

/// Feature containers (their children are features).
const MEMBERS: [&str; 4] = ["featureMember", "featureMembers", "member", "members"];

/// Outermost geometry elements.
const GEOMETRIES: [&str; 18] = [
    "Point",
    "MultiPoint",
    "LineString",
    "Curve",
    "OrientableCurve",
    "CompositeCurve",
    "MultiCurve",
    "MultiLineString",
    "Polygon",
    "Surface",
    "OrientableSurface",
    "CompositeSurface",
    "MultiSurface",
    "MultiPolygon",
    "MultiGeometry",
    "Solid",
    "CompositeSolid",
    "MultiSolid",
];

/// Elements holding coordinates (not turned into attributes even inside unread geometries).
const COORDS: [&str; 6] = [
    "pos",
    "posList",
    "coordinates",
    "coord",
    "lowerCorner",
    "upperCorner",
];

/// Line elements (outside polygons, the outermost one becomes one line).
const LINES: [&str; 5] = [
    "LineString",
    "Curve",
    "OrientableCurve",
    "CompositeCurve",
    "Ring",
];

/// CRS and axis order (true if latitude / north first) from `srsName`.
fn srs(name: &str) -> Result<(Crs, bool)> {
    let lower = name.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("fguuid:") {
        // FGD: jgd2011.bl / jgd2000.bl (lat, lon)
        if rest.ends_with(".bl") {
            return Ok((Crs::Wgs84, true));
        }
        bail!("unsupported srsName '{name}'");
    }
    if lower.ends_with("crs84") {
        return Ok((Crs::Wgs84, false));
    }
    let crs = Crs::parse(name).with_context(|| format!("srsName '{name}'"))?;
    // URN / URL forms use the EPSG axis order: latitude first for geographic, X (north) first for
    // Japan Plane Rectangular CS.
    let epsg_order = lower.starts_with("urn:") || lower.starts_with("http");
    let swap = epsg_order
        && matches!(
            crs,
            Crs::Wgs84
                | Crs::Tm(crate::tm::Tm::JapanPlane(_))
                | Crs::Tokyo(None | Some(crate::tm::Tm::JapanPlane(_)))
        );
    Ok((crs, swap))
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn is_gml(ns: &ResolveResult<'_>) -> bool {
    matches!(ns, ResolveResult::Bound(n) if GML_NS.contains(&n.as_ref()))
}

/// Element kind (pushed for each open element).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Root,
    /// Feature container (`gml:featureMember` etc.).
    Container,
    /// Skipped element (`gml:boundedBy` etc.).
    Skip,
    Feature,
    /// Child of a feature (attribute or geometry).
    Child,
    /// Below a child.
    Inner,
}

/// An open element.
struct Elem {
    gml: bool,
    local: String,
    /// `name` attribute (name of a CityGML generic attribute).
    name_attr: Option<String>,
    /// Whether it had child elements.
    has_children: bool,
    /// Whether it is a numeric element with a unit (`uom`).
    uom: bool,
    /// `key` read so far (name from a CityGML `uro:KeyValuePair`).
    pending_key: Option<String>,
    /// `codeSpace` attribute (value is looked up in a code list).
    code_space: Option<String>,
}

/// Geometry being read.
struct CurGeom {
    /// Depth of the outermost element.
    depth: usize,
    /// Name of the element holding the geometry (`lod0RoofEdge` etc.).
    holder: String,
    solid: bool,
    builder: GeomBuilder,
}

/// Feature being read.
struct Feature {
    props: Vec<(String, String)>,
    /// Finished geometries: holder element name, shape, and whether it is a solid.
    geoms: Vec<(String, Geoms, bool)>,
    cur: Option<CurGeom>,
    /// Child being read: name and text (including text inside GML elements).
    child: Option<(String, String)>,
    /// Attributes output as strings even if they look numeric (CityGML `gen:stringAttribute`).
    text_keys: Vec<String>,
}

/// Adds an attribute; values of a repeated name are joined with `,`.
fn push_prop(props: &mut Vec<(String, String)>, k: String, v: String) {
    match props.iter_mut().find(|(n, _)| *n == k) {
        Some((_, old)) => {
            old.push(',');
            old.push_str(&v);
        }
        None => props.push((k, v)),
    }
}

/// CityGML LOD rank (lower is used first). None for names not starting with `lod`.
fn lod_rank(holder: &str) -> Option<(u8, u8)> {
    let d = holder.strip_prefix("lod")?.chars().next()?.to_digit(10)? as u8;
    let sub = if holder.contains("FootPrint") {
        0
    } else if holder.contains("RoofEdge") {
        1
    } else {
        2
    };
    Some((d, sub))
}

fn ring_area(r: &[[f64; 2]]) -> f64 {
    r.windows(2)
        .map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1])
        .sum::<f64>()
        / 2.0
}

/// Projects 3D surfaces to their top view: drops surfaces with no area (walls). For solids with mixed
/// orientation, keeps the minority (outward faces of a solid point opposite ways for roof and bottom
/// seen from above; both cover the footprint, so the fewer bottom faces are used).
fn footprint(g: &mut Geoms, solid: bool) {
    let areas: Vec<f64> = g
        .polygons
        .iter()
        .map(|p| p.first().map_or(0.0, |r| ring_area(r)))
        .collect();
    let max = areas.iter().fold(0.0f64, |m, a| m.max(a.abs()));
    let eps = max * 1e-6;
    let pos = areas.iter().filter(|a| **a > eps).count();
    let neg = areas.iter().filter(|a| **a < -eps).count();
    let keep_pos = neg == 0 || (pos > 0 && pos <= neg);
    let mut i = 0;
    g.polygons.retain(|_| {
        let a = areas[i];
        i += 1;
        match solid {
            true if keep_pos => a > eps,
            true => a < -eps,
            false => a.abs() > eps,
        }
    });
}

/// Reduces a feature's geometries to one (for CityGML, only the lowest LOD).
fn pick_geoms(geoms: Vec<(String, Geoms, bool)>) -> Geoms {
    let best = geoms.iter().filter_map(|(h, _, _)| lod_rank(h)).min();
    let mut out = Geoms::default();
    for (holder, mut g, solid) in geoms {
        let rank = lod_rank(&holder);
        if rank.is_some() && rank != best {
            continue;
        }
        if solid || rank.is_some_and(|r| r.0 >= 1) {
            footprint(&mut g, solid);
        }
        out.points.extend(g.points);
        out.lines.extend(g.lines);
        out.polygons.extend(g.polygons);
    }
    out
}

struct Parser<'a> {
    options: &'a Options,
    stack: Vec<Kind>,
    elems: Vec<Elem>,
    /// CRS and dimension of the root `gml:Envelope` (used when a geometry has no `srsName`).
    default_srs: Option<(Crs, bool)>,
    default_dim: usize,
    feature: Option<Feature>,
    row: i64,
    /// Text of the current element.
    leaf: String,
    /// CRS and axis order of the current geometry (updated on every `srsName`).
    srs: Option<(Crs, bool)>,
    dim: usize,
    /// Number of open line elements (outside polygons).
    lines: usize,
    /// Whether inside a polygon.
    polygon: bool,
    /// Directory of the file being read (base for relative code list paths).
    base: PathBuf,
    /// Loaded code lists per `codeSpace` (None if unreadable).
    codelists: HashMap<String, Option<HashMap<String, String>>>,
    /// Count of unreadable coordinates and the first example.
    bad: crate::external::Unreadable,
}

impl Parser<'_> {
    fn start(&mut self, gml: bool, name: &str, attrs: &[(String, String)]) -> Result<()> {
        let local = local_name(name);
        let kind = match self.stack.last() {
            None => Kind::Root,
            Some(Kind::Root | Kind::Container) => {
                if (gml && MEMBERS.contains(&local)) || local == "cityObjectMember" {
                    Kind::Container
                } else if gml || local == "appearanceMember" {
                    Kind::Skip
                } else {
                    self.row += 1;
                    let mut props = Vec::new();
                    if let Some((_, id)) = attrs.iter().find(|(k, _)| local_name(k) == "id") {
                        props.push(("gml_id".to_string(), id.clone()));
                    }
                    self.feature = Some(Feature {
                        props,
                        geoms: Vec::new(),
                        cur: None,
                        child: None,
                        text_keys: Vec::new(),
                    });
                    Kind::Feature
                }
            }
            Some(Kind::Skip) => Kind::Skip,
            Some(Kind::Feature) => {
                if gml && local == "boundedBy" {
                    Kind::Skip
                } else {
                    let f = self.feature.as_mut().unwrap();
                    f.child = Some((local.to_string(), String::new()));
                    Kind::Child
                }
            }
            Some(Kind::Child | Kind::Inner) => Kind::Inner,
        };
        if let Some(parent) = self.elems.last_mut() {
            parent.has_children = true;
        }
        self.elems.push(Elem {
            gml,
            local: local.to_string(),
            name_attr: attrs
                .iter()
                .find(|(k, _)| k == "name")
                .map(|(_, v)| v.clone()),
            has_children: false,
            uom: attrs.iter().any(|(k, _)| k == "uom"),
            pending_key: None,
            code_space: attrs
                .iter()
                .find(|(k, _)| k == "codeSpace")
                .map(|(_, v)| v.clone()),
        });
        self.stack.push(kind);
        self.leaf.clear();
        if kind == Kind::Skip && gml && local == "Envelope" && self.feature.is_none() {
            // Default to the root envelope's CRS (CityGML may omit srsName on geometries).
            for (k, v) in attrs {
                match local_name(k) {
                    "srsName" => self.default_srs = srs(v).ok(),
                    "srsDimension" => {
                        if let Ok(d) = v.trim().parse::<usize>()
                            && (2..=4).contains(&d)
                        {
                            self.default_dim = d;
                        }
                    }
                    _ => {}
                }
            }
        }
        if gml && matches!(kind, Kind::Child | Kind::Inner) {
            let row = self.row;
            self.geometry_start(local, attrs)
                .with_context(|| format!("feature #{row}"))?;
        }
        Ok(())
    }

    /// Looks up a code in the `codeSpace` code list. None if not found.
    fn code_label(&mut self, space: &str, code: &str) -> Option<String> {
        if self.options.codelists == CodeLists::Code {
            return None;
        }
        if !self.codelists.contains_key(space) {
            let list = if space.contains("://") {
                None
            } else {
                let path = codelist_path(&self.base, space);
                match read_codelist(&path) {
                    Ok(list) => Some(list),
                    Err(e) => {
                        // Warn once per code list across files.
                        static WARNED: std::sync::Mutex<Vec<PathBuf>> =
                            std::sync::Mutex::new(Vec::new());
                        let mut warned = WARNED.lock().unwrap();
                        if !warned.contains(&path) {
                            if path.exists() {
                                log::warn!("codelist {}: {e:#}", path.display());
                            } else {
                                log::warn!("codelist {} not found; keeping codes", path.display());
                            }
                            warned.push(path);
                        }
                        None
                    }
                }
            };
            self.codelists.insert(space.to_string(), list);
        }
        self.codelists[space].as_ref()?.get(code).cloned()
    }

    fn geometry_start(&mut self, local: &str, attrs: &[(String, String)]) -> Result<()> {
        let depth = self.stack.len();
        let f = self.feature.as_mut().unwrap();
        let starting = f.cur.is_none() && GEOMETRIES.contains(&local);
        if starting {
            self.srs = self.default_srs;
            self.dim = self.default_dim;
            self.lines = 0;
            self.polygon = false;
        } else if f.cur.is_none() {
            return Ok(());
        }
        for (k, v) in attrs {
            match local_name(k) {
                "srsName" => {
                    self.srs = match srs(v) {
                        Ok(s) => Some(s),
                        // With an overriding CRS, an unreadable srsName only falls back to the
                        // default axis order.
                        Err(_) if self.options.crs.is_some() => {
                            Some((self.options.crs.unwrap(), false))
                        }
                        Err(e) => return Err(e),
                    }
                }
                "srsDimension" => {
                    self.dim = v
                        .trim()
                        .parse()
                        .with_context(|| format!("srsDimension '{v}'"))?;
                    if !(2..=4).contains(&self.dim) {
                        bail!("srsDimension {} is not supported", self.dim);
                    }
                }
                _ => {}
            }
        }
        if starting {
            let crs = self
                .options
                .crs
                .or(self.srs.map(|s| s.0))
                .unwrap_or(Crs::Wgs84);
            // The holder element (`lod0RoofEdge` etc.) is one level up.
            let holder = self
                .elems
                .iter()
                .rev()
                .nth(1)
                .map_or(String::new(), |e| e.local.clone());
            f.cur = Some(CurGeom {
                depth,
                holder,
                solid: local.ends_with("Solid"),
                builder: GeomBuilder::new(crs),
            });
        }
        let b = &mut f.cur.as_mut().unwrap().builder;
        match local {
            "Polygon" | "PolygonPatch" | "Triangle" | "Rectangle" => {
                self.polygon = true;
                b.begin_polygon();
            }
            l if !self.polygon && LINES.contains(&l) => self.lines += 1,
            _ => {}
        }
        Ok(())
    }

    fn text(&mut self, s: &str) {
        if matches!(self.stack.last(), Some(Kind::Child | Kind::Inner)) {
            self.leaf.push_str(s);
        }
    }

    fn end(
        &mut self,
        gml: bool,
        name: &str,
        f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
    ) -> Result<()> {
        let local = local_name(name);
        let Some(kind) = self.stack.pop() else {
            bail!("unbalanced XML");
        };
        let elem = self.elems.pop().unwrap();
        let leaf = std::mem::take(&mut self.leaf);
        match kind {
            Kind::Feature => {
                let feat = self.feature.take().unwrap();
                let text = if feat.text_keys.is_empty() {
                    Vec::new()
                } else {
                    feat.props
                        .iter()
                        .map(|(k, _)| feat.text_keys.contains(k))
                        .collect()
                };
                f(ExternalFeature {
                    id: self.row,
                    props: feat.props,
                    text,
                    geoms: pick_geoms(feat.geoms),
                })
                .with_context(|| format!("feature #{}", self.row))?;
            }
            Kind::Child | Kind::Inner => {
                let in_geometry = self.feature.as_ref().is_some_and(|f| f.cur.is_some());
                if in_geometry {
                    if gml {
                        self.geometry_end(local, &leaf)?;
                    }
                    let feat = self.feature.as_mut().unwrap();
                    if feat
                        .cur
                        .as_ref()
                        .is_some_and(|c| c.depth == self.stack.len() + 1)
                    {
                        let c = feat.cur.take().unwrap();
                        feat.geoms.push((c.holder, c.builder.finish(), c.solid));
                    }
                } else if gml && COORDS.contains(&elem.local.as_str()) {
                    // Coordinates of unread geometries (DEM TINs etc.) are not attributes (they can
                    // be 1 GB strings).
                } else if !elem.has_children {
                    let t = leaf.trim();
                    // Values with a unit (8.0 in `measuredHeight uom="m"`) are rewritten as numbers
                    // (8.0 -> 8).
                    let normalized;
                    let t = match t.parse::<f64>() {
                        Ok(v) if elem.uom && v.is_finite() => {
                            normalized = v.to_string();
                            normalized.as_str()
                        }
                        _ => t,
                    };
                    // Codes become code list labels (`both` keeps the code too).
                    let (label, code) = match elem.code_space.as_deref() {
                        Some(space) if !t.is_empty() => match self.code_label(space, t) {
                            Some(l) => (Some(l), Some(t.to_string())),
                            None => (None, None),
                        },
                        _ => (None, None),
                    };
                    let code = code.filter(|_| self.options.codelists == CodeLists::Both);
                    let t = label.as_deref().unwrap_or(t);
                    let child_name = self
                        .feature
                        .as_ref()
                        .and_then(|f| f.child.as_ref())
                        .map(|c| c.0.clone())
                        .unwrap_or_default();
                    if !t.is_empty() && !gml && kind == Kind::Inner && elem.local == "key" {
                        // A `uro:KeyValuePair` key names the following value.
                        if let Some(p) = self.elems.last_mut() {
                            p.pending_key = Some(t.to_string());
                        }
                    } else if !t.is_empty() {
                        let parent = self.elems.last_mut();
                        let pending = parent.as_ref().and_then(|p| p.pending_key.clone());
                        let parent = parent.map(|p| &*p);
                        let feat = self.feature.as_mut().unwrap();
                        if kind == Kind::Child || gml {
                            // Text of the child (text inside nested GML elements also counts toward
                            // the child's value).
                            let c = &mut feat.child.as_mut().unwrap().1;
                            if !c.is_empty() {
                                c.push(' ');
                            }
                            c.push_str(t);
                            if let Some(code) = code {
                                push_prop(&mut feat.props, format!("{child_name}_code"), code);
                            }
                        } else {
                            // Nested attributes are named after the element (for CityGML generic
                            // attributes, the enclosing element's name; for KeyValuePair,
                            // `child.key`). `gen:stringAttribute` values stay strings even if they
                            // look numeric (`gen:intAttribute` etc. are numbers).
                            let string_attr =
                                parent.is_some_and(|p| !p.gml && p.local == "stringAttribute");
                            let k = match pending {
                                Some(key) => format!("{child_name}.{key}"),
                                None => parent
                                    .filter(|p| !p.gml)
                                    .and_then(|p| p.name_attr.clone())
                                    .unwrap_or(elem.local),
                            };
                            if string_attr && !feat.text_keys.contains(&k) {
                                feat.text_keys.push(k.clone());
                            }
                            if let Some(code) = code {
                                push_prop(&mut feat.props, format!("{k}_code"), code);
                            }
                            push_prop(&mut feat.props, k, t.to_string());
                        }
                    }
                }
                if kind == Kind::Child {
                    let feat = self.feature.as_mut().unwrap();
                    let (name, value) = feat.child.take().unwrap();
                    if !value.is_empty() {
                        push_prop(&mut feat.props, name, value);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn geometry_end(&mut self, local: &str, leaf: &str) -> Result<()> {
        let swap = self.srs.is_some_and(|s| s.1);
        let dim = self.dim;
        let b = &mut self.feature.as_mut().unwrap().cur.as_mut().unwrap().builder;
        let row = self.row;
        // Unreadable coordinates are counted and skipped rather than failing the whole file.
        let bad = &mut self.bad;
        let mut put = |bad: &mut crate::external::Unreadable, a: &str, c: &str| match (
            a.parse::<f64>(),
            c.parse::<f64>(),
        ) {
            (Ok(a), Ok(c)) => {
                if swap {
                    b.coord(c, a)
                } else {
                    b.coord(a, c)
                }
            }
            _ => bad.note(|| format!("'{a} {c}' in gml:{local} of feature #{row}")),
        };
        match local {
            "pos" | "posList" => {
                let n: Vec<&str> = leaf.split_ascii_whitespace().collect();
                for p in n.chunks(dim) {
                    if p.len() < 2 {
                        bad.note(|| {
                            format!(
                                "{} numbers in gml:{local} of feature #{row}, \
                                 not a multiple of srsDimension {dim}",
                                n.len()
                            )
                        });
                    } else {
                        put(bad, p[0], p[1]);
                    }
                }
            }
            "coordinates" => {
                for tuple in leaf.split_ascii_whitespace() {
                    let mut it = tuple.split(',');
                    if let (Some(a), Some(c)) = (it.next(), it.next()) {
                        put(bad, a, c);
                    }
                }
            }
            "Point" => b.end_points(),
            "exterior" | "interior" | "outerBoundaryIs" | "innerBoundaryIs" => b.end_line(),
            "Polygon" | "PolygonPatch" | "Triangle" | "Rectangle" => {
                b.end_polygon();
                self.polygon = false;
            }
            l if !self.polygon && LINES.contains(&l) => {
                self.lines = self.lines.saturating_sub(1);
                if self.lines == 0 {
                    b.end_line();
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Predefined XML entities.
fn entity(name: &str) -> Option<Cow<'static, str>> {
    Some(Cow::Borrowed(match name {
        "lt" => "<",
        "gt" => ">",
        "amp" => "&",
        "apos" => "'",
        "quot" => "\"",
        _ => return None,
    }))
}

/// Path of a `codeSpace` code list. If missing at the relative path, look for the same name in
/// `codelists/` of parent directories (some PLATEAU data writes `../codelists/` for
/// `../../codelists/`).
fn codelist_path(base: &Path, space: &str) -> PathBuf {
    let path = base.join(space);
    if path.exists() {
        return path;
    }
    if let Some(name) = Path::new(space).file_name() {
        for dir in base.ancestors() {
            let p = dir.join("codelists").join(name);
            if p.exists() {
                return p;
            }
        }
    }
    path
}

/// Reads a code list (`gml:Dictionary`: `gml:Definition`'s `gml:name` -> `gml:description`).
fn read_codelist(path: &Path) -> Result<HashMap<String, String>> {
    let mut reader = quick_xml::Reader::from_file(path)?;
    let mut buf = Vec::new();
    let mut out = HashMap::new();
    let mut depth = None;
    let (mut name, mut description) = (String::new(), String::new());
    let mut field = None;
    let mut stack = 0usize;
    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) => {
                stack += 1;
                let n = e.local_name();
                match n.as_ref() {
                    "Definition" => {
                        depth = Some(stack);
                        name.clear();
                        description.clear();
                    }
                    "name" if depth == Some(stack - 1) => field = Some(true),
                    "description" if depth == Some(stack - 1) => field = Some(false),
                    _ => {}
                }
            }
            Event::Text(t) => match field {
                Some(true) => name.push_str(&t.xml10_content()),
                Some(false) => description.push_str(&t.xml10_content()),
                None => {}
            },
            Event::GeneralRef(r) => {
                let s = match r.resolve_char_ref().ok().flatten() {
                    Some(c) => c.to_string(),
                    None => entity(&r.xml10_content()).unwrap_or_default().into_owned(),
                };
                match field {
                    Some(true) => name.push_str(&s),
                    Some(false) => description.push_str(&s),
                    None => {}
                }
            }
            Event::End(_) => {
                if depth == Some(stack) {
                    let (n, d) = (name.trim(), description.trim());
                    if !n.is_empty() && !d.is_empty() {
                        out.entry(n.to_string()).or_insert_with(|| d.to_string());
                    }
                    depth = None;
                }
                field = None;
                stack -= 1;
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    // Encoding comes from the declaration (`<?xml ... encoding="Shift_JIS"?>`) or BOM; `encoding`
    // overrides it.
    let mut decoding = quick_xml::encoding::DecodingReader::new(std::io::BufReader::new(file));
    if let Some(e) = options.encoding {
        decoding.set_encoding(e);
    }
    let mut reader = quick_xml::NsReader::from_reader(decoding);
    let mut p = Parser {
        options,
        stack: Vec::new(),
        elems: Vec::new(),
        default_srs: None,
        default_dim: 2,
        feature: None,
        row: 0,
        leaf: String::new(),
        srs: None,
        dim: 2,
        lines: 0,
        polygon: false,
        base: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        codelists: HashMap::new(),
        bad: crate::external::Unreadable::default(),
    };
    let mut buf = Vec::new();
    loop {
        let at = reader.buffer_position();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .with_context(|| format!("XML error at byte {at}"))?;
        let gml = is_gml(&ns);
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .filter_map(|a| a.ok())
                    .map(|a| (a.key.as_ref().to_string(), a.value.into_owned()))
                    .collect();
                let name = e.name().as_ref().to_string();
                p.start(gml, &name, &attrs)?;
                if matches!(event, Event::Empty(_)) {
                    p.end(gml, &name, f)?;
                }
            }
            Event::End(e) => {
                let name = e.name().as_ref().to_string();
                p.end(gml, &name, f)?;
            }
            Event::Text(t) => p.text(&t.xml10_content()),
            Event::CData(t) => p.text(&t.xml10_content()),
            Event::GeneralRef(r) => {
                if let Some(c) = r.resolve_char_ref().ok().flatten() {
                    p.text(c.encode_utf8(&mut [0; 4]));
                } else if let Some(s) = entity(&r.xml10_content()) {
                    p.text(&s);
                }
            }
            Event::Decl(d) if options.encoding.is_none() => {
                if let Some(e) = d.encoder() {
                    reader.get_mut().set_encoding(e);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if let Some(m) = crate::external::truncated_xml_message(
        path,
        &p.elems.iter().map(|e| e.local.as_str()).collect::<Vec<_>>(),
    ) {
        log::warn!("{m}");
    }
    p.bad.warn(path, "coordinates");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_str(xml: &[u8], options: &Options) -> Vec<ExternalFeature> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.xml");
        std::fs::write(&p, xml).unwrap();
        let mut out = Vec::new();
        read(&p, options, &mut |mut f| {
            f.sort_props();
            out.push(f);
            Ok(())
        })
        .unwrap();
        out
    }

    fn prop<'a>(f: &'a ExternalFeature, k: &str) -> Option<&'a str> {
        f.props
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }

    fn ll(lon: f64, lat: f64) -> [f64; 2] {
        Crs::Wgs84.to_world(lon, lat)
    }

    const FGD_HEAD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<Dataset xmlns:gml="http://www.opengis.net/gml/3.2" xmlns="http://fgd.gsi.go.jp/spec/2008/FGD_GMLSchema" gml:id="Dataset1">
<gml:description>テスト</gml:description>
<gml:name>基盤地図情報</gml:name>
"#;

    #[test]
    fn fgd_features() {
        let xml = format!(
            r#"{FGD_HEAD}<BldA gml:id="K17_1">
<fid>f-1</fid>
<lfSpanFr gml:id="K17_1-1"><gml:timePosition>2017-03-03</gml:timePosition></lfSpanFr>
<orgGILvl>2500</orgGILvl>
<area><gml:Surface gml:id="K17_1-g" srsName="fguuid:jgd2011.bl"><gml:patches><gml:PolygonPatch>
<gml:exterior><gml:Ring><gml:curveMember><gml:Curve gml:id="c1"><gml:segments><gml:LineStringSegment><gml:posList>
35.0 139.0
35.0 139.1
35.1 139.1
35.1 139.0
35.0 139.0
</gml:posList></gml:LineStringSegment></gml:segments></gml:Curve></gml:curveMember></gml:Ring></gml:exterior>
<gml:interior><gml:Ring><gml:curveMember><gml:Curve gml:id="c2"><gml:segments><gml:LineStringSegment>
<gml:posList>35.02 139.02 35.02 139.03 35.03 139.03</gml:posList></gml:LineStringSegment>
<gml:LineStringSegment><gml:posList>35.03 139.03 35.03 139.02 35.02 139.02</gml:posList></gml:LineStringSegment>
</gml:segments></gml:Curve></gml:curveMember></gml:Ring></gml:interior>
</gml:PolygonPatch></gml:patches></gml:Surface></area>
<type>普通建物</type>
<name>A&amp;B &#x5927;</name>
<empty/>
</BldA>
<RdEdg gml:id="K6_1"><loc><gml:Curve gml:id="K6_1-g" srsName="fguuid:jgd2011.bl"><gml:segments><gml:LineStringSegment><gml:posList>
43.0 141.0 43.1 141.2</gml:posList></gml:LineStringSegment></gml:segments></gml:Curve></loc><type>真幅道路</type></RdEdg>
<ElevPt gml:id="K2_1"><pos><gml:Point gml:id="K2_1-g" srsName="fguuid:jgd2011.bl"><gml:pos>34.5 133.25</gml:pos></gml:Point></pos><alti>123</alti></ElevPt>
</Dataset>
"#
        );
        let got = read_str(xml.as_bytes(), &Options::default());
        assert_eq!(got.len(), 3);
        let b = &got[0];
        assert_eq!(b.id, 1);
        assert_eq!(prop(b, "gml_id"), Some("K17_1"));
        assert_eq!(prop(b, "fid"), Some("f-1"));
        assert_eq!(prop(b, "lfSpanFr"), Some("2017-03-03"));
        assert_eq!(prop(b, "orgGILvl"), Some("2500"));
        assert_eq!(prop(b, "type"), Some("普通建物"));
        assert_eq!(prop(b, "name"), Some("A&B 大"));
        assert_eq!(prop(b, "area"), None);
        assert_eq!(prop(b, "empty"), None);
        let poly = &b.geoms.polygons;
        assert_eq!(poly.len(), 1);
        assert_eq!(poly[0].len(), 2, "exterior and interior");
        assert_eq!(poly[0][0][0], ll(139.0, 35.0));
        assert_eq!(poly[0][0][1], ll(139.1, 35.0));
        // Hole made of joined segments (duplicate joints collapsed).
        assert_eq!(poly[0][1].len(), 5);
        let r = &got[1];
        assert_eq!(r.geoms.lines, vec![vec![ll(141.0, 43.0), ll(141.2, 43.1)]]);
        assert_eq!(prop(r, "type"), Some("真幅道路"));
        let e = &got[2];
        assert_eq!(e.geoms.points, vec![ll(133.25, 34.5)]);
        assert_eq!(prop(e, "alti"), Some("123"));
        assert_eq!(e.id, 3);
    }

    #[test]
    fn gml3_members_and_axis_order() {
        let xml = r#"<?xml version="1.0" encoding="Shift_JIS"?>
<wfs:FeatureCollection xmlns:wfs="http://www.opengis.net/wfs" xmlns:gml="http://www.opengis.net/gml" xmlns:a="urn:x">
<gml:boundedBy><gml:Envelope><gml:lowerCorner>0 0</gml:lowerCorner></gml:Envelope></gml:boundedBy>
<gml:featureMember><a:pt gml:id="p1"><a:name>東京</a:name>
<a:geom><gml:Point srsName="EPSG:4326"><gml:pos>139.5 35.5</gml:pos></gml:Point></a:geom></a:pt></gml:featureMember>
<gml:featureMember><a:pt><a:geom><gml:Point srsName="urn:ogc:def:crs:EPSG::6668"><gml:pos>35.5 139.5</gml:pos></gml:Point></a:geom></a:pt></gml:featureMember>
<gml:featureMember><a:pt><a:geom><gml:Point srsName="http://www.opengis.net/def/crs/EPSG/0/6677" srsDimension="3"><gml:pos>-36000 -10000 5</gml:pos></gml:Point></a:geom></a:pt></gml:featureMember>
<gml:featureMember><a:ln><a:geom><gml:MultiLineString srsName="EPSG:4326"><gml:lineStringMember><gml:LineString><gml:coordinates>139,35 140,36</gml:coordinates></gml:LineString></gml:lineStringMember>
<gml:lineStringMember><gml:LineString><gml:posList>141 37 142 38</gml:posList></gml:LineString></gml:lineStringMember></gml:MultiLineString></a:geom></a:ln></gml:featureMember>
<gml:featureMember><a:pg><a:geom><gml:Polygon srsName="EPSG:4326"><gml:exterior><gml:LinearRing><gml:posList>0 0 1 0 1 1 0 0</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></a:geom></a:pg></gml:featureMember>
</wfs:FeatureCollection>
"#;
        let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(xml);
        let got = read_str(&bytes, &Options::default());
        assert_eq!(got.len(), 5);
        assert_eq!(prop(&got[0], "name"), Some("東京"));
        assert_eq!(prop(&got[0], "gml_id"), Some("p1"));
        assert_eq!(got[0].geoms.points, vec![ll(139.5, 35.5)]);
        assert_eq!(got[1].geoms.points, vec![ll(139.5, 35.5)]);
        // Japan Plane Rectangular CS IX is X (north) first.
        let tm = Crs::Tm(crate::tm::Tm::JapanPlane(9));
        assert_eq!(got[2].geoms.points, vec![tm.to_world(-10000.0, -36000.0)]);
        assert_eq!(got[3].geoms.lines.len(), 2);
        assert_eq!(
            got[3].geoms.lines[0],
            vec![ll(139.0, 35.0), ll(140.0, 36.0)]
        );
        assert_eq!(got[4].geoms.polygons.len(), 1);
        assert_eq!(got[4].geoms.polygons[0][0].len(), 4);
    }

    #[test]
    fn citygml_buildings() {
        // Solid with a floor (facing down), roof (facing up) and two walls. Coordinates are lat lon
        // height.
        let solid = |z0: f64, z1: f64| {
            format!(
                r#"<bldg:lod1Solid><gml:Solid><gml:exterior><gml:CompositeSurface>
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>35 139 {z0} 35.001 139 {z0} 35.001 139.001 {z0} 35 139.001 {z0} 35 139 {z0}</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>35 139 {z1} 35 139.001 {z1} 35.001 139.001 {z1} 35.001 139 {z1} 35 139 {z1}</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>35 139 {z0} 35 139.001 {z0} 35 139.001 {z1} 35 139 {z1} 35 139 {z0}</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
<gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>35.001 139 {z0} 35.001 139 {z1} 35.001 139.001 {z1} 35.001 139.001 {z0} 35.001 139 {z0}</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember>
</gml:CompositeSurface></gml:exterior></gml:Solid></bldg:lod1Solid>"#
            )
        };
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<core:CityModel xmlns:core="http://www.opengis.net/citygml/2.0" xmlns:bldg="http://www.opengis.net/citygml/building/2.0"
 xmlns:gen="http://www.opengis.net/citygml/generics/2.0" xmlns:gml="http://www.opengis.net/gml"
 xmlns:uro="https://www.geospatial.jp/iur/uro/3.0" xmlns:app="http://www.opengis.net/citygml/appearance/2.0">
<gml:boundedBy><gml:Envelope srsName="http://www.opengis.net/def/crs/EPSG/0/6697" srsDimension="3">
<gml:lowerCorner>35 139 0</gml:lowerCorner><gml:upperCorner>36 140 10</gml:upperCorner></gml:Envelope></gml:boundedBy>
<core:cityObjectMember><bldg:Building gml:id="b1">
<gml:name>学校</gml:name>
<gen:stringAttribute name="建物ID"><gen:value>13201-bldg-1</gen:value></gen:stringAttribute>
<gen:genericAttributeSet name="set"><gen:intAttribute name="階"><gen:value>3</gen:value></gen:intAttribute>
<gen:stringAttribute name="区域区分"><gen:value>1</gen:value></gen:stringAttribute></gen:genericAttributeSet>
<bldg:measuredHeight uom="m">8.0</bldg:measuredHeight>
<uro:extendedAttribute><uro:KeyValuePair><uro:key>105</uro:key><uro:codeValue>2</uro:codeValue></uro:KeyValuePair></uro:extendedAttribute>
<uro:buildingDetails><uro:BuildingDetails><uro:surveyYear>2017</uro:surveyYear><uro:city>13201</uro:city></uro:BuildingDetails></uro:buildingDetails>
<bldg:lod0RoofEdge><gml:MultiSurface><gml:surfaceMember><gml:Polygon><gml:exterior><gml:LinearRing><gml:posList>
35 139 5 35 139.002 5 35.002 139.002 5 35 139 5</gml:posList></gml:LinearRing></gml:exterior></gml:Polygon></gml:surfaceMember></gml:MultiSurface></bldg:lod0RoofEdge>
{}
</bldg:Building></core:cityObjectMember>
<core:cityObjectMember><bldg:Building gml:id="b2">{}</bldg:Building></core:cityObjectMember>
<app:appearanceMember><app:Appearance><app:theme>rgbTexture</app:theme></app:Appearance></app:appearanceMember>
</core:CityModel>
"#,
            solid(0.0, 8.0),
            solid(1.0, 4.0)
        );
        let got = read_str(xml.as_bytes(), &Options::default());
        assert_eq!(got.len(), 2);
        let b = &got[0];
        assert_eq!(prop(b, "gml_id"), Some("b1"));
        assert_eq!(prop(b, "name"), Some("学校"));
        assert_eq!(prop(b, "建物ID"), Some("13201-bldg-1"));
        assert_eq!(prop(b, "階"), Some("3"));
        assert_eq!(prop(b, "区域区分"), Some("1"));
        // Only stringAttribute values stay strings even if they look numeric.
        let is_text = |k: &str| b.text[b.props.iter().position(|(n, _)| n == k).unwrap()];
        assert!(is_text("建物ID") && is_text("区域区分"));
        assert!(!is_text("階") && !is_text("surveyYear"));
        assert_eq!(b.text.len(), b.props.len());
        assert!(got[1].text.is_empty());
        assert_eq!(prop(b, "measuredHeight"), Some("8"));
        assert_eq!(prop(b, "extendedAttribute.105"), Some("2"));
        assert_eq!(prop(b, "surveyYear"), Some("2017"));
        assert_eq!(prop(b, "city"), Some("13201"));
        // Only the LOD0 roof edge (solid surfaces unused). CRS from the root Envelope (latitude
        // first).
        assert_eq!(b.geoms.polygons.len(), 1);
        assert_eq!(b.geoms.polygons[0][0][1], ll(139.002, 35.0));
        // With only a solid, one footprint without walls.
        let s = &got[1];
        assert_eq!(s.geoms.polygons.len(), 1, "{:?}", s.geoms.polygons);
        let ring = &s.geoms.polygons[0][0];
        assert_eq!(ring.len(), 5);
        assert!(ring.contains(&ll(139.001, 35.001)));
    }

    #[test]
    fn unreadable_coordinates_are_left_out() {
        let xml = br#"<a:FC xmlns:a="urn:a" xmlns:gml="http://www.opengis.net/gml/3.2">
<gml:featureMember><a:r><a:geom><gml:LineString><gml:posList>141 43 x 43.1 141.2 43.2 141.3</gml:posList></gml:LineString></a:geom></a:r></gml:featureMember>
<gml:featureMember><a:p><a:name>p</a:name><a:geom><gml:Point><gml:pos>141</gml:pos></gml:Point></a:geom></a:p></gml:featureMember>
</a:FC>"#;
        let got = read_str(xml, &Options::default());
        assert_eq!(got.len(), 2);
        assert_eq!(
            got[0].geoms.lines,
            vec![vec![ll(141.0, 43.0), ll(141.2, 43.2)]]
        );
        assert!(got[1].geoms.points.is_empty());
        assert_eq!(prop(&got[1], "name"), Some("p"));
    }

    #[test]
    fn unread_geometry_coordinates_are_not_attributes() {
        // Coordinates of a DEM TIN (unread geometry) are not attributes.
        let xml = br#"<core:CityModel xmlns:core="http://www.opengis.net/citygml/2.0" xmlns:dem="http://www.opengis.net/citygml/relief/2.0"
 xmlns:gml="http://www.opengis.net/gml">
<core:cityObjectMember><dem:ReliefFeature gml:id="r1"><dem:lod>1</dem:lod>
<dem:reliefComponent><dem:TINRelief><dem:tin><gml:TriangulatedSurface><gml:trianglePatches>
<gml:Triangle><gml:exterior><gml:LinearRing><gml:posList>35 139 1 35 139.1 1 35.1 139 1 35 139 1</gml:posList></gml:LinearRing></gml:exterior></gml:Triangle>
</gml:trianglePatches></gml:TriangulatedSurface></dem:tin></dem:TINRelief></dem:reliefComponent>
</dem:ReliefFeature></core:cityObjectMember></core:CityModel>"#;
        let got = read_str(xml, &Options::default());
        assert_eq!(got.len(), 1);
        assert_eq!(prop(&got[0], "lod"), Some("1"));
        assert!(
            got[0].props.iter().all(|(_, v)| !v.contains("139.1")),
            "{:?}",
            got[0].props
        );
    }

    #[test]
    fn citygml_codelists() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("codelists")).unwrap();
        std::fs::create_dir_all(dir.path().join("udx/bldg")).unwrap();
        let dict = |entries: &[(&str, &str)]| {
            let mut s = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?><gml:Dictionary xmlns:gml="http://www.opengis.net/gml"><gml:name>x</gml:name>"#,
            );
            for (code, label) in entries {
                s.push_str(&format!(
                    "<gml:dictionaryEntry><gml:Definition gml:id=\"i{code}\"><gml:description>{label}</gml:description><gml:name>{code}</gml:name></gml:Definition></gml:dictionaryEntry>"
                ));
            }
            s + "</gml:Dictionary>"
        };
        let w = |name: &str, s: String| std::fs::write(dir.path().join(name), s).unwrap();
        w(
            "codelists/Building_usage.xml",
            dict(&[("401", "業務施設"), ("411", "住宅")]),
        );
        w("codelists/key.xml", dict(&[("105", "高度地区")]));
        w("codelists/key105.xml", dict(&[("2", "第二種高度地区")]));
        let p = dir.path().join("udx/bldg/t.gml");
        w(
            "udx/bldg/t.gml",
            r#"<core:CityModel xmlns:core="http://www.opengis.net/citygml/2.0" xmlns:bldg="http://www.opengis.net/citygml/building/2.0"
 xmlns:gml="http://www.opengis.net/gml" xmlns:uro="https://www.geospatial.jp/iur/uro/3.0">
<core:cityObjectMember><bldg:Building gml:id="b1">
<bldg:usage codeSpace="../../codelists/Building_usage.xml">401</bldg:usage>
<bldg:class codeSpace="../../codelists/missing.xml">3001</bldg:class>
<bldg:function codeSpace="../codelists/Building_usage.xml">411</bldg:function>
<uro:extendedAttribute><uro:KeyValuePair><uro:key codeSpace="../../codelists/key.xml">105</uro:key>
<uro:codeValue codeSpace="../../codelists/key105.xml">2</uro:codeValue></uro:KeyValuePair></uro:extendedAttribute>
<uro:buildingDetails><uro:BuildingDetails><uro:detailedUsage codeSpace="../../codelists/Building_usage.xml">411</uro:detailedUsage></uro:BuildingDetails></uro:buildingDetails>
</bldg:Building></core:cityObjectMember></core:CityModel>"#
                .to_string(),
        );
        let get = |codelists| {
            let mut out = Vec::new();
            let options = Options {
                codelists,
                ..Default::default()
            };
            read(&p, &options, &mut |f| {
                out.push(f);
                Ok(())
            })
            .unwrap();
            out.pop().unwrap()
        };
        let f = get(CodeLists::Label);
        assert_eq!(prop(&f, "usage"), Some("業務施設"));
        // Without a code list, the code is kept.
        assert_eq!(prop(&f, "class"), Some("3001"));
        // A wrong relative path (`../codelists/`) is also resolved via codelists in a parent
        // directory.
        assert_eq!(prop(&f, "function"), Some("住宅"));
        assert_eq!(
            prop(&f, "extendedAttribute.高度地区"),
            Some("第二種高度地区")
        );
        assert_eq!(prop(&f, "detailedUsage"), Some("住宅"));
        assert_eq!(prop(&f, "usage_code"), None);
        let f = get(CodeLists::Code);
        assert_eq!(prop(&f, "usage"), Some("401"));
        assert_eq!(prop(&f, "extendedAttribute.105"), Some("2"));
        let f = get(CodeLists::Both);
        assert_eq!(prop(&f, "usage"), Some("業務施設"));
        assert_eq!(prop(&f, "usage_code"), Some("401"));
        assert_eq!(prop(&f, "detailedUsage_code"), Some("411"));
        assert_eq!(prop(&f, "extendedAttribute.高度地区_code"), Some("2"));
        assert_eq!(prop(&f, "class_code"), None);
    }

    #[test]
    fn srs_names() {
        assert_eq!(srs("fguuid:jgd2011.bl").unwrap(), (Crs::Wgs84, true));
        assert_eq!(srs("fguuid:jgd2000.bl").unwrap(), (Crs::Wgs84, true));
        assert_eq!(srs("EPSG:6668").unwrap(), (Crs::Wgs84, false));
        assert_eq!(
            srs("urn:ogc:def:crs:EPSG::4326").unwrap(),
            (Crs::Wgs84, true)
        );
        assert_eq!(
            srs("urn:ogc:def:crs:EPSG::3857").unwrap(),
            (Crs::WebMercator, false)
        );
        assert_eq!(
            srs("urn:ogc:def:crs:OGC:1.3:CRS84").unwrap(),
            (Crs::Wgs84, false)
        );
        assert!(srs("fguuid:jgd2011.xy").is_err());
    }
}
