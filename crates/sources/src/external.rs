//! Shared parts of external data readers (GeoJSON / FlatGeobuf / GeoPackage / Shapefile / CSV /
//! GeoParquet / GML / KML / GPX).
//!
//! Each format reader yields [`ExternalFeature`]s one at a time. They are batched here and fed in
//! parallel to the same entry point as OSM (the feature workers). Reading (one thread) and feature
//! processing (rayon) overlap.
//!
//! - All attributes are strings, passed like OSM tags (the schema's `type` can convert them back)
//! - Feature ID is `source ID × 10` (kind 0). The source ID is a numeric GeoJSON `id`, the
//!   GeoPackage primary key, or otherwise the 1-based row number. `id: <column>` uses that integer
//!   column instead
//! - Only EPSG:4326 (lon/lat) and EPSG:3857 (Web Mercator) are accepted as CRS

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use planetore_core::geom::{Point, lonlat_to_world};
use planetore_core::{ElementKind, Geometry, GeometrySource, Source, SourceContext, SourceFeature};
use rayon::prelude::*;
use serde_json::Value as J;

/// External data format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    GeoJson,
    FlatGeobuf,
    GeoPackage,
    Shapefile,
    Csv,
    GeoParquet,
    Gml,
    Kml,
    Gpx,
}

impl Format {
    pub fn from_type(t: &str) -> Option<Self> {
        Some(match t {
            "geojson" | "geojsonseq" => Format::GeoJson,
            "flatgeobuf" | "fgb" => Format::FlatGeobuf,
            "geopackage" | "gpkg" => Format::GeoPackage,
            "shapefile" | "shp" => Format::Shapefile,
            "csv" => Format::Csv,
            "geoparquet" | "parquet" => Format::GeoParquet,
            "gml" => Format::Gml,
            "kml" => Format::Kml,
            "gpx" => Format::Gpx,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crs {
    /// EPSG:4326 / OGC:CRS84 (lon, lat)
    Wgs84,
    /// EPSG:3857
    WebMercator,
    /// Transverse Mercator (Japan Plane Rectangular CS, UTM; coordinates are easting, northing).
    Tm(crate::tm::Tm),
    /// Tokyo Datum. `None` is lon/lat, `Some` transverse Mercator (Bessel ellipsoid). Converted to
    /// WGS84 with a 3-parameter shift (about 9 m accuracy; [`crate::tm::tokyo_to_wgs84`]).
    Tokyo(Option<crate::tm::Tm>),
    /// Other CRSs (proj4 definition from the EPSG table or the WKT in `.prj`; see [`Projection`]).
    Proj(&'static Projection),
}

/// CRS defined by a proj4 string (projected with proj4rs; no grid datum shifts (`+nadgrids`)).
pub struct Projection {
    def: String,
    proj: proj4rs::Proj,
}

impl std::fmt::Debug for Projection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Projection({})", self.def)
    }
}

impl PartialEq for Projection {
    fn eq(&self, other: &Self) -> bool {
        self.def == other.def
    }
}

impl Eq for Projection {}

impl Projection {
    /// Builds from a proj4 definition (identical definitions are shared and never freed).
    pub fn get(def: &str) -> Result<&'static Projection> {
        static CACHE: std::sync::Mutex<Vec<&'static Projection>> =
            std::sync::Mutex::new(Vec::new());
        let def = def.trim();
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = cache.iter().find(|p| p.def == def) {
            return Ok(p);
        }
        let proj = proj4rs::Proj::from_proj_string(def)
            .map_err(|e| anyhow::anyhow!("cannot use the projection '{def}': {e}"))?;
        anyhow::ensure!(
            proj.has_forward() && proj.has_inverse(),
            "the projection '{def}' cannot be inverted"
        );
        if def.contains("+nadgrids") {
            log::warn!(
                "the projection '{def}' uses a datum shift grid (+nadgrids), which is not applied; \
                 positions can be off by up to a few hundred meters"
            );
        }
        let p: &'static Projection = Box::leak(Box::new(Projection {
            def: def.to_string(),
            proj,
        }));
        cache.push(p);
        Ok(p)
    }

    pub fn definition(&self) -> &str {
        &self.def
    }

    /// (x, y) in this CRS to WGS84 lon/lat (degrees). None if not convertible.
    fn unproject(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let mut p = if self.proj.is_latlong() {
            (x.to_radians(), y.to_radians(), 0.0)
        } else {
            (x, y, 0.0)
        };
        proj4rs::transform::transform(&self.proj, wgs84_proj(), &mut p).ok()?;
        let (lon, lat) = (p.0.to_degrees(), p.1.to_degrees());
        (lon.is_finite() && lat.is_finite()).then_some((lon, lat))
    }

    /// WGS84 lon/lat (degrees) to (x, y) in this CRS. NaN if not convertible.
    fn project(&self, lon: f64, lat: f64) -> (f64, f64) {
        let mut p = (lon.to_radians(), lat.to_radians(), 0.0);
        if proj4rs::transform::transform(wgs84_proj(), &self.proj, &mut p).is_err() {
            return (f64::NAN, f64::NAN);
        }
        if self.proj.is_latlong() {
            (p.0.to_degrees(), p.1.to_degrees())
        } else {
            (p.0, p.1)
        }
    }
}

fn wgs84_proj() -> &'static proj4rs::Proj {
    static P: std::sync::LazyLock<proj4rs::Proj> = std::sync::LazyLock::new(|| {
        proj4rs::Proj::from_proj_string("+proj=longlat +datum=WGS84 +no_defs").unwrap()
    });
    &P
}

const MERC_HALF: f64 = 20_037_508.342_789_244;

impl Crs {
    pub fn from_epsg(code: i64) -> Result<Self> {
        Ok(match code {
            4326 => Crs::Wgs84,
            // Geographic CRSs within 1 m of WGS84 (JGD2000, JGD2011 (incl. 3D), ETRS89, NAD83,
            // GDA94, GDA2020)
            4612 | 6668 | 6697 | 4258 | 4269 | 4283 | 7844 => Crs::Wgs84,
            3857 | 900913 | 102100 => Crs::WebMercator,
            // Tokyo Datum lon/lat, Japan Plane Rectangular CS (I–XIX), UTM zones 51–55
            4301 => tokyo(None),
            30161..=30179 => tokyo(Some(crate::tm::Tm::JapanPlane((code - 30160) as u8))),
            3092..=3096 => tokyo(Some(crate::tm::Tm::Utm {
                zone: (code - 3092 + 51) as u8,
                south: false,
            })),
            c => match crate::tm::Tm::from_epsg(c) {
                Some(tm) => Crs::Tm(tm),
                // Other EPSG CRSs from the proj4 string in the definition table.
                None => {
                    let def = u16::try_from(c)
                        .ok()
                        .and_then(crs_definitions::from_code)
                        .with_context(|| format!("EPSG:{code} is not a known CRS"))?;
                    Crs::Proj(Projection::get(def.proj4).with_context(|| format!("EPSG:{code}"))?)
                }
            },
        })
    }

    /// Parses "EPSG:4326" / "4326" / "OGC:CRS84" / "urn:ogc:def:crs:EPSG::3857" /
    /// `"http://www.opengis.net/def/crs/EPSG/0/6668"` / `"...epsg.xml#4326"`, proj4 strings
    /// (`+proj=lcc ...`), WKT (`PROJCS[...]`), etc.
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        if s.ends_with("CRS84") {
            return Ok(Crs::Wgs84);
        }
        if s.starts_with('+') {
            return Ok(Crs::Proj(Projection::get(s)?));
        }
        if s.contains('[') {
            return Self::from_wkt(s);
        }
        let code = s.rsplit([':', '/', '#']).next().unwrap_or(s);
        Self::from_epsg(code.parse().with_context(|| format!("unknown CRS '{s}'"))?)
    }

    /// CRS from WKT: its EPSG code if present, otherwise converted to a proj4 string.
    pub fn from_wkt(wkt: &str) -> Result<Self> {
        let w = wkt.to_ascii_uppercase();
        // Outermost AUTHORITY["EPSG","6677"] / ID["EPSG",6677] (the last one in the WKT).
        for key in ["AUTHORITY[\"EPSG\",", "ID[\"EPSG\","] {
            if let Some(i) = w.rfind(key) {
                let code: String = w[i + key.len()..]
                    .chars()
                    .skip_while(|c| *c == '"' || c.is_whitespace())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Some(c) = code.parse().ok().and_then(|c| Self::from_epsg(c).ok()) {
                    return Ok(c);
                }
            }
        }
        let def = proj4wkt::wkt_to_projstring(wkt)
            .map_err(|e| anyhow::anyhow!("cannot read the CRS from WKT: {e}"))?;
        Ok(Crs::Proj(Projection::get(&def)?))
    }

    /// WGS84 lon/lat (degrees) to (x, y) in this CRS.
    pub fn from_lonlat(self, lon: f64, lat: f64) -> (f64, f64) {
        match self {
            Crs::Proj(p) => p.project(lon, lat),
            Crs::Wgs84 => (lon, lat),
            Crs::WebMercator => (
                lon * MERC_HALF / 180.0,
                (std::f64::consts::FRAC_PI_4 + lat.clamp(-85.06, 85.06).to_radians() / 2.0)
                    .tan()
                    .ln()
                    * MERC_HALF
                    / std::f64::consts::PI,
            ),
            Crs::Tm(tm) => tm.forward(lon, lat),
            Crs::Tokyo(tm) => {
                let (lon, lat) = crate::tm::wgs84_to_tokyo(lon, lat);
                match tm {
                    None => (lon, lat),
                    Some(tm) => tm.forward_on(crate::tm::Ellipsoid::Bessel, lon, lat),
                }
            }
        }
    }

    /// Converts lon/lat bounds `[west, south, east, north]` to `[min_x, min_y, max_x, max_y]` in
    /// this CRS, slightly enlarged so rounding at the edges does not drop features.
    pub fn bbox_from_lonlat(self, b: [f64; 4]) -> [f64; 4] {
        let r = match self {
            Crs::Wgs84 => b,
            Crs::WebMercator => {
                let (x0, y0) = self.from_lonlat(b[0], b[1]);
                let (x1, y1) = self.from_lonlat(b[2], b[3]);
                [x0, y0, x1, y1]
            }
            Crs::Tm(_) | Crs::Tokyo(_) | Crs::Proj(_) => {
                // A lon/lat rectangle bends when projected, so take the extent of points along its
                // edges.
                let mut r = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                const N: usize = 16;
                for i in 0..=N {
                    let t = i as f64 / N as f64;
                    let lon = b[0] + (b[2] - b[0]) * t;
                    let lat = b[1] + (b[3] - b[1]) * t;
                    for (lo, la) in [(lon, b[1]), (lon, b[3]), (b[0], lat), (b[2], lat)] {
                        let (x, y) = self.from_lonlat(lo, la);
                        if x.is_finite() && y.is_finite() {
                            r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
                        }
                    }
                }
                // Enlarge for bulging between edge samples.
                let m = (r[2] - r[0]).max(r[3] - r[1]) * 0.01;
                [r[0] - m, r[1] - m, r[2] + m, r[3] + m]
            }
        };
        let m = (r[2] - r[0]).abs().max((r[3] - r[1]).abs()) * 1e-9 + 1e-9;
        [r[0] - m, r[1] - m, r[2] + m, r[3] + m]
    }

    /// (x, y) in this CRS to world coordinates. NaN for points that cannot be projected.
    pub fn to_world(self, x: f64, y: f64) -> Point {
        match self {
            Crs::Proj(p) => match p.unproject(x, y) {
                Some((lon, lat)) => lonlat_to_world(lon, lat),
                None => [f64::NAN, f64::NAN],
            },
            Crs::Wgs84 => lonlat_to_world(x, y),
            Crs::WebMercator => [
                ((x + MERC_HALF) / (2.0 * MERC_HALF)).clamp(0.0, 1.0),
                ((MERC_HALF - y) / (2.0 * MERC_HALF)).clamp(
                    -planetore_core::geom::WORLD_Y_OVERFLOW,
                    1.0 + planetore_core::geom::WORLD_Y_OVERFLOW,
                ),
            ],
            Crs::Tm(tm) => {
                let (lon, lat) = tm.inverse(x, y);
                lonlat_to_world(lon, lat)
            }
            Crs::Tokyo(tm) => {
                let (lon, lat) = match tm {
                    None => (x, y),
                    Some(tm) => tm.inverse_on(crate::tm::Ellipsoid::Bessel, x, y),
                };
                let (lon, lat) = crate::tm::tokyo_to_wgs84(lon, lat);
                lonlat_to_world(lon, lat)
            }
        }
    }
}

/// Tokyo Datum CRS. Warns once that the conversion is approximate.
fn tokyo(tm: Option<crate::tm::Tm>) -> Crs {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        log::warn!(
            "reading Tokyo Datum (old Japanese datum) coordinates with a 3-parameter shift \
             (EPSG:15484, accurate to about 9 m); convert to JGD2011 beforehand for exact positions"
        )
    });
    Crs::Tokyo(tm)
}

/// Geometry by kind. A GeometryCollection is split into points, lines and polygons.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geoms {
    pub points: Vec<Point>,
    pub lines: Vec<Vec<Point>>,
    pub polygons: Vec<Vec<Vec<Point>>>,
}

impl Geoms {
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.lines.is_empty() && self.polygons.is_empty()
    }
}

impl GeometrySource for Geoms {
    fn bbox(&self) -> Option<[f64; 4]> {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let pts = self
            .points
            .iter()
            .chain(self.lines.iter().flatten())
            .chain(self.polygons.iter().flat_map(|p| p.first()).flatten());
        for p in pts {
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ];
        }
        (b[0] <= b[2]).then_some(b)
    }
    fn can_be_point(&self) -> bool {
        !self.points.is_empty()
    }
    fn can_be_line(&self) -> bool {
        !self.lines.is_empty()
    }
    fn can_be_polygon(&self) -> bool {
        !self.polygons.is_empty()
    }
    fn point(&self) -> Option<Geometry> {
        self.can_be_point()
            .then(|| Geometry::Point(self.points.clone()))
    }
    fn line(&self) -> Option<Geometry> {
        self.can_be_line()
            .then(|| Geometry::Line(self.lines.clone()))
    }
    fn polygon(&self) -> Option<Geometry> {
        self.can_be_polygon()
            .then(|| Geometry::Polygon(self.polygons.clone()))
    }
}

/// One external feature.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalFeature {
    pub id: i64,
    pub props: Vec<(String, String)>,
    /// Per entry of `props`, whether it comes from a string column (typed formats only; empty if
    /// unknown). `all_attributes` keeps such values as strings even if they look numeric.
    pub text: Vec<bool>,
    pub geoms: Geoms,
}

/// Formats a number the same way for every format: integral floats have no decimal point.
pub fn fmt_f64(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Converts a JSON value to an attribute string (None for null).
pub fn json_to_string(v: &J) -> Option<String> {
    Some(match v {
        J::Null => return None,
        J::String(s) => s.clone(),
        J::Bool(b) => b.to_string(),
        J::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (_, Some(u)) => u.to_string(),
            _ => fmt_f64(n.as_f64().unwrap_or(f64::NAN)),
        },
        other => other.to_string(),
    })
}

impl ExternalFeature {
    /// Sorts attributes by key (with the string-column flags).
    pub fn sort_props(&mut self) {
        if self.props.is_sorted_by(|a, b| a.0 <= b.0) {
            if self.text.len() != self.props.len() {
                self.text.clear();
            }
            return;
        }
        if self.text.len() == self.props.len() {
            let mut both: Vec<((String, String), bool)> = std::mem::take(&mut self.props)
                .into_iter()
                .zip(std::mem::take(&mut self.text))
                .collect();
            both.sort_unstable_by(|a, b| a.0.0.cmp(&b.0.0));
            (self.props, self.text) = both.into_iter().unzip();
        } else {
            self.text.clear();
            self.props.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
    }
}

/// Adds one attribute. Objects (GeoJSON objects, Parquet structs and maps) are added as a JSON
/// string and also flattened into `key.member` (recursively, so `names.primary` or
/// `names.common.ja` can be referenced). Arrays are added only as JSON strings; null is skipped.
pub fn push_json_prop(props: &mut Vec<(String, String)>, text: &mut Vec<bool>, key: &str, v: &J) {
    let Some(s) = json_to_string(v) else {
        return;
    };
    props.push((key.to_string(), s));
    // Strings except numbers and booleans (arrays / objects as JSON strings).
    text.push(!matches!(v, J::Number(_) | J::Bool(_)));
    if let J::Object(m) = v {
        for (k, c) in m {
            push_json_prop(props, text, &format!("{key}.{k}"), c);
        }
    }
}

/// Number of coordinates outside the lon/lat range (warned about after the source is read).
static OUT_OF_RANGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Of those, how many fall in range with x and y swapped (lat-first data read as lon-first).
static SWAPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Builds geometry from coordinate sequences (also used as a geozero GeomProcessor).
pub struct GeomBuilder {
    crs: Crs,
    pub geoms: Geoms,
    cur: Vec<Point>,
    rings: Vec<Vec<Point>>,
    in_polygon: bool,
}

impl GeomBuilder {
    pub fn new(crs: Crs) -> Self {
        Self {
            crs,
            geoms: Geoms::default(),
            cur: Vec::new(),
            rings: Vec::new(),
            in_polygon: false,
        }
    }

    pub fn coord(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            // Lon/lat far out of range usually means projected data read without a CRS.
            if matches!(self.crs, Crs::Wgs84 | Crs::Tokyo(None))
                && (x.abs() > 180.5 || y.abs() > 90.5)
            {
                OUT_OF_RANGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if x.abs() <= 90.0 && y.abs() <= 180.0 {
                    SWAPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            let p = self.crs.to_world(x, y);
            if p[0].is_finite() && p[1].is_finite() {
                self.cur.push(p);
            }
        }
    }

    pub fn end_points(&mut self) {
        self.geoms.points.append(&mut self.cur);
    }

    pub fn end_line(&mut self) {
        let mut line = std::mem::take(&mut self.cur);
        line.dedup();
        if self.in_polygon {
            if line.len() >= 3 && line.first() != line.last() {
                line.push(line[0]);
            }
            // Keep broken rings as empty (if the outer is broken, end_polygon drops the whole
            // polygon).
            if line.len() < 4 {
                line.clear();
            }
            self.rings.push(line);
        } else if line.len() >= 2 {
            self.geoms.lines.push(line);
        }
    }

    pub fn begin_polygon(&mut self) {
        self.in_polygon = true;
        self.rings.clear();
    }

    pub fn end_polygon(&mut self) {
        self.in_polygon = false;
        let rings = std::mem::take(&mut self.rings);
        if rings.first().is_some_and(|r| !r.is_empty()) {
            self.geoms
                .polygons
                .push(rings.into_iter().filter(|r| !r.is_empty()).collect());
        }
    }

    pub fn finish(self) -> Geoms {
        self.geoms
    }
}

impl geozero::GeomProcessor for GeomBuilder {
    fn xy(&mut self, x: f64, y: f64, _idx: usize) -> geozero::error::Result<()> {
        self.coord(x, y);
        Ok(())
    }
    fn point_end(&mut self, _idx: usize) -> geozero::error::Result<()> {
        self.end_points();
        Ok(())
    }
    fn multipoint_end(&mut self, _idx: usize) -> geozero::error::Result<()> {
        self.end_points();
        Ok(())
    }
    fn linestring_begin(
        &mut self,
        _tagged: bool,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.cur.clear();
        Ok(())
    }
    fn linestring_end(&mut self, _tagged: bool, _idx: usize) -> geozero::error::Result<()> {
        self.end_line();
        Ok(())
    }
    fn polygon_begin(
        &mut self,
        _tagged: bool,
        _size: usize,
        _idx: usize,
    ) -> geozero::error::Result<()> {
        self.begin_polygon();
        Ok(())
    }
    fn polygon_end(&mut self, _tagged: bool, _idx: usize) -> geozero::error::Result<()> {
        self.end_polygon();
        Ok(())
    }
}

/// External source options (schema `sources` entry fields other than type and path).
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// GeoPackage table name, or TopoJSON object name.
    pub layer: Option<String>,
    /// CRS override (for files that do not declare one).
    pub crs: Option<Crs>,
    /// CSV lon/lat columns (a point when both are set).
    pub lon: Option<String>,
    pub lat: Option<String>,
    /// CSV geometry column (WKT / EWKT or hex WKB / EWKB).
    pub geometry: Option<String>,
    /// CSV delimiter.
    pub delimiter: u8,
    /// Integer column used as feature ID, to keep IDs stable for formats whose order may change
    /// (e.g. FlatGeobuf with a spatial index).
    pub id: Option<String>,
    /// Bounds to read (lon/lat `[west, south, east, north]`; set from `--bounds`, not in the
    /// schema). Readers may skip features whose bbox misses it using spatial indexes or statistics
    /// (out-of-bounds features are dropped before reaching plugins anyway).
    pub bbox: Option<[f64; 4]>,
    /// Attribute encoding (Shapefile and CSV; detected from `.cpg` or content if unset).
    pub encoding: Option<&'static encoding_rs::Encoding>,
    /// Whether GML codes (values with `codeSpace`) are looked up in code lists.
    pub codelists: CodeLists,
    /// `read_bounds: strict`: read only features intersecting the bounds' bbox
    /// ([`Source::strict_bounds`]).
    pub strict_bounds: bool,
}

/// Handling of GML codes, e.g.
/// `<bldg:usage codeSpace="../../codelists/Building_usage.xml">401</bldg:usage>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CodeLists {
    /// Use the code list label (the code if not found).
    #[default]
    Label,
    /// Keep the code.
    Code,
    /// Use the label and keep the code as `<name>_code`.
    Both,
}

impl Options {
    pub fn parse(format: Format, map: &BTreeMap<String, J>) -> Result<Self> {
        let mut o = Options {
            delimiter: b',',
            ..Default::default()
        };
        for (k, v) in map {
            let s = || {
                v.as_str()
                    .with_context(|| format!("'{k}' must be a string"))
            };
            match (format, k.as_str()) {
                (Format::GeoPackage | Format::GeoJson, "layer") => o.layer = Some(s()?.to_string()),
                (_, "crs") => o.crs = Some(Crs::parse(s()?)?),
                (_, "id") => o.id = Some(s()?.to_string()),
                (_, "read_bounds") => {
                    o.strict_bounds = match s()? {
                        "tiles" => false,
                        "strict" => true,
                        v => bail!("read_bounds must be tiles or strict, not '{v}'"),
                    }
                }
                (Format::Shapefile | Format::Csv | Format::Gml | Format::Kml, "encoding") => {
                    o.encoding = Some(crate::text_encoding::parse(s()?)?)
                }
                (Format::Gml, "codelists") => {
                    o.codelists = match s()? {
                        "label" => CodeLists::Label,
                        "code" => CodeLists::Code,
                        "both" => CodeLists::Both,
                        v => bail!("codelists must be label, code or both, not '{v}'"),
                    }
                }
                (Format::Csv | Format::GeoJson | Format::GeoParquet, "lon") => {
                    o.lon = Some(s()?.to_string())
                }
                (Format::Csv | Format::GeoJson | Format::GeoParquet, "lat") => {
                    o.lat = Some(s()?.to_string())
                }
                (Format::Csv, "geometry") => o.geometry = Some(s()?.to_string()),
                (Format::Csv, "delimiter") => {
                    let d = s()?;
                    if d.len() != 1 {
                        bail!("delimiter must be one ASCII character");
                    }
                    o.delimiter = d.as_bytes()[0];
                }
                _ => bail!("unknown option '{k}' for {format:?}"),
            }
        }
        if o.lon.is_some() != o.lat.is_some() {
            bail!("give both 'lon' and 'lat'");
        }
        if o.lon.is_some() && o.geometry.is_some() {
            bail!("give either 'lon' and 'lat', or 'geometry'");
        }
        Ok(o)
    }
}

/// Reads external features one at a time. Attributes are sorted by key (column order varies by
/// format).
pub fn read_features(
    format: Format,
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let f = &mut |mut feature: ExternalFeature| {
        feature.sort_props();
        if let Some(col) = &options.id {
            let v = feature
                .props
                .iter()
                .find(|(k, _)| k == col)
                .map(|(_, v)| v.as_str())
                .with_context(|| {
                    format!("feature #{} has no '{col}' (the id column)", feature.id)
                })?;
            feature.id = v
                .parse()
                .with_context(|| format!("id column '{col}' must be an integer, got '{v}'"))?;
        }
        f(feature)
    };
    match format {
        Format::GeoJson => crate::geojson::read(path, options, f),
        Format::FlatGeobuf => crate::fgb::read(path, options, f),
        Format::GeoPackage => crate::gpkg::read(path, options, f),
        Format::Shapefile => crate::shp::read(path, options, f),
        Format::Csv => crate::csv::read(path, options, f),
        Format::GeoParquet => crate::parquet::read(path, options, f),
        Format::Gml => crate::gml::read(path, options, f),
        Format::Kml => crate::kml::read(path, options, f),
        Format::Gpx => crate::gpx::read(path, options, f),
    }
    .with_context(|| format!("read {}", path.display()))
}

/// Reads as an attribute table (geometry dropped), for joining attributes by key.
pub fn read_table(
    format: Format,
    path: &Path,
    options: &Options,
) -> Result<Vec<Vec<(String, String)>>> {
    let mut rows = Vec::new();
    read_features(format, path, options, &mut |f| {
        rows.push(f.props);
        Ok(())
    })?;
    Ok(rows)
}

/// One table row (attributes and geometry).
pub type TableRow = (Vec<(String, String)>, Option<Geometry>);

/// Reads as a table (row attributes and geometry).
pub fn read_table_with_geometry(
    format: Format,
    path: &Path,
    options: &Options,
) -> Result<Vec<TableRow>> {
    let mut rows = Vec::new();
    read_features(format, path, options, &mut |f| {
        let g = if !f.geoms.lines.is_empty() {
            Some(Geometry::Line(f.geoms.lines))
        } else if !f.geoms.polygons.is_empty() {
            Some(Geometry::Polygon(f.geoms.polygons))
        } else if !f.geoms.points.is_empty() {
            Some(Geometry::Point(f.geoms.points))
        } else {
            None
        };
        rows.push((f.props, g));
        Ok(())
    })?;
    Ok(rows)
}

/// External data source, possibly over multiple files (`source_layer` is the file name without
/// extension).
pub struct ExternalSource {
    name: String,
    paths: Vec<PathBuf>,
    /// `source_layer` per file.
    layers: Vec<String>,
    format: Format,
    options: Options,
}

const BATCH: usize = 1024;

impl ExternalSource {
    pub fn new(name: &str, path: &Path, format: Format, options: Options) -> Self {
        Self::with_paths(name, vec![path.to_path_buf()], format, options)
    }

    /// Reads files of the same format in order.
    pub fn with_paths(name: &str, paths: Vec<PathBuf>, format: Format, options: Options) -> Self {
        let layers = paths.iter().map(|p| file_stem(p)).collect();
        Self {
            name: name.to_string(),
            paths,
            layers,
            format,
            options,
        }
    }
}

/// File name without extension (only one level is removed from double extensions like `.osm.pbf`).
pub fn file_stem(p: &Path) -> String {
    p.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string()
}

impl Source for ExternalSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn strict_bounds(&self) -> bool {
        self.options.strict_bounds
    }

    fn read(&self, ctx: &SourceContext<'_>) -> Result<()> {
        let t = Instant::now();
        let out_of_range = OUT_OF_RANGE.load(std::sync::atomic::Ordering::Relaxed);
        let swapped = SWAPPED.load(std::sync::atomic::Ordering::Relaxed);
        let options = Options {
            bbox: ctx.read_bounds_lonlat(&self.name),
            ..self.options.clone()
        };
        let options = &options;
        // For formats that cannot filter by bounds while reading, drop by bbox before batching. The
        // same check runs before feature processing, so output is unchanged; this keeps batches and
        // queues from filling up with out-of-bounds features.
        let outside = match self.format {
            Format::GeoPackage | Format::FlatGeobuf | Format::GeoParquet => None,
            _ => ctx.read_bounds_world(&self.name),
        };
        let (tx, rx) = sync_channel::<(usize, Vec<ExternalFeature>)>(8);
        let mut count = 0u64;
        // With multiple files, read them on several threads (e.g. PLATEAU GML per mesh). Output
        // order is decided by the sort, so read order does not matter.
        let readers = self
            .paths
            .len()
            .min(rayon::current_num_threads().div_ceil(2))
            .max(1);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let read_files = |tx: std::sync::mpsc::SyncSender<(usize, Vec<ExternalFeature>)>| {
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(path) = self.paths.get(i) else {
                    return Ok(());
                };
                let mut batch = Vec::with_capacity(BATCH);
                // On failure, stop other threads from moving to the next file.
                let stop = || next.store(self.paths.len(), std::sync::atomic::Ordering::Relaxed);
                read_features(self.format, path, options, &mut |f| {
                    if let Some(r) = outside
                        && let Some(b) = f.geoms.bbox()
                        && (b[2] < r[0] || b[0] > r[2] || b[3] < r[1] || b[1] > r[3])
                    {
                        return Ok(());
                    }
                    batch.push(f);
                    if batch.len() >= BATCH {
                        tx.send((i, std::mem::replace(&mut batch, Vec::with_capacity(BATCH))))
                            .map_err(|_| anyhow::anyhow!("receiver stopped"))?;
                    }
                    Ok(())
                })
                .with_context(|| format!("{}", path.display()))
                .inspect_err(|_| stop())?;
                if !batch.is_empty() {
                    tx.send((i, batch))
                        .map_err(|_| anyhow::anyhow!("receiver stopped"))?;
                }
            }
        };
        let read_files = &read_files;
        std::thread::scope(|s| -> Result<()> {
            let handles: Vec<_> = (0..readers)
                .map(|_| {
                    let tx = tx.clone();
                    s.spawn(move || -> Result<()> { read_files(tx) })
                })
                .collect();
            drop(tx);
            for (file, batch) in rx {
                let layer = self.layers[file].as_str();
                count += batch.len() as u64;
                batch.par_iter().for_each_init(
                    || (ctx.worker(), Vec::new()),
                    |(w, tags), f| {
                        tags.clear();
                        tags.extend(f.props.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                        w.process(&SourceFeature {
                            source: &self.name,
                            source_layer: Some(layer),
                            kind: ElementKind::Other,
                            id: f.id,
                            tags,
                            text_tags: &f.text,
                            geometry: &f.geoms,
                        });
                    },
                );
            }
            for h in handles {
                h.join()
                    .map_err(|_| anyhow::anyhow!("reader thread panicked"))??;
            }
            Ok(())
        })?;
        let from = match self.paths.as_slice() {
            [p] => p.display().to_string(),
            ps => format!("{} files", ps.len()),
        };
        log::info!(
            "[{}] {count} features from {from} in {:.1}s",
            self.name,
            t.elapsed().as_secs_f64()
        );
        let n = OUT_OF_RANGE.load(std::sync::atomic::Ordering::Relaxed) - out_of_range;
        let n_swapped = SWAPPED.load(std::sync::atomic::Ordering::Relaxed) - swapped;
        if n > 0 && n_swapped == n {
            log::warn!(
                "[{}] {n} coordinates are outside longitude/latitude, but all of them would fit with x and y swapped: \
                 the data is probably latitude first. GeoJSON and the like must be longitude first; for CSV check which \
                 columns are longitude and latitude; GML reads srsName 'EPSG:4326' as longitude first and \
                 'urn:ogc:def:crs:EPSG::4326' (or the http://www.opengis.net/def/crs/EPSG/0/4326 form) as latitude first",
                self.name
            );
        } else if n > 0 {
            log::warn!(
                "[{}] {n} coordinates are outside longitude/latitude; the data is probably in a projected CRS \
                 with no CRS in the file. Set `crs:` on the source or `tile --crs` (for example EPSG:6677 for JGD2011 \
                 Japan Plane Rectangular CS IX, EPSG:3857 for Web Mercator)",
                self.name
            );
        }
        Ok(())
    }
}

/// Unreadable coordinates and geometries are counted and skipped rather than failing the whole file.
#[derive(Default)]
pub(crate) struct Unreadable {
    count: u64,
    example: Option<String>,
}

impl Unreadable {
    pub(crate) fn note(&mut self, what: impl FnOnce() -> String) {
        self.count += 1;
        if self.example.is_none() {
            self.example = Some(what());
        }
    }

    /// Merges counts from parallel readers (keeps the earlier example).
    pub(crate) fn merge(&mut self, other: Unreadable) {
        self.count += other.count;
        if self.example.is_none() {
            self.example = other.example;
        }
    }

    pub(crate) fn warn(&self, path: &std::path::Path, what: &str) {
        if self.count > 0 {
            log::warn!(
                "{}: {} {what} cannot be read (e.g. {}); they are left out",
                path.display(),
                self.count,
                self.example.as_deref().unwrap_or_default()
            );
        }
    }
}

/// Warning text for an XML file that ends mid-element (open elements listed outermost first).
/// In truncated files (e.g. failed downloads) the unclosed feature is not read.
pub(crate) fn truncated_xml_message(path: &std::path::Path, open: &[&str]) -> Option<String> {
    if open.is_empty() {
        return None;
    }
    let shown: Vec<String> = open.iter().map(|n| format!("<{n}>")).collect();
    Some(format!(
        "{}: the file ends inside {} (is it truncated?); features not closed by then are left out",
        path.display(),
        shown.join(" > ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_xml_names_the_open_elements() {
        let p = std::path::Path::new("a.kml");
        assert_eq!(truncated_xml_message(p, &[]), None);
        let m = truncated_xml_message(p, &["kml", "Placemark"]).unwrap();
        assert!(
            m.contains("a.kml: the file ends inside <kml> > <Placemark>"),
            "{m}"
        );
    }

    /// Compares Tokyo Datum conversion against PROJ (pyproj 3.8, "Tokyo to WGS 84 (108)").
    #[test]
    fn tokyo_datum_matches_proj() {
        let cases: [(i64, f64, f64, f64, f64); 7] = [
            (4301, 139.7671, 35.6812, 139.763866029, 35.684438883),
            (4301, 141.35, 43.06, 141.346258580, 43.062422342),
            (4301, 127.68, 26.21, 127.678056426, 26.214027942),
            (30169, -5000.0, -35000.0, 139.774850666, 35.687720961),
            (30169, 12000.5, -36000.25, 139.962667565, 35.678649789),
            (3095, 500000.0, 4000000.0, 140.996642638, 36.151528471),
            (30172, -41000.0, -100000.0, 141.742487867, 43.101070797),
        ];
        for (code, x, y, lon, lat) in cases {
            let crs = Crs::from_epsg(code).unwrap();
            let got = crs.to_world(x, y);
            let want = lonlat_to_world(lon, lat);
            // 1e-10 in world coordinates is about 4 mm at the equator.
            assert!(
                (got[0] - want[0]).abs() < 1e-10 && (got[1] - want[1]).abs() < 1e-10,
                "EPSG:{code} ({x}, {y}): {got:?} vs {want:?}"
            );
            // Inverse (used for bounds filtering).
            let (bx, by) = crs.from_lonlat(lon, lat);
            let tol = if code == 4301 { 1e-7 } else { 0.01 };
            assert!(
                (bx - x).abs() < tol && (by - y).abs() < tol,
                "EPSG:{code}: {bx} {by}"
            );
        }
    }

    #[test]
    fn crs() {
        assert_eq!(Crs::parse("EPSG:4326").unwrap(), Crs::Wgs84);
        assert_eq!(
            Crs::parse("urn:ogc:def:crs:OGC:1.3:CRS84").unwrap(),
            Crs::Wgs84
        );
        assert_eq!(
            Crs::parse("urn:ogc:def:crs:EPSG::3857").unwrap(),
            Crs::WebMercator
        );
        // Tokyo Datum (3-parameter shift), JGD2011 lon/lat and Japan Plane Rectangular CS
        assert_eq!(Crs::parse("EPSG:4301").unwrap(), Crs::Tokyo(None));
        assert_eq!(
            Crs::parse("EPSG:30169").unwrap(),
            Crs::Tokyo(Some(crate::tm::Tm::JapanPlane(9)))
        );
        assert!(Crs::parse("EPSG:1").is_err());
        assert!(Crs::parse("EPSG:999999").is_err());
        assert_eq!(Crs::parse("EPSG:6668").unwrap(), Crs::Wgs84);
        assert_eq!(
            Crs::parse("EPSG:6677").unwrap(),
            Crs::Tm(crate::tm::Tm::JapanPlane(9))
        );
        // The origin of zone IX is 36°N 139°50'E.
        let o = Crs::parse("EPSG:6677").unwrap().to_world(0.0, 0.0);
        let w = Crs::Wgs84.to_world(139.0 + 50.0 / 60.0, 36.0);
        assert!((o[0] - w[0]).abs() < 1e-12 && (o[1] - w[1]).abs() < 1e-12);
        // The bounds contain the converted rectangle.
        let b = Crs::parse("EPSG:6677")
            .unwrap()
            .bbox_from_lonlat([139.7, 35.6, 139.8, 35.7]);
        let (x, y) = crate::tm::Tm::JapanPlane(9).forward(139.8, 35.6);
        assert!(b[0] < x && x < b[2] && b[1] < y && y < b[3], "{b:?}");
        let a = Crs::Wgs84.to_world(139.7, 35.68);
        let (lon, lat) = (139.7f64, 35.68f64);
        let mx = lon * MERC_HALF / 180.0;
        let my = (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0)
            .tan()
            .ln()
            * MERC_HALF
            / std::f64::consts::PI;
        let b = Crs::WebMercator.to_world(mx, my);
        assert!(
            (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6,
            "{a:?} {b:?}"
        );
    }

    /// CRSs without built-in transforms are projected from proj4 definitions (EPSG table, proj4
    /// string, WKT).
    #[test]
    fn other_crs_are_projected_with_proj4() {
        let near = |a: (f64, f64), b: (f64, f64), tol: f64| {
            assert!(
                (a.0 - b.0).abs() < tol && (a.1 - b.1).abs() < tol,
                "{a:?} {b:?}"
            );
        };
        let world_near = |a: Point, lon: f64, lat: f64| {
            let b = Crs::Wgs84.to_world(lon, lat);
            assert!(
                (a[0] - b[0]).abs() < 1e-10 && (a[1] - b[1]).abs() < 1e-10,
                "{a:?} {b:?}"
            );
        };
        // CRSs where the projection origin is a false origin: Lambert-93 (France), LAEA Europe,
        // Conus Albers
        for (code, lon, lat, x, y) in [
            (2154, 3.0, 46.5, 700_000.0, 6_600_000.0),
            (3035, 10.0, 52.0, 4_321_000.0, 3_210_000.0),
            (5070, -96.0, 23.0, 0.0, 0.0),
        ] {
            let crs = Crs::from_epsg(code).unwrap();
            assert!(matches!(crs, Crs::Proj(_)), "{code}");
            near(crs.from_lonlat(lon, lat), (x, y), 1e-3);
            world_near(crs.to_world(x, y), lon, lat);
        }
        // Identical definitions are shared.
        assert_eq!(Crs::from_epsg(2154).unwrap(), Crs::from_epsg(2154).unwrap());
        // The built-in transverse Mercator (zone IX) matches the same definition as a proj4 string
        // within 1 mm.
        let p = Crs::parse(
            "+proj=tmerc +lat_0=36 +lon_0=139.833333333333 +k=0.9999 +x_0=0 +y_0=0 +ellps=GRS80 +units=m +no_defs",
        )
        .unwrap();
        let tm = crate::tm::Tm::JapanPlane(9);
        for (lon, lat) in [(139.7, 35.6), (140.5, 37.0), (139.0, 34.5)] {
            near(p.from_lonlat(lon, lat), tm.forward(lon, lat), 1e-3);
        }
        // WKT without an EPSG code (ESRI .prj) is read by converting it to a proj4 string.
        let wkt = r#"PROJCS["RGF_1993_Lambert_93",GEOGCS["GCS_RGF_1993",DATUM["D_RGF_1993",SPHEROID["GRS_1980",6378137.0,298.257222101]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Lambert_Conformal_Conic"],PARAMETER["False_Easting",700000.0],PARAMETER["False_Northing",6600000.0],PARAMETER["Central_Meridian",3.0],PARAMETER["Standard_Parallel_1",49.0],PARAMETER["Standard_Parallel_2",44.0],PARAMETER["Latitude_Of_Origin",46.5],UNIT["Meter",1.0]]"#;
        let crs = Crs::parse(wkt).unwrap();
        assert!(matches!(crs, Crs::Proj(_)));
        world_near(crs.to_world(700_000.0, 6_600_000.0), 3.0, 46.5);
        // WKT with an EPSG code uses that code.
        let wkt = r#"PROJCS["JGD2011 / Japan Plane Rectangular CS IX",GEOGCS["JGD2011"],AUTHORITY["EPSG","6677"]]"#;
        assert_eq!(Crs::parse(wkt).unwrap(), Crs::Tm(tm));
        // Points outside the projection's domain become NaN and are dropped during assembly.
        let ortho = Crs::parse("+proj=ortho +lat_0=0 +lon_0=0 +R=6371000").unwrap();
        assert!(ortho.to_world(1e8, 1e8)[0].is_nan());
        let mut b = GeomBuilder::new(ortho);
        b.coord(0.0, 0.0);
        b.coord(1e8, 1e8);
        b.end_points();
        assert_eq!(b.finish().points.len(), 1);
        assert!(Crs::parse("+proj=nonsense").is_err());
    }

    #[test]
    fn numbers_look_the_same() {
        assert_eq!(fmt_f64(1.0), "1");
        assert_eq!(fmt_f64(1.5), "1.5");
        assert_eq!(json_to_string(&serde_json::json!(2.0)).unwrap(), "2");
        assert_eq!(json_to_string(&serde_json::json!(-3)).unwrap(), "-3");
        assert_eq!(json_to_string(&serde_json::json!(null)), None);
        let mut props = Vec::new();
        let mut text = Vec::new();
        push_json_prop(
            &mut props,
            &mut text,
            "names",
            &serde_json::json!({"primary": "札幌", "common": {"en": "Sapporo"}, "rules": null, "tags": [1]}),
        );
        let get = |k: &str| props.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("names.primary"), Some("札幌"));
        assert_eq!(get("names.common.en"), Some("Sapporo"));
        assert_eq!(get("names.common"), Some(r#"{"en":"Sapporo"}"#));
        assert_eq!(get("names.tags"), Some("[1]"));
        assert_eq!(get("names.rules"), None);
        assert!(get("names").unwrap().starts_with('{'));
        assert_eq!(props.len(), text.len());
        let is_text = |k: &str| text[props.iter().position(|(a, _)| a == k).unwrap()];
        assert!(is_text("names.primary"));
        let mut props = Vec::new();
        let mut text = Vec::new();
        push_json_prop(&mut props, &mut text, "n", &serde_json::json!(4));
        push_json_prop(&mut props, &mut text, "s", &serde_json::json!("4"));
        assert_eq!(text, [false, true]);
        assert_eq!(
            json_to_string(&serde_json::json!([1, "a"])).unwrap(),
            "[1,\"a\"]"
        );
    }

    #[test]
    fn builder_polygon_with_hole() {
        let mut b = GeomBuilder::new(Crs::Wgs84);
        b.begin_polygon();
        for (x, y) in [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)] {
            b.coord(x, y);
        }
        b.end_line(); // unclosed ring gets closed
        for (x, y) in [(2.0, 2.0), (3.0, 2.0), (2.0, 2.0)] {
            b.coord(x, y);
        }
        b.end_line(); // hole with too few points is dropped
        b.end_polygon();
        let g = b.finish();
        assert_eq!(g.polygons.len(), 1);
        assert_eq!(g.polygons[0].len(), 1);
        assert_eq!(g.polygons[0][0].len(), 5);
    }
}
