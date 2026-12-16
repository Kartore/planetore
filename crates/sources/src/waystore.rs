//! Storage for the geometry of multipolygon member ways.
//!
//! Member ways found in the second pass (end node IDs and node coordinates) are appended to a temp
//! file and read back through mmap once reading finishes. Only the table of way ID and offset (16
//! bytes per way) stays in memory; on planet the member way coordinates reach several GB
//! (Planetiler also keeps them in a temp file).
//!
//! Record layout (8-byte little-endian words): node count n, first node ID, last node ID, n coords.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result};
use memmap2::Mmap;

/// Store being written (appended sequentially from one thread).
pub struct WayStoreWriter {
    out: BufWriter<File>,
    /// Way ID and offset in the file (in 8-byte words).
    index: Vec<(i64, u64)>,
    words: u64,
    nodes: u64,
}

impl WayStoreWriter {
    pub fn new(dir: &Path) -> Result<Self> {
        let f = tempfile::tempfile_in(dir).context("create a temp file for multipolygon ways")?;
        Ok(Self {
            out: BufWriter::with_capacity(1 << 20, f),
            index: Vec::new(),
            words: 0,
            nodes: 0,
        })
    }

    pub fn put(&mut self, id: i64, first: i64, last: i64, coords: &[u64]) -> Result<()> {
        self.index.push((id, self.words));
        self.out.write_all(&(coords.len() as u64).to_le_bytes())?;
        self.out.write_all(&first.to_le_bytes())?;
        self.out.write_all(&last.to_le_bytes())?;
        for c in coords {
            self.out.write_all(&c.to_le_bytes())?;
        }
        self.words += 3 + coords.len() as u64;
        self.nodes += coords.len() as u64;
        Ok(())
    }

    pub fn finish(mut self) -> Result<WayStore> {
        self.out.flush()?;
        let f = self.out.into_inner().map_err(|e| e.into_error())?;
        // An empty file cannot be mmapped.
        let map = if self.words > 0 {
            // SAFETY: anonymous temp file; nothing else writes to it.
            Some(unsafe { Mmap::map(&f) }.context("mmap multipolygon ways")?)
        } else {
            None
        };
        // Already sorted for ID-ordered PBFs; otherwise sort (first entry wins for duplicate IDs).
        if !self.index.is_sorted_by_key(|e| e.0) {
            self.index.sort_by_key(|e| e.0);
        }
        self.index.dedup_by_key(|e| e.0);
        self.index.shrink_to_fit();
        Ok(WayStore {
            map,
            index: self.index,
            words: self.words,
            nodes: self.nodes,
        })
    }
}

/// Finished store (shared across threads for lookups).
pub struct WayStore {
    map: Option<Mmap>,
    index: Vec<(i64, u64)>,
    words: u64,
    nodes: u64,
}

/// One way in the store.
pub struct StoredWayRef<'a> {
    pub first: i64,
    pub last: i64,
    coords: &'a [u8],
}

impl StoredWayRef<'_> {
    /// Node coordinates (packed with [`crate::nodestore::pack`]).
    pub fn coords(&self) -> impl ExactSizeIterator<Item = u64> + '_ {
        self.coords
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| u64::from_le_bytes(*b))
    }
}

impl WayStore {
    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Total number of nodes written.
    pub fn nodes(&self) -> u64 {
        self.nodes
    }

    /// File size in bytes.
    pub fn file_bytes(&self) -> u64 {
        self.words * 8
    }

    pub fn get(&self, id: i64) -> Option<StoredWayRef<'_>> {
        let i = self.index.binary_search_by_key(&id, |e| e.0).ok()?;
        let map = self.map.as_ref()?;
        let at = self.index[i].1 as usize * 8;
        let word =
            |k: usize| u64::from_le_bytes(map[at + k * 8..at + k * 8 + 8].try_into().unwrap());
        let n = word(0) as usize;
        Some(StoredWayRef {
            first: word(1) as i64,
            last: word(2) as i64,
            coords: &map[at + 24..at + 24 + n * 8],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_and_get_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = WayStoreWriter::new(dir.path()).unwrap();
        w.put(30, 1, 3, &[10, 20, 30]).unwrap();
        w.put(10, 5, 5, &[]).unwrap();
        w.put(20, -7, 8, &[u64::MAX, 1 << 63]).unwrap();
        w.put(20, 0, 0, &[1]).unwrap();
        let s = w.finish().unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(s.nodes(), 6);
        let get = |id| {
            s.get(id)
                .map(|w| (w.first, w.last, w.coords().collect::<Vec<_>>()))
        };
        assert_eq!(get(30), Some((1, 3, vec![10, 20, 30])));
        assert_eq!(get(10), Some((5, 5, vec![])));
        assert_eq!(get(20), Some((-7, 8, vec![u64::MAX, 1 << 63])));
        assert_eq!(get(15), None);
    }

    #[test]
    fn empty() {
        let dir = tempfile::tempdir().unwrap();
        let s = WayStoreWriter::new(dir.path()).unwrap().finish().unwrap();
        assert!(s.is_empty());
        assert!(s.get(1).is_none());
    }
}
