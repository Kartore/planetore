//! GPX (GPS log) reader.
//!
//! - `wpt` (waypoint) becomes a point, `rte` (route) a line through its `rtept`s, and `trk` (track)
//!   one line per `trkseg` (a track is one feature with multiple lines)
//! - Attributes are the direct child values of `wpt` / `rte` / `trk` (`name`, `desc`, `cmt`, `type`,
//!   `ele`, `time`, `sym`, ...) plus the element kind (`gpx`: `wpt` / `rte` / `trk`). `link` uses its
//!   `href` as value. `extensions` is ignored
//! - For `rte` / `trk`, the first and last point `time` become `begin` / `end`
//! - WGS84 only (`crs` cannot be set)

use std::path::Path;

use anyhow::{Context, Result, bail};
use quick_xml::events::Event;

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options};

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Item being read.
struct Item {
    props: Vec<(String, String)>,
    builder: GeomBuilder,
    /// Depth of the `wpt` / `rte` / `trk` element.
    depth: usize,
    /// First and last point `time`.
    times: Option<(String, String)>,
}

struct Parser {
    stack: Vec<String>,
    item: Option<Item>,
    row: i64,
    leaf: String,
    /// Count of unreadable points and the first example.
    bad: crate::external::Unreadable,
}

fn coord(attrs: &[(String, String)], row: i64) -> Result<(f64, f64)> {
    let get = |k: &str| {
        attrs
            .iter()
            .find(|(n, _)| local_name(n) == k)
            .map(|(_, v)| v.trim())
    };
    let (Some(lat), Some(lon)) = (get("lat"), get("lon")) else {
        bail!("item #{row}: a point without lat / lon");
    };
    Ok((
        lon.parse()
            .with_context(|| format!("item #{row}: bad longitude '{lon}'"))?,
        lat.parse()
            .with_context(|| format!("item #{row}: bad latitude '{lat}'"))?,
    ))
}

impl Parser {
    /// Point coordinates. Unreadable points are counted and skipped rather than failing the whole
    /// file.
    fn point(&mut self, attrs: &[(String, String)]) -> Option<(f64, f64)> {
        match coord(attrs, self.row) {
            Ok(c) => Some(c),
            Err(e) => {
                self.bad.note(|| format!("{e:#}"));
                None
            }
        }
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)]) -> Result<()> {
        self.leaf.clear();
        self.stack.push(local_name(name).to_string());
        let depth = self.stack.len();
        let local = self.stack.last().unwrap().as_str();
        if self.item.is_none() {
            if matches!(local, "wpt" | "rte" | "trk") {
                self.row += 1;
                let local = local.to_string();
                let mut builder = GeomBuilder::new(Crs::Wgs84);
                if local == "wpt"
                    && let Some((x, y)) = self.point(attrs)
                {
                    builder.coord(x, y);
                    builder.end_points();
                }
                self.item = Some(Item {
                    props: vec![("gpx".to_string(), local)],
                    builder,
                    depth,
                    times: None,
                });
            }
            return Ok(());
        }
        if matches!(local, "rtept" | "trkpt") {
            if let Some((x, y)) = self.point(attrs) {
                self.item.as_mut().unwrap().builder.coord(x, y);
            }
            return Ok(());
        }
        let item = self.item.as_mut().unwrap();
        match local {
            "link" if depth == item.depth + 1 => {
                if let Some((_, href)) = attrs.iter().find(|(k, _)| local_name(k) == "href") {
                    item.props.push(("link".to_string(), href.clone()));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn text(&mut self, s: &str) {
        self.leaf.push_str(s);
    }

    fn end(&mut self, f: &mut dyn FnMut(ExternalFeature) -> Result<()>) -> Result<()> {
        let leaf = std::mem::take(&mut self.leaf);
        let Some(local) = self.stack.pop() else {
            bail!("unbalanced XML");
        };
        let depth = self.stack.len() + 1;
        let Some(item) = self.item.as_mut() else {
            return Ok(());
        };
        if depth == item.depth {
            let mut item = self.item.take().unwrap();
            if local == "rte" {
                item.builder.end_line();
            }
            if let Some((begin, end)) = item.times.take() {
                item.props.push(("begin".into(), begin));
                item.props.push(("end".into(), end));
            }
            f(ExternalFeature {
                id: self.row,
                props: item.props,
                text: Vec::new(),
                geoms: item.builder.finish(),
            })
            .with_context(|| format!("item #{}", self.row))?;
            return Ok(());
        }
        let parent = self.stack.last().map(String::as_str);
        match local.as_str() {
            "trkseg" => item.builder.end_line(),
            "time" if matches!(parent, Some("rtept" | "trkpt")) => {
                let t = leaf.trim().to_string();
                if !t.is_empty() {
                    match &mut item.times {
                        Some((_, last)) => *last = t,
                        None => item.times = Some((t.clone(), t)),
                    }
                }
            }
            "rtept" | "trkpt" | "extensions" | "link" => {}
            _ if depth == item.depth + 1 => {
                let v = leaf.trim();
                if !v.is_empty() {
                    item.props.push((local, v.to_string()));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    if options.crs.is_some_and(|c| c != Crs::Wgs84) {
        bail!("GPX is always longitude/latitude (WGS84)");
    }
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let decoding = quick_xml::encoding::DecodingReader::new(std::io::BufReader::new(file));
    let mut reader = quick_xml::Reader::from_reader(decoding);
    let mut p = Parser {
        stack: Vec::new(),
        item: None,
        row: 0,
        leaf: String::new(),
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
                let mut attrs = Vec::new();
                for a in e.attributes() {
                    let a = a.with_context(|| format!("XML error at byte {at}"))?;
                    let v = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .with_context(|| format!("XML error at byte {at}"))?;
                    attrs.push((a.key.as_ref().to_string(), v.into_owned()));
                }
                p.start(e.name().as_ref(), &attrs)?;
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
                } else if let Some(s) = crate::kml::entity(&r.xml10_content()) {
                    p.text(&s);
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
    p.bad.warn(path, "points");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn waypoints_routes_tracks() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1">
  <metadata><name>山行</name><time>2024-05-01T00:00:00Z</time></metadata>
  <wpt lat="43.0686" lon="141.3508"><ele>20</ele><name>札幌駅 &amp; 前</name>
    <link href="https://example.com/"><text>site</text></link><sym>Flag</sym>
    <extensions><foo>bar</foo></extensions></wpt>
  <rte><name>ルート</name><rtept lat="43.0" lon="141.0"><name>a</name></rtept><rtept lat="43.1" lon="141.1"/></rte>
  <trk><name>軌跡</name><type>hiking</type>
    <trkseg><trkpt lat="43.0" lon="141.0"><ele>1</ele><time>2024-05-01T00:00:00Z</time></trkpt>
      <trkpt lat="43.0" lon="141.1"><time>2024-05-01T00:05:00Z</time></trkpt></trkseg>
    <trkseg><trkpt lat="43.2" lon="141.0"><time>2024-05-01T01:00:00Z</time></trkpt><trkpt lat="43.2" lon="141.1"/><trkpt lat="43.3" lon="141.1"/></trkseg>
  </trk>
</gpx>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.gpx");
        std::fs::write(&path, xml).unwrap();
        let mut fs = Vec::new();
        read(&path, &Options::default(), &mut |f| {
            fs.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs.len(), 3);
        let w = &fs[0];
        assert_eq!(prop(w, "gpx"), Some("wpt"));
        assert_eq!(prop(w, "name"), Some("札幌駅 & 前"));
        assert_eq!(prop(w, "ele"), Some("20"));
        assert_eq!(prop(w, "sym"), Some("Flag"));
        assert_eq!(prop(w, "link"), Some("https://example.com/"));
        assert_eq!(prop(w, "foo"), None);
        assert_eq!(w.geoms.points, vec![ll(141.3508, 43.0686)]);
        let r = &fs[1];
        assert_eq!(prop(r, "gpx"), Some("rte"));
        assert_eq!(prop(r, "name"), Some("ルート"));
        assert_eq!(r.geoms.lines, vec![vec![ll(141.0, 43.0), ll(141.1, 43.1)]]);
        let t = &fs[2];
        assert_eq!(prop(t, "gpx"), Some("trk"));
        assert_eq!(prop(t, "type"), Some("hiking"));
        assert_eq!(t.geoms.lines.len(), 2);
        assert_eq!(t.geoms.lines[1].len(), 3);
        assert_eq!(t.id, 3);
        assert_eq!(prop(t, "begin"), Some("2024-05-01T00:00:00Z"));
        assert_eq!(prop(t, "end"), Some("2024-05-01T01:00:00Z"));
        assert_eq!(prop(r, "begin"), None);
    }

    #[test]
    fn unreadable_points_are_left_out() {
        let xml = r#"<gpx version="1.1">
  <wpt lon="141.0"><name>緯度なし</name></wpt>
  <wpt lat="43.0" lon="東経141度"><name>数でない</name></wpt>
  <trk><trkseg><trkpt lat="43.0" lon="141.0"/><trkpt lat="x" lon="141.1"/><trkpt lat="43.2" lon="141.2"/></trkseg></trk>
</gpx>"#;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.gpx");
        std::fs::write(&path, xml).unwrap();
        let mut fs = Vec::new();
        read(&path, &Options::default(), &mut |f| {
            fs.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs.len(), 3);
        assert_eq!(prop(&fs[0], "name"), Some("緯度なし"));
        assert!(fs[0].geoms.points.is_empty());
        assert!(fs[1].geoms.points.is_empty());
        assert_eq!(
            fs[2].geoms.lines,
            vec![vec![ll(141.0, 43.0), ll(141.2, 43.2)]]
        );
    }
}
