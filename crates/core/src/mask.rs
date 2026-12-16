//! Restricts output tiles to those touching a polygon (Planetiler's `--polygon`).
//!
//! With a Geofabrik extract boundary (`.poly`), tiles inside the bounding box but outside the
//! extract (e.g. neighbouring coastlines) are not generated.

use crate::geom::{Geometry, SliceOptions, slice_to_tiles_fill, tile_bounds};

/// Per-zoom table of tiles touching the polygon.
pub struct TileMask {
    zooms: Vec<ZoomMask>,
}

impl std::fmt::Debug for TileMask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TileMask(z0..={})", self.zooms.len() as i32 - 1)
    }
}

/// Bitset over the tiles of the polygon's bbox at one zoom.
struct ZoomMask {
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    bits: Vec<u64>,
}

impl ZoomMask {
    fn new(x0: u32, x1: u32, y0: u32, y1: u32) -> Self {
        let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
        let n = w as usize * h as usize;
        Self {
            x0,
            y0,
            w,
            h,
            bits: vec![0; n.div_ceil(64)],
        }
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        let (dx, dy) = (x.checked_sub(self.x0)?, y.checked_sub(self.y0)?);
        (dx < self.w && dy < self.h).then(|| dy as usize * self.w as usize + dx as usize)
    }

    fn set(&mut self, x: u32, y: u32) {
        if let Some(i) = self.index(x, y) {
            self.bits[i >> 6] |= 1 << (i & 63);
        }
    }

    fn get(&self, x: u32, y: u32) -> bool {
        self.index(x, y)
            .is_some_and(|i| self.bits[i >> 6] & (1 << (i & 63)) != 0)
    }
}

impl TileMask {
    /// Builds the table of tiles touching `polygon` (world coordinates) for zooms 0..=`max_zoom`.
    /// Tiles touched only by an edge are excluded.
    pub fn new(polygon: &Geometry, max_zoom: u8) -> Self {
        let Some(b) = polygon.bbox() else {
            return Self { zooms: Vec::new() };
        };
        let opts = SliceOptions {
            buffer: 0.0,
            tolerance: 0.0,
            visvalingam: false,
            outward: false,
            clip: crate::geom::ClipMode::Clip,
            min_size: 0.0,
            keep_small: None,
            bounds: None,
        };
        let zooms = (0..=max_zoom)
            .map(|z| {
                let (x0, x1, y0, y1) = tile_bounds(&b, z);
                let mut m = ZoomMask::new(x0, x1, y0, y1);
                let mut fills = Vec::new();
                slice_to_tiles_fill(
                    polygon,
                    z,
                    &opts,
                    |_| {},
                    |x, y, _| m.set(x, y),
                    Some(&mut |x0, x1, y0, y1| fills.push((x0, x1, y0, y1))),
                );
                for (x0, x1, y0, y1) in fills {
                    for y in y0..=y1 {
                        for x in x0..=x1 {
                            m.set(x, y);
                        }
                    }
                }
                m
            })
            .collect();
        Self { zooms }
    }

    /// Whether tile (x, y) at zoom z touches the polygon. Above the table's max zoom, decided by the
    /// parent tile at the max zoom.
    pub fn contains(&self, z: u8, x: u32, y: u32) -> bool {
        let Some(top) = self.zooms.len().checked_sub(1) else {
            return false;
        };
        let top = top as u8;
        if z > top {
            let s = z - top;
            return self.zooms[top as usize].get(x >> s, y >> s);
        }
        self.zooms[z as usize].get(x, y)
    }

    /// Number of tiles touching the polygon at zoom z.
    pub fn count(&self, z: u8) -> u64 {
        self.zooms
            .get(z as usize)
            .map_or(0, |m| m.bits.iter().map(|w| w.count_ones() as u64).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_keeps_tiles_the_polygon_touches() {
        // Triangle in world coordinates from the middle of z2 tile (1, 1) to near the left edge of (2, 1).
        let tri = vec![vec![vec![
            [0.30, 0.30],
            [0.55, 0.30],
            [0.30, 0.45],
            [0.30, 0.30],
        ]]];
        let m = TileMask::new(&Geometry::Polygon(tri), 4);
        assert!(m.contains(0, 0, 0));
        assert!(m.contains(2, 1, 1));
        assert!(m.contains(2, 2, 1));
        assert!(!m.contains(2, 1, 2));
        assert!(!m.contains(2, 0, 1));
        assert_eq!(m.count(2), 2);
        // z4: (0.30..0.55) * 16 = 4.8..8.8 -> x 4..8; y 4.8..7.2 -> 4..7. The bottom-right corner misses.
        assert!(m.contains(4, 4, 4));
        assert!(m.contains(4, 8, 4));
        assert!(!m.contains(4, 8, 7));
        assert!(!m.contains(4, 3, 4));
        // Zooms above the table use the parent tile.
        assert!(m.contains(6, 4 * 4, 4 * 4));
        assert!(!m.contains(6, 3 * 4, 4 * 4));
        assert!(!TileMask::new(&Geometry::Polygon(Vec::new()), 4).contains(0, 0, 0));
    }
}
