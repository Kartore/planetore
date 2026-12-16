//! GeoPackage reader (SQLite; geometries are GeoPackage WKB read with geozero).
//!
//! - The table is chosen by `layer`; when omitted, the single table in `gpkg_contents` is used
//! - Attribute-only tables (data_type = attributes) can be read too, for joining attributes by key
//! - Feature IDs are the primary key (rowid if none)

use std::io::Cursor;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::external::{Crs, ExternalFeature, GeomBuilder, Options, fmt_f64};

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Names of feature tables (data_type = features).
pub fn feature_tables(path: &Path) -> Result<Vec<String>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {}", path.display()))?;
    let mut stmt = conn
        .prepare(
            "SELECT table_name FROM gpkg_contents WHERE data_type = 'features' ORDER BY table_name",
        )
        .context("read gpkg_contents (is this a GeoPackage?)")?;
    let tables = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(tables)
}

fn choose_table(conn: &Connection, options: &Options) -> Result<String> {
    let mut stmt = conn.prepare(
        "SELECT table_name FROM gpkg_contents WHERE data_type IN ('features', 'attributes') ORDER BY table_name",
    )?;
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()
        .context("read gpkg_contents (is this a GeoPackage?)")?;
    match &options.layer {
        Some(l) if tables.contains(l) => Ok(l.clone()),
        Some(l) => bail!("no table '{l}' (tables: {})", tables.join(", ")),
        None if tables.len() == 1 => Ok(tables[0].clone()),
        None => bail!(
            "choose a table with 'layer' (tables: {})",
            tables.join(", ")
        ),
    }
}

fn table_crs(conn: &Connection, srs_id: i64, path: &Path) -> Result<Crs> {
    // `definition` (WKT) is mandatory per spec but missing in some files; fall back to the code
    // alone.
    let row: Option<(String, i64, Option<String>)> = conn
        .query_row(
            "SELECT organization, organization_coordsys_id, definition FROM gpkg_spatial_ref_sys WHERE srs_id = ?1",
            [srs_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2).ok().flatten())),
        )
        .optional()
        .or_else(|_| {
            conn.query_row(
                "SELECT organization, organization_coordsys_id FROM gpkg_spatial_ref_sys WHERE srs_id = ?1",
                [srs_id],
                |r| Ok((r.get(0)?, r.get(1)?, None)),
            )
            .optional()
        })?;
    // Fall back to the definition WKT when the EPSG code is unknown (e.g. custom SRS IDs).
    let wkt = |def: &Option<String>| -> Option<Crs> {
        def.as_deref()
            .filter(|d| d.contains('['))
            .and_then(|d| Crs::from_wkt(d).ok())
    };
    match row {
        Some((org, code, def)) if org.eq_ignore_ascii_case("EPSG") => {
            Crs::from_epsg(code).or_else(|e| wkt(&def).ok_or(e))
        }
        Some((org, code, def)) if code > 0 => match wkt(&def) {
            Some(c) => Ok(c),
            None => bail!("CRS {org}:{code} is not supported"),
        },
        _ => {
            log::warn!(
                "{}: undefined CRS (srs_id {srs_id}); assuming EPSG:4326",
                path.display()
            );
            Ok(Crs::Wgs84)
        }
    }
}

pub fn read(
    path: &Path,
    options: &Options,
    f: &mut dyn FnMut(ExternalFeature) -> Result<()>,
) -> Result<()> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let table = choose_table(&conn, options)?;
    let geom: Option<(String, i64)> = conn
        .query_row(
            "SELECT column_name, srs_id FROM gpkg_geometry_columns WHERE table_name = ?1",
            [&table],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let crs = match (options.crs, &geom) {
        (Some(c), _) => c,
        (None, Some((_, srs))) => table_crs(&conn, *srs, path)?,
        (None, None) => Crs::Wgs84,
    };
    let geom_col = geom.map(|g| g.0);

    // Primary key column (INTEGER PRIMARY KEY aliases rowid) and boolean columns (stored as 0 / 1).
    let mut pk = None;
    let mut booleans = Vec::new();
    {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({})", quote(&table)))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let name: String = r.get(1)?;
            let ty: String = r.get(2)?;
            let is_pk: i64 = r.get(5)?;
            if ty.eq_ignore_ascii_case("BOOLEAN") {
                booleans.push(name.clone());
            }
            if is_pk == 1 {
                pk = Some(name);
            }
        }
    }
    let order = pk.as_deref().map(quote).unwrap_or_else(|| "rowid".into());
    // With bounds and a spatial index (rtree_<table>_<column>), read only rows whose bbox intersects.
    let filter = match (&options.bbox, &geom_col) {
        (Some(b), Some(col)) => {
            let rtree = format!("rtree_{table}_{col}");
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                    [&rtree],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if exists {
                let b = crs.bbox_from_lonlat(*b);
                format!(
                    " WHERE rowid IN (SELECT id FROM {} WHERE maxx >= {:?} AND minx <= {:?} AND maxy >= {:?} AND miny <= {:?})",
                    quote(&rtree),
                    b[0],
                    b[2],
                    b[1],
                    b[3]
                )
            } else {
                String::new()
            }
        }
        _ => String::new(),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT rowid AS __planetore_rowid, * FROM {}{filter} ORDER BY {order}",
        quote(&table)
    ))?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut bad = crate::external::Unreadable::default();
    while let Some(r) = rows.next()? {
        let mut id: i64 = r.get(0)?;
        let mut b = GeomBuilder::new(crs);
        let mut props = Vec::new();
        let mut text = Vec::new();
        for (i, name) in names.iter().enumerate().skip(1) {
            let v = r.get_ref(i)?;
            if Some(name) == geom_col.as_ref() {
                if let ValueRef::Blob(blob) = v {
                    // WKB follows the GeoPackage header ("GP", version, flags, SRS ID, envelope
                    // sized by the flags).
                    let header = match blob {
                        [b'G', b'P', _, flags, ..] => {
                            8 + [0, 32, 48, 48, 64]
                                .get(((flags >> 1) & 7) as usize)
                                .copied()
                                .unwrap_or(0)
                        }
                        _ => 0,
                    };
                    let read = crate::wkt::check_wkb_depth(blob.get(header..).unwrap_or_default())
                        .and_then(|()| {
                            Ok(geozero::wkb::process_gpkg_geom(
                                &mut Cursor::new(blob),
                                &mut b,
                            )?)
                        });
                    if let Err(e) = read {
                        // Rows with unreadable geometry are read without geometry.
                        bad.note(|| format!("row {id}: {e:#}"));
                        b = GeomBuilder::new(crs);
                    }
                }
                continue;
            }
            if Some(name) == pk.as_ref()
                && let ValueRef::Integer(i) = v
            {
                id = i;
                continue;
            }
            let s = match v {
                ValueRef::Null | ValueRef::Blob(_) => continue,
                // Same representation as GeoJSON and FlatGeobuf.
                ValueRef::Integer(i) if booleans.contains(name) => (i != 0).to_string(),
                ValueRef::Integer(i) => i.to_string(),
                ValueRef::Real(x) => fmt_f64(x),
                ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
            };
            props.push((name.clone(), s));
            text.push(matches!(v, ValueRef::Text(_)));
        }
        f(ExternalFeature {
            id,
            props,
            text,
            geoms: b.finish(),
        })?;
    }
    bad.warn(path, "geometries");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_geometries_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.gpkg");
        let conn = Connection::open(&p).unwrap();
        conn.execute_batch(
            "CREATE TABLE gpkg_contents (table_name TEXT, data_type TEXT);
             INSERT INTO gpkg_contents VALUES ('t', 'features');
             CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT, srs_id INTEGER);
             INSERT INTO gpkg_geometry_columns VALUES ('t', 'geom', 4326);
             CREATE TABLE gpkg_spatial_ref_sys (srs_id INTEGER, organization TEXT, organization_coordsys_id INTEGER);
             INSERT INTO gpkg_spatial_ref_sys VALUES (4326, 'EPSG', 4326);
             CREATE TABLE t (fid INTEGER PRIMARY KEY, name TEXT, geom BLOB);",
        )
        .unwrap();
        // GeoPackage header (no envelope) + WKB POINT (141 43)
        let mut good = vec![b'G', b'P', 0, 1, 0xE6, 0x10, 0, 0];
        good.extend([1, 1, 0, 0, 0]);
        good.extend(141f64.to_le_bytes());
        good.extend(43f64.to_le_bytes());
        let broken = good[..good.len() - 4].to_vec();
        let mut ins = conn.prepare("INSERT INTO t VALUES (?1, ?2, ?3)").unwrap();
        ins.execute(rusqlite::params![1, "a", broken]).unwrap();
        ins.execute(rusqlite::params![2, "b", good]).unwrap();
        drop(ins);
        drop(conn);
        let mut got = Vec::new();
        read(&p, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        assert_eq!(got.len(), 2);
        assert!(got[0].geoms.points.is_empty());
        assert_eq!(got[0].props, vec![("name".into(), "a".into())]);
        assert_eq!(got[1].geoms.points, vec![Crs::Wgs84.to_world(141.0, 43.0)]);
    }
    /// A CRS without an EPSG code (custom srs) is read from the definition WKT.
    #[test]
    fn custom_crs_from_definition() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.gpkg");
        let conn = Connection::open(&p).unwrap();
        let wkt = r#"PROJCS["RGF_1993_Lambert_93",GEOGCS["GCS_RGF_1993",DATUM["D_RGF_1993",SPHEROID["GRS_1980",6378137.0,298.257222101]],PRIMEM["Greenwich",0.0],UNIT["Degree",0.0174532925199433]],PROJECTION["Lambert_Conformal_Conic"],PARAMETER["False_Easting",700000.0],PARAMETER["False_Northing",6600000.0],PARAMETER["Central_Meridian",3.0],PARAMETER["Standard_Parallel_1",49.0],PARAMETER["Standard_Parallel_2",44.0],PARAMETER["Latitude_Of_Origin",46.5],UNIT["Meter",1.0]]"#;
        conn.execute_batch(
            "CREATE TABLE gpkg_contents (table_name TEXT, data_type TEXT);
             INSERT INTO gpkg_contents VALUES ('t', 'features');
             CREATE TABLE gpkg_geometry_columns (table_name TEXT, column_name TEXT, srs_id INTEGER);
             INSERT INTO gpkg_geometry_columns VALUES ('t', 'geom', 100001);
             CREATE TABLE gpkg_spatial_ref_sys (srs_id INTEGER, organization TEXT, organization_coordsys_id INTEGER, definition TEXT);
             CREATE TABLE t (fid INTEGER PRIMARY KEY, geom BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gpkg_spatial_ref_sys VALUES (100001, 'NONE', 100001, ?1)",
            [wkt],
        )
        .unwrap();
        let mut point = vec![b'G', b'P', 0, 1, 0xA1, 0x86, 0x01, 0];
        point.extend([1, 1, 0, 0, 0]);
        point.extend(700_000f64.to_le_bytes());
        point.extend(6_600_000f64.to_le_bytes());
        conn.execute("INSERT INTO t VALUES (1, ?1)", [point])
            .unwrap();
        drop(conn);
        let mut got = Vec::new();
        read(&p, &Options::default(), &mut |f| {
            got.push(f);
            Ok(())
        })
        .unwrap();
        let a = got[0].geoms.points[0];
        let b = Crs::Wgs84.to_world(3.0, 46.5);
        assert!(
            (a[0] - b[0]).abs() < 1e-10 && (a[1] - b[1]).abs() < 1e-10,
            "{a:?} {b:?}"
        );
    }
}
