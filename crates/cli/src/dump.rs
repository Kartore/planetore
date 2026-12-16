//! Human-readable dumps of PMTiles archives and tiles

use std::collections::BTreeMap;

use anyhow::Result;
use planetore_core::geom::world_to_lonlat;
use planetore_core::mvt::DecodedLayer;
use planetore_core::pmtiles::{Header, PmtilesReader};
use planetore_core::{TileCoord, TileGeometry, Value};
use serde_json::{Value as J, json};

fn value_json(v: &Value) -> J {
    match v {
        Value::String(s) => json!(s),
        Value::Int(i) => json!(i),
        Value::Double(d) => json!(d),
        Value::Bool(b) => json!(b),
    }
}

fn geometry_json(g: &TileGeometry) -> J {
    match g {
        TileGeometry::Point(p) => json!({"type": "MultiPoint", "coordinates": p}),
        TileGeometry::Line(l) => json!({"type": "MultiLineString", "coordinates": l}),
        TileGeometry::Polygon(p) => json!({"type": "MultiPolygon", "coordinates": p}),
    }
}

pub fn tile_json(layers: &[DecodedLayer]) -> J {
    let layers: Vec<J> = layers
        .iter()
        .map(|l| {
            json!({
                "name": l.name,
                "extent": l.extent,
                "features": l.features.iter().map(|f| {
                    let attrs: serde_json::Map<String, J> =
                        f.attrs.iter().map(|(k, v)| (k.clone(), value_json(v))).collect();
                    json!({"id": f.id, "properties": attrs, "geometry": geometry_json(&f.geometry)})
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "layers": layers })
}

/// Canonical form for comparison: rings start at their smallest point (orientation kept) and
/// polygons are sorted, so outputs differing only in ring start or polygon order compare equal
fn normalized(g: &TileGeometry) -> TileGeometry {
    match g {
        TileGeometry::Polygon(polys) => {
            let mut polys: Vec<Vec<Vec<[i32; 2]>>> = polys
                .iter()
                .map(|rings| {
                    rings
                        .iter()
                        .map(|r| {
                            let closed = r.len() > 1 && r.first() == r.last();
                            let mut pts = r[..r.len() - closed as usize].to_vec();
                            if let Some(i) = (0..pts.len()).min_by_key(|&i| pts[i]) {
                                pts.rotate_left(i);
                            }
                            if closed {
                                pts.push(pts[0]);
                            }
                            pts
                        })
                        .collect()
                })
                .collect();
            polys.sort();
            TileGeometry::Polygon(polys)
        }
        g => g.clone(),
    }
}

/// One feature as a single JSON line (attributes in key order, geometry [`normalized`])
fn feature_line(f: &planetore_core::mvt::DecodedFeature) -> String {
    let attrs: serde_json::Map<String, J> = f
        .attrs
        .iter()
        .map(|(k, v)| (k.clone(), value_json(v)))
        .collect();
    json!({"id": f.id, "properties": attrs, "geometry": geometry_json(&normalized(&f.geometry))})
        .to_string()
}

/// Compares two tiles layer by layer and lists features found on only one side (`-` only in a,
/// `+` only in b). Features are equal when ID, attributes and geometry all match; feature order,
/// ring start and polygon order are ignored.
pub fn diff_tile(a: &[DecodedLayer], b: &[DecodedLayer], a_name: &str, b_name: &str) -> String {
    use std::fmt::Write;
    let lines = |ls: &[DecodedLayer]| -> BTreeMap<String, Vec<String>> {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for l in ls {
            m.entry(l.name.clone())
                .or_default()
                .extend(l.features.iter().map(feature_line));
        }
        m
    };
    let (la, lb) = (lines(a), lines(b));
    let mut names: Vec<&String> = la.keys().chain(lb.keys()).collect();
    names.sort();
    names.dedup();
    let mut out = format!("--- {a_name}\n+++ {b_name}\n");
    let mut same_layers = 0;
    for name in names {
        let (fa, fb) = (
            la.get(name).map(Vec::as_slice).unwrap_or(&[]),
            lb.get(name).map(Vec::as_slice).unwrap_or(&[]),
        );
        // The same feature may occur several times, so compare counts
        let mut count: BTreeMap<&str, i64> = BTreeMap::new();
        for f in fa {
            *count.entry(f).or_default() -= 1;
        }
        for f in fb {
            *count.entry(f).or_default() += 1;
        }
        if count.values().all(|&n| n == 0) {
            same_layers += 1;
            continue;
        }
        let _ = writeln!(
            out,
            "layer {name}: {} features in a, {} in b",
            fa.len(),
            fb.len()
        );
        for (mark, sign) in [('-', -1), ('+', 1)] {
            for (f, n) in &count {
                if n.signum() == sign {
                    for _ in 0..n.abs() {
                        let _ = writeln!(out, "{mark} {f}");
                    }
                }
            }
        }
    }
    let _ = writeln!(out, "{same_layers} layers are the same");
    out
}

/// The part of two strings from `before` chars before to `after` chars after where they first
/// differ (to show differences in long coordinate lists)
fn around_difference(a: &str, b: &str, before: usize, after: usize) -> (String, String) {
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let common = ca.iter().zip(&cb).take_while(|(x, y)| x == y).count();
    let start = common.saturating_sub(before);
    let cut = |c: &[char]| {
        let end = (common + after).min(c.len());
        let mut s = String::new();
        if start > 0 {
            s.push('…');
        }
        s.extend(&c[start..end]);
        if end < c.len() {
            s.push('…');
        }
        s
    };
    (cut(&ca), cut(&cb))
}

/// Pairs the features of [`diff_tile`] by ID and counts differences by kind
/// (`compare --tile --by-id`).
///
/// Identical features on both sides are not counted. Differing features with exactly one per ID
/// on each side are paired, and counted per set of differing attribute names (plus `geometry` if
/// the shape differs), with up to `examples` examples. The rest (no ID, one side only, duplicate
/// IDs) are counted as `only in a` / `only in b`.
pub fn diff_tile_by_id(
    a: &[DecodedLayer],
    b: &[DecodedLayer],
    a_name: &str,
    b_name: &str,
    examples: usize,
) -> String {
    use planetore_core::mvt::DecodedFeature;
    use std::collections::HashMap;
    use std::fmt::Write;
    let by_layer = |ls: &'_ [DecodedLayer]| -> BTreeMap<String, Vec<(DecodedFeature, String)>> {
        let mut m: BTreeMap<String, Vec<(DecodedFeature, String)>> = BTreeMap::new();
        for l in ls {
            m.entry(l.name.clone())
                .or_default()
                .extend(l.features.iter().map(|f| (f.clone(), feature_line(f))));
        }
        m
    };
    let (la, lb) = (by_layer(a), by_layer(b));
    let mut names: Vec<&String> = la.keys().chain(lb.keys()).collect();
    names.sort();
    names.dedup();
    let mut out = format!("--- {a_name}\n+++ {b_name}\n");
    let mut same_layers = 0;
    let empty = Vec::new();
    for name in names {
        let (fa, fb) = (
            la.get(name).unwrap_or(&empty),
            lb.get(name).unwrap_or(&empty),
        );
        // Drop features identical on both sides (compared by count)
        let mut count: HashMap<&str, i64> = HashMap::new();
        for (_, l) in fb {
            *count.entry(l).or_default() += 1;
        }
        let mut only_a = Vec::new();
        for (f, l) in fa {
            match count.get_mut(l.as_str()) {
                Some(n) if *n > 0 => *n -= 1,
                _ => only_a.push((f, l.clone())),
            }
        }
        let mut left: HashMap<&str, i64> = HashMap::new();
        for (_, l) in fa {
            *left.entry(l).or_default() += 1;
        }
        let mut only_b = Vec::new();
        for (f, l) in fb {
            match left.get_mut(l.as_str()) {
                Some(n) if *n > 0 => *n -= 1,
                _ => only_b.push((f, l.clone())),
            }
        }
        if only_a.is_empty() && only_b.is_empty() {
            same_layers += 1;
            continue;
        }
        let ids = |v: &[(&DecodedFeature, String)]| -> HashMap<u64, usize> {
            let mut m: HashMap<u64, usize> = HashMap::new();
            for (f, _) in v {
                if let Some(id) = f.id {
                    *m.entry(id).or_default() += 1;
                }
            }
            m
        };
        let (ia, ib) = (ids(&only_a), ids(&only_b));
        let paired = |f: &DecodedFeature| {
            f.id.is_some_and(|id| ia.get(&id) == Some(&1) && ib.get(&id) == Some(&1))
        };
        let b_by_id: HashMap<u64, &DecodedFeature> = only_b
            .iter()
            .filter(|(f, _)| paired(f))
            .map(|(f, _)| (f.id.unwrap(), *f))
            .collect();
        // kind of difference -> (count, examples)
        let mut kinds: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
        for (fa, _) in only_a.iter().filter(|(f, _)| paired(f)) {
            let id = fa.id.unwrap();
            let fb = b_by_id[&id];
            let (ma, mb): (BTreeMap<&str, &Value>, BTreeMap<&str, &Value>) = (
                fa.attrs.iter().map(|(k, v)| (k.as_str(), v)).collect(),
                fb.attrs.iter().map(|(k, v)| (k.as_str(), v)).collect(),
            );
            let mut keys: Vec<&str> = ma.keys().chain(mb.keys()).copied().collect();
            keys.sort();
            keys.dedup();
            let mut parts = Vec::new();
            let mut changed = Vec::new();
            for k in keys {
                let (va, vb) = (ma.get(k), mb.get(k));
                if va != vb {
                    let show = |v: Option<&&Value>| {
                        v.map_or("-".to_string(), |v| value_json(v).to_string())
                    };
                    parts.push(format!("{k} {} → {}", show(va), show(vb)));
                    changed.push(k.to_string());
                }
            }
            let (ga, gb) = (normalized(&fa.geometry), normalized(&fb.geometry));
            if ga != gb {
                changed.push("geometry".into());
                let (sa, sb) = (
                    geometry_json(&ga)["coordinates"].to_string(),
                    geometry_json(&gb)["coordinates"].to_string(),
                );
                let (sa, sb) = around_difference(&sa, &sb, 20, 40);
                parts.push(format!("geometry {sa} → {sb}"));
            }
            let e = kinds.entry(changed.join(",")).or_default();
            e.0 += 1;
            if e.1.len() < examples {
                e.1.push(format!("id {id}: {}", parts.join(", ")));
            }
        }
        let unpaired_a: Vec<&String> = only_a
            .iter()
            .filter(|(f, _)| !paired(f))
            .map(|(_, l)| l)
            .collect();
        let unpaired_b: Vec<&String> = only_b
            .iter()
            .filter(|(f, _)| !paired(f))
            .map(|(_, l)| l)
            .collect();
        let _ = writeln!(
            out,
            "layer {name}: {} features in a, {} in b; {} differ by id, {} only in a, {} only in b",
            fa.len(),
            fb.len(),
            only_a.len() - unpaired_a.len(),
            unpaired_a.len(),
            unpaired_b.len()
        );
        let mut kinds: Vec<(String, (usize, Vec<String>))> = kinds.into_iter().collect();
        kinds.sort_by(|x, y| y.1.0.cmp(&x.1.0).then_with(|| x.0.cmp(&y.0)));
        for (k, (n, ex)) in kinds {
            let _ = writeln!(out, "  {n:>6} {k}");
            for e in ex {
                let _ = writeln!(out, "           {e}");
            }
        }
        for (mark, v) in [('-', &unpaired_a), ('+', &unpaired_b)] {
            for l in v.iter().take(examples) {
                let _ = writeln!(out, "  {mark} {l}");
            }
            if v.len() > examples {
                let _ = writeln!(out, "  {mark} … {} more", v.len() - examples);
            }
        }
    }
    let _ = writeln!(out, "{same_layers} layers are the same");
    out
}

/// Writes the features of all tiles in the zoom range as GeoJSON, one feature per line (attribute
/// `_tile` holds the tile's `z/x/y`). A run of identical tiles is decoded only once.
pub fn all_geojson(
    r: &planetore_core::pmtiles::PmtilesReader,
    zooms: (u8, u8),
    only: &[String],
    out: &mut impl std::io::Write,
) -> anyhow::Result<()> {
    let (lo, hi) = (
        TileCoord::new(zooms.0, 0, 0).tile_id(),
        TileCoord::new(zooms.1 + 1, 0, 0).tile_id(),
    );
    for e in r.entries()? {
        let end = e.tile_id + e.run_length as u64;
        if end <= lo || e.tile_id >= hi {
            continue;
        }
        let raw = planetore_core::pmtiles::tile_as_mvt(&r.header, r.entry_data(&e)?)?;
        let mut layers = planetore_core::mvt::decode_tile(&raw)?;
        if !only.is_empty() {
            layers.retain(|l| only.contains(&l.name));
        }
        for id in e.tile_id.max(lo)..end.min(hi) {
            let tile = TileCoord::from_tile_id(id);
            let fc = tile_geojson(tile, &layers);
            let name = format!("{}/{}/{}", tile.z, tile.x, tile.y);
            for mut f in fc["features"].as_array().cloned().unwrap_or_default() {
                f["properties"]["_tile"] = json!(name);
                serde_json::to_writer(&mut *out, &f)?;
                writeln!(out)?;
            }
        }
    }
    Ok(())
}

/// Tile features as lon/lat GeoJSON (FeatureCollection), with the layer name and feature ID in
/// the `_layer` / `_id` attributes. MVT outer rings are clockwise (as seen on the map), so rings
/// are reversed to follow RFC 7946's right-hand rule (outer rings counterclockwise).
pub fn tile_geojson(tile: TileCoord, layers: &[DecodedLayer]) -> J {
    let n = (1u64 << tile.z) as f64;
    let mut features = Vec::new();
    for l in layers {
        let e = l.extent as f64;
        let pt = |p: &[i32; 2]| -> J {
            let wx = (tile.x as f64 + p[0] as f64 / e) / n;
            let wy = (tile.y as f64 + p[1] as f64 / e) / n;
            let (lon, lat) = world_to_lonlat([wx, wy]);
            let r = |v: f64| (v * 1e7).round() / 1e7;
            json!([r(lon), r(lat)])
        };
        let line = |l: &Vec<[i32; 2]>| l.iter().map(pt).collect::<Vec<_>>();
        for f in &l.features {
            let geometry = match &f.geometry {
                TileGeometry::Point(p) if p.len() == 1 => {
                    json!({"type": "Point", "coordinates": pt(&p[0])})
                }
                TileGeometry::Point(p) => {
                    json!({"type": "MultiPoint", "coordinates": p.iter().map(pt).collect::<Vec<_>>()})
                }
                TileGeometry::Line(ls) if ls.len() == 1 => {
                    json!({"type": "LineString", "coordinates": line(&ls[0])})
                }
                TileGeometry::Line(ls) => {
                    json!({"type": "MultiLineString", "coordinates": ls.iter().map(line).collect::<Vec<_>>()})
                }
                TileGeometry::Polygon(ps) => {
                    let ring = |r: &Vec<[i32; 2]>| r.iter().rev().map(pt).collect::<Vec<_>>();
                    let poly = |p: &Vec<Vec<[i32; 2]>>| p.iter().map(ring).collect::<Vec<_>>();
                    if ps.len() == 1 {
                        json!({"type": "Polygon", "coordinates": poly(&ps[0])})
                    } else {
                        json!({"type": "MultiPolygon", "coordinates": ps.iter().map(poly).collect::<Vec<_>>()})
                    }
                }
            };
            let mut props = serde_json::Map::new();
            props.insert("_layer".into(), json!(l.name));
            if let Some(id) = f.id {
                props.insert("_id".into(), json!(id));
            }
            for (k, v) in &f.attrs {
                props.insert(k.clone(), value_json(v));
            }
            features.push(json!({"type": "Feature", "properties": props, "geometry": geometry}));
        }
    }
    json!({"type": "FeatureCollection", "features": features})
}

/// Input for the `inspect` summary: header, per-zoom (tile count, compressed bytes), metadata
pub struct Summary {
    pub header: Header,
    pub per_zoom: BTreeMap<u8, (u64, u64)>,
    pub metadata: serde_json::Value,
}

impl Summary {
    pub fn of(r: &PmtilesReader) -> Result<Self> {
        Ok(Self {
            header: r.header.clone(),
            per_zoom: planetore_core::pmtiles::count_per_zoom(r.entry_iter())?,
            metadata: r.metadata()?,
        })
    }
}

/// Summary for `inspect --json` (header values, per-zoom tile counts and sizes, metadata)
pub fn summary_json(sm: &Summary) -> serde_json::Map<String, serde_json::Value> {
    let (h, per_zoom) = (&sm.header, &sm.per_zoom);
    let deg = |v: i32| v as f64 * 1e-7;
    let v = serde_json::json!({
        "tiles": {
            "addressed": h.addressed_tiles,
            "entries": h.tile_entries,
            "unique": h.tile_contents,
        },
        "minzoom": h.min_zoom,
        "maxzoom": h.max_zoom,
        "bounds": [deg(h.min_lon_e7), deg(h.min_lat_e7), deg(h.max_lon_e7), deg(h.max_lat_e7)],
        "center": [deg(h.center_lon_e7), deg(h.center_lat_e7), h.center_zoom],
        "tile_compression": compression_name(h),
        "tile_type": type_name(h),
        "zooms": per_zoom
            .iter()
            .map(|(z, (n, b))| serde_json::json!({"zoom": z, "tiles": n, "bytes": b}))
            .collect::<Vec<_>>(),
        "metadata": sm.metadata,
    });
    let serde_json::Value::Object(m) = v else {
        unreachable!()
    };
    m
}

fn compression_name(h: &planetore_core::pmtiles::Header) -> &'static str {
    match h.tile_compression {
        planetore_core::pmtiles::COMPRESSION_GZIP => "gzip",
        planetore_core::pmtiles::COMPRESSION_NONE => "none",
        _ => "other",
    }
}

fn type_name(h: &planetore_core::pmtiles::Header) -> &'static str {
    planetore_core::pmtiles::TileType::from_header(h.tile_type).map_or("other", |t| t.name())
}

pub fn summary(sm: &Summary) -> Result<String> {
    let (h, per_zoom) = (&sm.header, &sm.per_zoom);
    let mut s = String::new();
    use std::fmt::Write;
    writeln!(
        s,
        "tiles: {} addressed, {} entries, {} unique ({}, {})",
        h.addressed_tiles,
        h.tile_entries,
        h.tile_contents,
        type_name(h),
        compression_name(h)
    )?;
    writeln!(s, "zoom: {}..{}", h.min_zoom, h.max_zoom)?;
    writeln!(
        s,
        "bounds: {:.5},{:.5},{:.5},{:.5}",
        h.min_lon_e7 as f64 * 1e-7,
        h.min_lat_e7 as f64 * 1e-7,
        h.max_lon_e7 as f64 * 1e-7,
        h.max_lat_e7 as f64 * 1e-7
    )?;
    writeln!(
        s,
        "center: {:.5},{:.5} z{}",
        h.center_lon_e7 as f64 * 1e-7,
        h.center_lat_e7 as f64 * 1e-7,
        h.center_zoom
    )?;
    writeln!(s, "per zoom (tiles, compressed bytes):")?;
    for (z, (n, b)) in per_zoom {
        writeln!(s, "  z{z:<2} {n:>8} {b:>12}")?;
    }
    writeln!(s, "metadata:")?;
    write!(s, "{}", serde_json::to_string_pretty(&sm.metadata)?)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use planetore_core::mvt::DecodedFeature;

    fn layer(name: &str, geoms: Vec<TileGeometry>) -> DecodedLayer {
        DecodedLayer {
            name: name.into(),
            extent: 4096,
            features: geoms
                .into_iter()
                .map(|g| DecodedFeature {
                    id: Some(1),
                    attrs: vec![("class".into(), Value::String("a".into()))],
                    geometry: g,
                })
                .collect(),
        }
    }

    #[test]
    fn diff_ignores_ring_start_and_polygon_order() {
        let sq = |x: i32| vec![[x, 0], [x + 1, 0], [x + 1, 1], [x, 1], [x, 0]];
        let rotated = |x: i32| vec![[x + 1, 1], [x, 1], [x, 0], [x + 1, 0], [x + 1, 1]];
        let a = [layer(
            "l",
            vec![TileGeometry::Polygon(vec![vec![sq(0)], vec![sq(5)]])],
        )];
        let b = [layer(
            "l",
            vec![TileGeometry::Polygon(vec![
                vec![rotated(5)],
                vec![rotated(0)],
            ])],
        )];
        let d = diff_tile(&a, &b, "a", "b");
        assert!(d.ends_with("1 layers are the same\n"), "{d}");
        assert!(!d.contains("\n- ") && !d.contains("\n+ "), "{d}");
        // Differing features are shown with - and +, as are layers on only one side
        let c = [
            layer("l", vec![TileGeometry::Point(vec![[1, 1]])]),
            layer("m", vec![TileGeometry::Point(vec![[2, 2]])]),
        ];
        let d = diff_tile(&a, &c, "a", "c");
        assert!(d.contains("layer l: 1 features in a, 1 in b\n- "), "{d}");
        assert!(
            d.contains("+ {\"geometry\":{\"coordinates\":[[1,1]]"),
            "{d}"
        );
        assert!(d.contains("layer m: 0 features in a, 1 in b\n+ "), "{d}");
        assert!(d.ends_with("0 layers are the same\n"), "{d}");
    }

    #[test]
    fn shows_where_strings_differ() {
        let (a, b) = around_difference(
            "[[0,0],[1,1],[2,2],[3,3]]",
            "[[0,0],[1,1],[2,9],[3,3]]",
            4,
            4,
        );
        assert_eq!((a.as_str(), b.as_str()), ("…,[2,2],[…", "…,[2,9],[…"));
        let (a, b) = around_difference("[1]", "[1,2]", 4, 4);
        assert_eq!((a.as_str(), b.as_str()), ("[1]", "[1,2]"));
    }

    #[test]
    fn diff_by_id_groups_attribute_changes() {
        let f = |id: u64, rank: i64, x: i32| DecodedFeature {
            id: Some(id),
            attrs: vec![
                ("class".into(), Value::String("cafe".into())),
                ("rank".into(), Value::Int(rank)),
            ],
            geometry: TileGeometry::Point(vec![[x, 0]]),
        };
        let l = |fs: Vec<DecodedFeature>| DecodedLayer {
            name: "poi".into(),
            extent: 4096,
            features: fs,
        };
        let a = [l(vec![
            f(1, 1, 0),
            f(2, 2, 0),
            f(3, 3, 0),
            f(4, 4, 0),
            f(5, 5, 0),
        ])];
        let b = [l(vec![
            f(1, 1, 0),
            f(2, 3, 0),
            f(3, 4, 0),
            f(4, 4, 9),
            f(6, 5, 0),
        ])];
        let d = diff_tile_by_id(&a, &b, "a", "b", 1);
        assert!(
            d.contains(
                "layer poi: 5 features in a, 5 in b; 3 differ by id, 1 only in a, 1 only in b\n"
            ),
            "{d}"
        );
        assert!(
            d.contains("       2 rank\n           id 2: rank 2 → 3\n"),
            "{d}"
        );
        assert!(!d.contains("id 3: rank"), "examples are limited: {d}");
        assert!(
            d.contains("       1 geometry\n           id 4: geometry [[0,0]] → [[9,0]]\n"),
            "{d}"
        );
        assert!(d.contains("  - {\"geometry\""), "{d}");
        assert!(d.contains("\"id\":6"), "{d}");
        assert!(d.ends_with("0 layers are the same\n"), "{d}");
        let same = diff_tile_by_id(&a, &a, "a", "a", 3);
        assert!(same.ends_with("1 layers are the same\n"), "{same}");
    }
}
