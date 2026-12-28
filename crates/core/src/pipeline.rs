//! The whole pipeline: read and featurize -> external sort -> tile assembly -> PMTiles.
//!
//! - Sources read and featurize in parallel and send records to the sorter thread. The sorter
//!   sorts and writes full chunks on another thread, so reading never stalls.
//! - Tile assembly overlaps reading the next batch of tiles with encoding the current one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::feature::{Feature, LayerData, LayerId, RelationInfo, SourceFeature, Value};
use crate::fill::{FillIter, FillRect};
use crate::geom::{Geometry, lonlat_to_world, world_to_lonlat};
use crate::mask::TileMask;
use crate::mvt;
use crate::plugin::{FinishedFeature, LayerRegistry, Plugin, TilePatch};
use crate::pmtiles::{TileCompression, TileType, WriterOptions, gzip_capped};
use crate::progress::{Progress, Unit, human_bytes};
use crate::record::{SortKey, decode_feature, decode_tagged_feature};
use crate::render::{RenderScratch, Renderer};
use crate::sorter::{RecordBuf, SortedRuns, Sorter, SorterSink};
use crate::stats::peak_rss_bytes;
use crate::tileid::TileCoord;

/// An input source. OSM PBF and external data both enter the pipeline through this.
pub trait Source: Send + Sync {
    fn name(&self) -> &str;
    /// Reads features and passes them to workers created with `ctx.worker()`.
    fn read(&self, ctx: &SourceContext<'_>) -> Result<()>;
    /// The input's extent if it has one (the OSM PBF header bbox), as lon/lat
    /// `[west, south, east, north]`. Used as the default output extent (same as Planetiler).
    fn bounds(&self) -> Result<Option<[f64; 4]>> {
        Ok(None)
    }

    /// Whether to filter features by `--bounds` while reading (external data; filtered to
    /// [`SourceContext::read_bounds_world`]). `false` means no filtering (OSM; the PBF is expected
    /// to be pre-extracted). Either way, features reaching in-range tiles are kept (like
    /// Planetiler, edge tiles include parts outside the bounds).
    fn clip_to_bounds(&self) -> bool {
        true
    }

    /// For [`Self::clip_to_bounds`] sources, whether to read only features touching the bounds'
    /// bbox (same as Planetiler; keeps out-of-range countries and lakes out of low-zoom tiles). If
    /// `false`, reads out to the tiles touching the bounds at the lowest zoom the plugins request.
    fn strict_bounds(&self) -> bool {
        false
    }

    /// Extra output metadata entries (e.g. the OSM PBF replication timestamp); keys are used as is.
    fn metadata(&self) -> Result<Vec<(String, serde_json::Value)>> {
        Ok(Vec::new())
    }
}

/// Buffer (pixels) added to the read extent of external data, so features that reach neighboring
/// tiles through their buffer are read too.
const READ_MARGIN_PX: f64 = 64.0;

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Directory for external sort temp files (local NVMe expected).
    pub tmp_dir: PathBuf,
    /// Size of one external sort chunk (bytes).
    pub sort_chunk_bytes: usize,
    /// Bytes of sorted chunks kept in memory instead of temporary files; `None` to keep each while
    /// the memory has room (see [`crate::sorter::Sorter::new`]).
    pub sort_memory_bytes: Option<u64>,
    /// Record bytes of tile batches read ahead of writing; `None` for 16 MiB per thread (at least
    /// 256 MiB). See [`in_flight_limit`].
    pub encode_memory_bytes: Option<u64>,
    pub name: String,
    pub description: String,
    pub attribution: String,
    /// Output extent as lon/lat `[west, south, east, north]`; `None` covers all features.
    pub bounds: Option<[f64; 4]>,
    /// `(k, n)`: build only part `k` (0-based) of `n` tile partitions, for splitting across
    /// machines. Part files are combined with `pmtiles::merge_files`.
    pub part: Option<(u32, u32)>,
    /// Layers not to output (dropped after featurization and left out of the metadata).
    pub skip_layers: Vec<LayerId>,
    /// Interval for progress logging.
    pub progress_interval: Duration,
    /// Restricts output to tiles touching this polygon (world coordinates; Planetiler's
    /// `--polygon`). The output extent becomes the intersection of `bounds` and the polygon's bbox.
    pub polygon: Option<Geometry>,
    /// Tile compression (MBTiles supports gzip only).
    pub tile_compression: TileCompression,
    /// Tile format (MVT or MLT; MLT is transcoded from the encoded MVT).
    pub tile_type: TileType,
    /// Max tile size (compressed bytes). Larger tiles are rebuilt after thinning features of
    /// `drop_as_needed` layers (max-zoom tiles are not thinned).
    pub max_tile_bytes: u64,
    /// Max features per tile. Exceeding tiles are coalesced and thinned like oversized ones (`None`
    /// disables counting).
    pub max_tile_features: Option<usize>,
    /// Fail if any tile still exceeds a limit after coalescing and thinning (default: write it and
    /// log the count).
    pub fail_on_oversize: bool,
    /// Omit layers with no features from `vector_layers` (same as Planetiler; used by `tile`).
    pub omit_empty_layers: bool,
    /// Build marker stored in the metadata of `part` builds (hash of the schema and options), so
    /// `merge` can detect part files from different builds.
    pub build_id: Option<String>,
    /// Commit that was built (metadata `planetore:githash`, like Planetiler's
    /// `planetiler:githash`).
    pub git_hash: Option<String>,
    /// Log a hint suggesting `--keep-small` when many lines/polygons were dropped as too small
    /// (used by `tile`).
    pub hint_keep_small: bool,
    /// Adds `tilestats` to the metadata (Mapbox tilestats format: per-layer feature count,
    /// geometry, sample attribute values and ranges). Counts features in max-zoom tiles (a feature
    /// spanning tiles counts once per tile).
    pub tilestats: bool,
    /// tilestats limits.
    pub tilestats_limits: TilestatsLimits,
}

/// tilestats limits (defaults match tippecanoe).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TilestatsLimits {
    /// Max attributes listed (tippecanoe's `--tile-stats-attributes-limit`).
    pub attributes: usize,
    /// Max distinct values counted; `count` saturates here (`--tile-stats-sample-values-limit`).
    pub sample_values: usize,
    /// Max sample values listed (`--tile-stats-values-limit`).
    pub values: usize,
}

impl Default for TilestatsLimits {
    fn default() -> Self {
        Self {
            attributes: 1000,
            sample_values: 1000,
            values: 100,
        }
    }
}

impl BuildOptions {
    /// Output extent in world coordinates `[min_x, min_y, max_x, max_y]` (intersection of `bounds`
    /// and the `polygon` bbox).
    pub fn world_bounds(&self) -> Option<[f64; 4]> {
        let rect = self.bounds.map(|[w, s, e, n]| {
            let a = lonlat_to_world(w, n);
            let b = lonlat_to_world(e, s);
            [a[0], a[1], b[0], b[1]]
        });
        let poly = self.polygon.as_ref().and_then(Geometry::bbox);
        match (rect, poly) {
            (Some(a), Some(b)) => Some([
                a[0].max(b[0]),
                a[1].max(b[1]),
                a[2].min(b[2]),
                a[3].min(b[3]),
            ]),
            (a, b) => a.or(b),
        }
    }
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            min_zoom: 0,
            max_zoom: 14,
            tmp_dir: std::env::temp_dir(),
            sort_chunk_bytes: 512 << 20,
            sort_memory_bytes: None,
            encode_memory_bytes: None,
            name: "planetore".into(),
            description: String::new(),
            attribution: String::new(),
            bounds: None,
            part: None,
            skip_layers: Vec::new(),
            progress_interval: Duration::from_secs(10),
            polygon: None,
            tile_compression: TileCompression::Gzip,
            tile_type: TileType::Mvt,
            max_tile_bytes: LARGE_TILE_BYTES,
            max_tile_features: None,
            fail_on_oversize: false,
            omit_empty_layers: false,
            build_id: None,
            git_hash: None,
            hint_keep_small: false,
            tilestats: false,
            tilestats_limits: TilestatsLimits::default(),
        }
    }
}

#[derive(Default)]
struct Counters {
    source_features: AtomicU64,
    features: AtomicU64,
    records: AtomicU64,
}

/// Context passed to sources.
pub struct SourceContext<'a> {
    plugins: &'a [Arc<dyn Plugin>],
    layers: &'a LayerRegistry,
    renderer: Renderer,
    sink: SorterSink,
    counters: &'a Counters,
    bounds: &'a Mutex<[f64; 4]>,
    fills: &'a Mutex<Vec<FillRect>>,
    /// Per layer, true if it is not output.
    skip: &'a [bool],
    progress: &'a Progress,
    /// Read filter extents (source name -> world coordinates; only [`Source::clip_to_bounds`]
    /// sources).
    read_bounds: HashMap<String, [f64; 4]>,
}

impl<'a> SourceContext<'a> {
    /// Progress (sources fill in bytes read and total when known).
    pub fn progress(&self) -> &Progress {
        self.progress
    }

    /// Extent to read for a source (world `[min_x, min_y, max_x, max_y]`), or `None` if unbounded:
    /// the output extent widened to the tiles it touches at the source's lowest zoom
    /// ([`Plugin::source_min_zoom`]). External data ([`Source::clip_to_bounds`] sources) may skip
    /// features whose bbox misses it (they would be dropped before reaching plugins anyway).
    pub fn read_bounds_world(&self, source: &str) -> Option<[f64; 4]> {
        self.read_bounds.get(source).copied()
    }

    /// Lon/lat version of [`Self::read_bounds_world`].
    pub fn read_bounds_lonlat(&self, source: &str) -> Option<[f64; 4]> {
        let b = self.read_bounds_world(source)?;
        let (west, north) = world_to_lonlat([b[0], b[1]]);
        let (east, south) = world_to_lonlat([b[2], b[3]]);
        Some([west, south, east, north])
    }

    /// Whether any plugin needs relation preprocessing.
    pub fn wants_relations(&self) -> bool {
        self.plugins.iter().any(|p| p.wants_relations())
    }

    pub fn preprocess_relation(&self, rel: &RelationInfo<'_>) {
        for p in self.plugins {
            if p.wants_relations() {
                p.preprocess_relation(rel);
            }
        }
    }

    /// Creates a worker; one per thread.
    pub fn worker(&self) -> FeatureWorker<'_> {
        FeatureWorker {
            ctx: self,
            // Small sources (e.g. one OSM block) should not reserve a full flush buffer; it grows
            // on demand and is replaced with a full one after the first flush.
            buf: RecordBuf::with_capacity(64 << 10),
            fills: Vec::new(),
            features: Vec::new(),
            tags: None,
            bounds: EMPTY_BOUNDS,
            source_features: 0,
            out_features: 0,
            records: 0,
            render_scratch: RenderScratch::new(),
        }
    }
}

const EMPTY_BOUNDS: [f64; 4] = [
    f64::INFINITY,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
];
const FLUSH_BYTES: usize = 4 << 20;
/// Initial sender buffer capacity. A flush can overshoot FLUSH_BYTES by the last feature, so
/// reserve a bit more.
const FLUSH_CAPACITY: usize = FLUSH_BYTES + FLUSH_BYTES / 4;

/// Receives input features, featurizes them with plugins, cuts them into tiles and sends them to
/// the sorter.
pub struct FeatureWorker<'a> {
    ctx: &'a SourceContext<'a>,
    buf: RecordBuf,
    /// Fully covered tile ranges (bypass the sort and are merged in during assembly).
    fills: Vec<FillRect>,
    features: Vec<Feature>,
    /// For the source last seen, per layer: patch tags ([`Plugin::patch_targets`]) and the plugins
    /// that check whole features ([`Plugin::patch_checks`]), as bits by plugin index.
    tags: Option<(String, Vec<(u64, u64)>)>,
    bounds: [f64; 4],
    source_features: u64,
    out_features: u64,
    records: u64,
    render_scratch: RenderScratch,
}

impl FeatureWorker<'_> {
    pub fn process(&mut self, sf: &SourceFeature<'_>) {
        self.source_features += 1;
        // Drop external features outside the read extent before they reach plugins.
        if let Some(r) = self.ctx.read_bounds.get(sf.source)
            && let Some(b) = sf.geometry.bbox()
            && (b[2] < r[0] || b[0] > r[2] || b[3] < r[1] || b[1] > r[3])
        {
            return;
        }
        for p in self.ctx.plugins {
            p.process_feature(sf, &mut self.features);
        }
        self.emit(sf.source);
    }

    /// Emits features produced by [`Plugin::finish_source`] (already featurized).
    pub fn process_finished(&mut self, f: FinishedFeature) {
        self.features.push(f.feature);
        self.emit(&f.source);
    }

    /// Patch tags and whole-feature checks of `source`'s features per layer.
    fn tags(&mut self, source: &str) -> &[(u64, u64)] {
        if self.tags.as_ref().is_none_or(|(s, _)| s != source) {
            let bits = |want: &dyn Fn(&dyn Plugin) -> bool| {
                self.ctx
                    .plugins
                    .iter()
                    .take(64)
                    .enumerate()
                    .filter(|(_, p)| want(p.as_ref()))
                    .fold(0u64, |t, (i, _)| t | 1 << i)
            };
            let tags = self
                .ctx
                .layers
                .iter()
                .map(|l| {
                    (
                        bits(&|p| p.patch_targets(source, l)),
                        bits(&|p| p.patch_checks(source, l)),
                    )
                })
                .collect();
            self.tags = Some((source.to_string(), tags));
        }
        &self.tags.as_ref().unwrap().1
    }

    fn emit(&mut self, source: &str) {
        let mut features = std::mem::take(&mut self.features);
        for f in features.drain(..) {
            if (f.layer as usize) >= self.ctx.layers.len()
                || self.ctx.skip.get(f.layer as usize) == Some(&true)
                || f.geometry.is_empty()
            {
                continue;
            }
            let (tag, checks) = self.tags(source)[f.layer as usize];
            if checks != 0
                && !self
                    .ctx
                    .plugins
                    .iter()
                    .take(64)
                    .enumerate()
                    .all(|(i, p)| checks & (1 << i) == 0 || p.patch_keep(&f))
            {
                continue;
            }
            let Some(mut b) = f.geometry.bbox() else {
                continue;
            };
            if let Some(r) = &self.ctx.renderer.bounds {
                // Drop features that reach no in-range tile before slicing; clamp the bbox to the
                // output extent.
                if !self.ctx.renderer.reaches(&f, &b) {
                    continue;
                }
                b = [
                    b[0].max(r[0]),
                    b[1].max(r[1]),
                    b[2].min(r[2]),
                    b[3].min(r[3]),
                ];
            }
            // Features outside the bounds that only reach edge tiles do not widen the output
            // extent.
            if b[0] <= b[2] && b[1] <= b[3] {
                self.bounds[0] = self.bounds[0].min(b[0]);
                self.bounds[1] = self.bounds[1].min(b[1]);
                self.bounds[2] = self.bounds[2].max(b[2]);
                self.bounds[3] = self.bounds[3].max(b[3]);
            }
            self.out_features += 1;
            self.records += self.ctx.renderer.render_tagged_with_bbox_scratch(
                &f,
                &mut self.buf,
                Some(&mut self.fills),
                tag,
                Some(b),
                &mut self.render_scratch,
            ) as u64;
        }
        self.features = features;
        if self.buf.bytes() >= FLUSH_BYTES {
            self.ctx.sink.send(std::mem::replace(
                &mut self.buf,
                RecordBuf::with_capacity(FLUSH_CAPACITY),
            ));
        }
    }
}

impl Drop for FeatureWorker<'_> {
    fn drop(&mut self) {
        self.ctx.sink.send(std::mem::take(&mut self.buf));
        if !self.fills.is_empty() {
            self.ctx.fills.lock().unwrap().append(&mut self.fills);
        }
        let c = self.ctx.counters;
        c.source_features
            .fetch_add(self.source_features, Ordering::Relaxed);
        c.features.fetch_add(self.out_features, Ordering::Relaxed);
        c.records.fetch_add(self.records, Ordering::Relaxed);
        if self.bounds[0] <= self.bounds[2] {
            let mut b = self.ctx.bounds.lock().unwrap();
            b[0] = b[0].min(self.bounds[0]);
            b[1] = b[1].min(self.bounds[1]);
            b[2] = b[2].max(self.bounds[2]);
            b[3] = b[3].max(self.bounds[3]);
        }
    }
}

/// Run statistics (for benchmarks).
#[derive(Debug, Clone, Default)]
pub struct BuildStats {
    pub source_features: u64,
    pub features: u64,
    pub records: u64,
    /// Number of fill ranges and total tiles they cover (not sorted).
    pub fill_rects: u64,
    pub fill_tiles: u64,
    pub sort_bytes: u64,
    pub sort_chunks: usize,
    /// Size of the sort temp files (compressed).
    pub sort_disk_bytes: u64,
    /// Time threads sending records waited for the sorter (all threads together), and the time
    /// the sorter waited for the previous chunk to be stored.
    pub sort_send_wait: Duration,
    pub sort_writer_wait: Duration,
    pub tiles: u64,
    pub tile_entries: u64,
    pub tile_contents: u64,
    pub output_bytes: u64,
    pub read_time: Duration,
    pub sort_time: Duration,
    pub write_time: Duration,
    /// From start to end of [`Pipeline::run`].
    pub total_time: Duration,
    /// Setup before run (loading schema, dictionaries, tables, ...), filled in by the caller. The
    /// displayed total includes it.
    pub setup_time: Duration,
    pub peak_rss_bytes: Option<u64>,
    /// CPU time per tile assembly stage (summed over threads).
    pub assemble: AssembleTimes,
    /// Wall time of the tile encoding loop, by what it was doing.
    pub encode_loop: EncodeLoopTimes,
    /// The batches slowest to encode, slowest first.
    pub slowest_batches: Vec<SlowBatch>,
    /// Largest tile per zoom (compressed bytes), in zoom order.
    pub largest: Vec<(TileCoord, u64)>,
    /// Number of tiles larger than [`LARGE_TILE_BYTES`].
    pub large_tiles: u64,
    /// Number of tiles thinned by `drop_as_needed`.
    pub thinned_tiles: u64,
    /// Number of tiles whose features were merged by `coalesce_as_needed`.
    pub coalesced_tiles: u64,
    /// Tiles still over a limit (size or feature count) after coalescing and thinning, and how many
    /// of them are at max zoom.
    pub over_limit_tiles: u64,
    pub over_limit_at_max_zoom: u64,
}

/// Warn about tiles larger than this (compressed); the MapLibre / Mapbox guideline (500 KB).
pub const LARGE_TILE_BYTES: u64 = 500 * 1024;

/// CPU time per tile assembly stage (summed over threads), to find the hot spots. Measured as each
/// stage's elapsed time per tile, so a stage that runs in parallel within a dense tile also counts
/// the work its thread picks up from other tiles while waiting.
#[derive(Debug, Clone, Default)]
pub struct AssembleTimes {
    pub decode: Duration,
    /// Layer name and layer post-processing time (in registration order).
    pub layers: Vec<(String, Duration)>,
    pub tile: Duration,
    pub mvt: Duration,
    /// MVT to MLT transcoding (with `tile_type: mlt`).
    pub mlt: Duration,
    pub gzip: Duration,
}

/// Wall time of the tile encoding loop. The loop's thread reads small batches of tiles from the
/// sort output and hands each to the thread pool as it goes, while the batches not yet written stay
/// under [`in_flight_limit`]; it writes the encoded batches in order as they are done. Threads never
/// wait for each other: one slow tile holds back only the writing, until the limit is reached.
#[derive(Debug, Clone, Copy, Default)]
pub struct EncodeLoopTimes {
    /// Batches of tiles (units of work).
    pub batches: u64,
    /// Threads encoding tiles.
    pub threads: usize,
    /// The whole loop.
    pub wall: Duration,
    /// CPU time of the process during the loop (zero where unavailable).
    pub cpu: Duration,
    /// Threads reading batches, and the tile ID ranges they read.
    pub readers: usize,
    pub ranges: u64,
    /// Reading batches (all reader threads).
    pub read: Duration,
    /// Writing encoded tiles to the output (the loop's thread).
    pub write: Duration,
    /// The loop's thread waiting for the next batch to be encoded.
    pub waiting_for_encode: Duration,
    /// Readers waiting for room under [`in_flight_limit`] (all readers together; a slow batch
    /// holding back the writing), and how often the bytes or the batch count was the limit.
    pub waiting_for_room: Duration,
    pub full_of_bytes: u64,
    pub full_of_batches: u64,
    /// The limit on batches in flight (record bytes, batches), and on average how much was in
    /// flight and how much of it was encoded and waiting to be written (held back by an earlier
    /// batch).
    pub limit: (usize, u64),
    pub in_flight: InFlight,
    pub done: InFlight,
}

/// Average record bytes and batches (see [`EncodeLoopTimes`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct InFlight {
    pub bytes: f64,
    pub batches: f64,
}

/// A batch slow to encode (see [`BuildStats::slowest_batches`]).
#[derive(Debug, Clone, Copy)]
pub struct SlowBatch {
    /// Its first tile, and its tiles and record bytes.
    pub first: TileCoord,
    pub tiles: usize,
    pub bytes: usize,
    /// When it started, from the start of the encoding loop, and how long it took.
    pub start: Duration,
    pub took: Duration,
}

/// Batches kept in [`BuildStats::slowest_batches`].
const SLOWEST_BATCHES: usize = 10;

/// Collects the slowest batches from the encoding threads.
#[derive(Default)]
struct Slowest {
    /// The fastest kept, once full (a batch at most this fast is not kept, without locking).
    floor_nanos: AtomicU64,
    list: Mutex<Vec<SlowBatch>>,
}

impl Slowest {
    fn note(&self, b: SlowBatch) {
        if b.took.as_nanos() as u64 <= self.floor_nanos.load(Ordering::Relaxed) {
            return;
        }
        let mut list = self.list.lock().unwrap();
        list.push(b);
        list.sort_by_key(|b| std::cmp::Reverse(b.took));
        list.truncate(SLOWEST_BATCHES);
        if list.len() == SLOWEST_BATCHES {
            self.floor_nanos.store(
                list[SLOWEST_BATCHES - 1].took.as_nanos() as u64,
                Ordering::Relaxed,
            );
        }
    }
}

/// Counters accumulating [`AssembleTimes`] (nanoseconds).
struct AssembleCounters {
    decode: AtomicU64,
    layers: Vec<AtomicU64>,
    tile: AtomicU64,
    mvt: AtomicU64,
    mlt: AtomicU64,
    gzip: AtomicU64,
}

impl AssembleCounters {
    fn new(layers: usize) -> Self {
        Self {
            decode: AtomicU64::new(0),
            layers: (0..layers).map(|_| AtomicU64::new(0)).collect(),
            tile: AtomicU64::new(0),
            mvt: AtomicU64::new(0),
            mlt: AtomicU64::new(0),
            gzip: AtomicU64::new(0),
        }
    }

    /// Adds the time since the last lap, corrected by [`credit_stage`] meanwhile, and resets the lap
    /// start to now.
    fn lap(c: &AtomicU64, t: &mut StageClock) {
        let now = Instant::now();
        let credit = STAGE_CREDIT_NANOS.get();
        let own = (now - t.start).as_nanos() as i64 + (credit - t.credit);
        c.fetch_add(own.max(0) as u64, Ordering::Relaxed);
        (t.start, t.credit) = (now, credit);
    }
}

thread_local! {
    /// Running total of [`credit_stage`] on this thread.
    static STAGE_CREDIT_NANOS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Corrects the time of the tile assembly stage running on this thread: a stage that has other
/// threads help (building merging) credits their time and debits the time it waited for them, so
/// that stage times stay thread time.
pub(crate) fn credit_stage(helped: Duration, waited: Duration) {
    let d = helped.as_nanos() as i64 - waited.as_nanos() as i64;
    STAGE_CREDIT_NANOS.set(STAGE_CREDIT_NANOS.get() + d);
}

/// Start of the current assembly stage of a tile on this thread.
struct StageClock {
    start: Instant,
    /// [`STAGE_CREDIT_NANOS`] at `start`.
    credit: i64,
}

impl StageClock {
    fn now() -> Self {
        Self {
            start: Instant::now(),
            credit: STAGE_CREDIT_NANOS.get(),
        }
    }
}

impl AssembleCounters {
    fn times(&self, layers: &LayerRegistry) -> AssembleTimes {
        let d = |c: &AtomicU64| Duration::from_nanos(c.load(Ordering::Relaxed));
        AssembleTimes {
            decode: d(&self.decode),
            layers: layers
                .iter()
                .zip(&self.layers)
                .map(|(l, c)| (l.name.clone(), d(c)))
                .collect(),
            tile: d(&self.tile),
            mvt: d(&self.mvt),
            mlt: d(&self.mlt),
            gzip: d(&self.gzip),
        }
    }
}

impl std::fmt::Display for BuildStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |b: u64| b as f64 / (1 << 20) as f64;
        writeln!(f, "source features : {}", self.source_features)?;
        writeln!(f, "tile features   : {}", self.features)?;
        writeln!(
            f,
            "sort records    : {} ({:.1} MiB, {} chunk files, {:.1} MiB on disk); senders waited {:.1}s for the sorter, which waited {:.1}s for chunks to be stored",
            self.records,
            mb(self.sort_bytes),
            self.sort_chunks,
            mb(self.sort_disk_bytes),
            self.sort_send_wait.as_secs_f64(),
            self.sort_writer_wait.as_secs_f64()
        )?;
        if self.fill_rects > 0 {
            writeln!(
                f,
                "fill tiles      : {} in {} rectangles (not sorted)",
                self.fill_tiles, self.fill_rects
            )?;
        }
        writeln!(
            f,
            "tiles           : {} (entries {}, unique {})",
            self.tiles, self.tile_entries, self.tile_contents
        )?;
        writeln!(f, "output          : {:.1} MiB", mb(self.output_bytes))?;
        write!(f, "time            : ")?;
        if !self.setup_time.is_zero() {
            write!(f, "setup {:.1}s, ", self.setup_time.as_secs_f64())?;
        }
        writeln!(
            f,
            "read+featurize {:.1}s, sort {:.1}s, encode+write {:.1}s, total {:.1}s",
            self.read_time.as_secs_f64(),
            self.sort_time.as_secs_f64(),
            self.write_time.as_secs_f64(),
            (self.setup_time + self.total_time).as_secs_f64()
        )?;
        if let Some((t, bytes)) = self
            .largest
            .iter()
            .max_by_key(|(t, b)| (*b, std::cmp::Reverse(t.z)))
        {
            writeln!(
                f,
                "largest tile    : {:.1} KiB at {}/{}/{} ({} over {} KiB)",
                *bytes as f64 / 1024.0,
                t.z,
                t.x,
                t.y,
                self.large_tiles,
                LARGE_TILE_BYTES / 1024
            )?;
        }
        if self.thinned_tiles > 0 {
            writeln!(
                f,
                "thinned tiles   : {} (drop_as_needed)",
                self.thinned_tiles
            )?;
        }
        if self.coalesced_tiles > 0 {
            writeln!(
                f,
                "coalesced tiles : {} (coalesce_as_needed)",
                self.coalesced_tiles
            )?;
        }
        if self.over_limit_tiles > 0 {
            writeln!(
                f,
                "over the limit  : {} tiles ({} at the max zoom)",
                self.over_limit_tiles, self.over_limit_at_max_zoom
            )?;
        }
        if let Some(rss) = self.peak_rss_bytes {
            writeln!(f, "peak RSS        : {:.1} MiB", mb(rss))?;
        }
        let a = &self.assemble;
        let layers: Duration = a.layers.iter().map(|(_, d)| *d).sum();
        if !layers.is_zero() || !a.mvt.is_zero() {
            writeln!(
                f,
                "encode CPU time : decode {:.1}s, layer postprocess {:.1}s, tile postprocess {:.1}s, mvt {:.1}s, {}gzip {:.1}s",
                a.decode.as_secs_f64(),
                layers.as_secs_f64(),
                a.tile.as_secs_f64(),
                a.mvt.as_secs_f64(),
                if a.mlt.is_zero() {
                    String::new()
                } else {
                    format!("mlt {:.1}s, ", a.mlt.as_secs_f64())
                },
                a.gzip.as_secs_f64()
            )?;
            let mut by_layer: Vec<&(String, Duration)> =
                a.layers.iter().filter(|(_, d)| !d.is_zero()).collect();
            by_layer.sort_by_key(|x| std::cmp::Reverse(x.1));
            let top: Vec<String> = by_layer
                .iter()
                .take(5)
                .map(|(n, d)| format!("{n} {:.1}s", d.as_secs_f64()))
                .collect();
            if !top.is_empty() {
                writeln!(f, "slowest layers  : {}", top.join(", "))?;
            }
            let e = &self.encode_loop;
            if e.batches > 0 {
                let assemble = a.decode + layers + a.tile + a.mvt + a.mlt + a.gzip;
                let cpu = if e.cpu.is_zero() { assemble } else { e.cpu };
                let threads = (e.wall.as_secs_f64() * e.threads as f64).max(1e-9);
                writeln!(
                    f,
                    "encode loop     : {} batches in {:.1}s; {} threads {:.0}% busy, {:.0}% encoding tiles; {} readers over {} ranges reading {:.1}s, waiting for room {:.1}s ({} times for bytes, {} for batches), writing {:.1}s, waiting for tiles {:.1}s",
                    e.batches,
                    e.wall.as_secs_f64(),
                    e.threads,
                    cpu.as_secs_f64() / threads * 100.0,
                    assemble.as_secs_f64() / threads * 100.0,
                    e.readers,
                    e.ranges,
                    e.read.as_secs_f64(),
                    e.waiting_for_room.as_secs_f64(),
                    e.full_of_bytes,
                    e.full_of_batches,
                    e.write.as_secs_f64(),
                    e.waiting_for_encode.as_secs_f64()
                )?;
                let mib = |b: f64| b / (1 << 20) as f64;
                writeln!(
                    f,
                    "encode in flight: on average {:.0} MiB in {:.0} batches (up to {:.0} MiB, {} batches); {:.0} MiB in {:.0} batches of it encoded and waiting to be written",
                    mib(e.in_flight.bytes),
                    e.in_flight.batches,
                    mib(e.limit.0 as f64),
                    e.limit.1,
                    mib(e.done.bytes),
                    e.done.batches
                )?;
            }
            let slow: Vec<String> = self
                .slowest_batches
                .iter()
                .take(5)
                .map(|b| {
                    format!(
                        "{:.1}s from {:.0}s at {}/{}/{} ({} tiles, {:.1} MiB)",
                        b.took.as_secs_f64(),
                        b.start.as_secs_f64(),
                        b.first.z,
                        b.first.x,
                        b.first.y,
                        b.tiles,
                        b.bytes as f64 / (1 << 20) as f64
                    )
                })
                .collect();
            if !slow.is_empty() {
                writeln!(f, "slowest batches : {}", slow.join(", "))?;
            }
        }
        Ok(())
    }
}

pub struct Pipeline {
    pub options: BuildOptions,
    pub layers: Arc<LayerRegistry>,
    pub plugins: Vec<Arc<dyn Plugin>>,
    /// Field name -> type of emitted features for `fields_from_data` layers (by layer index).
    data_fields: Vec<Mutex<BTreeMap<String, &'static str>>>,
    /// Layers that emitted features into some tile (by layer index).
    seen_layers: Vec<AtomicBool>,
    /// Number of thinned tiles.
    thinned: AtomicU64,
    /// Number of tiles whose features were coalesced.
    coalesced: AtomicU64,
    /// Tiles still over a limit, and how many of them are at max zoom.
    over_limit: AtomicU64,
    over_limit_at_max_zoom: AtomicU64,
    /// MLT attributes (layer, name) mixing strings and numbers/booleans within one tile's layer.
    /// MLT has one typed column per attribute, so such a tile stores it as a string column.
    mlt_mixed: Mutex<BTreeSet<(LayerId, String)>>,
    /// Per-layer stats for `tilestats` (by layer index).
    tilestats: Vec<Mutex<LayerStats>>,
    /// Whether [`Self::collect_fields`] is needed (empty-layer metadata or dynamic fields).
    collect_fields: bool,
}

/// tilestats for one layer.
#[derive(Default)]
struct LayerStats {
    count: u64,
    /// Feature counts per geometry type (point, line, polygon).
    geometry: [u64; 3],
    attributes: BTreeMap<String, AttrStats>,
}

#[derive(Default)]
struct AttrStats {
    /// Value kinds seen (bit flags; 1: string, 2: number, 4: boolean).
    kinds: u8,
    /// Distinct values (up to `TilestatsLimits::sample_values`); numbers are stored as text.
    values: BTreeSet<StatValue>,
    min: Option<f64>,
    max: Option<f64>,
}

/// Value for ordering samples: booleans, numbers (numeric order), then strings (lexicographic).
#[derive(Debug, Clone, PartialEq)]
enum StatValue {
    Bool(bool),
    Number(f64),
    String(String),
}

impl Eq for StatValue {}

impl PartialOrd for StatValue {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for StatValue {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use StatValue::*;
        match (self, other) {
            (Bool(a), Bool(b)) => a.cmp(b),
            (Number(a), Number(b)) => a.total_cmp(b),
            (String(a), String(b)) => a.cmp(b),
            (Bool(_), _) | (Number(_), String(_)) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        }
    }
}

impl StatValue {
    fn json(&self) -> serde_json::Value {
        match self {
            StatValue::Bool(b) => (*b).into(),
            StatValue::Number(n) if n.fract() == 0.0 && n.abs() < 9e15 => (*n as i64).into(),
            StatValue::Number(n) => (*n).into(),
            StatValue::String(s) => s.clone().into(),
        }
    }
}

/// An encoded and compressed tile.
enum Encoded {
    /// Compressed bytes (`None` if there are no features).
    Data(Option<Vec<u8>>),
    /// Compression was stopped early; at least this many bytes (more than the cap).
    AtLeast(usize),
}

impl Encoded {
    fn size(&self) -> u64 {
        match self {
            Encoded::Data(d) => d.as_ref().map_or(0, |d| d.len()) as u64,
            Encoded::AtLeast(n) => *n as u64,
        }
    }
}

/// A batch of tiles: records read in sort order, split per tile.
#[derive(Default)]
struct TileBatch {
    /// (tile ID, record range)
    tiles: Vec<(u64, usize, usize)>,
    /// Whether each tile's records all come from fill ranges (parallel to `tiles`).
    fill_only: Vec<bool>,
    keys: Vec<SortKey>,
    spans: Vec<(usize, usize)>,
    data: Vec<u8>,
}

/// Assembly results of fill-only tiles (keyed by [`fill_cache_key`]).
type FillCache = Mutex<HashMap<Vec<u8>, Option<Vec<u8>>>>;
const FILL_CACHE_ENTRIES: usize = 4096;

/// Zoom followed by the records (key without tile ID, and value).
fn fill_cache_key(z: u8, batch: &TileBatch, range: (usize, usize), k: &mut Vec<u8>) {
    k.push(z);
    for i in range.0..range.1 {
        let key = &batch.keys[i];
        let (s, e) = batch.spans[i];
        k.extend_from_slice(&key.order.to_le_bytes());
        k.extend_from_slice(&key.id.to_le_bytes());
        k.extend_from_slice(&((e - s) as u64).to_le_bytes());
        k.extend_from_slice(&batch.data[s..e]);
    }
}

/// Numbers shown on the progress line while the pipeline runs.
#[derive(Default)]
struct Live {
    /// Tiles written.
    tiles: AtomicU64,
    /// Record bytes of the batches in flight while encoding, and of those encoded and waiting to
    /// be written.
    in_flight_bytes: AtomicU64,
    done_bytes: AtomicU64,
}

/// Batches are units of work handed to the thread pool: small, so that work is spread evenly (a
/// dense tile alone exceeds the bytes and makes a batch of its own).
const BATCH_BYTES: usize = 1 << 20;
const BATCH_TILES: usize = 1024;

/// Batches read but not yet written: (record bytes, batches). The bytes bound memory and how far
/// threads run ahead of a slow tile; the count bounds batches of cheap tiles (fill tiles).
/// `bytes` replaces the default bytes (16 MiB per thread), and the count grows with it.
pub(crate) fn in_flight_limit(threads: usize, bytes: Option<u64>) -> (usize, u64) {
    let default = ((threads * 16) << 20).max(256 << 20);
    let batches = (threads as u64 * 64).max(256);
    match bytes {
        None => (default, batches),
        Some(b) => {
            let b = (b as usize).max(BATCH_BYTES);
            let scaled = (batches as u128 * b as u128 / default as u128) as u64;
            (b, scaled.max(1))
        }
    }
}

/// Reader threads for `threads` encoding threads (one reads ~8 threads' worth of tiles).
fn readers(threads: usize) -> usize {
    threads.div_ceil(8).clamp(1, 8)
}

/// Result of encoding a batch: tiles, an error, or the panic.
type BatchResult = std::thread::Result<Result<EncodedBatch>>;

/// A batch's encoded tiles, as runs of consecutive tiles with the same content: an ocean batch is
/// a few runs of one content. The writing thread takes a run at once; one tile at a time, it could
/// not keep up with ocean tiles, and the encoding threads ran out of work.
#[derive(Debug, Default)]
struct EncodedBatch {
    contents: Vec<Vec<u8>>,
    /// (first tile ID, tiles, index in `contents`), in tile ID order. A run stays within a zoom.
    runs: Vec<(u64, u32, u32)>,
}

impl EncodedBatch {
    /// Adds tile `id` (after the tiles added so far) with content `c`, an index in `contents`.
    fn push(&mut self, id: u64, c: u32) {
        match self.runs.last_mut() {
            Some(last)
                if last.2 == c
                    && last.0 + last.1 as u64 == id
                    && !crate::tileid::is_zoom_start(id) =>
            {
                last.1 += 1
            }
            _ => self.runs.push((id, 1, c)),
        }
    }

    /// Adds tile `id` with a content of its own.
    fn push_new(&mut self, id: u64, data: Vec<u8>) {
        self.contents.push(data);
        self.push(id, (self.contents.len() - 1) as u32);
    }
}

/// Messages to the encode loop's writing thread.
enum LoopMsg {
    /// Batch `seq` = (range, index in the range) is encoded; its record bytes and count.
    Encoded {
        seq: (u64, u64),
        result: BatchResult,
        bytes: usize,
        records: u64,
    },
    /// All of a range is read, in this many batches.
    Read {
        range: u64,
        batches: u64,
    },
    Failed(anyhow::Error),
    Panicked(Box<dyn std::any::Any + Send>),
}

/// Bounds the batches read but not yet written ([`in_flight_limit`]) across reader threads. The
/// reader of the range being written never waits, so writing always moves on.
struct ReadFlow {
    state: Mutex<FlowState>,
    room: std::sync::Condvar,
    max_bytes: usize,
    max_batches: u64,
}

#[derive(Default)]
struct FlowState {
    bytes: usize,
    batches: u64,
    /// The range being written.
    head: u64,
    stop: bool,
    /// Time readers waited for room, and how often each limit was the one reached.
    waited: Duration,
    full_of_bytes: u64,
    full_of_batches: u64,
}

impl ReadFlow {
    fn new((max_bytes, max_batches): (usize, u64)) -> Self {
        Self {
            state: Mutex::default(),
            room: std::sync::Condvar::new(),
            max_bytes,
            max_batches,
        }
    }

    /// Waits until a batch of `range` may be read; false once stopped.
    fn wait_for_room(&self, range: u64) -> bool {
        let mut s = self.state.lock().unwrap();
        let full = |s: &FlowState| {
            !s.stop
                && range != s.head
                && (s.bytes >= self.max_bytes || s.batches >= self.max_batches)
        };
        if full(&s) {
            if s.bytes >= self.max_bytes {
                s.full_of_bytes += 1;
            } else {
                s.full_of_batches += 1;
            }
            let t = Instant::now();
            while full(&s) {
                s = self.room.wait(s).unwrap();
            }
            s.waited += t.elapsed();
        }
        !s.stop
    }

    /// Record bytes and batches in flight now.
    fn usage(&self) -> (usize, u64) {
        let s = self.state.lock().unwrap();
        (s.bytes, s.batches)
    }

    /// Time readers waited, and how often for bytes and for batches.
    fn waits(&self) -> (Duration, u64, u64) {
        let s = self.state.lock().unwrap();
        (s.waited, s.full_of_bytes, s.full_of_batches)
    }

    fn add(&self, bytes: usize) {
        let mut s = self.state.lock().unwrap();
        s.bytes += bytes;
        s.batches += 1;
    }

    fn remove(&self, bytes: usize) {
        let mut s = self.state.lock().unwrap();
        s.bytes -= bytes;
        s.batches -= 1;
        self.room.notify_all();
    }

    fn set_head(&self, range: u64) {
        self.state.lock().unwrap().head = range;
        self.room.notify_all();
    }

    /// Stops the readers when dropped.
    fn stopper(&self) -> impl Drop + '_ {
        struct Stop<'a>(&'a ReadFlow);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.state.lock().unwrap().stop = true;
                self.0.room.notify_all();
            }
        }
        Stop(self)
    }
}

/// Receives from `rx`. On a pool thread (a library caller inside the pool), runs pending pool work
/// meanwhile: blocking there could leave no thread to produce what is awaited.
fn recv_helping<T>(rx: &std::sync::mpsc::Receiver<T>) -> T {
    if rayon::current_thread_index().is_none() {
        // The loop holds a sender, so this cannot disconnect.
        return rx.recv().expect("a sender is held");
    }
    loop {
        if let Ok(v) = rx.try_recv() {
            return v;
        }
        if rayon::yield_now() != Some(rayon::Yield::Executed)
            && let Ok(v) = rx.recv_timeout(Duration::from_millis(1))
        {
            return v;
        }
    }
}

/// Whether to end the batch here (called before the next tile's first record).
fn batch_is_full(tiles: usize, bytes: usize) -> bool {
    tiles >= BATCH_TILES || bytes >= BATCH_BYTES
}

/// Reads one range of tiles as batches, merging the sort output with fill records.
struct BatchReader<'a> {
    records: crate::sorter::RangeIter<'a>,
    fills: FillIter,
}

impl BatchReader<'_> {
    /// The next batch (no tiles at the end of the range).
    fn next(&mut self) -> Result<TileBatch> {
        let mut b = TileBatch::default();
        loop {
            // Merge in key order (value bytes break ties).
            let (key, fill) = match (self.records.peek(), self.fills.peek()) {
                (None, None) => break,
                (Some((k, _)), None) => (k, false),
                (None, Some((k, _))) => (k, true),
                (Some((rk, rv)), Some((fk, fv))) => {
                    if (fk, fv) < (rk, rv) {
                        (fk, true)
                    } else {
                        (rk, false)
                    }
                }
            };
            let new_tile = b.tiles.last().is_none_or(|t| t.0 != key.tile);
            if new_tile && batch_is_full(b.tiles.len(), b.data.len()) {
                break;
            }
            if new_tile {
                let i = b.keys.len();
                b.tiles.push((key.tile, i, i));
                b.fill_only.push(true);
            }
            let start = b.data.len();
            if fill {
                b.data.extend_from_slice(self.fills.peek().unwrap().1);
                self.fills.advance();
            } else {
                *b.fill_only.last_mut().unwrap() = false;
                b.data.extend_from_slice(self.records.peek().unwrap().1);
                self.records.advance()?;
            }
            b.spans.push((start, b.data.len()));
            b.keys.push(key);
            b.tiles.last_mut().unwrap().2 = b.keys.len();
        }
        Ok(b)
    }
}

/// Tile ID ranges of similar work for [`BatchReader`]s, from the sort's block index and the fill
/// blocks: `(lo, hi)`, covering all tile IDs in order.
fn read_ranges(runs: &SortedRuns, fills: &FillIter, target: u64) -> Vec<(u64, u64)> {
    /// Work of a fill tile relative to record bytes (reading and batching; its assembly is
    /// mostly cached).
    const FILL_TILE_BYTES: u64 = 64;
    let mut sizes = runs.block_sizes();
    sizes.extend(
        fills
            .block_sizes()
            .into_iter()
            .map(|(t, n)| (t, n * FILL_TILE_BYTES)),
    );
    sizes.sort_unstable();
    let mut cuts = vec![0u64];
    let mut size = 0u64;
    for (t, n) in sizes {
        if size >= target && t > *cuts.last().unwrap() {
            cuts.push(t);
            size = 0;
        }
        size += n;
    }
    cuts.push(u64::MAX);
    cuts.windows(2).map(|w| (w[0], w[1])).collect()
}

/// What reader threads share (see [`Pipeline::read_ranges`]).
struct Readers<'a> {
    runs: &'a SortedRuns,
    fills: &'a FillIter,
    ranges: &'a [(u64, u64)],
    flow: &'a ReadFlow,
    /// The next range to read.
    next_range: &'a std::sync::atomic::AtomicUsize,
    read_nanos: &'a AtomicU64,
    fill_cache: Option<&'a FillCache>,
    times: &'a AssembleCounters,
    slowest: &'a Slowest,
    loop_start: Instant,
}

impl Pipeline {
    /// A reader thread: reads ranges in turn into batches, hands them to the pool to encode, and
    /// tells the loop how many batches each range had.
    fn read_ranges<'s>(
        &'s self,
        r: &Readers<'s>,
        scope: &rayon::ScopeFifo<'s>,
        tx: &std::sync::mpsc::Sender<LoopMsg>,
    ) -> Result<()> {
        loop {
            let k = r.next_range.fetch_add(1, Ordering::Relaxed);
            let Some(&(lo, hi)) = r.ranges.get(k) else {
                return Ok(());
            };
            let range = k as u64;
            let t = Instant::now();
            let mut reader = BatchReader {
                records: r.runs.range(lo, hi)?,
                fills: r.fills.range(lo, hi),
            };
            let mut n = 0u64;
            loop {
                if !r.flow.wait_for_room(range) {
                    return Ok(());
                }
                let t2 = Instant::now();
                let batch = reader.next()?;
                r.read_nanos
                    .fetch_add(t2.elapsed().as_nanos() as u64, Ordering::Relaxed);
                if batch.tiles.is_empty() {
                    break;
                }
                let (bytes, records) = (batch.data.len(), batch.keys.len() as u64);
                r.flow.add(bytes);
                let (tx, seq) = (tx.clone(), (range, n));
                let (fill_cache, times) = (r.fill_cache, r.times);
                let (slowest, loop_start) = (r.slowest, r.loop_start);
                scope.spawn_fifo(move |_| {
                    let start = Instant::now();
                    // Always send, so that the loop never waits for a batch that panicked.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.encode_batch(&batch, fill_cache, times)
                    }));
                    slowest.note(SlowBatch {
                        first: TileCoord::from_tile_id(batch.tiles[0].0),
                        tiles: batch.tiles.len(),
                        bytes,
                        start: start.duration_since(loop_start),
                        took: start.elapsed(),
                    });
                    let _ = tx.send(LoopMsg::Encoded {
                        seq,
                        result,
                        bytes,
                        records,
                    });
                });
                n += 1;
            }
            log::trace!(
                "range {k} ({lo}..{hi}): {n} batches in {:.2}s",
                t.elapsed().as_secs_f64()
            );
            let _ = tx.send(LoopMsg::Read { range, batches: n });
        }
    }
}

impl Pipeline {
    pub fn new(
        options: BuildOptions,
        layers: LayerRegistry,
        plugins: Vec<Arc<dyn Plugin>>,
    ) -> Self {
        let data_fields = (0..layers.len()).map(|_| Mutex::default()).collect();
        let seen_layers = (0..layers.len()).map(|_| AtomicBool::new(false)).collect();
        let tilestats = (0..layers.len()).map(|_| Mutex::default()).collect();
        let collect_fields = options.omit_empty_layers || layers.iter().any(|l| l.fields_from_data);
        Self {
            options,
            layers: Arc::new(layers),
            plugins,
            data_fields,
            seen_layers,
            thinned: AtomicU64::new(0),
            coalesced: AtomicU64::new(0),
            over_limit: AtomicU64::new(0),
            over_limit_at_max_zoom: AtomicU64::new(0),
            mlt_mixed: Mutex::default(),
            tilestats,
            collect_fields,
        }
    }

    /// Assembles one tile: decode -> layer post-process -> tile post-process -> MVT ->
    /// gzip.
    fn assemble_tile(
        &self,
        tile: TileCoord,
        batch: &TileBatch,
        range: (usize, usize),
        times: &AssembleCounters,
    ) -> Result<Option<Vec<u8>>> {
        let mut t = StageClock::now();
        let mut layers: Vec<LayerData> = Vec::new();
        let patches = self.patches(tile);
        for i in range.0..range.1 {
            let key = &batch.keys[i];
            let (s, e) = batch.spans[i];
            let value = &batch.data[s..e];
            let decoded = if patches.is_empty() {
                decode_feature(key, value).map(Some)
            } else {
                decode_tagged_feature(key, value).map(|(mut f, tag)| {
                    let keep = tag == 0
                        || patches
                            .iter()
                            .all(|(bit, p)| tag & bit == 0 || p.apply(&mut f));
                    keep.then_some(f)
                })
            };
            let Some(f) = decoded.with_context(|| format!("decode record in tile {tile}"))? else {
                continue;
            };
            let layer = key.layer();
            match layers.last_mut() {
                Some(l) if l.layer == layer => l.features.push(f),
                _ => layers.push(LayerData {
                    layer,
                    features: vec![f],
                }),
            }
        }
        AssembleCounters::lap(&times.decode, &mut t);
        for l in layers.iter_mut() {
            let info = self.layers.get(l.layer);
            for p in &self.plugins {
                p.postprocess_layer(tile, info, &mut l.features);
            }
            if let Some(c) = times.layers.get(l.layer as usize) {
                AssembleCounters::lap(c, &mut t);
            }
        }
        for p in &self.plugins {
            p.postprocess_tile(tile, &mut layers);
        }
        AssembleCounters::lap(&times.tile, &mut t);
        layers.sort_by_key(|l| l.layer);
        // Over a limit: coalesce coalescible layers, thin droppable ones, and rebuild.
        let droppable = |l: &LayerData| self.layers.get(l.layer).drop_as_needed;
        let coalescible = |l: &LayerData| self.layers.get(l.layer).coalesce_as_needed;
        let info = |l: &LayerData| self.layers.get(l.layer);
        let may_thin = tile.z < self.options.max_zoom
            && layers
                .iter()
                .any(|l| droppable(l) || info(l).coalesce_strategy.is_some());
        let may_coalesce = layers.iter().any(coalescible);
        // While thinning, stop compressing once the output exceeds 9x the limit: beyond that the
        // keep ratio hits its 0.1 floor anyway, so dense low-zoom tiles never fully compress
        // discarded output.
        let max = self.options.max_tile_bytes;
        let max_features = self.options.max_tile_features.unwrap_or(usize::MAX);
        let count = |layers: &[LayerData]| layers.iter().map(|l| l.features.len()).sum::<usize>();
        let over = |data: &Encoded, layers: &[LayerData]| {
            data.size() > max || count(layers) > max_features
        };
        let cap = may_thin.then(|| usize::try_from(max.saturating_mul(9)).unwrap_or(usize::MAX));
        let mut data = self.encode_layers(&layers, times, &mut t, cap)?;
        if may_coalesce && over(&data, &layers) {
            for l in layers.iter_mut().filter(|l| coalescible(l)) {
                for ty in [
                    crate::GeometryType::Point,
                    crate::GeometryType::Line,
                    crate::GeometryType::Polygon,
                ] {
                    crate::merge::merge_multi(&mut l.features, ty);
                }
            }
            self.coalesced.fetch_add(1, Ordering::Relaxed);
            data = self.encode_layers(&layers, times, &mut t, cap)?;
        }
        if may_thin && over(&data, &layers) {
            let before = count(&layers);
            let (mut coalesced_now, mut dropped_now) = (false, false);
            for _ in 0..12 {
                if !over(&data, &layers) {
                    break;
                }
                let by_size = max as f64 / data.size() as f64;
                let by_count = max_features as f64 / count(&layers) as f64;
                let keep = (by_size.min(by_count) * 0.9).clamp(0.1, 0.9);
                // Layers with a coalesce strategy are merged; other droppable layers are thinned.
                let merged = crate::thin::coalesce_features(
                    &mut layers,
                    |l| info(l).coalesce_strategy,
                    keep,
                );
                if merged > 0 {
                    coalesced_now = true;
                }
                let dropped = crate::thin::drop_features(
                    &mut layers,
                    |l| {
                        let i = info(l);
                        (i.drop_as_needed && i.coalesce_strategy.is_none())
                            .then_some(i.drop_strategy)
                    },
                    keep,
                );
                dropped_now |= dropped > 0;
                if merged + dropped == 0 {
                    break;
                }
                data = self.encode_layers(&layers, times, &mut t, cap)?;
            }
            let after = count(&layers);
            if coalesced_now {
                self.coalesced.fetch_add(1, Ordering::Relaxed);
            }
            if dropped_now || !coalesced_now {
                self.thinned.fetch_add(1, Ordering::Relaxed);
            }
            log::debug!(
                "tile {tile}: dropped {} of {before} features to fit {} KiB",
                before - after,
                self.options.max_tile_bytes / 1024
            );
        }
        // If compression was stopped early (thinning could not get under the limit), compress
        // fully.
        let data = match data {
            Encoded::Data(d) => d,
            Encoded::AtLeast(_) => match self.encode_layers(&layers, times, &mut t, None)? {
                Encoded::Data(d) => d,
                Encoded::AtLeast(_) => unreachable!("encoded without a cap"),
            },
        };
        let (bytes, n) = (data.as_ref().map_or(0, |d| d.len()) as u64, count(&layers));
        if bytes > max || n > max_features {
            self.over_limit.fetch_add(1, Ordering::Relaxed);
            if tile.z >= self.options.max_zoom {
                self.over_limit_at_max_zoom.fetch_add(1, Ordering::Relaxed);
            }
            if self.options.fail_on_oversize {
                bail!(
                    "tile {tile} is over the limit after thinning ({:.1} KiB, {n} features; the limit is {} KiB{}); \
                     mark more layers with drop_as_needed or coalesce_as_needed, raise the limit, or build to a higher max zoom",
                    bytes as f64 / 1024.0,
                    max / 1024,
                    self.options
                        .max_tile_features
                        .map_or(String::new(), |m| format!(" and {m} features"))
                );
            }
        }
        if self.collect_fields {
            self.collect_fields(&layers);
        }
        if self.options.tilestats && tile.z >= self.options.max_zoom {
            self.collect_tilestats(&layers);
        }
        Ok(data)
    }

    /// Patches of the plugins that change `tile`, with the tag bit of each plugin.
    fn patches(&self, tile: TileCoord) -> Vec<(u64, Box<dyn TilePatch + '_>)> {
        self.plugins
            .iter()
            .take(64)
            .enumerate()
            .filter(|(_, p)| p.patch_touches(tile))
            .filter_map(|(i, p)| p.patch_tile(tile).map(|t| (1u64 << i, t)))
            .collect()
    }

    /// Encodes to MVT (then MLT if configured) and compresses (`Data(None)` without features).
    /// With `cap`, stops once the compressed output exceeds it and returns `AtLeast`.
    fn encode_layers(
        &self,
        layers: &[LayerData],
        times: &AssembleCounters,
        t: &mut StageClock,
        cap: Option<usize>,
    ) -> Result<Encoded> {
        let mvt = mvt::encode_tile_with_extent(layers.iter().map(|l| {
            let info = self.layers.get(l.layer);
            (info.name.as_str(), l.features.as_slice(), info.extent)
        }));
        AssembleCounters::lap(&times.mvt, t);
        if mvt.is_empty() {
            return Ok(Encoded::Data(None));
        }
        let data = match self.options.tile_type {
            TileType::Mvt => mvt,
            TileType::Mlt => {
                self.note_mixed_types(layers);
                let mlt = crate::mlt::from_mvt(&mvt)?;
                AssembleCounters::lap(&times.mlt, t);
                mlt
            }
        };
        if self.options.tile_compression == TileCompression::None {
            return Ok(Encoded::Data(Some(data)));
        }
        let cap = cap.unwrap_or(usize::MAX);
        let gz = gzip_capped(&data, cap);
        AssembleCounters::lap(&times.gzip, t);
        Ok(match gz {
            Ok(gz) => Encoded::Data(Some(gz)),
            Err(n) => Encoded::AtLeast(n),
        })
    }

    fn encode_batch(
        &self,
        batch: &TileBatch,
        fill_cache: Option<&FillCache>,
        times: &AssembleCounters,
    ) -> Result<EncodedBatch> {
        let n = batch.tiles.len();
        // Fill-only tiles with the same zoom and records assemble identically. Deduplicate within
        // the batch (ocean batches are nearly all identical) and hit the cache once per batch.
        let mut key_buf = Vec::new();
        let mut key_ranges: Vec<Option<(usize, usize)>> = vec![None; n];
        if fill_cache.is_some() {
            for (i, (&(id, s, e), &fill_only)) in
                batch.tiles.iter().zip(&batch.fill_only).enumerate()
            {
                let tile = TileCoord::from_tile_id(id);
                // Patched tiles depend on their position.
                if fill_only && !self.plugins.iter().any(|p| p.patch_touches(tile)) {
                    let start = key_buf.len();
                    fill_cache_key(tile.z, batch, (s, e), &mut key_buf);
                    key_ranges[i] = Some((start, key_buf.len()));
                }
            }
        }
        let key = |i: usize| key_ranges[i].map(|(s, e)| &key_buf[s..e]);
        // Tile -> group of identical content; and the first tile of each group.
        let mut group: Vec<Option<usize>> = vec![None; n];
        let mut first: Vec<usize> = Vec::new();
        let mut index: crate::fasthash::HashMap<&[u8], usize> = Default::default();
        for (i, (range, slot)) in key_ranges.iter().zip(group.iter_mut()).enumerate() {
            if let Some((s, e)) = *range {
                let g = *index.entry(&key_buf[s..e]).or_insert_with(|| {
                    first.push(i);
                    first.len() - 1
                });
                *slot = Some(g);
            }
        }
        let mut done: Vec<Option<Option<Vec<u8>>>> = match fill_cache {
            Some(cache) if !first.is_empty() => {
                let c = cache.lock().unwrap();
                first
                    .iter()
                    .map(|&i| c.get(key(i).unwrap()).cloned())
                    .collect()
            }
            _ => vec![None; first.len()],
        };
        // Assemble non-fill tiles and the first tile of each uncached group.
        let todo: Vec<usize> = (0..n)
            .filter(|&i| match group[i] {
                None => true,
                Some(g) => first[g] == i && done[g].is_none(),
            })
            .collect();
        // One thread per batch: batches are small, and a dense tile is a batch of its own. Waiting
        // for parallel parts would have this thread run other batches meanwhile, holding up the
        // batch that writing waits for (see `map_helped` in merge.rs).
        let built: Result<Vec<Option<Vec<u8>>>> = todo
            .iter()
            .map(|&i| {
                let (id, s, e) = batch.tiles[i];
                self.assemble_tile(TileCoord::from_tile_id(id), batch, (s, e), times)
            })
            .collect();
        let mut data: Vec<Option<Vec<u8>>> = vec![None; n];
        let mut new_entries = Vec::new();
        for (&i, d) in todo.iter().zip(built?) {
            match group[i] {
                Some(g) => {
                    new_entries.push((key(i).unwrap().to_vec(), d.clone()));
                    done[g] = Some(d);
                }
                None => data[i] = d,
            }
        }
        if let Some(cache) = fill_cache
            && !new_entries.is_empty()
        {
            let mut c = cache.lock().unwrap();
            for (k, d) in new_entries {
                if c.len() >= FILL_CACHE_ENTRIES {
                    c.clear();
                }
                c.insert(k, d);
            }
        }
        let mut out = EncodedBatch::default();
        // The content of each group once it has a tile (a group's tiles share it).
        let mut contents: Vec<Option<u32>> = vec![None; first.len()];
        for (i, d) in data.into_iter().enumerate() {
            let id = batch.tiles[i].0;
            match group[i] {
                Some(g) => {
                    let c = match contents[g] {
                        Some(c) => c,
                        // Taken once: later tiles of the group find its index.
                        None => match done[g].take().flatten() {
                            Some(d) => {
                                out.contents.push(d);
                                let c = (out.contents.len() - 1) as u32;
                                contents[g] = Some(c);
                                c
                            }
                            None => continue,
                        },
                    };
                    out.push(id, c);
                }
                None => {
                    if let Some(d) = d {
                        out.push_new(id, d);
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn run(&self, sources: &[&dyn Source], output: &Path) -> Result<BuildStats> {
        // Check before reading: writing happens only after reading, hours later for planet.
        crate::output::check_replaceable(output)?;
        let progress = Progress::new();
        let counters = Counters::default();
        let live = Live::default();
        let extra = || {
            let mut s = String::new();
            let tiles = live.tiles.load(Ordering::Relaxed);
            if tiles > 0 {
                s += &format!(" | tiles {tiles}");
                let in_flight = live.in_flight_bytes.load(Ordering::Relaxed);
                if in_flight > 0 {
                    s += &format!(
                        ", in flight {} ({} encoded)",
                        human_bytes(in_flight as f64),
                        human_bytes(live.done_bytes.load(Ordering::Relaxed) as f64)
                    );
                }
            } else {
                s += &format!(
                    " | features {}, records {}",
                    counters.features.load(Ordering::Relaxed),
                    counters.records.load(Ordering::Relaxed)
                );
            }
            if let Some(rss) = crate::stats::current_rss_bytes() {
                s += &format!(", RSS {}", human_bytes(rss as f64));
            }
            s
        };
        progress.report_while(self.options.progress_interval, extra, || {
            self.run_with(sources, output, &progress, &counters, &live)
        })
    }

    fn run_with(
        &self,
        sources: &[&dyn Source],
        output: &Path,
        progress: &Progress,
        counters: &Counters,
        live: &Live,
    ) -> Result<BuildStats> {
        let t0 = Instant::now();
        let o = &self.options;
        let sorter = match o.sort_memory_bytes {
            Some(keep) => Sorter::with_memory(&o.tmp_dir, o.sort_chunk_bytes, keep)?,
            None => Sorter::new(&o.tmp_dir, o.sort_chunk_bytes)?,
        };
        // Report an unwritable output before spending time on reading and sorting.
        crate::output::compression_for(output, Some(o.tile_compression), o.tile_compression)?;
        let mut writer = crate::output::create(output, o.tile_type)?;
        let bounds = Mutex::new(EMPTY_BOUNDS);
        let fills = Mutex::new(Vec::new());
        let skip = self.skipped();
        let small_dropped = o
            .hint_keep_small
            .then(|| Arc::new(std::sync::atomic::AtomicU64::new(0)));
        let mask = o.polygon.as_ref().map(|p| {
            let m = TileMask::new(p, o.max_zoom);
            log::info!(
                "polygon covers {} tiles at z{}",
                m.count(o.max_zoom),
                o.max_zoom
            );
            Arc::new(m)
        });
        {
            let mut ctx = SourceContext {
                plugins: &self.plugins,
                layers: &self.layers,
                renderer: Renderer {
                    min_zoom: o.min_zoom,
                    max_zoom: o.max_zoom,
                    bounds: o.world_bounds(),
                    part: o.part,
                    mask: mask.clone(),
                    small_dropped: small_dropped.clone(),
                },
                sink: sorter.sink(),
                counters,
                bounds: &bounds,
                fills: &fills,
                skip: &skip,
                progress,
                read_bounds: HashMap::default(),
            };
            // Read extent for external data: widened to the tiles touching the bounds at the lowest
            // zoom the plugins request; just the bounds' bbox if no plugin emits features from the
            // source.
            if let Some(r) = ctx.renderer.bounds {
                for s in sources.iter().filter(|s| s.clip_to_bounds()) {
                    if s.strict_bounds() {
                        ctx.read_bounds.insert(s.name().to_string(), r);
                        continue;
                    }
                    let z = self
                        .plugins
                        .iter()
                        .filter_map(|p| p.source_min_zoom(s.name()))
                        .min()
                        .map(|z| z.max(o.min_zoom));
                    let b = z
                        .and_then(|z| ctx.renderer.reach(z, READ_MARGIN_PX))
                        .unwrap_or(r);
                    ctx.read_bounds.insert(s.name().to_string(), b);
                }
            }
            for s in sources {
                let ts = Instant::now();
                log::info!("reading source '{}'", s.name());
                progress.start(format!("reading '{}'", s.name()), 0, Unit::Count);
                s.read(&ctx)
                    .with_context(|| format!("read source '{}'", s.name()))?;
                // Marks where plugins' work after reading starts, which can take a while.
                log::info!("source '{}': finishing plugins", s.name());
                let tf = Instant::now();
                let mut finished = Vec::new();
                for p in &self.plugins {
                    p.finish_source(s.name(), &mut finished);
                }
                if !finished.is_empty() {
                    log::info!(
                        "source '{}': {} features from plugins after reading ({:.1}s)",
                        s.name(),
                        finished.len(),
                        tf.elapsed().as_secs_f64()
                    );
                    finished
                        .into_par_iter()
                        .for_each_init(|| ctx.worker(), |w, f| w.process_finished(f));
                }
                log::info!(
                    "source '{}' done in {:.1}s",
                    s.name(),
                    ts.elapsed().as_secs_f64()
                );
            }
            log::info!("finishing plugins after reading all sources");
            let tf = Instant::now();
            let mut finished = Vec::new();
            for p in &self.plugins {
                p.finish_all(&mut finished);
            }
            if !finished.is_empty() {
                log::info!(
                    "{} features from plugins after reading all sources ({:.1}s)",
                    finished.len(),
                    tf.elapsed().as_secs_f64()
                );
                finished
                    .into_par_iter()
                    .for_each_init(|| ctx.worker(), |w, f| w.process_finished(f));
            }
        }
        let read_time = t0.elapsed();
        log::info!(
            "featurized {} source features into {} features / {} records",
            counters.source_features.load(Ordering::Relaxed),
            counters.features.load(Ordering::Relaxed),
            counters.records.load(Ordering::Relaxed)
        );

        let t1 = Instant::now();
        progress.start("sort", 0, Unit::Count);
        let runs = sorter.finish()?;
        let runs_records = runs.records;
        let (sort_bytes, sort_chunks, sort_disk_bytes) =
            (runs.bytes, runs.chunk_count(), runs.disk_bytes);
        let (sort_send_wait, sort_writer_wait) = (runs.send_wait, runs.writer_wait);
        let sort_time = t1.elapsed();
        log::info!(
            "sorted {} records ({:.1} MiB, {} chunks in memory ({:.1} MiB), {} chunk files, {:.1} MiB on disk) in {:.1}s",
            runs.records,
            sort_bytes as f64 / (1 << 20) as f64,
            runs.memory_chunks,
            runs.memory_bytes as f64 / (1 << 20) as f64,
            sort_chunks,
            sort_disk_bytes as f64 / (1 << 20) as f64,
            sort_time.as_secs_f64()
        );

        let t2 = Instant::now();
        let fills = FillIter::new(fills.into_inner().unwrap(), o.part).with_mask(mask);
        let (fill_rects, fill_tiles) = fills.counts();
        if fill_rects > 0 {
            log::info!("{fill_tiles} fill tiles in {fill_rects} rectangles (not sorted)");
        }
        let fill_cache: Option<FillCache> = (!self.plugins.is_empty()
            && self.plugins.iter().all(|p| p.fill_tiles_ignore_position()))
        .then(Default::default);
        let times = AssembleCounters::new(self.layers.len());
        progress.start("encode", runs_records + fill_tiles, Unit::Count);
        // Largest tile per zoom: (tile ID, bytes).
        let mut largest: Vec<Option<(u64, u64)>> = Vec::new();
        let mut large_tiles = 0u64;
        let threads = rayon::current_num_threads();
        let ranges = read_ranges(&runs, &fills, runs.range_bytes());
        let mut encode_loop = EncodeLoopTimes {
            threads,
            readers: readers(threads).min(ranges.len()),
            ranges: ranges.len() as u64,
            ..Default::default()
        };
        let loop_start = Instant::now();
        let cpu_start = crate::stats::process_cpu_time();
        let read_nanos = AtomicU64::new(0);
        let slowest = Slowest::default();
        let limit = in_flight_limit(threads, o.encode_memory_bytes);
        encode_loop.limit = limit;
        let flow = ReadFlow::new(limit);
        let next_range = std::sync::atomic::AtomicUsize::new(0);
        let (tx, rx) = std::sync::mpsc::channel::<LoopMsg>();
        let readers = Readers {
            runs: &runs,
            fills: &fills,
            ranges: &ranges,
            flow: &flow,
            next_range: &next_range,
            read_nanos: &read_nanos,
            fill_cache: fill_cache.as_ref(),
            times: &times,
            slowest: &slowest,
            loop_start,
        };
        rayon::in_place_scope_fifo(|scope| {
            std::thread::scope(|threads_scope| -> Result<()> {
                // Ends the readers however this returns.
                let _stop = flow.stopper();
                for i in 0..encode_loop.readers {
                    let (tx, readers) = (tx.clone(), &readers);
                    std::thread::Builder::new()
                        .name(format!("read-{i}"))
                        .spawn_scoped(threads_scope, move || {
                            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                self.read_ranges(readers, scope, &tx)
                            }));
                            match r {
                                Ok(Ok(())) => {}
                                Ok(Err(e)) => drop(tx.send(LoopMsg::Failed(e))),
                                Err(panic) => drop(tx.send(LoopMsg::Panicked(panic))),
                            }
                        })?;
                }
                // Write the batches in order: range by range, batch by batch.
                let mut finished: BTreeMap<(u64, u64), (BatchResult, usize, u64)> = BTreeMap::new();
                let mut range_batches: std::collections::HashMap<u64, u64> = Default::default();
                let (mut range, mut index) = (0u64, 0u64);
                // What is in flight over time: all of it, and the encoded batches waiting for an
                // earlier one to be written.
                let mut occupancy = crate::stats::Occupancy::<4>::new();
                let (mut done_bytes, mut done_batches) = (0usize, 0usize);
                while range < ranges.len() as u64 {
                    let (bytes, batches) = flow.usage();
                    occupancy.set([bytes, batches as usize, done_bytes, done_batches]);
                    live.in_flight_bytes.store(bytes as u64, Ordering::Relaxed);
                    live.done_bytes.store(done_bytes as u64, Ordering::Relaxed);
                    if let Some((encoded, bytes, records)) = finished.remove(&(range, index)) {
                        (done_bytes, done_batches) = (done_bytes - bytes, done_batches - 1);
                        index += 1;
                        encode_loop.batches += 1;
                        let encoded = match encoded {
                            Ok(r) => r?,
                            Err(panic) => std::panic::resume_unwind(panic),
                        };
                        let t = Instant::now();
                        for &(first, run, c) in &encoded.runs {
                            let data = &encoded.contents[c as usize];
                            let bytes = data.len() as u64;
                            let z = crate::tileid::zoom_of(first) as usize;
                            if largest.len() <= z {
                                largest.resize(z + 1, None);
                            }
                            if largest[z].is_none_or(|(_, b)| bytes > b) {
                                largest[z] = Some((first, bytes));
                            }
                            if bytes > LARGE_TILE_BYTES {
                                large_tiles += run as u64;
                                let tile = TileCoord::from_tile_id(first);
                                log::debug!(
                                    "tile {}/{}/{} is {:.1} KiB",
                                    tile.z,
                                    tile.x,
                                    tile.y,
                                    bytes as f64 / 1024.0
                                );
                            }
                            writer.add_run(first, run, data)?;
                        }
                        drop(encoded);
                        encode_loop.write += t.elapsed();
                        flow.remove(bytes);
                        progress.add(records);
                        live.tiles.store(writer.tile_count(), Ordering::Relaxed);
                        continue;
                    }
                    if range_batches.get(&range) == Some(&index) {
                        (range, index) = (range + 1, 0);
                        flow.set_head(range);
                        continue;
                    }
                    let t = Instant::now();
                    let msg = recv_helping(&rx);
                    encode_loop.waiting_for_encode += t.elapsed();
                    match msg {
                        LoopMsg::Encoded {
                            seq,
                            result,
                            bytes,
                            records,
                        } => {
                            (done_bytes, done_batches) = (done_bytes + bytes, done_batches + 1);
                            finished.insert(seq, (result, bytes, records));
                        }
                        LoopMsg::Read { range, batches } => {
                            range_batches.insert(range, batches);
                        }
                        LoopMsg::Failed(e) => return Err(e),
                        LoopMsg::Panicked(panic) => std::panic::resume_unwind(panic),
                    }
                }
                occupancy.set([0; 4]);
                let [bytes, batches, done_bytes, done_batches] = occupancy.averages();
                encode_loop.in_flight = InFlight { bytes, batches };
                encode_loop.done = InFlight {
                    bytes: done_bytes,
                    batches: done_batches,
                };
                live.in_flight_bytes.store(0, Ordering::Relaxed);
                Ok(())
            })
        })?;
        encode_loop.read = Duration::from_nanos(read_nanos.load(Ordering::Relaxed));
        (
            encode_loop.waiting_for_room,
            encode_loop.full_of_bytes,
            encode_loop.full_of_batches,
        ) = flow.waits();
        let slowest_batches = slowest.list.into_inner().unwrap();
        encode_loop.wall = loop_start.elapsed();
        if let (Some(a), Some(b)) = (cpu_start, crate::stats::process_cpu_time()) {
            encode_loop.cpu = b.saturating_sub(a);
        }
        let tiles = writer.tile_count();

        let b = *bounds.lock().unwrap();
        let (bounds_ll, center) = if b[0] <= b[2] {
            let (min_lon, max_lat) = world_to_lonlat([b[0], b[1]]);
            let (max_lon, min_lat) = world_to_lonlat([b[2], b[3]]);
            let (clon, clat) = world_to_lonlat([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0]);
            let size = (b[2] - b[0]).max(b[3] - b[1]).max(1e-9);
            let z = (1.0 / size)
                .log2()
                .floor()
                .clamp(o.min_zoom as f64, o.max_zoom as f64) as u8;
            ([min_lon, min_lat, max_lon, max_lat], (clon, clat, z))
        } else {
            ([-180.0, -85.0, 180.0, 85.0], (0.0, 0.0, o.min_zoom))
        };
        let mut metadata = self.metadata();
        if let Some(m) = metadata.as_object_mut() {
            for s in sources {
                m.extend(
                    s.metadata()
                        .with_context(|| format!("metadata of source '{}'", s.name()))?,
                );
            }
        }
        let written = writer.finish(&WriterOptions {
            min_zoom: o.min_zoom,
            max_zoom: o.max_zoom,
            bounds: bounds_ll,
            center,
            metadata,
            tile_compression: o.tile_compression,
            tile_type: o.tile_type,
        })?;
        let write_time = t2.elapsed();
        let output_bytes = match written.bytes {
            Some(b) => b,
            None => std::fs::metadata(output)?.len(),
        };
        log::info!(
            "wrote {} tiles ({} unique) to {} in {:.1}s",
            tiles,
            written.tile_contents,
            output.display(),
            write_time.as_secs_f64()
        );
        let largest: Vec<(TileCoord, u64)> = largest
            .into_iter()
            .flatten()
            .map(|(id, b)| (TileCoord::from_tile_id(id), b))
            .collect();
        let mixed = std::mem::take(&mut *self.mlt_mixed.lock().unwrap());
        if !mixed.is_empty() {
            let names: Vec<String> = mixed
                .iter()
                .take(10)
                .map(|(l, k)| format!("{}.{k}", self.layers.get(*l).name))
                .collect();
            log::warn!(
                "{} attributes mix strings with numbers or booleans in one tile layer: {}{}. \
                 MLT keeps one type per attribute in a tile layer, so in those tiles all their values are strings \
                 (give each a single type: `type: string` on the attribute in the schema, `-T NAME:TYPE` with `tile`)",
                mixed.len(),
                names.join(", "),
                if mixed.len() > names.len() {
                    ", ..."
                } else {
                    ""
                }
            );
        }
        if let Some(n) = &small_dropped {
            let n = n.load(Ordering::Relaxed);
            // Counts each dropped zoom per feature; stay quiet when only a few islands disappear.
            if n > 0 && n >= counters.features.load(Ordering::Relaxed) / 10 {
                log::info!(
                    "{n} lines and polygons were left out of lower-zoom tiles as smaller than min_pixel_size; \
                     --keep-small keeps a share of them as 1 px squares and short dashes, so that their spread \
                     stays visible at low zooms"
                );
            }
        }
        let thinned_tiles = self.thinned.load(Ordering::Relaxed);
        if thinned_tiles > 0 {
            log::info!(
                "dropped features from {thinned_tiles} tiles to fit {} KiB (drop_as_needed)",
                o.max_tile_bytes / 1024
            );
        }
        let coalesced_tiles = self.coalesced.load(Ordering::Relaxed);
        if coalesced_tiles > 0 {
            log::info!(
                "coalesced features in {coalesced_tiles} tiles to fit the limit (coalesce_as_needed)"
            );
        }
        let over_limit_tiles = self.over_limit.load(Ordering::Relaxed);
        let over_limit_at_max_zoom = self.over_limit_at_max_zoom.load(Ordering::Relaxed);
        if over_limit_tiles > 0
            && (o.max_tile_features.is_some() || o.max_tile_bytes != LARGE_TILE_BYTES)
        {
            log::warn!(
                "{over_limit_tiles} tiles ({over_limit_at_max_zoom} at the max zoom) are still over the limit of {} KiB{}",
                o.max_tile_bytes / 1024,
                o.max_tile_features
                    .map_or(String::new(), |m| format!(" or {m} features"))
            );
        }
        if large_tiles > 0 {
            let (t, bytes) = largest.iter().max_by_key(|(_, b)| *b).unwrap();
            log::warn!(
                "{large_tiles} tiles are over {} KiB compressed (the largest is {}/{}/{}, {:.1} KiB); \
                 viewers may be slow to draw them (see `planetore inspect --largest`)",
                LARGE_TILE_BYTES / 1024,
                t.z,
                t.x,
                t.y,
                *bytes as f64 / 1024.0
            );
        }
        Ok(BuildStats {
            largest,
            large_tiles,
            thinned_tiles,
            coalesced_tiles,
            over_limit_tiles,
            over_limit_at_max_zoom,
            source_features: counters.source_features.load(Ordering::Relaxed),
            features: counters.features.load(Ordering::Relaxed),
            records: counters.records.load(Ordering::Relaxed),
            fill_rects: fill_rects as u64,
            fill_tiles,
            sort_bytes,
            sort_chunks,
            sort_disk_bytes,
            sort_send_wait,
            sort_writer_wait,
            tiles,
            tile_entries: written.tile_entries,
            tile_contents: written.tile_contents,
            output_bytes,
            read_time,
            sort_time,
            write_time,
            total_time: t0.elapsed(),
            setup_time: Duration::ZERO,
            peak_rss_bytes: peak_rss_bytes(),
            assemble: times.times(&self.layers),
            encode_loop,
            slowest_batches,
        })
    }

    /// Collects field names and types for `fields_from_data` layers (String on type conflict).
    fn collect_fields(&self, layers: &[LayerData]) {
        for l in layers {
            if l.features.is_empty() {
                continue;
            }
            self.seen_layers[l.layer as usize].store(true, Ordering::Relaxed);
            if !self.layers.get(l.layer).fields_from_data {
                continue;
            }
            let mut seen: BTreeMap<&str, &'static str> = BTreeMap::new();
            for f in &l.features {
                for (k, v) in &f.attrs {
                    let ty = field_type(v);
                    seen.entry(k.as_str())
                        .and_modify(|t| {
                            if *t != ty {
                                *t = "String"
                            }
                        })
                        .or_insert(ty);
                }
            }
            let mut all = self.data_fields[l.layer as usize].lock().unwrap();
            for (k, ty) in seen {
                match all.get_mut(k) {
                    Some(t) if *t != ty => *t = "String",
                    Some(_) => {}
                    None => {
                        all.insert(k.to_string(), ty);
                    }
                }
            }
        }
    }

    /// Counts features, geometry types and attribute values per layer for tilestats.
    fn collect_tilestats(&self, layers: &[LayerData]) {
        for l in layers {
            if l.features.is_empty() {
                continue;
            }
            let mut st = self.tilestats[l.layer as usize].lock().unwrap();
            st.count += l.features.len() as u64;
            for f in &l.features {
                st.geometry[f.geometry.geometry_type() as usize - 1] += 1;
                for (k, v) in &f.attrs {
                    if !st.attributes.contains_key(k.as_str())
                        && st.attributes.len() >= self.options.tilestats_limits.attributes
                    {
                        continue;
                    }
                    let a = st.attributes.entry(k.clone()).or_default();
                    let sv = match v {
                        Value::String(s) => {
                            a.kinds |= 1;
                            StatValue::String(s.clone())
                        }
                        Value::Int(_) | Value::Double(_) => {
                            let n = match v {
                                Value::Int(i) => *i as f64,
                                Value::Double(d) => *d,
                                _ => unreachable!(),
                            };
                            a.kinds |= 2;
                            a.min = Some(a.min.map_or(n, |m| m.min(n)));
                            a.max = Some(a.max.map_or(n, |m| m.max(n)));
                            StatValue::Number(n)
                        }
                        Value::Bool(b) => {
                            a.kinds |= 4;
                            StatValue::Bool(*b)
                        }
                    };
                    if a.values.len() < self.options.tilestats_limits.sample_values {
                        a.values.insert(sv);
                    }
                }
            }
        }
    }

    /// The metadata `tilestats` (Mapbox tilestats format).
    fn tilestats_json(&self, layer_ids: &[usize]) -> serde_json::Value {
        let layers: Vec<serde_json::Value> = layer_ids
            .iter()
            .map(|&i| {
                let st = self.tilestats[i].lock().unwrap();
                let geometry = match st.geometry.iter().enumerate().max_by_key(|(_, n)| **n) {
                    Some((_, 0)) | None => serde_json::Value::Null,
                    Some((0, _)) => "Point".into(),
                    Some((1, _)) => "LineString".into(),
                    Some(_) => "Polygon".into(),
                };
                let attributes: Vec<serde_json::Value> = st
                    .attributes
                    .iter()
                    .map(|(k, a)| {
                        let ty = match a.kinds {
                            1 => "string",
                            2 => "number",
                            4 => "boolean",
                            _ => "mixed",
                        };
                        let mut j = serde_json::json!({
                            "attribute": k,
                            "count": a.values.len(),
                            "type": ty,
                            "values": a.values.iter().take(self.options.tilestats_limits.values).map(StatValue::json).collect::<Vec<_>>(),
                        });
                        if let (Some(min), Some(max)) = (a.min, a.max) {
                            j["min"] = StatValue::Number(min).json();
                            j["max"] = StatValue::Number(max).json();
                        }
                        j
                    })
                    .collect();
                let mut j = serde_json::json!({
                    "layer": self.layers.get(i as LayerId).name,
                    "count": st.count,
                    "attributeCount": attributes.len(),
                    "attributes": attributes,
                });
                if !geometry.is_null() {
                    j["geometry"] = geometry;
                }
                j
            })
            .collect();
        serde_json::json!({"layerCount": layers.len(), "layers": layers})
    }

    /// Records attributes with inconsistent types for MLT ([`Self::mlt_mixed`]). Ints and doubles
    /// both become f64, so they do not count as mixed.
    fn note_mixed_types(&self, layers: &[LayerData]) {
        let kind = |v: &Value| match v {
            Value::String(_) => 1u8,
            Value::Int(_) | Value::Double(_) => 2,
            Value::Bool(_) => 4,
        };
        for l in layers {
            let mut kinds: HashMap<&str, u8> = HashMap::new();
            for f in &l.features {
                for (k, v) in &f.attrs {
                    *kinds.entry(k.as_str()).or_default() |= kind(v);
                }
            }
            for (k, m) in kinds {
                if m.count_ones() > 1 {
                    let mut mixed = self.mlt_mixed.lock().unwrap();
                    if !mixed.iter().any(|(id, n)| *id == l.layer && n == k) {
                        mixed.insert((l.layer, k.to_string()));
                    }
                }
            }
        }
    }

    /// Per layer, true if it is not output.
    fn skipped(&self) -> Vec<bool> {
        (0..self.layers.len())
            .map(|i| self.options.skip_layers.contains(&(i as LayerId)))
            .collect()
    }

    /// PMTiles metadata (close to TileJSON).
    pub fn metadata(&self) -> serde_json::Value {
        let o = &self.options;
        let skip = self.skipped();
        // Use indices from before removing skipped layers (data_fields is indexed by layer).
        let ids: Vec<usize> = (0..self.layers.len())
            .filter(|&i| {
                !skip[i] && (!o.omit_empty_layers || self.seen_layers[i].load(Ordering::Relaxed))
            })
            .collect();
        let layers: Vec<serde_json::Value> = ids
            .iter()
            .map(|&i| (i, self.layers.get(i as LayerId)))
            .map(|(i, l)| {
                let mut fields = l.fields.clone();
                if l.fields_from_data {
                    for (k, ty) in self.data_fields[i].lock().unwrap().iter() {
                        fields.entry(k.clone()).or_insert_with(|| ty.to_string());
                    }
                }
                serde_json::json!({
                    "id": l.name,
                    "description": l.description,
                    "minzoom": l.min_zoom.max(o.min_zoom),
                    "maxzoom": l.max_zoom.min(o.max_zoom),
                    "fields": fields,
                })
            })
            .collect();
        let mut m = serde_json::json!({
            "name": o.name,
            "description": o.description,
            "attribution": o.attribution,
            "type": "baselayer",
            "format": o.tile_type.mbtiles_format(),
            "version": "1",
            "generator": concat!("planetore ", env!("CARGO_PKG_VERSION")),
            "vector_layers": layers,
        });
        if o.tilestats {
            m["tilestats"] = self.tilestats_json(&ids);
        }
        if let Some(h) = &o.git_hash {
            m[crate::pmtiles::GIT_HASH_KEY] = h.clone().into();
        }
        // Part files: which part (1-based) and which build.
        if let Some((k, n)) = o.part {
            m[crate::pmtiles::PART_KEY] = format!("{}/{n}", k + 1).into();
            if let Some(id) = &o.build_id {
                m[crate::pmtiles::BUILD_KEY] = id.clone().into();
            }
        }
        m
    }
}

/// Type name for `vector_layers` fields.
fn field_type(v: &crate::feature::Value) -> &'static str {
    use crate::feature::Value;
    match v {
        Value::String(_) => "String",
        Value::Int(_) | Value::Double(_) => "Number",
        Value::Bool(_) => "Boolean",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default in-flight limit is 16 MiB and 64 batches per thread (at least 256 MiB and 256
    /// batches); a given size replaces the bytes and scales the batches with it.
    #[test]
    fn in_flight_limit_scales_with_the_given_bytes() {
        assert_eq!(in_flight_limit(64, None), (1 << 30, 4096));
        assert_eq!(in_flight_limit(4, None), (256 << 20, 256));
        assert_eq!(in_flight_limit(64, Some(4 << 30)), (4 << 30, 16384));
        assert_eq!(in_flight_limit(4, Some(64 << 20)), (64 << 20, 64));
        // Never below one batch's bytes.
        assert_eq!(in_flight_limit(64, Some(0)), (BATCH_BYTES, 4));
    }

    /// Consecutive tiles with the same content make one run, but not across a gap, another
    /// content or the start of a zoom.
    #[test]
    fn encoded_tiles_make_runs() {
        use crate::tileid::zoom_base;
        let mut b = EncodedBatch::default();
        b.contents.push(b"sea".to_vec());
        let z2 = zoom_base(2);
        for id in [10, 11, 12, 14, z2 - 2, z2 - 1, z2, z2 + 1] {
            b.push(id, 0);
        }
        b.push_new(z2 + 2, b"land".to_vec());
        b.push_new(z2 + 3, b"land".to_vec());
        b.push(z2 + 4, 0);
        assert_eq!(
            b.runs,
            [
                (10, 3, 0),
                (14, 1, 0),
                (z2 - 2, 2, 0),
                (z2, 2, 0),
                (z2 + 2, 1, 1),
                (z2 + 3, 1, 2),
                (z2 + 4, 1, 0),
            ]
        );
    }

    /// Batches end at 1,024 tiles or 1 MiB (checked before adding a tile, so a dense tile makes a
    /// batch of its own).
    #[test]
    fn batches_are_small() {
        let mib = 1 << 20;
        assert!(!batch_is_full(10, mib - 1));
        assert!(batch_is_full(1024, 10));
        assert!(batch_is_full(1, mib));
        assert!(!batch_is_full(0, 0));
    }
}
