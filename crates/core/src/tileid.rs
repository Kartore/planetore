//! PMTiles tile IDs (position on a per-zoom Hilbert curve).
//!
//! Tile ID order is ascending zoom, then Hilbert order within a zoom. Both the external sort keys
//! and the PMTiles directory use these IDs.

/// Highest supported zoom. Tile ID and coordinate precision would allow more, but full tiles, the
/// `--polygon` table and the number of tiles per feature grow 4x per zoom, so there is a cap.
pub const MAX_ZOOM: u8 = 20;

/// z/x/y tile coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileCoord {
    pub const fn new(z: u8, x: u32, y: u32) -> Self {
        Self { z, x, y }
    }

    /// PMTiles tile ID.
    pub fn tile_id(self) -> u64 {
        zxy_to_tile_id(self.z, self.x, self.y)
    }

    pub fn from_tile_id(id: u64) -> Self {
        let (z, x, y) = tile_id_to_zxy(id);
        Self { z, x, y }
    }
}

impl std::fmt::Display for TileCoord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}/{}", self.z, self.x, self.y)
    }
}

/// Number of tiles before zoom z (= the first tile ID of zoom z).
pub fn zoom_base(z: u8) -> u64 {
    // (4^z - 1) / 3, computed in u128 so that z = 32 does not overflow.
    (((1u128 << (2 * z as u32)) - 1) / 3) as u64
}

/// Zoom of tile ID `id`: the z with zoom_base(z) <= id < zoom_base(z + 1), that is
/// 4^z <= 3·id + 1 < 4^(z+1).
pub fn zoom_of(id: u64) -> u8 {
    let v = 3 * id as u128 + 1;
    ((127 - v.leading_zeros()) / 2) as u8
}

/// Whether tile ID `id` is the first of its zoom (`zoom_base(z)` for some z): 3·id + 1 is a power
/// of 4 then.
pub fn is_zoom_start(id: u64) -> bool {
    let v = 3 * id as u128 + 1;
    v.is_power_of_two() && v.trailing_zeros().is_multiple_of(2)
}

fn rotate(n: u64, x: &mut u64, y: &mut u64, rx: u64, ry: u64) {
    if ry == 0 {
        if rx != 0 {
            *x = n - 1 - *x;
            *y = n - 1 - *y;
        }
        std::mem::swap(x, y);
    }
}

pub fn zxy_to_tile_id(z: u8, x: u32, y: u32) -> u64 {
    assert!(z <= 31, "zoom {z} is too large");
    let n = 1u64 << z;
    let (mut x, mut y) = (x as u64, y as u64);
    assert!(x < n && y < n, "tile {z}/{x}/{y} is out of range");
    let mut d = 0u64;
    let mut s = n / 2;
    while s > 0 {
        let rx = u64::from((x & s) > 0);
        let ry = u64::from((y & s) > 0);
        d += s * s * ((3 * rx) ^ ry);
        rotate(n, &mut x, &mut y, rx, ry);
        s /= 2;
    }
    zoom_base(z) + d
}

pub fn tile_id_to_zxy(id: u64) -> (u8, u32, u32) {
    let z = zoom_of(id);
    let n = 1u64 << z;
    let mut t = id - zoom_base(z);
    let (mut x, mut y) = (0u64, 0u64);
    let mut s = 1u64;
    while s < n {
        let rx = 1 & (t / 2);
        let ry = 1 & (t ^ rx);
        rotate(s, &mut x, &mut y, rx, ry);
        x += s * rx;
        y += s * ry;
        t /= 4;
        s *= 2;
    }
    (z, x as u32, y as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_starts_are_the_zoom_bases() {
        for z in 0..=31u8 {
            let b = zoom_base(z);
            assert!(is_zoom_start(b), "zoom {z}");
            assert!(!is_zoom_start(b + 1) || z == 0, "zoom {z} + 1");
            if b > 1 {
                assert!(!is_zoom_start(b - 1), "zoom {z} - 1");
            }
        }
        for z in 0..=31u8 {
            assert_eq!(zoom_of(zoom_base(z)), z);
            if z < 31 {
                assert_eq!(zoom_of(zoom_base(z + 1) - 1), z);
            }
        }
        assert_eq!(zoom_of(u64::MAX), 32);
        let starts = (0..2000u64).filter(|&id| is_zoom_start(id)).count();
        assert_eq!(starts, (0..=31).filter(|&z| zoom_base(z) < 2000).count());
    }

    #[test]
    fn known_ids() {
        // Examples from the PMTiles spec.
        assert_eq!(zxy_to_tile_id(0, 0, 0), 0);
        assert_eq!(zxy_to_tile_id(1, 0, 0), 1);
        assert_eq!(zxy_to_tile_id(1, 0, 1), 2);
        assert_eq!(zxy_to_tile_id(1, 1, 1), 3);
        assert_eq!(zxy_to_tile_id(1, 1, 0), 4);
        assert_eq!(zxy_to_tile_id(2, 0, 0), 5);
        assert_eq!(zxy_to_tile_id(12, 3423, 1763), 19078479);
    }

    #[test]
    fn roundtrip() {
        for z in 0..=8u8 {
            let n = 1u32 << z;
            let mut ids = Vec::new();
            for x in 0..n {
                for y in 0..n {
                    let id = zxy_to_tile_id(z, x, y);
                    assert_eq!(tile_id_to_zxy(id), (z, x, y));
                    ids.push(id);
                }
            }
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len() as u64, (n as u64) * (n as u64));
            assert_eq!(ids[0], zoom_base(z));
        }
        for (z, x, y) in [(14u8, 14552, 6000), (20, 931_000, 380_000), (31, 1, 2)] {
            assert_eq!(tile_id_to_zxy(zxy_to_tile_id(z, x, y)), (z, x, y));
        }
    }
}
