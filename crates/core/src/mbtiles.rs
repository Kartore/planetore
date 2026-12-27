//! MBTiles output (MBTiles 1.3, with the same table layout as Planetiler's compact format).
//!
//! - `tiles_data(tile_data_id, tile_data)`: tile contents (gzipped MVT)
//! - `tiles_shallow(zoom_level, tile_column, tile_row, tile_data_id)`: one row per tile; small
//!   duplicate tiles (ocean or land fills) share a `tile_data_id`
//! - `tiles`: view joining the two (readable per the MBTiles spec)
//! - `tile_row` is TMS order (counted from the south)

use crate::fasthash::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::output::{TileWriter, Written};
use crate::pmtiles::{DEDUP_MAX_LEN, TileCompression, TileType, WriterOptions, content_hash};
use crate::tileid::{TileCoord, tile_id_to_zxy};

const SCHEMA: &str = "
CREATE TABLE metadata (name TEXT, value TEXT);
CREATE TABLE tiles_data (tile_data_id INTEGER PRIMARY KEY, tile_data BLOB);
CREATE TABLE tiles_shallow (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data_id INTEGER);
CREATE VIEW tiles AS
  SELECT tiles_shallow.zoom_level AS zoom_level,
         tiles_shallow.tile_column AS tile_column,
         tiles_shallow.tile_row AS tile_row,
         tiles_data.tile_data AS tile_data
  FROM tiles_shallow JOIN tiles_data ON tiles_shallow.tile_data_id = tiles_data.tile_data_id;
";

/// MBTiles writer. Writes to a temporary file in the same directory and replaces the output path
/// in `finish` (a failure leaves the previous output intact).
pub struct Writer {
    conn: Option<Connection>,
    path: PathBuf,
    /// Removed unless finished, on signals too.
    tmp: Option<crate::paths::Temp>,
    dedup: HashMap<(u64, u64), i64>,
    next_id: i64,
    addressed: u64,
    last_tile_id: Option<u64>,
}

impl Writer {
    pub fn create(path: &Path) -> Result<Self> {
        // A new empty file (never one that existed), which SQLite takes as a new database
        let (file, tmp) = crate::paths::Temp::file_beside(path)
            .with_context(|| format!("create {}", path.display()))?;
        drop(file);
        let conn = Connection::open(tmp.path())
            .with_context(|| format!("create {}", tmp.path().display()))?;
        // Nobody reads the temp file until it is finished, so no journal and no syncing.
        conn.execute_batch(
            "PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA temp_store = MEMORY;
             PRAGMA page_size = 8192;
             PRAGMA cache_size = -262144;",
        )?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch("BEGIN")?;
        Ok(Self {
            conn: Some(conn),
            path: path.to_path_buf(),
            tmp: Some(tmp),
            dedup: HashMap::default(),
            next_id: 0,
            addressed: 0,
            last_tile_id: None,
        })
    }

    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("writer is open")
    }
}

impl TileWriter for Writer {
    fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        anyhow::ensure!(run > 0, "run length must be positive");
        if let Some(last) = self.last_tile_id {
            anyhow::ensure!(
                first > last,
                "tiles must be added in tile id order ({first} after {last})"
            );
        }
        self.last_tile_id = Some(first + run as u64 - 1);
        self.addressed += run as u64;

        // Small tiles (full tiles etc.) with identical content share one data row.
        let key = (data.len() <= DEDUP_MAX_LEN).then(|| content_hash(data));
        let id = match key.and_then(|k| self.dedup.get(&k).copied()) {
            Some(id) => id,
            None => {
                let id = self.next_id;
                self.next_id += 1;
                self.conn()
                    .prepare_cached(
                        "INSERT INTO tiles_data (tile_data_id, tile_data) VALUES (?1, ?2)",
                    )?
                    .execute(params![id, data])?;
                if let Some(k) = key {
                    self.dedup.insert(k, id);
                }
                id
            }
        };
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO tiles_shallow (zoom_level, tile_column, tile_row, tile_data_id) VALUES (?1, ?2, ?3, ?4)",
        )?;
        for t in first..first + run as u64 {
            let (z, x, y) = tile_id_to_zxy(t);
            let row = (1u32 << z) - 1 - y;
            stmt.execute(params![z, x, row, id])?;
        }
        Ok(())
    }

    fn tile_count(&self) -> u64 {
        self.addressed
    }

    fn finish(mut self: Box<Self>, opts: &WriterOptions) -> Result<Written> {
        let conn = self.conn.take().expect("writer is open");
        // Build indexes after writing, so Hilbert-order inserts do not scatter B-tree writes.
        conn.execute_batch(
            "CREATE UNIQUE INDEX tiles_shallow_index ON tiles_shallow (zoom_level, tile_column, tile_row);
             CREATE UNIQUE INDEX name ON metadata (name);",
        )?;
        {
            let mut stmt = conn.prepare("INSERT INTO metadata (name, value) VALUES (?1, ?2)")?;
            for (k, v) in metadata_rows(opts) {
                stmt.execute(params![k, v])?;
            }
        }
        conn.execute_batch("COMMIT")?;
        conn.close().map_err(|(_, e)| e)?;
        crate::output::check_commit(&self.path)?;
        self.tmp.take().expect("not finished").persist(&self.path)?;
        Ok(Written {
            tiles: self.addressed,
            tile_entries: self.addressed,
            tile_contents: self.next_id as u64,
            bytes: None,
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Close before the temp file is removed (dropped after this, unless finished)
        drop(self.conn.take());
    }
}

/// Rows of the MBTiles `metadata` table. `vector_layers` goes into `json`; other strings and
/// numbers are stored as is.
fn metadata_rows(opts: &WriterOptions) -> Vec<(String, String)> {
    // Round to 1e-7 degrees, as in the PMTiles header.
    let r = |v: f64| (v * 1e7).round() / 1e7;
    let b = opts.bounds.map(r);
    let mut rows = vec![
        (
            "format".to_string(),
            opts.tile_type.mbtiles_format().to_string(),
        ),
        (
            "bounds".to_string(),
            format!("{},{},{},{}", b[0], b[1], b[2], b[3]),
        ),
        (
            "center".to_string(),
            format!(
                "{},{},{}",
                r(opts.center.0),
                r(opts.center.1),
                opts.center.2
            ),
        ),
        ("minzoom".to_string(), opts.min_zoom.to_string()),
        ("maxzoom".to_string(), opts.max_zoom.to_string()),
    ];
    let mut json = serde_json::Map::new();
    if let Some(m) = opts.metadata.as_object() {
        for (k, v) in m {
            if k == "vector_layers" {
                json.insert(k.clone(), v.clone());
                continue;
            }
            if rows.iter().any(|(n, _)| n == k) {
                continue;
            }
            match v {
                serde_json::Value::Null => {}
                serde_json::Value::String(s) => rows.push((k.clone(), s.clone())),
                v => rows.push((k.clone(), v.to_string())),
            }
        }
    }
    rows.push((
        "json".to_string(),
        serde_json::Value::Object(json).to_string(),
    ));
    rows
}

/// MBTiles reader (for checks, tests and conversion).
pub struct Reader {
    conn: Connection,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("open {}", path.display()))?;
        Ok(Self { conn })
    }

    /// Passes every tile to `f(tile ID, data)` in tile ID order, holding one tile at a time.
    ///
    /// Fetching tiles one by one by coordinates is slow because SQLite re-parses the statement for
    /// each value (12 s for the 1.09M tiles of Hokkaido OMT). Instead, coordinates and content keys
    /// (`tiles_data` ID for compact format, rowid for plain tables) are read in one query and sorted,
    /// and contents are fetched by primary key. Repeated identical content (full ocean/land tiles) is
    /// not fetched again.
    pub fn for_each_tile(&self, mut f: impl FnMut(u64, &[u8]) -> Result<()>) -> Result<()> {
        let kind = |name: &str| -> Result<Option<String>> {
            Ok(self
                .conn
                .query_row(
                    "SELECT type FROM sqlite_master WHERE name = ?1",
                    [name],
                    |r| r.get(0),
                )
                .optional()?)
        };
        let (scan, fetch) = if kind("tiles_shallow")?.as_deref() == Some("table")
            && kind("tiles_data")?.as_deref() == Some("table")
            && kind("tiles")?.as_deref() == Some("view")
        {
            (
                "SELECT zoom_level, tile_column, tile_row, tile_data_id FROM tiles_shallow",
                "SELECT tile_data FROM tiles_data WHERE tile_data_id = ?1",
            )
        } else if kind("tiles")?.as_deref() == Some("table") {
            (
                "SELECT zoom_level, tile_column, tile_row, rowid FROM tiles",
                "SELECT tile_data FROM tiles WHERE rowid = ?1",
            )
        } else {
            // Other layouts (e.g. mbutil's map/images view) are fetched by coordinates.
            for id in self.tile_ids()? {
                let t = TileCoord::from_tile_id(id);
                let data = self
                    .tile(t)?
                    .with_context(|| format!("tile {t} disappeared"))?;
                f(id, &data)?;
            }
            return Ok(());
        };
        let mut keys: Vec<(u64, i64)> = Vec::new();
        {
            let mut stmt = self.conn.prepare(scan)?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let (z, x, row, key): (u8, u32, u32, i64) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                keys.push((tms_tile_id(z, x, row)?, key));
            }
        }
        keys.sort_unstable();
        let mut stmt = self.conn.prepare(fetch)?;
        let mut last: Option<(i64, Vec<u8>)> = None;
        for (id, key) in keys {
            if last.as_ref().is_none_or(|(k, _)| *k != key) {
                let data: Vec<u8> = stmt
                    .query_row([key], |r| r.get(0))
                    .with_context(|| format!("tile {}", TileCoord::from_tile_id(id)))?;
                last = Some((key, data));
            }
            f(id, &last.as_ref().unwrap().1)?;
        }
        Ok(())
    }

    /// Rows of the `metadata` table.
    pub fn metadata(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, value FROM metadata ORDER BY name")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// All tiles (XYZ orientation), in tile ID order.
    pub fn tiles(&self) -> Result<Vec<(TileCoord, Vec<u8>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles")?;
        let rows = stmt.query_map([], |r| {
            let z: u8 = r.get(0)?;
            let x: u32 = r.get(1)?;
            let row: u32 = r.get(2)?;
            Ok((
                TileCoord {
                    z,
                    x,
                    y: (1u32 << z) - 1 - row,
                },
                r.get(3)?,
            ))
        })?;
        let mut out: Vec<(TileCoord, Vec<u8>)> = rows.collect::<rusqlite::Result<_>>()?;
        out.sort_by_key(|(t, _)| t.tile_id());
        Ok(out)
    }

    /// One tile (XYZ orientation).
    pub fn tile(&self, t: TileCoord) -> Result<Option<Vec<u8>>> {
        let row = (1u32 << t.z) - 1 - t.y;
        let mut stmt = self.conn.prepare_cached(
            "SELECT tile_data FROM tiles WHERE zoom_level = ?1 AND tile_column = ?2 AND tile_row = ?3",
        )?;
        let mut rows = stmt.query(params![t.z, t.x, row])?;
        Ok(match rows.next()? {
            Some(r) => Some(r.get(0)?),
            None => None,
        })
    }

    /// Tile IDs of all tiles, ascending.
    pub fn tile_ids(&self) -> Result<Vec<u64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT zoom_level, tile_column, tile_row FROM tiles")?;
        let rows = stmt.query_map([], |r| {
            let z: u8 = r.get(0)?;
            let x: u32 = r.get(1)?;
            let row: u32 = r.get(2)?;
            Ok((z, x, row))
        })?;
        let mut ids = Vec::new();
        for r in rows {
            let (z, x, row) = r?;
            ids.push(tms_tile_id(z, x, row)?);
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Builds writer options (zooms, bounds, center, and the remaining entries as JSON) from the
    /// `metadata` table. `format` is not needed in PMTiles metadata but kept to match planetore's
    /// PMTiles. The contents of `json` (`vector_layers` etc.) are expanded into JSON entries.
    pub fn writer_options(&self) -> Result<WriterOptions> {
        let rows: HashMap<String, String> = self.metadata()?.into_iter().collect();
        let nums = |k: &str| -> Option<Vec<f64>> {
            let v: Vec<f64> = rows
                .get(k)?
                .split(',')
                .map(|p| p.trim().parse().ok())
                .collect::<Option<_>>()?;
            Some(v)
        };
        let (zmin, zmax): (Option<u8>, Option<u8>) = self.conn.query_row(
            "SELECT MIN(zoom_level), MAX(zoom_level) FROM tiles",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let min_zoom = rows
            .get("minzoom")
            .and_then(|v| v.trim().parse().ok())
            .or(zmin)
            .unwrap_or(0);
        let max_zoom = rows
            .get("maxzoom")
            .and_then(|v| v.trim().parse().ok())
            .or(zmax)
            .unwrap_or(min_zoom);
        let bounds = match nums("bounds") {
            Some(b) if b.len() == 4 => [b[0], b[1], b[2], b[3]],
            _ => [-180.0, -85.051129, 180.0, 85.051129],
        };
        let center = match nums("center") {
            Some(c) if c.len() == 3 => (c[0], c[1], c[2] as u8),
            Some(c) if c.len() == 2 => (c[0], c[1], min_zoom),
            _ => (
                (bounds[0] + bounds[2]) / 2.0,
                (bounds[1] + bounds[3]) / 2.0,
                min_zoom,
            ),
        };
        let tile_type = match rows.get("format").map(|f| f.trim()) {
            Some("mlt") => TileType::Mlt,
            _ => TileType::Mvt,
        };
        let mut metadata = serde_json::Map::new();
        let mut names: Vec<&String> = rows.keys().collect();
        names.sort();
        for k in names {
            let v = &rows[k];
            match k.as_str() {
                "bounds" | "center" | "minzoom" | "maxzoom" => {}
                "json" => {
                    if let Ok(serde_json::Value::Object(m)) = serde_json::from_str(v) {
                        metadata.extend(m);
                    }
                }
                _ => {
                    metadata.insert(k.clone(), serde_json::Value::String(v.clone()));
                }
            }
        }
        Ok(WriterOptions {
            min_zoom,
            max_zoom,
            bounds,
            center,
            metadata: serde_json::Value::Object(metadata),
            tile_compression: TileCompression::Gzip,
            tile_type,
        })
    }
}

/// Checks, opening read-only, that an SQLite file has the MBTiles tables (a `metadata` table with
/// `name` and `value`, a `tiles` table or view with the tile columns) and is not a GeoPackage.
/// Used before replacing an existing output; the error says what is missing.
pub fn check_mbtiles_tables(path: &Path) -> std::result::Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open it: {e}"))?;
    let sql = |e: rusqlite::Error| format!("cannot read its tables: {e}");
    // 0 or "MPBX" (MBTiles 1.3 allows setting it); "GPKG" / "GP1x" is a GeoPackage
    let app_id: i64 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(sql)?;
    if app_id != 0 && app_id != 0x4d50_4258 {
        let tag: String = (app_id as u32)
            .to_be_bytes()
            .iter()
            .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
            .collect();
        return Err(format!("application_id is '{tag}'"));
    }
    let gpkg: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name IN ('gpkg_contents', 'gpkg_spatial_ref_sys')",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if gpkg > 0 {
        return Err("it has GeoPackage tables".into());
    }
    let columns = |table: &str| -> std::result::Result<Vec<String>, String> {
        let mut st = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(sql)?;
        let names = st
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(sql)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql)?;
        Ok(names)
    };
    for (table, want) in [
        ("metadata", &["name", "value"][..]),
        (
            "tiles",
            &["zoom_level", "tile_column", "tile_row", "tile_data"][..],
        ),
    ] {
        let have = columns(table)?;
        if have.is_empty() {
            return Err(format!("no `{table}` table"));
        }
        let missing: Vec<&str> = want
            .iter()
            .copied()
            .filter(|c| !have.iter().any(|h| h.eq_ignore_ascii_case(c)))
            .collect();
        if !missing.is_empty() {
            return Err(format!("`{table}` has no column {}", missing.join(", ")));
        }
    }
    Ok(())
}

/// Whether the file is MBTiles (SQLite), judged by its leading bytes.
pub fn is_mbtiles(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut head = [0u8; 16];
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let n = f.read(&mut head)?;
    Ok(n == 16 && &head == b"SQLite format 3\0")
}

/// Copies PMTiles, MBTiles or a `{z}/{x}/{y}.pbf` directory into the format of `dst` (by
/// extension). Tiles are compressed with `compression` (if `None`: same as the source for
/// PMTiles, gzip from MBTiles and directories; non-gzip MBTiles tiles are gzipped). With
/// `tile_type`, tiles are converted to that format (MVT / MLT).
pub fn convert(
    src: &Path,
    dst: &Path,
    compression: Option<TileCompression>,
    tile_type: Option<TileType>,
) -> Result<Written> {
    if tile_type.is_some() && (src.is_dir() || is_mbtiles(src)?) {
        // Convert via an uncompressed temporary PMTiles.
        let dir = tempfile::tempdir()?;
        let _cleanup = crate::cleanup::Registered::new(dir.path());
        let tmp = dir.path().join("converted.pmtiles");
        convert(src, &tmp, Some(TileCompression::None), None)?;
        let compression = compression.or(Some(TileCompression::Gzip));
        return crate::pmtiles::merge_files(&[&tmp], dst, compression, tile_type);
    }
    if src.is_dir() {
        return crate::files::convert_dir(src, dst, compression);
    }
    if !is_mbtiles(src)? {
        return crate::pmtiles::merge_files(&[src], dst, compression, tile_type);
    }
    let r = Reader::open(src)?;
    let mut opts = r.writer_options()?;
    opts.tile_compression =
        crate::output::compression_for(dst, compression, TileCompression::Gzip)?;
    let mut w = crate::output::create(dst, opts.tile_type)?;
    r.for_each_tile(|id, data| w.add_run(id, 1, &opts.tile_compression.apply(data)?))?;
    w.finish(&opts)
}

/// Tile ID of MBTiles coordinates (TMS orientation).
fn tms_tile_id(z: u8, x: u32, row: u32) -> Result<u64> {
    anyhow::ensure!(
        z <= 31 && x < (1u32 << z) && row < (1u32 << z),
        "bad tile {z}/{x}/{row} (TMS)"
    );
    Ok(TileCoord {
        z,
        x,
        y: (1u32 << z) - 1 - row,
    }
    .tile_id())
}

/// Opens PMTiles directly, and MBTiles or `{z}/{x}/{y}.pbf` directories by copying them into a
/// temporary PMTiles (for inspection). The temp file is deleted after opening; the mmap stays
/// valid.
pub fn open_as_pmtiles(path: &Path) -> Result<crate::pmtiles::PmtilesReader> {
    let dir = tempfile::tempdir()?;
    let _cleanup = crate::cleanup::Registered::new(dir.path());
    let tmp = dir.path().join("converted.pmtiles");
    if path.is_dir() {
        crate::files::convert_dir(path, &tmp, None)?;
        return crate::pmtiles::PmtilesReader::open(&tmp);
    }
    if !is_mbtiles(path)? {
        return crate::pmtiles::PmtilesReader::open(path);
    }
    convert(path, &tmp, None, None)?;
    crate::pmtiles::PmtilesReader::open(&tmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> WriterOptions {
        WriterOptions {
            min_zoom: 0,
            max_zoom: 2,
            bounds: [-180.0, -85.0, 180.0, 41.300000000000004],
            center: (142.64999999999998, 0.0, 0),
            metadata: serde_json::json!({
                "name": "test",
                "attribution": "<a>x</a>",
                "description": null,
                "vector_layers": [{"id": "roads"}],
            }),
            tile_compression: TileCompression::Gzip,
            tile_type: Default::default(),
        }
    }

    #[test]
    fn a_failed_finish_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mbtiles");
        let mut w: Box<dyn TileWriter> = Box::new(Writer::create(&path).unwrap());
        // The output path is a non-empty directory, so the final rename fails.
        std::fs::create_dir_all(path.join("x")).unwrap();
        w.add_tile(TileCoord { z: 0, x: 0, y: 0 }, b"a").unwrap();
        assert!(w.finish(&opts()).is_err());
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["out.mbtiles"]);
    }

    #[test]
    fn writes_and_reads_tiles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mbtiles");
        let mut w: Box<dyn TileWriter> = Box::new(Writer::create(&path).unwrap());
        let t = |z, x, y| TileCoord { z, x, y };
        w.add_tile(t(0, 0, 0), b"a").unwrap();
        // The 4 z1 tiles share content.
        w.add_run(t(1, 0, 0).tile_id(), 4, b"sea").unwrap();
        w.add_tile(t(2, 1, 0), b"b").unwrap();
        w.add_tile(t(2, 3, 3), b"sea").unwrap();
        assert!(w.add_tile(t(2, 0, 0), b"c").is_err(), "out of order");
        let written = w.finish(&opts()).unwrap();
        assert_eq!(written.tile_entries, 7);
        assert_eq!(written.tile_contents, 3);
        // No temporary files are left.
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["out.mbtiles"]);

        let r = Reader::open(&path).unwrap();
        let tiles = r.tiles().unwrap();
        assert_eq!(tiles.len(), 7);
        assert_eq!(r.tile(t(0, 0, 0)).unwrap().as_deref(), Some(&b"a"[..]));
        assert_eq!(r.tile(t(2, 1, 0)).unwrap().as_deref(), Some(&b"b"[..]));
        assert_eq!(r.tile(t(2, 3, 3)).unwrap().as_deref(), Some(&b"sea"[..]));
        assert_eq!(r.tile(t(2, 2, 2)).unwrap(), None);
        for (x, y) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            assert_eq!(r.tile(t(1, x, y)).unwrap().as_deref(), Some(&b"sea"[..]));
        }
        // Stored in TMS order (z2 y=0 is tile_row=3).
        let row: u32 = r
            .conn
            .query_row(
                "SELECT tile_row FROM tiles_shallow WHERE zoom_level = 2 AND tile_column = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(row, 3);

        let meta: HashMap<_, _> = r.metadata().unwrap().into_iter().collect();
        assert_eq!(meta["format"], "pbf");
        assert_eq!(meta["name"], "test");
        assert_eq!(meta["attribution"], "<a>x</a>");
        assert_eq!(meta["minzoom"], "0");
        assert_eq!(meta["maxzoom"], "2");
        assert_eq!(meta["bounds"], "-180,-85,180,41.3");
        assert_eq!(meta["center"], "142.65,0,0");
        assert!(!meta.contains_key("description"));
        let json: serde_json::Value = serde_json::from_str(&meta["json"]).unwrap();
        assert_eq!(json["vector_layers"][0]["id"], "roads");
    }

    #[test]
    fn converts_between_formats() {
        let dir = tempfile::tempdir().unwrap();
        let mb = dir.path().join("a.mbtiles");
        let mut w: Box<dyn TileWriter> = Box::new(Writer::create(&mb).unwrap());
        let t = |z, x, y| TileCoord { z, x, y };
        let gz = |s: &[u8]| crate::pmtiles::gzip(s);
        w.add_tile(t(0, 0, 0), &gz(b"a")).unwrap();
        w.add_run(t(1, 0, 0).tile_id(), 4, &gz(b"sea")).unwrap();
        w.add_tile(t(2, 1, 0), &gz(b"b")).unwrap();
        w.finish(&opts()).unwrap();
        assert!(is_mbtiles(&mb).unwrap());

        // MBTiles -> PMTiles -> MBTiles preserves contents.
        let pm = dir.path().join("b.pmtiles");
        let written = convert(&mb, &pm, None, None).unwrap();
        assert_eq!(written.tiles, 6);
        assert!(!is_mbtiles(&pm).unwrap());
        let r = crate::pmtiles::PmtilesReader::open(&pm).unwrap();
        assert_eq!(r.header.max_zoom, 2);
        assert_eq!(r.header.min_lon_e7, -1_800_000_000);
        let m = r.metadata().unwrap();
        assert_eq!(m["name"], "test");
        assert_eq!(m["vector_layers"][0]["id"], "roads");
        assert_eq!(m["format"], "pbf");
        assert!(m.get("json").is_none());
        let pm_tiles: Vec<(TileCoord, Vec<u8>)> = r
            .tiles()
            .unwrap()
            .into_iter()
            .map(|(t, d)| (t, d.to_vec()))
            .collect();
        assert_eq!(pm_tiles, Reader::open(&mb).unwrap().tiles().unwrap());

        let mb2 = dir.path().join("c.mbtiles");
        convert(&pm, &mb2, None, None).unwrap();
        let a = Reader::open(&mb).unwrap();
        let b = Reader::open(&mb2).unwrap();
        assert_eq!(a.tiles().unwrap(), b.tiles().unwrap());
        assert_eq!(a.metadata().unwrap(), b.metadata().unwrap());

        let r = open_as_pmtiles(&mb).unwrap();
        assert_eq!(r.tile(t(2, 1, 0)).unwrap().as_deref(), Some(&b"b"[..]));
    }

    /// MBTiles without gzip (as made by other tools).
    #[test]
    fn converts_uncompressed_mbtiles() {
        let dir = tempfile::tempdir().unwrap();
        let mb = dir.path().join("plain.mbtiles");
        let conn = Connection::open(&mb).unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata (name TEXT, value TEXT);
             CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);
             INSERT INTO tiles VALUES (3, 2, 5, x'0102');
             INSERT INTO tiles VALUES (0, 0, 0, x'03');",
        )
        .unwrap();
        drop(conn);
        let pm = dir.path().join("plain.pmtiles");
        convert(&mb, &pm, None, None).unwrap();
        let r = crate::pmtiles::PmtilesReader::open(&pm).unwrap();
        assert_eq!((r.header.min_zoom, r.header.max_zoom), (0, 3));
        // TMS row 5 is XYZ y = 2.
        assert_eq!(
            r.tile(TileCoord { z: 3, x: 2, y: 2 }).unwrap().as_deref(),
            Some(&[1u8, 2][..])
        );
    }

    /// mbutil layout (`map` and `images` tables joined by a `tiles` view) is read by coordinates.
    #[test]
    fn converts_mbutil_style_mbtiles() {
        let dir = tempfile::tempdir().unwrap();
        let mb = dir.path().join("mbutil.mbtiles");
        let conn = Connection::open(&mb).unwrap();
        conn.execute_batch(
            "CREATE TABLE metadata (name TEXT, value TEXT);
             CREATE TABLE map (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_id TEXT);
             CREATE TABLE images (tile_data BLOB, tile_id TEXT);
             CREATE VIEW tiles AS SELECT map.zoom_level AS zoom_level, map.tile_column AS tile_column,
               map.tile_row AS tile_row, images.tile_data AS tile_data
               FROM map JOIN images ON images.tile_id = map.tile_id;
             INSERT INTO images VALUES (x'0102', 'a'), (x'03', 'b');
             INSERT INTO map VALUES (3, 2, 5, 'a'), (1, 0, 0, 'b'), (1, 1, 0, 'b');",
        )
        .unwrap();
        drop(conn);
        let pm = dir.path().join("mbutil.pmtiles");
        convert(&mb, &pm, None, None).unwrap();
        let r = crate::pmtiles::PmtilesReader::open(&pm).unwrap();
        assert_eq!(r.header.addressed_tiles, 3);
        assert_eq!(
            r.tile(TileCoord { z: 3, x: 2, y: 2 }).unwrap().as_deref(),
            Some(&[1u8, 2][..])
        );
        assert_eq!(
            r.tile(TileCoord { z: 1, x: 1, y: 1 }).unwrap().as_deref(),
            Some(&[3u8][..])
        );
    }

    #[test]
    fn unfinished_writer_keeps_old_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mbtiles");
        std::fs::write(&path, b"old").unwrap();
        {
            let mut w = Writer::create(&path).unwrap();
            w.add_tile(TileCoord { z: 0, x: 0, y: 0 }, b"a").unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
