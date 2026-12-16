//! External sort.
//!
//! Records are sorted in memory-limited batches and written to temporary files (chunks); reading
//! k-way merges the chunks. Each chunk is a file sorted by tile ID, so in the future it can be
//! split by tile ID range and read on separate machines.
//!
//! Chunk files group records into ~1 MiB blocks compressed with LZ4 (each block is
//! `[compressed length u32][LZ4 block with original size]`). Blocks are compressed in parallel.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;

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
}

impl SorterSink {
    pub fn send(&self, buf: RecordBuf) {
        if !buf.is_empty() {
            // The receiver only goes away first on error, which `finish` reports.
            let _ = self.tx.send(buf);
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

    /// Writes the sorted chunk to a file and returns the bytes written.
    fn write(&self, f: File) -> Result<u64> {
        let mut w = BufWriter::with_capacity(1 << 20, f);
        // Decide block boundaries (~BLOCK_BYTES each) first, then compress blocks in parallel.
        let mut cuts = vec![0usize];
        let mut size = 0usize;
        for (i, e) in self.index.iter().enumerate() {
            size += SortKey::BYTES + 4 + e.3 as usize;
            if size >= BLOCK_BYTES {
                cuts.push(i + 1);
                size = 0;
            }
        }
        if *cuts.last().unwrap() != self.index.len() {
            cuts.push(self.index.len());
        }
        let mut written = 0u64;
        // 64 blocks at a time, to bound the compressed blocks held at once.
        for group in cuts.windows(2).collect::<Vec<_>>().chunks(64) {
            let blocks: Vec<Vec<u8>> = group
                .par_iter()
                .map(|w| {
                    let mut raw = Vec::with_capacity(BLOCK_BYTES + 4096);
                    for e in &self.index[w[0]..w[1]] {
                        raw.extend_from_slice(&e.0.to_bytes());
                        let v = self.value(e);
                        raw.extend_from_slice(&(v.len() as u32).to_le_bytes());
                        raw.extend_from_slice(v);
                    }
                    lz4_flex::block::compress_prepend_size(&raw)
                })
                .collect();
            for b in blocks {
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(&b)?;
                written += 4 + b.len() as u64;
            }
        }
        w.flush()?;
        Ok(written)
    }
}

/// Uncompressed size of a chunk file block.
const BLOCK_BYTES: usize = 1 << 20;

/// Result of writing all sorted chunks.
pub struct SortedRuns {
    /// Chunk files. They are unnamed temporary files, so the OS removes them however the process
    /// ends (even Ctrl-C or kill).
    chunk_files: Vec<File>,
    in_memory: Option<Chunk>,
    pub records: u64,
    pub bytes: u64,
    /// Bytes written to temporary files (compressed).
    pub disk_bytes: u64,
}

/// External sorter. Send records via `sink()` and complete the sort with `finish()`.
pub struct Sorter {
    tx: Option<SyncSender<RecordBuf>>,
    handle: Option<JoinHandle<Result<SortedRuns>>>,
}

impl Sorter {
    /// `memory_limit` is the maximum size in bytes of one in-memory chunk.
    /// Two chunks can be in memory at once: the one being written and the one being filled.
    pub fn new(tmp_dir: &Path, memory_limit: usize) -> Result<Self> {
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
            .spawn(move || collect(rx, dir, memory_limit.max(4 << 10)))?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    pub fn sink(&self) -> SorterSink {
        SorterSink {
            tx: self.tx.clone().expect("sorter is finished"),
        }
    }

    /// Call after all sinks are dropped.
    pub fn finish(mut self) -> Result<SortedRuns> {
        drop(self.tx.take());
        self.handle
            .take()
            .unwrap()
            .join()
            .map_err(|_| anyhow::anyhow!("sorter thread panicked"))?
    }
}

/// Approximate sender buffer size (pipeline's FLUSH_BYTES plus the features pending a send).
const SENDER_BUF_BYTES: usize = 5 << 20;

/// Number of buffers that may queue: about 1/4 of a chunk (4 to 256).
fn queue_len(memory_limit: usize) -> usize {
    (memory_limit / 4 / SENDER_BUF_BYTES).clamp(4, 256)
}

fn collect(rx: Receiver<RecordBuf>, dir: PathBuf, memory_limit: usize) -> Result<SortedRuns> {
    let mut chunk = Chunk::new();
    let mut files = Vec::new();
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
    // Sort and write chunks on another thread, overlapping with receiving.
    let mut writer: Option<JoinHandle<Result<u64>>> = None;
    for buf in rx {
        records += buf.len() as u64;
        bytes += buf.data.len() as u64;
        chunk.add(buf);
        if chunk.bytes >= memory_limit {
            if let Some(w) = writer.take() {
                disk_bytes += w
                    .join()
                    .map_err(|_| anyhow::anyhow!("chunk writer panicked"))??;
            }
            let file = chunk_file(&dir)?;
            let out = file.try_clone()?;
            files.push(file);
            let mut full = std::mem::replace(&mut chunk, Chunk::new());
            log::debug!("spilling chunk {} ({} records)", files.len(), full.records);
            let pool = pool.clone();
            let dir = dir.clone();
            writer = Some(std::thread::spawn(move || {
                pool.install(|| {
                    full.sort();
                    full.write(out).with_context(|| chunk_write_context(&dir))
                })
            }));
        }
    }
    if let Some(w) = writer.take() {
        disk_bytes += w
            .join()
            .map_err(|_| anyhow::anyhow!("chunk writer panicked"))??;
    }
    pool.install(|| chunk.sort());
    let in_memory = if files.is_empty() {
        Some(chunk)
    } else {
        let file = chunk_file(&dir)?;
        disk_bytes += pool
            .install(|| chunk.write(file.try_clone()?))
            .with_context(|| chunk_write_context(&dir))?;
        files.push(file);
        None
    };
    Ok(SortedRuns {
        chunk_files: files,
        in_memory,
        records,
        bytes,
        disk_bytes,
    })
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

struct ChunkReader {
    r: BufReader<File>,
    /// Decompressed block and the read position in it.
    block: Vec<u8>,
    pos: usize,
    compressed: Vec<u8>,
}

impl ChunkReader {
    fn new(f: File) -> Self {
        Self {
            r: BufReader::with_capacity(1 << 16, f),
            block: Vec::new(),
            pos: 0,
            compressed: Vec::new(),
        }
    }

    /// Reads the next block. Returns false at end of file.
    fn fill(&mut self) -> Result<bool> {
        let mut lb = [0u8; 4];
        match self.r.read_exact(&mut lb) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        self.compressed.resize(u32::from_le_bytes(lb) as usize, 0);
        self.r.read_exact(&mut self.compressed)?;
        self.block = lz4_flex::block::decompress_size_prepended(&self.compressed)
            .map_err(|e| anyhow::anyhow!("broken sort chunk: {e}"))?;
        self.pos = 0;
        Ok(true)
    }

    fn next(&mut self, value: &mut Vec<u8>) -> Result<Option<SortKey>> {
        while self.pos >= self.block.len() {
            if !self.fill()? {
                return Ok(None);
            }
        }
        let b = &self.block[self.pos..];
        anyhow::ensure!(b.len() >= SortKey::BYTES + 4, "broken sort chunk");
        let key = SortKey::from_bytes(b[..SortKey::BYTES].try_into().unwrap());
        let len =
            u32::from_le_bytes(b[SortKey::BYTES..SortKey::BYTES + 4].try_into().unwrap()) as usize;
        let start = SortKey::BYTES + 4;
        anyhow::ensure!(b.len() >= start + len, "broken sort chunk");
        value.clear();
        value.extend_from_slice(&b[start..start + len]);
        self.pos += start + len;
        Ok(Some(key))
    }
}

struct HeapItem {
    key: SortKey,
    value: Vec<u8>,
    src: usize,
}

impl PartialEq for HeapItem {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, o: &Self) -> Ordering {
        // BinaryHeap is a max-heap, so reverse the order.
        (o.key, &o.value, o.src).cmp(&(self.key, &self.value, self.src))
    }
}

/// Reads the sorted records in order.
pub struct SortedIter {
    runs: SortedRuns,
    pos: usize,
    readers: Vec<ChunkReader>,
    heap: BinaryHeap<HeapItem>,
}

impl SortedRuns {
    pub fn into_sorted_iter(self) -> Result<SortedIter> {
        let mut readers = Vec::new();
        let mut heap = BinaryHeap::new();
        for (i, file) in self.chunk_files.iter().enumerate() {
            let mut f = file.try_clone()?;
            f.seek(SeekFrom::Start(0))?;
            let mut r = ChunkReader::new(f);
            let mut value = Vec::new();
            if let Some(key) = r.next(&mut value)? {
                heap.push(HeapItem { key, value, src: i });
            }
            readers.push(r);
        }
        Ok(SortedIter {
            runs: self,
            pos: 0,
            readers,
            heap,
        })
    }

    pub fn chunk_count(&self) -> usize {
        self.chunk_files.len()
    }
}

impl SortedIter {
    /// Next record; its value is written into `value`.
    pub fn next_into(&mut self, value: &mut Vec<u8>) -> Result<Option<SortKey>> {
        if let Some(chunk) = &self.runs.in_memory {
            let Some(e) = chunk.index.get(self.pos) else {
                return Ok(None);
            };
            self.pos += 1;
            value.clear();
            value.extend_from_slice(chunk.value(e));
            return Ok(Some(e.0));
        }
        let Some(mut top) = self.heap.pop() else {
            return Ok(None);
        };
        let key = top.key;
        std::mem::swap(value, &mut top.value);
        if let Some(k) = self.readers[top.src].next(&mut top.value)? {
            top.key = k;
            self.heap.push(top);
        }
        Ok(Some(key))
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

    fn run(limit: usize, n: u64) -> (Vec<(SortKey, Vec<u8>)>, usize) {
        let dir = tempfile::tempdir().unwrap();
        let sorter = Sorter::new(dir.path(), limit).unwrap();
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
        let chunks = runs.chunk_count();
        // Chunks are unnamed temp files, so nothing is visible in the directory (nothing left if killed).
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let mut it = runs.into_sorted_iter().unwrap();
        let mut out = Vec::new();
        let mut v = Vec::new();
        while let Some(k) = it.next_into(&mut v).unwrap() {
            out.push((k, v.clone()));
        }
        (out, chunks)
    }

    /// Writing (sorting and compressing) makes progress even when senders on rayon's global pool are
    /// blocked on a full channel (previously the writer shared that pool and they deadlocked).
    #[test]
    fn senders_on_the_rayon_pool_do_not_deadlock() {
        use rayon::prelude::*;
        let dir = tempfile::tempdir().unwrap();
        let sorter = Sorter::new(dir.path(), 64 << 10).unwrap();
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
        let (mem, c1) = run(1 << 30, 5000);
        let (disk, c2) = run(1 << 20, 50_000);
        assert_eq!(c1, 0);
        assert!(c2 > 1, "expected several chunks, got {c2}");
        assert_eq!(mem.len(), 20_000);
        assert_eq!(disk.len(), 200_000);
        for out in [&mem, &disk] {
            for w in out.windows(2) {
                assert!((w[0].0, &w[0].1) <= (w[1].0, &w[1].1));
            }
        }
    }
}
