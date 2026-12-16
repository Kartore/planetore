//! Label thinning (Planetiler's `setPointLabelGridSizeAndLimit`) and rank within the grid.
//!
//! Point features go into a grid fixed in world pixel coordinates, and each cell keeps its first
//! `limit` features. Because the grid is world-fixed, points in a neighbour's buffer fall in the
//! same cells. Features are visited in sort_key order, so those drawn first (more important) win.

use crate::fasthash::HashMap;

use crate::feature::{TileFeature, Value};
use crate::geom::{EXTENT, PX, TileGeometry};
use crate::tileid::TileCoord;

/// Grid cell index of a point in the tile.
pub fn grid_cell(tile: TileCoord, p: [i32; 2], size_px: f64) -> u64 {
    let wx = tile.x as f64 * 256.0 + p[0] as f64 / PX;
    let wy = tile.y as f64 * 256.0 + p[1] as f64 / PX;
    let cx = (wx / size_px).floor() as i64 + (1 << 31);
    let cy = (wy / size_px).floor() as i64 + (1 << 31);
    ((cx as u64) << 32) | (cy as u64 & 0xffff_ffff)
}

/// Assigns grid cells to point features and drops those over `limit` per cell (0 = no limit).
/// Returns the cell of each remaining feature (`None` for non-points).
pub fn apply_label_grid(
    tile: TileCoord,
    size_px: f64,
    limit: usize,
    features: &mut Vec<TileFeature>,
) -> Vec<Option<u64>> {
    apply_label_grid_by(tile, size_px, limit, features, |_| true, |_| true)
}

/// Like [`apply_label_grid`], choosing which features enter the grid (`in_grid`) and which may be
/// dropped by the limit (`limited`). Cells are `None` for features outside the grid. The limit
/// counts every feature kept in the grid.
pub fn apply_label_grid_by(
    tile: TileCoord,
    size_px: f64,
    limit: usize,
    features: &mut Vec<TileFeature>,
    in_grid: impl Fn(&TileFeature) -> bool,
    limited: impl Fn(&TileFeature) -> bool,
) -> Vec<Option<u64>> {
    let mut counts: HashMap<u64, usize> = HashMap::default();
    let mut groups = Vec::with_capacity(features.len());
    features.retain(|f| {
        let cell = match &f.geometry {
            TileGeometry::Point(ps) if !ps.is_empty() && in_grid(f) => {
                Some(grid_cell(tile, ps[0], size_px))
            }
            _ => None,
        };
        if let Some(c) = cell {
            let n = counts.entry(c).or_default();
            if limit > 0 && *n >= limit && limited(f) {
                return false;
            }
            *n += 1;
        }
        groups.push(cell);
        true
    });
    groups
}

/// Writes the rank within each cell (from 1) to attribute `key`. Features that already have `key`
/// are only counted. Features without a cell are ranked together as one group.
pub fn rank_in_label_grid(features: &mut [TileFeature], groups: &[Option<u64>], key: &str) {
    rank_in_label_grid_from(features, groups, key, 1);
}

/// [`rank_in_label_grid`] counting from `first`.
pub fn rank_in_label_grid_from(
    features: &mut [TileFeature],
    groups: &[Option<u64>],
    key: &str,
    first: i64,
) {
    rank_in_label_grid_where(features, groups, key, first, |_| true);
}

/// [`rank_in_label_grid_from`] that ranks only features where `ranked` is true.
pub fn rank_in_label_grid_where(
    features: &mut [TileFeature],
    groups: &[Option<u64>],
    key: &str,
    first: i64,
    ranked: impl Fn(&TileFeature) -> bool,
) {
    let mut counts: HashMap<Option<u64>, i64> = HashMap::default();
    for (f, g) in features.iter_mut().zip(groups) {
        if !ranked(f) {
            continue;
        }
        let n = counts.entry(*g).or_insert(first - 1);
        *n += 1;
        if !f.attrs.iter().any(|(k, _)| k == key) {
            f.attrs.push((key.to_string(), Value::Int(*n)));
        }
    }
}

/// Whether a point lies within `buffer_px` pixels outside the tile.
pub fn inside_tile_buffer(p: [i32; 2], buffer_px: f64) -> bool {
    let b = buffer_px * PX;
    let e = EXTENT as f64;
    let (x, y) = (p[0] as f64, p[1] as f64);
    x >= -b && x <= e + b && y >= -b && y <= e + b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(id: u64, x: i32, y: i32) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: vec![],
            geometry: TileGeometry::Point(vec![[x, y]]),
        }
    }

    #[test]
    fn limit_and_rank() {
        let tile = TileCoord { z: 10, x: 5, y: 5 };
        let q = (PX * 10.0) as i32;
        let mut fs = vec![
            point(1, q, q),
            point(2, q * 2, q),
            point(3, q * 3, q),
            point(4, q * 20, q),
        ];
        let groups = apply_label_grid(tile, 128.0, 2, &mut fs);
        assert_eq!(fs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 2, 4]);
        rank_in_label_grid(&mut fs, &groups, "rank");
        let ranks: Vec<_> = fs.iter().map(|f| f.attrs[0].1.clone()).collect();
        assert_eq!(ranks, vec![Value::Int(1), Value::Int(2), Value::Int(1)]);
        assert!(inside_tile_buffer([-q, 0], 10.0));

        // ids 1-3 enter the grid; only id 2 may be dropped by the limit.
        let mut fs = vec![
            point(1, q, q),
            point(2, q * 2, q),
            point(3, q * 3, q),
            point(4, q * 4, q),
        ];
        let groups = apply_label_grid_by(tile, 128.0, 1, &mut fs, |f| f.id != 4, |f| f.id == 2);
        assert_eq!(fs.iter().map(|f| f.id).collect::<Vec<_>>(), vec![1, 3, 4]);
        assert!(groups[0].is_some() && groups[2].is_none());
        rank_in_label_grid_from(&mut fs, &groups, "rank", 11);
        let ranks: Vec<_> = fs.iter().map(|f| f.attrs[0].1.clone()).collect();
        assert_eq!(ranks, vec![Value::Int(11), Value::Int(12), Value::Int(11)]);
        assert!(!inside_tile_buffer([-q - 20, 0], 10.0));
    }
}
