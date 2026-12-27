//! PMTiles v3 writing and reading.
//!
//! Call `add_tile` in tile ID order. Identical tiles are stored once, and consecutive identical
//! tiles become one run_length entry (clustered).
//!
//! File layout: header + root directory (reserved in the first 16 KiB) -> tiles -> metadata ->
//! leaf directories. The root directory space is reserved up front so tiles can be streamed.

use crate::fasthash::HashMap;
use std::fs::File;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use flate2::Compression;
use flate2::read::GzDecoder;

use crate::tileid::TileCoord;
use crate::varint::{Reader, write_varint};

pub const HEADER_LEN: usize = 127;
const ROOT_LIMIT: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub tile_id: u64,
    pub offset: u64,
    pub length: u32,
    pub run_length: u32,
}

/// PMTiles header.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Header {
    pub root_offset: u64,
    pub root_length: u64,
    pub metadata_offset: u64,
    pub metadata_length: u64,
    pub leaf_offset: u64,
    pub leaf_length: u64,
    pub data_offset: u64,
    pub data_length: u64,
    pub addressed_tiles: u64,
    pub tile_entries: u64,
    pub tile_contents: u64,
    pub clustered: bool,
    pub internal_compression: u8,
    pub tile_compression: u8,
    pub tile_type: u8,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Degrees × 1e7.
    pub min_lon_e7: i32,
    pub min_lat_e7: i32,
    pub max_lon_e7: i32,
    pub max_lat_e7: i32,
    pub center_zoom: u8,
    pub center_lon_e7: i32,
    pub center_lat_e7: i32,
}

impl Header {
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0..7].copy_from_slice(b"PMTiles");
        b[7] = 3;
        let u64s = [
            self.root_offset,
            self.root_length,
            self.metadata_offset,
            self.metadata_length,
            self.leaf_offset,
            self.leaf_length,
            self.data_offset,
            self.data_length,
            self.addressed_tiles,
            self.tile_entries,
            self.tile_contents,
        ];
        for (i, v) in u64s.iter().enumerate() {
            b[8 + i * 8..16 + i * 8].copy_from_slice(&v.to_le_bytes());
        }
        b[96] = self.clustered as u8;
        b[97] = self.internal_compression;
        b[98] = self.tile_compression;
        b[99] = self.tile_type;
        b[100] = self.min_zoom;
        b[101] = self.max_zoom;
        b[102..106].copy_from_slice(&self.min_lon_e7.to_le_bytes());
        b[106..110].copy_from_slice(&self.min_lat_e7.to_le_bytes());
        b[110..114].copy_from_slice(&self.max_lon_e7.to_le_bytes());
        b[114..118].copy_from_slice(&self.max_lat_e7.to_le_bytes());
        b[118] = self.center_zoom;
        b[119..123].copy_from_slice(&self.center_lon_e7.to_le_bytes());
        b[123..127].copy_from_slice(&self.center_lat_e7.to_le_bytes());
        b
    }

    /// Whether the sections the header points to (directories, metadata, tile data) fit in the
    /// file. If not, reports the file as truncated (e.g. an incomplete copy or download).
    pub fn check_sections(&self, file_len: u64) -> Result<()> {
        for (name, offset, len) in [
            ("root directory", self.root_offset, self.root_length),
            ("metadata", self.metadata_offset, self.metadata_length),
            ("leaf directories", self.leaf_offset, self.leaf_length),
            ("tile data", self.data_offset, self.data_length),
        ] {
            let end = offset.checked_add(len);
            if end.is_none_or(|end| end > file_len) {
                bail!(
                    "the file is cut short or damaged: the header puts the {name} at bytes \
                     {offset}..{}, but the file has {file_len} bytes (an incomplete copy or download?)",
                    offset.saturating_add(len)
                );
            }
        }
        Ok(())
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        ensure!(b.starts_with(b"PMTiles"), "not a PMTiles file");
        ensure!(b.len() >= HEADER_LEN, "header is too short");
        ensure!(b[7] == 3, "unsupported PMTiles version {}", b[7]);
        let u = |i: usize| u64::from_le_bytes(b[8 + i * 8..16 + i * 8].try_into().unwrap());
        let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Ok(Self {
            root_offset: u(0),
            root_length: u(1),
            metadata_offset: u(2),
            metadata_length: u(3),
            leaf_offset: u(4),
            leaf_length: u(5),
            data_offset: u(6),
            data_length: u(7),
            addressed_tiles: u(8),
            tile_entries: u(9),
            tile_contents: u(10),
            clustered: b[96] == 1,
            internal_compression: b[97],
            tile_compression: b[98],
            tile_type: b[99],
            min_zoom: b[100],
            max_zoom: b[101],
            min_lon_e7: i32_at(102),
            min_lat_e7: i32_at(106),
            max_lon_e7: i32_at(110),
            max_lat_e7: i32_at(114),
            center_zoom: b[118],
            center_lon_e7: i32_at(119),
            center_lat_e7: i32_at(123),
        })
    }
}

pub const COMPRESSION_NONE: u8 = 1;
pub const COMPRESSION_GZIP: u8 = 2;
pub const TILE_TYPE_MVT: u8 = 1;
pub use crate::mlt::TILE_TYPE_MLT;

/// Tile format.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TileType {
    /// Mapbox Vector Tile
    #[default]
    Mvt,
    /// MapLibre Tile (read by MapLibre GL JS 5.12+ with `"encoding": "mlt"` on the source).
    Mlt,
}

impl TileType {
    /// Value in the PMTiles header.
    pub fn header_value(self) -> u8 {
        match self {
            Self::Mvt => TILE_TYPE_MVT,
            Self::Mlt => TILE_TYPE_MLT,
        }
    }

    pub fn from_header(v: u8) -> Option<Self> {
        match v {
            TILE_TYPE_MVT => Some(Self::Mvt),
            TILE_TYPE_MLT => Some(Self::Mlt),
            _ => None,
        }
    }

    /// `mvt` / `mlt` (same as the command-line argument).
    pub fn name(self) -> &'static str {
        match self {
            Self::Mvt => "mvt",
            Self::Mlt => "mlt",
        }
    }

    /// `format` in the MBTiles `metadata` table.
    pub fn mbtiles_format(self) -> &'static str {
        match self {
            Self::Mvt => "pbf",
            Self::Mlt => "mlt",
        }
    }

    /// `encoding` of a MapLibre source.
    pub fn encoding(self) -> &'static str {
        self.name()
    }

    /// Converts an uncompressed tile to MVT (transcoding MLT).
    pub fn to_mvt(self, raw: Vec<u8>) -> Result<Vec<u8>> {
        match self {
            Self::Mvt => Ok(raw),
            Self::Mlt => crate::mlt::to_mvt(&raw),
        }
    }

    /// Converts an uncompressed tile to format `to` (borrowed if already in that format).
    pub fn convert<'a>(self, data: &'a [u8], to: Self) -> Result<std::borrow::Cow<'a, [u8]>> {
        use std::borrow::Cow;
        Ok(match (self, to) {
            (Self::Mvt, Self::Mlt) => Cow::Owned(crate::mlt::from_mvt(data)?),
            (Self::Mlt, Self::Mvt) => Cow::Owned(crate::mlt::to_mvt(data)?),
            _ => Cow::Borrowed(data),
        })
    }
}

impl std::str::FromStr for TileType {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "mvt" | "pbf" => Ok(Self::Mvt),
            "mlt" => Ok(Self::Mlt),
            _ => bail!("tile type must be mvt or mlt, got '{s}'"),
        }
    }
}

/// Decompresses a tile per the header's compression and returns it as MVT (MLT is transcoded,
/// since the inspection tools read MVT).
pub fn tile_as_mvt(header: &Header, data: &[u8]) -> Result<Vec<u8>> {
    let raw = match header.tile_compression {
        COMPRESSION_GZIP => gunzip(data)?,
        COMPRESSION_NONE => data.to_vec(),
        c => bail!("unsupported tile compression {c}"),
    };
    match TileType::from_header(header.tile_type) {
        Some(TileType::Mlt) => crate::mlt::to_mvt(&raw),
        _ => Ok(raw),
    }
}

/// Part file metadata: which part it is (`"K/N"`, 1-based).
pub const PART_KEY: &str = "planetore:part";
/// Part file metadata: which build it belongs to (hash of the schema and options).
pub const BUILD_KEY: &str = "planetore:build";
/// Metadata: planetore commit that produced the output (like Planetiler's `planetiler:githash`).
pub const GIT_HASH_KEY: &str = "planetore:githash";

/// Compression of written tiles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TileCompression {
    #[default]
    Gzip,
    /// Uncompressed (for hosts that cannot set `Content-Encoding`).
    None,
}

impl TileCompression {
    /// Value in the PMTiles header.
    pub fn header_value(self) -> u8 {
        match self {
            Self::Gzip => COMPRESSION_GZIP,
            Self::None => COMPRESSION_NONE,
        }
    }

    pub fn from_header(v: u8) -> Option<Self> {
        match v {
            COMPRESSION_GZIP => Some(Self::Gzip),
            COMPRESSION_NONE => Some(Self::None),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::None => "none",
        }
    }

    /// Converts a tile to this compression (gzip is detected by the first 2 bytes; MVT starts
    /// with 0x1a).
    pub fn apply(self, data: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
        use std::borrow::Cow;
        let gzipped = data.starts_with(&[0x1f, 0x8b]);
        Ok(match (self, gzipped) {
            (Self::Gzip, true) | (Self::None, false) => Cow::Borrowed(data),
            (Self::Gzip, false) => Cow::Owned(gzip(data)),
            (Self::None, true) => Cow::Owned(gunzip(data)?),
        })
    }
}

impl std::str::FromStr for TileCompression {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "gzip" => Ok(Self::Gzip),
            "none" => Ok(Self::None),
            _ => bail!("tile compression must be gzip or none, got '{s}'"),
        }
    }
}

/// gzip header (same as `GzEncoder`'s default: mtime 0, XFL 0, OS unknown 255).
const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];

thread_local! {
    /// Per-thread reusable deflate state and output buffer (creating them per tile costs more
    /// than compressing small tiles, due to table allocation and initialization).
    static DEFLATE: std::cell::RefCell<(flate2::Compress, Vec<u8>)> =
        std::cell::RefCell::new((
            flate2::Compress::new(Compression::default(), false),
            Vec::with_capacity(32 * 1024),
        ));
}

/// gzip-compresses `data`, producing the same bytes as `GzEncoder`.
///
/// Calls deflate in the same order as `GzEncoder` (feed all input with `None`, then `Finish` with
/// empty input, 32 KiB output chunks). A different call order changes a few bytes for poorly
/// compressible tiles.
pub fn gzip(data: &[u8]) -> Vec<u8> {
    gzip_capped(data, usize::MAX).expect("no cap")
}

/// Like [`gzip`], but stops once the output exceeds `cap` bytes and returns `Err(bytes so far)`
/// (when dropping oversized tiles we only need to know it is well over the limit).
/// `Ok` holds the same bytes as [`gzip`].
pub fn gzip_capped(data: &[u8], cap: usize) -> Result<Vec<u8>, usize> {
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    out.extend_from_slice(&GZIP_HEADER);
    let complete = DEFLATE.with(|state| {
        let mut state = state.borrow_mut();
        let (c, buf) = &mut *state;
        c.reset();
        buf.clear();
        let mut input = data;
        while !input.is_empty() {
            let before = c.total_in();
            c.compress_vec(input, buf, flate2::FlushCompress::None)
                .expect("deflate");
            input = &input[(c.total_in() - before) as usize..];
            out.extend_from_slice(buf);
            buf.clear();
            // Output never shrinks, so exceeding the cap here means the final size exceeds it too.
            if out.len() > cap {
                return Err(out.len());
            }
        }
        loop {
            let status = c
                .compress_vec(&[], buf, flate2::FlushCompress::Finish)
                .expect("deflate");
            out.extend_from_slice(buf);
            buf.clear();
            if status == flate2::Status::StreamEnd {
                break;
            }
        }
        Ok(())
    });
    complete?;
    let mut crc = flate2::Crc::new();
    crc.update(data);
    out.extend_from_slice(&crc.sum().to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    Ok(out)
}

pub fn gunzip(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    GzDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

pub fn serialize_directory(entries: &[Entry]) -> Vec<u8> {
    let mut b = Vec::with_capacity(entries.len() * 6 + 8);
    write_varint(&mut b, entries.len() as u64);
    let mut last = 0u64;
    for e in entries {
        write_varint(&mut b, e.tile_id - last);
        last = e.tile_id;
    }
    for e in entries {
        write_varint(&mut b, e.run_length as u64);
    }
    for e in entries {
        write_varint(&mut b, e.length as u64);
    }
    for (i, e) in entries.iter().enumerate() {
        if i > 0 && e.offset == entries[i - 1].offset + entries[i - 1].length as u64 {
            write_varint(&mut b, 0);
        } else {
            write_varint(&mut b, e.offset + 1);
        }
    }
    gzip(&b)
}

pub fn deserialize_directory(compressed: &[u8]) -> Result<Vec<Entry>> {
    let raw = gunzip(compressed)?;
    let mut r = Reader::new(&raw);
    let n = usize::try_from(r.varint()?).context("bad directory entry count")?;
    // Every entry needs at least four bytes (tile ID, run length, length and offset varints).
    // Reject a count that cannot fit before allocating: a damaged file must not be able to make
    // us reserve an arbitrary amount of memory.
    let remaining = raw.len() - r.pos;
    ensure!(
        n <= remaining / 4,
        "directory entry count {n} is too large for {remaining} bytes"
    );
    let mut entries = vec![
        Entry {
            tile_id: 0,
            offset: 0,
            length: 0,
            run_length: 0
        };
        n
    ];
    let mut last = 0u64;
    for e in entries.iter_mut() {
        last = last
            .checked_add(r.varint()?)
            .context("directory tile ID overflow")?;
        e.tile_id = last;
    }
    for e in entries.iter_mut() {
        e.run_length = u32::try_from(r.varint()?).context("directory run length is too large")?;
    }
    for e in entries.iter_mut() {
        e.length = u32::try_from(r.varint()?).context("directory entry length is too large")?;
    }
    for i in 0..n {
        let v = r.varint()?;
        entries[i].offset = if v == 0 && i > 0 {
            entries[i - 1]
                .offset
                .checked_add(entries[i - 1].length as u64)
                .context("directory offset overflow")?
        } else {
            v.checked_sub(1).context("bad directory offset")?
        };
    }
    Ok(entries)
}

/// Max entry count we try to fit in the root; above this, go straight to leaf directories.
const ROOT_TRY_MAX: usize = 1 << 20;

/// Builds the root and leaf directories.
///
/// `entries` returns the entries from the start on every call (re-read from the packed log kept
/// during writing, so all entries never need to be expanded into a `Vec`).
fn build_directories<I: Iterator<Item = Entry>>(
    n: usize,
    entries: impl Fn() -> I,
) -> (Vec<u8>, Vec<u8>) {
    build_directories_with(n, entries, LEAVES_AT_ONCE)
}

/// Leaves serialized (and compressed) in parallel at a time: planet has thousands, whose gzip
/// alone took seconds on one thread. Bounds the entries held expanded.
const LEAVES_AT_ONCE: usize = 256;

/// [`build_directories`], serializing `at_once` leaves in parallel at a time (the output does not
/// depend on it).
fn build_directories_with<I: Iterator<Item = Entry>>(
    n: usize,
    entries: impl Fn() -> I,
    at_once: usize,
) -> (Vec<u8>, Vec<u8>) {
    use rayon::prelude::*;
    if n <= ROOT_TRY_MAX {
        let all: Vec<Entry> = entries().collect();
        let root = serialize_directory(&all);
        if root.len() <= ROOT_LIMIT - HEADER_LEN {
            return (root, Vec::new());
        }
    }
    // A root entry takes a few bytes. Start from a leaf size giving about 4000 root entries, so
    // that even planet (tens of millions of entries) needs few full re-serializations.
    let mut leaf_size = 4096usize.max(n.div_ceil(4000));
    loop {
        let mut leaves = Vec::new();
        let mut root_entries = Vec::new();
        let mut it = entries();
        loop {
            let group: Vec<Vec<Entry>> = (0..at_once.max(1))
                .map(|_| it.by_ref().take(leaf_size).collect::<Vec<Entry>>())
                .take_while(|chunk| !chunk.is_empty())
                .collect();
            if group.is_empty() {
                break;
            }
            let serialized: Vec<Vec<u8>> = group
                .par_iter()
                .map(|chunk| serialize_directory(chunk))
                .collect();
            for (chunk, leaf) in group.iter().zip(serialized) {
                root_entries.push(Entry {
                    tile_id: chunk[0].tile_id,
                    offset: leaves.len() as u64,
                    length: leaf.len() as u32,
                    run_length: 0,
                });
                leaves.extend_from_slice(&leaf);
            }
        }
        let root = serialize_directory(&root_entries);
        if root.len() <= ROOT_LIMIT - HEADER_LEN {
            return (root, leaves);
        }
        leaf_size = leaf_size * 3 / 2;
    }
}

/// Packed log of entries written so far.
///
/// Planet has tens of millions of entries; a `Vec<Entry>` (24 bytes each, doubled while growing)
/// would take GBs. Varint deltas from the previous entry take 4-6 bytes each. The last entry is
/// kept unpacked so its run_length can still grow.
#[derive(Debug, Default)]
struct EntryLog {
    buf: Vec<u8>,
    len: usize,
    /// Last entry written to `buf` (base for deltas).
    prev: Option<Entry>,
    /// Last entry, not yet written to `buf`.
    open: Option<Entry>,
}

impl EntryLog {
    fn len(&self) -> usize {
        self.len
    }

    fn last_mut(&mut self) -> Option<&mut Entry> {
        self.open.as_mut()
    }

    fn push(&mut self, e: Entry) {
        if let Some(o) = self.open.take() {
            self.encode(o);
        }
        self.open = Some(e);
        self.len += 1;
    }

    fn encode(&mut self, e: Entry) {
        let (id, next) = match self.prev {
            Some(p) => (p.tile_id, Some(p.offset + p.length as u64)),
            None => (0, None),
        };
        write_varint(&mut self.buf, e.tile_id - id);
        write_varint(&mut self.buf, e.run_length as u64);
        write_varint(&mut self.buf, e.length as u64);
        write_varint(
            &mut self.buf,
            if next == Some(e.offset) {
                0
            } else {
                e.offset + 1
            },
        );
        self.prev = Some(e);
    }

    fn iter(&self) -> impl Iterator<Item = Entry> + '_ {
        let mut r = Reader::new(&self.buf);
        let mut prev: Option<Entry> = None;
        let mut open = self.open;
        std::iter::from_fn(move || {
            if r.is_empty() {
                return open.take();
            }
            // Reading our own encoding, so this cannot fail.
            let mut v = || r.varint().expect("entry log is well-formed");
            let tile_id = prev.map_or(0, |p| p.tile_id) + v();
            let run_length = v() as u32;
            let length = v() as u32;
            let offset = match v() {
                0 => prev.map_or(0, |p| p.offset + p.length as u64),
                o => o - 1,
            };
            let e = Entry {
                tile_id,
                offset,
                length,
                run_length,
            };
            prev = Some(e);
            Some(e)
        })
    }
}

/// Information supplied when finishing the output.
#[derive(Debug, Clone, Default)]
pub struct WriterOptions {
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// `[min_lon, min_lat, max_lon, max_lat]`
    pub bounds: [f64; 4],
    pub center: (f64, f64, u8),
    pub metadata: serde_json::Value,
    /// Compression of the supplied tiles (the writer does not recompress; written to the header).
    pub tile_compression: TileCompression,
    /// Format of the supplied tiles (written to the PMTiles header and MBTiles `format`).
    pub tile_type: TileType,
}

/// Web Mercator latitude limit (× 1e7).
const MAX_LAT_E7: i32 = 850_511_288;

/// Widens a zero-width range (a single point, or only straight N-S or E-W lines) by 1 (1e-7°) on
/// each side. Zero-area bounds fail go-pmtiles verify and some clients do not display them.
fn widen_degenerate(min: i32, max: i32, limit: i32) -> (i32, i32) {
    if min != max {
        return (min, max);
    }
    // At a limit, widen inward only.
    let lo = (min - 1).max(-limit).min(limit - 2);
    (lo, (max + 1).min(limit).max(lo + 2))
}

/// Max size of small tiles to deduplicate (ocean or land fills, etc.).
///
/// Identical content in distant places is almost only full fills (in the Hokkaido OMT build the
/// largest reused tile is 245 bytes). A larger limit adds tiles that are never reused, and on
/// planet the table grows to GBs.
pub(crate) const DEDUP_MAX_LEN: usize = 1024;

/// PMTiles writer. Writes the tiles to a [`Sink`] after a reserved space for the header and root
/// directory, which are filled in by [`Writer::finish`]. A local output goes to a temporary file
/// renamed into place when finished, so a failure never corrupts an existing output.
pub struct Writer {
    out: BufWriter<Box<dyn Sink>>,
    entries: EntryLog,
    offset: u64,
    /// Content hash -> offset (the length is known from the content).
    dedup: HashMap<(u64, u64), u64>,
    /// Content and offset of the previous small tile (skips hashing for runs like the ocean).
    last_small: Option<(Vec<u8>, u64)>,
    addressed: u64,
    contents: u64,
    last_tile_id: Option<u64>,
}

/// Where a PMTiles archive (or another single-file output) is written: bytes are written in
/// order, then [`Sink::commit`] puts `head` over the first bytes and makes the output visible.
/// Dropping without committing discards what was written.
pub trait Sink: Write + Send {
    /// Overwrites the first `head.len()` bytes with `head`, publishes the output and returns its
    /// size in bytes.
    fn commit(self: Box<Self>, head: &[u8]) -> Result<u64>;
}

/// [`Sink`] for a local file: a new temporary file in the same directory, renamed on commit once
/// [`crate::output::check_commit`] passes.
pub struct FileSink {
    file: File,
    path: PathBuf,
    /// Removed when dropped uncommitted, also when stopped by a signal.
    tmp: Option<crate::paths::Temp>,
}

impl FileSink {
    pub fn create(path: &Path) -> Result<Self> {
        let (file, tmp) = crate::paths::Temp::file_beside(path)
            .with_context(|| format!("create {}", path.display()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
            tmp: Some(tmp),
        })
    }
}

impl Write for FileSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl Sink for FileSink {
    fn commit(mut self: Box<Self>, head: &[u8]) -> Result<u64> {
        let len = self.file.seek(SeekFrom::End(0))?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(head)?;
        self.file.flush()?;
        crate::output::check_commit(&self.path)?;
        self.tmp
            .take()
            .expect("not committed")
            .persist(&self.path)?;
        Ok(len)
    }
}

pub(crate) fn content_hash(data: &[u8]) -> (u64, u64) {
    let mut a = foldhash::fast::FixedState::with_seed(0).build_hasher();
    let mut b = foldhash::fast::FixedState::with_seed(0xdead_beef).build_hasher();
    a.write(data);
    b.write(data);
    (a.finish(), b.finish())
}

impl Writer {
    pub fn create(path: &Path) -> Result<Self> {
        Self::with_sink(Box::new(FileSink::create(path)?))
    }

    pub fn with_sink(sink: Box<dyn Sink>) -> Result<Self> {
        let mut w = Self {
            out: BufWriter::with_capacity(1 << 20, sink),
            entries: EntryLog::default(),
            offset: 0,
            dedup: HashMap::default(),
            last_small: None,
            addressed: 0,
            contents: 0,
            last_tile_id: None,
        };
        w.out.write_all(&[0u8; ROOT_LIMIT])?;
        Ok(w)
    }

    /// Adds a compressed tile. Call in ascending tile ID order.
    pub fn add_tile(&mut self, tile: TileCoord, data: &[u8]) -> Result<()> {
        self.add_run(tile.tile_id(), 1, data)
    }

    /// Adds `run` identical tiles starting at tile ID `first` (used when merging part files).
    pub fn add_run(&mut self, first: u64, run: u32, data: &[u8]) -> Result<()> {
        ensure!(run > 0, "run length must be positive");
        let id = first;
        if let Some(last) = self.last_tile_id {
            ensure!(
                id > last,
                "tiles must be added in tile id order ({id} after {last})"
            );
        }
        self.last_tile_id = Some(id + run as u64 - 1);
        self.addressed += run as u64;

        let small = data.len() <= DEDUP_MAX_LEN;
        let same_as_last = match &self.last_small {
            Some((d, o)) if small && d.as_slice() == data => Some(*o),
            _ => None,
        };
        let key = (small && same_as_last.is_none()).then(|| content_hash(data));
        let length = data.len() as u32;
        let offset = match same_as_last.or_else(|| key.and_then(|k| self.dedup.get(&k).copied())) {
            Some(o) => o,
            None => {
                let o = self.offset;
                self.out.write_all(data)?;
                self.offset += data.len() as u64;
                self.contents += 1;
                if let Some(k) = key {
                    self.dedup.insert(k, o);
                }
                o
            }
        };
        if small && same_as_last.is_none() {
            let (buf, o) = self.last_small.get_or_insert_with(|| (Vec::new(), 0));
            buf.clear();
            buf.extend_from_slice(data);
            *o = offset;
        }
        if let Some(last) = self.entries.last_mut()
            && last.offset == offset
            && last.length == length
            && last.tile_id + last.run_length as u64 == id
            && let Some(n) = last.run_length.checked_add(run)
        {
            last.run_length = n;
            return Ok(());
        }
        self.entries.push(Entry {
            tile_id: id,
            offset,
            length,
            run_length: run,
        });
        Ok(())
    }

    pub fn tile_count(&self) -> u64 {
        self.addressed
    }

    pub fn finish(self, opts: &WriterOptions) -> Result<Header> {
        Ok(self.finish_with_len(opts)?.0)
    }

    /// Like [`Writer::finish`], also returning the output size in bytes.
    pub fn finish_with_len(mut self, opts: &WriterOptions) -> Result<(Header, u64)> {
        let data_offset = ROOT_LIMIT as u64;
        let data_length = self.offset;
        let metadata = gzip(serde_json::to_vec(&opts.metadata)?.as_slice());
        let (root, leaves) = build_directories(self.entries.len(), || self.entries.iter());
        let metadata_offset = data_offset + data_length;
        self.out.write_all(&metadata)?;
        let leaf_offset = metadata_offset + metadata.len() as u64;
        self.out.write_all(&leaves)?;
        let e7 = |v: f64| (v * 1e7).round() as i32;
        let (min_lon_e7, max_lon_e7) =
            widen_degenerate(e7(opts.bounds[0]), e7(opts.bounds[2]), 1_800_000_000);
        let (min_lat_e7, max_lat_e7) =
            widen_degenerate(e7(opts.bounds[1]), e7(opts.bounds[3]), MAX_LAT_E7);
        let header = Header {
            root_offset: HEADER_LEN as u64,
            root_length: root.len() as u64,
            metadata_offset,
            metadata_length: metadata.len() as u64,
            leaf_offset,
            leaf_length: leaves.len() as u64,
            data_offset,
            data_length,
            addressed_tiles: self.addressed,
            tile_entries: self.entries.len() as u64,
            tile_contents: self.contents,
            clustered: true,
            internal_compression: COMPRESSION_GZIP,
            tile_compression: opts.tile_compression.header_value(),
            tile_type: opts.tile_type.header_value(),
            min_zoom: opts.min_zoom,
            max_zoom: opts.max_zoom,
            min_lon_e7,
            min_lat_e7,
            max_lon_e7,
            max_lat_e7,
            center_zoom: opts.center.2,
            center_lon_e7: e7(opts.center.0),
            center_lat_e7: e7(opts.center.1),
        };
        let mut head = header.to_bytes().to_vec();
        head.extend_from_slice(&root);
        let sink = self.out.into_inner().map_err(|e| e.into_error())?;
        let len = sink.commit(&head)?;
        Ok((header, len))
    }
}

/// PMTiles reader (for inspection, tests and merging part files; the file is mmapped).
pub struct PmtilesReader {
    data: memmap2::Mmap,
    pub header: Header,
}

impl PmtilesReader {
    pub fn open(path: &Path) -> Result<Self> {
        let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
        // SAFETY: assumes the file is not modified while read (we read finished PMTiles).
        let data =
            unsafe { memmap2::Mmap::map(&f) }.with_context(|| format!("map {}", path.display()))?;
        let header =
            Header::from_bytes(&data).with_context(|| format!("read {}", path.display()))?;
        header
            .check_sections(data.len() as u64)
            .with_context(|| format!("read {}", path.display()))?;
        Ok(Self { data, header })
    }

    /// Tile data an entry points to (still compressed).
    pub fn entry_data(&self, e: &Entry) -> Result<&[u8]> {
        let offset = self
            .header
            .data_offset
            .checked_add(e.offset)
            .context("tile data offset overflows")?;
        self.slice(offset, e.length as u64)
    }

    fn slice(&self, offset: u64, len: u64) -> Result<&[u8]> {
        offset
            .checked_add(len)
            .and_then(|end| self.data.get(offset as usize..end as usize))
            .with_context(|| {
                format!(
                    "bytes {offset}..{} are outside the file ({} bytes): the file is damaged",
                    offset.saturating_add(len),
                    self.data.len()
                )
            })
    }

    pub fn metadata(&self) -> Result<serde_json::Value> {
        let raw = self.slice(self.header.metadata_offset, self.header.metadata_length)?;
        let at = || {
            format!(
                "read the metadata (bytes {}..{}): the file is damaged",
                self.header.metadata_offset,
                self.header.metadata_offset + self.header.metadata_length
            )
        };
        let json = match self.header.internal_compression {
            COMPRESSION_GZIP => gunzip(raw).with_context(at)?,
            COMPRESSION_NONE => raw.to_vec(),
            c => bail!("unsupported internal compression {c}"),
        };
        serde_json::from_slice(&json).with_context(at)
    }

    fn root(&self) -> Result<Vec<Entry>> {
        let (offset, len) = (self.header.root_offset, self.header.root_length);
        deserialize_directory(self.slice(offset, len)?).with_context(|| {
            format!(
                "read the root directory (bytes {offset}..{}): the file is damaged",
                offset + len
            )
        })
    }

    fn leaf(&self, e: &Entry) -> Result<Vec<Entry>> {
        let offset = self
            .header
            .leaf_offset
            .checked_add(e.offset)
            .context("leaf directory offset overflows")?;
        deserialize_directory(self.slice(offset, e.length as u64)?).with_context(|| {
            format!(
                "read the leaf directory for tiles from {} (bytes {offset}..{}): the file is damaged",
                TileCoord::from_tile_id(e.tile_id),
                offset.saturating_add(e.length as u64)
            )
        })
    }

    /// All entries, with leaves expanded.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        self.entry_iter().collect()
    }

    /// Iterates all entries in order, reading one leaf at a time without loading everything.
    pub fn entry_iter(&self) -> impl Iterator<Item = Result<Entry>> + '_ {
        let mut root = match self.root() {
            Ok(r) => Ok(r.into_iter()),
            Err(e) => Err(Some(e)),
        };
        let mut leaf = Vec::new().into_iter();
        std::iter::from_fn(move || {
            loop {
                if let Some(e) = leaf.next() {
                    return Some(Ok(e));
                }
                let r = match &mut root {
                    Ok(r) => r,
                    Err(e) => return e.take().map(Err),
                };
                let e = r.next()?;
                if e.run_length > 0 {
                    return Some(Ok(e));
                }
                match self.leaf(&e) {
                    Ok(l) => leaf = l.into_iter(),
                    Err(e) => {
                        root = Err(None);
                        return Some(Err(e));
                    }
                }
            }
        })
    }

    /// Entry containing the tile ID (follows leaves from the root).
    pub fn find_entry(&self, id: u64) -> Result<Option<Entry>> {
        find_in_directories(self.root()?, id, |e| self.leaf(e))
    }

    /// Tiles by tile ID (still compressed).
    pub fn tiles(&self) -> Result<Vec<(TileCoord, &[u8])>> {
        let mut out = Vec::new();
        for e in self.entry_iter() {
            let e = e?;
            let d = self.entry_data(&e)?;
            let end = e
                .tile_id
                .checked_add(e.run_length as u64)
                .context("tile ID run overflows")?;
            for id in e.tile_id..end {
                out.push((TileCoord::from_tile_id(id), d));
            }
        }
        Ok(out)
    }

    pub fn tile(&self, tile: TileCoord) -> Result<Option<Vec<u8>>> {
        let Some(e) = self.find_entry(tile.tile_id())? else {
            return Ok(None);
        };
        let d = self.entry_data(&e)?;
        Ok(Some(match self.header.tile_compression {
            COMPRESSION_GZIP => gunzip(d).with_context(|| format!("decompress tile {tile}"))?,
            _ => d.to_vec(),
        }))
    }
}

/// Finds the entry containing a tile ID from root directory `root`, reading leaves with `leaf`
/// (so files and HTTP range requests are traversed the same way).
pub fn find_in_directories<D: AsRef<[Entry]>>(
    root: D,
    id: u64,
    mut leaf: impl FnMut(&Entry) -> Result<D>,
) -> Result<Option<Entry>> {
    let mut dir = root;
    // The spec allows at most 3 levels of leaf nesting.
    for _ in 0..4 {
        let d = dir.as_ref();
        let i = d.partition_point(|e| e.tile_id <= id);
        if i == 0 {
            return Ok(None);
        }
        let e = d[i - 1];
        if e.run_length == 0 {
            dir = leaf(&e)?;
            continue;
        }
        let end = e
            .tile_id
            .checked_add(e.run_length as u64)
            .context("directory run length overflows tile IDs")?;
        return Ok((id < end).then_some(e));
    }
    bail!("leaf directories are nested too deeply")
}

/// Counts entries per zoom: zoom -> (tile count, compressed bytes; tiles sharing content each
/// count). Long runs (e.g. full ocean) are split at zoom boundaries, not walked tile by tile.
pub fn count_per_zoom(
    entries: impl IntoIterator<Item = Result<Entry>>,
) -> Result<std::collections::BTreeMap<u8, (u64, u64)>> {
    let mut out = std::collections::BTreeMap::<u8, (u64, u64)>::new();
    for e in entries {
        let e = e?;
        let end = e
            .tile_id
            .checked_add(e.run_length as u64)
            .context("tile ID run overflows")?;
        let mut id = e.tile_id;
        while id < end {
            // PMTiles tile IDs go up to zoom 31 (the first zoom-32 ID still fits in u64).
            let z = (0..=31u8)
                .rfind(|&z| crate::tileid::zoom_base(z) <= id)
                .unwrap_or(0);
            let next = crate::tileid::zoom_base(z + 1).min(end);
            ensure!(next > id, "tile id {id} is out of range");
            let c = out.entry(z).or_default();
            c.0 = c.0.checked_add(next - id).context("tile count overflows")?;
            let bytes = (next - id)
                .checked_mul(e.length as u64)
                .context("tile byte count overflows")?;
            c.1 =
                c.1.checked_add(bytes)
                    .context("tile byte count overflows")?;
            id = next;
        }
    }
    Ok(out)
}

/// Merges part files (made with `--part`) into one PMTiles.
///
/// Part files must not overlap. Metadata comes from the first file; bounds are the union and the
/// zoom range spans the overall min and max. Writes MBTiles if the output path is `.mbtiles`.
///
/// Tiles are written with `compression` (`None` keeps the input's; MBTiles uses gzip).
pub fn merge_files(
    inputs: &[&Path],
    output: &Path,
    compression: Option<TileCompression>,
    tile_type: Option<TileType>,
) -> Result<crate::output::Written> {
    ensure!(!inputs.is_empty(), "nothing to merge");
    let readers: Vec<PmtilesReader> = inputs
        .iter()
        .map(|p| PmtilesReader::open(p))
        .collect::<Result<_>>()?;
    let mut input_compression = None;
    let mut input_type = None;
    for (r, p) in readers.iter().zip(inputs) {
        let c = TileCompression::from_header(r.header.tile_compression);
        let t = TileType::from_header(r.header.tile_type);
        let (Some(c), Some(t)) = (c, t) else {
            bail!(
                "{}: only gzip-compressed or uncompressed MVT or MLT can be read",
                p.display()
            );
        };
        ensure!(
            input_compression.is_none_or(|first| first == c),
            "{}: the parts must have the same tile compression",
            p.display()
        );
        ensure!(
            input_type.is_none_or(|first| first == t),
            "{}: the parts must have the same tile type (MVT or MLT)",
            p.display()
        );
        input_compression = Some(c);
        input_type = Some(t);
    }
    let input_compression = input_compression.unwrap_or_default();
    let input_type = input_type.unwrap_or_default();
    let tile_type = tile_type.unwrap_or(input_type);
    let metas = readers
        .iter()
        .map(|r| r.metadata())
        .collect::<Result<Vec<_>>>()?;
    check_parts(&metas, inputs)?;
    let compression = crate::output::compression_for(output, compression, input_compression)?;
    // When changing format, decompress, transcode and recompress (in parallel per batch).
    let recode = |data: &[u8]| -> Result<Vec<u8>> {
        let raw = match input_compression {
            TileCompression::Gzip => std::borrow::Cow::Owned(gunzip(data)?),
            TileCompression::None => std::borrow::Cow::Borrowed(data),
        };
        let converted = input_type.convert(&raw, tile_type)?;
        Ok(match compression {
            TileCompression::Gzip => gzip(&converted),
            TileCompression::None => converted.into_owned(),
        })
    };
    // Stream each file's entries and write the lowest tile ID first (never loading all entries).
    let mut iters: Vec<_> = readers.iter().map(|r| r.entry_iter().peekable()).collect();
    let mut w = crate::output::create(output, tile_type)?;
    let mut last: Option<(usize, u64)> = None;
    let mut batch: Vec<(usize, Entry)> = Vec::new();
    let flush = |batch: &mut Vec<(usize, Entry)>,
                 w: &mut Box<dyn crate::output::TileWriter>|
     -> Result<()> {
        if tile_type == input_type {
            for (i, e) in batch.drain(..) {
                let data = readers[i].entry_data(&e)?;
                w.add_run(e.tile_id, e.run_length, &compression.apply(data)?)?;
            }
            return Ok(());
        }
        use rayon::prelude::*;
        // Transcode entries sharing content (e.g. ocean) only once.
        let mut first: HashMap<(usize, u64), usize> = HashMap::default();
        let owner: Vec<usize> = batch
            .iter()
            .enumerate()
            .map(|(k, (i, e))| *first.entry((*i, e.offset)).or_insert(k))
            .collect();
        let out: Vec<Option<Vec<u8>>> = batch
            .par_iter()
            .enumerate()
            .map(|(k, (i, e))| {
                if owner[k] != k {
                    return Ok(None);
                }
                let data = readers[*i].entry_data(e)?;
                recode(data)
                    .with_context(|| format!("tile {}", TileCoord::from_tile_id(e.tile_id)))
                    .map(Some)
            })
            .collect::<Result<_>>()?;
        for (k, (_, e)) in batch.iter().enumerate() {
            let data = out[owner[k]].as_deref().expect("converted");
            w.add_run(e.tile_id, e.run_length, data)?;
        }
        batch.clear();
        Ok(())
    };
    loop {
        let mut next: Option<(usize, u64)> = None;
        for (i, it) in iters.iter_mut().enumerate() {
            match it.peek() {
                Some(Ok(e)) if next.is_none_or(|(_, id)| e.tile_id < id) => {
                    next = Some((i, e.tile_id))
                }
                Some(Err(_)) => return Err(it.next().unwrap().unwrap_err()),
                _ => {}
            }
        }
        let Some((i, _)) = next else { break };
        let e = iters[i].next().unwrap()?;
        if let Some((j, end)) = last {
            ensure!(
                end <= e.tile_id,
                "{} and {} have the same tile {} (parts must not overlap)",
                inputs[j].display(),
                inputs[i].display(),
                TileCoord::from_tile_id(e.tile_id)
            );
        }
        last = Some((i, e.tile_id + e.run_length as u64));
        batch.push((i, e));
        if batch.len() >= 4096 {
            flush(&mut batch, &mut w)?;
        }
    }
    flush(&mut batch, &mut w)?;
    let hs: Vec<&Header> = readers.iter().map(|r| &r.header).collect();
    let d = 1e7;
    let bounds = [
        hs.iter().map(|h| h.min_lon_e7).min().unwrap() as f64 / d,
        hs.iter().map(|h| h.min_lat_e7).min().unwrap() as f64 / d,
        hs.iter().map(|h| h.max_lon_e7).max().unwrap() as f64 / d,
        hs.iter().map(|h| h.max_lat_e7).max().unwrap() as f64 / d,
    ];
    let first = hs[0];
    w.finish(&WriterOptions {
        min_zoom: hs.iter().map(|h| h.min_zoom).min().unwrap(),
        max_zoom: hs.iter().map(|h| h.max_zoom).max().unwrap(),
        bounds,
        center: (
            first.center_lon_e7 as f64 / d,
            first.center_lat_e7 as f64 / d,
            first.center_zoom,
        ),
        metadata: {
            let mut m = merge_metadata(&metas);
            if let Some(o) = m.as_object_mut() {
                // Drop part markers so the result is byte-identical to a single-run build.
                o.remove(PART_KEY);
                o.remove(BUILD_KEY);
                // Match the metadata `format` to the converted tile type.
                if o.contains_key("format") {
                    o.insert("format".into(), tile_type.mbtiles_format().into());
                }
            }
            m
        },
        tile_compression: compression,
        tile_type,
    })
}

/// Validates a set of `build --part K/N` files. Mismatched N or a duplicate part is an error.
/// A different build marker or missing parts only warn (the marker changes across machines since
/// paths differ, and partial merges are allowed). Files without a marker (no `--part`, or older
/// versions) are not checked.
fn check_parts(metas: &[serde_json::Value], inputs: &[&Path]) -> Result<()> {
    let mut seen: Vec<(u32, u32, usize)> = Vec::new();
    for (i, m) in metas.iter().enumerate() {
        let Some(part) = m.get(PART_KEY).and_then(|v| v.as_str()) else {
            continue;
        };
        let parsed = part
            .split_once('/')
            .and_then(|(k, n)| Some((k.parse::<u32>().ok()?, n.parse::<u32>().ok()?)));
        let Some((k, n)) = parsed else {
            bail!("{}: bad {PART_KEY} '{part}'", inputs[i].display());
        };
        if let Some(&(_, n0, j)) = seen.first() {
            ensure!(
                n == n0,
                "{} is part {k}/{n} but {} is part of {n0}: the parts were split differently",
                inputs[i].display(),
                inputs[j].display()
            );
        }
        if let Some(&(_, _, j)) = seen.iter().find(|s| s.0 == k) {
            bail!(
                "{} and {} are both part {k}/{n}",
                inputs[j].display(),
                inputs[i].display()
            );
        }
        seen.push((k, n, i));
    }
    let builds: Vec<(&str, usize)> = metas
        .iter()
        .enumerate()
        .filter_map(|(i, m)| Some((m.get(BUILD_KEY)?.as_str()?, i)))
        .collect();
    if let Some(&(b0, i0)) = builds.first()
        && let Some(&(_, i)) = builds.iter().find(|(b, _)| *b != b0)
    {
        log::warn!(
            "{} and {} come from different builds (the schema or the options differ, or the paths differ between machines)",
            inputs[i0].display(),
            inputs[i].display()
        );
    }
    // Parts made by different planetore commits (tile content may differ between versions).
    let hashes: Vec<(&str, usize)> = metas
        .iter()
        .enumerate()
        .filter(|(_, m)| m.get(PART_KEY).is_some())
        .filter_map(|(i, m)| Some((m.get(GIT_HASH_KEY)?.as_str()?, i)))
        .collect();
    if let Some(&(h0, i0)) = hashes.first()
        && let Some(&(h, i)) = hashes.iter().find(|(h, _)| *h != h0)
    {
        log::warn!(
            "{} and {} were made by different planetore commits ({h0} and {h}); the tiles may not match at the seams",
            inputs[i0].display(),
            inputs[i].display()
        );
    }
    if let Some(&(_, n, _)) = seen.first() {
        let missing: Vec<String> = (1..=n)
            .filter(|k| !seen.iter().any(|s| s.0 == *k))
            .map(|k| k.to_string())
            .collect();
        if !missing.is_empty() {
            log::warn!(
                "merging {} of {n} parts: part {} of {n} missing (those tiles will be absent)",
                seen.len(),
                missing.join(", ")
            );
        }
    }
    Ok(())
}

/// Merges part file metadata. Name etc. come from the first; `vector_layers` are merged by id with
/// the union of fields (String on type conflict) and the wider zoom range. Layers missing from
/// the first are appended (parts differ for layers whose fields come from data or that emitted
/// nothing).
pub fn merge_metadata(metas: &[serde_json::Value]) -> serde_json::Value {
    use serde_json::Value;
    let Some(first) = metas.first() else {
        return Value::Null;
    };
    let mut out = first.clone();
    let mut layers: Vec<Value> = first
        .get("vector_layers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for m in &metas[1..] {
        for l in m
            .get("vector_layers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = l.get("id") else {
                continue;
            };
            let Some(have) = layers.iter_mut().find(|h| h.get("id") == Some(id)) else {
                layers.push(l.clone());
                continue;
            };
            for (key, pick) in [
                ("minzoom", u64::min as fn(u64, u64) -> u64),
                ("maxzoom", u64::max),
            ] {
                if let (Some(a), Some(b)) = (
                    have.get(key).and_then(Value::as_u64),
                    l.get(key).and_then(Value::as_u64),
                ) {
                    have[key] = Value::from(pick(a, b));
                }
            }
            if let Some(fields) = l.get("fields").and_then(Value::as_object) {
                if !have.get("fields").is_some_and(Value::is_object) {
                    have["fields"] = Value::Object(Default::default());
                }
                let have_fields = have["fields"].as_object_mut().unwrap();
                for (k, t) in fields {
                    match have_fields.get_mut(k) {
                        Some(old) if old != t => *old = Value::from("String"),
                        Some(_) => {}
                        None => {
                            have_fields.insert(k.clone(), t.clone());
                        }
                    }
                }
            }
        }
    }
    if out.get("vector_layers").is_some() || !layers.is_empty() {
        out["vector_layers"] = Value::Array(layers);
    }
    if metas.iter().any(|m| m.get("tilestats").is_some()) {
        out["tilestats"] = merge_tilestats(metas.iter().flat_map(tilestats_layers).cloned());
    }
    out
}

/// Layers in the metadata's `tilestats`.
pub fn tilestats_layers(meta: &serde_json::Value) -> &[serde_json::Value] {
    meta.get("tilestats")
        .and_then(|t| t.get("layers"))
        .and_then(serde_json::Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Merges `tilestats` layers by name: counts are summed, attribute values unioned (up to 100),
/// conflicting types become `mixed`, numeric ranges widened, geometry from the larger layer.
pub fn merge_tilestats(layers: impl IntoIterator<Item = serde_json::Value>) -> serde_json::Value {
    use serde_json::{Value, json};
    // Value order: booleans, numbers (ascending), strings (lexicographic).
    fn order(a: &Value, b: &Value) -> std::cmp::Ordering {
        let rank = |v: &Value| match v {
            Value::Bool(_) => 0,
            Value::Number(_) => 1,
            _ => 2,
        };
        rank(a).cmp(&rank(b)).then_with(|| match (a, b) {
            (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
            (Value::Number(x), Value::Number(y)) => x
                .as_f64()
                .partial_cmp(&y.as_f64())
                .unwrap_or(std::cmp::Ordering::Equal),
            (Value::String(x), Value::String(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        })
    }
    let mut out: Vec<Value> = Vec::new();
    for l in layers {
        let Some(name) = l.get("layer").and_then(Value::as_str) else {
            continue;
        };
        let Some(have) = out.iter_mut().find(|h| h["layer"] == name) else {
            out.push(l);
            continue;
        };
        let (n1, n2) = (
            have["count"].as_u64().unwrap_or(0),
            l["count"].as_u64().unwrap_or(0),
        );
        have["count"] = json!(n1 + n2);
        if n2 > n1 && l.get("geometry").is_some() {
            have["geometry"] = l["geometry"].clone();
        }
        let attrs = have["attributes"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        let mut attrs = attrs;
        for a in l["attributes"].as_array().into_iter().flatten() {
            let Some(h) = attrs.iter_mut().find(|h| h["attribute"] == a["attribute"]) else {
                attrs.push(a.clone());
                continue;
            };
            if h["type"] != a["type"] {
                h["type"] = json!("mixed");
            }
            let mut values: Vec<Value> = h["values"].as_array().cloned().unwrap_or_default();
            for v in a["values"].as_array().into_iter().flatten() {
                if !values.contains(v) {
                    values.push(v.clone());
                }
            }
            values.sort_by(order);
            let count = (values.len() as u64)
                .max(h["count"].as_u64().unwrap_or(0))
                .max(a["count"].as_u64().unwrap_or(0));
            // Keep 100 values (tippecanoe's default), or more if an input was built with a higher
            // cap.
            let limit = [&*h, a]
                .iter()
                .map(|x| x["values"].as_array().map_or(0, Vec::len))
                .max()
                .unwrap_or(0)
                .max(100);
            values.truncate(limit);
            h["values"] = Value::Array(values);
            h["count"] = json!(count);
            for (key, pick) in [("min", f64::min as fn(f64, f64) -> f64), ("max", f64::max)] {
                let v = match (
                    h.get(key).and_then(Value::as_f64),
                    a.get(key).and_then(Value::as_f64),
                ) {
                    (Some(x), Some(y)) => Some(if pick(x, y) == x {
                        h[key].clone()
                    } else {
                        a[key].clone()
                    }),
                    (Some(_), None) => Some(h[key].clone()),
                    (None, Some(_)) => Some(a[key].clone()),
                    (None, None) => None,
                };
                if let Some(v) = v {
                    h[key] = v;
                }
            }
        }
        have["attributeCount"] = json!(attrs.len());
        have["attributes"] = Value::Array(attrs);
    }
    json!({"layerCount": out.len(), "layers": out})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Damaged directories are reported as errors, never trusted for allocation or arithmetic.
    #[test]
    fn damaged_directories_are_errors() {
        let read = |raw: &[u8]| deserialize_directory(&gzip(raw));
        let mut raw = Vec::new();
        write_varint(&mut raw, 1_000_000_000);
        let err = read(&raw).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");

        // Two entries whose offsets add up past u64::MAX.
        let mut raw = Vec::new();
        write_varint(&mut raw, 2);
        write_varint(&mut raw, 0); // tile id deltas
        write_varint(&mut raw, 0);
        write_varint(&mut raw, 1); // run lengths
        write_varint(&mut raw, 1);
        write_varint(&mut raw, 2); // lengths
        write_varint(&mut raw, 1);
        write_varint(&mut raw, u64::MAX); // offsets: u64::MAX - 1, then continue
        write_varint(&mut raw, 0);
        let err = read(&raw).unwrap_err().to_string();
        assert!(err.contains("overflow"), "{err}");

        // A run whose end tile ID overflows.
        let e = Entry {
            tile_id: u64::MAX,
            offset: 0,
            length: 1,
            run_length: 1,
        };
        assert!(
            find_in_directories([e], u64::MAX, |_| -> Result<[Entry; 1]> { unreachable!() })
                .is_err()
        );
        assert!(count_per_zoom([Ok(e)]).is_err());
    }

    /// Leaves serialized in parallel groups: the same bytes whatever the group size, and every
    /// entry in order.
    #[test]
    fn directories_do_not_depend_on_parallel_groups() {
        // Irregular gaps and lengths, so the entries do not fit in the root.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut entries = Vec::new();
        let (mut tile_id, mut offset) = (0u64, 0u64);
        for _ in 0..60_000 {
            tile_id += 1 + next() % 50;
            let length = 20 + (next() % 5000) as u32;
            entries.push(Entry {
                tile_id,
                offset,
                length,
                run_length: 1 + (next() % 3) as u32,
            });
            offset += length as u64 + next() % 2 * 7;
        }
        let build = |k| build_directories_with(entries.len(), || entries.iter().copied(), k);
        let one = build(1);
        assert!(!one.1.is_empty(), "the entries should need leaves");
        assert_eq!(build(3), one);
        assert_eq!(build(LEAVES_AT_ONCE), one);
        let mut back = Vec::new();
        for r in deserialize_directory(&one.0).unwrap() {
            let leaf = &one.1[r.offset as usize..(r.offset + r.length as u64) as usize];
            back.extend(deserialize_directory(leaf).unwrap());
        }
        assert_eq!(back, entries);
    }

    /// Runs crossing zoom boundaries are counted per zoom.
    #[test]
    fn counts_per_zoom_split_runs() {
        use crate::tileid::zoom_base;
        let e = |tile_id, run_length, length| Entry {
            tile_id,
            offset: 0,
            length,
            run_length,
        };
        // One run covering z0 (1), all of z1 (4) and the first 3 of z2, plus one more z2 tile.
        let got =
            count_per_zoom([e(0, 8, 10), e(zoom_base(2) + 9, 1, 7)].into_iter().map(Ok)).unwrap();
        let want: std::collections::BTreeMap<u8, (u64, u64)> =
            [(0, (1, 10)), (1, (4, 40)), (2, (4, 37))].into();
        assert_eq!(got, want);
        // Counts up to the last z31 tile.
        let last = zoom_base(32) - 1;
        let got = count_per_zoom([Ok(e(last, 1, 1))]).unwrap();
        assert_eq!(got.get(&31), Some(&(1, 1)));
        assert!(count_per_zoom([Ok(e(zoom_base(32), 1, 1))]).is_err());
    }

    /// The reused deflate state yields the same bytes as GzEncoder, even across repeated calls.
    #[test]
    fn gzip_matches_gz_encoder() {
        let mut seed = 1u64;
        let mut rand = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u8
        };
        let mut inputs: Vec<Vec<u8>> = vec![Vec::new(), vec![7]];
        for n in [100, 4096, 70_000, 1 << 20] {
            // Compressible and incompressible inputs.
            inputs.push((0..n).map(|i| (i % 251) as u8 ^ (i / 1000) as u8).collect());
            inputs.push((0..n).map(|_| rand()).collect());
        }
        for _ in 0..2 {
            for data in &inputs {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
                e.write_all(data).unwrap();
                let want = e.finish().unwrap();
                let got = gzip(data);
                assert_eq!(got, want, "{} bytes", data.len());
                assert_eq!(&gunzip(&got).unwrap(), data);
            }
        }
    }

    /// Stops past the cap; otherwise identical to gzip.
    #[test]
    fn gzip_stops_at_the_cap() {
        let mut seed = 7u64;
        let data: Vec<u8> = (0..1 << 20)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) as u8
            })
            .collect();
        let full = gzip(&data);
        assert_eq!(gzip_capped(&data, full.len()), Ok(full.clone()));
        let n = gzip_capped(&data, 100_000).unwrap_err();
        assert!(n > 100_000 && n < full.len(), "{n}");
        // Stopping the previous tile midway does not affect the next one.
        assert_eq!(gzip(&data), full);
    }

    #[test]
    fn merges_tilestats() {
        use serde_json::json;
        let a = json!({"tilestats": {"layerCount": 1, "layers": [
            {"layer": "p", "count": 2, "geometry": "Point", "attributeCount": 1, "attributes": [
                {"attribute": "k", "count": 2, "type": "number", "values": [1, 5], "min": 1, "max": 5}]}]}});
        let b = json!({"tilestats": {"layerCount": 2, "layers": [
            {"layer": "p", "count": 3, "geometry": "Polygon", "attributeCount": 1, "attributes": [
                {"attribute": "k", "count": 2, "type": "string", "values": ["x", 1], "min": 0, "max": 1}]},
            {"layer": "q", "count": 1, "attributeCount": 0, "attributes": []}]}});
        let m = merge_metadata(&[a, b]);
        assert_eq!(m["tilestats"]["layerCount"], 2);
        let p = &m["tilestats"]["layers"][0];
        assert_eq!(p["count"], 5);
        assert_eq!(p["geometry"], "Polygon");
        let k = &p["attributes"][0];
        assert_eq!(k["type"], "mixed");
        assert_eq!(k["values"], json!([1, 5, "x"]));
        assert_eq!(k["count"], 3);
        assert_eq!((k["min"].clone(), k["max"].clone()), (json!(0), json!(5)));
    }

    #[test]
    fn merges_vector_layers() {
        use serde_json::json;
        let a = json!({"name": "a", "vector_layers": [
            {"id": "x", "minzoom": 2, "maxzoom": 10, "fields": {"n": "Number", "s": "String"}}
        ]});
        let b = json!({"name": "b", "vector_layers": [
            {"id": "x", "minzoom": 0, "maxzoom": 12, "fields": {"n": "String", "k": "Boolean"}},
            {"id": "y", "fields": {}}
        ]});
        let m = merge_metadata(&[a, b]);
        assert_eq!(m["name"], "a");
        assert_eq!(
            m["vector_layers"],
            json!([
                {"id": "x", "minzoom": 0, "maxzoom": 12,
                 "fields": {"n": "String", "s": "String", "k": "Boolean"}},
                {"id": "y", "fields": {}}
            ])
        );
    }

    #[test]
    fn degenerate_bounds_are_widened() {
        assert_eq!(widen_degenerate(10, 20, 100), (10, 20));
        assert_eq!(widen_degenerate(10, 10, 100), (9, 11));
        assert_eq!(widen_degenerate(100, 100, 100), (98, 100));
        assert_eq!(widen_degenerate(-100, -100, 100), (-100, -98));
        // Inverted east-west range is left as is.
        assert_eq!(widen_degenerate(20, 10, 100), (20, 10));
        // Tileset with a single point.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.pmtiles");
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord::new(0, 0, 0), b"tile").unwrap();
        let h = w
            .finish(&WriterOptions {
                min_zoom: 0,
                max_zoom: 0,
                bounds: [139.5, 35.5, 139.5, 35.5],
                center: (139.5, 35.5, 0),
                metadata: serde_json::json!({}),
                tile_compression: TileCompression::Gzip,
                tile_type: Default::default(),
            })
            .unwrap();
        assert!(h.min_lon_e7 < h.max_lon_e7 && h.min_lat_e7 < h.max_lat_e7);
        assert_eq!((h.min_lon_e7, h.max_lon_e7), (1_394_999_999, 1_395_000_001));
        assert_eq!(h.center_lon_e7, 1_395_000_000);
    }

    #[test]
    fn header_roundtrip() {
        let h = Header {
            root_offset: 127,
            root_length: 10,
            min_lon_e7: -1_800_000_000,
            max_lat_e7: 850_000_000,
            center_zoom: 7,
            clustered: true,
            tile_type: 1,
            ..Default::default()
        };
        assert_eq!(Header::from_bytes(&h.to_bytes()).unwrap(), h);
    }

    #[test]
    fn directory_roundtrip() {
        let entries: Vec<Entry> = (0..10_000u64)
            .map(|i| Entry {
                tile_id: i * 3,
                offset: i * 100,
                length: 100,
                run_length: (i % 3) as u32 + 1,
            })
            .collect();
        assert_eq!(
            deserialize_directory(&serialize_directory(&entries)).unwrap(),
            entries
        );
    }

    #[test]
    fn unfinished_writer_keeps_old_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.pmtiles");
        Writer::create(&path)
            .unwrap()
            .finish(&WriterOptions::default())
            .unwrap();
        let old = std::fs::read(&path).unwrap();
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord::new(0, 0, 0), b"tile").unwrap();
        // Dropping without finishing (a failure) keeps the old output and leaves no temp file.
        drop(w);
        assert_eq!(std::fs::read(&path).unwrap(), old);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        // Finishing replaces it.
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord::new(0, 0, 0), b"tile").unwrap();
        w.finish(&WriterOptions {
            min_zoom: 0,
            max_zoom: 0,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, 0),
            metadata: serde_json::json!({}),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            PmtilesReader::open(&path).unwrap().header.addressed_tiles,
            1
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_cut_short_file_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.pmtiles");
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord::new(0, 0, 0), b"tile").unwrap();
        w.finish(&WriterOptions {
            metadata: serde_json::json!({"name": "test"}),
            ..Default::default()
        })
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        let e = format!("{:#}", PmtilesReader::open(&path).err().unwrap());
        assert!(e.contains("the file is cut short"), "{e}");
    }

    #[test]
    fn write_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.pmtiles");
        let mut w = Writer::create(&path).unwrap();
        // Many tiles (forcing leaf directories) and runs of identical content.
        let mut tiles = Vec::new();
        for x in 0..256u32 {
            for y in 0..256u32 {
                tiles.push(TileCoord::new(8, x, y));
            }
        }
        tiles.sort_by_key(|t| t.tile_id());
        // Poorly compressible sizes so the entries do not fit in the root.
        let data_for = |i: usize, t: &TileCoord| {
            if i % 10 < 5 {
                b"same".to_vec()
            } else {
                format!("tile {t} {}", "x".repeat((i * 7919) % 97)).into_bytes()
            }
        };
        for (i, t) in tiles.iter().enumerate() {
            w.add_tile(*t, &data_for(i, t)).unwrap();
        }
        let opts = WriterOptions {
            min_zoom: 8,
            max_zoom: 8,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, 8),
            metadata: serde_json::json!({"name": "test"}),
            ..Default::default()
        };
        let h = w.finish(&opts).unwrap();
        assert!(h.leaf_length > 0);
        assert_eq!(h.addressed_tiles, 65536);
        // Distant "same" tiles are stored once.
        let distinct: std::collections::HashSet<Vec<u8>> = tiles
            .iter()
            .enumerate()
            .map(|(i, t)| data_for(i, t))
            .collect();
        assert_eq!(h.tile_contents, distinct.len() as u64);
        let r = PmtilesReader::open(&path).unwrap();
        assert_eq!(r.header, h);
        assert_eq!(r.metadata().unwrap()["name"], "test");
        let all = r.tiles().unwrap();
        assert_eq!(all.len(), 65536);
        for (i, (t, d)) in all.iter().enumerate() {
            assert_eq!(*t, tiles[i]);
            assert_eq!(*d, &data_for(i, t)[..]);
        }
        // Look up tiles one by one through the leaves.
        for i in (0..tiles.len()).step_by(997) {
            let e = r.find_entry(tiles[i].tile_id()).unwrap().unwrap();
            assert_eq!(r.entry_data(&e).unwrap(), &data_for(i, &tiles[i])[..]);
        }
        assert_eq!(
            r.find_entry(TileCoord::new(9, 0, 0).tile_id()).unwrap(),
            None
        );
        assert_eq!(r.find_entry(0).unwrap(), None);
        // A corrupt leaf error says which leaf.
        drop(r);
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = (h.leaf_offset + h.leaf_length / 2) as usize;
        for b in &mut bytes[mid..mid + 16] {
            *b ^= 0x55;
        }
        std::fs::write(&path, &bytes).unwrap();
        let r = PmtilesReader::open(&path).unwrap();
        let e = format!("{:#}", r.entries().err().unwrap());
        assert!(
            e.contains("read the leaf directory for tiles from 8/"),
            "{e}"
        );
    }

    #[test]
    fn damaged_directories_and_metadata_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.pmtiles");
        let mut w = Writer::create(&path).unwrap();
        w.add_tile(TileCoord::new(0, 0, 0), b"tile").unwrap();
        let h = w
            .finish(&WriterOptions {
                metadata: serde_json::json!({"name": "test"}),
                ..Default::default()
            })
            .unwrap();
        let good = std::fs::read(&path).unwrap();
        for (offset, len, what) in [
            (h.root_offset, h.root_length, "read the root directory"),
            (h.metadata_offset, h.metadata_length, "read the metadata"),
        ] {
            let mut bytes = good.clone();
            // Corrupt the gzip body (after the 10-byte header).
            for b in &mut bytes[(offset + 10) as usize..(offset + len - 8) as usize] {
                *b ^= 0x55;
            }
            std::fs::write(&path, &bytes).unwrap();
            let r = PmtilesReader::open(&path).unwrap();
            let e = match what {
                "read the root directory" => r.entries().err(),
                _ => r.metadata().err(),
            };
            let e = format!("{:#}", e.unwrap());
            assert!(e.contains(what) && e.contains("the file is damaged"), "{e}");
        }
    }

    #[test]
    fn entry_log_roundtrip() {
        let mut log = EntryLog::default();
        let mut want = Vec::new();
        let mut offset = 0u64;
        for i in 0..5000u64 {
            let e = Entry {
                tile_id: i * 7 + (i % 5),
                // Occasionally reuse an earlier tile (non-contiguous offset).
                offset: if i % 11 == 0 { 3 } else { offset },
                length: (i % 300) as u32 + 1,
                run_length: (i % 4) as u32 + 1,
            };
            if i % 11 != 0 {
                offset += e.length as u64;
            }
            log.push(e);
            want.push(e);
        }
        log.last_mut().unwrap().run_length += 2;
        want.last_mut().unwrap().run_length += 2;
        assert_eq!(log.len(), want.len());
        assert_eq!(log.iter().collect::<Vec<_>>(), want);
        // A few bytes per entry.
        assert!(log.buf.len() < want.len() * 6, "{}", log.buf.len());
        assert_eq!(EntryLog::default().iter().count(), 0);
    }
}
