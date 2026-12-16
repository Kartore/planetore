//! `planetore serve`: a small HTTP server for viewing the output locally in a browser (MapLibre).
//!
//! - `/` viewer (loads MapLibre GL JS from a CDN)
//! - `/style.json` style. Without `--style`, an auto-generated fill/line/point style with one
//!   color per layer; with it, that style's vector sources are pointed at this server's TileJSON
//! - `/tiles.json` TileJSON 3.0.0
//! - `/tiles/{z}/{x}/{y}.pbf` tiles (`.mlt` for MLT), sent gzipped with `Content-Encoding: gzip`,
//!   or decompressed if `Accept-Encoding` does not accept gzip
//! - `/version` version (mtime) of the open file; the viewer polls it every second and reloads
//!   tiles when it changes
//! - `/info` name of the open file, and whether there is a file to compare
//! - `--compare` serves a second file under `/b/`; the viewer shows the two maps side by side with
//!   synchronized movement (to compare before and after a schema change)
//!
//! When the file is rebuilt (its mtime changes) it is reopened on the next request, and the viewer
//! switches to the new tiles (meant for use with `build --watch`). For local checks only, not a
//! public server (one thread per connection, no Keep-Alive).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use planetore_core::TileCoord;
use planetore_core::mbtiles;
use planetore_core::pmtiles::{COMPRESSION_GZIP, Header, PmtilesReader, TileType};

use crate::remote::RemotePmtiles;
use serde_json::{Value as J, json};

const INDEX_HTML: &str = include_str!("serve.html");

/// Limit on the request line plus headers; beyond it reading stops and 431 is returned
const MAX_HEAD: u64 = 64 * 1024;
/// Time allowed to read a request (so silent connections do not hold threads forever)
const READ_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Options {
    pub file: PathBuf,
    pub bind: String,
    pub port: u16,
    pub style: Option<PathBuf>,
    /// Vector sources of `style` to point at this server (all if empty)
    pub style_sources: Vec<String>,
    /// File to compare side by side (served under `/b/`)
    pub compare: Option<PathBuf>,
}

/// Tileset being served: a local file, or an `https://...` PMTiles read by range per tile
enum Reader {
    Mapped(PmtilesReader),
    Ranged(Box<RemotePmtiles>),
}

impl Reader {
    fn open(path: &Path) -> Result<Self> {
        Ok(match path.to_str().filter(|s| crate::download::is_url(s)) {
            Some(url) => Reader::Ranged(Box::new(RemotePmtiles::open(url)?)),
            // Read local PMTiles without mmap, so rewriting the file while serving cannot SIGBUS
            None if path.is_file() && !mbtiles::is_mbtiles(path)? => {
                Reader::Ranged(Box::new(RemotePmtiles::open_file(path)?))
            }
            // MBTiles and directories are converted to a temporary PMTiles (our own file, so mmap
            // is safe)
            None => Reader::Mapped(mbtiles::open_as_pmtiles(path)?),
        })
    }

    fn header(&self) -> &Header {
        match self {
            Reader::Mapped(r) => &r.header,
            Reader::Ranged(r) => &r.header,
        }
    }

    fn metadata(&self) -> Result<J> {
        match self {
            Reader::Mapped(r) => r.metadata(),
            Reader::Ranged(r) => r.metadata(),
        }
    }

    /// Tile as stored (compressed with the header's `tile_compression`)
    fn raw_tile(&self, t: TileCoord) -> Result<Option<Vec<u8>>> {
        match self {
            Reader::Mapped(r) => r
                .find_entry(t.tile_id())?
                .map(|e| r.entry_data(&e).map(<[u8]>::to_vec))
                .transpose(),
            Reader::Ranged(r) => r.raw_tile(t),
        }
    }
}

/// Open file and its mtime at open (URLs have no mtime and are never reopened)
struct Tiles {
    path: PathBuf,
    opened: Mutex<(Option<SystemTime>, Arc<Reader>)>,
}

impl Tiles {
    fn open(path: &Path) -> Result<Self> {
        let mtime = modified(path);
        let r = Reader::open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            opened: Mutex::new((mtime, Arc::new(r))),
        })
    }

    /// Current contents; reopened if the file's mtime changed (keeps the old one on failure)
    fn current(&self) -> Arc<Reader> {
        self.current_with_version().1
    }

    /// Current contents and their version (mtime at open, as a nanosecond string)
    fn current_with_version(&self) -> (String, Arc<Reader>) {
        let mut g = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let now = modified(&self.path);
        if now.is_some() && now != g.0 {
            match Reader::open(&self.path) {
                Ok(r) => {
                    eprintln!("reopened {}", self.path.display());
                    *g = (now, Arc::new(r));
                }
                Err(e) => eprintln!("reopen {}: {e:#}", self.path.display()),
            }
        }
        let version =
            g.0.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
        (version.to_string(), g.1.clone())
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn run(opts: Options) -> Result<()> {
    let mut sets = vec![Tiles::open(&opts.file)?];
    if let Some(b) = &opts.compare {
        sets.push(Tiles::open(b)?);
    }
    let tiles = Arc::new(sets);
    let style = match &opts.style {
        Some(p) => {
            let text = crate::download::read_text(p)?;
            let v: J = serde_json::from_str(&text)
                .with_context(|| format!("parse {}", crate::download::shown_path(p)))?;
            let vector: Vec<&String> = v
                .get("sources")
                .and_then(J::as_object)
                .map(|s| {
                    s.iter()
                        .filter(|(_, s)| s.get("type").and_then(J::as_str) == Some("vector"))
                        .map(|(k, _)| k)
                        .collect()
                })
                .unwrap_or_default();
            for name in &opts.style_sources {
                anyhow::ensure!(
                    vector.contains(&name),
                    "no vector source {name} in {} (vector sources: {vector:?})",
                    crate::download::shown_path(p)
                );
            }
            Some(Arc::new((v, opts.style_sources.clone())))
        }
        None => None,
    };
    let listener = TcpListener::bind((opts.bind.as_str(), opts.port))
        .with_context(|| format!("bind {}:{}", opts.bind, opts.port))?;
    let addr = listener.local_addr()?;
    match &opts.compare {
        Some(b) => println!(
            "serving {} and {} at http://{addr}/",
            crate::download::shown_path(&opts.file),
            crate::download::shown_path(b)
        ),
        None => println!(
            "serving {} at http://{addr}/",
            crate::download::shown_path(&opts.file)
        ),
    }
    std::io::stdout().flush()?;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let (tiles, style) = (tiles.clone(), style.clone());
        std::thread::spawn(move || {
            if let Err(e) = handle(stream, &tiles, style.as_deref()) {
                eprintln!("request: {e:#}");
            }
        });
    }
    Ok(())
}

struct Response {
    status: &'static str,
    content_type: &'static str,
    gzip: bool,
    /// Body is gzip and the response depends on Accept-Encoding (adds `Vary: Accept-Encoding`)
    compressible: bool,
    body: Vec<u8>,
    /// Tile with a versioned URL (`?v=`); its content never changes for that version, so the
    /// browser may cache it
    immutable: bool,
}

impl Response {
    fn json(v: &J) -> Self {
        Self {
            status: "200 OK",
            content_type: "application/json",
            gzip: false,
            compressible: false,
            body: serde_json::to_vec(v).unwrap(),
            immutable: false,
        }
    }

    fn empty(status: &'static str) -> Self {
        Self {
            status,
            content_type: "text/plain",
            gzip: false,
            compressible: false,
            body: Vec::new(),
            immutable: false,
        }
    }
}

fn handle(stream: TcpStream, tiles: &[Tiles], style: Option<&(J, Vec<String>)>) -> Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?.take(MAX_HEAD));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut complete = line.ends_with('\n');
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    let mut host = None;
    let mut accepts_gzip = false;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || !h.ends_with('\n') {
            complete = false;
            break;
        }
        if h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let k = k.trim();
            if k.eq_ignore_ascii_case("host") {
                host = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("accept-encoding") {
                accepts_gzip |= accepts(v, "gzip");
            }
        }
    }
    let origin = format!(
        "http://{}",
        host.unwrap_or_else(|| stream
            .local_addr()
            .map(|a| a.to_string())
            .unwrap_or_default())
    );
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let versioned = target
        .split_once('?')
        .is_some_and(|(_, q)| q.split('&').any(|kv| kv.starts_with("v=")));
    let res = if !complete {
        // Request cut off at the limit (or closed midway)
        Response::empty("431 Request Header Fields Too Large")
    } else if method == "OPTIONS" {
        // CORS preflight (e.g. pages that add headers via transformRequest)
        Response::empty("204 No Content")
    } else if method != "GET" && method != "HEAD" {
        Response::empty("405 Method Not Allowed")
    } else {
        let mut res = match route(path, &origin, tiles, style) {
            Ok(res) => res,
            Err(e) => {
                // E.g. an unreadable file: answer 500 with the reason instead of dropping the
                // connection
                eprintln!("{path}: {e:#}");
                Response {
                    status: "500 Internal Server Error",
                    body: format!("{e:#}\n").into_bytes(),
                    ..Response::empty("")
                }
            }
        };
        // A rebuild changes the version and thus the URL, so versioned tiles may be cached
        res.immutable &= versioned;
        // Decompress for clients that do not accept gzip (e.g. curl without Accept-Encoding)
        if res.gzip && !accepts_gzip {
            res.body = planetore_core::pmtiles::gunzip(&res.body)?;
            res.gzip = false;
        }
        res
    };
    let mut out = stream;
    write!(
        out,
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nCache-Control: {}\r\nConnection: close\r\n",
        res.status,
        res.content_type,
        res.body.len(),
        if res.immutable {
            "public, max-age=86400, immutable"
        } else {
            "no-cache"
        }
    )?;
    if method == "OPTIONS" {
        write!(
            out,
            "Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
             Access-Control-Allow-Headers: *\r\nAccess-Control-Max-Age: 86400\r\n"
        )?;
    } else if res.status.starts_with("405") {
        write!(out, "Allow: GET, HEAD, OPTIONS\r\n")?;
    }
    if res.gzip {
        write!(out, "Content-Encoding: gzip\r\n")?;
    }
    if res.compressible {
        write!(out, "Vary: Accept-Encoding\r\n")?;
    }
    write!(out, "\r\n")?;
    if method != "HEAD" {
        out.write_all(&res.body)?;
    }
    out.flush()?;
    if !complete {
        // Closing with unread input sends RST, and the peer may lose the response. Shut down
        // the write side first, then drain a little of the rest.
        out.shutdown(std::net::Shutdown::Write)?;
        out.set_read_timeout(Some(Duration::from_secs(1)))?;
        let _ = std::io::copy(&mut out.take(1 << 20), &mut std::io::sink());
    }
    Ok(())
}

fn route(
    path: &str,
    origin: &str,
    sets: &[Tiles],
    style: Option<&(J, Vec<String>)>,
) -> Result<Response> {
    // `/b/...` is the comparison file
    let (prefix, path) = match path.strip_prefix("/b/") {
        Some(rest) => ("/b", format!("/{rest}")),
        None => ("", path.to_string()),
    };
    let Some(tiles) = sets.get(usize::from(!prefix.is_empty())) else {
        return Ok(Response::empty("404 Not Found"));
    };
    let base = format!("{origin}{prefix}");
    Ok(match path.as_str() {
        "/" | "/index.html" if prefix.is_empty() => Response {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            gzip: false,
            compressible: false,
            body: INDEX_HTML.as_bytes().to_vec(),
            immutable: false,
        },
        "/info" if prefix.is_empty() => {
            let name = |t: &Tiles| {
                let shown = PathBuf::from(crate::download::shown_path(&t.path));
                shown.file_name().map_or_else(
                    || shown.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                )
            };
            Response::json(&json!({
                "files": sets.iter().map(name).collect::<Vec<_>>(),
                "compare": sets.len() > 1,
            }))
        }
        "/tiles.json" => {
            let (version, r) = tiles.current_with_version();
            Response::json(&tilejson(&r, &base, &version)?)
        }
        "/version" => Response::json(&json!({"version": tiles.current_with_version().0})),
        "/style.json" => {
            let tj = format!("{base}/tiles.json");
            let current = tiles.current();
            Response::json(&match style {
                Some((s, names)) => point_sources_here(s, names, &tj, tile_type(&current)),
                None => auto_style(&current, &tj)?,
            })
        }
        p => match parse_tile_path(p) {
            Some(t) => tile(&tiles.current(), t)?,
            None => Response::empty("404 Not Found"),
        },
    })
}

/// Tile format (from the header; MVT if unknown)
fn tile_type(r: &Reader) -> TileType {
    TileType::from_header(r.header().tile_type).unwrap_or_default()
}

/// Whether an Accept-Encoding value accepts this coding (`q=0` does not, `*` accepts all)
fn accepts(value: &str, coding: &str) -> bool {
    value.split(',').any(|item| {
        let mut parts = item.split(';');
        let name = parts.next().unwrap_or("").trim();
        let refused = parts.any(|p| {
            p.trim()
                .strip_prefix("q=")
                .and_then(|q| q.trim().parse::<f64>().ok())
                .is_some_and(|q| q <= 0.0)
        });
        (name.eq_ignore_ascii_case(coding) || name == "*") && !refused
    })
}

/// `/tiles/{z}/{x}/{y}.pbf` (also `.mvt`, and `.mlt` for MLT)
fn parse_tile_path(path: &str) -> Option<TileCoord> {
    let rest = path.strip_prefix("/tiles/")?;
    let rest = rest
        .strip_suffix(".pbf")
        .or_else(|| rest.strip_suffix(".mvt"))
        .or_else(|| rest.strip_suffix(".mlt"))?;
    let mut it = rest.split('/');
    let z: u8 = it.next()?.parse().ok()?;
    let x: u32 = it.next()?.parse().ok()?;
    let y: u32 = it.next()?.parse().ok()?;
    (it.next().is_none() && z <= 30 && (x as u64) < (1u64 << z) && (y as u64) < (1u64 << z))
        .then_some(TileCoord { z, x, y })
}

fn tile(r: &Reader, t: TileCoord) -> Result<Response> {
    let Some(body) = r.raw_tile(t)? else {
        // MapLibre treats 204 as an empty tile
        return Ok(Response {
            immutable: true,
            ..Response::empty("204 No Content")
        });
    };
    Ok(Response {
        status: "200 OK",
        content_type: match tile_type(r) {
            TileType::Mvt => "application/vnd.mapbox-vector-tile",
            TileType::Mlt => "application/vnd.maplibre-vector-tile",
        },
        gzip: r.header().tile_compression == COMPRESSION_GZIP,
        compressible: r.header().tile_compression == COMPRESSION_GZIP,
        body,
        immutable: true,
    })
}

/// TileJSON. Tile URLs carry the version, so rebuilt tiles get URLs distinct from the old ones.
fn tilejson(r: &Reader, origin: &str, version: &str) -> Result<J> {
    let h = r.header();
    let meta = r.metadata().unwrap_or(json!({}));
    let e7 = |v: i32| v as f64 / 1e7;
    let mut tj = json!({
        "tilejson": "3.0.0",
        "tiles": [format!(
            "{origin}/tiles/{{z}}/{{x}}/{{y}}.{}?v={version}",
            match tile_type(r) {
                TileType::Mvt => "pbf",
                TileType::Mlt => "mlt",
            }
        )],
        "minzoom": h.min_zoom,
        "maxzoom": h.max_zoom,
        "bounds": [e7(h.min_lon_e7), e7(h.min_lat_e7), e7(h.max_lon_e7), e7(h.max_lat_e7)],
        "center": [e7(h.center_lon_e7), e7(h.center_lat_e7), h.center_zoom],
        "vector_layers": meta.get("vector_layers").cloned().unwrap_or(json!([])),
    });
    for k in ["name", "description", "attribution", "version"] {
        if let Some(v) = meta.get(k) {
            tj[k] = v.clone();
        }
    }
    // MapLibre GL JS also reads `encoding` from TileJSON, so other styles pointing at this
    // TileJSON can read MLT too
    if tile_type(r) == TileType::Mlt {
        tj["encoding"] = json!(TileType::Mlt.encoding());
    }
    Ok(tj)
}

/// Points the given style's vector sources (all if `names` is empty) at this server's TileJSON,
/// setting `encoding` to match the tile format (`"mlt"` for MLT, absent for MVT)
fn point_sources_here(style: &J, names: &[String], tilejson: &str, tile_type: TileType) -> J {
    let mut s = style.clone();
    if let Some(sources) = s.get_mut("sources").and_then(J::as_object_mut) {
        for (name, src) in sources.iter_mut() {
            if src.get("type").and_then(J::as_str) == Some("vector")
                && (names.is_empty() || names.contains(name))
                && let Some(o) = src.as_object_mut()
            {
                o.remove("tiles");
                o.insert("url".into(), json!(tilejson));
                match tile_type {
                    TileType::Mvt => o.remove("encoding"),
                    TileType::Mlt => o.insert("encoding".into(), json!(tile_type.encoding())),
                };
            }
        }
    }
    s
}

/// Color derived from the layer name (HSL hue)
fn hue(name: &str) -> u32 {
    let h = name
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    h % 360
}

/// Paint for the auto style. If the layer has simplestyle-spec attributes (KML styles,
/// geojson.io, etc.), features are drawn with their color, width and opacity (otherwise with the
/// layer color `c`).
fn auto_paint(kind: &str, c: &str, fields: &[String]) -> J {
    let has = |key: &str| fields.iter().any(|k| k == key);
    let color = |key: &str| -> J {
        if has(key) {
            json!(["to-color", ["get", key], c])
        } else {
            json!(c)
        }
    };
    let number = |key: &str, default: f64| -> J {
        if has(key) {
            json!([
                "case",
                ["has", key],
                ["to-number", ["get", key], default],
                default
            ])
        } else {
            json!(default)
        }
    };
    match kind {
        "fill" => json!({
            "fill-color": color("fill"),
            "fill-opacity": number("fill-opacity", 0.25),
            "fill-outline-color": color("stroke"),
        }),
        "line" => json!({
            "line-color": color("stroke"),
            "line-width": number("stroke-width", 1.2),
            "line-opacity": number("stroke-opacity", 1.0),
        }),
        _ => json!({
            "circle-color": color("marker-color"), "circle-radius": 3,
            "circle-stroke-color": "#fff", "circle-stroke-width": 1
        }),
    }
}

/// Height attributes to extrude by, in order of preference (PLATEAU buildings use
/// `measuredHeight`, OMT `render_height`)
const HEIGHT_FIELDS: [&str; 3] = ["render_height", "height", "measuredHeight"];

/// Paint that extrudes polygons if a height attribute exists (features without height get 0)
fn extrusion_paint(c: &str, fields: &[String]) -> Option<J> {
    let heights: Vec<&str> = HEIGHT_FIELDS
        .iter()
        .copied()
        .filter(|h| fields.iter().any(|f| f == h))
        .collect();
    if heights.is_empty() {
        return None;
    }
    let mut height = vec![json!("coalesce")];
    height.extend(
        heights
            .iter()
            .map(|h| json!(["to-number", ["get", h], null])),
    );
    height.push(json!(0));
    let base = if fields.iter().any(|f| f == "render_min_height") {
        json!(["to-number", ["get", "render_min_height"], 0])
    } else {
        json!(0)
    };
    let color = if fields.iter().any(|f| f == "fill") {
        json!(["to-color", ["get", "fill"], c])
    } else {
        json!(c)
    };
    Some(json!({
        "fill-extrusion-color": color,
        "fill-extrusion-height": J::Array(height),
        "fill-extrusion-base": base,
        "fill-extrusion-opacity": 0.8,
    }))
}

/// Builds a plain fill/line/point style from the metadata's `vector_layers`: all fills at the
/// bottom, then lines, then points
fn auto_style(r: &Reader, tilejson: &str) -> Result<J> {
    let meta = r.metadata().unwrap_or(json!({}));
    let vector_layers = meta
        .get("vector_layers")
        .and_then(J::as_array)
        .cloned()
        .unwrap_or_default();
    let names: Vec<String> = vector_layers
        .iter()
        .filter_map(|l| l.get("id").and_then(J::as_str).map(str::to_string))
        .collect();
    // Layer attributes (simplestyle-spec colors are used if present)
    let fields = |name: &str| -> Vec<String> {
        vector_layers
            .iter()
            .find(|l| l.get("id").and_then(J::as_str) == Some(name))
            .and_then(|l| l.get("fields"))
            .and_then(J::as_object)
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let mut layers = vec![json!({
        "id": "background", "type": "background", "paint": {"background-color": "#f8f8f4"}
    })];
    let geom = |t: &str| json!(["==", ["geometry-type"], t]);
    for (kind, ty) in [
        ("fill", "Polygon"),
        ("line", "LineString"),
        ("circle", "Point"),
    ] {
        for name in &names {
            let c = format!("hsl({}, 70%, 45%)", hue(name));
            let paint = auto_paint(kind, &c, &fields(name));
            layers.push(json!({
                "id": format!("{name}-{kind}"),
                "type": kind,
                "source": "planetore",
                "source-layer": name,
                "filter": geom(ty),
                "paint": paint,
                "metadata": {"planetore:layer": name},
            }));
        }
    }
    // Polygon layers with a height attribute also get an extruded layer (shown by the viewer's
    // "3D" toggle)
    let mut three_d = false;
    for name in &names {
        let f = fields(name);
        if let Some(paint) = extrusion_paint(&format!("hsl({}, 70%, 45%)", hue(name)), &f) {
            three_d = true;
            layers.push(json!({
                "id": format!("{name}-extrusion"),
                "type": "fill-extrusion",
                "source": "planetore",
                "source-layer": name,
                "filter": geom("Polygon"),
                "layout": {"visibility": "none"},
                "paint": paint,
                "metadata": {"planetore:layer": name, "planetore:3d": true},
            }));
        }
    }
    let h = r.header();
    let mut source = json!({"type": "vector", "url": tilejson});
    if tile_type(r) == TileType::Mlt {
        source["encoding"] = json!(TileType::Mlt.encoding());
    }
    Ok(json!({
        "version": 8,
        "name": "planetore",
        // With this style the viewer reloads the whole style on rebuild (layers may change)
        "metadata": {"planetore:auto": true, "planetore:3d": three_d},
        "center": [h.center_lon_e7 as f64 / 1e7, h.center_lat_e7 as f64 / 1e7],
        "zoom": h.center_zoom,
        "sources": {"planetore": source},
        "layers": layers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_paint_uses_simplestyle() {
        let plain = auto_paint("fill", "red", &[]);
        assert_eq!(plain["fill-color"], "red");
        assert_eq!(plain["fill-opacity"], 0.25);
        let f = ["fill".to_string(), "stroke-width".to_string()];
        let p = auto_paint("fill", "red", &f);
        assert_eq!(p["fill-color"], json!(["to-color", ["get", "fill"], "red"]));
        assert_eq!(p["fill-outline-color"], "red");
        let l = auto_paint("line", "red", &f);
        assert_eq!(
            l["line-width"],
            json!([
                "case",
                ["has", "stroke-width"],
                ["to-number", ["get", "stroke-width"], 1.2],
                1.2
            ])
        );
        assert_eq!(l["line-color"], "red");
    }

    #[test]
    fn extrusion_from_height_fields() {
        assert!(extrusion_paint("red", &["name".to_string()]).is_none());
        let p =
            extrusion_paint("red", &["measuredHeight".to_string(), "height".to_string()]).unwrap();
        assert_eq!(
            p["fill-extrusion-height"],
            json!([
                "coalesce",
                ["to-number", ["get", "height"], null],
                ["to-number", ["get", "measuredHeight"], null],
                0
            ])
        );
        assert_eq!(p["fill-extrusion-base"], 0);
    }

    #[test]
    fn tile_paths() {
        assert_eq!(
            parse_tile_path("/tiles/14/14625/6016.mlt"),
            Some(TileCoord {
                z: 14,
                x: 14625,
                y: 6016
            })
        );
        assert!(parse_tile_path("/tiles/1/2/0.pbf").is_none());
        assert!(parse_tile_path("/tiles/1/0/0").is_none());
        assert!(parse_tile_path("/tiles/1/0/0/1.pbf").is_none());
        assert!(parse_tile_path("/other/1/0/0.pbf").is_none());
    }

    #[test]
    fn sources_point_here() {
        let s = json!({"sources": {
            "openmaptiles": {"type": "vector", "url": "https://example.com/tiles.json"},
            "dem": {"type": "raster-dem", "url": "https://example.com/dem.json"},
            "other": {"type": "vector", "tiles": ["https://example.com/{z}/{x}/{y}.pbf"]}
        }});
        let here = "http://localhost:1/tiles.json";
        let all = point_sources_here(&s, &[], here, TileType::Mvt);
        assert_eq!(all["sources"]["openmaptiles"]["url"], here);
        assert_eq!(all["sources"]["other"]["url"], here);
        assert!(all["sources"]["other"].get("tiles").is_none());
        assert_eq!(all["sources"]["dem"]["url"], "https://example.com/dem.json");
        let one = point_sources_here(&s, &["openmaptiles".to_string()], here, TileType::Mvt);
        assert_eq!(one["sources"]["openmaptiles"]["url"], here);
        assert_eq!(one["sources"]["other"], s["sources"]["other"]);
        // Adds encoding for MLT and removes it again for MVT
        let mlt = point_sources_here(&s, &[], here, TileType::Mlt);
        assert_eq!(mlt["sources"]["openmaptiles"]["encoding"], "mlt");
        assert!(mlt["sources"]["dem"].get("encoding").is_none());
        let back = point_sources_here(&mlt, &[], here, TileType::Mvt);
        assert!(back["sources"]["openmaptiles"].get("encoding").is_none());
    }
}
