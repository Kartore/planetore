//! Node coordinate storage.
//!
//! - [`SortedTable`]: for ID-sorted PBFs. IDs and coordinates are packed into two files read through
//!   mmap, with every 256th ID kept in memory for binary search
//! - [`PackedTable`]: for ID-sorted PBFs. Blocks of 64 nodes store ID and coordinate deltas as
//!   varints (16 -> about 5 bytes per node for Hokkaido / Japan). Lookups decode whole blocks and
//!   each thread caches recent blocks (a way's nodes usually have nearby IDs)
//! - [`SparseArray`]: for unsorted PBFs. An mmapped array indexed directly by node ID (sparse file)
//!
//! Writes come sequentially from one thread; reads come from many threads after `finish`.
//!
//! [`NodeStoreKind::Auto`] starts with PackedTable and, when an ID goes backwards, moves what was
//! written so far into a SparseArray and continues there (most PBFs are ID-sorted even without
//! `Sort.Type_then_ID` in the header).

use std::cell::RefCell;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use memmap2::{Mmap, MmapMut};

/// Packs coordinates (lat/lon × 1e7) into 64 bits. The top bit is set to distinguish from "no
/// value" (0).
pub fn pack(lat_e7: i32, lon_e7: i32) -> u64 {
    let lat = (lat_e7 as i64 + 900_000_000) as u64 | 0x8000_0000;
    (lat << 32) | (lon_e7 as u32 as u64)
}

pub fn unpack(v: u64) -> (i32, i32) {
    let lat = ((v >> 32) & 0x7fff_ffff) as i64 - 900_000_000;
    (lat as i32, v as u32 as i32)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeStoreKind {
    Sorted,
    Packed,
    Sparse,
    /// Start with Packed; switch to Sparse if unsorted.
    Auto,
}

/// Node store being written.
pub enum NodeStoreWriter {
    Sorted(SortedTableWriter),
    Packed(PackedTableWriter),
    Sparse(SparseArrayWriter),
    /// Writes to PackedTable while sorted; moves to SparseArray otherwise.
    Auto(PackedTableWriter, std::path::PathBuf),
}

impl NodeStoreWriter {
    pub fn new(kind: NodeStoreKind, dir: &Path) -> Result<Self> {
        Ok(match kind {
            NodeStoreKind::Sorted => NodeStoreWriter::Sorted(SortedTableWriter::new(dir)?),
            NodeStoreKind::Packed => NodeStoreWriter::Packed(PackedTableWriter::new(dir)?),
            NodeStoreKind::Sparse => NodeStoreWriter::Sparse(SparseArrayWriter::new(dir)?),
            NodeStoreKind::Auto => {
                NodeStoreWriter::Auto(PackedTableWriter::new(dir)?, dir.to_path_buf())
            }
        })
    }

    pub fn put(&mut self, id: i64, packed: u64) -> Result<()> {
        match self {
            NodeStoreWriter::Sorted(w) => w.put(id, packed),
            NodeStoreWriter::Packed(w) => w.put(id, packed),
            NodeStoreWriter::Sparse(w) => w.put(id, packed),
            NodeStoreWriter::Auto(w, _) if w.in_order(id) => w.put(id, packed),
            NodeStoreWriter::Auto(w, dir) => {
                log::warn!(
                    "node {id} comes after node {}: the PBF is not sorted; switching to the sparse node store",
                    w.last.map_or(0, |l| l.0)
                );
                let sparse = SparseArrayWriter::new(dir)?;
                let NodeStoreWriter::Auto(w, _) =
                    std::mem::replace(self, NodeStoreWriter::Sparse(sparse))
                else {
                    unreachable!()
                };
                let table = w.finish()?;
                let NodeStoreWriter::Sparse(sparse) = self else {
                    unreachable!()
                };
                for (i, p) in table.iter() {
                    sparse.put(i, p)?;
                }
                sparse.put(id, packed)
            }
        }
    }

    /// Writes nodes encoded beforehand with [`PackedRun::encode`] (in parallel, off the writer
    /// thread). Stores other than the packed table decode them again.
    pub fn put_run(&mut self, run: &PackedRun) -> Result<()> {
        match self {
            NodeStoreWriter::Packed(w) | NodeStoreWriter::Auto(w, _) if w.in_order(run.first) => {
                w.put_run(run)
            }
            // Out of order (an error, or the switch to the sparse array) or another store.
            _ => run.nodes().try_for_each(|(id, p)| self.put(id, p)),
        }
    }

    pub fn finish(self) -> Result<NodeStore> {
        Ok(match self {
            NodeStoreWriter::Sorted(w) => NodeStore::Sorted(w.finish()?),
            NodeStoreWriter::Packed(w) | NodeStoreWriter::Auto(w, _) => {
                NodeStore::Packed(w.finish()?)
            }
            NodeStoreWriter::Sparse(w) => NodeStore::Sparse(w.finish()?),
        })
    }
}

/// Finished node store.
pub enum NodeStore {
    Sorted(SortedTable),
    Packed(PackedTable),
    Sparse(SparseArray),
}

impl NodeStore {
    /// Packed coordinates.
    pub fn get(&self, id: i64) -> Option<u64> {
        match self {
            NodeStore::Sorted(t) => t.get(id),
            NodeStore::Packed(t) => t.get(id),
            NodeStore::Sparse(a) => a.get(id),
        }
    }

    /// Packed coordinates of each of `ids`, appended to `out` (faster than [`Self::get`] per ID for
    /// the nodes of a way, which often share blocks).
    pub fn get_many(&self, ids: &[i64], out: &mut Vec<Option<u64>>) {
        match self {
            NodeStore::Packed(t) => t.get_many(ids, out),
            _ => out.extend(ids.iter().map(|&id| self.get(id))),
        }
    }

    pub fn kind(&self) -> NodeStoreKind {
        match self {
            NodeStore::Sorted(_) => NodeStoreKind::Sorted,
            NodeStore::Packed(_) => NodeStoreKind::Packed,
            NodeStore::Sparse(_) => NodeStoreKind::Sparse,
        }
    }

    pub fn len(&self) -> u64 {
        match self {
            NodeStore::Sorted(t) => t.len,
            NodeStore::Packed(t) => t.len,
            NodeStore::Sparse(a) => a.count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Temp file size in bytes. For the sparse array this is the file length, not just written pages.
    pub fn file_bytes(&self) -> u64 {
        match self {
            NodeStore::Sorted(t) => t.len * 16,
            NodeStore::Packed(t) => [&t.data, &t.index]
                .iter()
                .map(|m| m.as_ref().map_or(0, |m| m.len() as u64))
                .sum(),
            NodeStore::Sparse(a) => a.map.as_ref().map_or(0, |m| m.len() as u64),
        }
    }
}

const BLOCK: usize = 256;

pub struct SortedTableWriter {
    ids: BufWriter<File>,
    coords: BufWriter<File>,
    ids_file: File,
    coords_file: File,
    index: Vec<i64>,
    len: u64,
    last: Option<i64>,
}

impl SortedTableWriter {
    pub fn new(dir: &Path) -> Result<Self> {
        let ids_file = tempfile::tempfile_in(dir).context("create node id file")?;
        let coords_file = tempfile::tempfile_in(dir).context("create node coord file")?;
        Ok(Self {
            ids: BufWriter::with_capacity(1 << 20, ids_file.try_clone()?),
            coords: BufWriter::with_capacity(1 << 20, coords_file.try_clone()?),
            ids_file,
            coords_file,
            index: Vec::new(),
            len: 0,
            last: None,
        })
    }

    /// Whether writing `id` next keeps ID order.
    pub fn in_order(&self, id: i64) -> bool {
        self.last.is_none_or(|last| id > last)
    }

    pub fn put(&mut self, id: i64, packed: u64) -> Result<()> {
        if let Some(last) = self.last
            && id <= last
        {
            bail!(
                "node {id} comes after node {last}: the PBF is not sorted (use node_store: sparse)"
            );
        }
        self.last = Some(id);
        if (self.len as usize).is_multiple_of(BLOCK) {
            self.index.push(id);
        }
        self.ids.write_all(&id.to_le_bytes())?;
        self.coords.write_all(&packed.to_le_bytes())?;
        self.len += 1;
        Ok(())
    }

    pub fn finish(mut self) -> Result<SortedTable> {
        self.ids.flush()?;
        self.coords.flush()?;
        drop(self.ids);
        drop(self.coords);
        let map = |f: &File| -> Result<Option<Mmap>> {
            if f.metadata()?.len() == 0 {
                return Ok(None);
            }
            // SAFETY: the temp file is owned by this process only and no longer written.
            Ok(Some(unsafe { Mmap::map(f)? }))
        };
        Ok(SortedTable {
            ids: map(&self.ids_file)?,
            coords: map(&self.coords_file)?,
            index: self.index,
            len: self.len,
        })
    }
}

pub struct SortedTable {
    ids: Option<Mmap>,
    coords: Option<Mmap>,
    index: Vec<i64>,
    len: u64,
}

fn read_u64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap())
}

impl SortedTable {
    /// All `(ID, packed coords)` in ID order.
    pub fn iter(&self) -> impl Iterator<Item = (i64, u64)> + '_ {
        let n = if self.ids.is_some() {
            self.len as usize
        } else {
            0
        };
        (0..n).map(|i| {
            (
                read_u64(self.ids.as_ref().unwrap(), i) as i64,
                read_u64(self.coords.as_ref().unwrap(), i),
            )
        })
    }

    pub fn get(&self, id: i64) -> Option<u64> {
        let (ids, coords) = (self.ids.as_ref()?, self.coords.as_ref()?);
        let block = self.index.partition_point(|&x| x <= id).checked_sub(1)?;
        let start = block * BLOCK;
        let end = (start + BLOCK).min(self.len as usize);
        let (mut lo, mut hi) = (start, end);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let v = read_u64(ids, mid) as i64;
            match v.cmp(&id) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Some(read_u64(coords, mid)),
            }
        }
        None
    }
}

/// Nodes per [`PackedTable`] block.
const PACKED_BLOCK: usize = 64;

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(b: &[u8], pos: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let byte = b[*pos];
        *pos += 1;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte < 0x80 {
            return v;
        }
        shift += 7;
    }
}

fn zz(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzz(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

/// Nodes of one PBF block encoded as [`PackedTable`] blocks, so that encoding runs in parallel and
/// the writer only appends.
pub struct PackedRun {
    first: i64,
    /// Last node's ID and coordinates.
    last: (i64, i32, i32),
    count: u64,
    data: Vec<u8>,
    /// Block start ID and data offset within `data`.
    index: Vec<(i64, u64)>,
}

impl PackedRun {
    /// `None` unless the IDs strictly increase.
    pub fn encode(nodes: &[(i64, u64)]) -> Option<Self> {
        let &(first, _) = nodes.first()?;
        let mut data = Vec::with_capacity(nodes.len() * 6);
        let mut index = Vec::with_capacity(nodes.len().div_ceil(PACKED_BLOCK));
        let mut last = (first, 0, 0);
        for (i, &(id, packed)) in nodes.iter().enumerate() {
            let (lat, lon) = unpack(packed);
            if i % PACKED_BLOCK == 0 {
                if i > 0 && id <= last.0 {
                    return None;
                }
                index.push((id, data.len() as u64));
                put_varint(&mut data, zz(lat as i64));
                put_varint(&mut data, zz(lon as i64));
            } else {
                let (prev, plat, plon) = last;
                if id <= prev {
                    return None;
                }
                put_varint(&mut data, (id - prev - 1) as u64);
                put_varint(&mut data, zz(lat as i64 - plat as i64));
                put_varint(&mut data, zz(lon as i64 - plon as i64));
            }
            last = (id, lat, lon);
        }
        Some(Self {
            first,
            last,
            count: nodes.len() as u64,
            data,
            index,
        })
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The nodes again, as `(ID, packed coordinates)`.
    pub fn nodes(&self) -> impl Iterator<Item = (i64, u64)> + '_ {
        let mut pos = 0;
        let (mut id, mut lat, mut lon) = (0i64, 0i64, 0i64);
        let mut block = 0;
        (0..self.count).map(move |_| {
            if block < self.index.len() && pos as u64 == self.index[block].1 {
                id = self.index[block].0;
                lat = unzz(get_varint(&self.data, &mut pos));
                lon = unzz(get_varint(&self.data, &mut pos));
                block += 1;
            } else {
                id += get_varint(&self.data, &mut pos) as i64 + 1;
                lat += unzz(get_varint(&self.data, &mut pos));
                lon += unzz(get_varint(&self.data, &mut pos));
            }
            (id, pack(lat as i32, lon as i32))
        })
    }
}

/// Writes a [`PackedTable`]. Block start IDs and data offsets are kept in memory. Block layout:
/// first node's lat/lon (zigzag), then per node ID delta − 1 and lat/lon deltas (zigzag).
pub struct PackedTableWriter {
    data: BufWriter<File>,
    file: File,
    /// Block start ID and data offset, interleaved (written to a file in `finish` and read through
    /// mmap).
    index: BufWriter<File>,
    index_file: File,
    buf: Vec<u8>,
    offset: u64,
    len: u64,
    /// Nodes in the current block (a block ends after [`PACKED_BLOCK`] nodes or a run).
    in_block: usize,
    last: Option<(i64, i32, i32)>,
}

impl PackedTableWriter {
    pub fn new(dir: &Path) -> Result<Self> {
        let file = tempfile::tempfile_in(dir).context("create node file")?;
        let index_file = tempfile::tempfile_in(dir).context("create node index file")?;
        Ok(Self {
            data: BufWriter::with_capacity(1 << 20, file.try_clone()?),
            file,
            index: BufWriter::with_capacity(1 << 20, index_file.try_clone()?),
            index_file,
            buf: Vec::with_capacity(1 << 16),
            offset: 0,
            len: 0,
            in_block: 0,
            last: None,
        })
    }

    pub fn in_order(&self, id: i64) -> bool {
        self.last.is_none_or(|(last, _, _)| id > last)
    }

    pub fn put(&mut self, id: i64, packed: u64) -> Result<()> {
        if !self.in_order(id) {
            bail!(
                "node {id} comes after node {}: the PBF is not sorted (use node_store: sparse)",
                self.last.unwrap().0
            );
        }
        let (lat, lon) = unpack(packed);
        let before = self.buf.len();
        if self.in_block == 0 || self.in_block == PACKED_BLOCK {
            self.index.write_all(&id.to_le_bytes())?;
            self.index.write_all(&self.offset.to_le_bytes())?;
            put_varint(&mut self.buf, zz(lat as i64));
            put_varint(&mut self.buf, zz(lon as i64));
            self.in_block = 0;
        } else {
            let (last, plat, plon) = self.last.unwrap();
            put_varint(&mut self.buf, (id - last - 1) as u64);
            put_varint(&mut self.buf, zz(lat as i64 - plat as i64));
            put_varint(&mut self.buf, zz(lon as i64 - plon as i64));
        }
        self.offset += (self.buf.len() - before) as u64;
        if self.buf.len() >= 1 << 16 {
            self.data.write_all(&self.buf)?;
            self.buf.clear();
        }
        self.last = Some((id, lat, lon));
        self.len += 1;
        self.in_block += 1;
        Ok(())
    }

    /// Appends a run (which must come after every node written so far).
    fn put_run(&mut self, run: &PackedRun) -> Result<()> {
        for &(id, offset) in &run.index {
            self.index.write_all(&id.to_le_bytes())?;
            self.index
                .write_all(&(self.offset + offset).to_le_bytes())?;
        }
        self.data.write_all(&self.buf)?;
        self.buf.clear();
        self.data.write_all(&run.data)?;
        self.offset += run.data.len() as u64;
        self.len += run.count;
        // The next node starts a block.
        self.in_block = 0;
        self.last = Some(run.last);
        Ok(())
    }

    pub fn finish(self) -> Result<PackedTable> {
        let PackedTableWriter {
            mut data,
            file,
            mut index,
            index_file,
            buf,
            len,
            ..
        } = self;
        data.write_all(&buf)?;
        data.flush()?;
        drop(data);
        index.flush()?;
        drop(index);
        let map = |f: &File| -> Result<Option<Mmap>> {
            if f.metadata()?.len() == 0 {
                return Ok(None);
            }
            // SAFETY: the temp file is owned by this process only and no longer written.
            Ok(Some(unsafe { Mmap::map(f)? }))
        };
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut table = PackedTable {
            data: map(&file)?,
            index: map(&index_file)?,
            dir: Vec::new(),
            len,
            serial: NEXT.fetch_add(1, Ordering::Relaxed),
        };
        table.dir = table.directory();
        Ok(table)
    }
}

pub struct PackedTable {
    data: Option<Mmap>,
    /// Per block, (start ID, data offset) as 8-byte words.
    index: Option<Mmap>,
    /// Per range of 2^[`DIR_SHIFT`] IDs, the number of blocks starting before it, so that a lookup
    /// searches only the blocks of its range (the index is too large to stay in cache).
    dir: Vec<u32>,
    len: u64,
    /// Identifies which table a thread's cached decoded blocks belong to.
    serial: u64,
}

/// Decoded block. Decoding stops at the requested ID and resumes from there when needed (a way
/// usually touches one or two nodes per block, so decoding whole blocks is wasteful).
#[derive(Default)]
struct DecodedBlock {
    serial: u64,
    block: usize,
    ids: Vec<i64>,
    coords: Vec<u64>,
    /// Where the block's data ends.
    end: usize,
    /// Offset of the remaining data and the last decoded coordinates (base for the next deltas).
    pos: usize,
    lat: i64,
    lon: i64,
}

/// Decoded blocks cached per thread (slot chosen by block number). Way lookups are scattered, so
/// keep many (about 1 KiB per used slot). Kyushu OMT: 64 -> 8192 slots cut pass 2 from 8.4 s to
/// about 7.2 s (peak RSS about +50 MiB).
const DECODED_SLOTS: usize = 8192;

thread_local! {
    static DECODED: RefCell<Vec<DecodedBlock>> = RefCell::new(
        (0..DECODED_SLOTS).map(|_| DecodedBlock::default()).collect(),
    );
}

/// IDs per [`PackedTable`] directory entry (Japan has about 25 blocks in each, the planet about
/// 250).
const DIR_SHIFT: u32 = 16;

impl PackedTable {
    fn directory(&self) -> Vec<u32> {
        let blocks = self.blocks();
        if blocks == 0 || blocks > u32::MAX as usize {
            return Vec::new();
        }
        let last = self.first_id(blocks - 1);
        if self.first_id(0) < 0 || last >> DIR_SHIFT > 1 << 28 {
            return Vec::new();
        }
        let ranges = (last >> DIR_SHIFT) as usize + 1;
        let mut dir = Vec::with_capacity(ranges + 1);
        let mut b = 0;
        for k in 0..=ranges {
            while b < blocks && self.first_id(b) < (k as i64) << DIR_SHIFT {
                b += 1;
            }
            dir.push(b as u32);
        }
        dir
    }

    /// The last block whose start ID is <= `id`.
    fn find_block(&self, id: i64) -> Option<usize> {
        let (mut lo, mut hi) = (0, self.blocks());
        if id >= 0 && !self.dir.is_empty() {
            let k = (id >> DIR_SHIFT) as usize;
            if k + 1 < self.dir.len() {
                (lo, hi) = (self.dir[k] as usize, self.dir[k + 1] as usize);
            } else {
                lo = *self.dir.last().unwrap() as usize;
            }
        }
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.first_id(mid) <= id {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }

    fn blocks(&self) -> usize {
        self.index.as_ref().map_or(0, |m| m.len() / 16)
    }

    fn first_id(&self, block: usize) -> i64 {
        read_u64(self.index.as_ref().unwrap(), block * 2) as i64
    }

    fn block_start(&self, block: usize) -> usize {
        read_u64(self.index.as_ref().unwrap(), block * 2 + 1) as usize
    }

    /// Where the block's data ends (blocks have up to [`PACKED_BLOCK`] nodes).
    fn block_end(&self, block: usize, data: &[u8]) -> usize {
        if block + 1 < self.blocks() {
            self.block_start(block + 1)
        } else {
            data.len()
        }
    }

    fn decode(&self, block: usize, ids: &mut Vec<i64>, coords: &mut Vec<u64>) {
        ids.clear();
        coords.clear();
        let Some(data) = &self.data else {
            return;
        };
        let mut pos = self.block_start(block);
        let end = self.block_end(block, data);
        let mut id = self.first_id(block);
        let mut lat = unzz(get_varint(data, &mut pos));
        let mut lon = unzz(get_varint(data, &mut pos));
        ids.push(id);
        coords.push(pack(lat as i32, lon as i32));
        while pos < end {
            id += get_varint(data, &mut pos) as i64 + 1;
            lat += unzz(get_varint(data, &mut pos));
            lon += unzz(get_varint(data, &mut pos));
            ids.push(id);
            coords.push(pack(lat as i32, lon as i32));
        }
    }

    /// Decodes only the first node of the block.
    fn start(&self, block: usize, d: &mut DecodedBlock) {
        d.ids.clear();
        d.coords.clear();
        d.block = block;
        d.serial = self.serial;
        let Some(data) = &self.data else {
            d.end = 0;
            return;
        };
        d.end = self.block_end(block, data);
        d.pos = self.block_start(block);
        d.lat = unzz(get_varint(data, &mut d.pos));
        d.lon = unzz(get_varint(data, &mut d.pos));
        d.ids.push(self.first_id(block));
        d.coords.push(pack(d.lat as i32, d.lon as i32));
    }

    /// Advances decoding until reaching a node with ID >= `id` or the end of the block.
    fn advance(&self, d: &mut DecodedBlock, id: i64) {
        let Some(data) = &self.data else {
            return;
        };
        let Some(&(mut last)) = d.ids.last() else {
            return;
        };
        while last < id && d.pos < d.end {
            last += get_varint(data, &mut d.pos) as i64 + 1;
            d.lat += unzz(get_varint(data, &mut d.pos));
            d.lon += unzz(get_varint(data, &mut d.pos));
            d.ids.push(last);
            d.coords.push(pack(d.lat as i32, d.lon as i32));
        }
    }

    /// All `(ID, packed coords)` in ID order.
    pub fn iter(&self) -> impl Iterator<Item = (i64, u64)> + '_ {
        (0..self.blocks()).flat_map(|b| {
            let (mut ids, mut coords) = (Vec::new(), Vec::new());
            self.decode(b, &mut ids, &mut coords);
            ids.into_iter().zip(coords)
        })
    }

    pub fn get(&self, id: i64) -> Option<u64> {
        let block = self.find_block(id)?;
        DECODED.with_borrow_mut(|slots| self.get_in(slots, block, id))
    }

    /// Like [`Self::get`] per ID; consecutive IDs in one block skip the block search.
    pub fn get_many(&self, ids: &[i64], out: &mut Vec<Option<u64>>) {
        DECODED.with_borrow_mut(|slots| {
            // IDs of the current block: [lo, hi).
            let (mut lo, mut hi, mut block) = (i64::MAX, i64::MIN, 0);
            for &id in ids {
                if id < lo || id >= hi {
                    let Some(b) = self.find_block(id) else {
                        out.push(None);
                        continue;
                    };
                    block = b;
                    lo = self.first_id(b);
                    hi = if b + 1 < self.blocks() {
                        self.first_id(b + 1)
                    } else {
                        i64::MAX
                    };
                }
                out.push(self.get_in(slots, block, id));
            }
        })
    }

    fn get_in(&self, slots: &mut [DecodedBlock], block: usize, id: i64) -> Option<u64> {
        let d = &mut slots[block % DECODED_SLOTS];
        if d.serial != self.serial || d.block != block || d.ids.is_empty() {
            self.start(block, d);
        }
        if d.ids.last().is_some_and(|&last| last < id) {
            self.advance(d, id);
            // If decoding stopped at a different ID, the node does not exist.
            return (d.ids.last() == Some(&id)).then(|| *d.coords.last().unwrap());
        }
        d.ids.binary_search(&id).ok().map(|i| d.coords[i])
    }
}

const GROW: u64 = 1 << 30;

pub struct SparseArrayWriter {
    file: File,
    map: Option<MmapMut>,
    cap: u64,
    count: u64,
}

impl SparseArrayWriter {
    pub fn new(dir: &Path) -> Result<Self> {
        let file = tempfile::tempfile_in(dir).context("create sparse node file")?;
        Ok(Self {
            file,
            map: None,
            cap: 0,
            count: 0,
        })
    }

    pub fn put(&mut self, id: i64, packed: u64) -> Result<()> {
        if id < 0 {
            bail!("negative node id {id} is not supported by the sparse node store");
        }
        let need = (id as u64 + 1) * 8;
        if need > self.cap {
            let cap = need.div_ceil(GROW) * GROW;
            self.map = None;
            self.file.set_len(cap)?;
            // SAFETY: the temp file is owned by this process only.
            self.map = Some(unsafe { MmapMut::map_mut(&self.file)? });
            self.cap = cap;
        }
        let m = self.map.as_mut().unwrap();
        let i = id as usize * 8;
        m[i..i + 8].copy_from_slice(&packed.to_le_bytes());
        self.count += 1;
        Ok(())
    }

    pub fn finish(self) -> Result<SparseArray> {
        Ok(SparseArray {
            map: self.map.map(|m| m.make_read_only()).transpose()?,
            count: self.count,
        })
    }
}

pub struct SparseArray {
    map: Option<Mmap>,
    count: u64,
}

impl SparseArray {
    pub fn get(&self, id: i64) -> Option<u64> {
        let m = self.map.as_ref()?;
        if id < 0 || (id as usize + 1) * 8 > m.len() {
            return None;
        }
        let v = read_u64(m, id as usize);
        (v != 0).then_some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_roundtrip() {
        for (lat, lon) in [
            (0, 0),
            (-900_000_000, -1_800_000_000),
            (900_000_000, 1_800_000_000),
            (430_600_000, 1_413_500_000),
        ] {
            let p = pack(lat, lon);
            assert_ne!(p, 0);
            assert_eq!(unpack(p), (lat, lon));
        }
    }

    #[test]
    fn runs_and_single_nodes_mix() {
        let dir = tempfile::tempdir().unwrap();
        let node = |i: i64| {
            (
                i * 3,
                pack(
                    350_000_000 + (i as i32 % 977) * 13,
                    1_390_000_000 - i as i32,
                ),
            )
        };
        // Runs of uneven lengths (partial blocks) between single puts.
        let lens = [1usize, 63, 64, 65, 200, 7, 128, 3];
        for kind in [
            NodeStoreKind::Packed,
            NodeStoreKind::Auto,
            NodeStoreKind::Sorted,
        ] {
            let mut w = NodeStoreWriter::new(kind, dir.path()).unwrap();
            let mut i = 0i64;
            for (k, &n) in lens.iter().enumerate() {
                let nodes: Vec<(i64, u64)> = (i..i + n as i64).map(node).collect();
                i += n as i64;
                if k % 3 == 2 {
                    for &(id, p) in &nodes {
                        w.put(id, p).unwrap();
                    }
                } else {
                    let run = PackedRun::encode(&nodes).unwrap();
                    assert!(run.nodes().eq(nodes.iter().copied()));
                    w.put_run(&run).unwrap();
                }
            }
            let s = w.finish().unwrap();
            assert_eq!(s.len(), i as u64, "{kind:?}");
            for j in 0..i {
                assert_eq!(s.get(j * 3), Some(node(j).1), "{kind:?} node {j}");
                assert_eq!(s.get(j * 3 + 1), None);
            }
            assert_eq!(s.get(i * 3), None);
            assert_eq!(s.get(-1), None);
        }
        assert!(PackedRun::encode(&[(5, 1), (5, 2)]).is_none());
        assert!(PackedRun::encode(&[]).is_none());
    }

    #[test]
    fn auto_moves_runs_to_the_sparse_array() {
        let dir = tempfile::tempdir().unwrap();
        let p = |i: i64| pack(i as i32, -(i as i32));
        let mut w = NodeStoreWriter::new(NodeStoreKind::Auto, dir.path()).unwrap();
        let a: Vec<_> = (100..300).map(|i| (i, p(i))).collect();
        let b: Vec<_> = (10..50).map(|i| (i, p(i))).collect();
        w.put_run(&PackedRun::encode(&a).unwrap()).unwrap();
        w.put_run(&PackedRun::encode(&b).unwrap()).unwrap();
        let s = w.finish().unwrap();
        assert_eq!(s.kind(), NodeStoreKind::Sparse);
        for i in (10..50).chain(100..300) {
            assert_eq!(s.get(i), Some(p(i)));
        }
        let mut w = NodeStoreWriter::new(NodeStoreKind::Packed, dir.path()).unwrap();
        w.put_run(&PackedRun::encode(&a).unwrap()).unwrap();
        assert!(w.put_run(&PackedRun::encode(&b).unwrap()).is_err());
    }

    #[test]
    fn stores() {
        let dir = tempfile::tempdir().unwrap();
        // Mix of large jumps and nearby coordinates.
        let coord = |i: i64| {
            if i % 7 == 0 {
                (-900_000_000 + i as i32, 1_800_000_000 - i as i32)
            } else {
                (
                    430_000_000 + (i as i32 * 37) % 1000,
                    1_410_000_000 - i as i32,
                )
            }
        };
        for kind in [
            NodeStoreKind::Sorted,
            NodeStoreKind::Packed,
            NodeStoreKind::Sparse,
            NodeStoreKind::Auto,
        ] {
            let mut w = NodeStoreWriter::new(kind, dir.path()).unwrap();
            for i in 0..10_000i64 {
                let (lat, lon) = coord(i);
                w.put(i * 3 + 1 + (i / 1000) * 100_000, pack(lat, lon))
                    .unwrap();
            }
            let s = w.finish().unwrap();
            assert_eq!(s.len(), 10_000);
            // Look up both in order and scattered.
            for i in (0..10_000i64).chain((0..10_000i64).rev().step_by(97)) {
                let id = i * 3 + 1 + (i / 1000) * 100_000;
                assert_eq!(s.get(id).map(unpack), Some(coord(i)), "{kind:?} {id}");
                assert_eq!(s.get(id + 1), None);
            }
            assert_eq!(s.get(0), None);
            assert_eq!(s.get(1 << 40), None);
        }
    }

    #[test]
    fn auto_switches_to_sparse() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = NodeStoreWriter::new(NodeStoreKind::Auto, dir.path()).unwrap();
        for id in [3, 10, 20, 7, 15, 1] {
            w.put(id, pack(id as i32, 0)).unwrap();
        }
        let s = w.finish().unwrap();
        assert_eq!(s.kind(), NodeStoreKind::Sparse);
        assert_eq!(s.len(), 6);
        for id in [3, 10, 20, 7, 15, 1] {
            assert_eq!(s.get(id).map(unpack), Some((id as i32, 0)));
        }
        assert_eq!(s.get(4), None);
    }

    /// Mixes nearby, distant, missing and out-of-range IDs and alternates between two tables
    /// ([`PackedTable`] caches partially decoded blocks per thread).
    #[test]
    fn packed_lookups_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let ids = |seed: i64| -> Vec<i64> {
            let mut id = seed;
            (0..20_000)
                .map(|i| {
                    id += 1 + (i * 7919 + seed) % 13 + if i % 500 == 0 { 1_000_000 } else { 0 };
                    id
                })
                .collect()
        };
        let coord = |id: i64| ((id % 900_000) as i32, -(id % 1_800_000) as i32);
        let tables: Vec<(Vec<i64>, NodeStore)> = [5, 2_000_000_000]
            .into_iter()
            .map(|seed| {
                let ids = ids(seed);
                let mut w = NodeStoreWriter::new(NodeStoreKind::Packed, dir.path()).unwrap();
                for &id in &ids {
                    let (lat, lon) = coord(id);
                    w.put(id, pack(lat, lon)).unwrap();
                }
                (ids, w.finish().unwrap())
            })
            .collect();
        let mut x = 12345u64;
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let (ids, s) = &tables[(x >> 40) as usize % 2];
            let i = (x % ids.len() as u64) as usize;
            let id = match (x >> 20) % 8 {
                0 => ids[0] - 1 - (x >> 50) as i64,
                1 => ids[ids.len() - 1] + 1 + (x >> 50) as i64,
                2 => ids[i] + 1,
                _ => ids[i],
            };
            let want = ids.binary_search(&id).ok().map(|_| coord(id));
            assert_eq!(s.get(id).map(unpack), want, "{id}");
        }
        // Batches like ways: runs of consecutive IDs, jumps, missing and negative IDs.
        for (ids, s) in &tables {
            let mut x = 777u64;
            for _ in 0..2000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let i = (x % ids.len() as u64) as usize;
                let batch: Vec<i64> = (0..(x >> 50) % 40)
                    .map(|k| match (x >> (k % 40)) % 9 {
                        0 => ids[(i * 31 + k as usize * 977) % ids.len()],
                        1 => ids[i] + 1,
                        2 => -5,
                        3 => ids[ids.len() - 1] + 3,
                        _ => ids[(i + k as usize) % ids.len()],
                    })
                    .collect();
                let mut got = Vec::new();
                s.get_many(&batch, &mut got);
                let want: Vec<Option<u64>> = batch.iter().map(|&id| s.get(id)).collect();
                assert_eq!(got, want, "{batch:?}");
            }
        }
    }

    #[test]
    fn packed_is_smaller_and_iterates() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = NodeStoreWriter::new(NodeStoreKind::Packed, dir.path()).unwrap();
        for i in 0..1000i64 {
            w.put(i * 2 + 5, pack(430_000_000 + i as i32 * 50, 1_410_000_000))
                .unwrap();
        }
        let s = w.finish().unwrap();
        assert!(s.file_bytes() < 1000 * 4, "{} bytes", s.file_bytes());
        let NodeStore::Packed(t) = &s else { panic!() };
        let all: Vec<_> = t.iter().collect();
        assert_eq!(all.len(), 1000);
        assert_eq!(all[999], (2003, pack(430_049_950, 1_410_000_000)));
        // Alternating lookups on two tables from one thread do not mix up.
        let mut w = NodeStoreWriter::new(NodeStoreKind::Packed, dir.path()).unwrap();
        w.put(5, pack(1, 1)).unwrap();
        let s2 = w.finish().unwrap();
        assert_eq!(s.get(5).map(unpack), Some((430_000_000, 1_410_000_000)));
        assert_eq!(s2.get(5).map(unpack), Some((1, 1)));
        assert_eq!(s.get(5).map(unpack), Some((430_000_000, 1_410_000_000)));
    }

    #[test]
    fn unsorted_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = NodeStoreWriter::new(NodeStoreKind::Sorted, dir.path()).unwrap();
        w.put(5, pack(0, 0)).unwrap();
        assert!(w.put(3, pack(0, 0)).is_err());
    }
}
