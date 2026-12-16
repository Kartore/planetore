//! MapLibre Tile (MLT): converts MVT tiles to MLT and back (encoding and decoding use `mlt-core`,
//! the Rust implementation of maplibre-tile-spec).
//!
//! Features keep the MVT order (MapLibre draws in feature order, so reordering for size is off).
//! MLT has one typed column per attribute; values of mixed types under one name are unified as i64
//! for integers, f64 for integers and floats, and strings otherwise (e.g. numbers and strings).

use anyhow::{Context, Result};
use mlt_core::encoder::{EncoderConfig, Network, Profile};
use mlt_core::mvt::{mvt_to_tile_layers, tile_layers_to_mvt};
use mlt_core::{Decoder, Parser};

/// PMTiles header tile_type for MapLibre Tile.
pub const TILE_TYPE_MLT: u8 = 6;

/// Settings for MapLibre GL JS: no FSST or FastPFOR (they get larger after HTTP compression), and
/// no shared dictionaries between string columns (struct columns): MapLibre GL JS 5.24 cannot read
/// a struct containing a column without missing values ("only optional string fields are
/// implemented for a struct").
fn config() -> EncoderConfig {
    EncoderConfig::from_profile(Profile::Web(Network::Cellular4G)).with_shared_dict(false)
}

/// Converts an (uncompressed) MVT tile to MLT.
pub fn from_mvt(mvt: &[u8]) -> Result<Vec<u8>> {
    let layers = mvt_to_tile_layers(mvt).context("read the MVT tile")?;
    let cfg = config();
    let mut out = Vec::with_capacity(mvt.len());
    for layer in &layers {
        let bytes = layer
            .encode(cfg)
            .with_context(|| format!("encode layer '{}' as MLT", layer.name()))?;
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

/// Converts an (uncompressed) MLT tile back to MVT (inspection tools read MVT).
pub fn to_mvt(mlt: &[u8]) -> Result<Vec<u8>> {
    let layers = Parser::default()
        .parse_layers(mlt)
        .context("read the MLT tile")?;
    let mut dec = Decoder::default();
    let mut tiles = Vec::with_capacity(layers.len());
    for layer in layers {
        if let Some(t) = layer.into_tile(&mut dec).context("decode an MLT layer")? {
            tiles.push(t);
        }
    }
    tile_layers_to_mvt(tiles).context("write the tile as MVT")
}

/// Layer names of a tile and their byte ranges. An MLT tile is a sequence of layers (size, kind,
/// body), so like MVT they can be concatenated or removed as bytes. Unknown layer kinds get an
/// empty name.
pub fn layer_ranges(tile: &[u8]) -> Result<Vec<(String, std::ops::Range<usize>)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < tile.len() {
        let start = pos;
        let size = varint(tile, &mut pos)? as usize;
        anyhow::ensure!(size >= 1, "MLT layer of size 0");
        let end = pos
            .checked_add(size)
            .filter(|&e| e <= tile.len())
            .context("truncated MLT layer")?;
        let tag = tile[pos];
        let mut name = String::new();
        if tag == 1 {
            let mut p = pos + 1;
            let n = varint(tile, &mut p)? as usize;
            let s = tile
                .get(p..p.saturating_add(n))
                .filter(|_| p + n <= end)
                .context("truncated MLT layer name")?;
            name = String::from_utf8_lossy(s).into_owned();
        }
        out.push((name, start..end));
        pos = end;
    }
    Ok(out)
}

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let b = *buf.get(*pos).context("truncated varint")?;
        *pos += 1;
        v |= ((b & 0x7f) as u64) << shift;
        if b < 0x80 {
            return Ok(v);
        }
    }
    anyhow::bail!("bad varint")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::{TileFeature, Value};
    use crate::geom::TileGeometry;
    use crate::mvt::{decode_tile, encode_tile};

    fn feature(id: u64, geometry: TileGeometry, attrs: &[(&str, Value)]) -> TileFeature {
        TileFeature {
            id,
            sort_key: 0,
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            geometry,
        }
    }

    #[test]
    fn round_trip_through_mlt() {
        let road = feature(
            12,
            TileGeometry::Line(vec![vec![[0, 0], [100, 50], [300, 50]]]),
            &[
                ("class", Value::String("primary".into())),
                ("rank", Value::Int(3)),
            ],
        );
        let poi = feature(
            0,
            TileGeometry::Point(vec![[10, 20]]),
            &[
                ("name", Value::String("札幌駅".into())),
                ("rank", Value::Double(1.5)),
            ],
        );
        let square = feature(
            0,
            TileGeometry::Polygon(vec![vec![vec![
                [0, 0],
                [0, 100],
                [100, 100],
                [100, 0],
                [0, 0],
            ]]]),
            &[],
        );
        let mvt = encode_tile([
            ("roads", &[road][..]),
            ("pois", &[poi][..]),
            ("water", &[square][..]),
        ]);
        let mlt = from_mvt(&mvt).unwrap();
        assert_ne!(mlt, mvt);
        let back = decode_tile(&to_mvt(&mlt).unwrap()).unwrap();
        let names: Vec<_> = back.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["roads", "pois", "water"]);
        let road = &back[0].features[0];
        assert_eq!(road.id, Some(12));
        assert!(
            road.attrs
                .contains(&("class".into(), Value::String("primary".into())))
        );
        let poi = &back[1].features[0];
        assert!(
            poi.attrs
                .contains(&("name".into(), Value::String("札幌駅".into())))
        );
        assert_eq!(back[2].features.len(), 1);
        // Layer boundaries: removing one and rejoining still decodes.
        let ranges = layer_ranges(&mlt).unwrap();
        let names: Vec<_> = ranges.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["roads", "pois", "water"]);
        assert_eq!(ranges.last().unwrap().1.end, mlt.len());
        let mut cut = mlt[ranges[2].1.clone()].to_vec();
        cut.extend_from_slice(&mlt[ranges[0].1.clone()]);
        let back = decode_tile(&to_mvt(&cut).unwrap()).unwrap();
        let names: Vec<_> = back.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["water", "roads"]);
        assert!(layer_ranges(&mlt[..mlt.len() - 1]).is_err());
    }
}
