//! Cuts tile features into tiles per zoom and turns them into sort records.

use crate::feature::Feature;
use crate::feature::Value;
use std::cell::OnceCell;
use std::sync::Arc;

use crate::fill::FillRect;
use crate::geom::{
    GeometryType, PX, SimplifyCache, SliceOptions, fill_square, slice_to_tiles_cached, tile_bounds,
};
use crate::mask::TileMask;
use crate::record::{SortKey, encode_attrs, encode_attrs_len, encode_geometry, encode_patch_tag};
use crate::sorter::RecordBuf;
use crate::tileid::{zoom_base, zxy_to_tile_id};

fn overlaps(a: &[f64; 4], b: &[f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

/// For `(z, v)` pairs, the `v` of the first entry whose zoom is >= `z`.
fn threshold(t: &[(u8, f64)], z: u8) -> Option<f64> {
    t.iter().find(|(tz, _)| z <= *tz).map(|(_, v)| *v)
}

#[derive(Debug, Clone)]
pub struct Renderer {
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// Extent of tiles to emit (world coordinates).
    pub bounds: Option<[f64; 4]>,
    /// `(k, n)`: emit only part `k` (0-based) of `n` parts.
    pub part: Option<(u32, u32)>,
    /// Restricts output to tiles in this table (those covered by a polygon).
    pub mask: Option<Arc<TileMask>>,
    /// If set, adds the number of lines/polygons dropped as too small (per feature and zoom).
    pub small_dropped: Option<Arc<std::sync::atomic::AtomicU64>>,
}

/// Zoom that sets the block size for distributing tiles to parts: each zoom's tiles are split
/// into blocks the size of one tile at this zoom (about 40 km square at z10).
const PART_BLOCK_ZOOM: u8 = 10;

/// Whether tile `id` (zoom `z`) falls in part `k` (0-based) of `n`.
///
/// Tiles of each zoom are split into Hilbert-ordered blocks dealt to parts round-robin, so each
/// part is a set of tile ID ranges mixing all regions and dense areas are not concentrated in one.
pub fn in_part(z: u8, id: u64, k: u32, n: u32) -> bool {
    let block = 1u64 << (2 * z.saturating_sub(PART_BLOCK_ZOOM) as u32);
    ((id - zoom_base(z)) / block) % n as u64 == k as u64
}

/// Per-worker scratch buffers reused while rendering features.
pub struct RenderScratch {
    simplify: SimplifyCache,
    attrs: Vec<u8>,
}

impl Default for RenderScratch {
    fn default() -> Self {
        Self {
            simplify: SimplifyCache::new(),
            attrs: Vec::new(),
        }
    }
}

impl RenderScratch {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Renderer {
    /// Union of the zoom-`z` tiles touching `bounds`, plus the buffer (world coordinates).
    pub fn reach(&self, z: u8, buffer_px: f64) -> Option<[f64; 4]> {
        let r = self.bounds?;
        let n = (1u64 << z) as f64;
        let (x0, x1, y0, y1) = tile_bounds(&r, z);
        let m = buffer_px / 256.0;
        Some([
            (x0 as f64 - m) / n,
            (y0 as f64 - m) / n,
            (x1 as f64 + 1.0 + m) / n,
            (y1 as f64 + 1.0 + m) / n,
        ])
    }

    /// Whether a feature with bbox `b` (world coordinates) reaches an in-range tile at any zoom.
    pub fn reaches(&self, f: &Feature, b: &[f64; 4]) -> bool {
        let z = f.min_zoom.max(self.min_zoom);
        if z > f.max_zoom.min(self.max_zoom) {
            return false;
        }
        self.reach(z, f.buffer_px).is_none_or(|r| overlaps(b, &r))
    }

    /// Appends the feature's records to `buf` and returns how many were added.
    pub fn render(&self, f: &Feature, buf: &mut RecordBuf) -> usize {
        self.render_fill(f, buf, None)
    }

    /// Same as [`Self::render`], but when `fills` is given, fully covered polygon tiles are added
    /// to `fills` as ranges ([`FillRect`]) instead of records (not counted in the return value).
    pub fn render_fill(
        &self,
        f: &Feature,
        buf: &mut RecordBuf,
        fills: Option<&mut Vec<FillRect>>,
    ) -> usize {
        self.render_tagged(f, buf, fills, 0)
    }

    /// Same as [`Self::render_fill`], ending each record with the patch tag `tag`
    /// ([`crate::record::encode_patch_tag`]).
    pub fn render_tagged(
        &self,
        f: &Feature,
        buf: &mut RecordBuf,
        fills: Option<&mut Vec<FillRect>>,
        tag: u64,
    ) -> usize {
        self.render_tagged_with_bbox(f, buf, fills, tag, None)
    }

    /// Like [`Self::render_tagged`], taking the feature's bbox if the caller already computed it.
    pub fn render_tagged_with_bbox(
        &self,
        f: &Feature,
        buf: &mut RecordBuf,
        fills: Option<&mut Vec<FillRect>>,
        tag: u64,
        bbox: Option<[f64; 4]>,
    ) -> usize {
        self.render_tagged_with_bbox_inner(f, buf, fills, tag, bbox, None)
    }

    /// Like [`Self::render_tagged_with_bbox`], reusing per-worker scratch buffers across features.
    pub fn render_tagged_with_bbox_scratch(
        &self,
        f: &Feature,
        buf: &mut RecordBuf,
        fills: Option<&mut Vec<FillRect>>,
        tag: u64,
        bbox: Option<[f64; 4]>,
        scratch: &mut RenderScratch,
    ) -> usize {
        self.render_tagged_with_bbox_inner(f, buf, fills, tag, bbox, Some(scratch))
    }

    fn render_tagged_with_bbox_inner(
        &self,
        f: &Feature,
        buf: &mut RecordBuf,
        mut fills: Option<&mut Vec<FillRect>>,
        tag: u64,
        bbox: Option<[f64; 4]>,
        scratch: Option<&mut RenderScratch>,
    ) -> usize {
        let lo = f.min_zoom.max(self.min_zoom);
        let hi = f.max_zoom.min(self.max_zoom);
        let mut count = 0;
        let mut local_attrs = Vec::new();
        let (attrs_buf, mut cache) = match scratch {
            Some(s) => (&mut s.attrs, Some(&mut s.simplify)),
            None => (&mut local_attrs, None),
        };
        attrs_buf.clear();
        let mut attrs_zoom = None;
        let bbox = self.bounds.and(bbox.or_else(|| f.geometry.bbox()));
        let geometry_type = f.geometry.geometry_type();
        let is_point = geometry_type == GeometryType::Point;
        // Reuse simplification across zooms only with 3+ zooms; otherwise it is slower because it
        // checks every point instead of stopping at the tolerance.
        let use_cache = hi >= lo.saturating_add(2);
        if use_cache && let Some(c) = cache.as_deref_mut() {
            c.reset();
        }
        let mut small_total = 0;
        for z in lo..=hi {
            // In-range tiles shrink with zoom, so once outside, higher zooms are outside too.
            if let (Some(b), Some(r)) = (&bbox, self.reach(z, f.buffer_px))
                && !overlaps(b, &r)
            {
                break;
            }
            let n_attrs = f.attrs.iter().filter(|a| a.min_zoom <= z).count();
            if attrs_zoom != Some(n_attrs) {
                attrs_buf.clear();
                let it = f.attrs.iter().filter(|a| a.min_zoom <= z);
                encode_attrs_len(attrs_buf, n_attrs, it.map(|a| (a.key.as_str(), &a.value)));
                attrs_zoom = Some(n_attrs);
            }
            let at_max = z == self.max_zoom;
            let opts = SliceOptions {
                buffer: f.buffer_px * PX,
                // Shared-border polygons and shared-node lines are simplified at the tile stage.
                tolerance: if (f.shared_borders && geometry_type == GeometryType::Polygon)
                    || (f.shared_nodes && geometry_type == GeometryType::Line)
                {
                    0.0
                } else if let Some(px) = threshold(&f.tolerance_thresholds, z) {
                    px
                } else if at_max {
                    f.tolerance_px_at_max_zoom
                } else {
                    f.tolerance_px
                } * PX,
                visvalingam: f.visvalingam,
                outward: f.outward_only,
                clip: f.clip,
                min_size: if is_point {
                    0.0
                } else if let Some(px) = threshold(&f.min_pixel_size_thresholds, z) {
                    px * PX
                } else if at_max {
                    f.min_pixel_size / 16.0 * PX
                } else {
                    f.min_pixel_size * PX
                },
                bounds: self.bounds,
                keep_small: f.keep_small.then_some(f.id),
            };
            // A point-count attribute is only known after simplification; re-encode then.
            let num_points = std::cell::Cell::new(None);
            let attrs_n: OnceCell<Vec<u8>> = OnceCell::new();
            let value = |out: &mut Vec<u8>, g: &crate::geom::TileGeometry| {
                let attrs: &[u8] = match (&f.num_points_attr, num_points.get()) {
                    (Some(key), Some(n)) => attrs_n
                        .get_or_init(|| {
                            let v = Value::Int(n as i64);
                            let mut list: Vec<(&str, &Value)> = f
                                .attrs
                                .iter()
                                .filter(|a| a.min_zoom <= z && a.key != *key)
                                .map(|a| (a.key.as_str(), &a.value))
                                .collect();
                            list.push((key.as_str(), &v));
                            let mut out = Vec::new();
                            encode_attrs(&mut out, list.into_iter());
                            out
                        })
                        .as_slice(),
                    _ => attrs_buf.as_slice(),
                };
                out.extend_from_slice(attrs);
                encode_geometry(out, g);
                encode_patch_tag(out, tag);
            };
            let use_fill = fills.is_some();
            let mut fill_value: Option<Arc<Vec<u8>>> = None;
            let mut on_fill = |x0: u32, x1: u32, y0: u32, y1: u32| {
                let v = fill_value
                    .get_or_insert_with(|| {
                        let mut out = Vec::new();
                        value(&mut out, &fill_square(opts.buffer));
                        Arc::new(out)
                    })
                    .clone();
                let key = SortKey::new(0, f.layer, f.sort_key, f.id);
                if let Some(fills) = fills.as_deref_mut() {
                    fills.push(FillRect {
                        z,
                        x0,
                        x1,
                        y0,
                        y1,
                        order: key.order,
                        id: key.id,
                        value: v,
                    });
                }
            };
            let small = slice_to_tiles_cached(
                &f.geometry,
                z,
                &opts,
                |n| num_points.set(Some(n)),
                |x, y, g| {
                    let id = zxy_to_tile_id(z, x, y);
                    if let Some((k, n)) = self.part
                        && !in_part(z, id, k, n)
                    {
                        return;
                    }
                    if let Some(m) = &self.mask
                        && !m.contains(z, x, y)
                    {
                        return;
                    }
                    let key = SortKey::new(id, f.layer, f.sort_key, f.id);
                    buf.push_with(key, |out| value(out, &g));
                    count += 1;
                },
                if use_fill { Some(&mut on_fill) } else { None },
                if use_cache {
                    cache.as_deref_mut()
                } else {
                    None
                },
            );
            small_total += small;
        }
        if small_total > 0
            && let Some(c) = &self.small_dropped
        {
            c.fetch_add(small_total as u64, std::sync::atomic::Ordering::Relaxed);
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fill::FillIter;
    use crate::geom::{Geometry, lonlat_to_world};

    /// Holding fully covered tiles as ranges yields the same records as per-tile records.
    #[test]
    fn fill_rects_expand_to_the_same_records() {
        let ring: Vec<_> = [
            (128.0, 28.0),
            (150.0, 30.0),
            (149.0, 46.0),
            (131.0, 44.0),
            (128.0, 28.0),
        ]
        .iter()
        .map(|&(lon, lat)| lonlat_to_world(lon, lat))
        .collect();
        let mut f =
            Feature::new(3, 42, Geometry::Polygon(vec![vec![ring]])).with_attr("class", "ocean");
        f.min_zoom = 0;
        f.max_zoom = 9;
        f.num_points_attr = Some("n".into());
        for part in [None, Some((1, 3))] {
            let r = Renderer {
                min_zoom: 0,
                max_zoom: 9,
                bounds: None,
                part,
                mask: None,
                small_dropped: None,
            };
            let mut whole = RecordBuf::default();
            let n_whole = r.render(&f, &mut whole);
            let mut buf = RecordBuf::default();
            let mut fills = Vec::new();
            let n = r.render_fill(&f, &mut buf, Some(&mut fills));
            assert!(!fills.is_empty(), "no fill rectangles");
            assert!(n < n_whole);
            let mut a: Vec<(SortKey, Vec<u8>)> =
                whole.iter().map(|(k, v)| (k, v.to_vec())).collect();
            let mut b: Vec<(SortKey, Vec<u8>)> = buf.iter().map(|(k, v)| (k, v.to_vec())).collect();
            let mut it = FillIter::new(fills, part);
            let mut v = Vec::new();
            while let Some(k) = it.next_into(&mut v) {
                b.push((k, v.clone()));
            }
            a.sort();
            b.sort();
            assert_eq!(a.len(), b.len());
            assert!(a == b);
        }
    }
}
