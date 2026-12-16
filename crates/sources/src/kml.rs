//! KML reader (KMZ is extracted as a zip first).
//!
//! Each `Placemark` is read as one feature:
//!
//! - Geometry: `Point` / `LineString` / `LinearRing` (as a line) / `Polygon` (`outerBoundaryIs` and
//!   `innerBoundaryIs`) and `MultiGeometry` combining them. `gx:Track` (a line through its
//!   `gx:coord`s) and `gx:MultiTrack` (several lines) are read too
//! - Time: `TimeStamp`'s `when` becomes `timestamp`, `TimeSpan`'s `begin` / `end` become `begin` /
//!   `end`. For `gx:Track`, the first and last `when` become `begin` / `end` (unless a `TimeSpan`
//!   exists)
//! - Attributes: `name`, `description`, `ExtendedData`'s `Data`
//!   (`<Data name="k"><value>v</value></Data>`) and `SchemaData`'s `SimpleData`
//!   (`<SimpleData name="k">v</SimpleData>`). The `Placemark` `id` attribute becomes `id`
//! - The enclosing `Folder` name goes into `folder` (Google My Maps layers are `Folder`s); the
//!   innermost one when nested
//! - Styles (`Style`, `StyleMap`'s `normal`, `Style` inside the `Placemark`) become simplestyle-spec
//!   attributes: `stroke`, `stroke-opacity`, `stroke-width` (`LineStyle`), `fill`, `fill-opacity`
//!   (`PolyStyle`; `fill` 0 gives `fill-opacity: 0`), `marker-color`, `marker-size` (`IconStyle`
//!   color and scale), `icon` (icon URL). KML colors (`aabbggrr`) become `#rrggbb` plus opacity.
//!   Attributes of the same name from `ExtendedData` take precedence. Shared styles are resolved only
//!   if defined before the `Placemark` using them (Google My Maps exports put them all first)
//! - Coordinates are lon,lat(,height). WGS84 only (`crs` cannot be set)

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use quick_xml::events::Event;

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options};

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Placemark being read.
struct Placemark {
    props: Vec<(String, String)>,
    builder: GeomBuilder,
    /// Depth of the open element below the Placemark.
    depth: usize,
    /// Name of the `Data` / `SimpleData` being read.
    data: Option<String>,
    style_url: Option<String>,
    /// Inline `Style`.
    style: Option<Style>,
    /// First and last `when` of `gx:Track`.
    track_time: Option<(String, String)>,
}

/// Style (raw KML values).
#[derive(Debug, Default, Clone)]
struct Style {
    line_color: Option<String>,
    line_width: Option<String>,
    poly_color: Option<String>,
    poly_fill: Option<String>,
    icon_color: Option<String>,
    icon_scale: Option<String>,
    icon_href: Option<String>,
}

impl Style {
    /// Overlays `over` on top of this style.
    fn merged(&self, over: &Style) -> Style {
        let pick = |a: &Option<String>, b: &Option<String>| b.clone().or_else(|| a.clone());
        Style {
            line_color: pick(&self.line_color, &over.line_color),
            line_width: pick(&self.line_width, &over.line_width),
            poly_color: pick(&self.poly_color, &over.poly_color),
            poly_fill: pick(&self.poly_fill, &over.poly_fill),
            icon_color: pick(&self.icon_color, &over.icon_color),
            icon_scale: pick(&self.icon_scale, &over.icon_scale),
            icon_href: pick(&self.icon_href, &over.icon_href),
        }
    }

    /// Adds simplestyle-spec attributes (skipping names that already exist).
    fn push_props(&self, props: &mut Vec<(String, String)>) {
        let mut push = |k: &str, v: String| {
            if !props.iter().any(|(n, _)| n == k) {
                props.push((k.to_string(), v));
            }
        };
        let num = |v: &Option<String>| v.as_deref().and_then(|v| v.trim().parse::<f64>().ok());
        if let Some((c, a)) = self.line_color.as_deref().and_then(kml_color) {
            push("stroke", c);
            if let Some(a) = a {
                push("stroke-opacity", a);
            }
        }
        if let Some(w) = num(&self.line_width) {
            push("stroke-width", w.to_string());
        }
        // fill 0 (no fill) overrides the color's opacity with 0.
        if self.poly_fill.as_deref().map(str::trim) == Some("0") {
            push("fill-opacity", "0".to_string());
        }
        if let Some((c, a)) = self.poly_color.as_deref().and_then(kml_color) {
            push("fill", c);
            if let Some(a) = a {
                push("fill-opacity", a);
            }
        }
        if let Some((c, _)) = self.icon_color.as_deref().and_then(kml_color) {
            push("marker-color", c);
        }
        if let Some(s) = num(&self.icon_scale) {
            // simplestyle sizes are small / medium / large.
            let size = if s < 0.8 {
                "small"
            } else if s > 1.2 {
                "large"
            } else {
                "medium"
            };
            push("marker-size", size.to_string());
        }
        if let Some(h) = self
            .icon_href
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
        {
            push("icon", h.to_string());
        }
    }
}

/// Converts a KML color `aabbggrr` to `#rrggbb` and opacity (None if opaque).
fn kml_color(c: &str) -> Option<(String, Option<String>)> {
    let c = c.trim().trim_start_matches('#');
    if c.len() != 8 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let c = c.to_ascii_lowercase();
    let (a, b, g, r) = (&c[0..2], &c[2..4], &c[4..6], &c[6..8]);
    let alpha = u8::from_str_radix(a, 16).ok()?;
    let opacity = (alpha != 255).then(|| {
        let v = (alpha as f64 / 255.0 * 100.0).round() / 100.0;
        v.to_string()
    });
    Some((format!("#{r}{g}{b}"), opacity))
}

/// `Style` being read.
struct StyleState {
    depth: usize,
    id: Option<String>,
    style: Style,
}

/// `StyleMap` being read: id, key of the current `Pair`, and the `normal` `styleUrl`.
struct StyleMapState {
    depth: usize,
    id: Option<String>,
    key: Option<String>,
    normal: Option<String>,
}

struct Parser {
    /// Open elements (local names).
    stack: Vec<String>,
    /// Names of open `Folder`s (empty until the name element is read).
    folders: Vec<(usize, Option<String>)>,
    placemark: Option<Placemark>,
    row: i64,
    leaf: String,
    /// Shared styles (id -> style) and StyleMaps (id -> `normal` `styleUrl`).
    styles: HashMap<String, Style>,
    style_maps: HashMap<String, String>,
    cur_style: Option<StyleState>,
    cur_map: Option<StyleMapState>,
    /// Count of unreadable coordinates and the first example.
    bad: crate::external::Unreadable,
}

/// Parses longitude and latitude strings.
fn lon_lat(x: &str, y: &str) -> Option<(f64, f64)> {
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

impl Parser {
    fn parent(&self) -> Option<&str> {
        self.stack.iter().rev().nth(1).map(|s| s.as_str())
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)]) {
        let local = local_name(name).to_string();
        self.leaf.clear();
        self.stack.push(local);
        let local = self.stack.last().unwrap().as_str();
        let id = || {
            attrs
                .iter()
                .find(|(k, _)| local_name(k) == "id")
                .map(|(_, v)| v.clone())
        };
        match local {
            "Style" if self.cur_style.is_none() => {
                self.cur_style = Some(StyleState {
                    depth: self.stack.len(),
                    id: id(),
                    style: Style::default(),
                })
            }
            "StyleMap" if self.cur_map.is_none() => {
                self.cur_map = Some(StyleMapState {
                    depth: self.stack.len(),
                    id: id(),
                    key: None,
                    normal: None,
                })
            }
            _ => {}
        }
        match local {
            "Folder" => self.folders.push((self.stack.len(), None)),
            "Placemark" if self.placemark.is_none() => {
                self.row += 1;
                let mut props = Vec::new();
                if let Some((_, id)) = attrs.iter().find(|(k, _)| local_name(k) == "id") {
                    props.push(("id".to_string(), id.clone()));
                }
                if let Some(f) = self.folders.iter().rev().find_map(|(_, n)| n.clone()) {
                    props.push(("folder".to_string(), f));
                }
                self.placemark = Some(Placemark {
                    props,
                    builder: GeomBuilder::new(Crs::Wgs84),
                    depth: self.stack.len(),
                    data: None,
                    style_url: None,
                    style: None,
                    track_time: None,
                });
            }
            _ => {}
        }
        let Some(p) = self.placemark.as_mut() else {
            return;
        };
        match local {
            "Polygon" => p.builder.begin_polygon(),
            "Data" | "SimpleData" => {
                p.data = attrs
                    .iter()
                    .find(|(k, _)| local_name(k) == "name")
                    .map(|(_, v)| v.clone());
            }
            _ => {}
        }
    }

    /// Style for a `styleUrl` (`#id`); for a StyleMap, its `normal` style.
    fn resolve(&self, url: &str) -> Option<&Style> {
        let id = url.trim().strip_prefix('#')?;
        match self.style_maps.get(id) {
            Some(normal) => self.styles.get(normal.trim().strip_prefix('#')?),
            None => self.styles.get(id),
        }
    }

    /// Closes elements inside `Style` and `StyleMap`.
    fn end_style(&mut self, local: &str, parent: Option<&str>, depth: usize, leaf: &str) {
        let in_stack = |kind: &str| self.stack.iter().any(|s| s == kind);
        let icon = in_stack("IconStyle");
        if let Some(cs) = self.cur_style.as_mut() {
            let v = || Some(leaf.trim().to_string());
            let st = &mut cs.style;
            match (local, parent) {
                ("color", Some("LineStyle")) => st.line_color = v(),
                ("color", Some("PolyStyle")) => st.poly_color = v(),
                ("color", Some("IconStyle")) => st.icon_color = v(),
                ("width", Some("LineStyle")) => st.line_width = v(),
                ("fill", Some("PolyStyle")) => st.poly_fill = v(),
                ("scale", Some("IconStyle")) => st.icon_scale = v(),
                ("href", Some("Icon")) if icon => st.icon_href = v(),
                ("Style", _) if depth == cs.depth => {
                    let cs = self.cur_style.take().unwrap();
                    match self.placemark.as_mut() {
                        Some(p) if depth > p.depth => p.style = Some(cs.style),
                        _ => {
                            if let Some(id) = cs.id {
                                self.styles.insert(id, cs.style);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(m) = self.cur_map.as_mut() {
            match (local, parent) {
                ("key", Some("Pair")) => m.key = Some(leaf.trim().to_string()),
                ("styleUrl", Some("Pair")) if m.key.as_deref() == Some("normal") => {
                    m.normal = Some(leaf.trim().to_string())
                }
                ("Pair", _) => m.key = None,
                ("StyleMap", _) if depth == m.depth => {
                    let m = self.cur_map.take().unwrap();
                    if let (Some(id), Some(normal)) = (m.id, m.normal) {
                        self.style_maps.insert(id, normal);
                    }
                }
                _ => {}
            }
        }
    }

    fn text(&mut self, s: &str) {
        self.leaf.push_str(s);
    }

    fn end(&mut self, f: &mut dyn FnMut(ExternalFeature) -> Result<()>) -> Result<()> {
        let leaf = std::mem::take(&mut self.leaf);
        let parent = self.parent().map(str::to_string);
        let Some(local) = self.stack.pop() else {
            bail!("unbalanced XML");
        };
        let depth = self.stack.len() + 1;
        if local == "Folder" {
            self.folders.pop();
        }
        if local == "name"
            && parent.as_deref() == Some("Folder")
            && let Some(last) = self.folders.last_mut()
            && last.0 == depth - 1
        {
            last.1 = Some(leaf.trim().to_string());
        }
        self.end_style(&local, parent.as_deref(), depth, &leaf);
        let Some(p) = self.placemark.as_mut() else {
            return Ok(());
        };
        let in_geometry = |kind: &str| self.stack.iter().any(|s| s == kind);
        match local.as_str() {
            "name" | "description" if depth == p.depth + 1 => {
                p.props.push((local.clone(), leaf.trim().to_string()));
            }
            "value" if parent.as_deref() == Some("Data") => {
                if let Some(k) = &p.data {
                    p.props.push((k.clone(), leaf.trim().to_string()));
                }
            }
            "SimpleData" => {
                if let Some(k) = p.data.take() {
                    p.props.push((k, leaf.trim().to_string()));
                }
            }
            "Data" => p.data = None,
            "when" if parent.as_deref() == Some("TimeStamp") => {
                p.props.push(("timestamp".into(), leaf.trim().to_string()));
            }
            "begin" | "end" if parent.as_deref() == Some("TimeSpan") => {
                p.props.push((local.clone(), leaf.trim().to_string()));
            }
            "when" if parent.as_deref() == Some("Track") => {
                let t = leaf.trim().to_string();
                match &mut p.track_time {
                    Some((_, last)) => *last = t,
                    None => p.track_time = Some((t.clone(), t)),
                }
            }
            // gx:coord is space-separated "lon lat height".
            "coord" if parent.as_deref() == Some("Track") => {
                let mut it = leaf.split_ascii_whitespace();
                match (it.next(), it.next()) {
                    (Some(x), Some(y)) if let Some((x, y)) = lon_lat(x, y) => p.builder.coord(x, y),
                    _ => self
                        .bad
                        .note(|| format!("gx:coord '{}' in placemark #{}", leaf.trim(), self.row)),
                }
            }
            "Track" => p.builder.end_line(),
            "styleUrl" if depth == p.depth + 1 => p.style_url = Some(leaf.trim().to_string()),
            "coordinates" => {
                if in_geometry("Track") || in_geometry("MultiTrack") {
                    return Ok(());
                }
                for tuple in leaf.split_ascii_whitespace() {
                    let mut it = tuple.split(',');
                    match (it.next(), it.next()) {
                        (Some(x), Some(y)) if let Some((x, y)) = lon_lat(x, y) => {
                            p.builder.coord(x, y)
                        }
                        _ => self
                            .bad
                            .note(|| format!("coordinates '{tuple}' in placemark #{}", self.row)),
                    }
                }
                match parent.as_deref() {
                    Some("Point") => p.builder.end_points(),
                    Some("LineString" | "LinearRing") => p.builder.end_line(),
                    _ => {}
                }
            }
            "Polygon" => p.builder.end_polygon(),
            "Placemark" if depth == p.depth => {
                let mut p = self.placemark.take().unwrap();
                if let Some((begin, end)) = p.track_time.take()
                    && !p.props.iter().any(|(k, _)| k == "begin" || k == "end")
                {
                    p.props.push(("begin".into(), begin));
                    p.props.push(("end".into(), end));
                }
                let shared = p.style_url.as_deref().and_then(|u| self.resolve(u));
                let style = match (shared, &p.style) {
                    (Some(a), Some(b)) => Some(a.merged(b)),
                    (Some(a), None) => Some(a.clone()),
                    (None, b) => b.clone(),
                };
                if let Some(s) = style {
                    s.push_props(&mut p.props);
                }
                f(ExternalFeature {
                    id: self.row,
                    props: p.props,
                    text: Vec::new(),
                    geoms: p.builder.finish(),
                })
                .with_context(|| format!("placemark #{}", self.row))?;
            }
            _ => {}
        }
        Ok(())
    }
}

pub(crate) fn entity(name: &str) -> Option<Cow<'static, str>> {
    Some(Cow::Borrowed(match name {
        "lt" => "<",
        "gt" => ">",
        "amp" => "&",
        "apos" => "'",
        "quot" => "\"",
        _ => return None,
    }))
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    if options.crs.is_some_and(|c| c != Crs::Wgs84) {
        bail!("KML is always longitude/latitude (WGS84)");
    }
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut decoding = quick_xml::encoding::DecodingReader::new(std::io::BufReader::new(file));
    if let Some(e) = options.encoding {
        decoding.set_encoding(e);
    }
    let mut reader = quick_xml::Reader::from_reader(decoding);
    let mut p = Parser {
        stack: Vec::new(),
        folders: Vec::new(),
        placemark: None,
        row: 0,
        leaf: String::new(),
        styles: HashMap::new(),
        style_maps: HashMap::new(),
        cur_style: None,
        cur_map: None,
        bad: crate::external::Unreadable::default(),
    };
    let mut buf = Vec::new();
    loop {
        let at = reader.buffer_position();
        let event = reader
            .read_event_into(&mut buf)
            .with_context(|| format!("XML error at byte {at}"))?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let attrs: Vec<(String, String)> = e
                    .attributes()
                    .filter_map(|a| a.ok())
                    .map(|a| (a.key.as_ref().to_string(), a.value.into_owned()))
                    .collect();
                let name = e.name().as_ref().to_string();
                p.start(&name, &attrs);
                if matches!(event, Event::Empty(_)) {
                    p.end(f)?;
                }
            }
            Event::End(_) => p.end(f)?,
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
        &p.stack.iter().map(String::as_str).collect::<Vec<_>>(),
    ) {
        log::warn!("{m}");
    }
    p.bad.warn(path, "coordinates");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_str(xml: &str) -> Vec<ExternalFeature> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.kml");
        std::fs::write(&p, xml).unwrap();
        let mut out = Vec::new();
        read(&p, &Options::default(), &mut |mut f| {
            f.props.sort();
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

    #[test]
    fn placemarks() {
        let xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2" xmlns:gx="http://www.google.com/kml/ext/2.2">
<Document><name>マイマップ</name>
<Folder><name>駅</name>
  <Placemark id="p1"><name>札幌駅</name><description><![CDATA[<b>JR</b> &amp; 地下鉄]]></description>
    <ExtendedData><Data name="lines"><displayName>路線</displayName><value>4</value></Data></ExtendedData>
    <Point><coordinates>141.3508,43.0686,0</coordinates></Point></Placemark>
  <Folder><name>地下鉄</name>
    <Placemark><name>大通 &amp; 公園</name><Point><coordinates> 141.3545,43.0607 </coordinates></Point></Placemark>
  </Folder>
  <Placemark><name>あと</name><Point><coordinates>141.0,43.0</coordinates></Point></Placemark>
</Folder>
<Placemark><name>道</name>
  <ExtendedData><SchemaData schemaUrl="#s"><SimpleData name="kind">road</SimpleData></SchemaData></ExtendedData>
  <LineString><tessellate>1</tessellate><coordinates>
    141.0,43.0,0 141.1,43.0,0
    141.1,43.1,0
  </coordinates></LineString></Placemark>
<Placemark><name>池</name><MultiGeometry>
  <Polygon><outerBoundaryIs><LinearRing><coordinates>141,43 141.1,43 141.1,43.1 141,43.1 141,43</coordinates></LinearRing></outerBoundaryIs>
    <innerBoundaryIs><LinearRing><coordinates>141.02,43.02 141.03,43.02 141.03,43.03 141.02,43.02</coordinates></LinearRing></innerBoundaryIs></Polygon>
  <Point><coordinates>141.05,43.05</coordinates></Point>
</MultiGeometry></Placemark>
<Placemark><name>軌跡</name><gx:Track>
  <when>2026-05-01T09:00:00Z</when><when>2026-05-01T09:01:00Z</when><when>2026-05-01T09:02:00Z</when>
  <gx:coord>141 43 0</gx:coord><gx:coord>141.001 43.001 5</gx:coord><gx:coord>141.002 43.001 8</gx:coord>
</gx:Track></Placemark>
<Placemark><TimeSpan><begin>2026-05-02</begin></TimeSpan><gx:MultiTrack>
  <gx:Track><when>2026-05-02T10:00:00Z</when><gx:coord>140 42 0</gx:coord><gx:coord>140.1 42 0</gx:coord></gx:Track>
  <gx:Track><gx:coord>140.2 42 0</gx:coord><gx:coord>140.3 42 0</gx:coord></gx:Track>
  <gx:Track><gx:coord>140.4 42 0</gx:coord></gx:Track>
</gx:MultiTrack></Placemark>
<Placemark><TimeStamp><when>2026-05-03</when></TimeStamp><Point><coordinates>140,42</coordinates></Point></Placemark>
</Document></kml>"##;
        let fs = read_str(xml);
        assert_eq!(fs.len(), 8);
        let f = &fs[0];
        assert_eq!(f.id, 1);
        assert_eq!(prop(f, "id"), Some("p1"));
        assert_eq!(prop(f, "name"), Some("札幌駅"));
        assert_eq!(prop(f, "description"), Some("<b>JR</b> &amp; 地下鉄"));
        assert_eq!(prop(f, "lines"), Some("4"));
        assert_eq!(prop(f, "folder"), Some("駅"));
        assert_eq!(f.geoms.points, vec![ll(141.3508, 43.0686)]);
        assert_eq!(prop(&fs[1], "name"), Some("大通 & 公園"));
        assert_eq!(prop(&fs[1], "folder"), Some("地下鉄"));
        assert_eq!(fs[1].geoms.points, vec![ll(141.3545, 43.0607)]);
        // After leaving a nested Folder, the outer Folder applies.
        assert_eq!(prop(&fs[2], "folder"), Some("駅"));
        let road = &fs[3];
        assert_eq!(prop(road, "folder"), None);
        assert_eq!(prop(road, "kind"), Some("road"));
        assert_eq!(road.geoms.lines.len(), 1);
        assert_eq!(road.geoms.lines[0].len(), 3);
        let pond = &fs[4];
        assert_eq!(pond.geoms.polygons.len(), 1);
        assert_eq!(pond.geoms.polygons[0].len(), 2);
        // Inner rings are closed too.
        assert_eq!(pond.geoms.polygons[0][1].len(), 4);
        assert_eq!(pond.geoms.points, vec![ll(141.05, 43.05)]);
        let track = &fs[5];
        assert!(track.geoms.points.is_empty());
        assert_eq!(track.geoms.lines.len(), 1);
        assert_eq!(track.geoms.lines[0].len(), 3);
        assert_eq!(track.geoms.lines[0][0], ll(141.0, 43.0));
        assert_eq!(prop(track, "begin"), Some("2026-05-01T09:00:00Z"));
        assert_eq!(prop(track, "end"), Some("2026-05-01T09:02:00Z"));
        // MultiTrack yields several lines (single-point Tracks are dropped); TimeSpan takes
        // precedence.
        let multi = &fs[6];
        assert_eq!(multi.geoms.lines.len(), 2);
        assert_eq!(prop(multi, "begin"), Some("2026-05-02"));
        assert_eq!(prop(multi, "end"), None);
        assert_eq!(prop(&fs[7], "timestamp"), Some("2026-05-03"));
    }

    #[test]
    fn styles() {
        // Shape of a Google My Maps export: Style and StyleMap first, Placemarks refer via styleUrl.
        let xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<kml xmlns="http://www.opengis.net/kml/2.2"><Document>
<Style id="icon-1899-0288D1-normal"><IconStyle><color>ffd18802</color><scale>1</scale>
<Icon><href>https://www.gstatic.com/mapspro/images/stock/503-wht-blank_maps.png</href></Icon></IconStyle>
<LabelStyle><color>00ffffff</color></LabelStyle></Style>
<Style id="icon-1899-0288D1-highlight"><IconStyle><color>ff0000ff</color><scale>1.5</scale></IconStyle></Style>
<StyleMap id="icon-1899-0288D1"><Pair><key>normal</key><styleUrl>#icon-1899-0288D1-normal</styleUrl></Pair>
<Pair><key>highlight</key><styleUrl>#icon-1899-0288D1-highlight</styleUrl></Pair></StyleMap>
<Style id="poly"><LineStyle><color>ff0000ff</color><width>2.5</width></LineStyle>
<PolyStyle><color>4d00ff00</color><fill>1</fill></PolyStyle></Style>
<Folder><name>レイヤ</name>
<Placemark><name>点</name><styleUrl>#icon-1899-0288D1</styleUrl><Point><coordinates>139,35</coordinates></Point></Placemark>
<Placemark><name>面</name><styleUrl>#poly</styleUrl>
<Style><PolyStyle><fill>0</fill></PolyStyle></Style>
<ExtendedData><Data name="stroke"><value>#123456</value></Data></ExtendedData>
<Polygon><outerBoundaryIs><LinearRing><coordinates>139,35 139.1,35 139.1,35.1 139,35</coordinates></LinearRing></outerBoundaryIs></Polygon></Placemark>
<Placemark><name>なし</name><styleUrl>#missing</styleUrl><Point><coordinates>139,35</coordinates></Point></Placemark>
<Placemark><name>線</name><styleUrl>#poly</styleUrl><LineString><coordinates>139,35 139.1,35</coordinates></LineString></Placemark>
</Folder></Document></kml>"##;
        let got = read_str(xml);
        assert_eq!(got.len(), 4);
        assert_eq!(prop(&got[3], "stroke"), Some("#ff0000"));
        assert_eq!(prop(&got[3], "stroke-opacity"), None);
        assert_eq!(prop(&got[3], "fill-opacity"), Some("0.3"));
        let pt = &got[0];
        assert_eq!(prop(pt, "marker-color"), Some("#0288d1"));
        assert_eq!(prop(pt, "marker-size"), Some("medium"));
        assert_eq!(
            prop(pt, "icon"),
            Some("https://www.gstatic.com/mapspro/images/stock/503-wht-blank_maps.png")
        );
        assert_eq!(prop(pt, "folder"), Some("レイヤ"));
        let poly = &got[1];
        // The same-named attribute from ExtendedData wins.
        assert_eq!(prop(poly, "stroke"), Some("#123456"));
        assert_eq!(prop(poly, "stroke-width"), Some("2.5"));
        assert_eq!(prop(poly, "fill"), Some("#00ff00"));
        // The inline Style's fill 0 (no fill) wins over the shared style's color opacity (0.3).
        assert_eq!(prop(poly, "fill-opacity"), Some("0"));
        assert_eq!(prop(&got[2], "marker-color"), None);
        assert_eq!(kml_color("ff0000ff"), Some(("#ff0000".into(), None)));
        assert_eq!(kml_color("nothex00"), None);
    }

    #[test]
    fn bad_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.kml");
        std::fs::write(
            &p,
            "<kml><Placemark><Point><coordinates>141</coordinates></Point></Placemark></kml>",
        )
        .unwrap();
        let mut got = Vec::new();
        read(&p, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        assert!(got[0].geoms.points.is_empty());
        // Only unreadable coordinates are skipped; the rest form the line.
        let got = read_str(
            "<kml><Placemark><LineString><coordinates>141,43 x,43 141.1 141.2,43.2,10</coordinates></LineString></Placemark>\
             <Placemark xmlns:gx=\"http://www.google.com/kml/ext/2.2\"><gx:Track><gx:coord>141 43 0</gx:coord><gx:coord></gx:coord><gx:coord>141.1 43.1 0</gx:coord></gx:Track></Placemark></kml>",
        );
        assert_eq!(
            got[0].geoms.lines,
            vec![vec![ll(141.0, 43.0), ll(141.2, 43.2)]]
        );
        assert_eq!(
            got[1].geoms.lines,
            vec![vec![ll(141.0, 43.0), ll(141.1, 43.1)]]
        );
    }
}
