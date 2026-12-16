//! Tile output destination (PMTiles, MBTiles or a directory, chosen by the output path).
//!
//! An output may also be an object storage URL (`s3://bucket/key`, `gs://bucket/key`). This crate
//! only defines [`Remote`]; the CLI registers an implementation with [`set_remote`].

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};

use crate::pmtiles::{self, TileCompression, TileType, WriterOptions};
use crate::tileid::TileCoord;

/// Counts reported after writing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Written {
    /// Number of tiles.
    pub tiles: u64,
    /// Number of output entries (directory entries for PMTiles, tile rows for MBTiles).
    pub tile_entries: u64,
    /// Number of distinct tile contents.
    pub tile_contents: u64,
    /// Output size in bytes; `None` if not known (read the file size instead).
    pub bytes: Option<u64>,
}

/// Receives compressed tiles in ascending tile ID order and writes them.
pub trait TileWriter {
    /// Adds `run` consecutive tiles with identical content starting at tile ID `first`.
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()>;

    fn add_tile(&mut self, tile: TileCoord, data: &[u8]) -> Result<()> {
        self.add_run(tile.tile_id(), 1, data)
    }

    /// Number of tiles added.
    fn tile_count(&self) -> u64;

    fn finish(self: Box<Self>, opts: &WriterOptions) -> Result<Written>;
}

/// Output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pmtiles,
    Mbtiles,
    /// `{z}/{x}/{y}.pbf` directory.
    Files,
}

impl Format {
    /// Chooses by path: `{z}/{x}/{y}.pbf` if it ends with `/` or is a directory, MBTiles for
    /// `.mbtiles`, PMTiles otherwise.
    pub fn of(path: &Path) -> Self {
        if crate::files::is_dir_output(path) {
            return Format::Files;
        }
        match path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("mbtiles") => Format::Mbtiles,
            _ => Format::Pmtiles,
        }
    }
}

/// Tile compression for `path`: `default` unless given (gzip for MBTiles).
/// MBTiles allows only gzip (the format stores gzipped MVT).
pub fn compression_for(
    path: &Path,
    wanted: Option<TileCompression>,
    default: TileCompression,
) -> Result<TileCompression> {
    let mbtiles = Format::of(path) == Format::Mbtiles;
    let c = match wanted {
        Some(c) => c,
        None if mbtiles => TileCompression::Gzip,
        None => default,
    };
    if mbtiles && c != TileCompression::Gzip {
        anyhow::bail!(
            "{}: MBTiles stores gzip-compressed tiles (use PMTiles or a directory for uncompressed tiles)",
            path.display()
        );
    }
    Ok(c)
}

/// Whether an existing file may be replaced by the output: only if empty, a PMTiles archive (a
/// valid header whose sections fit in the file) or an MBTiles database. Anything else (GeoJSON,
/// PBF, styles, GeoPackage and other SQLite databases, a text file that starts with "PMTiles",
/// ...) is an error to avoid deleting it by mistake. An SQLite file is opened read-only and must
/// have the MBTiles tables; if that cannot be confirmed, it is not replaced.
///
/// The path is looked at as it will be written (`fresh/../x` is `x`), so call it again once the
/// parent directory exists ([`create`] does) and just before renaming into place
/// ([`check_commit`]). Non-empty directory outputs are refused by [`crate::files::Writer::create`].
pub fn check_replaceable(path: &Path) -> Result<()> {
    use std::io::Read;
    if let Some(url) = remote_url(path) {
        return check_remote_replaceable(url, Format::of(path));
    }
    let local = crate::paths::effective(path);
    if Format::of(path) == Format::Files || !local.exists() {
        return Ok(());
    }
    if !local.is_file() {
        anyhow::bail!(
            "{} already exists and is not a file; remove it or give another path",
            path.display()
        );
    }
    let mut head = Vec::with_capacity(pmtiles::HEADER_LEN);
    let mut f = std::fs::File::open(&local).with_context(|| format!("read {}", path.display()))?;
    let len = f.metadata()?.len();
    (&mut f)
        .take(pmtiles::HEADER_LEN as u64)
        .read_to_end(&mut head)
        .with_context(|| format!("read {}", path.display()))?;
    match head_kind(&head, Some(len)) {
        HeadKind::Replaceable => Ok(()),
        HeadKind::Sqlite => crate::mbtiles::check_mbtiles_tables(&local).map_err(|why| {
            anyhow::anyhow!(
                "{} already exists and is an SQLite file but not MBTiles ({why}); remove it or give another path",
                path.display()
            )
        }),
        HeadKind::BadPmtiles(why) => anyhow::bail!(
            "{} already exists and starts like PMTiles but is not a complete PMTiles archive \
             ({why}); remove it or give another path",
            path.display()
        ),
        HeadKind::Other => anyhow::bail!(
            "{} already exists and is not a PMTiles or MBTiles file; remove it or give another path",
            path.display()
        ),
    }
}

/// The checks run just before a finished output is renamed into place: [`check_replaceable`],
/// and that it is not an input of the running command ([`crate::paths::protect`]).
pub fn check_commit(path: &Path) -> Result<()> {
    check_replaceable(path)?;
    crate::paths::check_not_protected(path)
}

enum HeadKind {
    /// Empty or PMTiles
    Replaceable,
    /// SQLite: MBTiles, GeoPackage or any other database (look at the tables)
    Sqlite,
    /// Starts with the PMTiles magic but is not a readable archive
    BadPmtiles(String),
    Other,
}

/// What the first bytes of an existing file (of `len` bytes, if known) say about it.
fn head_kind(head: &[u8], len: Option<u64>) -> HeadKind {
    if head.is_empty() {
        HeadKind::Replaceable
    } else if head.starts_with(b"PMTiles") {
        let checked = pmtiles::Header::from_bytes(head)
            .and_then(|h| len.map_or(Ok(()), |len| h.check_sections(len)));
        match checked {
            Ok(()) => HeadKind::Replaceable,
            Err(e) => HeadKind::BadPmtiles(format!("{e:#}")),
        }
    } else if head.starts_with(b"SQLite format 3\0") {
        HeadKind::Sqlite
    } else {
        HeadKind::Other
    }
}

fn check_remote_replaceable(url: &str, format: Format) -> Result<()> {
    let r = remote()?;
    if format == Format::Files {
        if r.has_objects_under(url)? {
            anyhow::bail!("{url} already has objects under it; remove them or give another prefix");
        }
        return Ok(());
    }
    match r
        .head(url, pmtiles::HEADER_LEN)?
        .as_deref()
        .map(|h| head_kind(h, None))
    {
        None | Some(HeadKind::Replaceable) => Ok(()),
        // Telling MBTiles from GeoPackage etc. needs the whole database, so do not guess
        Some(HeadKind::Sqlite) => anyhow::bail!(
            "{url} already exists and is an SQLite file, which cannot be checked to be MBTiles \
             without downloading it; remove it or give another path"
        ),
        Some(HeadKind::BadPmtiles(why)) => anyhow::bail!(
            "{url} already exists and starts like PMTiles but is not a PMTiles archive ({why}); \
             remove it or give another path"
        ),
        Some(HeadKind::Other) => anyhow::bail!(
            "{url} already exists and is not a PMTiles or MBTiles file; remove it or give another path"
        ),
    }
}

/// Creates the output's parent directory if missing (`out/` of `out/japan.pmtiles`), as for
/// directory outputs. Nothing to do for object storage.
pub fn create_parent_dir(path: &Path) -> Result<()> {
    if is_remote(path) {
        return Ok(());
    }
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() && !dir.is_dir() => std::fs::create_dir_all(dir)
            .with_context(|| format!("create the directory {}", dir.display())),
        _ => Ok(()),
    }
}

/// Creates a writer for `path`'s extension (`tile_type` picks the tile file extension for
/// directory outputs).
///
/// The parent directory is made first, so that the checks see the file the output will replace
/// (`fresh/../x`, links, letter case); the checks run again before the output is renamed into
/// place ([`check_commit`]).
pub fn create(path: &Path, tile_type: TileType) -> Result<Box<dyn TileWriter>> {
    if let Some(url) = remote_url(path) {
        check_remote_replaceable(url, Format::of(path))?;
    } else {
        // Refuse before making directories when that is already known
        check_commit(path)?;
        create_parent_dir(path)?;
        check_commit(path)?;
    }
    let inner: Box<dyn TileWriter> = match (remote_url(path), Format::of(path)) {
        (Some(url), Format::Pmtiles) => {
            Box::new(pmtiles::Writer::with_sink(remote()?.create(url)?)?)
        }
        (Some(url), Format::Mbtiles) => Box::new(UploadAfter::create(url)?),
        (Some(url), Format::Files) => Box::new(crate::files::RemoteWriter::create(
            remote()?.uploader(url)?,
            tile_type,
        )),
        (None, f) => match f {
            Format::Pmtiles => Box::new(pmtiles::Writer::create(path)?),
            Format::Mbtiles => Box::new(crate::mbtiles::Writer::create(path)?),
            Format::Files => Box::new(crate::files::Writer::create(path, tile_type)?),
        },
    };
    Ok(Box::new(Named {
        inner,
        path: path.to_path_buf(),
    }))
}

/// Adds the output path to write errors (disk full etc.).
struct Named {
    inner: Box<dyn TileWriter>,
    path: PathBuf,
}

impl Named {
    fn context(&self) -> String {
        format!("write {}", self.path.display())
    }
}

impl TileWriter for Named {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        self.inner
            .add_run(first, run, data)
            .with_context(|| self.context())
    }

    fn tile_count(&self) -> u64 {
        self.inner.tile_count()
    }

    fn finish(self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let context = self.context();
        self.inner.finish(opts).context(context)
    }
}

impl TileWriter for pmtiles::Writer {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        pmtiles::Writer::add_run(self, first, run, data)
    }

    fn tile_count(&self) -> u64 {
        pmtiles::Writer::tile_count(self)
    }

    fn finish(self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let (h, len) = pmtiles::Writer::finish_with_len(*self, opts)?;
        Ok(Written {
            tiles: h.addressed_tiles,
            tile_entries: h.tile_entries,
            tile_contents: h.tile_contents,
            bytes: Some(len),
        })
    }
}

/// Object storage, for outputs given as URLs. Implemented outside this crate (see
/// [`set_remote`]).
pub trait Remote: Send + Sync {
    /// Opens an object for writing.
    fn create(&self, url: &str) -> Result<Box<dyn pmtiles::Sink>>;

    /// Up to `len` first bytes of an object, or `None` if it does not exist.
    fn head(&self, url: &str, len: usize) -> Result<Option<Vec<u8>>>;

    /// Whether any object exists under the prefix `url`.
    fn has_objects_under(&self, url: &str) -> Result<bool>;

    /// Uploader of many small objects under the prefix `url`.
    fn uploader(&self, url: &str) -> Result<Box<dyn Uploader>>;
}

/// Uploads objects concurrently. Errors may surface on a later call or in `finish`.
pub trait Uploader: Send {
    /// Starts uploading `data` to `key` (relative to the uploader's prefix).
    fn put(&mut self, key: String, data: Vec<u8>, headers: ObjectHeaders) -> Result<()>;

    /// Waits for every upload.
    fn finish(self: Box<Self>) -> Result<()>;
}

/// HTTP headers stored with an object (for serving tiles from a bucket).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObjectHeaders {
    pub content_type: Option<&'static str>,
    pub content_encoding: Option<&'static str>,
}

static REMOTE: OnceLock<Box<dyn Remote>> = OnceLock::new();

/// Registers the object storage implementation (once, at startup).
pub fn set_remote(r: Box<dyn Remote>) {
    let _ = REMOTE.set(r);
}

fn remote() -> Result<&'static dyn Remote> {
    REMOTE.get().map(|r| r.as_ref()).context(
        "this planetore was built without object storage support (the cli crate's `cloud` feature)",
    )
}

/// URL schemes written to object storage.
pub const REMOTE_SCHEMES: [&str; 2] = ["s3://", "gs://"];

/// Whether the output is an object storage URL (`s3://...` or `gs://...`).
pub fn is_remote(path: &Path) -> bool {
    remote_url(path).is_some()
}

fn remote_url(path: &Path) -> Option<&str> {
    let s = path.to_str()?;
    REMOTE_SCHEMES.iter().any(|p| s.starts_with(p)).then_some(s)
}

/// MBTiles (SQLite) needs a local file: written to a temporary file, then uploaded.
struct UploadAfter {
    inner: Box<dyn TileWriter>,
    _dir: tempfile::TempDir,
    file: PathBuf,
    url: String,
}

impl UploadAfter {
    fn create(url: &str) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("planetore-upload")
            .tempdir()
            .context("create a temporary directory for the MBTiles output")?;
        let file = dir.path().join("out.mbtiles");
        Ok(Self {
            inner: Box::new(crate::mbtiles::Writer::create(&file)?),
            _dir: dir,
            file,
            url: url.to_string(),
        })
    }
}

impl TileWriter for UploadAfter {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        self.inner.add_run(first, run, data)
    }

    fn tile_count(&self) -> u64 {
        self.inner.tile_count()
    }

    fn finish(self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let mut written = self.inner.finish(opts)?;
        let mut sink = remote()?.create(&self.url)?;
        let mut f = std::fs::File::open(&self.file)
            .with_context(|| format!("open {}", self.file.display()))?;
        std::io::copy(&mut f, &mut sink)?;
        written.bytes = Some(sink.commit(&[])?);
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_from_extension() {
        assert_eq!(Format::of(Path::new("a.mbtiles")), Format::Mbtiles);
        assert_eq!(Format::of(Path::new("a.MBTiles")), Format::Mbtiles);
        assert_eq!(Format::of(Path::new("a.pmtiles")), Format::Pmtiles);
        assert_eq!(Format::of(Path::new("a")), Format::Pmtiles);
        assert_eq!(Format::of(Path::new("tiles/")), Format::Files);
    }

    #[test]
    fn only_tilesets_and_empty_files_are_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let p = |name: &str, data: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            p
        };
        assert!(check_replaceable(&dir.path().join("new.pmtiles")).is_ok());
        assert!(check_replaceable(&p("empty.pmtiles", b"")).is_ok());
        // A PMTiles archive; not a file that only starts with the magic
        let old = dir.path().join("old.pmtiles");
        create(&old, TileType::Mvt)
            .unwrap()
            .finish(&WriterOptions::default())
            .unwrap();
        assert!(check_replaceable(&old).is_ok());
        let e = check_replaceable(&p("notes.pmtiles", b"PMTiles notes\nkeep these")).unwrap_err();
        assert!(e.to_string().contains("not a complete PMTiles"), "{e}");
        let mut cut = std::fs::read(&old).unwrap();
        cut.truncate(cut.len() - 1);
        assert!(check_replaceable(&p("cut.pmtiles", &cut)).is_err());
        // Through a directory that does not exist yet
        std::fs::write(dir.path().join("areas.gpkg"), "SQLite format 3\0").unwrap();
        let alias = dir.path().join("fresh/../areas.gpkg");
        assert!(check_replaceable(&alias).is_err());
        assert!(create(&alias, TileType::Mvt).is_err());
        assert_eq!(
            std::fs::read(dir.path().join("areas.gpkg")).unwrap(),
            b"SQLite format 3\0"
        );
        // Only the SQLite header: cannot be confirmed to be MBTiles
        let e = check_replaceable(&p("broken.mbtiles", b"SQLite format 3\0rest")).unwrap_err();
        assert!(e.to_string().contains("not MBTiles"), "{e}");
        let e = check_replaceable(&p("data.geojson", b"{\"type\":")).unwrap_err();
        assert!(
            e.to_string().contains("not a PMTiles or MBTiles file"),
            "{e}"
        );
        assert!(check_replaceable(&p("in.osm.pbf", b"\0\0\0\x0dOSMHeader")).is_err());
        assert!(create(&dir.path().join("data.geojson"), TileType::Mvt).is_err());
        for name in ["new/sub/a.pmtiles", "new2/sub/a.mbtiles"] {
            let path = dir.path().join(name);
            let w = create(&path, TileType::Mvt).unwrap();
            w.finish(&WriterOptions::default()).unwrap();
            assert!(path.is_file(), "{name}");
        }
        // Rewriting an MBTiles this wrote is allowed
        let mb = dir.path().join("new2/sub/a.mbtiles");
        assert!(check_replaceable(&mb).is_ok());
        create(&mb, TileType::Mvt)
            .unwrap()
            .finish(&WriterOptions::default())
            .unwrap();
    }

    #[test]
    fn inputs_are_checked_again_before_commit() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pmtiles");
        create(&input, TileType::Mvt)
            .unwrap()
            .finish(&WriterOptions::default())
            .unwrap();
        let before = std::fs::read(&input).unwrap();
        // An output that is a link to the input, made after the writer was created
        let out = dir.path().join("out.pmtiles");
        let w = create(&out, TileType::Mvt).unwrap();
        crate::paths::protect([input.as_path()]);
        assert!(create(&input, TileType::Mvt).is_err());
        assert!(create(&dir.path().join("new/../in.pmtiles"), TileType::Mvt).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&input, &out).unwrap();
            let e = w.finish(&WriterOptions::default()).unwrap_err();
            assert!(format!("{e:#}").contains("also an input"), "{e:#}");
        }
        assert_eq!(std::fs::read(&input).unwrap(), before);
        assert!(!dir.path().join("new").exists());
    }

    fn sqlite(path: &Path, sql: &str) {
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute_batch(sql).unwrap();
    }

    #[test]
    fn other_sqlite_databases_are_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let tiles = "CREATE TABLE metadata (name TEXT, value TEXT);
             CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);";
        // A plain MBTiles (as written by other tools)
        let mb = dir.path().join("plain.mbtiles");
        sqlite(&mb, tiles);
        assert!(check_replaceable(&mb).is_ok());
        // A GeoPackage, even with a tile table named `tiles`, under an output name
        let gpkg = dir.path().join("areas.pmtiles");
        sqlite(
            &gpkg,
            &format!(
                "PRAGMA application_id = 1196444487;
                 CREATE TABLE gpkg_contents (table_name TEXT PRIMARY KEY, data_type TEXT);
                 {tiles}"
            ),
        );
        let e = check_replaceable(&gpkg).unwrap_err().to_string();
        assert!(e.contains("not MBTiles"), "{e}");
        let before = std::fs::read(&gpkg).unwrap();
        assert!(create(&gpkg, TileType::Mvt).is_err());
        assert_eq!(std::fs::read(&gpkg).unwrap(), before);
        // Other databases
        for (name, sql) in [
            (
                "a.mbtiles",
                "CREATE TABLE features (id INTEGER, geom BLOB);",
            ),
            (
                "b.mbtiles",
                "CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);",
            ),
            (
                "c.mbtiles",
                "CREATE TABLE metadata (name TEXT, value TEXT);
                 CREATE TABLE tiles (z INTEGER, x INTEGER, y INTEGER, data BLOB);",
            ),
        ] {
            let p = dir.path().join(name);
            sqlite(&p, sql);
            let e = check_replaceable(&p).unwrap_err().to_string();
            assert!(e.contains("not MBTiles"), "{name}: {e}");
        }
    }
}
