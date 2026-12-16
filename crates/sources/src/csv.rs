//! CSV reader. The first row holds column names. Naming columns in `lon` and `lat` makes points;
//! naming a column in `geometry` reads WKT / EWKT or hex WKB / EWKB from it (with neither, it is an
//! attribute-only table). Coordinates can be decimal degrees or DMS (`35°40'12.3"N`, `35:40:12.3`,
//! and the Japanese notations with kanji degree/minute/second marks and hemisphere prefixes).

use std::path::Path;

use anyhow::{Context, Result};

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options};
use crate::text_encoding;

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let encoding = match options.encoding {
        Some(e) => e,
        None => {
            let e = text_encoding::detect(std::io::BufReader::new(std::fs::File::open(path)?))?;
            if e != encoding_rs::UTF_8 {
                log::warn!(
                    "{}: not UTF-8; reading it as {} (set 'encoding' to change)",
                    path.display(),
                    e.name()
                );
            }
            e
        }
    };
    let decode = |b: &[u8]| -> String { encoding.decode_without_bom_handling(b).0.into_owned() };
    // `.tsv` defaults to tab (unless `delimiter` is set).
    let tsv = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("tsv"));
    let delimiter = match options.delimiter {
        b',' | 0 if tsv => b'\t',
        0 => b',',
        d => d,
    };
    // Rows whose column count differs from the header are read anyway (missing columns empty, extras
    // dropped, as in GDAL); they are counted and reported at the end.
    let open = || {
        ::csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .from_path(path)
    };
    // Decide column types first (one full pass): columns of all numbers or all booleans, else
    // strings.
    let text = column_is_text(open()?)?;
    let mut reader = open()?;
    let headers: Vec<String> = reader
        .byte_headers()?
        .iter()
        .map(|h| decode(h.strip_prefix(b"\xef\xbb\xbf").unwrap_or(h)))
        .collect();
    let col = |name: &Option<String>| -> Result<Option<usize>> {
        name.as_ref()
            .map(|n| {
                headers
                    .iter()
                    .position(|h| h == n)
                    .with_context(|| format!("no column '{n}' (columns: {})", headers.join(", ")))
            })
            .transpose()
    };
    let (lon, lat) = (col(&options.lon)?, col(&options.lat)?);
    let geometry = col(&options.geometry)?;
    // Unless set, the CRS comes from the first SRID (EWKT / EWKB) in the geometry column, else WGS84.
    let mut crs = options.crs;
    // Count of rows with unreadable positions, and an example.
    let mut unreadable = 0u64;
    let mut unreadable_example: Option<String> = None;
    let mut bad = crate::external::Unreadable::default();
    // Count of rows with a different column count, and the first one (row number, column count).
    let mut ragged = 0u64;
    let mut ragged_example: Option<(i64, usize)> = None;
    for (i, rec) in reader.byte_records().enumerate() {
        let row = i as i64 + 1;
        let rec = rec.with_context(|| format!("row {row}"))?;
        if rec.len() != headers.len() {
            ragged += 1;
            ragged_example.get_or_insert((row, rec.len()));
        }
        let geom_value = geometry
            .and_then(|i| rec.get(i))
            .map(decode)
            .filter(|v| !v.trim().is_empty());
        if crs.is_none() && geom_value.is_some() {
            crs = Some(
                geom_value
                    .as_deref()
                    .and_then(crate::wkt::srid)
                    .and_then(|s| Crs::from_epsg(s).ok())
                    .unwrap_or(Crs::Wgs84),
            );
        }
        let crs = crs.unwrap_or(Crs::Wgs84);
        let mut b = GeomBuilder::new(crs);
        if let Some(v) = &geom_value
            && let Err(e) = crate::wkt::read(v, &mut b)
        {
            // Rows with unreadable geometry are read without geometry.
            bad.note(|| format!("row {row}: {e:#}"));
            b = GeomBuilder::new(crs);
        }
        if let (Some(x), Some(y)) = (lon, lat) {
            let parse = |i: usize| {
                let v = rec.get(i)?;
                match std::str::from_utf8(v)
                    .ok()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                {
                    Some(d) => Some(Ok(d)),
                    None if v.iter().all(u8::is_ascii_whitespace) => None,
                    None => {
                        let text = decode(v);
                        Some(parse_degrees(&text).ok_or(text))
                    }
                }
            };
            match (parse(x), parse(y)) {
                (Some(Ok(x)), Some(Ok(y))) => {
                    b.coord(x, y);
                    b.end_points();
                }
                (Some(Err(bad)), _) | (_, Some(Err(bad))) => {
                    unreadable += 1;
                    unreadable_example.get_or_insert(bad);
                }
                _ => {}
            }
        }
        let (props, text) = headers
            .iter()
            .zip(rec.iter())
            .enumerate()
            .filter(|(i, (_, v))| {
                !v.is_empty() && Some(*i) != lon && Some(*i) != lat && Some(*i) != geometry
            })
            .map(|(i, (h, v))| ((h.clone(), decode(v)), text.get(i).copied().unwrap_or(true)))
            .unzip();
        f(ExternalFeature {
            id: row,
            props,
            text,
            geoms: b.finish(),
        })?;
    }
    if unreadable > 0 {
        log::warn!(
            "{}: {unreadable} rows have a longitude / latitude that is not a number or degrees-minutes-seconds \
             (e.g. '{}'); they have no position",
            path.display(),
            unreadable_example.unwrap_or_default()
        );
    }
    if let Some((row, n)) = ragged_example {
        log::warn!(
            "{}: {ragged} rows do not have the {} fields of the header (e.g. row {row} has {n}); \
             missing fields are empty and extra fields are dropped",
            path.display(),
            headers.len()
        );
    }
    bad.warn(path, "geometries");
    Ok(())
}

/// Parses degrees: decimal (`35.67`) and DMS (`35°40′12.3″`, `35°40'12.3"`, `35:40:12.3`,
/// `35 40 12.3`, or with Japanese kanji degree/minute/second marks). A leading or trailing
/// `N` `S` `E` `W`, or the Japanese words for north/south latitude and east/west longitude, sets
/// the sign. Full-width digits are accepted.
pub fn parse_degrees(s: &str) -> Option<f64> {
    // Full-width digits and symbols to half-width.
    let s: String = s
        .trim()
        .chars()
        .map(|c| match c {
            '０'..='９' | '．' | '－' | '：' | '　' => {
                char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)
            }
            _ => c,
        })
        .collect();
    let mut t = s.trim();
    let mut sign = 1.0;
    for (word, neg) in [
        ("北緯", false),
        ("南緯", true),
        ("東経", false),
        ("西経", true),
    ] {
        if let Some(r) = t.strip_prefix(word) {
            t = r.trim();
            if neg {
                sign = -1.0;
            }
        }
    }
    let hemi = |c: char| match c.to_ascii_uppercase() {
        'N' | 'E' => Some(1.0),
        'S' | 'W' => Some(-1.0),
        _ => None,
    };
    if let Some(h) = t.chars().next().and_then(hemi) {
        sign *= h;
        t = t[1..].trim();
    } else if let Some(h) = t.chars().last().and_then(hemi) {
        sign *= h;
        t = t[..t.len() - 1].trim();
    }
    if let Some(r) = t.strip_prefix('-') {
        sign = -sign;
        t = r.trim();
    }
    // Split into numbers at separators (degree / minute / second marks, `:`, whitespace).
    let parts: Vec<&str> = t
        .split(|c: char| {
            matches!(
                c,
                '度' | '分' | '秒' | '°' | '′' | '″' | '\'' | '"' | ':' | '’' | '”'
            ) || c.is_whitespace()
        })
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let nums: Vec<f64> = parts
        .iter()
        .map(|p| p.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0))
        .collect::<Option<_>>()?;
    // Minutes and seconds must be below 60.
    if nums.iter().skip(1).any(|v| *v >= 60.0) {
        return None;
    }
    let d = nums[0] + nums.get(1).unwrap_or(&0.0) / 60.0 + nums.get(2).unwrap_or(&0.0) / 3600.0;
    Some(sign * d)
}

/// Decides per column whether it is a string column; empty values are ignored. Numbers and booleans
/// are detected as in all_attributes (values that round-trip to the same string).
fn column_is_text(mut reader: ::csv::Reader<std::fs::File>) -> Result<Vec<bool>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Empty,
        Number,
        Bool,
        Text,
    }
    let kind_of = |v: &[u8]| -> Kind {
        let Ok(v) = std::str::from_utf8(v) else {
            return Kind::Text;
        };
        if v == "true" || v == "false" {
            return Kind::Bool;
        }
        if v.parse::<i64>().is_ok_and(|i| i.to_string() == v)
            || v.parse::<f64>()
                .is_ok_and(|d| d.is_finite() && d.to_string() == v)
        {
            return Kind::Number;
        }
        Kind::Text
    };
    let mut kinds = vec![Kind::Empty; reader.byte_headers()?.len()];
    let mut rec = ::csv::ByteRecord::new();
    let mut row = 0;
    while reader
        .read_byte_record(&mut rec)
        .with_context(|| format!("row {}", row + 1))?
    {
        row += 1;
        for (k, v) in kinds.iter_mut().zip(rec.iter()) {
            if *k == Kind::Text || v.is_empty() {
                continue;
            }
            let got = kind_of(v);
            *k = match *k {
                Kind::Empty => got,
                k if k == got => k,
                _ => Kind::Text,
            };
        }
    }
    Ok(kinds
        .into_iter()
        .map(|k| matches!(k, Kind::Text | Kind::Empty))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degrees() {
        let near = |s: &str, v: f64| {
            let got = parse_degrees(s).unwrap_or_else(|| panic!("{s}"));
            assert!((got - v).abs() < 1e-9, "{s}: {got} != {v}");
        };
        let v = 35.0 + 40.0 / 60.0 + 12.3 / 3600.0;
        near("35度40分12.3秒", v);
        near("35°40′12.3″", v);
        near("35°40'12.3\"N", v);
        near("N35°40'12.3\"", v);
        near("35:40:12.3", v);
        near("35 40 12.3", v);
        near("北緯35度40分12.3秒", v);
        near("３５度４０分１２．３秒", v);
        near("S35:40:12.3", -v);
        near("西経139.5", -139.5);
        near("139°30'W", -139.5);
        near("-35:30", -35.5);
        near("35度", 35.0);
        assert_eq!(parse_degrees("35度70分"), None);
        assert_eq!(parse_degrees("abc"), None);
        assert_eq!(parse_degrees("1:2:3:4"), None);
        assert_eq!(parse_degrees(""), None);
    }

    /// Rows with a different column count are read: missing columns are empty, extras are dropped.
    #[test]
    fn ragged_rows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("r.csv");
        std::fs::write(
            &p,
            "name,lon,lat,note\nA,141,43\nB,142,44,x,extra,more\nC,143,45,y\n",
        )
        .unwrap();
        let options = Options {
            lon: Some("lon".into()),
            lat: Some("lat".into()),
            ..Default::default()
        };
        let mut got = Vec::new();
        read(&p, &options, &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 3);
        let names =
            |f: &ExternalFeature| f.props.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        assert_eq!(names(&got[0]), ["name"]);
        assert_eq!(names(&got[1]), ["name", "note"]);
        assert_eq!(got[1].props[1].1, "x");
        assert!(got.iter().all(|f| f.geoms.points.len() == 1));
    }

    #[test]
    fn dms_columns_and_unreadable_rows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("p.csv");
        std::fs::write(
            &p,
            "名称,緯度,経度\nA,43度3分57秒,141度21分14秒\nB,不明,141\nC,,\n",
        )
        .unwrap();
        let options = Options {
            lon: Some("経度".into()),
            lat: Some("緯度".into()),
            ..Default::default()
        };
        let mut got = Vec::new();
        read(&p, &options, &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 3);
        let want = Crs::Wgs84.to_world(
            141.0 + 21.0 / 60.0 + 14.0 / 3600.0,
            43.0 + 3.0 / 60.0 + 57.0 / 3600.0,
        );
        assert_eq!(got[0].geoms.points, vec![want]);
        assert!(got[1].geoms.points.is_empty() && got[2].geoms.points.is_empty());
    }

    #[test]
    fn table_and_points() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.csv");
        std::fs::write(
            &p,
            "\u{feff}code,name,x,y\nA01,\"札幌, 駅\",141.35,43.06\nA02,,0,0\n",
        )
        .unwrap();
        let mut rows = Vec::new();
        let opts = Options {
            lon: Some("x".into()),
            lat: Some("y".into()),
            delimiter: b',',
            ..Default::default()
        };
        read(&p, &opts, &mut |f| {
            rows.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].props,
            vec![
                ("code".into(), "A01".into()),
                ("name".into(), "札幌, 駅".into())
            ]
        );
        assert_eq!(rows[0].geoms.points.len(), 1);
        assert_eq!(rows[1].props.len(), 1);
        assert_eq!(rows[1].id, 2);
    }

    #[test]
    fn geometry_column() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.csv");
        // Row 1 has empty geometry, row 2 EWKT with SRID (Japan Plane Rectangular CS IX), row 3 hex
        // WKB, row 4 unreadable WKT.
        let wkb = "0101000000000000000000F03F0000000000000040"; // POINT (1 2)
        std::fs::write(
            &p,
            format!(
                "name,geom\n空,\nA,\"SRID=6677;LINESTRING (0 0, 1000 0)\"\nB,{wkb}\n壊れた,LINESTRING (0 0 x)\n"
            ),
        )
        .unwrap();
        let mut rows = Vec::new();
        let opts = Options {
            geometry: Some("geom".into()),
            delimiter: b',',
            ..Default::default()
        };
        read(&p, &opts, &mut |f| {
            rows.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows[0].geoms.points.is_empty() && rows[0].geoms.lines.is_empty());
        // Rows with unreadable geometry are read without geometry.
        assert!(rows[3].geoms.lines.is_empty());
        assert_eq!(rows[3].props, vec![("name".into(), "壊れた".into())]);
        assert_eq!(rows[0].props, vec![("name".into(), "空".into())]);
        // The origin of zone IX is 36°N 139°50'E.
        let origin = Crs::Wgs84.to_world(139.0 + 50.0 / 60.0, 36.0);
        let near =
            |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
        let line = &rows[1].geoms.lines[0];
        assert!(near(line[0], origin), "{line:?} {origin:?}");
        assert!(line[1][0] > line[0][0]);
        // The CRS follows the first SRID (row 3 is also read as zone IX).
        let pt = rows[2].geoms.points[0];
        assert!(near(pt, origin), "{pt:?}");
    }

    #[test]
    fn column_types() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.csv");
        std::fs::write(
            &p,
            "zip,n,ok,mixed,blank\n060,1,true,1,\n7,2.5,false,true,\n12,,true,3,\n",
        )
        .unwrap();
        let mut rows = Vec::new();
        read(&p, &Options::default(), &mut |f| {
            rows.push(f);
            Ok(())
        })
        .unwrap();
        let text = |row: usize, k: &str| {
            let r = &rows[row];
            r.text[r.props.iter().position(|(a, _)| a == k).unwrap()]
        };
        // Columns with zero-padded values are all strings.
        assert!(text(1, "zip") && text(2, "zip"));
        assert!(!text(0, "n") && !text(1, "n"));
        assert!(!text(0, "ok"));
        assert!(text(0, "mixed") && text(1, "mixed"));
        assert_eq!(rows[2].props.len(), rows[2].text.len());
    }

    #[test]
    fn shift_jis() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sjis.csv");
        let text = "名称,経度,緯度\n\"札幌駅, 北口\",141.35,43.07\nｶﾀｶﾅ～,141,43\n";
        std::fs::write(&p, encoding_rs::SHIFT_JIS.encode(text).0).unwrap();
        let read_with = |encoding| {
            let mut rows = Vec::new();
            let opts = Options {
                lon: Some("経度".into()),
                lat: Some("緯度".into()),
                delimiter: b',',
                encoding,
                ..Default::default()
            };
            read(&p, &opts, &mut |f| {
                rows.push(f);
                Ok(())
            })
            .unwrap();
            rows
        };
        // Detected from content when not set.
        for encoding in [None, Some(encoding_rs::SHIFT_JIS)] {
            let rows = read_with(encoding);
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows[0].props,
                vec![("名称".to_string(), "札幌駅, 北口".to_string())]
            );
            assert_eq!(rows[1].props[0].1, "ｶﾀｶﾅ～");
            assert_eq!(rows[1].geoms.points.len(), 1);
        }
    }
}
