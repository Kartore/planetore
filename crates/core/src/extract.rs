//! `planetore extract`: cut a part of a tileset by area (box or polygon) and zoom (like
//! `pmtiles extract`).
//!
//! Tile data is copied without decoding (only recompressed when the compression changes).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::TileCoord;
use crate::geom::{Geometry, lonlat_to_world, tile_bounds, world_to_lonlat};
use crate::mask::TileMask;
use crate::pmtiles::{TileCompression, WriterOptions, gunzip};
use crate::tileid::zoom_base;

/// Area to extract.
#[derive(Debug, Default)]
pub struct Extract {
    /// `[west, south, east, north]` in degrees.
    pub bounds: Option<[f64; 4]>,
    /// Keep only tiles intersecting this polygon (world coordinates).
    pub polygon: Option<Geometry>,
    /// Zoom range (inclusive).
    pub zooms: Option<(u8, u8)>,
}

/// Lookup that decides which tiles to keep.
struct Area {
    /// Per zoom, `(x0, x1, y0, y1)` of tiles in the area (`None` if none).
    ranges: Vec<Option<(u32, u32, u32, u32)>>,
    mask: Option<TileMask>,
}

impl Area {
    fn contains(&self, t: TileCoord) -> bool {
        if let Some(Some((x0, x1, y0, y1))) = self.ranges.get(t.z as usize)
            && !(*x0..=*x1).contains(&t.x) | !(*y0..=*y1).contains(&t.y)
        {
            return false;
        }
        self.mask.as_ref().is_none_or(|m| m.contains(t.z, t.x, t.y))
    }
}

/// Writes the `extract` area of `input` to `output`.
pub fn extract_file(
    input: &Path,
    output: &Path,
    extract: &Extract,
    compression: Option<TileCompression>,
) -> Result<crate::output::Written> {
    let r = crate::mbtiles::open_as_pmtiles(input)?;
    let h = r.header.clone();
    let (zmin, zmax) = match extract.zooms {
        Some((a, b)) => (a.max(h.min_zoom), b.min(h.max_zoom)),
        None => (h.min_zoom, h.max_zoom),
    };
    ensure!(
        zmin <= zmax,
        "{} has zooms {}..{}: nothing in the requested zooms",
        input.display(),
        h.min_zoom,
        h.max_zoom
    );
    let input_compression = TileCompression::from_header(h.tile_compression);
    let compression = match input_compression {
        Some(c) => crate::output::compression_for(output, compression, c)?,
        None => {
            ensure!(
                compression.is_none(),
                "{}: the tiles are neither gzip-compressed nor uncompressed, so they cannot be recompressed",
                input.display()
            );
            crate::output::compression_for(output, None, TileCompression::None)?
        }
    };
    let recompress = input_compression.is_some_and(|c| c != compression);

    // Bounds in degrees: intersection of the input bounds, the box and the polygon's bbox.
    let d = 1e7;
    let mut lonlat = [
        h.min_lon_e7 as f64 / d,
        h.min_lat_e7 as f64 / d,
        h.max_lon_e7 as f64 / d,
        h.max_lat_e7 as f64 / d,
    ];
    let mut world: Option<[f64; 4]> = None;
    let mut cut = |b: [f64; 4]| {
        lonlat = [
            lonlat[0].max(b[0]),
            lonlat[1].max(b[1]),
            lonlat[2].min(b[2]),
            lonlat[3].min(b[3]),
        ];
        let (p, q) = (lonlat_to_world(b[0], b[3]), lonlat_to_world(b[2], b[1]));
        world = Some(match world {
            None => [p[0], p[1], q[0], q[1]],
            Some(w) => [
                w[0].max(p[0]),
                w[1].max(p[1]),
                w[2].min(q[0]),
                w[3].min(q[1]),
            ],
        });
    };
    if let Some(b) = extract.bounds {
        cut(b);
    }
    if let Some(wb) = extract.polygon.as_ref().and_then(Geometry::bbox) {
        let (w, n) = world_to_lonlat([wb[0], wb[1]]);
        let (e, s) = world_to_lonlat([wb[2], wb[3]]);
        cut([w, s, e, n]);
    }
    if world.is_some() {
        ensure!(
            lonlat[0] < lonlat[2] && lonlat[1] < lonlat[3],
            "the requested area does not overlap {} ({:.4},{:.4},{:.4},{:.4})",
            input.display(),
            h.min_lon_e7 as f64 / d,
            h.min_lat_e7 as f64 / d,
            h.max_lon_e7 as f64 / d,
            h.max_lat_e7 as f64 / d
        );
    }
    let area = world.map(|w| Area {
        ranges: (0..=zmax).map(|z| Some(tile_bounds(&w, z))).collect(),
        mask: extract.polygon.as_ref().map(|p| TileMask::new(p, zmax)),
    });

    let (first, end) = (zoom_base(zmin), zoom_base(zmax + 1));
    let tile_type = crate::pmtiles::TileType::from_header(h.tile_type).unwrap_or_default();
    let mut w = crate::output::create(output, tile_type)?;
    let mut converted: HashMap<u64, Vec<u8>> = HashMap::new();
    let mut written = 0u64;
    let mut put = |w: &mut Box<dyn crate::output::TileWriter>,
                   e: &crate::pmtiles::Entry,
                   id: u64,
                   n: u64|
     -> Result<()> {
        let data = r.entry_data(e)?;
        let data: &[u8] = if recompress {
            match converted.entry(e.offset) {
                std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    let raw = if data.starts_with(&[0x1f, 0x8b]) {
                        gunzip(data)?
                    } else {
                        data.to_vec()
                    };
                    v.insert(compression.apply(&raw)?.into_owned())
                }
            }
        } else {
            data
        };
        w.add_run(id, n as u32, data)?;
        written += n;
        Ok(())
    };
    for e in r.entry_iter() {
        let e = e?;
        let (a, b) = (
            e.tile_id.max(first),
            (e.tile_id + e.run_length as u64).min(end),
        );
        if a >= b {
            if e.tile_id >= end {
                break;
            }
            continue;
        }
        let Some(area) = &area else {
            put(&mut w, &e, a, b - a)?;
            continue;
        };
        // Within a run, write each stretch of consecutive tiles that are in the area.
        let mut run: Option<u64> = None;
        for id in a..b {
            let inside = area.contains(TileCoord::from_tile_id(id));
            match (inside, run) {
                (true, None) => run = Some(id),
                (false, Some(s)) => {
                    put(&mut w, &e, s, id - s)?;
                    run = None;
                }
                _ => {}
            }
        }
        if let Some(s) = run {
            put(&mut w, &e, s, b - s)?;
        }
    }
    ensure!(written > 0, "no tiles in the requested area and zooms");
    let mut metadata = r.metadata().context("read metadata")?;
    if let Some(ls) = metadata
        .get_mut("vector_layers")
        .and_then(serde_json::Value::as_array_mut)
    {
        for l in ls {
            if let Some(o) = l.as_object_mut() {
                for (k, z, f) in [
                    ("minzoom", zmin, u64::max as fn(u64, u64) -> u64),
                    ("maxzoom", zmax, u64::min),
                ] {
                    if let Some(v) = o.get(k).and_then(serde_json::Value::as_u64) {
                        o.insert(k.into(), f(v, z as u64).into());
                    }
                }
            }
        }
    }
    let center_lonlat = (h.center_lon_e7 as f64 / d, h.center_lat_e7 as f64 / d);
    let center = if (lonlat[0]..=lonlat[2]).contains(&center_lonlat.0)
        && (lonlat[1]..=lonlat[3]).contains(&center_lonlat.1)
    {
        center_lonlat
    } else {
        ((lonlat[0] + lonlat[2]) / 2.0, (lonlat[1] + lonlat[3]) / 2.0)
    };
    w.finish(&WriterOptions {
        min_zoom: zmin,
        max_zoom: zmax,
        bounds: lonlat,
        center: (center.0, center.1, h.center_zoom.clamp(zmin, zmax)),
        metadata,
        tile_compression: compression,
        tile_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::{PmtilesReader, Writer};

    fn write(path: &Path) {
        let mut w = Writer::create(path).unwrap();
        // All tiles of z0..=3; data is the same per zoom so they form runs.
        for z in 0..=3u8 {
            let n = 1u64 << (2 * z);
            w.add_run(zoom_base(z), n as u32, format!("z{z}").as_bytes())
                .unwrap();
        }
        w.finish(&WriterOptions {
            min_zoom: 0,
            max_zoom: 3,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, 2),
            metadata: serde_json::json!({"vector_layers": [{"id": "a", "minzoom": 0, "maxzoom": 3}]}),
            tile_compression: TileCompression::None,
            tile_type: Default::default(),
        })
        .unwrap();
    }

    fn tiles(path: &Path) -> Vec<TileCoord> {
        let r = PmtilesReader::open(path).unwrap();
        let mut out: Vec<TileCoord> = r.tiles().unwrap().into_iter().map(|(t, _)| t).collect();
        out.sort_by_key(|t| (t.z, t.x, t.y));
        out
    }

    #[test]
    fn by_zoom_and_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        write(&src);
        let ex = Extract {
            zooms: Some((1, 2)),
            ..Default::default()
        };
        extract_file(&src, &out, &ex, None).unwrap();
        let ts = tiles(&out);
        assert_eq!(ts.len(), 4 + 16);
        let r = PmtilesReader::open(&out).unwrap();
        assert_eq!((r.header.min_zoom, r.header.max_zoom), (1, 2));
        let m = r.metadata().unwrap();
        assert_eq!(m["vector_layers"][0]["minzoom"], 1);
        assert_eq!(m["vector_layers"][0]["maxzoom"], 2);

        // North-east quarter (lon 0..180, lat 0..85).
        let ex = Extract {
            bounds: Some([10.0, 10.0, 170.0, 80.0]),
            ..Default::default()
        };
        extract_file(&src, &out, &ex, None).unwrap();
        let ts = tiles(&out);
        let at = |z| ts.iter().filter(|t| t.z == z).count();
        assert_eq!((at(0), at(1), at(2), at(3)), (1, 1, 4, 16));
        assert!(
            ts.iter()
                .all(|t| t.x >= 1 << t.z >> 1 && t.y < (1 << t.z >> 1).max(1))
        );
        let r = PmtilesReader::open(&out).unwrap();
        assert_eq!(r.header.min_lon_e7, 10 * 10_000_000);
        // The center moves to the area's center if it was outside.
        assert_eq!(r.header.center_lon_e7, 90 * 10_000_000);
        // Data is copied as is.
        for (t, data) in r.tiles().unwrap() {
            assert_eq!(data, format!("z{}", t.z).as_bytes());
        }
    }

    #[test]
    fn by_polygon() {
        let dir = tempfile::tempdir().unwrap();
        let (src, out) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        write(&src);
        // Two small squares touching only z3 tiles (1, 1) and (2, 2).
        let sq = |x: f64, y: f64| {
            vec![vec![
                [x + 0.01, y + 0.01],
                [x + 0.01, y + 0.1],
                [x + 0.1, y + 0.1],
                [x + 0.1, y + 0.01],
                [x + 0.01, y + 0.01],
            ]]
        };
        let ex = Extract {
            polygon: Some(Geometry::Polygon(vec![sq(0.125, 0.125), sq(0.25, 0.25)])),
            zooms: Some((3, 3)),
            ..Default::default()
        };
        extract_file(&src, &out, &ex, None).unwrap();
        assert_eq!(
            tiles(&out),
            [TileCoord::new(3, 1, 1), TileCoord::new(3, 2, 2)]
        );
        // Error if the area misses the input bounds.
        let ex = Extract {
            bounds: Some([10.0, 86.0, 20.0, 88.0]),
            ..Default::default()
        };
        assert!(extract_file(&src, &dir.path().join("c.pmtiles"), &ex, None).is_err());
    }
}
