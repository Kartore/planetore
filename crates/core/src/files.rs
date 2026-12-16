//! Writes tiles to a directory as `{z}/{x}/{y}.pbf` (`.mlt` for MLT), for hosts that cannot read
//! PMTiles and static hosting.
//!
//! Tiles stay gzip-compressed (serve with `Content-Encoding: gzip`). Small duplicate tiles (ocean
//! or land fills) are hard links to save disk. A TileJSON `metadata.json` with relative `tiles`
//! is written too.
//!
//! Output goes to a temporary directory beside the target and is moved into place by `finish`, so
//! failures leave nothing half-written. An existing non-empty directory is never overwritten.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::output::{ObjectHeaders, TileWriter, Uploader, Written};
use crate::pmtiles::{DEDUP_MAX_LEN, TileCompression, TileType, WriterOptions, content_hash};
use crate::tileid::TileCoord;

pub struct Writer {
    path: PathBuf,
    /// Removed unless finished, on signals too.
    tmp: crate::paths::Temp,
    /// Content -> first file written with it.
    dedup: HashMap<(u64, u64), PathBuf>,
    /// Last directory created (`{z}/{x}`).
    last_dir: Option<(u8, u32)>,
    ext: &'static str,
    tiles: u64,
    contents: u64,
    bytes: u64,
}

/// Whether the path is a directory output (ends with `/` or is an existing directory).
pub fn is_dir_output(path: &Path) -> bool {
    path.as_os_str()
        .to_string_lossy()
        .ends_with(['/', std::path::MAIN_SEPARATOR])
        || path.is_dir()
}

impl Writer {
    pub fn create(path: &Path, tile_type: TileType) -> Result<Self> {
        if path.is_dir()
            && std::fs::read_dir(path)
                .with_context(|| format!("read {}", path.display()))?
                .next()
                .is_some()
        {
            bail!(
                "{} is a directory that is not empty; remove it or give another path",
                path.display()
            );
        }
        let tmp = crate::paths::Temp::dir_beside(path)
            .with_context(|| format!("create {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            tmp,
            dedup: HashMap::new(),
            last_dir: None,
            ext: extension(tile_type),
            tiles: 0,
            contents: 0,
            bytes: 0,
        })
    }

    fn write(&mut self, t: TileCoord, data: &[u8]) -> Result<()> {
        let dir = self.tmp.path().join(t.z.to_string()).join(t.x.to_string());
        if self.last_dir != Some((t.z, t.x)) {
            std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
            self.last_dir = Some((t.z, t.x));
        }
        let file = dir.join(format!("{}.{}", t.y, self.ext));
        self.tiles += 1;
        if data.len() <= DEDUP_MAX_LEN {
            let key = content_hash(data);
            if let Some(first) = self.dedup.get(&key) {
                // Same content: hard link (write the file if linking fails).
                if std::fs::hard_link(first, &file).is_ok() {
                    return Ok(());
                }
            } else {
                self.dedup.insert(key, file.clone());
            }
        }
        std::fs::write(&file, data).with_context(|| format!("write {}", file.display()))?;
        self.contents += 1;
        self.bytes += data.len() as u64;
        Ok(())
    }
}

impl TileWriter for Writer {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        for id in first..first + run as u64 {
            self.write(TileCoord::from_tile_id(id), data)?;
        }
        Ok(())
    }

    fn tile_count(&self) -> u64 {
        self.tiles
    }

    fn finish(self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let json = serde_json::to_vec_pretty(&tilejson(opts))?;
        let meta = self.tmp.path().join("metadata.json");
        std::fs::write(&meta, &json).with_context(|| format!("write {}", meta.display()))?;
        crate::paths::check_not_protected(&self.path)?;
        let (path, tiles, contents, bytes) = (self.path, self.tiles, self.contents, self.bytes);
        if path.is_dir() {
            // Keep its permissions
            if let Ok(m) = std::fs::metadata(&path) {
                std::fs::set_permissions(self.tmp.path(), m.permissions())
                    .with_context(|| format!("set the permissions of {}", path.display()))?;
            }
            // Replace an empty directory (fails if something was put in it meanwhile).
            std::fs::remove_dir(&path)
                .with_context(|| format!("{} is no longer an empty directory", path.display()))?;
        } else if path.symlink_metadata().is_ok() {
            bail!(
                "{} now exists; remove it or give another path",
                path.display()
            );
        }
        self.tmp.persist(&path)?;
        Ok(Written {
            tiles,
            tile_entries: tiles,
            tile_contents: contents,
            bytes: Some(bytes + json.len() as u64),
        })
    }
}

/// Directory output in object storage: each tile is uploaded as an object
/// `{prefix}{z}/{x}/{y}.pbf`, with `Content-Encoding: gzip` for gzipped tiles so that a bucket can
/// serve them as they are.
pub struct RemoteWriter {
    up: Box<dyn Uploader>,
    ext: &'static str,
    content_type: &'static str,
    /// Small contents seen, to count unique tiles as the local writer does.
    seen: std::collections::HashSet<(u64, u64)>,
    tiles: u64,
    contents: u64,
    bytes: u64,
}

impl RemoteWriter {
    pub fn create(up: Box<dyn Uploader>, tile_type: TileType) -> Self {
        Self {
            up,
            ext: extension(tile_type),
            content_type: match tile_type {
                TileType::Mvt => "application/x-protobuf",
                TileType::Mlt => "application/octet-stream",
            },
            seen: Default::default(),
            tiles: 0,
            contents: 0,
            bytes: 0,
        }
    }
}

impl TileWriter for RemoteWriter {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        let headers = ObjectHeaders {
            content_type: Some(self.content_type),
            content_encoding: data.starts_with(&[0x1f, 0x8b]).then_some("gzip"),
        };
        if data.len() > DEDUP_MAX_LEN || self.seen.insert(content_hash(data)) {
            self.contents += 1;
        }
        for id in first..first + run as u64 {
            let t = TileCoord::from_tile_id(id);
            let key = format!("{}/{}/{}.{}", t.z, t.x, t.y, self.ext);
            self.up.put(key, data.to_vec(), headers)?;
            self.tiles += 1;
            self.bytes += data.len() as u64;
        }
        Ok(())
    }

    fn tile_count(&self) -> u64 {
        self.tiles
    }

    fn finish(mut self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let json = serde_json::to_vec_pretty(&tilejson(opts))?;
        let len = json.len() as u64;
        let headers = ObjectHeaders {
            content_type: Some("application/json"),
            content_encoding: None,
        };
        self.up.put("metadata.json".into(), json, headers)?;
        let (tiles, contents) = (self.tiles, self.contents);
        let bytes = self.bytes + len;
        self.up.finish()?;
        Ok(Written {
            tiles,
            tile_entries: tiles,
            tile_contents: contents,
            bytes: Some(bytes),
        })
    }
}

fn extension(tile_type: TileType) -> &'static str {
    match tile_type {
        TileType::Mvt => "pbf",
        TileType::Mlt => "mlt",
    }
}

/// TileJSON 3.0.0. `tiles` is relative to `metadata.json` (rewrite to the serving URL).
/// For MLT also writes `encoding: mlt`, as in MapLibre sources.
fn tilejson(opts: &WriterOptions) -> serde_json::Value {
    let r = |v: f64| (v * 1e7).round() / 1e7;
    let mut j = serde_json::json!({
        "tilejson": "3.0.0",
        "tiles": [format!("{{z}}/{{x}}/{{y}}.{}", extension(opts.tile_type))],
        "scheme": "xyz",
        "minzoom": opts.min_zoom,
        "maxzoom": opts.max_zoom,
        "bounds": opts.bounds.map(r),
        "center": [r(opts.center.0), r(opts.center.1), opts.center.2],
        "tile_compression": opts.tile_compression.name(),
    });
    let out = j.as_object_mut().unwrap();
    if opts.tile_type != TileType::Mvt {
        out.insert("encoding".into(), opts.tile_type.encoding().into());
    }
    if let Some(m) = opts.metadata.as_object() {
        for (k, v) in m {
            if !out.contains_key(k) && !v.is_null() {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    j
}

/// Tiles of a directory (`{z}/{x}/{y}.pbf` or `.mvt`, `.mlt` for MLT, plus optional
/// `metadata.json`) in zoom and position order, with their tile type. Used to copy them into
/// PMTiles for `inspect` etc.
fn dir_tiles(dir: &Path, tms: bool) -> Result<(Vec<(TileCoord, PathBuf)>, TileType)> {
    let num = |p: &Path| -> Option<u32> { p.file_name()?.to_str()?.parse().ok() };
    let mut out = Vec::new();
    // First MVT and MLT files found (mixing them is an error).
    let (mut mvt, mut mlt): (Option<PathBuf>, Option<PathBuf>) = (None, None);
    let entries = |p: &Path| -> Result<Vec<PathBuf>> {
        let mut v = Vec::new();
        for e in std::fs::read_dir(p).with_context(|| format!("read {}", p.display()))? {
            v.push(e?.path());
        }
        Ok(v)
    };
    for zdir in entries(dir)? {
        let Some(z) = num(&zdir).filter(|&z| z <= 30 && zdir.is_dir()) else {
            continue;
        };
        for xdir in entries(&zdir)? {
            let Some(x) = num(&xdir).filter(|_| xdir.is_dir()) else {
                continue;
            };
            for f in entries(&xdir)? {
                match f.extension().and_then(|e| e.to_str()) {
                    Some("pbf" | "mvt") => {
                        mvt.get_or_insert_with(|| f.clone());
                    }
                    Some("mlt") => {
                        mlt.get_or_insert_with(|| f.clone());
                    }
                    _ => continue,
                }
                let Some(y) = f
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
                else {
                    continue;
                };
                let n = 1u64 << z;
                if x as u64 >= n || y as u64 >= n {
                    bail!("{} is outside zoom {z}", f.display());
                }
                let y = if tms { (n - 1) as u32 - y } else { y };
                out.push((TileCoord { z: z as u8, x, y }, f));
            }
        }
    }
    if let (Some(a), Some(b)) = (&mvt, &mlt) {
        bail!(
            "{} has both MVT and MLT tiles ({} and {}); keep one kind",
            dir.display(),
            a.display(),
            b.display()
        );
    }
    out.sort_unstable_by_key(|(t, _)| t.tile_id());
    let tile_type = if mlt.is_some() {
        TileType::Mlt
    } else {
        TileType::Mvt
    };
    Ok((out, tile_type))
}

/// Builds writer options from `metadata.json` (TileJSON), or from the tiles' zooms if absent.
fn dir_writer_options(
    meta: &serde_json::Value,
    tiles: &[(TileCoord, PathBuf)],
    tile_type: TileType,
) -> WriterOptions {
    let zmin = tiles.iter().map(|(t, _)| t.z).min().unwrap_or(0);
    let zmax = tiles.iter().map(|(t, _)| t.z).max().unwrap_or(0);
    let zoom = |k: &str, d: u8| meta.get(k).and_then(|v| v.as_u64()).map_or(d, |v| v as u8);
    let (min_zoom, max_zoom) = (zoom("minzoom", zmin), zoom("maxzoom", zmax));
    let nums = |k: &str| -> Vec<f64> {
        meta.get(k)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_f64()).collect())
            .unwrap_or_default()
    };
    let bounds = match nums("bounds")[..] {
        [w, s, e, n] => [w, s, e, n],
        _ => [-180.0, -85.051129, 180.0, 85.051129],
    };
    let center = match nums("center")[..] {
        [x, y, z] => (x, y, z as u8),
        [x, y] => (x, y, min_zoom),
        _ => (
            (bounds[0] + bounds[2]) / 2.0,
            (bounds[1] + bounds[3]) / 2.0,
            min_zoom,
        ),
    };
    let mut metadata = serde_json::Map::new();
    if let Some(m) = meta.as_object() {
        for (k, v) in m {
            if !matches!(
                k.as_str(),
                "tilejson"
                    | "tiles"
                    | "scheme"
                    | "minzoom"
                    | "maxzoom"
                    | "bounds"
                    | "center"
                    | "tile_compression"
                    | "encoding"
            ) {
                metadata.insert(k.clone(), v.clone());
            }
        }
    }
    WriterOptions {
        min_zoom,
        max_zoom,
        bounds,
        center,
        metadata: serde_json::Value::Object(metadata),
        tile_compression: TileCompression::Gzip,
        tile_type,
    }
}

/// Copies a directory's tiles into PMTiles or MBTiles (by `dst` extension), compressed with
/// `compression` (gzip if `None`; non-gzip tiles are gzipped).
pub fn convert_dir(
    dir: &Path,
    dst: &Path,
    compression: Option<TileCompression>,
) -> Result<Written> {
    let meta: serde_json::Value = match std::fs::read(dir.join("metadata.json")) {
        Ok(b) => serde_json::from_slice(&b)
            .with_context(|| format!("parse {}", dir.join("metadata.json").display()))?,
        Err(_) => serde_json::json!({}),
    };
    let tms = meta.get("scheme").and_then(|v| v.as_str()) == Some("tms");
    let (tiles, tile_type) = dir_tiles(dir, tms)?;
    let mut opts = dir_writer_options(&meta, &tiles, tile_type);
    opts.tile_compression =
        crate::output::compression_for(dst, compression, TileCompression::Gzip)?;
    let mut w = crate::output::create(dst, tile_type)?;
    for (t, f) in &tiles {
        let data = std::fs::read(f).with_context(|| format!("read {}", f.display()))?;
        w.add_run(t.tile_id(), 1, &opts.tile_compression.apply(&data)?)?;
    }
    w.finish(&opts)
}

/// One tile of a directory (decompressed) and its type (by extension), or `None` if missing.
pub fn read_dir_tile(dir: &Path, t: TileCoord) -> Result<Option<(Vec<u8>, TileType)>> {
    let tms = std::fs::read(dir.join("metadata.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|m| m.get("scheme").and_then(|v| v.as_str()) == Some("tms"));
    let y = if tms { (1u32 << t.z) - 1 - t.y } else { t.y };
    for (ext, tile_type) in [
        ("pbf", TileType::Mvt),
        ("mvt", TileType::Mvt),
        ("mlt", TileType::Mlt),
    ] {
        let f = dir.join(format!("{}/{}/{y}.{ext}", t.z, t.x));
        if let Ok(d) = std::fs::read(&f) {
            let d = if d.starts_with(&[0x1f, 0x8b]) {
                crate::pmtiles::gunzip(&d)?
            } else {
                d
            };
            return Ok(Some((d, tile_type)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::gzip;

    #[test]
    fn writes_tiles_and_tilejson() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("tiles");
        let mut w: Box<dyn TileWriter> = Box::new(Writer::create(&out, TileType::Mvt).unwrap());
        let t = |z, x, y| TileCoord { z, x, y };
        w.add_tile(t(0, 0, 0), &gzip(b"world")).unwrap();
        w.add_run(t(1, 0, 0).tile_id(), 4, &gzip(b"sea")).unwrap();
        assert!(!out.exists(), "nothing at the output until finish");
        let written = w
            .finish(&WriterOptions {
                min_zoom: 0,
                max_zoom: 1,
                bounds: [-180.0, -85.0, 180.0, 85.0],
                center: (0.0, 0.0, 0),
                metadata: serde_json::json!({"name": "t", "vector_layers": [{"id": "a"}]}),
                tile_compression: TileCompression::Gzip,
                tile_type: Default::default(),
            })
            .unwrap();
        assert_eq!(written.tiles, 5);
        assert_eq!(written.tile_contents, 2);
        assert_eq!(
            std::fs::read(out.join("0/0/0.pbf")).unwrap(),
            gzip(b"world")
        );
        for (x, y) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let f = out.join(format!("1/{x}/{y}.pbf"));
            assert_eq!(std::fs::read(&f).unwrap(), gzip(b"sea"), "{}", f.display());
        }
        let j: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(j["tiles"][0], "{z}/{x}/{y}.pbf");
        assert_eq!(j["maxzoom"], 1);
        assert_eq!(j["name"], "t");
        assert_eq!(j["vector_layers"][0]["id"], "a");
        // Refuse to write into a non-empty directory.
        assert!(Writer::create(&out, TileType::Mvt).is_err());
        // An empty one is fine.
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let w: Box<dyn TileWriter> = Box::new(Writer::create(&empty, TileType::Mvt).unwrap());
        w.finish(&WriterOptions::default()).unwrap();
        assert!(empty.join("metadata.json").exists());
        assert!(is_dir_output(Path::new("a/b/")));
        assert!(!is_dir_output(&dir.path().join("x.pmtiles")));
    }
}
