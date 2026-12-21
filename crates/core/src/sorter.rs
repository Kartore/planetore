//! External sort.
//!
//! Records are sorted in memory-limited batches and written to temporary files (chunks); reading
//! k-way merges the chunks. Each chunk is sorted by tile ID and indexed by block, so a range of
//! tile IDs can be read on its own ([`SortedRuns::range`]), and ranges in parallel.
//!
//! Chunk files group records into ~256 KiB blocks compressed with LZ4 (each block is
//! `[compressed length u32][LZ4 block with original size]`). Blocks are compressed in parallel.
//! While memory allows, sorted chunks are instead kept in memory as uncompressed blocks (no LZ4
//! and no file I/O).

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rayon::prelude::*;
use rayon::slice::ParallelSliceMut;

use crate::record::SortKey;

/// Batch of records accumulated per sender.
#[derive(Default)]
pub struct RecordBuf {
    entries: Vec<(SortKey, u32, u32)>,
    data: Vec<u8>,
}

type Entry = (SortKey, u32, u32);
/// Chunk index entry: (key, buffer number, offset, length).
type IndexEntry = (SortKey, u32, u32, u32);

impl RecordBuf {
    /// Reserves `bytes` for values up front (avoids the slack of repeated doubling).
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            entries: Vec::with_capacity(bytes / 64),
            data: Vec::with_capacity(bytes),
        }
    }

    pub fn push(&mut self, key: SortKey, value: &[u8]) {
        let start = self.data.len() as u32;
        self.data.extend_from_slice(value);
        self.entries.push((key, start, value.len() as u32));
    }

    /// Appends a record whose value is whatever `f` writes.
    pub fn push_with(&mut self, key: SortKey, f: impl FnOnce(&mut Vec<u8>)) {
        let start = self.data.len();
        f(&mut self.data);
        let len = self.data.len() - start;
        self.entries.push((key, start as u32, len as u32));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.data.len() + self.entries.len() * std::mem::size_of::<Entry>()
    }

    /// Memory actually held (capacity).
    fn heap_bytes(&self) -> usize {
        self.data.capacity() + self.entries.capacity() * std::mem::size_of::<Entry>()
    }

    /// Accumulated records, in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (SortKey, &[u8])> {
        self.entries
            .iter()
            .map(|&(k, s, n)| (k, &self.data[s as usize..(s + n) as usize]))
    }
}

/// Handle for sending records from multiple threads.
#[derive(Clone)]
pub struct SorterSink {
    tx: SyncSender<RecordBuf>,
    /// Nanoseconds senders waited for room in the queue ([`SortedRuns::send_wait`]).
    waited: Arc<AtomicU64>,
}

impl SorterSink {
    pub fn send(&self, buf: RecordBuf) {
        if buf.is_empty() {
            return;
        }
        // The receiver only goes away first on error, which `finish` reports.
        if let Err(TrySendError::Full(buf)) = self.tx.try_send(buf) {
            let t = Instant::now();
            let _ = self.tx.send(buf);
            self.waited.fetch_add(
                t.elapsed().as_nanos() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }
}

/// One in-memory chunk.
struct Chunk {
    bufs: Vec<RecordBuf>,
    /// Index of the sorted records (built by `sort`).
    index: Vec<IndexEntry>,
    records: usize,
    /// Memory held (buffer capacities plus the index still to be built).
    bytes: usize,
}

impl Chunk {
    fn new() -> Self {
        Self {
            bufs: Vec::new(),
            index: Vec::new(),
            records: 0,
            bytes: 0,
        }
    }

    fn add(&mut self, mut buf: RecordBuf) {
        // Sender buffers may have slack from growing. Shrink them while held in the chunk, but only when
        // the slack is large (shrinking copies the data).
        if buf.data.capacity() > buf.data.len() + buf.data.len() / 8 {
            buf.data.shrink_to_fit();
        }
        if buf.entries.capacity() > buf.entries.len() + buf.entries.len() / 8 {
            buf.entries.shrink_to_fit();
        }
        self.records += buf.len();
        self.bytes += buf.heap_bytes() + buf.len() * std::mem::size_of::<IndexEntry>();
        self.bufs.push(buf);
    }

    fn value(&self, e: &IndexEntry) -> &[u8] {
        &self.bufs[e.1 as usize].data[e.2 as usize..(e.2 + e.3) as usize]
    }

    /// Sorts by key, then by value bytes, for deterministic output.
    /// The index is allocated at its exact size here and the per-buffer entries are freed afterwards.
    fn sort(&mut self) {
        let mut index: Vec<IndexEntry> = Vec::with_capacity(self.records);
        for (b, buf) in self.bufs.iter_mut().enumerate() {
            index.extend(buf.entries.iter().map(|&(k, s, l)| (k, b as u32, s, l)));
            buf.entries = Vec::new();
        }
        index.par_sort_unstable_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| self.value(a).cmp(self.value(b)))
        });
        self.index = index;
    }

    /// Bytes of the records in block form (key, value length, value).
    fn raw_bytes(&self) -> usize {
        self.bufs.iter().map(|b| b.data.len()).sum::<usize>() + self.records * (SortKey::BYTES + 4)
    }

    /// Block boundaries (~BLOCK_BYTES each) in the sorted index: each block's first record and
    /// where it starts in block form, then the record count and the size of all blocks.
    fn layout(&self) -> Vec<(usize, usize)> {
        let mut cuts = vec![(0usize, 0usize)];
        let (mut size, mut at) = (0usize, 0usize);
        for (i, e) in self.index.iter().enumerate() {
            let n = SortKey::BYTES + 4 + e.3 as usize;
            size += n;
            at += n;
            if size >= BLOCK_BYTES {
                cuts.push((i + 1, at));
                size = 0;
            }
        }
        if cuts.last().unwrap().0 != self.index.len() {
            cuts.push((self.index.len(), at));
        }
        cuts
    }

    /// Block boundaries in the sorted index (first records, see [`Self::layout`]).
    fn cuts(&self) -> Vec<usize> {
        self.layout().into_iter().map(|(i, _)| i).collect()
    }

    /// Appends the records `from..to` of the sorted index in block form.
    fn put_records(&self, from: usize, to: usize, raw: &mut Vec<u8>) {
        for e in &self.index[from..to] {
            raw.extend_from_slice(&e.0.to_bytes());
            let v = self.value(e);
            raw.extend_from_slice(&(v.len() as u32).to_le_bytes());
            raw.extend_from_slice(v);
        }
    }

    /// Writes the records `from..to` in block form into `out`, which is exactly their size.
    fn put_records_into(&self, from: usize, to: usize, out: &mut [MaybeUninit<u8>]) {
        let mut at = 0;
        let mut put = |b: &[u8]| {
            out[at..at + b.len()].write_copy_of_slice(b);
            at += b.len();
        };
        for e in &self.index[from..to] {
            put(&e.0.to_bytes());
            let v = self.value(e);
            put(&(v.len() as u32).to_le_bytes());
            put(v);
        }
        assert_eq!(at, out.len(), "records do not fill their block");
    }

    /// The sorted chunk as uncompressed blocks in memory.
    ///
    /// The blocks are copied in parallel, each into its place: copied on one thread, a chunk of
    /// planet took about as long as filling the next one, and the senders waited for the sorter.
    fn to_memory(&self) -> (Vec<u8>, Vec<BlockInfo>) {
        let layout = self.layout();
        let total = layout.last().map_or(0, |&(_, at)| at);
        let mut data: Vec<u8> = Vec::with_capacity(total);
        let mut parts = Vec::with_capacity(layout.len());
        let mut rest = &mut data.spare_capacity_mut()[..total];
        for w in layout.windows(2) {
            let (block, tail) = std::mem::take(&mut rest).split_at_mut(w[1].1 - w[0].1);
            parts.push((w[0].0, w[1].0, block));
            rest = tail;
        }
        parts
            .into_par_iter()
            .for_each(|(from, to, block)| self.put_records_into(from, to, block));
        // SAFETY: the blocks cover `..total` and each was filled whole (`put_records_into` checks
        // before returning; a panic leaves `data` empty).
        unsafe { data.set_len(total) };
        let blocks = layout
            .windows(2)
            .map(|w| BlockInfo {
                first_tile: self.index[w[0].0].0.tile,
                offset: w[0].1 as u64,
                len: (w[1].1 - w[0].1) as u32,
                raw: (w[1].1 - w[0].1) as u32,
            })
            .collect();
        (data, blocks)
    }

    /// Writes the sorted chunk to a file; returns the bytes written and the block index.
    fn write(&self, f: File) -> Result<Written> {
        let mut w = BufWriter::with_capacity(1 << 20, f);
        // Block boundaries first, then compress blocks in parallel.
        let cuts = self.cuts();
        let mut written = 0u64;
        let mut blocks = Vec::with_capacity(cuts.len());
        // 64 blocks at a time, to bound the compressed blocks held at once.
        for group in cuts.windows(2).collect::<Vec<_>>().chunks(64) {
            let compressed: Vec<(Vec<u8>, usize)> = group
                .par_iter()
                .map(|w| {
                    let mut raw = Vec::with_capacity(BLOCK_BYTES + 4096);
                    self.put_records(w[0], w[1], &mut raw);
                    (lz4_flex::block::compress_prepend_size(&raw), raw.len())
                })
                .collect();
            for (w2, (b, raw)) in group.iter().zip(compressed) {
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(&b)?;
                blocks.push(BlockInfo {
                    first_tile: self.index[w2[0]].0.tile,
                    offset: written + 4,
                    len: b.len() as u32,
                    raw: raw as u32,
                });
                written += 4 + b.len() as u64;
            }
        }
        w.flush()?;
        Ok((written, blocks))
    }
}

/// A block of a chunk file.
#[derive(Debug, Clone, Copy)]
struct BlockInfo {
    /// Tile of the block's first record.
    first_tile: u64,
    /// Position of the compressed data (after its length) and its length.
    offset: u64,
    len: u32,
    /// Uncompressed size.
    raw: u32,
}

/// Bytes written for a chunk and its block index.
type Written = (u64, Vec<BlockInfo>);

/// A sorted chunk: in a file (LZ4 blocks) or in memory (uncompressed blocks; `file` is `None`).
struct ChunkFile {
    file: Option<File>,
    mem: Vec<u8>,
    blocks: Vec<BlockInfo>,
}

/// Uncompressed size of a chunk file block. LZ4 looks back 64 KiB at most, so larger blocks
/// hardly compress better; smaller ones make a range cheaper to start in every chunk.
const BLOCK_BYTES: usize = 256 << 10;

/// Result of writing all sorted chunks.
pub struct SortedRuns {
    /// Sorted chunks. Files are unnamed temporary files, so the OS removes them however the
    /// process ends (even Ctrl-C or kill).
    chunk_files: Vec<ChunkFile>,
    in_memory: Option<Chunk>,
    pub records: u64,
    pub bytes: u64,
    /// Bytes written to temporary files (compressed).
    pub disk_bytes: u64,
    /// Chunks kept in memory instead of files, and their bytes.
    pub memory_chunks: usize,
    pub memory_bytes: u64,
    /// Time senders waited for room in the queue, all senders together (the sorter fell behind).
    pub send_wait: Duration,
    /// Time the sorter waited for chunks to be sorted and stored before taking the next one
    /// (records queue up meanwhile).
    pub writer_wait: Duration,
}

/// External sorter. Send records via `sink()` and complete the sort with `finish()`.
pub struct Sorter {
    tx: Option<SyncSender<RecordBuf>>,
    handle: Option<JoinHandle<Result<SortedRuns>>>,
    waited: Arc<AtomicU64>,
}

impl Sorter {
    /// `memory_limit` is the maximum size in bytes of one in-memory chunk.
    /// Two chunks can be in memory at once: the one being written and the one being filled (three
    /// while the memory has room for many more, see [`writers_at_once`]).
    ///
    /// Each sorted chunk stays in memory while the memory has room for it ([`memory_room`]) and
    /// goes to a file otherwise. Where the available memory is unknown (macOS), chunks of up to a
    /// quarter of all memory stay in memory.
    pub fn new(tmp_dir: &Path, memory_limit: usize) -> Result<Self> {
        let keep = if crate::stats::available_memory_bytes().is_some() {
            Keep::WhileRoom
        } else {
            Keep::Bytes(crate::stats::total_memory_bytes().map_or(0, |m| m / 4))
        };
        Self::start(tmp_dir, memory_limit, keep, None)
    }

    /// Like [`Self::new`], keeping sorted chunks of up to `keep` bytes in all in memory instead of
    /// writing them to files.
    pub fn with_memory(tmp_dir: &Path, memory_limit: usize, keep: u64) -> Result<Self> {
        Self::start(tmp_dir, memory_limit, Keep::Bytes(keep), None)
    }

    /// `writers`: chunks sorted and stored at once (by default, [`writers_at_once`]).
    fn start(
        tmp_dir: &Path,
        memory_limit: usize,
        keep: Keep,
        writers: Option<usize>,
    ) -> Result<Self> {
        std::fs::create_dir_all(tmp_dir)?;
        // Check up front that the directory is writable.
        drop(
            tempfile::tempfile_in(tmp_dir).with_context(|| {
                format!("create a temp file for sorting in {}", tmp_dir.display())
            })?,
        );
        let dir = tmp_dir.to_path_buf();
        // Keep queued buffers (~4 MiB per sender) to about 1/4 of a chunk; 256 of them would pile up
        // over 1 GiB and memory could no longer be bounded by the chunk size.
        let (tx, rx) = sync_channel::<RecordBuf>(queue_len(memory_limit));
        let handle = std::thread::Builder::new()
            .name("sorter".into())
            .spawn(move || collect(rx, dir, memory_limit.max(4 << 10), keep, writers))?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
            waited: Arc::default(),
        })
    }

    pub fn sink(&self) -> SorterSink {
        SorterSink {
            tx: self.tx.clone().expect("sorter is finished"),
            waited: self.waited.clone(),
        }
    }

    /// Call after all sinks are dropped.
    pub fn finish(mut self) -> Result<SortedRuns> {
        drop(self.tx.take());
        let mut runs = self
            .handle
            .take()
            .unwrap()
            .join()
            .map_err(|_| anyhow::anyhow!("sorter thread panicked"))??;
        runs.send_wait =
            Duration::from_nanos(self.waited.load(std::sync::atomic::Ordering::Relaxed));
        Ok(runs)
    }
}

/// Which sorted chunks stay in memory instead of going to files.
#[derive(Debug, Clone, Copy)]
enum Keep {
    /// Chunks of up to this many bytes in all.
    Bytes(u64),
    /// Each chunk the memory has room for when it is full ([`memory_room`]).
    WhileRoom,
}

impl Keep {
    /// Whether a chunk of `raw` bytes stays in memory, with `kept` bytes there already.
    fn fits(self, kept: u64, raw: u64) -> bool {
        match self {
            Keep::Bytes(b) => kept + raw <= b,
            Keep::WhileRoom => memory_room().is_some_and(|room| raw <= room),
        }
    }
}

/// Memory that sorted chunks may still take now ([`room`]), or `None` if the available memory is
/// unknown.
fn memory_room() -> Option<u64> {
    let available = crate::stats::available_memory_bytes()?;
    let total = crate::stats::total_memory_bytes().unwrap_or(available);
    Some(room(available, total, crate::stats::cache_reserved_bytes()))
}

/// The available memory less the page cache that files read at random need (the node store,
/// `reserved`) and a margin for everything else that still takes memory (an eighth of all memory,
/// at least 1 GiB). The available memory counts the page cache, which is why `reserved` comes off.
fn room(available: u64, total: u64, reserved: u64) -> u64 {
    available.saturating_sub(reserved + (total / 8).max(1 << 30))
}

/// Logs why the first chunk file is written (for chunk `n`, with `kept` bytes of chunks in memory).
fn log_first_file(keep: Keep, n: usize, kept: u64) {
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    match keep {
        Keep::Bytes(b) => log::info!(
            "sort: chunk {n} goes to a file ({:.1} MiB of chunks in memory, up to {:.1} MiB allowed)",
            mib(kept),
            mib(b)
        ),
        Keep::WhileRoom => log::info!(
            "sort: no room in memory for chunk {n}, so it goes to a file ({:.1} MiB of chunks in \
             memory; {:.1} MiB available, {:.1} MiB of it kept for files read at random)",
            mib(kept),
            mib(crate::stats::available_memory_bytes().unwrap_or(0)),
            mib(crate::stats::cache_reserved_bytes())
        ),
    }
}

/// Chunks that may be sorted and stored at once, for chunks of `chunk_bytes`: two while the memory
/// has room for many more chunks, otherwise one. On planet, one at a time could not keep up with
/// the records coming in, and a third of the threads sending them waited.
fn writers_at_once(chunk_bytes: usize) -> usize {
    match memory_room() {
        // A chunk being stored in memory takes twice its size until its buffers are freed.
        Some(room) if room >= 8 * chunk_bytes as u64 => 2,
        _ => 1,
    }
}

/// Approximate sender buffer size (pipeline's FLUSH_BYTES plus the features pending a send).
const SENDER_BUF_BYTES: usize = 5 << 20;

/// Number of buffers that may queue: about 1/4 of a chunk (4 to 256).
fn queue_len(memory_limit: usize) -> usize {
    (memory_limit / 4 / SENDER_BUF_BYTES).clamp(4, 256)
}

fn collect(
    rx: Receiver<RecordBuf>,
    dir: PathBuf,
    memory_limit: usize,
    keep: Keep,
    writers_override: Option<usize>,
) -> Result<SortedRuns> {
    let mut chunk = Chunk::new();
    // Chunks in order: files (data comes from `indexes`) or in memory.
    let mut files: Vec<File> = Vec::new();
    let mut stored: Vec<Stored> = Vec::new();
    let mut kept = 0u64;
    let mut records = 0u64;
    let mut bytes = 0u64;
    let mut disk_bytes = 0u64;
    // Sorting and compressing chunks uses a dedicated thread pool. Senders (feature processing) run
    // on rayon's global pool and block in `send` when the channel is full; sharing that pool would
    // deadlock, with senders waiting on the writer and the writer waiting for sender threads.
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("sort-{i}"))
            .build()
            .context("sorter thread pool")?,
    );
    // Sort and write chunks on other threads, overlapping with receiving; oldest first, so that
    // chunks are stored in order (files are matched to them in order).
    let mut writers: VecDeque<JoinHandle<Result<Stored>>> = VecDeque::new();
    let join = |w: JoinHandle<Result<Stored>>| {
        w.join()
            .map_err(|_| anyhow::anyhow!("chunk writer panicked"))?
    };
    // Chunk files would fill the page cache and push out what is read at random (the node store),
    // so they are written back and dropped from the cache (they are read back only once all records
    // are in): with a byte budget, once the chunks outgrow a quarter of the memory; otherwise each
    // one, as a chunk goes to a file only when memory is short.
    let cache_room = match keep {
        Keep::WhileRoom => 0,
        Keep::Bytes(_) => crate::stats::available_memory_bytes().map_or(u64::MAX, |m| m / 4),
    };
    let mut spilled = 0u64;
    let mut dropping = false;
    let mut writer_wait = Duration::ZERO;
    for buf in rx {
        records += buf.len() as u64;
        bytes += buf.data.len() as u64;
        chunk.add(buf);
        if chunk.bytes >= memory_limit {
            // Take the chunks already stored, and wait for room for another writer.
            let most = writers_override
                .unwrap_or_else(|| writers_at_once(memory_limit))
                .max(1);
            while writers.front().is_some_and(JoinHandle::is_finished) || writers.len() >= most {
                let w = writers.pop_front().unwrap();
                let t = Instant::now();
                let done = join(w)?;
                writer_wait += t.elapsed();
                disk_bytes += done.disk_bytes();
                stored.push(done);
            }
            let raw = chunk.raw_bytes() as u64;
            if keep.fits(kept, raw) {
                kept += raw;
                // Kept chunks take memory too: later chunk files leave the page cache sooner.
                spilled += raw;
                let mut full = std::mem::replace(&mut chunk, Chunk::new());
                log::debug!(
                    "keeping chunk {} in memory ({} records)",
                    stored.len() + writers.len() + 1,
                    full.records
                );
                let pool = pool.clone();
                writers.push_back(std::thread::spawn(move || {
                    let (data, blocks) = pool.install(|| {
                        full.sort();
                        full.to_memory()
                    });
                    Ok(Stored::Memory(data, blocks))
                }));
                continue;
            }
            if files.is_empty() {
                log_first_file(keep, stored.len() + writers.len() + 1, kept);
            }
            let file = chunk_file(&dir)?;
            let out = file.try_clone()?;
            spilled += chunk.bytes as u64;
            // The chunk files to drop from the cache after this one is written: from the first
            // time the chunks outgrow the room, all earlier ones too.
            let mut drop_files = Vec::new();
            if spilled > cache_room {
                let earlier = if dropping { &[][..] } else { &files[..] };
                drop_files = earlier
                    .iter()
                    .map(File::try_clone)
                    .collect::<Result<_, _>>()?;
                drop_files.push(file.try_clone()?);
                dropping = true;
            }
            files.push(file);
            let mut full = std::mem::replace(&mut chunk, Chunk::new());
            log::debug!(
                "spilling chunk {} ({} records)",
                stored.len() + writers.len() + 1,
                full.records
            );
            let pool = pool.clone();
            let dir = dir.clone();
            writers.push_back(std::thread::spawn(move || {
                let written = pool.install(|| {
                    full.sort();
                    full.write(out).with_context(|| chunk_write_context(&dir))
                })?;
                drop(full);
                for f in &drop_files {
                    crate::stats::drop_page_cache(f, 0, true);
                }
                Ok(Stored::File(written))
            }));
        }
    }
    for w in writers {
        let done = join(w)?;
        disk_bytes += done.disk_bytes();
        stored.push(done);
    }
    pool.install(|| chunk.sort());
    let in_memory = if stored.is_empty() {
        Some(chunk)
    } else if keep.fits(kept, chunk.raw_bytes() as u64) {
        let (data, blocks) = pool.install(|| chunk.to_memory());
        stored.push(Stored::Memory(data, blocks));
        None
    } else {
        if files.is_empty() {
            log_first_file(keep, stored.len() + 1, kept);
        }
        let file = chunk_file(&dir)?;
        let written = pool
            .install(|| chunk.write(file.try_clone()?))
            .with_context(|| chunk_write_context(&dir))?;
        disk_bytes += written.0;
        stored.push(Stored::File(written));
        files.push(file);
        None
    };
    let mut files = files.into_iter();
    let (mut memory_chunks, mut memory_bytes) = (0, 0);
    let chunk_files = stored
        .into_iter()
        .map(|s| match s {
            Stored::File((_, blocks)) => ChunkFile {
                file: files.next(),
                mem: Vec::new(),
                blocks,
            },
            Stored::Memory(mem, blocks) => {
                memory_chunks += 1;
                memory_bytes += mem.len() as u64;
                ChunkFile {
                    file: None,
                    mem,
                    blocks,
                }
            }
        })
        .collect();
    Ok(SortedRuns {
        chunk_files,
        in_memory,
        records,
        bytes,
        disk_bytes,
        memory_chunks,
        memory_bytes,
        send_wait: Duration::ZERO,
        writer_wait,
    })
}

/// A sorted chunk once stored: written to the next file, or kept in memory.
enum Stored {
    File(Written),
    Memory(Vec<u8>, Vec<BlockInfo>),
}

impl Stored {
    fn disk_bytes(&self) -> u64 {
        match self {
            Stored::File((n, _)) => *n,
            Stored::Memory(..) => 0,
        }
    }
}

/// Error context when a chunk cannot be written (so a full disk hints at moving the temp dir).
fn chunk_write_context(dir: &Path) -> String {
    format!(
        "write a sort chunk to a temporary file in {} (is the disk full? another place can be given with --tmp-dir)",
        dir.display()
    )
}

/// Unnamed temporary file for a chunk.
fn chunk_file(dir: &Path) -> Result<File> {
    tempfile::tempfile_in(dir)
        .with_context(|| format!("create a sort chunk file in {}", dir.display()))
}

/// Reads `buf.len()` bytes at `offset` (positional, so threads can share the file).
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < buf.len() {
            let n = std::os::windows::fs::FileExt::seek_read(
                file,
                &mut buf[done..],
                offset + done as u64,
            )?;
            if n == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += n;
        }
        Ok(())
    }
}

/// Records of one chunk file in a tile range, block by block.
struct Stream<'a> {
    /// The chunk file, or `None` for a chunk in memory (`mem`, uncompressed blocks).
    file: Option<&'a File>,
    mem: &'a [u8],
    /// Start of the current block in `mem`.
    base: usize,
    blocks: &'a [BlockInfo],
    next_block: usize,
    hi: u64,
    /// Decompressed block (valid up to `len`; kept at its largest size so it is not re-zeroed).
    block: Vec<u8>,
    len: usize,
    pos: usize,
    compressed: Vec<u8>,
    /// Current record: key and value position in `block`.
    key: SortKey,
    value: (usize, usize),
}

impl Stream<'_> {
    fn value(&self) -> &[u8] {
        &self.data()[self.value.0..self.value.1]
    }

    /// The current block (up to `len`).
    fn data(&self) -> &[u8] {
        match self.file {
            Some(_) => &self.block[..self.len],
            None => &self.mem[self.base..self.base + self.len],
        }
    }

    /// Moves to the next record; false at the end of the range.
    fn advance(&mut self) -> Result<bool> {
        while self.pos >= self.len {
            let Some(b) = self.blocks.get(self.next_block) else {
                return Ok(false);
            };
            if b.first_tile >= self.hi {
                return Ok(false);
            }
            self.next_block += 1;
            let raw = b.raw as usize;
            let Some(file) = self.file else {
                anyhow::ensure!(
                    b.offset as usize + raw <= self.mem.len(),
                    "broken sort chunk"
                );
                (self.base, self.len, self.pos) = (b.offset as usize, raw, 0);
                continue;
            };
            self.compressed.resize(b.len as usize, 0);
            read_exact_at(file, &mut self.compressed, b.offset)?;
            if self.block.len() < raw {
                self.block.resize(raw, 0);
            }
            // The data starts with the size again (compress_prepend_size).
            let n = lz4_flex::block::decompress_into(
                self.compressed.get(4..).unwrap_or_default(),
                &mut self.block[..raw],
            )
            .map_err(|e| anyhow::anyhow!("broken sort chunk: {e}"))?;
            anyhow::ensure!(n == raw, "broken sort chunk");
            (self.len, self.pos) = (raw, 0);
        }
        let b = &self.data()[self.pos..];
        anyhow::ensure!(b.len() >= SortKey::BYTES + 4, "broken sort chunk");
        let key = SortKey::from_bytes(b[..SortKey::BYTES].try_into().unwrap());
        let len =
            u32::from_le_bytes(b[SortKey::BYTES..SortKey::BYTES + 4].try_into().unwrap()) as usize;
        let start = self.pos + SortKey::BYTES + 4;
        anyhow::ensure!(start + len <= self.len, "broken sort chunk");
        if key.tile >= self.hi {
            (self.pos, self.len) = (0, 0);
            self.next_block = self.blocks.len();
            return Ok(false);
        }
        self.key = key;
        self.value = (start, start + len);
        self.pos = start + len;
        Ok(true)
    }
}

/// Reads the sorted records of a tile range in order (see [`SortedRuns::range`]).
pub struct RangeIter<'a> {
    src: Source<'a>,
}

enum Source<'a> {
    Memory {
        chunk: &'a Chunk,
        pos: usize,
        end: usize,
    },
    /// Streams and a min-heap of stream indices by (key, value, index).
    Files {
        streams: Vec<Stream<'a>>,
        heap: Vec<usize>,
    },
}

fn stream_less(streams: &[Stream], a: usize, b: usize) -> bool {
    let (x, y) = (&streams[a], &streams[b]);
    match x.key.cmp(&y.key) {
        Ordering::Equal => (x.value(), a) < (y.value(), b),
        o => o == Ordering::Less,
    }
}

fn sift_down(streams: &[Stream], heap: &mut [usize], mut i: usize) {
    loop {
        let l = 2 * i + 1;
        if l >= heap.len() {
            return;
        }
        let r = l + 1;
        let c = if r < heap.len() && stream_less(streams, heap[r], heap[l]) {
            r
        } else {
            l
        };
        if !stream_less(streams, heap[c], heap[i]) {
            return;
        }
        heap.swap(i, c);
        i = c;
    }
}

impl RangeIter<'_> {
    /// Key and value of the next record, without consuming it.
    pub fn peek(&self) -> Option<(SortKey, &[u8])> {
        match &self.src {
            Source::Memory { chunk, pos, end } => (pos < end).then(|| {
                let e = &chunk.index[*pos];
                (e.0, chunk.value(e))
            }),
            Source::Files { streams, heap } => heap.first().map(|&s| {
                let s = &streams[s];
                (s.key, s.value())
            }),
        }
    }

    /// Consumes the record [`peek`](Self::peek) shows.
    pub fn advance(&mut self) -> Result<()> {
        match &mut self.src {
            Source::Memory { pos, end, .. } => *pos = (*pos + 1).min(*end),
            Source::Files { streams, heap } => {
                let Some(&top) = heap.first() else {
                    return Ok(());
                };
                if !streams[top].advance()? {
                    let last = heap.pop().unwrap();
                    if heap.is_empty() {
                        return Ok(());
                    }
                    heap[0] = last;
                }
                sift_down(streams, heap, 0);
            }
        }
        Ok(())
    }

    /// Next record; its value is written into `value`.
    pub fn next_into(&mut self, value: &mut Vec<u8>) -> Result<Option<SortKey>> {
        let Some((key, v)) = self.peek() else {
            return Ok(None);
        };
        value.clear();
        value.extend_from_slice(v);
        self.advance()?;
        Ok(Some(key))
    }
}

impl SortedRuns {
    /// Reads the records with tiles in `lo..hi` in order. Ranges can be read at the same time.
    pub fn range(&self, lo: u64, hi: u64) -> Result<RangeIter<'_>> {
        if let Some(chunk) = &self.in_memory {
            let pos = chunk.index.partition_point(|e| e.0.tile < lo);
            let end = chunk.index.partition_point(|e| e.0.tile < hi);
            return Ok(RangeIter {
                src: Source::Memory {
                    chunk,
                    pos,
                    end: end.max(pos),
                },
            });
        }
        let mut streams = Vec::with_capacity(self.chunk_files.len());
        for c in &self.chunk_files {
            // The range starts in the last block starting before `lo` (or the first block).
            let first = c
                .blocks
                .partition_point(|b| b.first_tile < lo)
                .saturating_sub(1);
            let mut s = Stream {
                file: c.file.as_ref(),
                mem: &c.mem,
                base: 0,
                blocks: &c.blocks,
                next_block: first,
                hi,
                block: Vec::new(),
                len: 0,
                pos: 0,
                compressed: Vec::new(),
                key: SortKey::default(),
                value: (0, 0),
            };
            let mut more = s.advance()?;
            while more && s.key.tile < lo {
                more = s.advance()?;
            }
            if more {
                streams.push(s);
            }
        }
        let mut heap: Vec<usize> = (0..streams.len()).collect();
        for i in (0..heap.len() / 2).rev() {
            sift_down(&streams, &mut heap, i);
        }
        Ok(RangeIter {
            src: Source::Files { streams, heap },
        })
    }

    /// (first tile, uncompressed bytes) of the stored blocks, to divide the records into ranges of
    /// similar size; not in order.
    pub fn block_sizes(&self) -> Vec<(u64, u64)> {
        if let Some(chunk) = &self.in_memory {
            let mut out = Vec::new();
            let mut size = 0u64;
            let mut first = None;
            for e in &chunk.index {
                first.get_or_insert(e.0.tile);
                size += (SortKey::BYTES + 4) as u64 + e.3 as u64;
                if size >= BLOCK_BYTES as u64 {
                    out.push((first.take().unwrap(), size));
                    size = 0;
                }
            }
            if let Some(t) = first {
                out.push((t, size));
            }
            return out;
        }
        self.chunk_files
            .iter()
            .flat_map(|c| c.blocks.iter().map(|b| (b.first_tile, b.raw as u64)))
            .collect()
    }

    /// Chunks written to files (see also `memory_chunks`).
    pub fn chunk_count(&self) -> usize {
        self.chunk_files.iter().filter(|c| c.file.is_some()).count()
    }

    /// Bytes of records worth reading as a range of their own: starting a range reads a block of
    /// every chunk, so ranges are kept to several times that.
    pub fn range_bytes(&self) -> u64 {
        (self.chunk_files.len() as u64 * BLOCK_BYTES as u64 * 4).max(16 << 20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_is_bounded_by_chunk_size() {
        assert_eq!(queue_len(4 << 10), 4);
        assert_eq!(queue_len(128 << 20), 6);
        assert_eq!(queue_len(1 << 30), 51);
        assert_eq!(queue_len(64 << 30), 256);
    }

    fn run(limit: usize, n: u64, keep: u64) -> (Vec<(SortKey, Vec<u8>)>, usize) {
        run_with(limit, n, keep, None)
    }

    fn run_with(
        limit: usize,
        n: u64,
        keep: u64,
        writers: Option<usize>,
    ) -> (Vec<(SortKey, Vec<u8>)>, usize) {
        let dir = tempfile::tempdir().unwrap();
        let sorter = Sorter::start(dir.path(), limit, Keep::Bytes(keep), writers).unwrap();
        std::thread::scope(|s| {
            for t in 0..4u64 {
                let sink = sorter.sink();
                s.spawn(move || {
                    let mut buf = RecordBuf::default();
                    for i in 0..n {
                        let v = (i * 7919 + t * 31) % 1000;
                        buf.push(
                            SortKey::new(v, 0, 0, i % 3),
                            &v.to_le_bytes()[..((i % 5) as usize + 1)],
                        );
                        if buf.len() >= 100 {
                            sink.send(std::mem::take(&mut buf));
                        }
                    }
                    sink.send(buf);
                });
            }
        });
        let runs = sorter.finish().unwrap();
        let chunks = runs.chunk_count() + runs.memory_chunks;
        // Chunks are unnamed temp files, so nothing is visible in the directory (nothing left if killed).
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let mut it = runs.range(0, u64::MAX).unwrap();
        let mut out = Vec::new();
        let mut v = Vec::new();
        while let Some(k) = it.next_into(&mut v).unwrap() {
            out.push((k, v.clone()));
        }
        // Ranges read the same records.
        let mut parts = Vec::new();
        let cuts = [0, 1, 250, 251, 600, 999, u64::MAX];
        for w in cuts.windows(2) {
            let mut it = runs.range(w[0], w[1]).unwrap();
            while let Some(k) = it.next_into(&mut v).unwrap() {
                assert!((w[0]..w[1]).contains(&k.tile));
                parts.push((k, v.clone()));
            }
        }
        assert!(parts == out);
        let sizes: u64 = runs.block_sizes().iter().map(|b| b.1).sum();
        assert!(sizes >= runs.bytes, "{sizes} {}", runs.bytes);
        (out, chunks)
    }

    /// Writing (sorting and compressing) makes progress even when senders on rayon's global pool are
    /// blocked on a full channel (previously the writer shared that pool and they deadlocked).
    #[test]
    fn senders_on_the_rayon_pool_do_not_deadlock() {
        use rayon::prelude::*;
        let dir = tempfile::tempdir().unwrap();
        let sorter = Sorter::with_memory(dir.path(), 64 << 10, 0).unwrap();
        let sink = sorter.sink();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            (0..20_000u64).into_par_iter().for_each(|i| {
                let mut buf = RecordBuf::default();
                for j in 0..20u64 {
                    buf.push(SortKey::new((i * 31 + j) % 5000, 0, 0, 0), &[0u8; 32]);
                }
                sink.send(buf);
            });
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(60))
            .expect("senders stuck (deadlock with the chunk writer)");
        let runs = sorter.finish().unwrap();
        assert_eq!(runs.records, 400_000);
        assert!(runs.chunk_count() > 1);
    }

    /// Chunk size counts memory actually held (slack capacity and index included).
    /// Buffers with large slack are shrunk and the index is allocated at its exact size.
    #[test]
    fn chunk_counts_the_memory_it_holds() {
        let mut chunk = Chunk::new();
        for i in 0..10u64 {
            // A buffer grown by doubling (capacity close to twice its length).
            let mut buf = RecordBuf::default();
            buf.data.reserve(64 << 10);
            for j in 0..1000u64 {
                buf.push(SortKey::new((i * 1000 + j) % 777, 0, 0, 0), &[1u8; 33]);
            }
            chunk.add(buf);
        }
        let held: usize = chunk.bufs.iter().map(RecordBuf::heap_bytes).sum();
        let data: usize = chunk.bufs.iter().map(|b| b.data.len()).sum();
        assert!(
            held <= (data + 10_000 * size_of::<Entry>()) * 9 / 8,
            "{held}"
        );
        assert_eq!(chunk.bytes, held + 10_000 * size_of::<IndexEntry>());
        chunk.sort();
        assert_eq!(chunk.index.len(), 10_000);
        assert_eq!(chunk.index.capacity(), 10_000);
        assert!(chunk.bufs.iter().all(|b| b.entries.capacity() == 0));
        assert!(chunk.index.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn sorts_in_memory_and_on_disk() {
        let (mem, c1) = run(1 << 30, 5000, 0);
        let (disk, c2) = run(1 << 20, 50_000, 0);
        assert_eq!(c1, 0);
        assert!(c2 > 1, "expected several chunks, got {c2}");
        assert_eq!(mem.len(), 20_000);
        assert_eq!(disk.len(), 200_000);
        for out in [&mem, &disk] {
            for w in out.windows(2) {
                assert!((w[0].0, &w[0].1) <= (w[1].0, &w[1].1));
            }
        }
        // Sorted chunks kept in memory (all, or the first few) read the same, and so do chunks
        // stored two or three at once.
        for keep in [u64::MAX, 3 << 20, 0] {
            for writers in [Some(1), Some(2), Some(3)] {
                let (out, c) = run_with(1 << 20, 50_000, keep, writers);
                assert!(c > 1);
                assert!(out == disk, "keep {keep}, writers {writers:?}");
            }
        }
    }

    /// Blocks copied into memory in parallel are the blocks written to files, uncompressed.
    #[test]
    fn memory_blocks_are_the_file_blocks() {
        let mut chunk = Chunk::new();
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..40 {
            let mut buf = RecordBuf::default();
            for _ in 0..500 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let value = vec![(x % 251) as u8; (x % 1500) as usize];
                buf.push(SortKey::new(x % 4096, 0, 0, x % 7), &value);
            }
            chunk.add(buf);
        }
        chunk.sort();
        let cuts = chunk.cuts();
        assert!(
            cuts.len() > 10,
            "expected many blocks, got {}",
            cuts.len() - 1
        );
        let (data, blocks) = chunk.to_memory();
        let mut expected = Vec::new();
        for (w, b) in cuts.windows(2).zip(&blocks) {
            assert_eq!(b.offset, expected.len() as u64);
            assert_eq!(b.first_tile, chunk.index[w[0]].0.tile);
            chunk.put_records(w[0], w[1], &mut expected);
            assert_eq!(b.len as u64, expected.len() as u64 - b.offset);
            assert_eq!(b.raw, b.len);
        }
        assert_eq!(blocks.len(), cuts.len() - 1);
        assert!(data == expected);
        assert_eq!(data.len(), chunk.raw_bytes());
    }

    #[test]
    fn keeps_chunks_in_memory_within_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let sorter = Sorter::with_memory(dir.path(), 1 << 20, 3 << 20).unwrap();
        let sink = sorter.sink();
        for i in 0..400u64 {
            let mut buf = RecordBuf::default();
            for j in 0..100u64 {
                buf.push(SortKey::new((i * 31 + j) % 5000, 0, 0, 0), &[7u8; 64]);
            }
            sink.send(buf);
        }
        drop(sink);
        let runs = sorter.finish().unwrap();
        assert!(runs.memory_chunks >= 1, "{}", runs.memory_chunks);
        assert!(runs.memory_bytes <= 3 << 20);
        assert!(runs.disk_bytes > 0);
        assert!(runs.chunk_count() > 0);
    }

    /// Room for sorted chunks: the available memory less the page cache reserved for the node
    /// store and a margin of an eighth of all memory (at least 1 GiB).
    #[test]
    fn room_leaves_the_reserved_cache_and_a_margin() {
        const G: u64 = 1 << 30;
        // Pass 2 of the planet on 512 GiB: 337 GiB available, the 62 GiB node store among it.
        assert_eq!(room(337 * G, 512 * G, 62 * G), 211 * G);
        assert_eq!(room(337 * G, 512 * G, 0), 273 * G);
        assert_eq!(room(3 * G, 4 * G, 0), 2 * G);
        assert_eq!(room(60 * G, 512 * G, 62 * G), 0);
    }
}
