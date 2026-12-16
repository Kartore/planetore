//! Reads a polygon used as the output extent: an Osmosis polygon file (`.poly`, as used for Geofabrik
//! extracts) or the polygons of a vector file such as GeoJSON.

use std::path::Path;

use anyhow::{Context, Result, bail};
use planetore_core::geom::{Geometry, Point, lonlat_to_world};

use crate::external::{Format, Options, read_features};

/// Reads the polygons in `path` as a multipolygon in world coordinates.
pub fn read_polygon(path: &Path) -> Result<Geometry> {
    let is_poly = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("poly"));
    let polygons = if is_poly {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        parse_poly(&text).with_context(|| format!("parse {}", path.display()))?
    } else {
        let format = crate::infer_type(path)
            .and_then(Format::from_type)
            .with_context(|| format!("{} is not a .poly or vector file", path.display()))?;
        let mut polygons = Vec::new();
        read_features(
            format,
            path,
            &Options::parse(format, &Default::default())?,
            &mut |f| {
                polygons.extend(f.geoms.polygons);
                Ok(())
            },
        )
        .with_context(|| format!("read {}", path.display()))?;
        polygons
    };
    if polygons.is_empty() {
        bail!("{} has no polygons", path.display());
    }
    Ok(Geometry::Polygon(polygons))
}

/// Parses `.poly` text. Each section is one ring; sections whose name starts with `!` are holes.
/// A hole is attached to the outer polygon that contains its first point.
pub fn parse_poly(text: &str) -> Result<Vec<Vec<Vec<Point>>>> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.next().context("empty file")?;
    let mut outers: Vec<Vec<Vec<Point>>> = Vec::new();
    let mut holes: Vec<Vec<Point>> = Vec::new();
    loop {
        let name = lines.next().context("missing END")?;
        if name == "END" {
            break;
        }
        let mut ring: Vec<Point> = Vec::new();
        loop {
            let l = lines
                .next()
                .with_context(|| format!("section {name}: missing END"))?;
            if l == "END" {
                break;
            }
            let mut it = l.split_whitespace().map(str::parse::<f64>);
            let (Some(Ok(lon)), Some(Ok(lat))) = (it.next(), it.next()) else {
                bail!("section {name}: bad coordinates '{l}'");
            };
            ring.push(lonlat_to_world(lon, lat));
        }
        if ring.len() < 3 {
            bail!("section {name}: fewer than 3 points");
        }
        if ring.first() != ring.last() {
            ring.push(ring[0]);
        }
        if name.starts_with('!') {
            holes.push(ring);
        } else {
            outers.push(vec![ring]);
        }
    }
    for h in holes {
        if let Some(p) = outers.iter_mut().find(|p| contains(&p[0], h[0])) {
            p.push(h);
        }
    }
    Ok(outers)
}

/// Whether the point is inside the ring (even-odd rule).
fn contains(ring: &[Point], p: Point) -> bool {
    let mut inside = false;
    for w in ring.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]);
            if p[0] < x {
                inside = !inside;
            }
        }
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_poly_with_hole() {
        let text = "hokkaido\n1\n   1.390000E+02   4.100000E+01\n   1.460000E+02   4.100000E+01\n   \
                    1.460000E+02   4.600000E+01\n   1.390000E+02   4.600000E+01\nEND\n!2\n   140 42\n   \
                    141 42\n   141 43\n   140 42\nEND\n3\n 150 10\n 151 10\n 151 11\nEND\nEND\n";
        let p = parse_poly(text).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].len(), 2, "hole goes to the polygon that contains it");
        assert_eq!(p[0][0].len(), 5, "ring is closed");
        assert_eq!(p[0][0][0], lonlat_to_world(139.0, 41.0));
        assert_eq!(p[1].len(), 1);
        assert!(parse_poly("x\n1\n 1 2\n").is_err());
        assert!(parse_poly("x\n1\n 1 a\nEND\nEND\n").is_err());
    }
}
