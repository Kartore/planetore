//! Reads geometries from strings (WKT / EWKT and hex WKB / EWKB); used for CSV geometry columns.
//!
//! - WKT: POINT / LINESTRING / POLYGON / MULTI* / GEOMETRYCOLLECTION. Z and M are dropped. A
//!   `SRID=4326;` prefix (EWKT) is accepted
//! - Hex: e.g. PostGIS's default output (`0101000020E6100000...`). The SRID is returned if present

use anyhow::{Context, Result, bail};

use crate::external::GeomBuilder;

/// SRID in the value (EWKT `SRID=n;` or EWKB SRID), or None.
pub fn srid(value: &str) -> Option<i64> {
    let v = value.trim();
    if let Some(rest) = strip_prefix_ci(v, "SRID=") {
        return rest.split(';').next()?.trim().parse().ok();
    }
    let bytes = hex_bytes(v).ok()?;
    ewkb_srid(&bytes)
}

/// Checks that nesting such as GEOMETRYCOLLECTION in WKB (including EWKB and ISO Z / M) is not deeper
/// than [`MAX_DEPTH`]. geozero reads recursively, so this stops overly deep input before the stack
/// overflows. Unparseable parts are let through (geozero reports them).
pub(crate) fn check_wkb_depth(b: &[u8]) -> Result<()> {
    let mut i = 0usize;
    // Remaining child counts of the open containers.
    let mut stack: Vec<u32> = Vec::new();
    loop {
        let Some(&order) = b.get(i) else {
            return Ok(());
        };
        let le = order == 1;
        let u32_at = |j: usize| -> Option<u32> {
            let s: [u8; 4] = b.get(j..j.checked_add(4)?)?.try_into().ok()?;
            Some(if le {
                u32::from_le_bytes(s)
            } else {
                u32::from_be_bytes(s)
            })
        };
        let Some(t) = u32_at(i + 1) else {
            return Ok(());
        };
        i += 5;
        let (mut z, mut m) = (t & 0x8000_0000 != 0, t & 0x4000_0000 != 0);
        if t & 0x2000_0000 != 0 {
            i += 4;
        }
        let iso = t & 0x0fff_ffff;
        match iso / 1000 {
            1 => z = true,
            2 => m = true,
            3 => (z, m) = (true, true),
            _ => {}
        }
        let pt = 8 * (2 + z as usize + m as usize);
        let skip = |i: usize, n: u32| i.saturating_add(4).saturating_add(n as usize * pt);
        let mut children = 0;
        match iso % 1000 {
            1 => i += pt,
            2 => {
                let Some(n) = u32_at(i) else { return Ok(()) };
                i = skip(i, n);
            }
            3 => {
                let Some(rings) = u32_at(i) else {
                    return Ok(());
                };
                i += 4;
                for _ in 0..rings {
                    let Some(n) = u32_at(i) else { return Ok(()) };
                    i = skip(i, n);
                }
            }
            4..=7 => {
                let Some(n) = u32_at(i) else { return Ok(()) };
                i += 4;
                children = n;
            }
            _ => return Ok(()),
        }
        if children > 0 {
            if stack.len() >= MAX_DEPTH {
                bail!("geometry collection nested deeper than {MAX_DEPTH}");
            }
            stack.push(children);
            continue;
        }
        // One geometry done: close containers whose children are all read.
        loop {
            let Some(left) = stack.last_mut() else {
                return Ok(());
            };
            *left -= 1;
            if *left > 0 {
                break;
            }
            stack.pop();
        }
    }
}

/// Reads a value (WKT or hex WKB) into `b`.
pub fn read(value: &str, b: &mut GeomBuilder) -> Result<()> {
    let v = value.trim();
    if v.is_empty() {
        return Ok(());
    }
    if v.bytes().all(|c| c.is_ascii_hexdigit()) {
        let bytes = hex_bytes(v)?;
        check_wkb_depth(&bytes)?;
        return geozero::wkb::process_ewkb_geom(&mut std::io::Cursor::new(bytes), b)
            .context("read WKB");
    }
    let v = match strip_prefix_ci(v, "SRID=") {
        Some(rest) => rest.split_once(';').map(|(_, g)| g).unwrap_or(""),
        None => v,
    };
    let mut p = Parser {
        s: v.as_bytes(),
        i: 0,
        depth: 0,
    };
    p.geometry(b)?;
    p.ws();
    if p.i != p.s.len() {
        bail!("unexpected text after the geometry at {}", p.i);
    }
    Ok(())
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix))
        .then(|| &s[prefix.len()..])
}

fn hex_bytes(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.len() < 10 {
        bail!("not hex WKB");
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).context("not hex WKB"))
        .collect()
}

/// EWKB SRID (the 4 bytes after the type when the type has the 0x20000000 bit).
fn ewkb_srid(b: &[u8]) -> Option<i64> {
    let le = *b.first()? == 1;
    let u32_at = |i: usize| -> Option<u32> {
        let w: [u8; 4] = b.get(i..i + 4)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(w)
        } else {
            u32::from_be_bytes(w)
        })
    };
    let ty = u32_at(1)?;
    (ty & 0x2000_0000 != 0).then(|| u32_at(5).map(|s| s as i64))?
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    /// GEOMETRYCOLLECTION nesting depth (bounded so deep input cannot overflow the stack).
    depth: usize,
}

/// Maximum GEOMETRYCOLLECTION nesting.
const MAX_DEPTH: usize = 64;

impl Parser<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    fn word(&mut self) -> String {
        self.ws();
        let start = self.i;
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[start..self.i]).to_ascii_uppercase()
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> Result<()> {
        if self.peek() != Some(c) {
            bail!("expected '{}' at {}", c as char, self.i);
        }
        self.i += 1;
        Ok(())
    }

    /// Reads `(`. Returns false for `EMPTY`.
    fn open(&mut self) -> Result<bool> {
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            let w = self.word();
            if w == "EMPTY" {
                return Ok(false);
            }
            bail!("unexpected '{w}'");
        }
        self.eat(b'(')?;
        Ok(true)
    }

    fn number(&mut self) -> Result<f64> {
        self.ws();
        let start = self.i;
        while self
            .s
            .get(self.i)
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.' | b'e' | b'E'))
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()
            .and_then(|t| t.parse().ok())
            .with_context(|| format!("expected a number at {start}"))
    }

    /// One coordinate (`x y [z [m]]`); z and m are dropped.
    fn coord(&mut self, b: &mut GeomBuilder) -> Result<()> {
        let x = self.number()?;
        let y = self.number()?;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'.'))
        {
            self.number()?;
        }
        b.coord(x, y);
        Ok(())
    }

    /// Coordinate list `(x y, x y, ...)`.
    fn coords(&mut self, b: &mut GeomBuilder) -> Result<bool> {
        if !self.open()? {
            return Ok(false);
        }
        loop {
            self.coord(b)?;
            if self.peek() == Some(b',') {
                self.i += 1;
                continue;
            }
            self.eat(b')')?;
            return Ok(true);
        }
    }

    /// Reads a list `(...), (...)` with `item`.
    fn list(&mut self, mut item: impl FnMut(&mut Self) -> Result<()>) -> Result<()> {
        if !self.open()? {
            return Ok(());
        }
        loop {
            item(self)?;
            if self.peek() == Some(b',') {
                self.i += 1;
                continue;
            }
            return self.eat(b')');
        }
    }

    fn polygon(&mut self, b: &mut GeomBuilder) -> Result<()> {
        b.begin_polygon();
        self.list(|p| {
            p.coords(b)?;
            b.end_line();
            Ok(())
        })?;
        b.end_polygon();
        Ok(())
    }

    fn geometry(&mut self, b: &mut GeomBuilder) -> Result<()> {
        let tag = self.word();
        // Z / M / ZM (`POINT Z (...)`, also the joined form `POINTZ`)
        const TYPES: [&str; 7] = [
            "POINT",
            "LINESTRING",
            "POLYGON",
            "MULTIPOINT",
            "MULTILINESTRING",
            "MULTIPOLYGON",
            "GEOMETRYCOLLECTION",
        ];
        let tag = TYPES
            .iter()
            .find(|t| {
                tag.strip_prefix(**t)
                    .is_some_and(|rest| matches!(rest, "" | "Z" | "M" | "ZM"))
            })
            .map_or(tag.clone(), |t| t.to_string());
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            let save = self.i;
            let w = self.word();
            if !matches!(w.as_str(), "Z" | "M" | "ZM") {
                self.i = save;
            }
        }
        match tag.as_str() {
            "POINT" => {
                if self.coords(b)? {
                    b.end_points();
                }
            }
            "LINESTRING" => {
                if self.coords(b)? {
                    b.end_line();
                }
            }
            "POLYGON" => self.polygon(b)?,
            "MULTIPOINT" => {
                // Accepts both `MULTIPOINT ((1 2), (3 4))` and `MULTIPOINT (1 2, 3 4)`.
                self.list(|p| {
                    if p.peek() == Some(b'(') {
                        p.coords(b)?;
                    } else {
                        p.coord(b)?;
                    }
                    Ok(())
                })?;
                b.end_points();
            }
            "MULTILINESTRING" => self.list(|p| {
                if p.coords(b)? {
                    b.end_line();
                }
                Ok(())
            })?,
            "MULTIPOLYGON" => self.list(|p| p.polygon(b))?,
            "GEOMETRYCOLLECTION" => {
                if self.depth >= MAX_DEPTH {
                    bail!("GEOMETRYCOLLECTION nested deeper than {MAX_DEPTH}");
                }
                self.depth += 1;
                self.list(|p| p.geometry(b))?;
                self.depth -= 1;
            }
            t => bail!("unknown geometry type '{t}'"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external::Crs;

    fn geoms(v: &str) -> crate::external::Geoms {
        let mut b = GeomBuilder::new(Crs::Wgs84);
        read(v, &mut b).unwrap();
        b.finish()
    }

    #[test]
    fn wkt() {
        let g = geoms("POINT (141.35 43.06)");
        assert_eq!(g.points.len(), 1);
        let g = geoms("point z (141 43 5)");
        assert_eq!(g.points.len(), 1);
        let g = geoms("MULTIPOINT ((141 43), (142 44))");
        assert_eq!(g.points.len(), 2);
        let g = geoms("MULTIPOINT (141 43, 142 44, 143 45)");
        assert_eq!(g.points.len(), 3);
        let g = geoms("LINESTRING(141 43,142 44)");
        assert_eq!(g.lines.len(), 1);
        let g = geoms("MULTILINESTRING ((141 43, 142 44), (143 45, 144 46))");
        assert_eq!(g.lines.len(), 2);
        let g = geoms(
            "POLYGON ((141 43, 142 43, 142 44, 141 44, 141 43), (141.2 43.2, 141.2 43.4, 141.4 43.4, 141.2 43.2))",
        );
        assert_eq!(g.polygons.len(), 1);
        assert_eq!(g.polygons[0].len(), 2);
        let g = geoms(
            "SRID=4326;MULTIPOLYGON (((141 43, 142 43, 142 44, 141 43)), ((143 43, 144 43, 144 44, 143 43)))",
        );
        assert_eq!(g.polygons.len(), 2);
        let g = geoms("GEOMETRYCOLLECTION (POINT (141 43), LINESTRING (141 43, 142 44))");
        assert_eq!((g.points.len(), g.lines.len()), (1, 1));
        let g = geoms("POINT EMPTY");
        assert!(g.is_empty());
        let g = geoms("LINESTRING M (141 43 1, 142 44 2)");
        assert_eq!(g.lines.len(), 1);
        let mut b = GeomBuilder::new(Crs::Wgs84);
        assert!(read("POINT (141 43", &mut b).is_err());
        assert!(read("CIRCLE (1 2)", &mut b).is_err());
        assert_eq!(srid("SRID=6677;POINT (1 2)"), Some(6677));
        assert_eq!(srid("POINT (1 2)"), None);
    }

    #[test]
    fn deep_collections_are_an_error() {
        let n = 100_000;
        let v = format!(
            "{}POINT (1 2){}",
            "GEOMETRYCOLLECTION (".repeat(n),
            ")".repeat(n)
        );
        let mut b = GeomBuilder::new(Crs::Wgs84);
        let e = read(&v, &mut b).unwrap_err().to_string();
        assert!(e.contains("nested"), "{e}");
        let ok = format!(
            "{}POINT (1 2){}",
            "GEOMETRYCOLLECTION (".repeat(3),
            ")".repeat(3)
        );
        assert_eq!(geoms(&ok).points.len(), 1);
    }

    #[test]
    fn deep_wkb_is_an_error() {
        // Nested GEOMETRYCOLLECTIONs (7, little-endian), one per level, with a point at the bottom.
        let wkb = |n: usize| {
            let mut v = Vec::new();
            for _ in 0..n {
                v.push(1u8);
                v.extend(7u32.to_le_bytes());
                v.extend(1u32.to_le_bytes());
            }
            v.push(1);
            v.extend(1u32.to_le_bytes());
            v.extend(1f64.to_le_bytes());
            v.extend(2f64.to_le_bytes());
            v
        };
        let e = check_wkb_depth(&wkb(100_000)).unwrap_err().to_string();
        assert!(e.contains("nested"), "{e}");
        check_wkb_depth(&wkb(3)).unwrap();
        let hex: String = wkb(3).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(geoms(&hex).points.len(), 1);
        // Once the child count is consumed, what follows is the next sibling (no nesting after a
        // 2-point multipoint).
        let mut v = vec![1u8];
        v.extend(4u32.to_le_bytes());
        v.extend(2u32.to_le_bytes());
        for _ in 0..2 {
            v.push(1);
            v.extend(1u32.to_le_bytes());
            v.extend([0u8; 16]);
        }
        check_wkb_depth(&v).unwrap();
    }

    #[test]
    fn hex_wkb() {
        // PostGIS: SELECT ST_AsEWKB('SRID=4326;POINT(141 43)')
        let ewkb = "0101000020E61000000000000000A061400000000000804540";
        assert_eq!(srid(ewkb), Some(4326));
        let g = geoms(ewkb);
        assert_eq!(g.points.len(), 1);
        let p = planetore_core::geom::lonlat_to_world(141.0, 43.0);
        assert!((g.points[0][0] - p[0]).abs() < 1e-12 && (g.points[0][1] - p[1]).abs() < 1e-12);
        // WKB without SRID
        let wkb = "01010000000000000000A061400000000000804540";
        assert_eq!(srid(wkb), None);
        assert_eq!(geoms(wkb).points.len(), 1);
    }
}
