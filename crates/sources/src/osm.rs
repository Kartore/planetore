//! OSM PBF reader.
//!
//! - Pass 1: reads only relations and hands them to plugin preprocessing (only when a plugin needs
//!   it)
//! - Pass 2: reads nodes, then ways, then relations. In ID-sorted PBFs nodes come first, so node
//!   coordinates are all in the node store before way coordinates are looked up
//!
//! Blobs (PBF blocks) are read on a dedicated thread; decompression and feature processing run in
//! parallel on rayon.
//!
//! Multipolygons (relations with `type=multipolygon` / `boundary` / `land_area`): pass 1 collects the
//! relations and their member way IDs, pass 2 keeps those ways' coordinates, and once all ways are
//! read the rings are assembled and emitted ([`crate::multipolygon`]).

use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, channel, sync_channel};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use osmpbf::{BlobDecode, BlobReader, BlobType, ByteOffset, PrimitiveBlock, RelMemberType};
use planetore_core::geom::lonlat_to_world;
use planetore_core::progress::Unit;
use planetore_core::{
    ElementKind, Geometry, GeometrySource, RelationInfo, RelationMember, Source, SourceContext,
    SourceFeature,
};
use rayon::prelude::*;

use crate::multipolygon::{MemberWay, assemble};
use crate::nodestore::{NodeStore, NodeStoreKind, NodeStoreWriter, PackedRun, pack, unpack};
use crate::waystore::{WayStore, WayStoreWriter};

/// How the node store is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStoreChoice {
    /// Start with Packed; switch to Sparse midway if IDs are not sorted.
    Auto,
    Sorted,
    Packed,
    Sparse,
}

impl std::str::FromStr for NodeStoreChoice {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "auto" => Self::Auto,
            "sorted" => Self::Sorted,
            "packed" => Self::Packed,
            "sparse" => Self::Sparse,
            _ => {
                return Err(anyhow!(
                    "unknown node store '{s}' (auto / packed / sorted / sparse)"
                ));
            }
        })
    }
}

impl std::fmt::Display for NodeStoreChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::Sorted => "sorted",
            Self::Packed => "packed",
            Self::Sparse => "sparse",
        })
    }
}

pub struct OsmPbfSource {
    name: String,
    path: PathBuf,
    node_store: NodeStoreChoice,
    tmp_dir: PathBuf,
    multipolygons: bool,
    _temp: Option<tempfile::TempPath>,
}

/// Multipolygon relation collected in pass 1.
struct MpRelation {
    id: i64,
    tags: Vec<(String, String)>,
    /// Member way IDs with the inner role in the low bit (`id << 1 | inner`).
    ways: Vec<i64>,
}

/// Member way kept in pass 2 (coordinates packed with [`pack`]).
struct StoredWay {
    first: i64,
    last: i64,
    coords: Vec<u64>,
}

/// Blocks read and not yet processed, as a multiple of the thread count.
const IN_FLIGHT_PER_THREAD: usize = 8;

/// A block's second stage in [`OsmPbfSource::stream_blocks`].
type SecondStage<'env, B> = Box<dyn FnOnce() -> Result<B> + Send + 'env>;

/// What the tasks of [`OsmPbfSource::stream_blocks`] send to the calling thread.
enum StreamMsg<A, B> {
    First {
        seq: usize,
        offset: Option<u64>,
        value: A,
    },
    Second {
        seq: usize,
        value: B,
    },
    ReadEnd(usize),
    Failed(anyhow::Error),
    Panicked(Box<dyn std::any::Any + Send>),
}

/// Pass 2's first stage of a block: its node coordinates, and the block itself if it has ways.
#[derive(Default)]
struct NodePart {
    coords: NodeCoords,
    ways: Option<PrimitiveBlock>,
}

/// A block's node coordinates for the node store: encoded already for the packed table (so the
/// writer thread only appends), or as `(ID, packed coordinates)`.
enum NodeCoords {
    Run(PackedRun),
    List(Vec<(i64, u64)>),
}

impl Default for NodeCoords {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

impl NodeCoords {
    fn len(&self) -> usize {
        match self {
            Self::Run(r) => r.len(),
            Self::List(l) => l.len(),
        }
    }
}

/// Bounds the blocks in flight in [`OsmPbfSource::stream_blocks`]: the reader waits for room.
struct BlockFlow {
    /// Blocks in flight, and whether to stop.
    state: Mutex<(usize, bool)>,
    room: Condvar,
    limit: usize,
    /// Nanoseconds the reader waited for room.
    waited: AtomicU64,
}

impl BlockFlow {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new((0, false)),
            room: Condvar::new(),
            limit,
            waited: AtomicU64::new(0),
        }
    }

    /// Waits for room for one more block; false once stopped.
    fn enter(&self) -> bool {
        let mut s = self.state.lock().unwrap();
        if s.0 >= self.limit && !s.1 {
            let t = Instant::now();
            while s.0 >= self.limit && !s.1 {
                s = self.room.wait(s).unwrap();
            }
            self.waited
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        s.0 += 1;
        !s.1
    }

    fn in_flight(&self) -> usize {
        self.state.lock().unwrap().0
    }

    fn leave(&self) {
        self.state.lock().unwrap().0 -= 1;
        self.room.notify_one();
    }

    /// Stops the reader when dropped.
    fn stopper(&self) -> impl Drop + '_ {
        struct Stop<'a>(&'a BlockFlow);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.state.lock().unwrap().1 = true;
                self.0.room.notify_all();
            }
        }
        Stop(self)
    }
}

/// Drops the part of a PBF already read from the page cache when the file is large next to the
/// memory, so it does not push out the node store (which ways look up at random) and leaves the
/// memory to sorted records.
struct CacheDropper {
    file: Option<std::fs::File>,
    done: u64,
}

impl CacheDropper {
    /// Drops in steps of this many bytes.
    const STEP: u64 = 256 << 20;

    fn new(path: &Path, len: u64) -> Self {
        // Sorted records stay in memory while there is room, and take about four times the PBF:
        // from an eighth of the memory up, they fill it, and the PBF's page cache would be taken
        // back while allocating.
        let big = planetore_core::stats::available_memory_bytes().is_some_and(|m| len > m / 8);
        let file = (cfg!(target_os = "linux") && big)
            .then(|| std::fs::File::open(path).ok())
            .flatten();
        Self { file, done: 0 }
    }

    /// Drops what lies before `offset`.
    fn drop_before(&mut self, offset: u64) {
        let Some(file) = &self.file else { return };
        if offset < self.done + Self::STEP {
            return;
        }
        planetore_core::stats::drop_page_cache(file, offset, false);
        self.done = offset;
    }
}

/// Decompresses a data blob (`None` for other blobs).
fn decode(blob: osmpbf::Blob) -> Result<Option<PrimitiveBlock>> {
    let offset = blob.offset();
    match blob
        .decode()
        .with_context(|| offset.map_or_else(String::new, at))?
    {
        BlobDecode::OsmData(block) => Ok(Some(block)),
        _ => Ok(None),
    }
}

impl OsmPbfSource {
    pub fn new(name: &str, path: &Path, tmp_dir: &Path) -> Self {
        Self {
            name: name.to_string(),
            path: path.to_path_buf(),
            node_store: NodeStoreChoice::Auto,
            tmp_dir: tmp_dir.to_path_buf(),
            multipolygons: true,
            _temp: None,
        }
    }

    /// Temp file removed after reading (PBF rewritten from OSM XML).
    pub fn with_temp_file(mut self, temp: tempfile::TempPath) -> Self {
        self._temp = Some(temp);
        self
    }

    /// Whether to assemble multipolygon relations (default on).
    /// Turning it off when no rule uses areas lets pass 1 be skipped.
    pub fn with_multipolygons(mut self, on: bool) -> Self {
        self.multipolygons = on;
        self
    }

    pub fn with_node_store(mut self, choice: NodeStoreChoice) -> Self {
        self.node_store = choice;
        self
    }

    /// Header bbox (lon/lat `[west, south, east, north]`).
    fn header_bbox(&self) -> Result<Option<[f64; 4]>> {
        let reader = BlobReader::from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        for blob in reader {
            if let BlobDecode::OsmHeader(h) = blob?.decode()? {
                // osmpbf's top is the north edge, bottom the south edge.
                return Ok(h.bbox().and_then(|b| {
                    let (s, n) = (b.top.min(b.bottom), b.top.max(b.bottom));
                    (b.left < b.right && s < n).then_some([b.left, s, b.right, n])
                }));
            }
        }
        Ok(None)
    }

    /// Replication info from the header (same keys as Planetiler, e.g.
    /// `planetore:<source>:osmosisreplicationtime`).
    fn replication_metadata(&self) -> Result<Vec<(String, serde_json::Value)>> {
        let reader = BlobReader::from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        for blob in reader {
            if let BlobDecode::OsmHeader(h) = blob?.decode()? {
                let key = |k: &str| format!("planetore:{}:osmosisreplication{k}", self.name);
                let mut out = Vec::new();
                if let Some(t) = h.osmosis_replication_timestamp() {
                    out.push((key("time"), utc_timestamp(t).into()));
                }
                if let Some(n) = h.osmosis_replication_sequence_number() {
                    out.push((key("seq"), n.to_string().into()));
                }
                if let Some(u) = h.osmosis_replication_base_url() {
                    out.push((key("url"), u.into()));
                }
                return Ok(out);
            }
        }
        Ok(Vec::new())
    }

    /// Whether the header's optional_features contains `feature` (`Sort.Type_then_ID`,
    /// `LocationsOnWays`, ...).
    fn header_has_feature(&self, feature: &str) -> Result<bool> {
        let reader = BlobReader::from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        for blob in reader {
            if let BlobDecode::OsmHeader(h) = blob?.decode()? {
                return Ok(h.optional_features().iter().any(|f| f == feature));
            }
        }
        Ok(false)
    }

    /// Offsets of data blobs (walks only the blob headers).
    fn data_blob_offsets(&self) -> Result<Vec<ByteOffset>> {
        let mut reader = BlobReader::seekable_from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let mut offsets: Vec<ByteOffset> = Vec::new();
        while let Some(h) = reader.next_header_skip_blob() {
            let (header, offset) = h.with_context(|| after(offsets.last()))?;
            if matches!(header.blob_type(), BlobType::OsmData) {
                offsets.push(offset.context("blob without offset")?);
            }
        }
        Ok(offsets)
    }

    /// Index of the first blob, in type-sorted order, satisfying `pred` (the count if none). `pred`
    /// must stay true for all later blobs once true; binary search decompresses only a few blocks.
    fn first_blob_where(
        &self,
        offsets: &[ByteOffset],
        pred: impl Fn(&PrimitiveBlock) -> bool,
    ) -> Result<usize> {
        let mut reader = BlobReader::seekable_from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let (mut lo, mut hi) = (0, offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let block = reader
                .blob_from_offset(offsets[mid])
                .and_then(|b| b.to_primitiveblock())
                .with_context(|| at(offsets[mid]))?;
            if pred(&block) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        Ok(lo)
    }

    /// In a type-sorted PBF (nodes, ways, relations), the offset of the first data blob containing
    /// relations (`None` without relations).
    fn first_relation_blob(&self) -> Result<Option<ByteOffset>> {
        // Blocks with relations are grouped at the end.
        let pred = |b: &PrimitiveBlock| b.groups().any(|g| g.relations().len() > 0);
        if let Some(found) = self.first_blob_by_bytes(pred)? {
            return Ok(found);
        }
        let offsets = self.data_blob_offsets()?;
        let lo = self.first_blob_where(&offsets, pred)?;
        Ok(offsets.get(lo).copied())
    }

    /// Like [`Self::first_blob_where`] but binary searching byte positions, finding a blob at each
    /// with [`crate::pbf_scan::data_blob_from`], so that not every blob header is read (a walk
    /// over all of them is one small read per blob: Japan, 47,000 blobs, took 4.7 s when the file
    /// was not cached). `None` if this file's headers do not suit that search.
    fn first_blob_by_bytes(
        &self,
        pred: impl Fn(&PrimitiveBlock) -> bool,
    ) -> Result<Option<Option<ByteOffset>>> {
        let open = || {
            std::fs::File::open(&self.path).with_context(|| format!("open {}", self.path.display()))
        };
        let mut file = open()?;
        let len = file.metadata()?.len();
        let mut reader = BlobReader::seekable_from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        // The first data blob, read the usual way, must be found by the search too.
        let mut first = None;
        while let Some(h) = reader.next_header_skip_blob() {
            let (header, offset) = h.with_context(|| after(None))?;
            if matches!(header.blob_type(), BlobType::OsmData) {
                first = offset;
                break;
            }
        }
        let Some(first) = first else {
            return Ok(Some(None));
        };
        let find = |file: &mut std::fs::File, pos: u64, end: u64| {
            crate::pbf_scan::data_blob_from(file, len, pos, end)
                .with_context(|| format!("read {}", self.path.display()))
        };
        if find(&mut file, 0, len)? != Some(first.0) {
            return Ok(None);
        }
        // Every blob before `lo` fails `pred`; `best` passes it, and no blob in [hi, best) exists.
        let (mut lo, mut hi, mut best) = (first.0, len, None);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(b) = find(&mut file, mid, hi)? else {
                hi = mid;
                continue;
            };
            let block = reader
                .blob_from_offset(ByteOffset(b))
                .and_then(|b| b.to_primitiveblock())
                .with_context(|| at(ByteOffset(b)))?;
            if pred(&block) {
                best = Some(ByteOffset(b));
                hi = mid;
            } else {
                lo = b + 1;
            }
        }
        Ok(Some(best))
    }

    /// Computes bounds (lon/lat `[west, south, east, north]`) by reading nodes, for PBFs without a
    /// header bbox (e.g. updated Geofabrik files). Assuming type order, only node blobs (before the
    /// first blob with ways or relations) are read, in parallel.
    fn scan_node_bbox(&self) -> Result<Option<[f64; 4]>> {
        let t = Instant::now();
        let offsets = self.data_blob_offsets()?;
        let end = self.first_blob_where(&offsets, |b| {
            b.groups()
                .any(|g| g.ways().len() > 0 || g.relations().len() > 0)
        })?;
        let threads = rayon::current_num_threads().max(1);
        let per = end.div_ceil(threads * 4).max(1);
        let empty = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let join = |a: [f64; 4], b: [f64; 4]| {
            [
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]
        };
        let b = offsets[..end]
            .par_chunks(per)
            .map(|chunk| -> Result<[f64; 4]> {
                let mut reader = BlobReader::seekable_from_path(&self.path)
                    .with_context(|| format!("open {}", self.path.display()))?;
                let mut file = std::fs::File::open(&self.path)
                    .with_context(|| format!("open {}", self.path.display()))?;
                let mut bufs = crate::pbf_scan::Buffers::default();
                let mut b = empty;
                for &o in chunk {
                    // Read only the lat/lon columns; fall back to osmpbf for unsupported blobs
                    // (error if unreadable).
                    match crate::pbf_scan::node_bounds(&mut file, o.0, &mut bufs) {
                        Some(Some(nb)) => {
                            b = join(b, crate::pbf_scan::to_degrees(nb));
                            continue;
                        }
                        Some(None) => continue,
                        None => {}
                    }
                    let block = reader
                        .blob_from_offset(o)
                        .and_then(|b| b.to_primitiveblock())
                        .with_context(|| at(o))?;
                    let mut add = |lon: f64, lat: f64| {
                        b = join(b, [lon, lat, lon, lat]);
                    };
                    for g in block.groups() {
                        for n in g.dense_nodes() {
                            add(n.lon(), n.lat());
                        }
                        for n in g.nodes() {
                            add(n.lon(), n.lat());
                        }
                    }
                }
                Ok(b)
            })
            .try_reduce(|| empty, |a, b| Ok(join(a, b)))?;
        log::info!(
            "[{}] no bbox in the PBF header: scanned {} node blocks for the bounds in {:.1}s",
            self.name,
            end,
            t.elapsed().as_secs_f64()
        );
        Ok((b[0] <= b[2] && b[1] <= b[3]).then_some(b))
    }

    /// Streams the data blobs (from `start`, if given): a dedicated thread reads them and hands each
    /// to `first` on rayon as soon as it is read, so no block waits for a batch. What `first`
    /// returns goes to `on_first` on the calling thread in block order (the index counts data
    /// blobs). `on_first` may give the block a second stage, which runs on rayon too; its results
    /// go to `on_second`, again in block order. At most `IN_FLIGHT_PER_THREAD × threads` blocks are
    /// in flight. Progress (how far into the file) is reported under the name `stage`.
    fn stream_blocks<'env, A, B, F>(
        &self,
        ctx: &SourceContext<'_>,
        stage: &str,
        start: Option<ByteOffset>,
        first: &'env F,
        mut on_first: impl FnMut(usize, A) -> Result<Option<SecondStage<'env, B>>>,
        mut on_second: impl FnMut(usize, B) -> Result<()>,
    ) -> Result<()>
    where
        A: Send + 'env,
        B: Send + 'env,
        F: Fn(usize, osmpbf::Blob) -> Result<A> + Sync,
    {
        let mut reader = BlobReader::seekable_from_path(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        if let Some(start) = start {
            reader.seek(start)?;
        }
        let file_len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        // Only a read of the whole file drops it: pass 1 reads just the relations at the end, and
        // pass 2 reads everything again right after.
        let mut dropper = CacheDropper::new(&self.path, if start.is_none() { file_len } else { 0 });
        let progress = ctx.progress();
        progress.start(format!("[{}] {stage}", self.name), file_len, Unit::Bytes);
        let flow = BlockFlow::new(rayon::current_num_threads().max(1) * IN_FLIGHT_PER_THREAD);
        let (tx, rx) = channel::<StreamMsg<A, B>>();
        rayon::in_place_scope_fifo(|scope: &rayon::ScopeFifo<'env>| {
            std::thread::scope(|threads| -> Result<()> {
                // Stops the reader however this returns.
                let _stop = flow.stopper();
                let (reader_tx, flow) = (tx.clone(), &flow);
                std::thread::Builder::new()
                    .name("pbf-read".into())
                    .spawn_scoped(threads, move || {
                        let tx = reader_tx;
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let (mut seq, mut last) = (0usize, None);
                            for blob in reader {
                                let blob = match blob {
                                    Ok(b) => b,
                                    Err(e) => {
                                        let e =
                                            anyhow::Error::from(e).context(after(last.as_ref()));
                                        drop(tx.send(StreamMsg::Failed(e)));
                                        return;
                                    }
                                };
                                last = blob.offset().or(last);
                                if !matches!(blob.get_type(), BlobType::OsmData) {
                                    continue;
                                }
                                if !flow.enter() {
                                    return;
                                }
                                let offset = blob.offset().map(|o| o.0);
                                if let Some(o) = offset {
                                    dropper.drop_before(o);
                                }
                                let tx = tx.clone();
                                scope.spawn_fifo(move |_| {
                                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || first(seq, blob),
                                    ));
                                    drop(tx.send(match r {
                                        Ok(Ok(value)) => StreamMsg::First { seq, offset, value },
                                        Ok(Err(e)) => StreamMsg::Failed(e),
                                        Err(panic) => StreamMsg::Panicked(panic),
                                    }));
                                });
                                seq += 1;
                            }
                            drop(tx.send(StreamMsg::ReadEnd(seq)));
                        }));
                        if let Err(panic) = r {
                            drop(tx.send(StreamMsg::Panicked(panic)));
                        }
                    })?;
                let mut firsts: BTreeMap<usize, (Option<u64>, A)> = BTreeMap::new();
                let mut seconds: BTreeMap<usize, B> = BTreeMap::new();
                // Blocks with a second stage whose result is not applied yet, in order.
                let mut staged: VecDeque<usize> = VecDeque::new();
                let (mut next, mut end) = (0usize, None);
                let mut occupancy = planetore_core::stats::Occupancy::<3>::new();
                loop {
                    while let Some((offset, value)) = firsts.remove(&next) {
                        match on_first(next, value)? {
                            Some(job) => {
                                staged.push_back(next);
                                let (tx, seq) = (tx.clone(), next);
                                scope.spawn_fifo(move |_| {
                                    let r =
                                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                                    drop(tx.send(match r {
                                        Ok(Ok(value)) => StreamMsg::Second { seq, value },
                                        Ok(Err(e)) => StreamMsg::Failed(e),
                                        Err(panic) => StreamMsg::Panicked(panic),
                                    }));
                                });
                            }
                            None => flow.leave(),
                        }
                        if let Some(o) = offset {
                            progress.set(o);
                        }
                        next += 1;
                    }
                    while let Some(&seq) = staged.front()
                        && let Some(value) = seconds.remove(&seq)
                    {
                        staged.pop_front();
                        on_second(seq, value)?;
                    }
                    if end == Some(next) && staged.is_empty() {
                        break;
                    }
                    occupancy.set([flow.in_flight(), firsts.len(), staged.len() - seconds.len()]);
                    match rx.recv() {
                        Ok(StreamMsg::First { seq, offset, value }) => {
                            firsts.insert(seq, (offset, value));
                        }
                        Ok(StreamMsg::Second { seq, value }) => {
                            flow.leave();
                            seconds.insert(seq, value);
                        }
                        Ok(StreamMsg::ReadEnd(n)) => end = Some(n),
                        Ok(StreamMsg::Failed(e)) => return Err(e),
                        Ok(StreamMsg::Panicked(panic)) => std::panic::resume_unwind(panic),
                        Err(_) => unreachable!("this thread holds a sender"),
                    }
                }
                occupancy.set([0; 3]);
                // Blocks leave the first stage in order: one slow block holds the later ones.
                let [in_flight, held, second] = occupancy.averages();
                log::info!(
                    "[{}] {stage}: the reader waited {:.1}s for room ({} blocks in flight at most); \
                     on average {in_flight:.0} blocks were in flight: {:.0} in their first stage, \
                     {held:.0} done with it but waiting for an earlier block, {second:.0} in their \
                     second stage",
                    self.name,
                    flow.waited.load(Ordering::Relaxed) as f64 / 1e9,
                    flow.limit,
                    (in_flight - held - second).max(0.0),
                );
                progress.set(file_len);
                Ok(())
            })
        })
    }

    /// Pass 1: plugin relation preprocessing and multipolygon collection.
    ///
    /// PBFs are usually sorted by type (nodes, ways, relations) with relations grouped at the end,
    /// so only that part is read. Returns where it starts (pass 2 verifies the blobs before
    /// contain no relations; the file length without relations).
    fn relation_pass(
        &self,
        ctx: &SourceContext<'_>,
        plugins: bool,
    ) -> Result<(Vec<MpRelation>, u64)> {
        let t = Instant::now();
        let count = AtomicU64::new(0);
        let mut multipolygons = Vec::new();
        let Some(start) = self.first_relation_blob()? else {
            log::info!("[{}] pass 1: no relations", self.name);
            return Ok((Vec::new(), u64::MAX));
        };
        let first = |_: usize, blob: osmpbf::Blob| -> Result<Vec<MpRelation>> {
            let Some(block) = decode(blob)? else {
                return Ok(Vec::new());
            };
            let mut found = Vec::new();
            let mut tags = Vec::new();
            let mut members = Vec::new();
            for g in block.groups() {
                for r in g.relations() {
                    tags.clear();
                    tags.extend(r.tags());
                    count.fetch_add(1, Ordering::Relaxed);
                    if self.multipolygons && is_area_relation(&tags) {
                        found.push(MpRelation {
                            id: r.id(),
                            tags: tags
                                .iter()
                                .map(|(k, v)| (k.to_string(), v.to_string()))
                                .collect(),
                            ways: r
                                .members()
                                .filter(|m| m.member_type == RelMemberType::Way)
                                .map(|m| {
                                    (m.member_id << 1) | m.role().is_ok_and(|r| r == "inner") as i64
                                })
                                .collect(),
                        });
                    }
                    if !plugins {
                        continue;
                    }
                    members.clear();
                    members.extend(r.members().map(|m| RelationMember {
                        kind: match m.member_type {
                            RelMemberType::Node => ElementKind::Node,
                            RelMemberType::Way => ElementKind::Way,
                            RelMemberType::Relation => ElementKind::Relation,
                        },
                        id: m.member_id,
                        role: m.role().unwrap_or(""),
                    }));
                    ctx.preprocess_relation(&RelationInfo {
                        source: &self.name,
                        id: r.id(),
                        tags: &tags,
                        members: &members,
                    });
                }
            }
            Ok(found)
        };
        self.stream_blocks(
            ctx,
            "pass 1",
            Some(start),
            &first,
            |_, found| {
                multipolygons.extend(found);
                Ok(None::<SecondStage<'_, ()>>)
            },
            |_, ()| Ok(()),
        )?;
        log::info!(
            "[{}] pass 1: {} relations ({} multipolygons) in {:.1}s (from byte {})",
            self.name,
            count.load(Ordering::Relaxed),
            multipolygons.len(),
            t.elapsed().as_secs_f64(),
            start.0
        );
        Ok((multipolygons, start.0))
    }

    /// Pass 2: emits nodes and ways and returns the coordinates of multipolygon members (`members`,
    /// sorted).
    fn main_pass(
        &self,
        ctx: &SourceContext<'_>,
        kind: NodeStoreKind,
        members: &[i64],
        relations_at: u64,
        locations_on_ways: bool,
    ) -> Result<WayStore> {
        let plugins = ctx.wants_relations();
        let t = Instant::now();
        std::fs::create_dir_all(&self.tmp_dir)?;
        let mut kept = WayStoreWriter::new(&self.tmp_dir)
            .with_context(|| self.tmp_write("multipolygon member ways"))?;
        // PBFs whose ways carry node coordinates (`osmium add-locations-to-ways`) need no node store.
        let mut writer = if locations_on_ways {
            None
        } else {
            Some(NodeWriterThread::spawn(
                NodeStoreWriter::new(kind, &self.tmp_dir)
                    .with_context(|| self.tmp_write("node locations"))?,
            )?)
        };
        let store: OnceLock<NodeStore> = OnceLock::new();
        // Ways look up the node store at random: memory budgets leave its page cache alone while
        // this pass runs.
        let mut cache_reservation = None;
        let stats = PassStats::default();
        let mut late_nodes = 0u64;
        // The packed table's encoding is done in parallel too.
        let encode_runs = matches!(kind, NodeStoreKind::Packed | NodeStoreKind::Auto);
        // Reuse feature workers across blocks: creating one per block reserved (and dropped) a
        // flush-sized record buffer for every node and way block.
        let workers = Mutex::new(Vec::new());
        let max_workers = rayon::current_num_threads().max(1);
        // Nodes: collected in parallel, then sent to the store in block order (to keep the order).
        let first = |_: usize, blob: osmpbf::Blob| -> Result<NodePart> {
            let offset = blob.offset().map_or(u64::MAX, |o| o.0);
            let Some(block) = decode(blob)? else {
                return Ok(NodePart::default());
            };
            // If the data blocks skipped in pass 1 contain relations, the PBF is not type-sorted
            // (and those relations were missed).
            if offset < relations_at && block.groups().any(|g| g.relations().len() > 0) {
                anyhow::bail!(
                    "{}: relations come before nodes or ways; the PBF is not sorted by type \
                     (sort it with `osmium sort`)",
                    self.path.display()
                );
            }
            let coords = {
                let mut w = workers
                    .lock()
                    .unwrap()
                    .pop()
                    .unwrap_or_else(|| ctx.worker());
                let mut tags = Vec::new();
                let coords = process_nodes(
                    &self.name,
                    &block,
                    &mut w,
                    &mut tags,
                    &stats,
                    !locations_on_ways,
                );
                let mut pool = workers.lock().unwrap();
                if pool.len() < max_workers {
                    pool.push(w);
                }
                coords
            };
            let coords = match encode_runs.then(|| PackedRun::encode(&coords)).flatten() {
                Some(run) => NodeCoords::Run(run),
                None => NodeCoords::List(coords),
            };
            let has_ways = block.groups().any(|g| g.ways().len() > 0);
            Ok(NodePart {
                coords,
                ways: has_ways.then_some(block),
            })
        };
        let (store, stats) = (&store, &stats);
        // Ways: once every node before the first way is stored.
        let on_first = |_: usize, part: NodePart| -> Result<Option<SecondStage<'_, _>>> {
            if let Some(wr) = writer.as_mut() {
                wr.send(vec![part.coords])
                    .with_context(|| self.tmp_write("node locations"))?;
            } else if !locations_on_ways {
                late_nodes += part.coords.len() as u64;
            }
            let Some(block) = part.ways else {
                return Ok(None);
            };
            if let Some(wr) = writer.take() {
                let s = wr
                    .finish()
                    .with_context(|| self.tmp_write("node locations"))?;
                log::info!(
                    "[{}] stored {} node locations ({:?}, {:.1} MiB) in {:.1}s",
                    self.name,
                    s.len(),
                    s.kind(),
                    s.file_bytes() as f64 / (1 << 20) as f64,
                    t.elapsed().as_secs_f64()
                );
                cache_reservation =
                    Some(planetore_core::stats::CacheReservation::new(s.file_bytes()));
                drop(store.set(s));
            }
            let workers = &workers;
            Ok(Some(Box::new(move || {
                let ways = Ways {
                    source: &self.name,
                    store: store.get(),
                    members,
                    untagged: plugins,
                    stats,
                };
                let mut w = workers
                    .lock()
                    .unwrap()
                    .pop()
                    .unwrap_or_else(|| ctx.worker());
                let (mut tags, mut refs, mut locs) = (Vec::new(), Vec::new(), Vec::new());
                let found = ways.process(&block, &mut w, &mut tags, &mut refs, &mut locs);
                let mut pool = workers.lock().unwrap();
                if pool.len() < max_workers {
                    pool.push(w);
                }
                Ok(found)
            })))
        };
        let on_second = |_: usize, found: Vec<(i64, StoredWay)>| -> Result<()> {
            for (id, s) in found {
                kept.put(id, s.first, s.last, &s.coords)
                    .with_context(|| self.tmp_write("multipolygon member ways"))?;
            }
            Ok(())
        };
        self.stream_blocks(ctx, "pass 2", None, &first, on_first, on_second)?;
        // The node store is read no more.
        drop(cache_reservation);
        if late_nodes > 0 {
            log::warn!(
                "[{}] {late_nodes} nodes came after ways and were ignored (is the PBF sorted?)",
                self.name
            );
        }
        log::info!(
            "[{}] pass 2: {} nodes, {} ways ({} tagged), {} missing node refs in {:.1}s",
            self.name,
            stats.nodes.load(Ordering::Relaxed),
            stats.ways.load(Ordering::Relaxed),
            stats.tagged_ways.load(Ordering::Relaxed),
            stats.missing_refs.load(Ordering::Relaxed),
            t.elapsed().as_secs_f64()
        );
        let kept = kept
            .finish()
            .with_context(|| self.tmp_write("multipolygon member ways"))?;
        log::info!(
            "[{}] stored {} member ways of multipolygons ({} nodes, {:.1} MiB)",
            self.name,
            kept.len(),
            kept.nodes(),
            kept.file_bytes() as f64 / (1 << 20) as f64
        );
        Ok(kept)
    }

    /// After all ways are read, assembles and emits multipolygons.
    fn multipolygon_pass(
        &self,
        ctx: &SourceContext<'_>,
        relations: &[MpRelation],
        ways: &WayStore,
    ) {
        let t = Instant::now();
        let stats = MultipolygonStats::default();
        relations.par_iter().for_each_init(
            || (ctx.worker(), Vec::new()),
            |(w, tags), r| {
                tags.clear();
                tags.extend(r.tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                let geom = RelationGeometry {
                    relation: r,
                    ways,
                    stats: &stats,
                    cache: OnceCell::new(),
                };
                w.process(&SourceFeature {
                    text_tags: &[],
                    source: &self.name,
                    source_layer: None,
                    kind: ElementKind::Relation,
                    id: r.id,
                    tags,
                    geometry: &geom,
                });
            },
        );
        log::info!(
            "[{}] {} multipolygons ({} could not be built, {} built from incomplete members) in {:.1}s",
            self.name,
            relations.len(),
            stats.failed.load(Ordering::Relaxed),
            stats.partial.load(Ordering::Relaxed),
            t.elapsed().as_secs_f64()
        );
    }
}

/// Multipolygon geometry, assembled lazily on first use (the result is cached so a relation used by
/// several layers is assembled once).
struct RelationGeometry<'a> {
    relation: &'a MpRelation,
    ways: &'a WayStore,
    stats: &'a MultipolygonStats,
    cache: OnceCell<Option<Geometry>>,
}

impl GeometrySource for RelationGeometry<'_> {
    fn can_be_polygon(&self) -> bool {
        !self.relation.ways.is_empty()
    }

    fn polygon(&self) -> Option<Geometry> {
        self.cache.get_or_init(|| self.build()).clone()
    }
}

impl RelationGeometry<'_> {
    fn build(&self) -> Option<Geometry> {
        let r = self.relation;
        let mut members = Vec::with_capacity(r.ways.len());
        let mut missing = 0;
        for &w in &r.ways {
            let id = w >> 1;
            let inner = (w & 1) != 0;
            // Skip missing members (ways outside the extract) and build from the remaining closed
            // rings (as Planetiler does).
            let Some(w) = self.ways.get(id) else {
                missing += 1;
                continue;
            };
            members.push(MemberWay {
                first: w.first,
                last: w.last,
                points: w
                    .coords()
                    .map(|p| {
                        let (lat, lon) = unpack(p);
                        node_point(lat, lon)
                    })
                    .collect(),
                inner,
            });
        }
        let a = assemble(&members, missing > 0);
        if missing > 0 || a.unclosed > 0 {
            log::debug!(
                "multipolygon r{}: {missing} missing way(s), {} unclosed ring(s), {} polygon(s)",
                r.id,
                a.unclosed,
                a.polygons.len()
            );
        }
        if a.polygons.is_empty() {
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if missing > 0 || a.unclosed > 0 {
            self.stats.partial.fetch_add(1, Ordering::Relaxed);
        }
        Some(Geometry::Polygon(a.polygons))
    }
}

/// Counts of multipolygon assembly results.
#[derive(Default)]
struct MultipolygonStats {
    /// No polygon produced at all.
    failed: AtomicU64,
    /// Built from the remaining members when some were missing or a chain did not close.
    partial: AtomicU64,
}

#[derive(Default)]
struct PassStats {
    nodes: AtomicU64,
    ways: AtomicU64,
    tagged_ways: AtomicU64,
    missing_refs: AtomicU64,
}

fn node_point(lat_e7: i32, lon_e7: i32) -> [f64; 2] {
    lonlat_to_world(lon_e7 as f64 * 1e-7, lat_e7 as f64 * 1e-7)
}

struct NodeGeometry([f64; 2]);

impl GeometrySource for NodeGeometry {
    fn can_be_point(&self) -> bool {
        true
    }
    fn point(&self) -> Option<Geometry> {
        Some(Geometry::Point(vec![self.0]))
    }
}

fn process_nodes<'a>(
    source: &str,
    block: &'a PrimitiveBlock,
    w: &mut planetore_core::FeatureWorker<'_>,
    tags: &mut Vec<(&'a str, &'a str)>,
    stats: &PassStats,
    keep_locations: bool,
) -> Vec<(i64, u64)> {
    // Reserve exactly the block's node count so the coordinates do not grow through repeated
    // reallocations (blocks hold thousands of nodes).
    let mut out = Vec::with_capacity(if keep_locations {
        block
            .groups()
            .map(|g| g.dense_nodes().len() + g.nodes().len())
            .sum()
    } else {
        0
    });
    let mut count = 0u64;
    let mut handle = |id: i64, lat: i32, lon: i32, tags: &[(&str, &str)]| {
        if !tags.is_empty() {
            let g = NodeGeometry(node_point(lat, lon));
            w.process(&SourceFeature {
                text_tags: &[],
                source,
                source_layer: None,
                kind: ElementKind::Node,
                id,
                tags,
                geometry: &g,
            });
        }
    };
    for g in block.groups() {
        for n in g.dense_nodes() {
            let (lat, lon) = (n.decimicro_lat(), n.decimicro_lon());
            if keep_locations {
                out.push((n.id(), pack(lat, lon)));
            }
            count += 1;
            tags.clear();
            tags.extend(n.tags());
            handle(n.id(), lat, lon, tags);
        }
        for n in g.nodes() {
            let (lat, lon) = (n.decimicro_lat(), n.decimicro_lon());
            if keep_locations {
                out.push((n.id(), pack(lat, lon)));
            }
            count += 1;
            tags.clear();
            tags.extend(n.tags());
            handle(n.id(), lat, lon, tags);
        }
    }
    stats.nodes.fetch_add(count, Ordering::Relaxed);
    out
}

/// Node coordinates carried by the way (`LocationsOnWays`). osmium writes out-of-range values for
/// nodes without coordinates.
fn way_locations(way: &osmpbf::Way<'_>, out: &mut Vec<Option<u64>>) {
    out.clear();
    out.extend(way.node_locations().map(|l| {
        let (lat, lon) = (l.decimicro_lat(), l.decimicro_lon());
        ((-900_000_000..=900_000_000).contains(&lat)
            && (-1_800_000_000..=1_800_000_000).contains(&lon))
        .then(|| pack(lat, lon))
    }));
}

/// Way geometry; node coordinates are looked up lazily on first use (and cached, so a way emitted to
/// several layers, such as roads, is looked up once).
struct WayGeometry<'a> {
    refs: &'a [i64],
    /// Node coordinate table. `None` uses the coordinates carried by the way (`locations`).
    store: Option<&'a NodeStore>,
    /// Coordinates carried by the way (`LocationsOnWays`; same length as `refs`, `None` for nodes
    /// without coordinates).
    locations: &'a [Option<u64>],
    area_tag: Option<&'a str>,
    missing: &'a AtomicU64,
    /// World coordinates and the number of nodes with missing coordinates.
    cache: OnceCell<(Vec<[f64; 2]>, usize)>,
}

impl WayGeometry<'_> {
    fn closed(&self) -> bool {
        self.refs.len() >= 4 && self.refs.first() == self.refs.last()
    }

    fn coords(&self) -> &(Vec<[f64; 2]>, usize) {
        self.cache.get_or_init(|| self.lookup_coords())
    }

    /// Packed node coordinates (`None` for missing nodes).
    fn packed(&self) -> Vec<Option<u64>> {
        let n = self.refs.len();
        let mut out = Vec::with_capacity(n);
        match self.store {
            Some(store) => store.get_many(self.refs, &mut out),
            None if self.locations.len() == n => out.extend_from_slice(self.locations),
            // If the coordinate count does not match, treat every node as missing.
            None => out.resize(n, None),
        }
        out
    }

    fn lookup_coords(&self) -> (Vec<[f64; 2]>, usize) {
        let mut pts = Vec::with_capacity(self.refs.len());
        let mut missing = 0;
        for p in self.packed() {
            match p {
                Some(p) => {
                    let (lat, lon) = unpack(p);
                    pts.push(node_point(lat, lon));
                }
                None => missing += 1,
            }
        }
        if missing > 0 {
            self.missing.fetch_add(missing as u64, Ordering::Relaxed);
        }
        (pts, missing)
    }
}

impl WayGeometry<'_> {
    /// Shape kept for multipolygons (`None` if any node is missing).
    fn stored(&self) -> Option<StoredWay> {
        let coords: Option<Vec<u64>> = self.packed().into_iter().collect();
        let coords = coords?;
        (coords.len() >= 2).then(|| StoredWay {
            first: self.refs[0],
            last: self.refs[self.refs.len() - 1],
            coords,
        })
    }
}

impl GeometrySource for WayGeometry<'_> {
    fn can_be_line(&self) -> bool {
        // A closed way with area=yes is treated as an area.
        self.refs.len() >= 2 && !(self.closed() && self.area_tag == Some("yes"))
    }

    fn can_be_polygon(&self) -> bool {
        self.closed() && self.area_tag != Some("no")
    }

    fn line(&self) -> Option<Geometry> {
        let (pts, _) = self.coords();
        (pts.len() >= 2).then(|| Geometry::Line(vec![pts.clone()]))
    }

    fn polygon(&self) -> Option<Geometry> {
        let (pts, missing) = self.coords();
        (*missing == 0 && pts.len() >= 4).then(|| Geometry::Polygon(vec![vec![pts.clone()]]))
    }
}

struct Ways<'a> {
    source: &'a str,
    /// `None` uses the coordinates carried by the way.
    store: Option<&'a NodeStore>,
    /// Way IDs of multipolygon members (sorted).
    members: &'a [i64],
    /// Whether to emit untagged ways too (relation preprocessing plugins look at boundary members
    /// etc.).
    untagged: bool,
    stats: &'a PassStats,
}

impl Ways<'_> {
    /// Emits a block's ways and returns the coordinates of multipolygon members.
    fn process<'b>(
        &self,
        block: &'b PrimitiveBlock,
        w: &mut planetore_core::FeatureWorker<'_>,
        tags: &mut Vec<(&'b str, &'b str)>,
        refs: &mut Vec<i64>,
        locations: &mut Vec<Option<u64>>,
    ) -> Vec<(i64, StoredWay)> {
        let mut kept = Vec::new();
        let mut n = 0u64;
        let mut tagged = 0u64;
        // Way IDs are ascending in type-sorted PBFs, so walk the sorted member list with a cursor
        // instead of binary searching for every way.
        let mut member_cursor = 0usize;
        let mut last_id = i64::MIN;
        for g in block.groups() {
            for way in g.ways() {
                n += 1;
                let id = way.id();
                let member = if self.members.is_empty() {
                    false
                } else if id < last_id || last_id == i64::MIN {
                    member_cursor = self.members.partition_point(|&m| m < id);
                    self.members.get(member_cursor) == Some(&id)
                } else {
                    while member_cursor < self.members.len() && self.members[member_cursor] < id {
                        member_cursor += 1;
                    }
                    self.members.get(member_cursor) == Some(&id)
                };
                last_id = id;
                tags.clear();
                tags.extend(way.tags());
                if tags.is_empty() && !member && !self.untagged {
                    continue;
                }
                refs.clear();
                refs.extend(way.refs());
                if self.store.is_none() {
                    way_locations(&way, locations);
                }
                let geom = WayGeometry {
                    refs,
                    store: self.store,
                    locations,
                    area_tag: tags.iter().find(|(k, _)| *k == "area").map(|(_, v)| *v),
                    missing: &self.stats.missing_refs,
                    cache: OnceCell::new(),
                };
                if member && let Some(s) = geom.stored() {
                    kept.push((id, s));
                }
                if tags.is_empty() && !self.untagged {
                    continue;
                }
                tagged += !tags.is_empty() as u64;
                w.process(&SourceFeature {
                    text_tags: &[],
                    source: self.source,
                    source_layer: None,
                    kind: ElementKind::Way,
                    id,
                    tags,
                    geometry: &geom,
                });
            }
        }
        self.stats.ways.fetch_add(n, Ordering::Relaxed);
        self.stats.tagged_ways.fetch_add(tagged, Ordering::Relaxed);
        kept
    }
}

impl Source for OsmPbfSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn bounds(&self) -> Result<Option<[f64; 4]>> {
        let bbox = match self.header_bbox().map_err(|e| self.explain(e))? {
            Some(b) => Some(b),
            None => self.scan_node_bbox().map_err(|e| self.explain(e))?,
        };
        Ok(bbox)
    }

    fn clip_to_bounds(&self) -> bool {
        false
    }

    fn metadata(&self) -> Result<Vec<(String, serde_json::Value)>> {
        self.replication_metadata().map_err(|e| self.explain(e))
    }

    fn read(&self, ctx: &SourceContext<'_>) -> Result<()> {
        self.read_all(ctx).map_err(|e| self.explain(e))
    }
}

impl OsmPbfSource {
    /// Error context on read failure: if it failed as a PBF, make clear the file is damaged or
    /// truncated.
    fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        if !e
            .chain()
            .any(|c| c.downcast_ref::<osmpbf::Error>().is_some())
        {
            return e.context(format!("read {}", self.path.display()));
        }
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        e.context(format!(
            "read {} ({}): the file is damaged or cut short \
             (an incomplete download? compare its size or checksum with the source)",
            self.path.display(),
            planetore_core::progress::human_bytes(size as f64)
        ))
    }

    /// Error context when writing a temp file fails (so a full disk points at changing the temp
    /// location).
    fn tmp_write(&self, what: &str) -> String {
        format!(
            "write {what} to a temporary file in {} (is the disk full? another place can be given with --tmp-dir)",
            self.tmp_dir.display()
        )
    }

    fn read_all(&self, ctx: &SourceContext<'_>) -> Result<()> {
        let locations_on_ways = self.header_has_feature("LocationsOnWays")?;
        if locations_on_ways {
            log::info!(
                "[{}] the ways carry their node locations (LocationsOnWays); not storing nodes",
                self.name
            );
        }
        let kind = match self.node_store {
            NodeStoreChoice::Sorted => NodeStoreKind::Sorted,
            NodeStoreChoice::Packed => NodeStoreKind::Packed,
            NodeStoreChoice::Sparse => NodeStoreKind::Sparse,
            // Often ID-sorted even when the header does not say so (e.g. Geofabrik extracts);
            // switch midway if not.
            NodeStoreChoice::Auto => {
                if self.header_has_feature("Sort.Type_then_ID")? {
                    NodeStoreKind::Packed
                } else {
                    NodeStoreKind::Auto
                }
            }
        };
        let plugins = ctx.wants_relations();
        let (relations, relations_at) = if plugins || self.multipolygons {
            self.relation_pass(ctx, plugins)?
        } else {
            (Vec::new(), 0)
        };
        let mut members: Vec<i64> = relations
            .iter()
            .flat_map(|r| r.ways.iter().map(|&w| w >> 1))
            .collect();
        members.sort_unstable();
        members.dedup();
        let ways = self.main_pass(ctx, kind, &members, relations_at, locations_on_ways)?;
        drop(members);
        if !relations.is_empty() {
            self.multipolygon_pass(ctx, &relations, &ways);
        }
        Ok(())
    }
}

/// Node coordinates per block.
type NodeBatch = Vec<NodeCoords>;

/// Writes node coordinates to the node store on a dedicated thread. Writing is single-threaded (to
/// keep ID order), so it overlaps with decompressing and processing the next blocks.
struct NodeWriterThread {
    tx: Option<SyncSender<NodeBatch>>,
    handle: Option<JoinHandle<Result<NodeStore>>>,
}

impl NodeWriterThread {
    fn spawn(mut writer: NodeStoreWriter) -> Result<Self> {
        let (tx, rx) = sync_channel::<NodeBatch>(256);
        let handle = std::thread::Builder::new()
            .name("node-store".into())
            .spawn(move || -> Result<NodeStore> {
                for batch in rx {
                    for coords in batch {
                        match coords {
                            NodeCoords::Run(run) => writer.put_run(&run)?,
                            NodeCoords::List(list) => {
                                for (id, p) in list {
                                    writer.put(id, p)?;
                                }
                            }
                        }
                    }
                }
                writer.finish()
            })?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    /// Sends coordinates in block order. Returns the writer's error if it has stopped.
    fn send(&mut self, coords: NodeBatch) -> Result<()> {
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(coords).is_ok());
        if sent {
            return Ok(());
        }
        match self.join() {
            Err(e) => Err(e),
            Ok(_) => Err(anyhow!("the node store writer stopped")),
        }
    }

    /// Finishes writing and returns the node store.
    fn finish(mut self) -> Result<NodeStore> {
        self.join()
    }

    fn join(&mut self) -> Result<NodeStore> {
        self.tx = None;
        let handle = self
            .handle
            .take()
            .ok_or_else(|| anyhow!("the node store writer stopped"))?;
        match handle.join() {
            Ok(r) => r,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
}

impl Drop for NodeWriterThread {
    /// Waits for the writer to close its temp file even when exiting early on error.
    fn drop(&mut self) {
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Relations assembled as areas (multipolygon / boundary / land_area, as in Planetiler).
/// National parks and protected areas are often `type=boundary`.
fn is_area_relation(tags: &[(&str, &str)]) -> bool {
    tags.iter()
        .any(|&(k, v)| k == "type" && matches!(v, "multipolygon" | "boundary" | "land_area"))
}

/// Offset of a corrupt blob (error context).
fn at(offset: ByteOffset) -> String {
    format!("the block at byte {}", offset.0)
}

/// Header offset of a blob that could not be read (right after the last readable blob).
fn after(last: Option<&ByteOffset>) -> String {
    match last {
        Some(o) => format!("the block after byte {}", o.0),
        None => "the first block".to_string(),
    }
}

/// UNIX time (seconds) to ISO 8601 UTC (`2026-12-05T00:21:24Z`).
fn utc_timestamp(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::{BuildOptions, LayerRegistry, Pipeline};

    // Minimal PBF writer for tests (uncompressed raw blobs).

    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn zigzag(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)) as u64
    }

    fn field_varint(out: &mut Vec<u8>, field: u64, v: u64) {
        varint(out, field << 3);
        varint(out, v);
    }

    fn field_bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
        varint(out, (field << 3) | 2);
        varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }

    fn packed(vs: &[u64]) -> Vec<u8> {
        let mut b = Vec::new();
        for &v in vs {
            varint(&mut b, v);
        }
        b
    }

    fn blob(out: &mut Vec<u8>, kind: &str, data: &[u8]) {
        let mut blob = Vec::new();
        field_bytes(&mut blob, 1, data); // raw
        field_varint(&mut blob, 2, data.len() as u64); // raw_size
        let mut header = Vec::new();
        field_bytes(&mut header, 1, kind.as_bytes());
        field_varint(&mut header, 3, blob.len() as u64);
        out.extend_from_slice(&(header.len() as u32).to_be_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&blob);
    }

    /// String table: 0 = "", 1 = "type", 2 = "multipolygon", 3 = "outer", 4 = "natural", 5 = "wood"
    fn block(group: &[u8]) -> Vec<u8> {
        let mut st = Vec::new();
        for s in ["", "type", "multipolygon", "outer", "natural", "wood"] {
            field_bytes(&mut st, 1, s.as_bytes());
        }
        let mut b = Vec::new();
        field_bytes(&mut b, 1, &st);
        field_bytes(&mut b, 2, group);
        b
    }

    fn node_block() -> Vec<u8> {
        let mut g = Vec::new();
        for (id, lat, lon) in [(1, 0, 0), (2, 0, 1000), (3, 1000, 1000)] {
            let mut n = Vec::new();
            field_varint(&mut n, 1, zigzag(id));
            field_varint(&mut n, 8, zigzag(lat));
            field_varint(&mut n, 9, zigzag(lon));
            field_bytes(&mut g, 1, &n);
        }
        block(&g)
    }

    fn way_block() -> Vec<u8> {
        let mut w = Vec::new();
        field_varint(&mut w, 1, 10);
        // 1 -> 2 -> 3 -> 1 (delta-encoded)
        field_bytes(
            &mut w,
            8,
            &packed(&[zigzag(1), zigzag(1), zigzag(1), zigzag(-2)]),
        );
        let mut g = Vec::new();
        field_bytes(&mut g, 3, &w);
        block(&g)
    }

    fn relation_block() -> Vec<u8> {
        let mut r = Vec::new();
        field_varint(&mut r, 1, 20);
        field_bytes(&mut r, 2, &packed(&[1, 4])); // type, natural
        field_bytes(&mut r, 3, &packed(&[2, 5])); // multipolygon, wood
        field_bytes(&mut r, 8, &packed(&[3])); // outer
        field_bytes(&mut r, 9, &packed(&[zigzag(10)]));
        field_bytes(&mut r, 10, &packed(&[1])); // way
        let mut g = Vec::new();
        field_bytes(&mut g, 4, &r);
        block(&g)
    }

    fn write_pbf(path: &Path, blocks: &[Vec<u8>]) {
        write_pbf_with_header(path, blocks, |_| {});
    }

    /// `extra` adds fields to the header.
    fn write_pbf_with_header(path: &Path, blocks: &[Vec<u8>], extra: impl Fn(&mut Vec<u8>)) {
        let mut out = Vec::new();
        let mut header = Vec::new();
        field_bytes(&mut header, 4, b"OsmSchema-V0.6");
        extra(&mut header);
        blob(&mut out, "OSMHeader", &header);
        for b in blocks {
            blob(&mut out, "OSMData", b);
        }
        std::fs::write(path, out).unwrap();
    }

    fn run(path: &Path, dir: &Path) -> Result<()> {
        let options = BuildOptions {
            tmp_dir: dir.to_path_buf(),
            ..Default::default()
        };
        let pipeline = Pipeline::new(options, LayerRegistry::new(), Vec::new());
        let source = OsmPbfSource::new("osm", path, dir);
        pipeline
            .run(&[&source], &dir.join("out.pmtiles"))
            .map(|_| ())
    }

    /// Without a header bbox, bounds are computed by reading nodes.
    #[test]
    fn bounds_from_nodes_without_a_header_bbox() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nobbox.osm.pbf");
        write_pbf(&path, &[node_block(), way_block(), relation_block()]);
        let source = OsmPbfSource::new("osm", &path, dir.path());
        assert_eq!(source.header_bbox().unwrap(), None);
        let b = source.bounds().unwrap().unwrap();
        let want = [0.0, 0.0, 0.0001, 0.0001];
        for (got, want) in b.iter().zip(want) {
            assert!((got - want).abs() < 1e-12, "{b:?}");
        }
        // No nodes, no bounds.
        write_pbf(&path, &[way_block()]);
        let source = OsmPbfSource::new("osm", &path, dir.path());
        assert_eq!(source.bounds().unwrap(), None);
    }

    /// The fast bounds scan matches the bounds from reading all nodes with osmpbf (real zlib
    /// dense-node data).
    #[test]
    fn fast_bounds_match_reading_every_node() {
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/sapporo.osm.pbf"
        ));
        let dir = tempfile::tempdir().unwrap();
        let fast = OsmPbfSource::new("osm", path, dir.path())
            .scan_node_bbox()
            .unwrap()
            .unwrap();
        let mut want = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        osmpbf::ElementReader::from_path(path)
            .unwrap()
            .for_each(|e| {
                let (lon, lat) = match e {
                    osmpbf::Element::DenseNode(n) => (n.lon(), n.lat()),
                    osmpbf::Element::Node(n) => (n.lon(), n.lat()),
                    _ => return,
                };
                want = [
                    want[0].min(lon),
                    want[1].min(lat),
                    want[2].max(lon),
                    want[3].max(lat),
                ];
            })
            .unwrap();
        assert_eq!(fast, want);
    }

    #[test]
    fn a_cut_short_file_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.osm.pbf");
        // No header bbox, so node blobs are read to compute bounds.
        write_pbf(&path, &[node_block(), node_block()]);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 10]).unwrap();
        let source = OsmPbfSource::new("osm", &path, dir.path());
        let err = format!("{:#}", source.bounds().unwrap_err());
        assert!(err.contains("damaged or cut short"), "{err}");
        assert!(err.contains("the block at byte"), "{err}");
    }

    #[test]
    fn utc_timestamps() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_timestamp(1_796_430_084), "2026-12-05T00:21:24Z");
        assert_eq!(utc_timestamp(-1), "1969-12-31T23:59:59Z");
    }

    /// Header replication info goes into the output metadata (same keys as Planetiler).
    #[test]
    fn replication_metadata_goes_to_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repl.osm.pbf");
        write_pbf_with_header(&path, &[node_block(), way_block()], |h| {
            field_varint(h, 32, 1_796_430_084);
            field_varint(h, 33, 4_321);
            field_bytes(h, 34, b"https://download.geofabrik.de/asia/japan-updates");
        });
        run(&path, dir.path()).unwrap();
        let r =
            planetore_core::pmtiles::PmtilesReader::open(&dir.path().join("out.pmtiles")).unwrap();
        let m = r.metadata().unwrap();
        assert_eq!(
            m["planetore:osm:osmosisreplicationtime"],
            "2026-12-05T00:21:24Z"
        );
        assert_eq!(m["planetore:osm:osmosisreplicationseq"], "4321");
        assert_eq!(
            m["planetore:osm:osmosisreplicationurl"],
            "https://download.geofabrik.de/asia/japan-updates"
        );
        // Nothing added when absent.
        write_pbf(&path, &[node_block(), way_block()]);
        run(&path, dir.path()).unwrap();
        let r =
            planetore_core::pmtiles::PmtilesReader::open(&dir.path().join("out.pmtiles")).unwrap();
        let m = r.metadata().unwrap();
        assert!(
            m.get("planetore:osm:osmosisreplicationtime").is_none(),
            "{m}"
        );
    }

    #[test]
    fn pass_one_reads_only_the_relation_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sorted.osm.pbf");
        write_pbf(&path, &[node_block(), way_block(), relation_block()]);
        let source = OsmPbfSource::new("osm", &path, dir.path());
        let start = source.first_relation_blob().unwrap();
        let walk = source.data_blob_offsets().unwrap();
        assert_eq!(start, Some(walk[2]));
        run(&path, dir.path()).unwrap();

        // Without relations pass 1 reads nothing.
        write_pbf(&path, &[node_block(), way_block()]);
        let source = OsmPbfSource::new("osm", &path, dir.path());
        assert_eq!(source.first_relation_blob().unwrap(), None);
        run(&path, dir.path()).unwrap();
    }

    /// The byte search finds the same blobs as walking the headers, from any position, even with
    /// something like a blob header inside a blob.
    #[test]
    fn blobs_are_found_from_any_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.osm.pbf");
        // A string with what looks like a blob header (its next "blob" does not parse).
        let decoy = {
            let mut st = Vec::new();
            field_bytes(&mut st, 1, b"");
            field_bytes(&mut st, 1, b"\x00\x00\x00\x0b\x0a\x07OSMData\x18\x05");
            let mut b = Vec::new();
            field_bytes(&mut b, 1, &st);
            field_bytes(&mut b, 2, &[]);
            b
        };
        let mut blocks = vec![node_block(), decoy.clone(), node_block()];
        blocks.extend((0..5).map(|_| way_block()));
        blocks.push(decoy);
        blocks.extend((0..4).map(|_| relation_block()));
        write_pbf(&path, &blocks);
        let source = OsmPbfSource::new("osm", &path, dir.path());
        let walk: Vec<u64> = source
            .data_blob_offsets()
            .unwrap()
            .iter()
            .map(|o| o.0)
            .collect();
        let mut file = std::fs::File::open(&path).unwrap();
        let len = file.metadata().unwrap().len();
        for pos in 0..len {
            let want = walk.iter().copied().find(|&o| o >= pos);
            let got = crate::pbf_scan::data_blob_from(&mut file, len, pos, len).unwrap();
            assert_eq!(got, want, "from byte {pos}");
            // Not past `end`.
            let got = crate::pbf_scan::data_blob_from(&mut file, len, pos, pos + 1).unwrap();
            assert_eq!(got, want.filter(|&o| o == pos), "at byte {pos}");
        }
        let start = source.first_relation_blob().unwrap();
        assert_eq!(start.map(|o| o.0), Some(walk[9]));
        run(&path, dir.path()).unwrap();
    }

    /// PBF whose ways carry coordinates (`osmium add-locations-to-ways`): geometry is built without
    /// nodes.
    #[test]
    fn ways_with_their_node_locations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("low.osm.pbf");
        let mut w = Vec::new();
        field_varint(&mut w, 1, 10);
        field_bytes(
            &mut w,
            8,
            &packed(&[zigzag(1), zigzag(1), zigzag(1), zigzag(-2)]),
        );
        // (0,0) -> (0,1000) -> (1000,1000) -> (0,0) (deltas, granularity 100 nanodegrees)
        field_bytes(
            &mut w,
            9,
            &packed(&[zigzag(0), zigzag(0), zigzag(1000), zigzag(-1000)]),
        );
        field_bytes(
            &mut w,
            10,
            &packed(&[zigzag(0), zigzag(1000), zigzag(0), zigzag(-1000)]),
        );
        let mut g = Vec::new();
        field_bytes(&mut g, 3, &w);
        write_pbf_with_header(&path, &[block(&g), relation_block()], |h| {
            field_bytes(h, 5, b"LocationsOnWays");
        });
        let source = OsmPbfSource::new("osm", &path, dir.path());
        assert!(source.header_has_feature("LocationsOnWays").unwrap());
        assert!(!source.header_has_feature("Sort.Type_then_ID").unwrap());

        let mut locations = Vec::new();
        osmpbf::ElementReader::from_path(&path)
            .unwrap()
            .for_each(|e| {
                if let osmpbf::Element::Way(way) = e {
                    way_locations(&way, &mut locations);
                }
            })
            .unwrap();
        let want: Vec<Option<u64>> = [(0, 0), (0, 1000), (1000, 1000), (0, 0)]
            .iter()
            .map(|&(lat, lon)| Some(pack(lat, lon)))
            .collect();
        assert_eq!(locations, want);

        let missing = AtomicU64::new(0);
        let refs = [1, 2, 3, 1];
        let geom = |locations: &[Option<u64>]| {
            let g = WayGeometry {
                refs: &refs,
                store: None,
                locations,
                area_tag: None,
                missing: &missing,
                cache: OnceCell::new(),
            };
            (g.polygon(), g.stored().map(|s| s.coords))
        };
        let (poly, stored) = geom(&locations);
        let Some(Geometry::Polygon(rings)) = poly else {
            panic!("{poly:?}")
        };
        assert_eq!(rings[0][0][2], node_point(1000, 1000));
        assert_eq!(
            stored.unwrap(),
            want.iter().map(|p| p.unwrap()).collect::<Vec<_>>()
        );
        // No area if any node lacks coordinates; on a count mismatch all are treated as missing.
        let mut holes = locations.clone();
        holes[1] = None;
        assert_eq!(geom(&holes), (None, None));
        assert_eq!(geom(&locations[..3]), (None, None));
        assert_eq!(missing.load(Ordering::Relaxed), 1 + 4);
        // Also readable through the pipeline (multipolygon members from way coordinates too).
        run(&path, dir.path()).unwrap();
    }

    /// Errors from the node store writer (dedicated thread) surface as read errors.
    #[test]
    fn node_store_errors_stop_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repeated.osm.pbf");
        // The same node ID appears again in the second block.
        write_pbf(&path, &[node_block(), node_block(), way_block()]);
        let pipeline = Pipeline::new(
            BuildOptions {
                tmp_dir: dir.path().to_path_buf(),
                ..Default::default()
            },
            LayerRegistry::new(),
            Vec::new(),
        );
        let source =
            OsmPbfSource::new("osm", &path, dir.path()).with_node_store(NodeStoreChoice::Sorted);
        let err = pipeline
            .run(&[&source], &dir.path().join("out.pmtiles"))
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("node locations"), "{err}");
        assert!(err.contains("is not sorted"), "{err}");
        // The default (auto) switches to the sparse array and reads fine.
        run(&path, dir.path()).unwrap();
    }

    #[test]
    fn relations_before_ways_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unsorted.osm.pbf");
        write_pbf(
            &path,
            &[
                relation_block(),
                node_block(),
                way_block(),
                relation_block(),
            ],
        );
        let err = run(&path, dir.path()).unwrap_err();
        assert!(format!("{err:#}").contains("not sorted by type"), "{err:#}");
    }
}
