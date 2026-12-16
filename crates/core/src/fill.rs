//! Full tiles (ocean etc.) kept out of the sort.
//!
//! While slicing, a polygon covering a whole window shows that every tile of a rectangle at this
//! zoom gets the same square ([`crate::geom`]'s `fills_window`). For planet oceans that is hundreds
//! of millions of tiles at z14 alone, so they are kept as ranges ([`FillRect`]) instead of
//! per-tile records.
//!
//! During tile assembly, per zoom, blocks of one z-8 tile (256 x 256 tiles) are walked in Hilbert
//! order, expanded back into records, and merged in the sort output's order (key, then value
//! bytes). In Hilbert order the descendants of a tile have contiguous IDs, so ordering per block
//! orders everything. Everything after assembly behaves as if the records had been sorted.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crate::mask::TileMask;
use crate::record::SortKey;
use crate::render::in_part;
use crate::tileid::{zoom_base, zxy_to_tile_id};

/// Record with identical content for every tile of `[x0, x1] x [y0, y1]` at zoom `z`.
#[derive(Debug, Clone)]
pub struct FillRect {
    pub z: u8,
    pub x0: u32,
    pub x1: u32,
    pub y0: u32,
    pub y1: u32,
    /// `order` and `id` of the [`SortKey`] (`tile` depends on each tile).
    pub order: u64,
    pub id: u64,
    pub value: Arc<Vec<u8>>,
}

impl FillRect {
    pub fn tiles(&self) -> u64 {
        (self.x1 - self.x0 + 1) as u64 * (self.y1 - self.y0 + 1) as u64
    }
}

/// log2 of the block side in tiles.
const BLOCK_SHIFT: u8 = 8;

/// Yields full-tile records in tile ID order (equal keys ordered by value bytes).
pub struct FillIter {
    /// (zoom, block tile ID) -> ranges touching the block. BTreeMap order is tile ID order.
    blocks: BTreeMap<(u8, u64), Vec<usize>>,
    rects: Vec<FillRect>,
    part: Option<(u32, u32)>,
    mask: Option<Arc<TileMask>>,
    pending: VecDeque<(SortKey, usize)>,
}

impl FillIter {
    pub fn new(rects: Vec<FillRect>, part: Option<(u32, u32)>) -> Self {
        let mut blocks: BTreeMap<(u8, u64), Vec<usize>> = BTreeMap::new();
        for (i, r) in rects.iter().enumerate() {
            let s = r.z.min(BLOCK_SHIFT);
            let bz = r.z - s;
            for bx in (r.x0 >> s)..=(r.x1 >> s) {
                for by in (r.y0 >> s)..=(r.y1 >> s) {
                    blocks
                        .entry((r.z, zxy_to_tile_id(bz, bx, by)))
                        .or_default()
                        .push(i);
                }
            }
        }
        Self {
            blocks,
            rects,
            part,
            mask: None,
            pending: VecDeque::new(),
        }
    }

    /// Restricts output to tiles in this mask (tiles touching the polygon).
    pub fn with_mask(mut self, mask: Option<Arc<TileMask>>) -> Self {
        self.mask = mask;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.pending.is_empty()
    }

    /// Number of ranges and total number of tiles they cover.
    pub fn counts(&self) -> (usize, u64) {
        (
            self.rects.len(),
            self.rects.iter().map(FillRect::tiles).sum(),
        )
    }

    fn refill(&mut self) {
        while self.pending.is_empty() {
            let Some(((z, block), list)) = self.blocks.pop_first() else {
                return;
            };
            let s = z.min(BLOCK_SHIFT);
            let (_, bx, by) = crate::tileid::tile_id_to_zxy(block);
            let (bx0, by0) = (bx << s, by << s);
            let (bx1, by1) = (bx0 + (1 << s) - 1, by0 + (1 << s) - 1);
            let mut out: Vec<(SortKey, usize)> = Vec::new();
            for i in list {
                let r = &self.rects[i];
                for x in r.x0.max(bx0)..=r.x1.min(bx1) {
                    for y in r.y0.max(by0)..=r.y1.min(by1) {
                        let id = zxy_to_tile_id(z, x, y);
                        if let Some((k, n)) = self.part
                            && !in_part(z, id, k, n)
                        {
                            continue;
                        }
                        if let Some(m) = &self.mask
                            && !m.contains(z, x, y)
                        {
                            continue;
                        }
                        out.push((
                            SortKey {
                                tile: id,
                                order: r.order,
                                id: r.id,
                            },
                            i,
                        ));
                    }
                }
            }
            debug_assert!(out.iter().all(|(k, _)| k.tile >= zoom_base(z)));
            let rects = &self.rects;
            out.sort_unstable_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| rects[a.1].value.cmp(&rects[b.1].value))
            });
            self.pending = out.into();
        }
    }

    /// Key and value of the next record, without consuming it.
    pub fn peek(&mut self) -> Option<(SortKey, &[u8])> {
        self.refill();
        let (k, i) = *self.pending.front()?;
        Some((k, self.rects[i].value.as_slice()))
    }

    /// Takes the next record, writing its value into `value`.
    pub fn next_into(&mut self, value: &mut Vec<u8>) -> Option<SortKey> {
        self.refill();
        let (k, i) = self.pending.pop_front()?;
        value.clear();
        value.extend_from_slice(&self.rects[i].value);
        Some(k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(z: u8, x0: u32, x1: u32, y0: u32, y1: u32, id: u64) -> FillRect {
        FillRect {
            z,
            x0,
            x1,
            y0,
            y1,
            order: 0,
            id,
            value: Arc::new(vec![id as u8]),
        }
    }

    fn drain(mut it: FillIter) -> Vec<SortKey> {
        let mut v = Vec::new();
        let mut out = Vec::new();
        while let Some(k) = it.next_into(&mut v) {
            out.push(k);
        }
        out
    }

    #[test]
    fn yields_every_tile_in_order() {
        // Ranges crossing blocks (4 blocks of 256 tiles at z10) and low-zoom ranges.
        let rects = vec![
            rect(10, 200, 300, 250, 260, 1),
            rect(2, 0, 3, 1, 2, 2),
            rect(10, 290, 310, 255, 256, 3),
        ];
        let want: usize = rects.iter().map(|r| r.tiles() as usize).sum();
        let keys = drain(FillIter::new(rects.clone(), None));
        assert_eq!(keys.len(), want);
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
        let mut expect: Vec<SortKey> = rects
            .iter()
            .flat_map(|r| {
                (r.x0..=r.x1).flat_map(move |x| {
                    (r.y0..=r.y1).map(move |y| SortKey {
                        tile: zxy_to_tile_id(r.z, x, y),
                        order: 0,
                        id: r.id,
                    })
                })
            })
            .collect();
        expect.sort();
        assert_eq!(keys, expect);
    }

    #[test]
    fn keeps_only_the_part() {
        let rects = vec![rect(12, 0, 4095, 1000, 1100, 1)];
        let all = drain(FillIter::new(rects.clone(), None));
        let mut parts: Vec<SortKey> = (0..3)
            .flat_map(|k| drain(FillIter::new(rects.clone(), Some((k, 3)))))
            .collect();
        parts.sort();
        assert_eq!(parts, all);
    }
}
