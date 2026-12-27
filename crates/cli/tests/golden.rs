//! Golden tests: build PMTiles from a small PBF (around Sapporo Station) and external data, and
//! compare the output tile contents with snapshots.
//!
//! `minimal_sapporo`: the examples/minimal schema (OSM roads only)
//! `external_sapporo`: tests/fixtures/external/schema.yaml (OSM plus GeoJSON and CSV, table joins)
//! `openmaptiles_yaml_matches_plugin`: the OMT YAML and plugin versions produce the same tiles
//!
//! Update snapshots with `UPDATE_SNAPSHOTS=1 cargo test -p planetore-cli --test golden`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use planetore_core::mvt::{DecodedLayer, decode_tile};
use planetore_core::pmtiles::{PmtilesReader, gunzip};
use planetore_core::{TileCoord, TileGeometry};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Builds examples/minimal from the Sapporo Station PBF.
fn build(dir: &Path, name: &str, extra: &[&str]) -> PathBuf {
    let osm = format!(
        "osm={}",
        root().join("tests/fixtures/sapporo.osm.pbf").display()
    );
    let mut args = vec!["--source", osm.as_str()];
    args.extend_from_slice(extra);
    build_schema(
        &root().join("examples/minimal/schema.yaml"),
        dir,
        name,
        &args,
    )
}

/// Runs planetore build and returns the output path. Adds `--bounds world` unless `--bounds` is
/// given (the Sapporo fixture has header bounds, but snapshots are taken without bounds clipping).
fn build_schema(schema: &Path, dir: &Path, name: &str, extra: &[&str]) -> PathBuf {
    let out = dir.join(name);
    let world: &[&str] = if extra.contains(&"--bounds") {
        &[]
    } else {
        &["--bounds", "world"]
    };
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(schema)
        .arg("-o")
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir)
        .args(extra)
        .args(world)
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore build failed");
    out
}

fn fnv(s: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn geom_summary(g: &TileGeometry) -> String {
    match g {
        TileGeometry::Point(p) => format!("Point n={}", p.len()),
        TileGeometry::Line(ls) => format!(
            "Line parts={} pts={}",
            ls.len(),
            ls.iter().map(|l| l.len()).sum::<usize>()
        ),
        TileGeometry::Polygon(ps) => format!(
            "Polygon polys={} rings={}",
            ps.len(),
            ps.iter().map(|p| p.len()).sum::<usize>()
        ),
    }
}

fn feature_lines(layers: &[DecodedLayer]) -> Vec<String> {
    let mut out = Vec::new();
    for l in layers {
        for f in &l.features {
            let attrs: Vec<String> = f.attrs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            out.push(format!(
                "{} id={} {} | {} geom#{:016x}",
                l.name,
                f.id.unwrap_or(0),
                attrs.join(" "),
                geom_summary(&f.geometry),
                fnv(&format!("{:?}", f.geometry))
            ));
        }
    }
    out
}

/// z14 tile at Sapporo Station.
const DETAIL: TileCoord = TileCoord::new(14, 14625, 6016);

/// Snapshot body: a summary of all tiles plus every feature of one tile ([`DETAIL`]).
fn snapshot(path: &Path) -> String {
    let r = PmtilesReader::open(path).unwrap();
    let h = &r.header;
    let mut s = String::new();
    writeln!(
        s,
        "tiles={} entries={} contents={} zoom={}..{} clustered={}",
        h.addressed_tiles, h.tile_entries, h.tile_contents, h.min_zoom, h.max_zoom, h.clustered
    )
    .unwrap();
    writeln!(
        s,
        "bounds_e7={},{},{},{} center_e7={},{} z{}",
        h.min_lon_e7,
        h.min_lat_e7,
        h.max_lon_e7,
        h.max_lat_e7,
        h.center_lon_e7,
        h.center_lat_e7,
        h.center_zoom
    )
    .unwrap();
    // The build commit changes per commit, so keep it out of snapshots, and the version too, so that
    // a release only changes Cargo.toml.
    let mut meta = r.metadata().unwrap();
    let m = meta.as_object_mut().unwrap();
    m.remove("planetore:githash");
    let generator = m.get_mut("generator").unwrap();
    assert_eq!(
        generator.as_str(),
        Some(concat!("planetore ", env!("CARGO_PKG_VERSION")))
    );
    *generator = "planetore VERSION".into();
    writeln!(s, "metadata={meta}").unwrap();
    writeln!(s).unwrap();
    let mut detail = None;
    for (tile, data) in r.tiles().unwrap() {
        let layers = decode_tile(&gunzip(data).unwrap()).unwrap();
        let lines = feature_lines(&layers);
        let mut classes: BTreeMap<String, usize> = BTreeMap::new();
        for l in &layers {
            for f in &l.features {
                let c = f
                    .attrs
                    .iter()
                    .find(|(k, _)| k == "class")
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default();
                *classes.entry(c).or_default() += 1;
            }
        }
        let classes: Vec<String> = classes.iter().map(|(k, v)| format!("{k}:{v}")).collect();
        writeln!(
            s,
            "{tile} layers={} features={} content#{:016x} [{}]",
            layers
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>()
                .join(","),
            lines.len(),
            fnv(&lines.join("\n")),
            classes.join(" ")
        )
        .unwrap();
        if tile == DETAIL {
            detail = Some(lines);
        }
    }
    let detail = detail.expect("the detail tile is missing");
    writeln!(s, "\n# {DETAIL}").unwrap();
    for l in detail {
        writeln!(s, "{l}").unwrap();
    }
    s
}

#[test]
fn minimal_sapporo() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    check_snapshot(&snapshot(&out), "minimal_sapporo.txt");
}

fn external_schema() -> PathBuf {
    root().join("tests/fixtures/external/schema.yaml")
}

#[test]
fn external_sapporo() {
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    check_snapshot(&snapshot(&out), "external_sapporo.txt");
}

/// The same data from GeoJSON, FlatGeobuf or GeoPackage gives byte-identical output (`type` is
/// omitted, so the format follows the extension).
#[test]
fn external_formats_are_interchangeable() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::read(build_schema(
        &external_schema(),
        dir.path(),
        "geojson.pmtiles",
        &[],
    ))
    .unwrap();
    for ext in ["fgb", "gpkg"] {
        let src = format!(
            "areas={}",
            root()
                .join(format!("tests/fixtures/external/areas.{ext}"))
                .display()
        );
        let out = build_schema(
            &external_schema(),
            dir.path(),
            &format!("{ext}.pmtiles"),
            &["--source", &src, "--threads", "2"],
        );
        assert!(
            base == std::fs::read(out).unwrap(),
            "{ext} differs from geojson"
        );
    }
    // Gzipped files give the same result (decompressed on read).
    let gz = dir.path().join("areas.geojson.gz");
    let plain = std::fs::read(root().join("tests/fixtures/external/areas.geojson")).unwrap();
    std::fs::write(&gz, planetore_core::pmtiles::gzip(&plain)).unwrap();
    let src = format!("areas={}", gz.display());
    let out = build_schema(
        &external_schema(),
        dir.path(),
        "gz.pmtiles",
        &["--source", &src],
    );
    assert!(base == std::fs::read(out).unwrap(), "geojson.gz differs");
    // The extraction directory (inside --tmp-dir) is removed when the build ends.
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("planetore-zip-")
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// A schema written as YAML or JSON (from stdin) gives byte-identical output.
#[test]
fn schema_formats_are_interchangeable() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::read(build(dir.path(), "yaml.pmtiles", &[])).unwrap();
    let osm = format!(
        "osm={}",
        root().join("tests/fixtures/sapporo.osm.pbf").display()
    );

    // JSON from stdin
    let yaml = std::fs::read_to_string(root().join("examples/minimal/schema.yaml")).unwrap();
    let v: serde_json::Value = yaml_serde::from_str(&yaml).unwrap();
    let json = serde_json::to_string_pretty(&v).unwrap();
    let out = dir.path().join("stdin.pmtiles");
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["build", "-", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .args(["--source", &osm, "--bounds", "world"])
        .env("RUST_LOG", "warn")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run planetore");
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), json.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "build from stdin failed");
    assert!(
        base == std::fs::read(&out).unwrap(),
        "JSON from stdin differs from YAML"
    );
}

fn check_snapshot(got: &str, name: &str) {
    let path = root().join("tests/snapshots").join(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want =
        std::fs::read_to_string(&path).expect("snapshot is missing: run with UPDATE_SNAPSHOTS=1");
    if got != want {
        let diff: Vec<String> = want
            .lines()
            .zip(got.lines())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(10)
            .map(|(i, (a, b))| format!("line {}:\n  - {a}\n  + {b}", i + 1))
            .collect();
        panic!(
            "output differs from {} ({} vs {} lines)\n{}\nrun with UPDATE_SNAPSHOTS=1 if the change is intended",
            path.display(),
            want.lines().count(),
            got.lines().count(),
            diff.join("\n")
        );
    }
}

/// Output is byte-identical regardless of thread count, node store and number of sort chunks.
#[test]
fn output_is_deterministic() {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::read(build(dir.path(), "base.pmtiles", &[])).unwrap();
    for (name, extra) in [
        ("threads1.pmtiles", &["--threads", "1"][..]),
        ("sparse.pmtiles", &["--node-store", "sparse"][..]),
        ("sorted.pmtiles", &["--node-store", "sorted"][..]),
        ("spill.pmtiles", &["--sort-chunk-size", "16K"][..]),
    ] {
        let other = std::fs::read(build(dir.path(), name, extra)).unwrap();
        assert!(base == other, "{name} differs from the default build");
    }
}

/// A `.mbtiles` output path writes MBTiles with the same tiles as PMTiles.
#[test]
fn mbtiles_has_the_same_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let pm = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let mb = build_schema(&external_schema(), dir.path(), "out.mbtiles", &[]);
    let pm = PmtilesReader::open(&pm).unwrap();
    let pm_tiles: Vec<(TileCoord, Vec<u8>)> = pm
        .tiles()
        .unwrap()
        .into_iter()
        .map(|(t, d)| (t, d.to_vec()))
        .collect();
    let mb = planetore_core::mbtiles::Reader::open(&mb).unwrap();
    let mb_tiles = mb.tiles().unwrap();
    assert!(!pm_tiles.is_empty());
    assert!(pm_tiles == mb_tiles, "tiles differ");
    let meta: BTreeMap<String, String> = mb.metadata().unwrap().into_iter().collect();
    let pm_meta = pm.metadata().unwrap();
    assert_eq!(meta["format"], "pbf");
    assert_eq!(meta["name"], pm_meta["name"].as_str().unwrap());
    assert_eq!(meta["maxzoom"], pm.header.max_zoom.to_string());
    let json: serde_json::Value = serde_json::from_str(&meta["json"]).unwrap();
    assert_eq!(json["vector_layers"], pm_meta["vector_layers"]);
    // inspect reads MBTiles too
    let run = |args: &[&std::ffi::OsStr]| -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore");
        assert!(out.status.success(), "{args:?} failed");
        String::from_utf8(out.stdout).unwrap()
    };
    let (pm_path, mb_path) = (
        dir.path().join("out.pmtiles"),
        dir.path().join("out.mbtiles"),
    );
    let tile = format!("{}", pm_tiles.last().unwrap().0);
    let inspect = |p: &Path| {
        run(&[
            "inspect".as_ref(),
            p.as_os_str(),
            "--tile".as_ref(),
            tile.as_ref(),
        ])
    };
    assert_eq!(inspect(&pm_path), inspect(&mb_path));
    // Converting back to PMTiles gives the same tiles and metadata
    let back = dir.path().join("back.pmtiles");
    run(&["convert".as_ref(), mb_path.as_os_str(), back.as_os_str()]);
    let back = PmtilesReader::open(&back).unwrap();
    let back_tiles: Vec<(TileCoord, Vec<u8>)> = back
        .tiles()
        .unwrap()
        .into_iter()
        .map(|(t, d)| (t, d.to_vec()))
        .collect();
    assert!(back_tiles == pm_tiles, "converted tiles differ");
    assert_eq!(back.metadata().unwrap(), pm_meta);
    assert_eq!(back.header.max_zoom, pm.header.max_zoom);
    // No temp files are left
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Reads (tile, layer name, feature) for every tile.
fn all_features(path: &Path) -> Vec<(TileCoord, String, planetore_core::mvt::DecodedFeature)> {
    let r = PmtilesReader::open(path).unwrap();
    let mut out = Vec::new();
    for (tile, data) in r.tiles().unwrap() {
        for l in decode_tile(&gunzip(data).unwrap()).unwrap() {
            for f in l.features {
                out.push((tile, l.name.clone(), f));
            }
        }
    }
    out
}

/// Writes a fictional sea (a lon/lat rectangle) as a Shapefile.
fn write_sea(path: &Path, [w, s, e, n]: [f64; 4]) {
    use shapefile::dbase::{FieldName, FieldValue, Record, TableWriterBuilder};
    use shapefile::{Point, Polygon, PolygonRing, Writer};
    let table =
        TableWriterBuilder::new().add_character_field(FieldName::try_from("class").unwrap(), 10);
    let mut wr = Writer::from_path(path, table).unwrap();
    let ring = vec![
        Point::new(w, s),
        Point::new(w, n),
        Point::new(e, n),
        Point::new(e, s),
        Point::new(w, s),
    ];
    let mut rec = Record::default();
    rec.insert("class".into(), FieldValue::Character(Some("ocean".into())));
    wr.write_shape_and_record(&Polygon::with_rings(vec![PolygonRing::Outer(ring)]), &rec)
        .unwrap();
}

/// Whether two segments cross other than at endpoints.
fn segments_cross(a: [i32; 2], b: [i32; 2], c: [i32; 2], d: [i32; 2]) -> bool {
    let o = |p: [i32; 2], q: [i32; 2], r: [i32; 2]| {
        ((q[0] - p[0]) as i64 * (r[1] - p[1]) as i64 - (q[1] - p[1]) as i64 * (r[0] - p[0]) as i64)
            .signum()
    };
    o(a, b, c) * o(a, b, d) < 0 && o(c, d, a) * o(c, d, b) < 0
}

fn self_intersects(rings: &[Vec<[i32; 2]>]) -> bool {
    let segs: Vec<([i32; 2], [i32; 2])> = rings
        .iter()
        .flat_map(|r| r.windows(2).map(|w| (w[0], w[1])))
        .collect();
    (0..segs.len()).any(|i| {
        (i + 1..segs.len()).any(|j| segments_cross(segs[i].0, segs[i].1, segs[j].0, segs[j].1))
    })
}

const SEA: [f64; 4] = [141.29, 43.00, 141.40, 43.07];

/// Writes a PBF as OSM XML (for `osm_xml_matches_pbf`), appending a way marked as deleted in JOSM.
fn write_osm_xml(pbf: &Path, out: &mut impl std::io::Write) {
    use osmpbf::{Element, ElementReader, RelMemberType};
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\n', "&#10;")
    }
    fn tags<'a>(tags: impl Iterator<Item = (&'a str, &'a str)>) -> String {
        tags.map(|(k, v)| format!("  <tag k=\"{}\" v=\"{}\"/>\n", esc(k), esc(v)))
            .collect()
    }
    let mut xml = String::from("<?xml version='1.0' encoding='UTF-8'?>\n<osm version=\"0.6\">\n");
    let mut first_nodes = Vec::new();
    ElementReader::from_path(pbf)
        .unwrap()
        .for_each(|e| {
            let (kind, id, body, attrs) = match e {
                Element::Node(n) => (
                    "node",
                    n.id(),
                    tags(n.tags()),
                    format!(" lat=\"{:.7}\" lon=\"{:.7}\"", n.lat(), n.lon()),
                ),
                Element::DenseNode(n) => (
                    "node",
                    n.id(),
                    tags(n.tags()),
                    format!(" lat=\"{:.7}\" lon=\"{:.7}\"", n.lat(), n.lon()),
                ),
                Element::Way(w) => {
                    if first_nodes.is_empty() {
                        first_nodes = w.refs().take(2).collect();
                    }
                    let nds: String = w.refs().map(|r| format!("  <nd ref=\"{r}\"/>\n")).collect();
                    ("way", w.id(), nds + &tags(w.tags()), String::new())
                }
                Element::Relation(r) => {
                    let members: String = r
                        .members()
                        .map(|m| {
                            let t = match m.member_type {
                                RelMemberType::Node => "node",
                                RelMemberType::Way => "way",
                                RelMemberType::Relation => "relation",
                            };
                            format!(
                                "  <member type=\"{t}\" ref=\"{}\" role=\"{}\"/>\n",
                                m.member_id,
                                esc(m.role().unwrap())
                            )
                        })
                        .collect();
                    ("relation", r.id(), members + &tags(r.tags()), String::new())
                }
            };
            write!(xml, "<{kind} id=\"{id}\"{attrs}>\n{body}</{kind}>\n").unwrap();
        })
        .unwrap();
    write!(
        xml,
        "<way id=\"999999999\" action=\"delete\">\n  <nd ref=\"{}\"/>\n  <nd ref=\"{}\"/>\n  \
         <tag k=\"highway\" v=\"primary\"/>\n</way>\n</osm>\n",
        first_nodes[0], first_nodes[1]
    )
    .unwrap();
    out.write_all(xml.as_bytes()).unwrap();
}

/// Tiles built from OSM XML (also gzipped) match those built from a PBF with the same content.
#[test]
fn osm_xml_matches_pbf() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = root().join("tests/fixtures/sapporo.osm.pbf");
    let xml = dir.path().join("sapporo.osm");
    write_osm_xml(&pbf, &mut std::fs::File::create(&xml).unwrap());
    let gz = dir.path().join("sapporo.osm.gz");
    let mut enc = flate2::write::GzEncoder::new(
        std::fs::File::create(&gz).unwrap(),
        flate2::Compression::fast(),
    );
    std::io::copy(&mut std::fs::File::open(&xml).unwrap(), &mut enc).unwrap();
    enc.finish().unwrap();

    // Roads (examples/minimal)
    let osm = format!("osm={}", gz.display());
    let from_xml = build(dir.path(), "xml.pmtiles", &["--source", &osm]);
    check_snapshot(&snapshot(&from_xml), "minimal_sapporo.txt");

    // Areas (multipolygon relations)
    let sea = dir.path().join("sea.shp");
    write_sea(&sea, SEA);
    let args = [
        format!("sea={}", sea.display()),
        format!("osm={}", xml.display()),
    ];
    let args: Vec<&str> = args.iter().flat_map(|a| ["--source", a.as_str()]).collect();
    let schema = root().join("tests/fixtures/area/schema.yaml");
    let out = build_schema(&schema, dir.path(), "area.pmtiles", &args);
    check_snapshot(&snapshot(&out), "area_sapporo.txt");
    // No temporary PBF is left
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".osm.pbf"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Areas: multipolygons, polygon merging, validity, full tiles, Shapefile, --bounds.
#[test]
fn area_sapporo() {
    let dir = tempfile::tempdir().unwrap();
    let sea = dir.path().join("sea.shp");
    write_sea(&sea, SEA);
    let sea_arg = format!("sea={}", sea.display());
    let schema = root().join("tests/fixtures/area/schema.yaml");
    let out = build_schema(&schema, dir.path(), "out.pmtiles", &["--source", &sea_arg]);
    check_snapshot(&snapshot(&out), "area_sapporo.txt");

    let features = all_features(&out);
    // Multipolygon relations (ID ending in 3) come out with holes
    let relations: Vec<_> = features
        .iter()
        .filter(|(t, l, f)| t.z == 14 && l == "area" && f.id.unwrap_or(0) % 10 == 3)
        .collect();
    assert!(!relations.is_empty(), "no multipolygon relations");
    assert!(
        relations.iter().any(|(_, _, f)| match &f.geometry {
            TileGeometry::Polygon(ps) => ps.iter().any(|p| p.len() > 1),
            _ => false,
        }),
        "no multipolygon with a hole"
    );
    let mut by_tile: BTreeMap<(TileCoord, String), Vec<String>> = BTreeMap::new();
    for (tile, layer, f) in &features {
        let TileGeometry::Polygon(ps) = &f.geometry else {
            panic!("{tile} {layer}: not a polygon");
        };
        // Every polygon is valid (rings do not cross except at endpoints)
        for p in ps {
            assert!(
                !self_intersects(p),
                "{tile} {layer} id={:?} is not valid",
                f.id
            );
        }
        by_tile
            .entry((*tile, layer.clone()))
            .or_default()
            .push(format!("{:?}", f.attrs));
    }
    // Up to z13, polygons with the same attributes are merged into one per tile and layer
    for ((tile, layer), attrs) in &by_tile {
        if tile.z <= 13 {
            let mut sorted = attrs.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(
                sorted.len(),
                attrs.len(),
                "{tile} {layer} has unmerged polygons"
            );
        }
    }
    // Tiles inside the sea are full
    let full = TileGeometry::Polygon(vec![vec![vec![
        [-64, -64],
        [4160, -64],
        [4160, 4160],
        [-64, 4160],
        [-64, -64],
    ]]]);
    let fulls = features
        .iter()
        .filter(|(t, l, f)| t.z == 14 && l == "water" && f.geometry == full)
        .count();
    assert!(fulls >= 9, "only {fulls} full sea tiles at z14");

    // --bounds: only tiles touching the bounds are emitted
    let bounds = "141.34,43.06,141.36,43.075";
    let bounded = build_schema(
        &schema,
        dir.path(),
        "bounded.pmtiles",
        &["--source", &sea_arg, "--bounds", bounds],
    );
    let r = PmtilesReader::open(&bounded).unwrap();
    let full_reader = PmtilesReader::open(&out).unwrap();
    let all: Vec<TileCoord> = full_reader
        .tiles()
        .unwrap()
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    let mut n = 0;
    for (tile, _) in r.tiles().unwrap() {
        n += 1;
        assert!(all.contains(&tile), "{tile} is not in the full output");
        let world = |lon: f64, lat: f64| planetore_core::geom::lonlat_to_world(lon, lat);
        let a = world(141.34, 43.075);
        let b = world(141.36, 43.06);
        let (x0, x1, y0, y1) = planetore_core::geom::tile_bounds(&[a[0], a[1], b[0], b[1]], tile.z);
        assert!(
            (x0..=x1).contains(&tile.x) && (y0..=y1).contains(&tile.y),
            "{tile} is outside the bounds"
        );
    }
    assert!(n > 0 && n < all.len(), "{n} of {}", all.len());
    let h = &r.header;
    assert!(h.min_lon_e7 >= 1_413_400_000 && h.max_lat_e7 <= 430_750_000);
}

/// Building in 3 parts with `--part` and joining with `planetore merge` gives a file
/// byte-identical to a single build.
#[test]
fn parts_merge_to_the_same_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let whole = build(dir.path(), "whole.pmtiles", &[]);
    let parts: Vec<PathBuf> = (1..=3)
        .map(|k| {
            build(
                dir.path(),
                &format!("part{k}.pmtiles"),
                &["--part", &format!("{k}/3")],
            )
        })
        .collect();
    let merged = dir.path().join("merged.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("merge")
        .args(&parts)
        .arg("-o")
        .arg(&merged)
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore merge");
    assert!(status.success(), "planetore merge failed");

    let tiles = |p: &Path| -> BTreeMap<TileCoord, Vec<u8>> {
        PmtilesReader::open(p)
            .unwrap()
            .tiles()
            .unwrap()
            .into_iter()
            .map(|(t, d)| (t, d.to_vec()))
            .collect()
    };
    let (a, b) = (tiles(&whole), tiles(&merged));
    // Every part has tiles
    for p in &parts {
        assert!(!tiles(p).is_empty(), "{} is empty", p.display());
    }
    assert_eq!(a.len(), b.len());
    assert!(a == b, "merged tiles differ from the whole build");
    let (ha, hb) = (
        PmtilesReader::open(&whole).unwrap().header,
        PmtilesReader::open(&merged).unwrap().header,
    );
    assert_eq!(ha.addressed_tiles, hb.addressed_tiles);
    assert_eq!((ha.min_zoom, ha.max_zoom), (hb.min_zoom, hb.max_zoom));
    // Whole files are identical, metadata included (part markers planetore:part and
    // planetore:build do not survive)
    assert!(
        std::fs::read(&whole).unwrap() == std::fs::read(&merged).unwrap(),
        "the merged file differs from the whole build"
    );
    // Merging into MBTiles also works
    let merged_mb = dir.path().join("merged.mbtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("merge")
        .args(&parts)
        .arg("-o")
        .arg(&merged_mb)
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore merge");
    assert!(status.success(), "planetore merge to mbtiles failed");
    let c: BTreeMap<TileCoord, Vec<u8>> = planetore_core::mbtiles::Reader::open(&merged_mb)
        .unwrap()
        .tiles()
        .unwrap()
        .into_iter()
        .collect();
    assert!(a == c, "merged mbtiles differ from the whole build");

    // Part files carry the part number and build marker; the part number is gone after merging
    let meta = |p: &Path| PmtilesReader::open(p).unwrap().metadata().unwrap();
    let m2 = meta(&parts[1]);
    assert_eq!(m2["planetore:part"], "2/3");
    assert_eq!(m2["planetore:build"], meta(&parts[0])["planetore:build"]);
    assert!(meta(&merged).get("planetore:part").is_none());
    let merge = |inputs: &[&Path]| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("merge")
            .args(inputs)
            .arg("-o")
            .arg(dir.path().join("check.pmtiles"))
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore merge")
    };
    // Passing the same part twice is an error
    let o = merge(&[&parts[0], &parts[0]]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("are both part 1/3"));
    // Mixing parts split differently is an error
    let other = build(dir.path(), "half.pmtiles", &["--part", "2/2"]);
    let o = merge(&[&parts[0], &other]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("split differently"));
    // A missing part is a warning
    let o = merge(&[&parts[0], &parts[2]]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("part 2 of 3 missing"));
    // A part built with different options is a warning
    let z12 = build(
        dir.path(),
        "z12.pmtiles",
        &["--part", "2/3", "--maxzoom", "12"],
    );
    let o = merge(&[&parts[0], &z12, &parts[2]]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("different builds"));
    // A part built by planetore from another commit is a warning (tested on a copy with the
    // metadata commit rewritten)
    let other_commit = dir.path().join("other-commit.pmtiles");
    {
        let r = PmtilesReader::open(&parts[1]).unwrap();
        let mut m = r.metadata().unwrap();
        m["planetore:githash"] = "0123456789ab".into();
        let mut w = planetore_core::pmtiles::Writer::create(&other_commit).unwrap();
        for (t, d) in r.tiles().unwrap() {
            w.add_tile(t, d).unwrap();
        }
        let h = &r.header;
        w.finish(&planetore_core::pmtiles::WriterOptions {
            min_zoom: h.min_zoom,
            max_zoom: h.max_zoom,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, h.min_zoom),
            metadata: m,
            ..Default::default()
        })
        .unwrap();
    }
    let o = merge(&[&parts[0], &other_commit, &parts[2]]);
    assert!(o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("different planetore commits")
            == meta(&parts[0]).get("planetore:githash").is_some(),
        "{err}"
    );
    // Overlapping part files are not merged
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("merge")
        .arg(&parts[0])
        .arg(&whole)
        .arg("-o")
        .arg(dir.path().join("bad.pmtiles"))
        .env("RUST_LOG", "off")
        .status()
        .unwrap();
    assert!(!status.success());
}

/// `--polygon` emits only tiles touching the polygon, with contents equal to using its bbox as
/// `--bounds`.
#[test]
fn polygon_limits_the_tiles() {
    let dir = tempfile::tempdir().unwrap();
    // A triangle on the west side of the Sapporo Station fixture (141.345..141.358, 43.062..43.070)
    let ring = [
        (141.345, 43.062),
        (141.3515, 43.062),
        (141.345, 43.070),
        (141.345, 43.062),
    ];
    let poly = dir.path().join("west.poly");
    let mut text = String::from("west\n1\n");
    for (x, y) in ring {
        text += &format!("  {x} {y}\n");
    }
    text += "END\nEND\n";
    std::fs::write(&poly, text).unwrap();
    let geojson = dir.path().join("west.geojson");
    let coords: Vec<String> = ring.iter().map(|(x, y)| format!("[{x},{y}]")).collect();
    std::fs::write(
        &geojson,
        format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"Polygon","coordinates":[[{}]]}}}}]}}"#,
            coords.join(",")
        ),
    )
    .unwrap();

    let tiles = |p: &Path| -> BTreeMap<TileCoord, Vec<u8>> {
        PmtilesReader::open(p)
            .unwrap()
            .tiles()
            .unwrap()
            .into_iter()
            .map(|(t, d)| (t, d.to_vec()))
            .collect()
    };
    // Features outside are dropped as with --bounds, so compare with the bbox as --bounds
    let whole = tiles(&build(
        dir.path(),
        "whole.pmtiles",
        &["--bounds", "141.345,43.062,141.3515,43.070"],
    ));
    let poly_path = poly.to_str().unwrap();
    let west = tiles(&build(
        dir.path(),
        "west.pmtiles",
        &["--polygon", poly_path],
    ));
    let from_geojson = tiles(&build(
        dir.path(),
        "west-geojson.pmtiles",
        &["--polygon", geojson.to_str().unwrap()],
    ));
    assert!(
        west == from_geojson,
        ".poly and GeoJSON give different tiles"
    );
    let z14 = |m: &BTreeMap<TileCoord, Vec<u8>>| m.keys().filter(|t| t.z == 14).count();
    assert!(z14(&west) > 0);
    assert!(
        z14(&west) < z14(&whole),
        "{} vs {}",
        z14(&west),
        z14(&whole)
    );
    for (t, d) in &west {
        assert_eq!(
            whole.get(t),
            Some(d),
            "tile {t} differs from the whole build"
        );
    }
    // No tiles east of the triangle's east end
    let east = planetore_core::geom::lonlat_to_world(141.3516, 43.062)[0];
    for t in west.keys().filter(|t| t.z == 14) {
        assert!(
            (t.x as f64) / (1u32 << 14) as f64 <= east,
            "tile {t} is east of the polygon"
        );
    }
}

/// `planetore check` lists the schema and fails if source files are missing.
#[test]
fn check_command() {
    let schema = root().join("examples/minimal/schema.yaml");
    let pbf = root().join("tests/fixtures/sapporo.osm.pbf");
    let run = |source: &Path| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("check")
            .arg(&schema)
            .arg("--source")
            .arg(format!("osm={}", source.display()))
            .output()
            .unwrap()
    };
    let ok = run(&pbf);
    let out = String::from_utf8_lossy(&ok.stdout);
    assert!(ok.status.success(), "{out}");
    assert!(
        out.contains("roads") && out.contains("class: String"),
        "{out}"
    );
    let missing = run(Path::new("/nonexistent/x.osm.pbf"));
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stdout).contains("is not there"));

    let js = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("json-schema")
        .output()
        .unwrap();
    assert!(js.status.success());
    let v: serde_json::Value = serde_json::from_slice(&js.stdout).unwrap();
    assert!(v["properties"]["layers"].is_object());
}

/// check lists tables, relation values and Wikidata translation files, and reports unreadable
/// translations as problems.
#[test]
fn check_lists_joins_relations_and_wikidata() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.csv"), "code,label\n1,one\n").unwrap();
    std::fs::write(
        dir.path().join("wd.json"),
        "[\"1490\",{\"en\":\"Tokyo\"},0]\n[\"36547\",{},0]\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("bad.json"), "not json\n").unwrap();
    let pbf = root().join("tests/fixtures/sapporo.osm.pbf");
    let schema = |wikidata: &str| {
        let p = dir.path().join("s.yaml");
        std::fs::write(
            &p,
            format!(
                "name: t\nmaxzoom: 10\nsources:\n  osm: {{path: {}}}\n  t: {{path: t.csv}}\n\
                 joins:\n  labels: {{source: t, key: code}}\n\
                 relations:\n  admin:\n    when: {{type: boundary}}\n    values:\n      level: {{tag: admin_level, type: integer}}\n\
                 wikidata: {wikidata}\n\
                 layers:\n  - id: x\n    features:\n      - {{source: osm, geometry: point, attributes: {{l: \"${{join('labels', ref, 'label')}}\", lv: \"${{rel_first('admin', 'level')}}\"}}}}\n",
                pbf.display()
            ),
        )
        .unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("check")
            .arg(&p)
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
        )
    };

    let (ok, out) = schema("wd.json");
    assert!(ok, "{out}");
    assert!(
        out.contains("joins:") && out.contains("labels") && out.contains("t by code"),
        "{out}"
    );
    assert!(
        out.contains("relations:") && out.contains("values: level"),
        "{out}"
    );
    assert!(
        out.contains("wikidata: ") && out.contains("(2 items)"),
        "{out}"
    );

    let (ok, out) = schema("{path: none.json, optional: true}");
    assert!(ok, "{out}");
    assert!(out.contains("(missing, optional)"), "{out}");

    let (ok, out) = schema("bad.json");
    assert!(!ok, "{out}");
    assert!(
        out.contains("(unreadable)") && out.contains("wikidata: "),
        "{out}"
    );
    // Using wikidata_name without a translations file is noted (not a problem)
    let p = dir.path().join("s.yaml");
    let text = std::fs::read_to_string(&p).unwrap();
    let text = text
        .replace("wikidata: bad.json\n", "")
        .replace("lv: \"", "en: \"${wikidata_name('en')}\", lv: \"");
    std::fs::write(&p, text).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check")
        .arg(&p)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("wikidata: none (wikidata_name()"), "{out}");
    let built = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(&p)
        .arg("-o")
        .arg(dir.path().join("o.pmtiles"))
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{log}");
    assert!(
        log.contains("wikidata_name() is used but no translations"),
        "{log}"
    );
}

/// External data also extends beyond the bounds (--bounds) within tiles touching them (so seas
/// etc. are not cut off in edge tiles). Reading covers tiles touching the bounds at the rule's
/// min zoom.
#[test]
fn external_features_fill_edge_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let sq = |x0: f64, y0: f64, id: u32| {
        format!(
            r#"{{"type": "Feature", "id": {id}, "properties": {{}}, "geometry": {{"type": "Polygon", "coordinates": [[[{x0}, {y0}], [{x1}, {y0}], [{x1}, {y1}], [{x0}, {y1}], [{x0}, {y0}]]]}}}}"#,
            x1 = x0 + 0.005,
            y1 = y0 + 0.005
        )
    };
    // 1 is inside the bounds, 2 outside (same tile at z8, different tiles at z10)
    std::fs::write(
        dir.path().join("a.geojson"),
        format!(
            r#"{{"type": "FeatureCollection", "features": [{}, {}]}}"#,
            sq(141.305, 43.005, 1),
            sq(141.40, 43.005, 2)
        ),
    )
    .unwrap();
    let schema = dir.path().join("s.yaml");
    std::fs::write(
        &schema,
        "name: t\nmaxzoom: 10\nsources:\n  a: {path: a.geojson}\nlayers:\n  - id: x\n    features:\n      - {source: a, geometry: polygon, min_zoom: 8}\n",
    )
    .unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(&schema)
        .args(["--bounds", "141.30,43.00,141.32,43.02", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .unwrap();
    assert!(status.success());
    let ids = |z: u8| -> BTreeSet<u64> {
        all_features(&out)
            .into_iter()
            .filter(|(t, _, _)| t.z == z)
            .filter_map(|(_, _, f)| f.id)
            .collect()
    };
    assert_eq!(ids(8), BTreeSet::from([10, 20]));
    assert_eq!(ids(10), BTreeSet::from([10]));
}

/// `read_bounds: strict` sources read only features touching the bounds' bbox (nothing outside
/// the bounds even in edge tiles). The same holds for source tables (`joins` with geometry).
#[test]
fn strict_read_bounds_keep_only_features_in_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let sq = |x0: f64, y0: f64, id: u32| {
        format!(
            r#"{{"type": "Feature", "id": {id}, "properties": {{"k": "k{id}", "name": "n{id}"}}, "geometry": {{"type": "Polygon", "coordinates": [[[{x0}, {y0}], [{x1}, {y0}], [{x1}, {y1}], [{x0}, {y1}], [{x0}, {y0}]]]}}}}"#,
            x1 = x0 + 0.005,
            y1 = y0 + 0.005
        )
    };
    // 1 is inside the bounds, 2 outside (same tile at z8, different tiles at z10)
    std::fs::write(
        dir.path().join("a.geojson"),
        format!(
            r#"{{"type": "FeatureCollection", "features": [{}, {}]}}"#,
            sq(141.305, 43.005, 1),
            sq(141.40, 43.005, 2)
        ),
    )
    .unwrap();
    let schema = dir.path().join("s.yaml");
    std::fs::write(
        &schema,
        "name: t\nmaxzoom: 10\nsources:\n  a: {path: a.geojson, read_bounds: strict}\njoins:\n  j: {source: a, key: k, geometry: true}\nlayers:\n  - id: x\n    features:\n      - {source: a, geometry: polygon, min_zoom: 8, attributes: {jn: \"${join('j', k, 'name')}\"}}\n",
    )
    .unwrap();
    let out = dir.path().join("t.pmtiles");
    let output = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(&schema)
        .args(["--bounds", "141.30,43.00,141.32,43.02", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "info")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{log}");
    // Tables (geometry: true) also skip rows outside the bounds
    assert!(log.contains("join 'j': 1 rows"), "{log}");
    let ids = |z: u8| -> BTreeSet<u64> {
        all_features(&out)
            .into_iter()
            .filter(|(t, _, _)| t.z == z)
            .filter_map(|(_, _, f)| f.id)
            .collect()
    };
    assert_eq!(ids(8), BTreeSet::from([10]));
    assert_eq!(ids(10), BTreeSet::from([10]));
    let jn: Vec<String> = all_features(&out)
        .into_iter()
        .filter_map(|(_, _, f)| f.attrs.into_iter().find(|(k, _)| k == "jn"))
        .map(|(_, v)| format!("{v:?}"))
        .collect();
    assert!(
        !jn.is_empty() && jn.iter().all(|v| v.contains("n1")),
        "{jn:?}"
    );
}

/// Tables (joins) used only by layers excluded with --only-layers are not read (builds even
/// without the file).
#[test]
fn unused_joins_are_not_loaded() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.geojson"),
        r#"{"type": "FeatureCollection", "features": [{"type": "Feature", "properties": {"k": "1"}, "geometry": {"type": "Point", "coordinates": [141.35, 43.06]}}]}"#,
    )
    .unwrap();
    let schema = dir.path().join("s.yaml");
    std::fs::write(
        &schema,
        "name: t\nmaxzoom: 10\nsources:\n  a: {path: a.geojson}\n  missing: {path: missing.csv}\njoins:\n  m: {source: missing, key: k}\nlayers:\n  - id: x\n    features:\n      - {source: a, geometry: point}\n  - id: y\n    features:\n      - {source: a, geometry: point, attributes: {v: \"${join('m', k, 'v')}\"}}\n",
    )
    .unwrap();
    let build = |only: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("build")
            .arg(&schema)
            .args([
                "--bounds",
                "141.30,43.00,141.40,43.10",
                "--only-layers",
                only,
                "-o",
            ])
            .arg(dir.path().join(format!("{only}.pmtiles")))
            .arg("--tmp-dir")
            .arg(dir.path())
            .env("RUST_LOG", "warn")
            .output()
            .unwrap()
    };
    let out = build("x");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Building a layer that uses the table fails since the file is missing
    assert!(!build("y").status.success());
}

/// check warns about column names missing from external sources and suggests close ones.
#[test]
fn check_warns_about_unknown_columns() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("s.yaml");
    std::fs::write(
        &schema,
        format!(
            "name: t\nsources:\n  a: {{path: {}}}\nlayers:\n  - id: x\n    features:\n      - source: a\n        geometry: polygon\n        include_when: {{kind: district}}\n        attributes:\n          n: ${{upper(nmae)}}\n          r: ${{rnak + 1}}\n          h: {{tag: height}}\n          c: {{tag: code}}\n",
            root().join("tests/fixtures/external/areas.geojson").display()
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check")
        .arg(&schema)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    // Only a warning, so it succeeds
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("'nmae' is not a column of a (did you mean 'name'?)"),
        "{text}"
    );
    assert!(text.contains("'rnak' is not a column of a (did you mean 'rank'?)"));
    assert!(text.contains("'height' is not a column of a\n"), "{text}");
    assert!(
        !text.contains("'code'") && !text.contains("'kind'"),
        "{text}"
    );

    // --json gives the same content as JSON
    let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check")
        .arg(&schema)
        .arg("--json")
        .output()
        .unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["sources"][0]["name"], "a");
    assert_eq!(v["sources"][0]["type"], "geojson");
    assert_eq!(v["layers"][0]["id"], "x");
    assert_eq!(v["layers"][0]["rules"], 1);
    assert!(v["layers"][0]["fields"]["n"].is_string(), "{v}");
    let warnings = v["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("did you mean 'name'")),
        "{v}"
    );

    // On problems, JSON is printed and the exit code is 1
    std::fs::write(
        &schema,
        "name: t\nsources:\n  a: {path: missing.geojson}\nlayers:\n  - id: x\n    features:\n      - source: a\n        geometry: point\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check")
        .arg(&schema)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert!(
        v["problems"][0].as_str().unwrap().contains("source 'a'"),
        "{v}"
    );
}

/// Writes an empty Shapefile (columns only).
fn write_empty_table(path: &Path, fields: &[&str], points: bool) {
    use shapefile::dbase::{FieldName, Record, TableWriterBuilder};
    use shapefile::{Point, Polygon, Writer};
    let mut table = TableWriterBuilder::new();
    for f in fields {
        table = table.add_character_field(FieldName::try_from(*f).unwrap(), 20);
    }
    let w = Writer::from_path(path, table).unwrap();
    if points {
        w.write_shapes_and_records(Vec::<(&Point, &Record)>::new())
            .unwrap();
    } else {
        w.write_shapes_and_records(Vec::<(&Polygon, &Record)>::new())
            .unwrap();
    }
}

/// The OMT written in YAML only (openmaptiles.yaml) produces the same tiles around Sapporo Station
/// as the plugin version (schema.yaml), ignoring attribute order. Natural Earth tables used for
/// joins are empty and the sea is a fictional rectangle.
#[test]
fn openmaptiles_yaml_matches_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let ne = dir.path().join("ne");
    std::fs::create_dir(&ne).unwrap();
    for (table, fields) in [
        ("ne_10m_lakes", &["ne_id", "name"][..]),
        ("ne_50m_lakes", &["ne_id", "name"]),
        ("ne_110m_lakes", &["ne_id", "name"]),
        ("ne_10m_geography_marine_polys", &["name"]),
        ("ne_10m_admin_0_countries", &["NAME"]),
        ("ne_10m_admin_1_states_provinces", &["adm1_code"]),
        ("ne_10m_populated_places", &["NE_ID"]),
    ] {
        write_empty_table(
            &ne.join(format!("{table}.shp")),
            fields,
            table == "ne_10m_populated_places",
        );
    }
    let sea = dir.path().join("sea.shp");
    write_sea(&sea, SEA);
    let args = [
        format!(
            "osm={}",
            root().join("tests/fixtures/sapporo.osm.pbf").display()
        ),
        format!("natural_earth={}/*.shp", ne.display()),
        format!("water_polygons={}", sea.display()),
        format!(
            "lake_centerlines={}",
            dir.path().join("none.parquet").display()
        ),
    ];
    let args: Vec<&str> = args.iter().flat_map(|a| ["--source", a.as_str()]).collect();
    let plugin = build_schema(
        &root().join("examples/openmaptiles-plugin/schema.yaml"),
        dir.path(),
        "plugin.pmtiles",
        &args,
    );
    // Use a copy of the YAML version in a temp dir: the segmenter dictionary path is relative to the
    // schema, so a locally downloaded dictionary is not read. All sources come via --source.
    let yaml_copy = dir.path().join("openmaptiles.yaml");
    std::fs::copy(
        root().join("examples/openmaptiles-schema/openmaptiles.yaml"),
        &yaml_copy,
    )
    .unwrap();
    let yaml = build_schema(&yaml_copy, dir.path(), "yaml.pmtiles", &args);
    // Both are valid MVT (edges of merged buildings and landuse do not intersect)
    for out in [&plugin, &yaml] {
        validate_ok(out);
    }
    // Pin the output itself too, so Planetiler-compatible output doesn't change unnoticed through
    // shared tile assembly changes (YAML vs plugin equality is checked below).
    check_snapshot(&snapshot(&plugin), "openmaptiles_sapporo.txt");

    // Compare per tile layer by feature order, ID, geometry and attributes (sorted by name); layer
    // order is ignored since the plugin version puts the schema's aeroway first.
    let tiles = |path: &Path| -> BTreeMap<(TileCoord, String), Vec<String>> {
        let r = PmtilesReader::open(path).unwrap();
        let mut out = BTreeMap::new();
        for (tile, data) in r.tiles().unwrap() {
            for l in decode_tile(&gunzip(data).unwrap()).unwrap() {
                let mut lines = Vec::new();
                for f in l.features {
                    let mut attrs: Vec<String> =
                        f.attrs.iter().map(|(k, v)| format!("{k}={v}")).collect();
                    attrs.sort();
                    lines.push(format!(
                        "id={:?} {} | {:?}",
                        f.id,
                        attrs.join(" "),
                        f.geometry
                    ));
                }
                out.insert((tile, l.name), lines);
            }
        }
        out
    };
    let (a, b) = (tiles(&plugin), tiles(&yaml));
    assert!(a.len() > 100, "too few tile layers: {}", a.len());
    assert_eq!(
        a.keys().collect::<Vec<_>>(),
        b.keys().collect::<Vec<_>>(),
        "tiles"
    );
    let mut layers = std::collections::BTreeSet::new();
    for ((tile, layer), la) in &a {
        let lb = &b[&(*tile, layer.clone())];
        layers.insert(layer.clone());
        if la != lb {
            let only_a: Vec<_> = la.iter().filter(|l| !lb.contains(l)).take(3).collect();
            let only_b: Vec<_> = lb.iter().filter(|l| !la.contains(l)).take(3).collect();
            panic!(
                "tile {tile} layer {layer} differs\nplugin only: {only_a:#?}\nyaml only: {only_b:#?}"
            );
        }
    }
    // Layers that appear around Sapporo Station
    for l in [
        "water",
        "waterway",
        "landuse",
        "boundary",
        "transportation",
        "transportation_name",
        "building",
        "place",
        "poi",
    ] {
        assert!(layers.contains(l), "no {l} in {layers:?}");
    }
}

/// `inspect --largest N` lists the N largest tiles after compression, largest first.
#[test]
fn inspect_lists_the_largest_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("inspect")
        .arg(&out)
        .args(["--largest", "3"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let text = String::from_utf8(o.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].starts_with("tile"));
    // Column 2 (bytes) is descending; under 1000, so printed as plain numbers
    let r = PmtilesReader::open(&out).unwrap();
    let mut sizes: Vec<u32> = r.entries().unwrap().iter().map(|e| e.length).collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    let got: Vec<String> = lines[1..]
        .iter()
        .map(|l| l.split_whitespace().nth(1).unwrap().to_string())
        .collect();
    let want: Vec<String> = sizes[..3].iter().map(|s| s.to_string()).collect();
    assert_eq!(got, want, "{text}");
}

/// `inspect --json` prints the summary, and `--layers --largest N --json` the tables, as JSON.
#[test]
fn inspect_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let run = |extra: &[&str]| -> serde_json::Value {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("inspect")
            .arg(&out)
            .arg("--json")
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let r = PmtilesReader::open(&out).unwrap();
    let v = run(&[]);
    assert_eq!(v["tiles"]["addressed"], r.header.addressed_tiles);
    assert_eq!(v["maxzoom"], r.header.max_zoom);
    assert_eq!(v["bounds"].as_array().unwrap().len(), 4);
    let zooms = v["zooms"].as_array().unwrap();
    let n: u64 = zooms.iter().map(|z| z["tiles"].as_u64().unwrap()).sum();
    assert_eq!(n, r.header.addressed_tiles);
    assert!(v["metadata"]["vector_layers"].is_array());
    // The build commit matches --version (absent from both when built without git)
    let version = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("--version")
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout).unwrap();
    match v["metadata"]["planetore:githash"].as_str() {
        Some(h) => assert!(version.contains(&format!("({h})")), "{version}"),
        None => assert!(!version.contains('('), "{version}"),
    }

    let v = run(&["--layers", "--largest", "2"]);
    let layers = v["layers"].as_array().unwrap();
    assert!(!layers.is_empty());
    assert!(layers.iter().all(|l| l["features"].as_u64().unwrap() > 0));
    let largest = v["largest"].as_array().unwrap();
    assert_eq!(largest.len(), 2);
    assert!(largest[0]["compressed_bytes"].as_u64() >= largest[1]["compressed_bytes"].as_u64());

    // `--attributes --json` prints per-attribute stats with frequent values in their JSON types
    let v = run(&["--attributes"]);
    let layers = v["layers"].as_array().unwrap();
    assert!(!layers.is_empty());
    for l in layers {
        for a in l["attributes"].as_array().unwrap() {
            let types: Vec<&str> = a["types"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t.as_str().unwrap())
                .collect();
            for t in a["top"].as_array().unwrap() {
                let ok = match &t["value"] {
                    serde_json::Value::String(_) => types.contains(&"String"),
                    serde_json::Value::Number(_) => types.contains(&"Number"),
                    serde_json::Value::Bool(_) => types.contains(&"Boolean"),
                    _ => false,
                };
                assert!(ok, "{a}");
            }
        }
    }

    // Cannot be combined with `--tile`
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("inspect")
        .arg(&out)
        .args(["--json", "--tile", "0/0/0"])
        .output()
        .unwrap();
    assert!(!o.status.success());
}

/// `--tile-type mlt` writes MapLibre Tile (PMTiles tile_type 6, MBTiles format "mlt"). Converted
/// back to MVT, features match the MVT build. inspect, validate and compare read MLT too.
#[test]
fn mlt_output_has_the_same_features() {
    let dir = tempfile::tempdir().unwrap();
    let mvt = build_schema(&external_schema(), dir.path(), "mvt.pmtiles", &[]);
    let mlt = build_schema(
        &external_schema(),
        dir.path(),
        "mlt.pmtiles",
        &["--tile-type", "mlt"],
    );
    let mlt_mb = build_schema(
        &external_schema(),
        dir.path(),
        "mlt.mbtiles",
        &["--tile-type", "mlt"],
    );
    let r = PmtilesReader::open(&mlt).unwrap();
    assert_eq!(r.header.tile_type, 6);
    assert_eq!(PmtilesReader::open(&mvt).unwrap().header.tile_type, 1);
    let mb = planetore_core::mbtiles::Reader::open(&mlt_mb).unwrap();
    let meta: BTreeMap<String, String> = mb.metadata().unwrap().into_iter().collect();
    assert_eq!(meta["format"], "mlt");
    let run = |args: &[&std::ffi::OsStr]| -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore")
    };
    let ok = |args: &[&std::ffi::OsStr]| -> String {
        let o = run(args);
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap()
    };
    let same_tiles = |a: &Path, b: &Path| {
        let out = ok(&[
            "compare".as_ref(),
            a.as_os_str(),
            b.as_os_str(),
            "--tiles".as_ref(),
            "--json".as_ref(),
        ]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let t = &v["tiles"];
        assert_eq!(t["differ"], 0, "{a:?} {b:?}: {t}");
        assert_eq!(t["only_a"], 0, "{t}");
        assert_eq!(t["only_b"], 0, "{t}");
        assert!(t["same"].as_u64().unwrap() > 0);
    };
    // Compare with MVT: MLT has one typed column per attribute, so an attribute mixing integers and
    // floats (ratio) becomes float
    let decoded = |p: &Path| -> Vec<(TileCoord, Vec<DecodedLayer>)> {
        let r = PmtilesReader::open(p).unwrap();
        let mut out: Vec<_> = r
            .tiles()
            .unwrap()
            .into_iter()
            .map(|(t, d)| {
                let mvt = planetore_core::pmtiles::tile_as_mvt(&r.header, d).unwrap();
                let mut layers = decode_tile(&mvt).unwrap();
                for f in layers.iter_mut().flat_map(|l| &mut l.features) {
                    for (_, v) in &mut f.attrs {
                        if let planetore_core::Value::Int(i) = v {
                            *v = planetore_core::Value::Double(*i as f64);
                        }
                    }
                    f.attrs.sort_by(|a, b| a.0.cmp(&b.0));
                }
                (t, layers)
            })
            .collect();
        out.sort_by_key(|(t, _)| *t);
        out
    };
    let (a, b) = (decoded(&mvt), decoded(&mlt));
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(&b) {
        assert!(x == y, "tile {} differs", x.0);
    }
    same_tiles(&mlt, &mlt_mb);
    // MLT tiles differ from MVT bytes (MVT starts with the layer tag 0x1a)
    let (t, data) = r.tiles().unwrap().into_iter().last().unwrap();
    assert_ne!(gunzip(data).unwrap()[0], 0x1a);
    // inspect --tile reads MLT by converting it back to MVT
    let tile = t.to_string();
    let inspect = |p: &Path| {
        ok(&[
            "inspect".as_ref(),
            p.as_os_str(),
            "--tile".as_ref(),
            tile.as_ref(),
        ])
    };
    assert!(inspect(&mlt).contains("\"features\""));
    assert_eq!(inspect(&mlt), inspect(&mlt_mb));
    ok(&["validate".as_ref(), mlt.as_os_str()]);
    // convert: MVT -> MLT matches the build's tiles; MLT -> MVT keeps the same features
    let converted = dir.path().join("converted.pmtiles");
    ok(&[
        "convert".as_ref(),
        mvt.as_os_str(),
        converted.as_os_str(),
        "--tile-type".as_ref(),
        "mlt".as_ref(),
    ]);
    let tiles = |p: &Path| -> Vec<(TileCoord, Vec<u8>)> {
        PmtilesReader::open(p)
            .unwrap()
            .tiles()
            .unwrap()
            .into_iter()
            .map(|(t, d)| (t, gunzip(d).unwrap()))
            .collect()
    };
    assert!(
        tiles(&converted) == tiles(&mlt),
        "converted MLT differs from built MLT"
    );
    let back = dir.path().join("back.pmtiles");
    ok(&[
        "convert".as_ref(),
        mlt_mb.as_os_str(),
        back.as_os_str(),
        "--tile-type".as_ref(),
        "mvt".as_ref(),
    ]);
    assert_eq!(PmtilesReader::open(&back).unwrap().header.tile_type, 1);
    same_tiles(&mlt, &back);
    // Tile directories use {z}/{x}/{y}.mlt and TileJSON gets the encoding
    let tiles_dir = dir.path().join("dir/");
    ok(&[
        "convert".as_ref(),
        mvt.as_os_str(),
        tiles_dir.as_os_str(),
        "--tile-type".as_ref(),
        "mlt".as_ref(),
    ]);
    // File of the first tile (z/x/y)
    let first = PmtilesReader::open(&mlt).unwrap().tiles().unwrap()[0].0;
    let zxy = format!("{}/{}/{}", first.z, first.x, first.y);
    assert!(tiles_dir.join(format!("{zxy}.mlt")).is_file());
    assert!(!tiles_dir.join(format!("{zxy}.pbf")).exists());
    let tj: serde_json::Value =
        serde_json::from_slice(&std::fs::read(tiles_dir.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(tj["tiles"][0], "{z}/{x}/{y}.mlt");
    assert_eq!(tj["encoding"], "mlt");
    assert_eq!(tj["format"], "mlt");
    same_tiles(&mlt, &tiles_dir);
    // Converting the directory back to PMTiles keeps MLT
    let from_dir = dir.path().join("from-dir.pmtiles");
    ok(&[
        "convert".as_ref(),
        tiles_dir.as_os_str(),
        from_dir.as_os_str(),
    ]);
    assert_eq!(PmtilesReader::open(&from_dir).unwrap().header.tile_type, 6);
    same_tiles(&mlt, &from_dir);
    // Single tiles can be read too
    let one = |p: &Path| {
        ok(&[
            "inspect".as_ref(),
            p.as_os_str(),
            "--tile".as_ref(),
            zxy.as_ref(),
        ])
    };
    assert_eq!(one(&tiles_dir), one(&mlt));
    // Directories mixing MVT and MLT are rejected
    std::fs::write(tiles_dir.join(format!("{zxy}.pbf")), b"").unwrap();
    let o = run(&["inspect".as_ref(), tiles_dir.as_os_str()]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("both MVT and MLT"));
    // Attributes mixing strings and numbers become string columns in MLT, so a warning is given
    let mixed = dir.path().join("mixed.geojson");
    std::fs::write(
        &mixed,
        r#"{"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"code": "001"}, "geometry": {"type": "Point", "coordinates": [139.7, 35.6]}},
            {"type": "Feature", "properties": {"code": 2}, "geometry": {"type": "Point", "coordinates": [139.71, 35.61]}}]}"#,
    )
    .unwrap();
    let o = run(&[
        "tile".as_ref(),
        mixed.as_os_str(),
        "-o".as_ref(),
        dir.path().join("mixed.pmtiles").as_os_str(),
        "-z".as_ref(),
        "5".as_ref(),
        "--tile-type".as_ref(),
        "mlt".as_ref(),
    ]);
    assert!(o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("mix strings with numbers") && err.contains("mixed.code"),
        "{err}"
    );
    // prune converts MLT to MVT, prunes, and writes MLT; features match pruning the MVT
    let style = dir.path().join("style.json");
    std::fs::write(
        &style,
        r#"{"version": 8, "sources": {"t": {"type": "vector", "url": "x"}},
            "layers": [{"id": "r", "type": "line", "source": "t", "source-layer": "roads"}]}"#,
    )
    .unwrap();
    let prune = |input: &Path, out: &str, extra: &[&str]| {
        let out = dir.path().join(out);
        let mut args: Vec<&std::ffi::OsStr> = vec![
            "prune".as_ref(),
            input.as_os_str(),
            "-o".as_ref(),
            out.as_os_str(),
            "--style".as_ref(),
            style.as_os_str(),
        ];
        args.extend(extra.iter().map(std::ffi::OsStr::new));
        ok(&args);
        out
    };
    let pruned_mvt = prune(&mvt, "pruned-mvt.pmtiles", &[]);
    let pruned_mlt = prune(&mlt, "pruned-mlt.pmtiles", &[]);
    assert_eq!(
        PmtilesReader::open(&pruned_mlt).unwrap().header.tile_type,
        6
    );
    same_tiles(&pruned_mvt, &pruned_mlt);
    // join concatenates MLT layers as raw bytes. Joining the tiles without roads with roads-only
    // tiles (attributes kept) reproduces the original
    let pruned_mlt = prune(&mlt, "roads-mlt.pmtiles", &["--keep-fields"]);
    let without_roads = dir.path().join("without-roads.pmtiles");
    ok(&[
        "join".as_ref(),
        mlt.as_os_str(),
        pruned_mlt.as_os_str(),
        "-o".as_ref(),
        without_roads.as_os_str(),
        "--exclude-layers".as_ref(),
        "roads".as_ref(),
    ]);
    let joined = dir.path().join("joined.pmtiles");
    ok(&[
        "join".as_ref(),
        without_roads.as_os_str(),
        pruned_mlt.as_os_str(),
        "-o".as_ref(),
        joined.as_os_str(),
    ]);
    assert_eq!(PmtilesReader::open(&joined).unwrap().header.tile_type, 6);
    same_tiles(&mlt, &joined);
    // Content is also the same when layers are rewritten (decoded to MVT, merged, re-encoded as MLT)
    let merged = dir.path().join("merged.pmtiles");
    ok(&[
        "join".as_ref(),
        without_roads.as_os_str(),
        pruned_mlt.as_os_str(),
        "--merge-layers".as_ref(),
        "-o".as_ref(),
        merged.as_os_str(),
    ]);
    assert_eq!(PmtilesReader::open(&merged).unwrap().header.tile_type, 6);
    same_tiles(&mlt, &merged);
    // Different formats cannot be joined
    let o = run(&[
        "join".as_ref(),
        mvt.as_os_str(),
        mlt.as_os_str(),
        "-o".as_ref(),
        dir.path().join("mixed-types.pmtiles").as_os_str(),
    ]);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("--tile-type mvt"), "{err}");
}

/// `compare --json` prints differing layer rows with both values, and `--tiles` results, as JSON.
#[test]
fn compare_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let a = build_schema(&external_schema(), dir.path(), "a.pmtiles", &[]);
    let b = build_schema(
        &external_schema(),
        dir.path(),
        "b.pmtiles",
        &["--exclude-layers", "pois"],
    );
    let run = |extra: &[&str]| -> serde_json::Value {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("compare")
            .arg(&a)
            .arg(&b)
            .arg("--json")
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let v = run(&["--tiles"]);
    let layers = v["layers"].as_array().unwrap();
    assert!(!layers.is_empty());
    assert!(layers.iter().all(|l| l["layer"] == "pois"), "{v:#}");
    assert!(layers.iter().all(|l| l["b"]["features"] == 0));
    assert!(v["tiles"]["differ"].as_u64().unwrap() + v["tiles"]["only_a"].as_u64().unwrap() > 0);
    // `--all` also prints equal rows
    let all = run(&["--all"]);
    assert!(all["layers"].as_array().unwrap().len() > layers.len());
    assert!(all.get("tiles").is_none());
}

/// `inspect --tile --geojson` prints a lon/lat FeatureCollection. Points fall inside the tile and
/// the feature count matches the tile. `--layer` filters.
#[test]
fn inspect_tile_as_geojson() {
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let r = PmtilesReader::open(&out).unwrap();
    // Pick a tile with many features
    let (tile, layers) = r
        .tiles()
        .unwrap()
        .into_iter()
        .map(|(t, d)| (t, decode_tile(&gunzip(d).unwrap()).unwrap()))
        .max_by_key(|(t, l)| (l.iter().map(|l| l.features.len()).sum::<usize>(), t.z))
        .unwrap();
    let run = |extra: &[&str]| -> serde_json::Value {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("inspect")
            .arg(&out)
            .args([
                "--tile",
                &format!("{}/{}/{}", tile.z, tile.x, tile.y),
                "--geojson",
            ])
            .args(extra)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let fc = run(&[]);
    assert_eq!(fc["type"], "FeatureCollection");
    let features = fc["features"].as_array().unwrap();
    let total: usize = layers.iter().map(|l| l.features.len()).sum();
    assert_eq!(features.len(), total);
    // Tile extent including buffer
    let n = (1u64 << tile.z) as f64;
    let lon = |x: f64| x / n * 360.0 - 180.0;
    let lat = |y: f64| {
        (std::f64::consts::PI * (1.0 - 2.0 * y / n))
            .sinh()
            .atan()
            .to_degrees()
    };
    let pad = 0.25;
    let (w, e) = (lon(tile.x as f64 - pad), lon(tile.x as f64 + 1.0 + pad));
    let (s, nn) = (lat(tile.y as f64 + 1.0 + pad), lat(tile.y as f64 - pad));
    fn points(v: &serde_json::Value, out: &mut Vec<[f64; 2]>) {
        match v.as_array() {
            Some(a) if a.len() == 2 && a[0].is_number() => {
                out.push([a[0].as_f64().unwrap(), a[1].as_f64().unwrap()])
            }
            Some(a) => a.iter().for_each(|c| points(c, out)),
            None => {}
        }
    }
    let mut pts = Vec::new();
    let mut polygons = 0;
    for f in features {
        assert!(f["properties"]["_layer"].is_string());
        // Exterior rings are counterclockwise (RFC 7946)
        if f["geometry"]["type"] == "Polygon" {
            let mut ring = Vec::new();
            points(&f["geometry"]["coordinates"][0], &mut ring);
            let area: f64 = ring
                .windows(2)
                .map(|w| w[0][0] * w[1][1] - w[1][0] * w[0][1])
                .sum();
            assert!(area > 0.0, "{ring:?}");
            polygons += 1;
        }
        points(&f["geometry"]["coordinates"], &mut pts);
    }
    assert!(!pts.is_empty());
    assert!(polygons > 0);
    for [x, y] in pts {
        assert!(
            x >= w && x <= e && y >= s && y <= nn,
            "{x},{y} outside {tile}"
        );
    }
    // --layer narrows to one layer
    let name = &layers[0].name;
    let one = run(&["--layer", name]);
    let one = one["features"].as_array().unwrap();
    assert_eq!(one.len(), layers[0].features.len());
    assert!(one.iter().all(|f| f["properties"]["_layer"] == *name));
}

/// Metadata of layers that collect attributes from data (all_attributes) keeps their own
/// attributes even when the preceding layer emits nothing. Featureless layers are omitted from
/// metadata with `--omit-empty-layers`.
#[test]
fn metadata_fields_with_skipped_and_empty_layers() {
    let dir = tempfile::tempdir().unwrap();
    let fc = |props: &str| {
        format!(
            r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{props},"geometry":{{"type":"Point","coordinates":[141.35,43.06]}}}}]}}"#
        )
    };
    std::fs::write(dir.path().join("a.geojson"), fc(r#"{"only_a":1}"#)).unwrap();
    std::fs::write(dir.path().join("b.geojson"), fc(r#"{"only_b":"x"}"#)).unwrap();
    std::fs::write(
        dir.path().join("e.geojson"),
        r#"{"type":"FeatureCollection","features":[]}"#,
    )
    .unwrap();
    let schema = dir.path().join("s.yaml");
    std::fs::write(
        &schema,
        concat!(
            "name: t\nmaxzoom: 6\nsources:\n",
            "  a: {path: a.geojson}\n  b: {path: b.geojson}\n  e: {path: e.geojson}\nlayers:\n",
            "  - id: a\n    features: [{source: a, geometry: point, all_attributes: true}]\n",
            "  - id: b\n    features: [{source: b, geometry: point, all_attributes: true}]\n",
            "  - id: e\n    features: [{source: e, geometry: point, all_attributes: true}]\n",
        ),
    )
    .unwrap();
    let layers = |out: &Path| {
        PmtilesReader::open(out).unwrap().metadata().unwrap()["vector_layers"]
            .as_array()
            .unwrap()
            .clone()
    };
    let out = build_schema(&schema, dir.path(), "x.pmtiles", &["--exclude-layers", "a"]);
    let ls = layers(&out);
    assert_eq!(ls[0]["id"], "b");
    assert_eq!(ls[0]["fields"], serde_json::json!({"only_b": "String"}));
    // The featureless layer e is listed by default
    assert_eq!(ls.len(), 2);
    let out = build_schema(&schema, dir.path(), "y.pmtiles", &["--omit-empty-layers"]);
    let ids: Vec<String> = layers(&out)
        .iter()
        .map(|l| l["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, ["a", "b"]);
}

/// Layers built with `--only-layers` / `--exclude-layers` match a full build.
#[test]
fn layer_filter_keeps_the_other_layers_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let full = build_schema(&external_schema(), dir.path(), "full.pmtiles", &[]);
    let only = build_schema(
        &external_schema(),
        dir.path(),
        "only.pmtiles",
        &["--only-layers", "roads,pois"],
    );
    let without = build_schema(
        &external_schema(),
        dir.path(),
        "without.pmtiles",
        &["--exclude-layers", "roads,pois"],
    );
    let pick = |path: &Path, keep: &dyn Fn(&str) -> bool| -> Vec<String> {
        let mut v: Vec<String> = all_features(path)
            .into_iter()
            .filter(|(_, l, _)| keep(l))
            .map(|(t, l, f)| format!("{t} {l} {f:?}"))
            .collect();
        v.sort();
        v
    };
    let is_picked = |l: &str| l == "roads" || l == "pois";
    let all = |_: &str| true;
    let a = pick(&full, &is_picked);
    assert!(!a.is_empty());
    assert_eq!(pick(&only, &all), a);
    let b = pick(&full, &|l| !is_picked(l));
    assert!(!b.is_empty());
    assert_eq!(pick(&without, &all), b);

    // Metadata layers are filtered too
    let meta = PmtilesReader::open(&only).unwrap().metadata().unwrap();
    let ids: Vec<&str> = meta["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["roads", "pois"]);

    // Unknown layer names are an error
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(external_schema())
        .args(["-o", dir.path().join("x.pmtiles").to_str().unwrap()])
        .args(["--only-layers", "nosuch"])
        .env("RUST_LOG", "off")
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
}

/// Without `--bounds`, output is clipped to the OSM PBF header bounds (the Sapporo fixture has
/// 141.345,43.062,141.358,43.07).
#[test]
fn default_bounds_from_pbf_header() {
    let dir = tempfile::tempdir().unwrap();
    let osm = format!(
        "osm={}",
        root().join("tests/fixtures/sapporo.osm.pbf").display()
    );
    let out = dir.path().join("default.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(root().join("examples/minimal/schema.yaml"))
        .arg("-o")
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .args(["--source", &osm])
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let h = PmtilesReader::open(&out).unwrap().header;
    let got = [h.min_lon_e7, h.min_lat_e7, h.max_lon_e7, h.max_lat_e7];
    let want = [1_413_450_000, 430_620_000, 1_413_580_000, 430_700_000];
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() <= 10, "bounds {got:?}, want {want:?}");
    }
    // Compared with unclipped output, z14 tiles are only those touching the bounds
    let world = build(dir.path(), "world.pmtiles", &[]);
    let count = |p: &Path, z: u8| {
        PmtilesReader::open(p)
            .unwrap()
            .tiles()
            .unwrap()
            .iter()
            .filter(|(t, _)| t.z == z)
            .count()
    };
    assert!(count(&out, 14) < count(&world, 14));
}

#[test]
fn stats_list_the_largest_tile_of_each_zoom() {
    let dir = tempfile::tempdir().unwrap();
    let stats = dir.path().join("stats.json");
    let out = build_schema(
        &external_schema(),
        dir.path(),
        "out.pmtiles",
        &["--stats-json", stats.to_str().unwrap()],
    );
    let j: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stats).unwrap()).unwrap();
    assert_eq!(j["large_tiles"], 0);
    // total includes setup time (schema loading etc.)
    let secs = |k: &str| j[k].as_f64().unwrap();
    assert!(secs("setup_seconds") > 0.0);
    assert!(secs("total_seconds") >= secs("setup_seconds") + secs("read_seconds"));
    let reader = PmtilesReader::open(&out).unwrap();
    let mut expected: BTreeMap<u8, usize> = BTreeMap::new();
    for (t, d) in reader.tiles().unwrap() {
        let e = expected.entry(t.z).or_default();
        *e = (*e).max(d.len());
    }
    let largest = j["largest_tiles"].as_array().unwrap();
    assert_eq!(largest.len(), expected.len());
    for (l, (z, bytes)) in largest.iter().zip(&expected) {
        assert!(l["tile"].as_str().unwrap().starts_with(&format!("{z}/")));
        assert_eq!(l["bytes"].as_u64().unwrap(), *bytes as u64);
    }
}

#[test]
fn directory_output_has_the_same_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let pm = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let files = build_schema(&external_schema(), dir.path(), "tiles/", &[]);
    let pm = PmtilesReader::open(&pm).unwrap();
    let tiles = pm.tiles().unwrap();
    assert!(!tiles.is_empty());
    for (t, data) in &tiles {
        let f = files.join(format!("{}/{}/{}.pbf", t.z, t.x, t.y));
        assert_eq!(
            &std::fs::read(&f).unwrap()[..],
            &data[..],
            "{}",
            f.display()
        );
    }
    let count = walk(&files)
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "pbf"))
        .count();
    assert_eq!(count, tiles.len());
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(
        meta["vector_layers"],
        pm.metadata().unwrap()["vector_layers"]
    );

    // Directories can be read by inspect, compare and convert
    let run = |args: &[&std::ffi::OsStr]| -> String {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    let pm_path = dir.path().join("out.pmtiles");
    let (t, _) = tiles[tiles.len() / 2];
    let tile = format!("{}/{}/{}", t.z, t.x, t.y);
    let inspect = |p: &Path| {
        run(&[
            "inspect".as_ref(),
            p.as_os_str(),
            "--tile".as_ref(),
            tile.as_ref(),
        ])
    };
    assert_eq!(inspect(&files), inspect(&pm_path));
    let cmp = run(&[
        "compare".as_ref(),
        pm_path.as_os_str(),
        files.as_os_str(),
        "--tiles".as_ref(),
    ]);
    assert!(
        cmp.contains(&format!("tiles: {} same, 0 differ", tiles.len())),
        "{cmp}"
    );
    let back = dir.path().join("back.pmtiles");
    run(&["convert".as_ref(), files.as_os_str(), back.as_os_str()]);
    let back = PmtilesReader::open(&back).unwrap();
    assert_eq!(back.tiles().unwrap(), tiles);
    assert_eq!(back.header.min_zoom, pm.header.min_zoom);
    assert_eq!(back.header.max_zoom, pm.header.max_zoom);
    assert_eq!(
        back.metadata().unwrap()["vector_layers"],
        pm.metadata().unwrap()["vector_layers"]
    );
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Fetches TileJSON, style and tiles from `planetore serve` over HTTP.
#[test]
fn serve_tiles_over_http() {
    use std::io::{BufRead, BufReader, Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(&external_schema(), dir.path(), "out.pmtiles", &[]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("serve")
        .arg(&out)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let _guard = Kill(child);
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    // "serving ... at http://127.0.0.1:PORT/"
    let addr = line
        .trim()
        .rsplit("http://")
        .next()
        .unwrap()
        .trim_end_matches('/')
        .to_string();
    let get_with = |path: &str, headers: &str| -> (String, Vec<u8>) {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}\r\n").unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        (head, buf[end + 4..].to_vec())
    };
    // Accept gzip like a browser does
    let get = |path: &str| get_with(path, "Accept-Encoding: gzip, deflate, br\r\n");
    // Overlong requests are refused without reading them fully, and the server keeps running
    let (head, _) = get(&format!("/{}", "a".repeat(100_000)));
    assert!(head.starts_with("HTTP/1.1 431"), "{head}");
    let (head, body) = get("/tiles.json");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let tj: serde_json::Value = serde_json::from_slice(&body).unwrap();
    // No encoding for MVT ("mlt" for MLT)
    assert!(tj.get("encoding").is_none(), "{tj}");
    // Tile URLs carry the file version (/version)
    let version = |get: &dyn Fn(&str) -> (String, Vec<u8>)| {
        let (_, body) = get("/version");
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        v["version"].as_str().unwrap().to_string()
    };
    let v1 = version(&get);
    assert_eq!(
        tj["tiles"][0],
        format!("http://{addr}/tiles/{{z}}/{{x}}/{{y}}.pbf?v={v1}")
    );
    let names: Vec<&str> = tj["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"roads"), "{names:?}");
    // The generated style draws every layer
    let (_, body) = get("/style.json");
    let style: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        style["sources"]["planetore"]["url"],
        format!("http://{addr}/tiles.json")
    );
    for n in &names {
        assert!(
            style["layers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l["source-layer"] == *n)
        );
    }
    // Tiles are served as stored in the PMTiles (gzip)
    let r = PmtilesReader::open(&out).unwrap();
    let (t, data) = r.tiles().unwrap()[0];
    let (head, body) = get(&format!("/tiles/{}/{}/{}.pbf", t.z, t.x, t.y));
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(head.contains("Content-Encoding: gzip"), "{head}");
    assert!(head.contains("Cache-Control: no-cache"), "{head}");
    assert!(head.contains("Vary: Accept-Encoding"), "{head}");
    assert_eq!(body, data);
    // Clients that don't accept gzip get decompressed tiles
    let path = format!("/tiles/{}/{}/{}.pbf", t.z, t.x, t.y);
    let plain = gunzip(data).unwrap();
    for headers in [
        "",
        "Accept-Encoding: identity\r\n",
        "accept-encoding: br, gzip;q=0\r\n",
    ] {
        let (head, body) = get_with(&path, headers);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(!head.contains("Content-Encoding"), "{headers}: {head}");
        assert!(
            head.contains(&format!("Content-Length: {}", plain.len())),
            "{head}"
        );
        assert_eq!(body, plain, "{headers}");
    }
    let (head, _) = get_with(&path, "Accept-Encoding: *;q=0.5\r\n");
    assert!(head.contains("Content-Encoding: gzip"), "{head}");
    // Answer CORS preflights and refuse other methods
    let request = |method: &str| {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://example.com\r\n\
             Access-Control-Request-Method: GET\r\n\r\n"
        )
        .unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).unwrap();
        buf
    };
    let head = request("OPTIONS");
    assert!(head.starts_with("HTTP/1.1 204"), "{head}");
    assert!(head.contains("Access-Control-Allow-Origin: *"), "{head}");
    assert!(head.contains("Access-Control-Allow-Methods: GET"), "{head}");
    assert!(head.contains("Access-Control-Allow-Headers: *"), "{head}");
    let head = request("POST");
    assert!(head.starts_with("HTTP/1.1 405"), "{head}");
    assert!(head.contains("Allow: GET, HEAD, OPTIONS"), "{head}");
    // Versioned tile URLs are cacheable by the browser (the URL changes on rebuild)
    let (head, _) = get(&format!("/tiles/{}/{}/{}.pbf?v={v1}", t.z, t.x, t.y));
    assert!(
        head.contains("Cache-Control: public, max-age=86400, immutable"),
        "{head}"
    );
    let (head, _) = get(&format!("/tiles.json?v={v1}"));
    assert!(head.contains("Cache-Control: no-cache"), "{head}");
    // Not found
    let (head, _) = get("/tiles/0/0/0.mvt");
    let has_root = r.tile(TileCoord { z: 0, x: 0, y: 0 }).unwrap().is_some();
    assert!(head.starts_with(if has_root {
        "HTTP/1.1 200"
    } else {
        "HTTP/1.1 204"
    }));
    let (head, _) = get("/nothing");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    // Without a second file there is no /b/
    let (head, _) = get("/b/tiles.json");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    let (_, body) = get("/info");
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        info,
        serde_json::json!({"files": ["out.pmtiles"], "compare": false})
    );
    let (head, body) = get("/");
    assert!(head.contains("text/html"));
    assert!(String::from_utf8(body).unwrap().contains("maplibre"));
    // Rebuilding changes the version (the viewer reloads tiles on it)
    assert_eq!(build(dir.path(), "out.pmtiles", &[]), out);
    let v2 = version(&get);
    assert_ne!(v1, v2);
    let (_, body) = get("/tiles.json");
    let tj: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        tj["tiles"][0]
            .as_str()
            .unwrap()
            .ends_with(&format!("?v={v2}"))
    );
}

#[test]
fn check_style_against_the_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let style = dir.path().join("style.json");
    let write_style = |layers: serde_json::Value| {
        let s = serde_json::json!({
            "version": 8,
            "sources": {"v": {"type": "vector", "url": "x"}, "dem": {"type": "raster-dem"}},
            "layers": layers,
        });
        std::fs::write(&style, s.to_string()).unwrap();
    };
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("check-style")
            .arg(&style)
            .arg(&out)
            .args(extra)
            .output()
            .unwrap()
    };
    write_style(serde_json::json!([
        {"id": "bg", "type": "background"},
        {"id": "roads", "type": "line", "source": "v", "source-layer": "roads",
         "filter": ["match", ["get", "class"], ["primary", "no_such_class"], true, false]},
    ]));
    let o = run(&["--values"]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        o.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        text.contains("checked 1 style layers on source 'v'"),
        "{text}"
    );
    assert!(text.contains("roads.class = \"no_such_class\""), "{text}");
    assert!(!text.contains("\"primary\""), "{text}");

    write_style(serde_json::json!([
        {"id": "rail", "type": "line", "source": "v", "source-layer": "railway"},
        {"id": "names", "type": "symbol", "source": "v", "source-layer": "roads",
         "layout": {"text-field": "{name:xx}"}},
    ]));
    let o = run(&[]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(!o.status.success(), "{text}");
    assert!(text.contains("railway  (used by rail)"), "{text}");
    assert!(text.contains("roads.name:xx  (used by names)"), "{text}");
    assert!(!run(&["--source", "dem"]).status.success());
    // --json has the same content, with exit code 1 if something is missing
    let o = run(&["--json"]);
    assert!(!o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(
        v["missing_layers"],
        serde_json::json!([{"source_layer": "railway", "used_by": ["rail"]}])
    );
    assert_eq!(
        v["missing_fields"],
        serde_json::json!([{"source_layer": "roads", "field": "name:xx", "used_by": ["names"]}])
    );
    assert!(v.get("missing_values").is_none());
}

/// `--tile-compression none` writes uncompressed tiles with the same contents as gzip, and
/// convert round-trips between them.
#[test]
fn uncompressed_tiles() {
    use planetore_core::pmtiles::{COMPRESSION_GZIP, COMPRESSION_NONE};
    let dir = tempfile::tempdir().unwrap();
    let gz_path = build_schema(&external_schema(), dir.path(), "gz.pmtiles", &[]);
    let raw_path = build_schema(
        &external_schema(),
        dir.path(),
        "raw.pmtiles",
        &["--tile-compression", "none"],
    );
    let gz = PmtilesReader::open(&gz_path).unwrap();
    let raw = PmtilesReader::open(&raw_path).unwrap();
    assert_eq!(gz.header.tile_compression, COMPRESSION_GZIP);
    assert_eq!(raw.header.tile_compression, COMPRESSION_NONE);
    let (gt, rt) = (gz.tiles().unwrap(), raw.tiles().unwrap());
    assert_eq!(gt.len(), rt.len());
    for ((t1, a), (t2, b)) in gt.iter().zip(&rt) {
        assert_eq!(t1, t2);
        assert!(!b.starts_with(&[0x1f, 0x8b]), "{t2} is gzipped");
        assert_eq!(gunzip(a).unwrap(), *b, "{t1}");
    }

    let run = |args: &[&std::ffi::OsStr]| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .output()
            .unwrap()
    };
    // From gzip PMTiles to an uncompressed directory (for static hosting) and back
    let files = dir.path().join("files/");
    let o = run(&[
        "convert".as_ref(),
        gz_path.as_os_str(),
        files.as_os_str(),
        "--tile-compression".as_ref(),
        "none".as_ref(),
    ]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(files.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(meta["tile_compression"], "none");
    for (t, b) in &rt {
        let f = files.join(format!("{}/{}/{}.pbf", t.z, t.x, t.y));
        assert_eq!(&std::fs::read(&f).unwrap()[..], &b[..], "{}", f.display());
    }
    let back = dir.path().join("back.pmtiles");
    let o = run(&["convert".as_ref(), files.as_os_str(), back.as_os_str()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let back = PmtilesReader::open(&back).unwrap();
    assert_eq!(back.header.tile_compression, COMPRESSION_GZIP);
    assert_eq!(back.tiles().unwrap(), gt, "gzip again gives the same bytes");
    // Uncompressed PMTiles to MBTiles gets gzipped; uncompressed MBTiles are never written
    let mb = dir.path().join("raw.mbtiles");
    let o = run(&["convert".as_ref(), raw_path.as_os_str(), mb.as_os_str()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = run(&[
        "convert".as_ref(),
        raw_path.as_os_str(),
        dir.path().join("x.mbtiles").as_os_str(),
        "--tile-compression".as_ref(),
        "none".as_ref(),
    ]);
    assert!(!o.status.success());
    let o = run(&[
        "build".as_ref(),
        external_schema().as_os_str(),
        "-o".as_ref(),
        dir.path().join("y.mbtiles").as_os_str(),
        "--tile-compression".as_ref(),
        "none".as_ref(),
    ]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("MBTiles stores gzip-compressed tiles"));
    // Uncompressed PMTiles are readable by inspect and compare
    let o = run(&[
        "compare".as_ref(),
        gz_path.as_os_str(),
        raw_path.as_os_str(),
        "--tiles".as_ref(),
    ]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(
        text.contains(&format!("tiles: {} same, 0 differ", gt.len())),
        "{text}"
    );
}

/// `build --watch` rebuilds when the schema changes (and survives a half-written, unreadable
/// schema).
#[test]
fn watch_rebuilds_when_the_schema_changes() {
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("schema.yaml");
    let original = std::fs::read_to_string(root().join("examples/minimal/schema.yaml")).unwrap();
    std::fs::write(&schema, &original).unwrap();
    let out = dir.path().join("out.pmtiles");
    let osm = format!(
        "osm={}",
        root().join("tests/fixtures/sapporo.osm.pbf").display()
    );
    let _child = Kill(
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("build")
            .arg(&schema)
            .arg("-o")
            .arg(&out)
            .args(["--tmp-dir"])
            .arg(dir.path())
            .args(["--source", &osm, "--bounds", "world", "--watch"])
            .env("RUST_LOG", "warn")
            .spawn()
            .expect("run planetore"),
    );
    let name_is = |want: &str| {
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(60) {
            if let Ok(r) = PmtilesReader::open(&out)
                && r.metadata().unwrap()["name"] == want
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the output never got the name {want:?}");
    };
    name_is("planetore minimal");
    // Unreadable schema: logs the failure and keeps waiting
    std::fs::write(&schema, format!("{original}\nbroken: [\n")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    std::fs::write(
        &schema,
        original.replace("name: planetore minimal", "name: watched"),
    )
    .unwrap();
    name_is("watched");
}

/// `planetore validate --self-intersections` finds no problems.
fn validate_ok(path: &Path) {
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("validate")
        .arg(path)
        .arg("--self-intersections")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{}: {text}", path.display());
    assert!(text.contains("no problems found"), "{text}");

    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("validate")
        .arg(path)
        .arg("--json")
        .output()
        .unwrap();
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["errors"], 0, "{v}");
    assert_eq!(v["problems"], serde_json::json!([]), "{v}");
    assert!(v["tiles"].as_u64().unwrap() > 0, "{v}");
}

#[test]
fn outputs_are_valid_mvt() {
    let dir = tempfile::tempdir().unwrap();
    validate_ok(&build(dir.path(), "minimal.pmtiles", &[]));
    validate_ok(&build_schema(
        &external_schema(),
        dir.path(),
        "external.pmtiles",
        &[],
    ));
}

#[test]
fn prune_keeps_what_the_style_uses() {
    let dir = tempfile::tempdir().unwrap();
    let full = build(dir.path(), "full.pmtiles", &[]);
    let style = dir.path().join("style.json");
    std::fs::write(
        &style,
        serde_json::json!({
            "version": 8,
            "sources": {"t": {"type": "vector", "url": "pmtiles://x"}},
            "layers": [{
                "id": "roads", "type": "line", "source": "t", "source-layer": "roads", "minzoom": 12,
                "filter": ["==", "class", "primary"],
                "paint": {"line-width": ["match", ["get", "brunnel"], "bridge", 3, 1]},
            }],
        })
        .to_string(),
    )
    .unwrap();
    let out = dir.path().join("pruned.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("prune")
        .arg(&full)
        .arg("-o")
        .arg(&out)
        .arg("--style")
        .arg(&style)
        .status()
        .unwrap();
    assert!(status.success());
    validate_ok(&out);
    let r = PmtilesReader::open(&out).unwrap();
    let fields = &r.metadata().unwrap()["vector_layers"][0]["fields"];
    assert_eq!(
        fields.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["brunnel", "class"]
    );
    let before = all_features(&full);
    let after = all_features(&out);
    // Tiles below z12 are gone; from z12 feature counts, IDs and geometry match, with only class and
    // brunnel attributes
    assert!(after.iter().all(|(t, _, _)| t.z >= 12));
    let kept: Vec<_> = before.iter().filter(|(t, _, _)| t.z >= 12).collect();
    assert_eq!(kept.len(), after.len());
    for ((ta, _, a), (tb, _, b)) in kept.into_iter().zip(&after) {
        assert_eq!((ta, a.id, &a.geometry), (tb, b.id, &b.geometry));
        let want: Vec<_> = a
            .attrs
            .iter()
            .filter(|(k, _)| k == "class" || k == "brunnel")
            .collect();
        assert_eq!(want, b.attrs.iter().collect::<Vec<_>>());
    }
}

#[test]
fn explain_shows_how_a_feature_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("explain.pmtiles");
    let osm = format!(
        "osm={}",
        root().join("tests/fixtures/sapporo.osm.pbf").display()
    );
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("build")
        .arg(root().join("examples/minimal/schema.yaml"))
        .arg("-o")
        .arg(&out)
        .args(["--source", &osm, "--bounds", "world"])
        .args(["--explain", "w30877762,w36185840,n999"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout);
    for want in [
        "way 30877762 (source 'osm', line)",
        "    highway=primary",
        "  [schema] roads rule 1 (line): matched z7-14",
        "  -> [schema] roads z7-14 line",
        "        name = \"札幌停車場線\"  (z12+)",
        "way 36185840 (source 'osm', line / polygon)",
        "  [schema] no rule looks at its tags",
        "  -> no rule or plugin made a feature from it",
        "node 999: not read from any source",
        "  308777622 roads: z8×2 z9×2",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    // Output tiles contain only the inspected features
    let ids: std::collections::BTreeSet<_> = all_features(&out)
        .into_iter()
        .map(|(_, _, f)| f.id)
        .collect();
    assert_eq!(ids.into_iter().collect::<Vec<_>>(), [Some(308777622)]);
}

#[test]
fn serve_compares_two_files() {
    use std::io::{BufRead, BufReader, Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let a = build(dir.path(), "a.pmtiles", &[]);
    let b = build_schema(&external_schema(), dir.path(), "b.pmtiles", &[]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("serve")
        .arg(&a)
        .arg("--compare")
        .arg(&b)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let _guard = Kill(child);
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .rsplit("http://")
        .next()
        .unwrap()
        .trim_end_matches('/')
        .to_string();
    let get = |path: &str| -> (String, Vec<u8>) {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept-Encoding: gzip\r\n\r\n"
        )
        .unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        (head, buf[end + 4..].to_vec())
    };
    let json = |path: &str| -> serde_json::Value {
        let (head, body) = get(path);
        assert!(head.starts_with("HTTP/1.1 200"), "{path}: {head}");
        serde_json::from_slice(&body).unwrap()
    };
    assert_eq!(
        json("/info"),
        serde_json::json!({"files": ["a.pmtiles", "b.pmtiles"], "compare": true})
    );
    // /b/ serves the second file
    let tj = json("/b/tiles.json");
    assert!(
        tj["tiles"][0]
            .as_str()
            .unwrap()
            .starts_with(&format!("http://{addr}/b/tiles/"))
    );
    assert_eq!(
        json("/b/style.json")["sources"]["planetore"]["url"],
        format!("http://{addr}/b/tiles.json")
    );
    let layers = |tj: &serde_json::Value| -> Vec<String> {
        tj["vector_layers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(layers(&json("/tiles.json")), ["roads"]);
    assert_ne!(layers(&tj), ["roads"]);
    let r = PmtilesReader::open(&b).unwrap();
    let (t, data) = r.tiles().unwrap()[0];
    let (head, body) = get(&format!("/b/tiles/{}/{}/{}.pbf", t.z, t.x, t.y));
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, data);
    assert!(json("/b/version")["version"].is_string());
    // The viewer is not under /b/
    let (head, _) = get("/b/");
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
}

/// When a served file is truncated in place (e.g. overwritten with `cp`), the server returns 500
/// instead of crashing, and serves the new content once written (mmap would die with SIGBUS).
#[test]
fn serve_survives_a_file_rewritten_in_place() {
    use std::io::{BufRead, BufReader, Read, Write};
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let original = std::fs::read(&out).unwrap();
    // The first 16 KiB are read on open, so test with a tile beyond that
    assert!(original.len() > 32 * 1024, "{}", original.len());
    let r = PmtilesReader::open(&out).unwrap();
    let (t, data) = *r.tiles().unwrap().last().unwrap();
    let data = data.to_vec();
    drop(r);
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("serve")
        .arg(&out)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut guard = Kill(child);
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .rsplit("http://")
        .next()
        .unwrap()
        .trim_end_matches('/')
        .to_string();
    let get = |path: &str| -> (String, Vec<u8>) {
        let mut s = std::net::TcpStream::connect(&addr).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept-Encoding: gzip\r\n\r\n"
        )
        .unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        (head, buf[end + 4..].to_vec())
    };
    let path = format!("/tiles/{}/{}/{}.pbf", t.z, t.x, t.y);
    let (head, body) = get(&path);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, data);
    // Truncate in place (same file, shorter)
    std::fs::OpenOptions::new()
        .write(true)
        .open(&out)
        .unwrap()
        .set_len(16 * 1024)
        .unwrap();
    let (head, body) = get(&path);
    assert!(head.starts_with("HTTP/1.1 500"), "{head}");
    assert!(String::from_utf8_lossy(&body).contains("cut short"));
    assert!(guard.0.try_wait().unwrap().is_none(), "the server died");
    // After writing it back, the server reopens and serves it
    std::fs::write(&out, &original).unwrap();
    let (head, body) = get(&path);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert_eq!(body, data);
}

/// `all_attributes: true` emits every source attribute, restoring numeric and boolean types;
/// metadata fields also come from the features.
#[test]
fn all_attributes_keeps_every_column() {
    let dir = tempfile::tempdir().unwrap();
    let areas = root().join("tests/fixtures/external/areas.geojson");
    let schema = dir.path().join("all.yaml");
    std::fs::write(
        &schema,
        format!(
            r#"
name: all attributes
sources:
  areas: {{path: {areas:?}}}
layers:
  - id: areas
    features:
      - source: areas
        geometry: polygon
        all_attributes: true
        attributes:
          kind: {{tag: kind, type: integer}}   # the written attribute wins (dropped because the value is not an integer)
          label: {{tag: name}}
"#
        ),
    )
    .unwrap();
    let out = build_schema(&schema, dir.path(), "all.pmtiles", &[]);
    let mut props = BTreeMap::new();
    for (_, layer, f) in all_features(&out) {
        assert_eq!(layer, "areas");
        let attrs: BTreeMap<String, String> = f
            .attrs
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string()))
            .collect();
        props.insert(attrs["code"].clone(), attrs);
    }
    let a01 = &props["\"A01\""];
    assert_eq!(a01["name"], "\"駅前広場\"");
    assert_eq!(a01["label"], "\"駅前広場\"");
    assert_eq!(a01["rank"], "2");
    assert_eq!(a01["ratio"], "1.5");
    assert_eq!(a01["open"], "true");
    assert_eq!(a01["note"], "\"穴あき\"");
    assert!(!a01.contains_key("kind"), "{a01:?}");
    // Null columns are omitted; integral reals become integers (same as GeoJSON's 2)
    let a02 = &props["\"A02\""];
    assert!(!a02.contains_key("note"));
    assert_eq!(a02["ratio"], "2");
    assert_eq!(a02["open"], "false");

    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    assert_eq!(
        meta["vector_layers"][0]["fields"],
        serde_json::json!({
            "code": "String", "kind": "Number", "label": "String", "name": "String",
            "note": "String", "open": "Boolean", "rank": "Number", "ratio": "Number"
        })
    );
}

/// `tile -T NAME:TYPE` (`types` of `all_attributes`): converts to the given type and drops
/// attributes whose values cannot be converted.
#[test]
fn tile_attribute_types() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args([
            "--maxzoom",
            "10",
            "-T",
            "rank:string,ratio:int",
            "-T",
            "c*:int",
            "-o",
        ])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let mut seen = 0;
    for (_, _, f) in all_features(&out) {
        let attrs: BTreeMap<String, String> = f
            .attrs
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string()))
            .collect();
        if attrs.get("name").map(String::as_str) == Some("\"駅前広場\"") {
            assert_eq!(attrs["rank"], "\"2\"");
            assert_eq!(attrs["ratio"], "1");
            // code (A01) cannot become an integer, so it is dropped
            assert!(!attrs.contains_key("code"), "{attrs:?}");
            seen += 1;
        }
    }
    assert!(seen > 0);
    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    let fields = &meta["vector_layers"][0]["fields"];
    assert_eq!(fields["rank"], "String");
    assert_eq!(fields["ratio"], "Number");
    assert!(fields.get("code").is_none(), "{fields}");
}

#[test]
fn tile_id_attribute() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args(["--maxzoom", "8", "--id-attribute", "rank", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let mut seen = 0;
    for (_, _, f) in all_features(&out) {
        let rank = f
            .attrs
            .iter()
            .find(|(k, _)| k == "rank")
            .map(|(_, v)| v.to_string())
            .unwrap();
        assert_eq!(f.id.map(|i| i.to_string()), Some(rank));
        seen += 1;
    }
    assert!(seen > 0);
}

#[test]
fn tile_warns_about_coordinates_outside_lon_lat() {
    let dir = tempfile::tempdir().unwrap();
    let warn = |name: &str, coords: &str| -> String {
        let src = dir.path().join(name);
        std::fs::write(
            &src,
            format!(
                r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","properties":{{}},"geometry":{{"type":"LineString","coordinates":{coords}}}}}]}}"#
            ),
        )
        .unwrap();
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&src)
            .args(["--maxzoom", "4", "-o"])
            .arg(dir.path().join(format!("{name}.pmtiles")))
            .arg("--tmp-dir")
            .arg(dir.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore");
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    // Latitude first: swapping puts it inside the range
    let log = warn("latlon.geojson", "[[43.0, 141.3], [43.1, 141.4]]");
    assert!(log.contains("probably latitude first"), "{log}");
    // Projected CRS: swapping does not help
    let log = warn("projected.geojson", "[[-41000, -100000], [-40000, -99000]]");
    assert!(log.contains("projected CRS"), "{log}");
    assert!(!log.contains("latitude first"), "{log}");
    let log = warn("ok.geojson", "[[141.3, 43.0], [141.4, 43.1]]");
    assert!(!log.contains("outside longitude/latitude"), "{log}");
}

#[test]
fn inspect_stops_quietly_when_the_reader_closes_the_pipe() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    // Like `planetore inspect ... | head -c 16`: read a little, then close
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("inspect")
        .arg(&out)
        .args(["--tile", "14/14625/6016", "--geojson"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut head = [0u8; 16];
    child.stdout.take().unwrap().read_exact(&mut head).unwrap();
    let o = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("panicked"), "{err}");
}

#[test]
fn check_style_says_when_the_arguments_are_swapped() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let style = dir.path().join("style.json");
    std::fs::write(&style, r#"{"version":8,"sources":{},"layers":[]}"#).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check-style")
        .arg(&out)
        .arg(&style)
        .output()
        .expect("run planetore check-style");
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("the style first, then the tiles"), "{err}");
}

#[test]
fn an_output_that_is_an_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let before = std::fs::read(&out).unwrap();
    let pbf = dir.path().join("in.osm.pbf");
    std::fs::copy(root().join("tests/fixtures/sapporo.osm.pbf"), &pbf).unwrap();
    let pbf_before = std::fs::read(&pbf).unwrap();
    let run = |args: &[&std::ffi::OsStr]| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .output()
            .expect("run planetore")
    };
    let o = out.as_os_str();
    for args in [
        vec![
            "extract".as_ref(),
            o,
            "-o".as_ref(),
            o,
            "--zoom".as_ref(),
            "0..5".as_ref(),
        ],
        vec!["merge".as_ref(), o, "-o".as_ref(), o],
        vec![
            "readings".as_ref(),
            pbf.as_os_str(),
            "-o".as_ref(),
            pbf.as_os_str(),
        ],
        vec![
            "tile".as_ref(),
            pbf.as_os_str(),
            "-o".as_ref(),
            pbf.as_os_str(),
            "--tmp-dir".as_ref(),
            dir.path().as_os_str(),
        ],
    ] {
        let r = run(&args);
        assert!(!r.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&r.stderr);
        assert!(err.contains("is also an input"), "{err}");
    }
    assert!(std::fs::read(&out).unwrap() == before);
    assert!(std::fs::read(&pbf).unwrap() == pbf_before);
}

#[test]
fn tile_where_filters_features() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args([
            "--maxzoom",
            "8",
            "--where",
            "${rank <= 3 and kind != 'district'}",
            "-o",
        ])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let codes: BTreeSet<String> = all_features(&out)
        .into_iter()
        .filter_map(|(_, _, f)| {
            f.attrs
                .iter()
                .find(|(k, _)| k == "code")
                .map(|(_, v)| v.to_string())
        })
        .collect();
    assert_eq!(
        codes,
        BTreeSet::from(["\"A01\"".to_string(), "\"A02\"".to_string()])
    );
}

#[test]
fn tile_cluster_accumulates_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args([
            "--maxzoom",
            "6",
            "--cluster",
            "50",
            "--accumulate-attribute",
            "rank:sum,code:comma",
            "--accumulate-attribute",
            "ratio:max",
            "-o",
        ])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let clusters: Vec<BTreeMap<String, String>> = all_features(&out)
        .into_iter()
        .filter(|(t, _, _)| t.z == 0)
        .map(|(_, _, f)| {
            f.attrs
                .iter()
                .map(|(k, v)| (k.clone(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        })
        .filter(|a| a.contains_key("point_count"))
        .collect();
    assert_eq!(clusters.len(), 1, "{clusters:?}");
    let c = &clusters[0];
    // Information center (P01, rank 6, ratio 0.25) and assembly point (G01, rank 8, ratio 1)
    assert_eq!(c["point_count"], "2");
    assert_eq!(c["rank"], "14");
    assert_eq!(c["code"], "\"P01,G01\"");
    assert_eq!(c["ratio"], "1");
}

#[test]
fn tile_reads_topojson() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("wards.topojson");
    // Two adjacent wards (shared edge is arc 0) with quantized coordinates
    std::fs::write(
        &input,
        r#"{"type": "Topology",
            "transform": {"scale": [0.001, 0.001], "translate": [141.3, 43.0]},
            "objects": {"wards": {"type": "GeometryCollection", "geometries": [
              {"type": "Polygon", "id": 1, "properties": {"name": "西区"}, "arcs": [[0, 1]]},
              {"type": "Polygon", "id": 2, "properties": {"name": "東区"}, "arcs": [[2, -1]]}]}},
            "arcs": [[[50, 0], [0, 50]], [[50, 50], [-50, 0], [0, -50], [50, 0]],
                     [[50, 0], [50, 0], [0, 50], [-50, 0]]]}"#,
    )
    .unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .args(["--maxzoom", "10", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let names: BTreeSet<(String, String, Option<u64>)> = all_features(&out)
        .into_iter()
        .filter(|(t, _, _)| t.z == 10)
        .map(|(_, layer, f)| {
            let name = f
                .attrs
                .iter()
                .find(|(k, _)| k == "name")
                .map(|(_, v)| v.to_string())
                .unwrap_or_default();
            (layer, name, f.id)
        })
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            ("wards".to_string(), "\"西区\"".to_string(), Some(10)),
            ("wards".to_string(), "\"東区\"".to_string(), Some(20)),
        ])
    );
}

/// Builds up to z20 without coordinate drift at z20; z21 is rejected.
#[test]
fn tile_high_zoom() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("t.pmtiles");
    let run = |maxzoom: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(root().join("tests/fixtures/external/areas.geojson"))
            .args(["--minzoom", "18", "--maxzoom", maxzoom, "-o"])
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .env("RUST_LOG", "error")
            .status()
            .expect("run planetore")
    };
    assert!(!run("21").success());
    assert!(run("20").success());
    assert_eq!(PmtilesReader::open(&out).unwrap().header.max_zoom, 20);
    // Information center (P01) is at 141.3508, 43.0686
    let n = (1u32 << 20) as f64;
    let w = planetore_core::geom::lonlat_to_world(141.3508, 43.0686);
    let t = TileCoord::new(20, (w[0] * n) as u32, (w[1] * n) as u32);
    let tile_point_to_lonlat = |t: TileCoord, p: [i32; 2]| {
        let e = planetore_core::geom::EXTENT as f64;
        let (lon, lat) = planetore_core::geom::world_to_lonlat([
            (t.x as f64 + p[0] as f64 / e) / n,
            (t.y as f64 + p[1] as f64 / e) / n,
        ]);
        [lon, lat]
    };
    let mut found = false;
    for (tile, _, f) in all_features(&out) {
        if tile != t || !f.attrs.iter().any(|(_, v)| v.to_string() == "\"P01\"") {
            continue;
        }
        let TileGeometry::Point(ps) = &f.geometry else {
            panic!("{:?}", f.geometry)
        };
        let [lon, lat] = tile_point_to_lonlat(tile, ps[0]);
        assert!(
            (lon - 141.3508).abs() < 1e-6 && (lat - 43.0686).abs() < 1e-6,
            "{lon} {lat}"
        );
        found = true;
    }
    assert!(found);
}

#[test]
fn tile_drop_rate_thins_points_below_base_zoom() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("pts.csv");
    // 4,000 points around Sapporo (a slightly jittered grid)
    let mut csv = String::from("i,lon,lat\n");
    for i in 0..4000 {
        let (a, b) = (i % 80, i / 80);
        csv += &format!(
            "{i},{},{}\n",
            141.30 + a as f64 * 0.0011 + (i * 7 % 13) as f64 * 1e-5,
            43.00 + b as f64 * 0.0013 + (i * 5 % 11) as f64 * 1e-5
        );
    }
    std::fs::write(&input, csv).unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .args(["--maxzoom", "12", "-r", "2.5", "-B", "11", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    // Points inside each tile (excluding buffer) per zoom
    let mut per_zoom = BTreeMap::<u8, usize>::new();
    for (t, _, f) in all_features(&out) {
        if let TileGeometry::Point(ps) = &f.geometry {
            let inside = ps
                .iter()
                .filter(|p| (0..4096).contains(&p[0]) && (0..4096).contains(&p[1]))
                .count();
            *per_zoom.entry(t.z).or_default() += inside;
        }
    }
    assert_eq!(per_zoom[&12], 4000);
    assert_eq!(per_zoom[&11], 4000);
    for (z, k) in [(10u8, 1), (9, 2), (8, 3)] {
        let want = 4000.0 / 2.5f64.powi(k);
        let got = per_zoom[&z] as f64;
        assert!((got / want - 1.0).abs() < 0.15, "z{z}: {got} vs {want}");
    }
}

/// `--drop-polygons` also thins polygons with `--drop-rate` (lines are not thinned without
/// `--drop-lines`).
#[test]
fn tile_drop_rate_thins_polygons_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("shapes.geojsonl");
    // 2,000 polygons 0.01 degrees square and 2,000 lines 0.01 degrees long around Sapporo
    let mut s = String::new();
    for i in 0..4000 {
        let (a, b) = (i % 80, i / 80);
        let (x, y) = (141.0 + a as f64 * 0.011, 42.8 + b as f64 * 0.011);
        let g = if i % 2 == 0 {
            format!(
                "{{\"type\":\"Polygon\",\"coordinates\":[[[{x},{y}],[{},{y}],[{},{}],[{x},{}],[{x},{y}]]]}}",
                x + 0.01,
                x + 0.01,
                y + 0.01,
                y + 0.01
            )
        } else {
            format!(
                "{{\"type\":\"LineString\",\"coordinates\":[[{x},{y}],[{},{}]]}}",
                x + 0.01,
                y + 0.005
            )
        };
        s += &format!("{{\"type\":\"Feature\",\"properties\":{{\"i\":{i}}},\"geometry\":{g}}}\n");
    }
    std::fs::write(&input, s).unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .args([
            "--minzoom",
            "8",
            "--maxzoom",
            "11",
            "-r",
            "2.5",
            "--drop-polygons",
            "--keep-all",
            "-o",
        ])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    // Emitted features (values of i) per zoom and kind
    let mut seen = BTreeMap::<(u8, bool), BTreeSet<String>>::new();
    for (t, _, f) in all_features(&out) {
        let i = f
            .attrs
            .iter()
            .find(|(k, _)| k == "i")
            .unwrap()
            .1
            .to_string();
        let polygon = matches!(f.geometry, TileGeometry::Polygon(_));
        seen.entry((t.z, polygon)).or_default().insert(i);
    }
    let n = |z: u8, polygon: bool| seen.get(&(z, polygon)).map_or(0, BTreeSet::len);
    for z in 8..=11 {
        assert_eq!(n(z, false), 2000, "lines at z{z}");
    }
    assert_eq!(n(11, true), 2000);
    for (z, k) in [(10u8, 1), (9, 2)] {
        let want = 2000.0 / 2.5f64.powi(k);
        let got = n(z, true) as f64;
        assert!(
            (got / want - 1.0).abs() < 0.2,
            "polygons at z{z}: {got} vs {want}"
        );
    }
}

/// `inspect --geojson` without `--tile` prints all features of every tile at the zoom as GeoJSONSeq.
#[test]
fn inspect_writes_all_tiles_as_geojson_lines() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("a.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args(["--maxzoom", "10", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["inspect", "--geojson", "--zoom", "9-10"])
        .arg(&out)
        .output()
        .expect("run planetore");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let lines: Vec<serde_json::Value> = String::from_utf8(o.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let want = all_features(&out)
        .iter()
        .filter(|(t, _, _)| (9..=10).contains(&t.z))
        .count();
    assert_eq!(lines.len(), want);
    for f in &lines {
        assert_eq!(f["type"], "Feature");
        assert_eq!(f["properties"]["_layer"], "areas");
        let tile = f["properties"]["_tile"].as_str().unwrap();
        assert!(tile.starts_with("9/") || tile.starts_with("10/"), "{tile}");
    }
}

/// `--layer-from-attribute` puts features into a layer named by the attribute value (e.g. GeoJSON's
/// `tippecanoe.layer`).
#[test]
fn tile_routes_features_to_layers_by_value() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("mixed.geojson");
    let f = |layer: Option<&str>, n: i32| {
        let t = layer.map_or(String::new(), |l| {
            format!("\"tippecanoe\":{{\"layer\":\"{l}\"}},")
        });
        format!(
            "{{\"type\":\"Feature\",{t}\"properties\":{{\"n\":{n}}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{},43.0]}}}}",
            141.3 + n as f64 * 0.01
        )
    };
    let features = [
        f(Some("roads"), 1),
        f(Some("pois"), 2),
        f(None, 3),
        f(Some("mixed"), 4),
        f(Some("roads"), 5),
    ];
    std::fs::write(
        &input,
        format!(
            "{{\"type\":\"FeatureCollection\",\"features\":[{}]}}",
            features.join(",")
        ),
    )
    .unwrap();
    let out = dir.path().join("t.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .args([
            "-z",
            "10",
            "--layer-from-attribute",
            "tippecanoe.layer",
            "-o",
        ])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let mut by_layer: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (t, layer, f) in all_features(&out) {
        if t.z == 10 {
            let n = f
                .attrs
                .iter()
                .find(|(k, _)| k == "n")
                .unwrap()
                .1
                .to_string();
            by_layer.entry(layer).or_default().insert(n);
        }
    }
    let got: Vec<(String, Vec<String>)> = by_layer
        .into_iter()
        .map(|(l, ns)| (l, ns.into_iter().collect()))
        .collect();
    let want: Vec<(String, Vec<String>)> = [
        ("mixed", vec!["3", "4"]),
        ("pois", vec!["2"]),
        ("roads", vec!["1", "5"]),
    ]
    .into_iter()
    .map(|(l, ns)| (l.to_string(), ns.into_iter().map(String::from).collect()))
    .collect();
    assert_eq!(got, want);
}

/// `--generate-ids`: IDs of features from different files in one layer do not collide.
#[test]
fn tile_generate_ids_keeps_ids_apart() {
    let dir = tempfile::tempdir().unwrap();
    let ext = root().join("tests/fixtures/external");
    // Put GeoJSON and FlatGeobuf of the same data into one layer and count distinct IDs at max zoom
    let run = |name: &str, files: &[&str], extra: &[&str]| -> usize {
        let out = dir.path().join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .args(files.iter().map(|f| ext.join(f)))
            .args(["-l", "all", "-z", "10", "-o"])
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(extra)
            .env("RUST_LOG", "warn")
            .status()
            .expect("run planetore");
        assert!(status.success());
        all_features(&out)
            .iter()
            .filter(|(t, _, _)| t.z == 10)
            .map(|(_, _, f)| f.id.unwrap())
            .collect::<BTreeSet<_>>()
            .len()
    };
    let one = run("one.pmtiles", &["areas.geojson"], &[]);
    let both = ["areas.geojson", "areas.fgb"];
    // By default, features of the two files share IDs
    assert_eq!(run("plain.pmtiles", &both, &[]), one);
    assert_eq!(run("ids.pmtiles", &both, &["--generate-ids"]), 2 * one);
}

#[test]
fn tile_command_makes_a_layer_per_file() {
    let dir = tempfile::tempdir().unwrap();
    let ext = root().join("tests/fixtures/external");
    let out = dir.path().join("tile.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(ext.join("areas.geojson"))
        .arg(ext.join("areas.fgb"))
        .args(["--maxzoom", "12", "--attribution", "test data", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success(), "planetore tile failed");
    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    assert_eq!(meta["name"], "areas");
    assert_eq!(meta["attribution"], "test data");
    let layers: Vec<&str> = meta["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(layers, ["areas", "areas_2"]);
    assert_eq!(meta["vector_layers"][0]["fields"]["rank"], "Number");
    assert_eq!(meta["vector_layers"][0]["maxzoom"], 12);
    let mut seen = BTreeMap::new();
    for (_, layer, f) in all_features(&out) {
        let code = f
            .attrs
            .iter()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.to_string());
        *seen.entry((layer, code.is_some())).or_insert(0) += 1;
    }
    assert!(seen.keys().all(|(_, has_code)| *has_code), "{seen:?}");
    assert_eq!(seen.len(), 2, "{seen:?}");

    // --print-schema prints only the schema, which can be passed to build as-is; paths are relative
    // to the current directory
    std::fs::create_dir(dir.path().join("data")).unwrap();
    std::fs::copy(
        ext.join("areas.geojson"),
        dir.path().join("data/areas.geojson"),
    )
    .unwrap();
    let printed = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .current_dir(dir.path())
        .args([
            "tile",
            "data/areas.geojson",
            "--layer",
            "everything",
            "--print-schema",
        ])
        .output()
        .expect("run planetore");
    assert!(printed.status.success());
    let y = String::from_utf8(printed.stdout).unwrap();
    assert!(y.contains(r#"{path: "data/areas.geojson"}"#), "{y}");
    let schema = dir.path().join("printed.yaml");
    std::fs::write(&schema, &y).unwrap();
    let out = build_schema(&schema, dir.path(), "printed.pmtiles", &[]);
    assert!(all_features(&out).iter().all(|(_, l, _)| l == "everything"));
    assert!(!all_features(&out).is_empty());

    // --save-schema writes paths relative to the file's location (no tiles without -o)
    let saved = dir.path().join("recipes/saved.yaml");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .current_dir(dir.path())
        .args(["tile", "data/areas.geojson", "--layer", "everything"])
        .args(["--save-schema", "recipes/saved.yaml"])
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let y = std::fs::read_to_string(&saved).unwrap();
    assert!(y.contains(r#"{path: "../data/areas.geojson"}"#), "{y}");
    let again = build_schema(&saved, dir.path(), "saved.pmtiles", &[]);
    assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&again).unwrap());
}

/// The schema's `output:` sets build's output settings (options take precedence).
/// `tile --print-schema` writes output settings into `output:` too.
#[test]
fn schema_output_settings() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = dir.path().join("recipe.yaml");
    std::fs::write(
        &recipe,
        format!(
            "extends: {:?}\nsources: {{osm: {{type: osm, path: {:?}}}}}\n\
             output: {{path: out/recipe.pmtiles, bounds: world, tile_type: mlt}}\n",
            root()
                .join("examples/minimal/schema.yaml")
                .display()
                .to_string(),
            root()
                .join("tests/fixtures/sapporo.osm.pbf")
                .display()
                .to_string(),
        ),
    )
    .unwrap();
    let run = |extra: &[&str]| {
        let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("build")
            .arg(&recipe)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(extra)
            .env("RUST_LOG", "warn")
            .status()
            .expect("run planetore");
        assert!(status.success(), "planetore build failed");
    };
    // Output is relative to the schema file
    run(&[]);
    let out = dir.path().join("out/recipe.pmtiles");
    assert_eq!(
        PmtilesReader::open(&out).unwrap().header.tile_type,
        planetore_core::pmtiles::TILE_TYPE_MLT
    );
    // Options take precedence. Bounds (whole world) come from the schema, so the result matches the
    // one built with options
    let other = dir.path().join("other.pmtiles");
    run(&["-o", other.to_str().unwrap(), "--tile-type", "mvt"]);
    check_snapshot(&snapshot(&other), "minimal_sapporo.txt");

    let printed = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/areas.geojson"))
        .args([
            "-o",
            "a.pmtiles",
            "--tile-type",
            "mlt",
            "--max-tile-size",
            "300",
        ])
        .args(["--bounds", "141,43,142,44", "--print-schema"])
        .output()
        .expect("run planetore");
    assert!(printed.status.success());
    let y = String::from_utf8(printed.stdout).unwrap();
    assert!(y.contains("output:\n  path: "), "{y}");
    assert!(
        y.contains(
            "a.pmtiles\"\n  bounds: \"141,43,142,44\"\n  tile_type: mlt\n  max_tile_size: 300\n"
        ),
        "{y}"
    );
    assert!(!y.contains("tile_compression"), "{y}");
}

/// `tile --keep-small` keeps buildings too small at low zooms as 1 px squares instead of
/// dropping them; without it they are dropped as before.
#[test]
fn tile_keep_small_keeps_small_polygons() {
    let dir = tempfile::tempdir().unwrap();
    let run = |name: &str, extra: &[&str]| {
        let out = dir.path().join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(root().join("tests/fixtures/sapporo.osm.pbf"))
            .args(["--where", "has(building)", "-l", "bldg", "-o"])
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(extra)
            .env("RUST_LOG", "warn")
            .status()
            .expect("run planetore");
        assert!(status.success());
        let mut per_zoom = BTreeMap::new();
        let mut squares = 0;
        for (t, _, f) in all_features(&out) {
            *per_zoom.entry(t.z).or_insert(0) += 1;
            if t.z < 12
                && let TileGeometry::Polygon(ps) = &f.geometry
            {
                squares += ps
                    .iter()
                    .filter(|p| planetore_core::geom::ring_area2(&p[0]).abs() == 2 * 16 * 16)
                    .count();
            }
        }
        (per_zoom, squares)
    };
    let (dropped, _) = run("dropped.pmtiles", &[]);
    let (kept, squares) = run("kept.pmtiles", &["--keep-small"]);
    // Max zoom is unchanged; low zooms keep more, and the extra ones are 1 px squares
    assert_eq!(dropped[&14], kept[&14]);
    for z in 9..=12 {
        assert!(
            kept.get(&z).copied().unwrap_or(0) > dropped.get(&z).copied().unwrap_or(0),
            "z{z}: {kept:?} vs {dropped:?}"
        );
    }
    assert!(squares > 20, "{squares}");
}

/// `--detect-shared-borders`: simplifying adjacent polygons along aligned borders leaves no gaps
/// or overlaps.
#[test]
fn tile_shared_borders_leave_no_gaps() {
    let dir = tempfile::tempdir().unwrap();
    // 3 x 3 adjacent polygons whose borders are finely jittered point runs shared with the neighbor
    let (n, k, d) = (3usize, 10usize, 0.002f64);
    let mut seed = 7u64;
    let mut rnd = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    };
    let m = n * k;
    let grid: Vec<Vec<[f64; 2]>> = (0..=m)
        .map(|i| {
            (0..=m)
                .map(|j| {
                    let inner = |v: usize| v > 0 && v < m;
                    // Large waves (smaller near the outer edge) plus fine jitter
                    let wave = |v: usize| (v as f64 / k as f64 * std::f64::consts::TAU).sin() * 0.1;
                    let taper = |v: usize| (v as f64 / m as f64 * std::f64::consts::PI).sin();
                    let (dx, dy) = if inner(i) && inner(j) {
                        (
                            (wave(j) * taper(i) * k as f64 + rnd() * 0.3) * d,
                            (wave(i) * taper(j) * k as f64 + rnd() * 0.3) * d,
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    [141.0 + i as f64 * d + dx, 43.0 + j as f64 * d + dy]
                })
                .collect()
        })
        .collect();
    // Offset every other row by half, like bricks: a neighbor's corner then lies mid-edge, and
    // per-polygon simplification keeps it in one polygon but not the other, causing gaps/overlaps.
    let mut cells = Vec::new();
    for cj in 0..n {
        let mut xs: Vec<usize> = (0..=n).map(|c| c * k).collect();
        if cj % 2 == 1 {
            xs = std::iter::once(0)
                .chain((0..n).map(|c| c * k + k / 2))
                .chain(std::iter::once(m))
                .collect();
        }
        for w in xs.windows(2) {
            cells.push((w[0], cj * k, w[1], (cj + 1) * k));
        }
    }
    let mut fc = Vec::new();
    for (c, &(i0, j0, i1, j1)) in cells.iter().enumerate() {
        let mut ring = Vec::new();
        ring.extend((i0..i1).map(|i| grid[i][j0]));
        ring.extend((j0..j1).map(|j| grid[i1][j]));
        ring.extend((i0 + 1..=i1).rev().map(|i| grid[i][j1]));
        ring.extend((j0 + 1..=j1).rev().map(|j| grid[i0][j]));
        ring.push(ring[0]);
        fc.push(serde_json::json!({
            "type": "Feature",
            "properties": {"cell": c},
            "geometry": {"type": "Polygon", "coordinates": [ring]},
        }));
    }
    let input = dir.path().join("cells.geojson");
    std::fs::write(
        &input,
        serde_json::json!({"type": "FeatureCollection", "features": fc}).to_string(),
    )
    .unwrap();
    let run = |name: &str, extra: &[&str]| -> Vec<(i128, i128, usize)> {
        let out = dir.path().join(name);
        let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&input)
            .args(["-o"])
            .arg(&out)
            .args(["--minzoom", "8", "--maxzoom", "11", "--tmp-dir"])
            .arg(dir.path())
            .args(extra)
            .env("RUST_LOG", "warn")
            .status()
            .expect("run planetore");
        assert!(status.success());
        // Per tile: sum of areas, area of the union, and ring count of the union
        let mut by_tile: BTreeMap<TileCoord, Vec<Vec<Vec<[i32; 2]>>>> = BTreeMap::new();
        for (t, _, f) in all_features(&out) {
            if let TileGeometry::Polygon(ps) = f.geometry {
                by_tile.entry(t).or_default().extend(ps);
            }
        }
        by_tile
            .values()
            .map(|ps| {
                let area = |ps: &[Vec<Vec<[i32; 2]>>]| -> i128 {
                    ps.iter()
                        .flatten()
                        .map(|r| planetore_core::geom::ring_area2(r))
                        .sum()
                };
                let union = planetore_core::geom::fix_polygons(ps).unwrap_or_else(|| ps.clone());
                (area(ps), area(&union), union.iter().map(Vec::len).sum())
            })
            .collect()
    };
    let shared = run("shared.pmtiles", &["--detect-shared-borders"]);
    assert!(!shared.is_empty());
    for (sum, union, rings) in &shared {
        assert_eq!(sum, union, "{shared:?}");
        assert_eq!(*rings, 1, "{shared:?}");
    }
    // Per-polygon simplification leaves gaps or overlaps somewhere
    let apart = run("apart.pmtiles", &[]);
    assert!(
        apart
            .iter()
            .any(|(sum, union, rings)| sum != union || *rings > 1),
        "{apart:?}"
    );
}

/// Handling of over-limit tiles: feature count limit, coalescing identical attributes, failing,
/// raising max zoom.
#[test]
fn tile_oversize_options() {
    let dir = tempfile::tempdir().unwrap();
    // 3000 points around Sapporo with 3 kinds
    let mut s = String::new();
    let mut seed = 3u64;
    let mut rnd = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..3000 {
        let (lon, lat) = (141.2 + rnd() * 0.3, 43.0 + rnd() * 0.15);
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"kind\":{}}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n",
            i % 3
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let run = |name: &str, extra: &[&str]| -> (std::process::Output, PathBuf) {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&pts)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(extra)
            .env("RUST_LOG", "info")
            .output()
            .expect("run planetore");
        (o, out)
    };
    let features = |out: &Path| -> BTreeMap<TileCoord, usize> {
        let mut n = BTreeMap::new();
        for (t, _, _) in all_features(out) {
            *n.entry(t).or_insert(0) += 1;
        }
        n
    };

    // Feature count limit: thinned to fit below max zoom; max zoom is not thinned
    let (o, out) = run("limit.pmtiles", &["-z", "8", "--max-tile-features", "300"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let n = features(&out);
    for (t, c) in &n {
        if t.z < 8 {
            assert!(*c <= 300, "{t}: {c}");
        }
    }
    assert!(n.iter().any(|(t, c)| t.z == 8 && *c > 300), "{n:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("still over the limit"), "{err}");

    // Fail
    let (o, _) = run(
        "fail.pmtiles",
        &[
            "-z",
            "8",
            "--max-tile-features",
            "300",
            "--fail-on-oversize",
        ],
    );
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("over the limit after thinning"), "{err}");

    // Coalescing identical attributes: 3 multipoints (one per kind) at every zoom, keeping all points
    let (o, out) = run(
        "coalesce.pmtiles",
        &[
            "-z",
            "8",
            "--max-tile-features",
            "300",
            "--coalesce-as-needed",
            "--keep-all",
            "--fail-on-oversize",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let mut points_at_8 = 0;
    for (t, _, f) in all_features(&out) {
        if let TileGeometry::Point(ps) = &f.geometry
            && t.z == 8
        {
            // Buffer points overlap neighboring tiles, so count only points inside the tile
            points_at_8 += ps
                .iter()
                .filter(|p| (0..4096).contains(&p[0]) && (0..4096).contains(&p[1]))
                .count();
        }
    }
    assert_eq!(points_at_8, 3000);
    assert!(
        features(&out).values().all(|c| *c <= 3),
        "{:?}",
        features(&out)
    );

    // Raise max zoom until max-zoom tiles fit the limit
    let (o, out) = run(
        "extend.pmtiles",
        &[
            "-z",
            "8",
            "--max-tile-features",
            "300",
            "--extend-zooms-if-still-dropping",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let r = PmtilesReader::open(&out).unwrap();
    let max = r.header.max_zoom;
    assert!(max > 8, "{max}");
    let n = features(&out);
    assert!(n.values().all(|c| *c <= 300), "{n:?}");
    let inside = all_features(&out)
        .into_iter()
        .filter(|(t, _, f)| {
            t.z == max
                && matches!(&f.geometry, TileGeometry::Point(p)
                    if (0..4096).contains(&p[0][0]) && (0..4096).contains(&p[0][1]))
        })
        .count();
    assert_eq!(inside, 3000);
}

#[test]
fn drop_as_needed_keeps_tiles_under_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    // 3000 points around Sapporo (inside one z8 tile), fattened with attributes
    let mut s = String::new();
    let mut seed = 1u64;
    let mut rnd = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..3000 {
        let (lon, lat) = (141.2 + rnd() * 0.3, 43.0 + rnd() * 0.15);
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"i\":{i},\"note\":\"point number {i} with some text\"}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let schema = dir.path().join("drop.yaml");
    std::fs::write(
        &schema,
        format!(
            r#"
name: drop
maxzoom: 8
sources:
  pts: {{path: {pts:?}}}
layers:
  - id: pts
    drop_as_needed: true
    features:
      - {{source: pts, geometry: point, all_attributes: true}}
"#
        ),
    )
    .unwrap();
    let out = build_schema(
        &schema,
        dir.path(),
        "drop.pmtiles",
        &["--max-tile-size", "8"],
    );
    let r = PmtilesReader::open(&out).unwrap();
    let mut per_zoom = BTreeMap::new();
    for (tile, data) in r.tiles().unwrap() {
        if tile.z < 8 {
            assert!(data.len() <= 8 * 1024, "{tile} is {} bytes", data.len());
        }
        let set = per_zoom.entry(tile.z).or_insert_with(BTreeSet::new);
        for l in decode_tile(&gunzip(data).unwrap()).unwrap() {
            for f in l.features {
                let i = f.attrs.iter().find(|(k, _)| k == "i").unwrap();
                set.insert(i.1.to_string());
            }
        }
    }
    let counts: BTreeMap<u8, usize> = per_zoom.iter().map(|(z, s)| (*z, s.len())).collect();
    // Max zoom is not thinned
    assert_eq!(counts[&8], 3000);
    assert!(counts[&0] < 3000 && counts[&0] > 100, "{counts:?}");

    // Without drop_as_needed nothing is thinned
    let keep = dir.path().join("keep.yaml");
    std::fs::write(
        &keep,
        std::fs::read_to_string(&schema)
            .unwrap()
            .replace("    drop_as_needed: true\n", ""),
    )
    .unwrap();
    let out = build_schema(&keep, dir.path(), "keep.pmtiles", &["--max-tile-size", "8"]);
    let r = PmtilesReader::open(&out).unwrap();
    for (tile, data) in r.tiles().unwrap() {
        if tile.z == 0 {
            let n: usize = decode_tile(&gunzip(data).unwrap())
                .unwrap()
                .iter()
                .map(|l| l.features.len())
                .sum();
            assert_eq!(n, 3000);
        }
    }
}

#[test]
fn kmz_source() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("kmz.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(root().join("tests/fixtures/external/places.kmz"))
        .args(["--maxzoom", "14", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let mut seen = BTreeSet::new();
    for (tile, layer, f) in all_features(&out) {
        if tile.z != 14 {
            continue;
        }
        assert_eq!(layer, "places");
        let get = |k: &str| {
            f.attrs
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        };
        seen.insert((
            get("folder"),
            get("name"),
            format!("{:?}", f.geometry.geometry_type()),
            get("lines"),
        ));
    }
    let seen: Vec<String> = seen
        .into_iter()
        .map(|(a, b, c, d)| format!("{a} {b} {c} {d}"))
        .collect();
    assert_eq!(
        seen,
        [
            "\"散歩道\" \"北口の道\" Line ",
            "\"散歩道\" \"広場\" Point ",
            "\"散歩道\" \"広場\" Polygon ",
            "\"駅\" \"さっぽろ駅（地下鉄）\" Point ",
            "\"駅\" \"札幌駅\" Point 4", // all_attributes turns numeric-looking values into numbers
        ]
    );
}

#[test]
fn tile_reads_standard_input() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("stdin.pmtiles");
    // GeoJSONSeq (no extension, so detected from contents)
    let text =
        std::fs::read_to_string(root().join("tests/fixtures/external/areas.geojson")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let lines: String = v["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| format!("{f}\n"))
        .collect();
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["tile", "-", "--maxzoom", "14", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("run planetore");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(lines.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
    let feats = all_features(&out);
    assert!(feats.iter().all(|(_, l, _)| l == "stdin"));
    let codes: BTreeSet<String> = feats
        .iter()
        .flat_map(|(_, _, f)| f.attrs.iter().filter(|(k, _)| k == "code"))
        .map(|(_, v)| v.to_string())
        .collect();
    assert!(codes.contains("\"A01\""), "{codes:?}");
    // Temp files are removed
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with("planetore-stdin"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// SIGTERM while reading stdin removes the temp directory and exits, even if stderr's reader
/// closed early (`2>&1 | head`).
#[cfg(unix)]
#[test]
fn interrupted_while_reading_standard_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["tile", "-", "-o"])
        .arg(dir.path().join("out.pmtiles"))
        .arg("--tmp-dir")
        .arg(dir.path())
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run planetore");
    drop(child.stderr.take());
    let stdin_dirs = || -> Vec<PathBuf> {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("planetore-stdin")
            })
            .collect()
    };
    // Wait for reading to start (temp file created)
    let started = std::time::Instant::now();
    while !stdin_dirs().iter().any(|d| d.join("stdin").exists()) {
        assert!(started.elapsed().as_secs() < 30, "did not start reading");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // SAFETY: only sends a signal to the child process
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if started.elapsed().as_secs() >= 30 {
            let _ = child.kill();
            panic!("still running after SIGTERM");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(130), "{status:?}");
    assert!(stdin_dirs().is_empty(), "{:?}", stdin_dirs());
}

#[test]
fn tile_include_and_exclude_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let fields = |extra: &[&str]| -> Vec<String> {
        let out = dir.path().join("attrs.pmtiles");
        let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(root().join("tests/fixtures/external/areas.geojson"))
            .args(extra)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .env("RUST_LOG", "warn")
            .status()
            .expect("run planetore");
        assert!(status.success());
        let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
        meta["vector_layers"][0]["fields"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    assert_eq!(
        fields(&[]),
        ["code", "kind", "name", "note", "open", "rank", "ratio"]
    );
    assert_eq!(fields(&["-x", "note,r*"]), ["code", "kind", "name", "open"]);
    assert_eq!(
        fields(&["--include", "r*,name", "--exclude", "ratio"]),
        ["name", "rank"]
    );
}

/// String columns stay strings even if they look numeric (types do not vary per feature).
#[test]
fn tile_keeps_text_columns_as_strings() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("codes.geojson");
    std::fs::write(
        &input,
        r#"{"type": "FeatureCollection", "features": [
{"type": "Feature", "properties": {"zip": "060", "code": "4", "n": 4},
 "geometry": {"type": "Point", "coordinates": [141.35, 43.06]}},
{"type": "Feature", "properties": {"zip": "7", "code": "12", "n": 5.5},
 "geometry": {"type": "Point", "coordinates": [141.36, 43.07]}}]}"#,
    )
    .unwrap();
    let out = dir.path().join("codes.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .arg("-o")
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    let fields = &meta["vector_layers"][0]["fields"];
    assert_eq!(fields["zip"], "String");
    assert_eq!(fields["code"], "String");
    assert_eq!(fields["n"], "Number");
}

/// `--cluster` merges nearby points; per zoom, the counts in tiles sum to the original count.
#[test]
fn tile_cluster_counts_add_up() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = String::new();
    let mut seed = 7u64;
    let mut rnd = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let n = 2000;
    for i in 0..n {
        let (lon, lat) = (141.0 + rnd() * 1.5, 42.8 + rnd() * 0.6);
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"i\":{i},\"w\":2}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let out = dir.path().join("cluster.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&pts)
        .args(["--maxzoom", "9", "--cluster", "20", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    assert_eq!(meta["vector_layers"][0]["fields"]["point_count"], "Number");
    let mut sums: BTreeMap<u8, (i64, usize)> = BTreeMap::new();
    for (tile, _, f) in all_features(&out) {
        let TileGeometry::Point(ps) = &f.geometry else {
            panic!("not a point");
        };
        let [x, y] = ps[0];
        if !(0..4096).contains(&x) || !(0..4096).contains(&y) {
            continue;
        }
        let count = f
            .attrs
            .iter()
            .find(|(k, _)| k == "point_count")
            .map_or(1, |(_, v)| match v {
                planetore_core::Value::Int(c) => *c,
                o => panic!("point_count is {o:?}"),
            });
        let e = sums.entry(tile.z).or_default();
        e.0 += count;
        e.1 += 1;
    }
    for (z, (total, features)) in &sums {
        assert_eq!(*total, n, "z{z}");
        if *z < 9 {
            assert!(*features < n as usize, "z{z}: {features} features");
        } else {
            // No clustering at max zoom
            assert_eq!(*features, n as usize);
        }
    }
    assert_eq!(sums[&0].1, 1);
}

/// Per-feature tippecanoe settings in GeoJSON (minzoom / maxzoom) apply and do not appear as
/// attributes.
#[test]
fn tile_honors_tippecanoe_zooms() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("zooms.geojson");
    std::fs::write(
        &input,
        r#"{"type": "FeatureCollection", "features": [
{"type": "Feature", "tippecanoe": {"minzoom": 5}, "properties": {"k": "late"},
 "geometry": {"type": "Point", "coordinates": [141.35, 43.06]}},
{"type": "Feature", "tippecanoe": {"maxzoom": 3, "layer": "x"}, "properties": {"k": "early"},
 "geometry": {"type": "Point", "coordinates": [141.36, 43.07]}},
{"type": "Feature", "properties": {"k": "always"},
 "geometry": {"type": "Point", "coordinates": [141.37, 43.08]}}]}"#,
    )
    .unwrap();
    let out = dir.path().join("zooms.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&input)
        .args(["--maxzoom", "8", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let mut seen: BTreeMap<String, BTreeSet<u8>> = BTreeMap::new();
    for (tile, _, f) in all_features(&out) {
        let keys: Vec<&str> = f.attrs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["k"]);
        let k = f.attrs[0].1.as_str().unwrap().to_string();
        seen.entry(k).or_default().insert(tile.z);
    }
    assert_eq!(seen["late"], (5..=8).collect());
    assert_eq!(seen["early"], (0..=3).collect());
    assert_eq!(seen["always"], (0..=8).collect());
}

/// tile turns OSM (including a PBF on stdin) into points for tagged nodes, polygons for closed
/// ways and relations with area tags, and lines for other ways.
#[test]
fn tile_splits_osm_into_points_lines_polygons() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("osm.pmtiles");
    let status = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["tile", "-", "--minzoom", "14", "-o"])
        .arg(&out)
        .arg("--tmp-dir")
        .arg(dir.path())
        .stdin(std::fs::File::open(root().join("tests/fixtures/sapporo.osm.pbf")).unwrap())
        .env("RUST_LOG", "warn")
        .status()
        .expect("run planetore");
    assert!(status.success());
    let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for (_, layer, f) in all_features(&out) {
        assert_eq!(layer, "stdin");
        let has = |k: &str| f.attrs.iter().any(|(n, _)| n == k);
        let kind = match f.id.unwrap() % 10 {
            1 => "node",
            2 => "way",
            3 => "relation",
            k => panic!("id kind {k}"),
        };
        let geom = match &f.geometry {
            TileGeometry::Point(_) => "point",
            TileGeometry::Line(_) => "line",
            TileGeometry::Polygon(_) => "polygon",
        };
        match geom {
            "point" => assert_eq!(kind, "node"),
            "line" => assert!(kind == "way" && !has("building"), "{f:?}"),
            _ => assert_ne!(kind, "node"),
        }
        let what = if has("building") {
            "building"
        } else if has("highway") {
            "highway"
        } else {
            kind
        };
        *counts.entry((what, geom)).or_default() += 1;
    }
    assert!(
        counts.get(&("building", "polygon")) > Some(&100),
        "{counts:?}"
    );
    assert!(counts.get(&("highway", "line")) > Some(&100), "{counts:?}");
    assert!(counts.contains_key(&("relation", "polygon")), "{counts:?}");
    assert!(counts.get(&("node", "point")) > Some(&100), "{counts:?}");
}

/// A WASM plugin (tests/fixtures/wasm/roads.wasm, built from examples/wasm-plugin) emits the roads
/// layer.
#[test]
#[cfg(feature = "wasm")]
fn wasm_plugin_sapporo() {
    let dir = tempfile::tempdir().unwrap();
    let out = build_schema(
        &root().join("tests/fixtures/wasm/schema.yaml"),
        dir.path(),
        "w.pmtiles",
        &[],
    );
    let classes = |z: u8| -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for (t, layer, f) in all_features(&out) {
            assert_eq!(layer, "roads");
            if t.z == z {
                let class = f
                    .attrs
                    .iter()
                    .find(|(k, _)| k == "class")
                    .map(|(_, v)| v.to_string())
                    .unwrap();
                *m.entry(class).or_default() += 1;
            }
        }
        m
    };
    let z14 = classes(14);
    for c in [
        "\"trunk\"",
        "\"primary\"",
        "\"tertiary\"",
        "\"minor\"",
        "\"service\"",
    ] {
        assert!(z14.contains_key(c), "{c} at z14: {z14:?}");
    }
    // config minor_min_zoom: 13 (minor roads from z13, service from the next zoom)
    let z13 = classes(13);
    assert!(
        z13.contains_key("\"minor\"") && !z13.contains_key("\"service\""),
        "{z13:?}"
    );
    assert!(!classes(12).contains_key("\"minor\""));
    // Layer post-processing (planetore_postprocess): one line per name per tile
    let mut names: BTreeMap<(TileCoord, String), usize> = BTreeMap::new();
    for (t, _, f) in all_features(&out) {
        if let Some((_, v)) = f.attrs.iter().find(|(k, _)| k == "name") {
            *names.entry((t, v.to_string())).or_default() += 1;
        }
    }
    assert!(names.len() > 100, "{}", names.len());
    assert!(names.values().all(|n| *n == 1));
    // Attribute names and types go into metadata from the emitted features
    let meta = PmtilesReader::open(&out).unwrap().metadata().unwrap();
    let layer = &meta["vector_layers"][0];
    assert_eq!(layer["id"], "roads");
    assert_eq!(layer["description"], "Roads");
    assert_eq!(layer["fields"]["class"], "String");
    assert_eq!(layer["fields"]["layer"], "Number");
}

#[test]
fn join_puts_layers_side_by_side() {
    let dir = tempfile::tempdir().unwrap();
    let ext = root().join("tests/fixtures/external");
    let run = |args: &[&std::ffi::OsStr]| {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    let tile = |name: &str, layers: &[(&str, &str)]| {
        let out = dir.path().join(name);
        let mut args: Vec<std::ffi::OsString> = vec!["tile".into()];
        for (layer, file) in layers {
            args.push("-L".into());
            args.push(format!("{layer}:{}", ext.join(file).display()).into());
        }
        for a in ["--maxzoom", "10", "--tmp-dir"] {
            args.push(a.into());
        }
        args.push(dir.path().into());
        args.push("-o".into());
        args.push(out.clone().into());
        run(&args.iter().map(|a| a.as_os_str()).collect::<Vec<_>>());
        out
    };
    let a = tile(
        "a.pmtiles",
        &[("areas", "areas.geojson"), ("pts", "areas.fgb")],
    );
    let b = tile("b.pmtiles", &[("pts", "places.kml")]);
    let count = |p: &Path| {
        let mut n = BTreeMap::new();
        for (_, layer, _) in all_features(p) {
            *n.entry(layer).or_insert(0usize) += 1;
        }
        n
    };
    let (ca, cb) = (count(&a), count(&b));

    // For a layer with the same name (pts), only the later file's survives
    let joined = dir.path().join("joined.pmtiles");
    run(&[
        "join".as_ref(),
        a.as_os_str(),
        b.as_os_str(),
        "-o".as_ref(),
        joined.as_os_str(),
    ]);
    let cj = count(&joined);
    assert_eq!(cj["areas"], ca["areas"], "{cj:?}");
    assert_eq!(cj["pts"], cb["pts"], "{cj:?}");
    assert_eq!(cj.len(), 2, "{cj:?}");
    let meta = PmtilesReader::open(&joined).unwrap().metadata().unwrap();
    let mut ids: Vec<&str> = meta["vector_layers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, ["areas", "pts"]);

    // Layers removed with --exclude-layers are gone from tiles and metadata
    let only = dir.path().join("only.mbtiles");
    run(&[
        "join".as_ref(),
        a.as_os_str(),
        b.as_os_str(),
        "--exclude-layers".as_ref(),
        "areas".as_ref(),
        "-o".as_ref(),
        only.as_os_str(),
    ]);
    let back = dir.path().join("only.pmtiles");
    run(&["convert".as_ref(), only.as_os_str(), back.as_os_str()]);
    let co = count(&back);
    assert_eq!(co.keys().collect::<Vec<_>>(), ["pts"], "{co:?}");
    let meta = PmtilesReader::open(&back).unwrap().metadata().unwrap();
    assert_eq!(meta["vector_layers"].as_array().unwrap().len(), 1);
    // --merge-layers combines features of same-named layers
    let merged = dir.path().join("merged.pmtiles");
    run(&[
        "join".as_ref(),
        a.as_os_str(),
        b.as_os_str(),
        "--merge-layers".as_ref(),
        "-o".as_ref(),
        merged.as_os_str(),
    ]);
    let cm = count(&merged);
    assert_eq!(cm["pts"], ca["pts"] + cb["pts"], "{cm:?}");
    assert_eq!(cm["areas"], ca["areas"], "{cm:?}");

    // A single input can still be renamed and filtered by attribute and zoom
    let renamed = dir.path().join("renamed.pmtiles");
    run(&[
        "join".as_ref(),
        a.as_os_str(),
        "--rename".as_ref(),
        "areas:polygons".as_ref(),
        "--layers".as_ref(),
        "polygons".as_ref(),
        "--include-attrs".as_ref(),
        "name".as_ref(),
        "--min-zoom".as_ref(),
        "2".as_ref(),
        "--max-zoom".as_ref(),
        "5".as_ref(),
        "-o".as_ref(),
        renamed.as_os_str(),
    ]);
    let r = PmtilesReader::open(&renamed).unwrap();
    assert_eq!((r.header.min_zoom, r.header.max_zoom), (2, 5));
    let meta = r.metadata().unwrap();
    let layers = meta["vector_layers"].as_array().unwrap();
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0]["id"], "polygons");
    let fields: Vec<&String> = layers[0]["fields"].as_object().unwrap().keys().collect();
    assert_eq!(fields, ["name"]);
    let fs = all_features(&renamed);
    assert!(!fs.is_empty());
    for (c, layer, f) in &fs {
        assert!((2..=5).contains(&c.z), "{c}");
        assert_eq!(layer, "polygons");
        assert!(f.attrs.iter().all(|(k, _)| k == "name"), "{:?}", f.attrs);
    }
    assert!(fs.iter().any(|(_, _, f)| !f.attrs.is_empty()));
}

/// On SIGBUS (mmapped file cannot be written or read), the likely cause is printed before exiting
/// with the same signal.
#[cfg(unix)]
#[test]
fn a_bus_error_is_explained() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("serve")
        .arg(&out)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The handler is installed at startup, so it is in place once the URL is printed
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("http://"), "{line}");
    // SAFETY: only sends a signal to the child process
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGBUS);
    }
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.signal(), Some(libc::SIGBUS), "{:?}", o.status);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("bus error (SIGBUS)"), "{err}");
    assert!(err.contains("--tmp-dir"), "{err}");
}

/// Same short options as tippecanoe (-z / -Z / -l / -n / -A / -b).
#[test]
fn tile_takes_tippecanoe_short_flags() {
    let dir = tempfile::tempdir().unwrap();
    let ext = root().join("tests/fixtures/external");
    let run = |name: &str, extra: &[&str]| {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(ext.join("areas.geojson"))
            .args(extra)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    let out = run(
        "short.pmtiles",
        &[
            "-Z", "4", "-z12", "-l", "all", "-n", "nm", "-A", "cr", "-b", "0",
        ],
    );
    let r = PmtilesReader::open(&out).unwrap();
    assert_eq!((r.header.min_zoom, r.header.max_zoom), (4, 12));
    let meta = r.metadata().unwrap();
    assert_eq!(meta["name"], "nm");
    assert_eq!(meta["attribution"], "cr");
    assert_eq!(meta["vector_layers"][0]["id"], "all");
    // A wider buffer puts more features into neighboring tiles too
    let wide = run("wide.pmtiles", &["-Z", "4", "-z12", "-b", "128"]);
    let (narrow, wide) = (all_features(&out).len(), all_features(&wide).len());
    assert!(wide > narrow, "{wide} <= {narrow}");
    // Negative widths are rejected
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(ext.join("areas.geojson"))
        .args(["--buffer=-1", "-o"])
        .arg(dir.path().join("neg.pmtiles"))
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("must be 0 or more"));
}

/// Shell completion scripts include subcommands and options.
#[test]
fn shell_completions() {
    for shell in ["bash", "zsh", "fish", "elvish", "powershell"] {
        let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}");
        let text = String::from_utf8(out.stdout).unwrap();
        for word in ["build", "check-style", "tmp-dir"] {
            assert!(text.contains(word), "{shell}: {word}");
        }
    }
}

/// Bounds starting with west/south values (`-10,...`) are not mistaken for options; `--bbox` also
/// works.
#[test]
fn negative_bounds_are_values() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let run = |flag: &str, bounds: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("extract")
            .arg(&out)
            .arg("-o")
            .arg(dir.path().join("e.pmtiles"))
            .args([flag, bounds])
            .output()
            .expect("run planetore extract")
    };
    // The bounds miss Sapporo, so it stops saying so (not an argument parsing error)
    let o = run("--bounds", "-10,-5,10,5");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("does not overlap"), "{err}");
    let o = run("--bbox", "141.3,43.0,141.4,43.1");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// Styles can be given as URLs (here the style served by serve).
#[test]
fn a_style_can_be_a_url() {
    let dir = tempfile::tempdir().unwrap();
    let out = build(dir.path(), "out.pmtiles", &[]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("serve")
        .arg(&out)
        .args(["--port", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let _guard = Kill(child);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    let base = line
        .trim()
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches('/');
    let check = |style: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("check-style")
            .arg(style)
            .arg(&out)
            // Local server, so bypass the proxy
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .output()
            .expect("run planetore check-style")
    };
    let o = check(&format!("{base}/style.json"));
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = check(&format!("{base}/missing.json"));
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("HTTP 404"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Tiny HTTP server answering Range requests. With `ranges` false, ignores ranges and returns the
/// whole body.
fn range_server(data: Vec<u8>, ranges: bool) -> String {
    use std::io::{BufRead, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut range = None;
            let mut first = true;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if first {
                    first = false;
                    continue;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("range")
                    && let Some((a, b)) = v.trim().trim_start_matches("bytes=").split_once('-')
                {
                    range = Some((a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
                }
            }
            let (status, body, extra) = match range.filter(|_| ranges) {
                Some((a, b)) if a < data.len() => {
                    let b = b.min(data.len() - 1);
                    (
                        "206 Partial Content",
                        &data[a..=b],
                        format!("Content-Range: bytes {a}-{b}/{}\r\n", data.len()),
                    )
                }
                _ => ("200 OK", &data[..], String::new()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
        }
    });
    format!("http://127.0.0.1:{port}/tiles.pmtiles")
}

/// Reading PMTiles from a URL with range requests: inspect summary, --json, --tile and check-style
/// match reading the file directly.
#[test]
fn inspect_reads_a_url_with_range_requests() {
    use planetore_core::pmtiles::{TileCompression, Writer, WriterOptions};
    let dir = tempfile::tempdir().unwrap();
    let src = PmtilesReader::open(&build(dir.path(), "src.pmtiles", &[])).unwrap();
    // Pick scattered z8/z9 tiles so leaf directories are created, with small contents (reused by the
    // writer) placed out of order
    let mut contents: Vec<Vec<u8>> = Vec::new();
    for (_, d) in src.tiles().unwrap() {
        if d.len() <= 1024 && !contents.iter().any(|c| c == d) {
            contents.push(d.to_vec());
        }
    }
    assert!(contents.len() >= 2, "{}", contents.len());
    let path = dir.path().join("big.pmtiles");
    let mut w = Writer::create(&path).unwrap();
    let mix = |id: u64| id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
    let first = TileCoord::new(8, 0, 0).tile_id();
    let end = TileCoord::new(10, 0, 0).tile_id();
    let n = contents.len() as u64;
    let mut written = Vec::new();
    for id in (first..end).filter(|&id| mix(id) % 3 != 0) {
        let t = TileCoord::from_tile_id(id);
        w.add_tile(t, &contents[(mix(id) / 3 % n) as usize])
            .unwrap();
        written.push(t);
    }
    let h = w
        .finish(&WriterOptions {
            min_zoom: 8,
            max_zoom: 9,
            bounds: [-180.0, -85.0, 180.0, 85.0],
            center: (0.0, 0.0, 8),
            metadata: src.metadata().unwrap(),
            tile_compression: TileCompression::from_header(src.header.tile_compression).unwrap(),
            tile_type: Default::default(),
        })
        .unwrap();
    assert!(h.leaf_length > 0);
    let url = range_server(std::fs::read(&path).unwrap(), true);
    let run = |args: &[&str], file: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .arg(file)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env("no_proxy", "127.0.0.1,localhost")
            .output()
            .unwrap()
    };
    let local = path.to_str().unwrap();
    let [a, b, c] = [0, written.len() / 2, written.len() - 1].map(|i| written[i].to_string());
    for args in [
        &["inspect"][..],
        &["inspect", "--json"],
        &["inspect", "--tile", &a],
        &["inspect", "--tile", &b, "--geojson"],
        &["inspect", "--tile", &c],
    ] {
        let a = run(args, local);
        let b = run(args, &url);
        assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
        assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
        assert_eq!(
            String::from_utf8_lossy(&a.stdout),
            String::from_utf8_lossy(&b.stdout),
            "{args:?}"
        );
    }
    assert_eq!(h.addressed_tiles, written.len() as u64);
    // compare --tile also reads one tile from a URL (full comparison requires downloading first)
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["compare", local, &url, "--tile", &b])
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["compare", local, &url])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("download"));
    // A missing tile
    let missing = TileCoord::from_tile_id((first..end).find(|&id| mix(id) % 3 == 0).unwrap());
    let o = run(&["inspect", "--tile", &missing.to_string()], &url);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("is not in"));
    // Views reading every tile ask to download first
    let o = run(&["inspect", "--layers"], &url);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("download"));

    // check-style looks only at metadata
    let meta = src.metadata().unwrap();
    let layer = meta["vector_layers"][0]["id"].as_str().unwrap().to_string();
    let style = dir.path().join("style.json");
    std::fs::write(
        &style,
        serde_json::json!({
            "version": 8,
            "sources": {"s": {"type": "vector", "url": "pmtiles://x"}},
            "layers": [
                {"id": "a", "type": "line", "source": "s", "source-layer": layer},
                {"id": "b", "type": "line", "source": "s", "source-layer": "nothing"},
            ],
        })
        .to_string(),
    )
    .unwrap();
    let style = style.to_str().unwrap();
    let a = run(&["check-style", style], local);
    let b = run(&["check-style", style], &url);
    assert!(!a.status.success() && !b.status.success());
    assert_eq!(
        String::from_utf8_lossy(&a.stdout),
        String::from_utf8_lossy(&b.stdout)
    );
    assert!(String::from_utf8_lossy(&b.stdout).contains("nothing"));

    // serve --compare URL serves the same tiles as the local file
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["serve", local, "--compare", &url, "--port", "0"])
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("no_proxy", "127.0.0.1,localhost")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    struct Kill(std::process::Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let _guard = Kill(child);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    let base = line
        .trim()
        .rsplit(' ')
        .next()
        .unwrap()
        .trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let get = |p: &str| {
        let r = client.get(format!("{base}{p}")).send().unwrap();
        let code = r.status().as_u16().to_string();
        (code, r.bytes().unwrap().to_vec())
    };
    for t in [&written[0], &written[written.len() / 2], &missing] {
        let p = format!("/tiles/{}/{}/{}.pbf", t.z, t.x, t.y);
        let a = get(&p);
        let b = get(&format!("/b{p}"));
        assert_eq!(a, b, "{p}");
        assert_eq!(a.0, if *t == missing { "204" } else { "200" }, "{p}");
    }
    let (code, tj) = get("/b/tiles.json");
    assert_eq!(code, "200");
    let tj: serde_json::Value = serde_json::from_slice(&tj).unwrap();
    assert_eq!(tj["vector_layers"], meta["vector_layers"]);

    // A server that ignores ranges is an error rather than downloading everything
    let url = range_server(std::fs::read(&path).unwrap(), false);
    let o = run(&["inspect"], &url);
    assert!(!o.status.success());
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("range requests"), "{err}");
}

/// `build --wikidata` fills `name:xx` missing from tags using translations of the OSM `wikidata`
/// tag (tags win when present).
#[test]
fn wikidata_fills_names() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = root().join("tests/fixtures/sapporo.osm.pbf");
    let qids = planetore_sources::wikidata::qids(&pbf).unwrap();
    assert!(
        !qids.is_empty(),
        "the fixture has named features with wikidata"
    );
    let mut t = planetore_core::wikidata::Translations::default();
    for &q in &qids {
        t.insert(q, vec![("de".into(), format!("WD{q}"))], 0);
    }
    let file = dir.path().join("wikidata_names.json");
    t.write(std::fs::File::create(&file).unwrap()).unwrap();
    let schema = dir.path().join("schema.yaml");
    std::fs::write(
        &schema,
        format!(
            "name: wikidata test\nmaxzoom: 14\nsources:\n  osm: {{path: {}}}\nlayers:\n  - id: named\n    features:\n      - source: osm\n        geometry: point\n        include_when: \"${{has(name) and has(wikidata)}}\"\n        min_zoom: 14\n        names: {{languages: [de]}}\n        attributes:\n          wikidata: \"${{wikidata}}\"\n",
            pbf.display()
        ),
    )
    .unwrap();
    let count = |out: &Path| {
        let (mut from_wd, mut from_tag, mut total) = (0, 0, 0);
        for (_, _, f) in all_features(out) {
            let get = |k: &str| {
                f.attrs
                    .iter()
                    .find(|(a, _)| a == k)
                    .and_then(|(_, v)| v.as_str().map(str::to_string))
            };
            total += 1;
            let q = get("wikidata").unwrap();
            match get("name:de") {
                Some(de) if de == format!("WD{}", &q[1..]) => from_wd += 1,
                Some(_) => from_tag += 1,
                None => {}
            }
        }
        (from_wd, from_tag, total)
    };
    let plain = build_schema(&schema, dir.path(), "plain.pmtiles", &["--maxzoom", "14"]);
    let (wd0, tag0, total0) = count(&plain);
    assert_eq!(wd0, 0);
    assert!(total0 > 0);
    let out = build_schema(
        &schema,
        dir.path(),
        "wd.pmtiles",
        &["--maxzoom", "14", "--wikidata", file.to_str().unwrap()],
    );
    let (wd, tag, total) = count(&out);
    assert_eq!(total, total0);
    // The name:de tag is kept; all others are filled from translations
    assert_eq!(tag, tag0);
    assert_eq!(wd + tag, total, "every feature has name:de");
    assert!(wd > 0);
}

/// `--tilestats` adds Mapbox tilestats-style stats to the metadata (absent by default). `join`
/// sums the counts and unions the values.
#[test]
fn tilestats_in_metadata_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = String::new();
    for i in 0..300 {
        let (lon, lat) = (
            141.2 + (i % 20) as f64 * 0.01,
            43.0 + (i / 20) as f64 * 0.01,
        );
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"kind\":{},\"name\":\"p{i}\",\"big\":{}}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n",
            i % 3,
            i % 2 == 0
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let run = |args: &[&std::ffi::OsStr]| {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    let tile = |name: &str, extra: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let mut a: Vec<&std::ffi::OsStr> = vec![
            "tile".as_ref(),
            pts.as_os_str(),
            "-o".as_ref(),
            out.as_os_str(),
            "--tmp-dir".as_ref(),
            dir.path().as_os_str(),
            "-z".as_ref(),
            "10".as_ref(),
        ];
        a.extend(extra.iter().map(|s| s.as_ref() as &std::ffi::OsStr));
        run(&a);
        out
    };
    let meta = |p: &Path| PmtilesReader::open(p).unwrap().metadata().unwrap();

    let plain = tile("plain.pmtiles", &[]);
    assert!(meta(&plain).get("tilestats").is_none());

    let out = tile("stats.pmtiles", &["--tilestats"]);
    let m = meta(&out);
    let ts = &m["tilestats"];
    assert_eq!(ts["layerCount"], 1);
    let l = &ts["layers"][0];
    assert_eq!(l["layer"], "pts");
    assert_eq!(l["geometry"], "Point");
    // Counts are of features emitted to max-zoom tiles (including buffers)
    let z10: usize = all_features(&out)
        .iter()
        .filter(|(t, _, _)| t.z == 10)
        .count();
    assert!(z10 >= 300);
    assert_eq!(l["count"], z10 as u64);
    let attr = |name: &str| -> serde_json::Value {
        l["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["attribute"] == name)
            .unwrap_or_else(|| panic!("{name} in {l}"))
            .clone()
    };
    let kind = attr("kind");
    assert_eq!(kind["type"], "number");
    assert_eq!(kind["count"], 3);
    assert_eq!(kind["values"], serde_json::json!([0, 1, 2]));
    assert_eq!(
        (kind["min"].clone(), kind["max"].clone()),
        (0.into(), 2.into())
    );
    let name = attr("name");
    assert_eq!(name["type"], "string");
    assert_eq!(name["count"], 300);
    assert_eq!(
        name["values"].as_array().unwrap().len(),
        100,
        "values are capped at 100"
    );
    let big = attr("big");
    assert_eq!(big["type"], "boolean");
    assert_eq!(big["values"], serde_json::json!([false, true]));
    assert_eq!(l["attributeCount"], 3);

    // join: merging the same layer sums counts; filtering attributes removes them from tilestats too
    let joined = dir.path().join("joined.pmtiles");
    run(&[
        "join".as_ref(),
        out.as_os_str(),
        out.as_os_str(),
        "-o".as_ref(),
        joined.as_os_str(),
        "--merge-layers".as_ref(),
        "--exclude-attrs".as_ref(),
        "big".as_ref(),
    ]);
    let j = meta(&joined);
    let jl = &j["tilestats"]["layers"][0];
    assert_eq!(jl["count"], 2 * z10 as u64);
    assert_eq!(jl["attributeCount"], 2);
    assert!(
        jl["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["attribute"] != "big")
    );
    assert_eq!(
        jl["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["attribute"] == "kind")
            .unwrap()["values"],
        serde_json::json!([0, 1, 2])
    );
}

/// `--point-density` (layer `point_density: true`) stores the number of points within 16 px of each
/// point (absent by default).
#[test]
fn tile_point_density_when_asked() {
    use planetore_core::feature::Value;
    let dir = tempfile::tempdir().unwrap();
    let mut s = String::new();
    // 50 points within 100 m and 1 far away
    for i in 0..50 {
        let (lon, lat) = (
            141.35 + (i % 10) as f64 * 0.0001,
            43.06 + (i / 10) as f64 * 0.0001,
        );
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"n\":{i}}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    s.push_str(
        "{\"type\":\"Feature\",\"properties\":{\"n\":99},\"geometry\":{\"type\":\"Point\",\"coordinates\":[141.6,43.2]}}\n",
    );
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let tile = |name: &str, extra: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&pts)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(["-z", "10"])
            .args(extra)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    let density = |f: &planetore_core::mvt::DecodedFeature| {
        f.attrs
            .iter()
            .find(|(k, _)| k == "point_density")
            .map(|(_, v)| v.clone())
    };
    let plain = tile("plain.pmtiles", &[]);
    assert!(
        all_features(&plain)
            .iter()
            .all(|(_, _, f)| density(f).is_none())
    );

    let out = tile("density.pmtiles", &["--point-density"]);
    let all = all_features(&out);
    assert!(!all.is_empty());
    for (t, _, f) in &all {
        let n = match density(f) {
            Some(Value::Int(n)) => n,
            other => panic!("{t}: point_density {other:?}"),
        };
        let id = f
            .attrs
            .iter()
            .find(|(k, _)| k == "n")
            .map(|(_, v)| v.clone());
        if t.z <= 4 {
            // At low zooms all of them fall within 16 px
            assert_eq!(n, 51, "{t}");
        } else if t.z >= 8 && id == Some(Value::Int(99)) {
            assert_eq!(n, 1, "{t}: the lone point");
        } else if t.z >= 8 {
            assert_eq!(n, 50, "{t}: the crowded points");
        }
    }
}

/// `--drop-*-as-needed` and `--coalesce-*-as-needed` fit the feature limit, and coalescing loses
/// no points.
#[test]
fn tile_thinning_strategies() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = String::new();
    let mut seed = 7u64;
    let mut rnd = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for i in 0..2000 {
        let (lon, lat) = (141.2 + rnd() * 0.3, 43.0 + rnd() * 0.15);
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"n\":{i}}},\
             \"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    let run = |name: &str, extra: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&pts)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(["-z", "8", "--max-tile-features", "200"])
            .args(extra)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    // (feature count, points inside the tile) per tile
    let per_tile = |out: &Path| -> BTreeMap<TileCoord, (usize, usize)> {
        let mut n = BTreeMap::new();
        for (t, _, f) in all_features(out) {
            let e = n.entry(t).or_insert((0, 0));
            e.0 += 1;
            if let TileGeometry::Point(ps) = &f.geometry {
                e.1 += ps
                    .iter()
                    .filter(|p| (0..4096).contains(&p[0]) && (0..4096).contains(&p[1]))
                    .count();
            }
        }
        n
    };
    for flag in [
        "--drop-densest-as-needed",
        "--drop-fraction-as-needed",
        "--drop-smallest-as-needed",
    ] {
        let n = per_tile(&run("drop.pmtiles", &[flag]));
        for (t, (c, _)) in &n {
            if t.z < 8 {
                assert!(*c <= 200, "{flag} {t}: {c}");
            }
        }
        let z0 = n[&TileCoord { z: 0, x: 0, y: 0 }].1;
        assert!(z0 < 2000, "{flag}: dropped at z0 ({z0})");
    }
    // Coalescing: feature counts fit the limit and all points survive
    let n = per_tile(&run(
        "coalesce.pmtiles",
        &["--coalesce-densest-as-needed", "--keep-all"],
    ));
    for (t, (c, _)) in &n {
        if t.z < 8 {
            assert!(*c <= 200, "{t}: {c}");
        }
    }
    let by_zoom = |z: u8| -> usize { n.iter().filter(|(t, _)| t.z == z).map(|(_, v)| v.1).sum() };
    for z in 0..=8 {
        assert_eq!(by_zoom(z), 2000, "z{z}: every point is kept");
    }
    // The schema records the chosen strategy
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("tile")
        .arg(&pts)
        .args([
            "-o",
            "x.pmtiles",
            "--print-schema",
            "--drop-fraction-as-needed",
            "--coalesce-smallest-as-needed",
        ])
        .output()
        .unwrap();
    let yaml = String::from_utf8_lossy(&o.stdout);
    assert!(yaml.contains("drop_as_needed: fraction"), "{yaml}");
    assert!(yaml.contains("coalesce_as_needed: smallest"), "{yaml}");
}

/// `--order-by` / `--order-smallest-first` (layer `order_by`) order features within a tile.
#[test]
fn tile_orders_features_when_asked() {
    use planetore_core::feature::Value;
    let dir = tempfile::tempdir().unwrap();
    let mut s = String::new();
    for i in 0..200u64 {
        let rank = (i * 7919) % 101;
        let (lon, lat) = (
            141.3 + (i % 20) as f64 * 0.002,
            43.05 + (i / 20) as f64 * 0.002,
        );
        let d = 0.0002 * (1 + (i * 31) % 5) as f64;
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"rank\":{rank}}},\"geometry\":{{\"type\":\"Polygon\",\"coordinates\":\
             [[[{lon},{lat}],[{},{lat}],[{},{}],[{lon},{}],[{lon},{lat}]]]}}}}\n",
            lon + d,
            lon + d,
            lat + d,
            lat + d
        ));
    }
    let src = dir.path().join("sq.geojsonl");
    std::fs::write(&src, s).unwrap();
    let tile = |name: &str, extra: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(["-z", "12", "--keep-all"])
            .args(extra)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    // Feature order per tile
    let by_tile = |out: &Path| {
        let mut m: BTreeMap<TileCoord, Vec<planetore_core::mvt::DecodedFeature>> = BTreeMap::new();
        for (t, _, f) in all_features(out) {
            m.entry(t).or_default().push(f);
        }
        m
    };
    let rank =
        |f: &planetore_core::mvt::DecodedFeature| match f.attrs.iter().find(|(k, _)| k == "rank") {
            Some((_, Value::Int(r))) => *r,
            other => panic!("rank {other:?}"),
        };
    let out = tile("rank.pmtiles", &["--order-by", "rank:desc"]);
    let tiles = by_tile(&out);
    assert!(tiles.values().any(|fs| fs.len() > 10));
    for (t, fs) in &tiles {
        let r: Vec<i64> = fs.iter().map(rank).collect();
        assert!(r.windows(2).all(|w| w[0] >= w[1]), "{t}: {r:?}");
    }
    let area =
        |f: &planetore_core::mvt::DecodedFeature| planetore_core::order::feature_size(&f.geometry);
    let out = tile("small.pmtiles", &["--order-smallest-first"]);
    for (t, fs) in by_tile(&out) {
        let a: Vec<f64> = fs.iter().map(area).collect();
        assert!(a.windows(2).all(|w| w[0] <= w[1]), "{t}: {a:?}");
    }
    // No reordering by default
    let plain = by_tile(&tile("plain.pmtiles", &[]));
    assert!(plain.values().any(|fs| {
        let r: Vec<i64> = fs.iter().map(rank).collect();
        !r.windows(2).all(|w| w[0] >= w[1])
    }));
}

/// `--no-simplification-of-shared-nodes` / `--simplify-only-low-zooms` / `--visvalingam`
#[test]
fn tile_simplification_options() {
    let dir = tempfile::tempdir().unwrap();
    // Two crossing lines. The crossing (141.2, 43.0003) is a small bend either line's simplification
    // would remove
    let mut wiggle = String::new();
    for i in 0..=400 {
        let x = 141.0 + i as f64 * 0.001;
        let y = 43.1 + if i % 2 == 0 { 0.0 } else { 0.00001 };
        wiggle.push_str(&format!("[{x},{y}],"));
    }
    let wiggle = wiggle.trim_end_matches(',');
    let src = dir.path().join("lines.geojson");
    std::fs::write(
        &src,
        format!(
            r#"{{"type":"FeatureCollection","features":[
{{"type":"Feature","properties":{{"n":1}},"geometry":{{"type":"LineString","coordinates":[[141.0,43.0],[141.1,43.0001],[141.2,43.0003],[141.3,43.0001],[141.4,43.0]]}}}},
{{"type":"Feature","properties":{{"n":2}},"geometry":{{"type":"LineString","coordinates":[[141.2,42.8],[141.2001,42.9],[141.2,43.0003],[141.1999,43.1],[141.2,43.2]]}}}},
{{"type":"Feature","properties":{{"n":3}},"geometry":{{"type":"LineString","coordinates":[{wiggle}]}}}}
]}}"#
        ),
    )
    .unwrap();
    let tile = |name: &str, extra: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(&src)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(["-z", "12"])
            .args(if extra.contains(&"-S") {
                &[][..]
            } else {
                &["-S", "4"][..]
            })
            .args(extra)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    let n_of = |f: &planetore_core::mvt::DecodedFeature| {
        f.attrs
            .iter()
            .find(|(k, _)| k == "n")
            .map(|(_, v)| v.clone())
    };
    let verts = |g: &TileGeometry| -> Vec<[i32; 2]> {
        match g {
            TileGeometry::Line(ls) => ls.iter().flatten().copied().collect(),
            _ => Vec::new(),
        }
    };
    // Number of tiles where lines 1 and 2 share a point, and where both exist
    let shared = |out: &Path| -> (usize, usize) {
        let mut by_tile: BTreeMap<TileCoord, Vec<planetore_core::mvt::DecodedFeature>> =
            BTreeMap::new();
        for (t, _, f) in all_features(out) {
            by_tile.entry(t).or_default().push(f);
        }
        let (mut both, mut share) = (0, 0);
        for fs in by_tile.values() {
            let a = fs
                .iter()
                .find(|f| n_of(f) == Some(planetore_core::feature::Value::Int(1)));
            let b = fs
                .iter()
                .find(|f| n_of(f) == Some(planetore_core::feature::Value::Int(2)));
            if let (Some(a), Some(b)) = (a, b) {
                both += 1;
                let va = verts(&a.geometry);
                if verts(&b.geometry).iter().any(|p| va.contains(p)) {
                    share += 1;
                }
            }
        }
        (both, share)
    };
    let (both, share) = shared(&tile("plain.pmtiles", &[]));
    assert!(
        both > 5 && share < both,
        "without the option the crossing is lost somewhere ({share}/{both})"
    );
    let (both, share) = shared(&tile(
        "nodes.pmtiles",
        &["--no-simplification-of-shared-nodes"],
    ));
    assert_eq!(share, both, "the crossing stays in every tile");

    // Vertex count of the wavy line at a zoom
    let wiggle_points = |out: &Path, z: u8| -> usize {
        all_features(out)
            .iter()
            .filter(|(t, _, f)| t.z == z && n_of(f) == Some(planetore_core::feature::Value::Int(3)))
            .map(|(_, _, f)| verts(&f.geometry).len())
            .sum()
    };
    let plain = tile("plain.pmtiles", &[]);
    let low = tile("low.pmtiles", &["--simplify-only-low-zooms"]);
    assert!(wiggle_points(&low, 12) > wiggle_points(&plain, 12));
    assert_eq!(wiggle_points(&low, 11), wiggle_points(&plain, 11));
    // Visvalingam simplifies too, but keeps different points from Douglas-Peucker
    let vw = tile("vw.pmtiles", &["--visvalingam"]);
    let none = tile("none.pmtiles", &["-S", "0", "--simplify-only-low-zooms"]);
    assert!(wiggle_points(&vw, 10) < wiggle_points(&none, 10));
    let geoms = |out: &Path| -> Vec<Vec<[i32; 2]>> {
        all_features(out)
            .iter()
            .filter(|(t, _, _)| t.z == 10)
            .map(|(_, _, f)| verts(&f.geometry))
            .collect()
    };
    assert_ne!(geoms(&vw), geoms(&plain));
}

/// `--no-clipping` / `--no-duplication` / `-g` / `--retain-points-multiplier` / `--tilestats-values-limit`
#[test]
fn tile_clipping_gamma_and_retain_options() {
    use planetore_core::feature::Value;
    let dir = tempfile::tempdir().unwrap();
    let run = |src: &Path, name: &str, args: &[&str]| -> PathBuf {
        let out = dir.path().join(name);
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("tile")
            .arg(src)
            .arg("-o")
            .arg(&out)
            .arg("--tmp-dir")
            .arg(dir.path())
            .args(args)
            .output()
            .expect("run planetore");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        out
    };
    // No clipping: the long line keeps 5 points in every tile and extends beyond it
    let line = dir.path().join("line.geojson");
    std::fs::write(
        &line,
        r#"{"type":"Feature","properties":{},"geometry":{"type":"LineString","coordinates":[[141.0,43.0],[141.2,43.05],[141.4,43.0],[141.6,43.05],[141.8,43.0]]}}"#,
    )
    .unwrap();
    let count = |out: &Path| -> BTreeMap<u8, Vec<usize>> {
        let mut m: BTreeMap<u8, Vec<usize>> = BTreeMap::new();
        for (t, _, f) in all_features(out) {
            if let TileGeometry::Line(ls) = &f.geometry {
                m.entry(t.z)
                    .or_default()
                    .push(ls.iter().map(Vec::len).sum());
            }
        }
        m
    };
    let clipped = count(&run(&line, "clip.pmtiles", &["-z", "12", "-S", "0"]));
    assert!(clipped[&12].len() > 3 && clipped[&12].iter().any(|n| *n < 5));
    let whole = count(&run(
        &line,
        "noclip.pmtiles",
        &["-z", "12", "-S", "0", "--no-clipping"],
    ));
    assert_eq!(whole[&12].len(), clipped[&12].len(), "the same tiles");
    assert!(whole[&12].iter().all(|n| *n == 5), "{:?}", whole[&12]);
    let single = count(&run(
        &line,
        "single.pmtiles",
        &["-z", "12", "-S", "0", "--no-duplication"],
    ));
    for (z, ns) in &single {
        assert_eq!(ns, &vec![5], "z{z}: one tile with the whole line");
    }

    // gamma: 400 points closer than 1 px shrink to 20 below max zoom
    let mut s = String::new();
    for i in 0..400 {
        let (lon, lat) = (
            141.35 + (i % 20) as f64 * 0.000001,
            43.06 + (i / 20) as f64 * 0.000001,
        );
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"n\":{i}}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    let pts = dir.path().join("pts.geojsonl");
    std::fs::write(&pts, s).unwrap();
    // Points inside the tile (excluding buffer)
    let points = |out: &Path, z: u8| -> usize {
        all_features(out)
            .iter()
            .filter(|(t, _, f)| {
                t.z == z
                    && matches!(&f.geometry, TileGeometry::Point(p)
                        if (0..4096).contains(&p[0][0]) && (0..4096).contains(&p[0][1]))
            })
            .count()
    };
    let g = run(
        &pts,
        "gamma.pmtiles",
        &["-z", "12", "-g", "2", "--keep-all"],
    );
    assert_eq!(points(&g, 8), 20);
    assert_eq!(points(&g, 12), 400, "not at the max zoom");

    // retain-points-multiplier: marked points equal those kept without the multiplier
    let mut s = String::new();
    for i in 0..3000 {
        let (lon, lat) = (
            141.0 + (i % 60) as f64 * 0.01,
            43.0 + (i / 60) as f64 * 0.005,
        );
        s.push_str(&format!(
            "{{\"type\":\"Feature\",\"properties\":{{\"n\":{i}}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[{lon},{lat}]}}}}\n"
        ));
    }
    let many = dir.path().join("many.geojsonl");
    std::fs::write(&many, s).unwrap();
    let ns = |out: &Path, z: u8, first_only: bool| -> std::collections::BTreeSet<i64> {
        all_features(out)
            .iter()
            .filter(|(t, _, f)| {
                t.z == z
                    && (!first_only
                        || f.attrs.iter().any(|(k, v)| {
                            k == "retain_points_multiplier_first" && *v == Value::Bool(true)
                        }))
            })
            .filter_map(|(_, _, f)| match f.attrs.iter().find(|(k, _)| k == "n") {
                Some((_, Value::Int(n))) => Some(*n),
                _ => None,
            })
            .collect()
    };
    let base = run(
        &many,
        "rate.pmtiles",
        &["-z", "10", "-r", "2.5", "--keep-all"],
    );
    let more = run(
        &many,
        "retain.pmtiles",
        &[
            "-z",
            "10",
            "-r",
            "2.5",
            "--keep-all",
            "--retain-points-multiplier",
            "3",
        ],
    );
    for z in [6u8, 7, 8] {
        let (b, m, f) = (ns(&base, z, false), ns(&more, z, false), ns(&more, z, true));
        assert_eq!(
            f, b,
            "z{z}: the marked points are the ones kept without the multiplier"
        );
        assert!(m.len() > 2 * b.len(), "z{z}: {} vs {}", m.len(), b.len());
        assert!(b.is_subset(&m));
    }
    let meta = PmtilesReader::open(&more).unwrap().metadata().unwrap();
    assert!(
        meta["vector_layers"][0]["fields"]
            .get("retain_points_multiplier_first")
            .is_some()
    );

    // Number of sample values in tilestats
    let t = run(
        &many,
        "stats.pmtiles",
        &["-z", "8", "--tilestats-values-limit", "5"],
    );
    let meta = PmtilesReader::open(&t).unwrap().metadata().unwrap();
    let n = &meta["tilestats"]["layers"][0]["attributes"][0];
    assert_eq!(n["attribute"], "n");
    assert_eq!(n["values"].as_array().unwrap().len(), 5);
    assert_eq!(n["count"], 1000);
}

/// Tile-stage settings: merge aggregates, post-merge filter, tile-stage attributes and IDs,
/// emitted attributes, extent, limit, per-zoom arrays, removing tile-covering polygons, clipping
/// to rule bounds, omitting IDs.
#[test]
fn tile_stage_recipe_options() {
    use planetore_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let feat = |props: &str, geom: &str| {
        format!("{{\"type\":\"Feature\",\"properties\":{{{props}}},\"geometry\":{geom}}}\n")
    };
    let line = |a: [f64; 2], b: [f64; 2]| {
        format!(
            "{{\"type\":\"LineString\",\"coordinates\":[[{},{}],[{},{}]]}}",
            a[0], a[1], b[0], b[1]
        )
    };
    let mut roads = String::new();
    for i in 0..5 {
        let x = 141.30 + i as f64 * 0.01;
        roads.push_str(&feat(
            &format!(
                "\"name\":\"A\",\"len\":2,\"class\":\"c{}\",\"junk\":{i}",
                i % 2
            ),
            &line([x, 43.05], [x + 0.01, 43.05]),
        ));
    }
    for i in 0..2 {
        let x = 141.30 + i as f64 * 0.01;
        roads.push_str(&feat(
            "\"name\":\"B\",\"len\":1,\"class\":\"c9\"",
            &line([x, 43.02], [x + 0.01, 43.02]),
        ));
    }
    std::fs::write(d.join("roads.geojsonl"), roads).unwrap();
    let mut pts = String::new();
    for i in 0..6 {
        pts.push_str(&feat(
            &format!("\"rank\":{i},\"label\":[\"z0\",\"z1\",\"z2\",\"z3\"]"),
            &format!(
                "{{\"type\":\"Point\",\"coordinates\":[{},43.04]}}",
                141.30 + i as f64 * 0.001
            ),
        ));
    }
    std::fs::write(d.join("pts.geojsonl"), pts).unwrap();
    // A polygon covering the whole range
    let sq = feat(
        "\"kind\":\"sea\"",
        "{\"type\":\"Polygon\",\"coordinates\":[[[140,42],[143,42],[143,44],[140,44],[140,42]]]}",
    );
    std::fs::write(d.join("sea.geojsonl"), sq).unwrap();
    let mut parcels = String::new();
    for i in 0..3 {
        let x = 141.30 + i as f64 * 0.02;
        parcels.push_str(&feat(
            &format!("\"pop\":{},\"kind\":\"k{i}\"", 10 * (i + 1)),
            &format!(
                "{{\"type\":\"Polygon\",\"coordinates\":[[[{x},43.0],[{},43.0],[{},43.03],[{x},43.03],[{x},43.0]]]}}",
                x + 0.02,
                x + 0.02
            ),
        ));
    }
    std::fs::write(d.join("parcels.geojsonl"), parcels).unwrap();
    let schema = d.join("schema.yaml");
    std::fs::write(
        &schema,
        r#"name: t
minzoom: 0
maxzoom: 10
sources:
  roads: {path: roads.geojsonl}
  pts: {path: pts.geojsonl}
  sea: {path: sea.geojsonl}
  parcels: {path: parcels.geojsonl}
layers:
  - id: roads
    extent: 512
    merge_lines:
      min_zoom: 0
      group_by: [name]
      aggregate: {len: sum, class: comma}
    filter: {keep: "${len >= 5}", after_merge: true, max_zoom: 9}
    tile_attributes:
      $id: "${hash(name)}"
      half: "${len / 2}"
    output_attributes: [name, len, half, class]
    features:
      - {source: roads, geometry: line, min_pixel_size: 0, all_attributes: true}
  - id: pts
    zoom_element: [label]
    limit:
      - {count: 2, by: rank, order: highest}
    tile_attributes:
      - {set: {band: "${step($zoom, 'low', 5, 'mid', 8, 'high')}"}, before_merge: true}
    features:
      - {source: pts, geometry: point, all_attributes: true}
  - id: sea
    remove_filled: "${$zoom >= 9}"
    features:
      - {source: sea, geometry: polygon, attributes: {kind: {tag: kind}}}
  - id: parcels
    merge_polygons: {min_zoom: 0, group_by: [], aggregate: {pop: sum, kind: concat}, tolerance: 0.5}
    features:
      - {source: parcels, geometry: polygon, simplify_outward_only: true, all_attributes: true}
  - id: small
    max_size: 0.1
    features:
      - {source: roads, geometry: line, min_pixel_size: 0, all_attributes: true}
  - id: part
    tile_attributes: {$id: null}
    features:
      - {source: sea, geometry: polygon, bbox: [141.0, 43.0, 141.5, 43.5]}
"#,
    )
    .unwrap();
    let out = build_schema(&schema, d, "stage.pmtiles", &[]);
    let all = all_features(&out);
    let layer = |name: &str, z: u8| -> Vec<&planetore_core::mvt::DecodedFeature> {
        all.iter()
            .filter(|(t, l, _)| l == name && t.z == z)
            .map(|(_, _, f)| f)
            .collect()
    };
    let attr = |f: &planetore_core::mvt::DecodedFeature, k: &str| {
        f.attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone())
    };
    // z5: A is merged with len summed; B totals 2 and is dropped by the post-merge filter
    let r5 = layer("roads", 5);
    assert_eq!(r5.len(), 1, "{r5:?}");
    assert_eq!(attr(r5[0], "name"), Some(Value::from("A")));
    assert_eq!(attr(r5[0], "len"), Some(Value::Int(10)));
    assert_eq!(attr(r5[0], "half"), Some(Value::Int(5)));
    assert_eq!(attr(r5[0], "class"), Some(Value::from("c0,c1")));
    assert_eq!(attr(r5[0], "junk"), None);
    let id = r5[0].id.unwrap();
    assert!(id < 1 << 53);
    // No merging or filtering at max zoom
    let r10 = layer("roads", 10);
    assert!(
        r10.iter()
            .any(|f| attr(f, "name") == Some(Value::from("B")))
    );
    assert!(
        r10.iter()
            .filter(|f| attr(f, "name") == Some(Value::from("A")))
            .all(|f| f.id == Some(id))
    );
    let reader = PmtilesReader::open(&out).unwrap();
    let t = TileCoord { z: 5, x: 28, y: 11 };
    let tile = reader.tile(t).unwrap().expect("roads tile");
    let layers = decode_tile(&tile).unwrap();
    let roads = layers.iter().find(|l| l.name == "roads").unwrap();
    assert_eq!(roads.extent, 512);
    assert_eq!(
        layers.iter().find(|l| l.name == "pts").unwrap().extent,
        4096
    );
    // limit keeps the 2 highest ranks; zoom_element picks the zoom's element (zooms past the array
    // use the last)
    for (z, label, band) in [(1u8, "z1", "low"), (6, "z3", "mid"), (10, "z3", "high")] {
        let p = layer("pts", z);
        let mut ranks: Vec<_> = p.iter().map(|f| attr(f, "rank")).collect();
        ranks.sort_by_key(|v| format!("{v:?}"));
        assert_eq!(ranks, [Some(Value::Int(4)), Some(Value::Int(5))], "z{z}");
        assert!(
            p.iter()
                .all(|f| attr(f, "label") == Some(Value::from(label))),
            "z{z}"
        );
        assert!(
            p.iter().all(|f| attr(f, "band") == Some(Value::from(band))),
            "z{z}"
        );
    }
    // Polygon union and aggregates
    let p5 = layer("parcels", 8);
    assert_eq!(p5.len(), 1, "{p5:?}");
    assert_eq!(attr(p5[0], "pop"), Some(Value::Int(60)));
    assert_eq!(attr(p5[0], "kind"), Some(Value::from("k0k1k2")));
    let ids: BTreeSet<_> = layer("parcels", 10).iter().map(|f| f.id).collect();
    assert_eq!(ids.len(), 3);
    // Layer size limit
    let mut cut = 0;
    for (t, data) in PmtilesReader::open(&out).unwrap().tiles().unwrap() {
        let raw = gunzip(data).unwrap();
        for l in decode_tile(&raw).unwrap() {
            if l.name == "small" {
                let full = all
                    .iter()
                    .filter(|(u, n, _)| *u == t && n == "roads")
                    .count();
                let bytes = planetore_core::mvt::encode_layer(
                    "small",
                    &l.features
                        .iter()
                        .map(|f| planetore_core::TileFeature {
                            id: f.id.unwrap_or(0),
                            sort_key: 0,
                            attrs: f.attrs.clone(),
                            geometry: f.geometry.clone(),
                        })
                        .collect::<Vec<_>>(),
                )
                .len();
                assert!(bytes <= 103, "{t:?} {bytes}");
                if l.features.len() < full {
                    cut += 1;
                }
            }
        }
    }
    assert!(cut > 0);
    // Tile-covering polygons are removed from z9 (polygons in edge tiles remain)
    let filled = |z: u8| {
        layer("sea", z)
            .iter()
            .filter(|f| planetore_core::limit::is_filled(&f.geometry))
            .count()
    };
    assert!(filled(8) > 0);
    assert_eq!(filled(9), 0);
    assert!(!layer("sea", 9).is_empty());
    // Polygons clipped by bbox stay inside the range and have no ID
    for (t, l, f) in &all {
        if l != "part" {
            continue;
        }
        assert_eq!(f.id, None);
        let n = (1u64 << t.z) as f64;
        let a = planetore_core::geom::lonlat_to_world(141.0, 43.5);
        let b = planetore_core::geom::lonlat_to_world(141.5, 43.0);
        // The tile (with buffer) touches the range
        let pad = 0.1 / n;
        assert!(
            (t.x as f64 + 1.0) / n + pad > a[0]
                && (t.x as f64) / n - pad < b[0]
                && (t.y as f64 + 1.0) / n + pad > a[1]
                && (t.y as f64) / n - pad < b[1],
            "{t:?}"
        );
    }
}

fn patch_fixture(name: &str) -> PathBuf {
    root().join("tests/fixtures/patch").join(name)
}

/// Tiles of a PMTiles file (compressed bytes).
fn tile_map(path: &Path) -> BTreeMap<TileCoord, Vec<u8>> {
    let r = PmtilesReader::open(path).unwrap();
    r.tiles()
        .unwrap()
        .into_iter()
        .map(|(t, d)| (t, d.to_vec()))
        .collect()
}

fn decode(data: &[u8]) -> Vec<DecodedLayer> {
    decode_tile(&gunzip(data).unwrap()).unwrap()
}

fn is_inserted(f: &planetore_core::mvt::DecodedFeature) -> bool {
    f.attrs.iter().any(|(k, _)| k == "inserted")
}

fn is_landmark(f: &planetore_core::mvt::DecodedFeature) -> bool {
    f.attrs
        .iter()
        .any(|(k, v)| k == "name" && v.as_str().is_some_and(|s| s.starts_with("Landmark")))
}

/// Inside the mask and more than 2 units from its boundary (cut points are rounded to integers).
fn deep_inside(m: &planetore_patch::TileMask, p: [i32; 2]) -> bool {
    use planetore_patch::Location::Inside;
    (-2..=2).all(|dx| (-2..=2).all(|dy| m.locate([p[0] + dx, p[1] + dy]) == Inside))
}

/// Points of a geometry plus the midpoints of its segments.
fn probe_points(g: &TileGeometry) -> Vec<[i32; 2]> {
    let paths: Vec<&Vec<[i32; 2]>> = match g {
        TileGeometry::Point(ps) => return ps.clone(),
        TileGeometry::Line(ls) => ls.iter().collect(),
        TileGeometry::Polygon(ps) => ps.iter().flatten().collect(),
    };
    let mut out = Vec::new();
    for p in paths {
        out.extend(p.iter().copied());
        out.extend(
            p.windows(2)
                .map(|w| [(w[0][0] + w[1][0]) / 2, (w[0][1] + w[1][1]) / 2]),
        );
    }
    out
}

fn polygon_area(g: &TileGeometry) -> i128 {
    match g {
        TileGeometry::Polygon(ps) => {
            ps.iter()
                .flatten()
                .map(|r| planetore_core::geom::ring_area2(r))
                .sum::<i128>()
                .abs()
                / 2
        }
        _ => 0,
    }
}

/// Builds tests/fixtures/patch without and with the `clip` patch and checks tile by tile: tiles off
/// the mask's bbox are byte for byte the same (apart from inserted features reaching in through the
/// buffer); under the mask no part of a targeted feature is left; features not meeting the mask
/// and non-targeted features are unchanged; the inserted features are there.
#[test]
fn patch_clip() {
    let dir = tempfile::tempdir().unwrap();
    let base = tile_map(&build_schema(
        &patch_fixture("base.yaml"),
        dir.path(),
        "base.pmtiles",
        &[],
    ));
    let mask = planetore_patch::load_mask(&[patch_fixture("mask.geojson")], None).unwrap();
    let fill_tile = patch_fill_tile();
    let fill_base = decode(&base[&fill_tile]);
    assert_eq!(
        fill_base.len(),
        1,
        "{fill_tile} should hold only the region"
    );
    let full_area = polygon_area(&fill_base[0].features[0].geometry);
    {
        let mode = "clip";
        let arg = format!("mode={mode}");
        let patched = tile_map(&build_schema(
            &patch_fixture("patched.yaml"),
            dir.path(),
            &format!("{mode}.pmtiles"),
            &["--arg", &arg],
        ));
        let (mut untouched, mut changed, mut inserted) = (0, 0, 0);
        let tiles: BTreeSet<TileCoord> = base.keys().chain(patched.keys()).copied().collect();
        for tile in tiles {
            if !mask.touches(tile) {
                if base.get(&tile) != patched.get(&tile) {
                    // Inserted features are ordinary features and may reach in through the
                    // buffer; apart from them the tile is the same.
                    let without_inserted = |d: Option<&Vec<u8>>| -> Vec<(String, Vec<String>)> {
                        let layers = d.map(|d| decode(d)).unwrap_or_default();
                        layers
                            .into_iter()
                            .map(|l| {
                                let fs = l
                                    .features
                                    .iter()
                                    .filter(|f| !is_inserted(f))
                                    .map(|f| format!("{f:?}"))
                                    .collect();
                                (l.name, fs)
                            })
                            .filter(|(_, fs): &(String, Vec<String>)| !fs.is_empty())
                            .collect()
                    };
                    assert_eq!(
                        without_inserted(base.get(&tile)),
                        without_inserted(patched.get(&tile)),
                        "{mode}: {tile} changed"
                    );
                    continue;
                }
                untouched += 1;
                continue;
            }
            let tm = mask.in_tile(tile).expect("the mask reaches the tile");
            let before = base.get(&tile).map(|d| decode(d)).unwrap_or_default();
            let after = patched.get(&tile).map(|d| decode(d)).unwrap_or_default();
            let find =
                |layers: &[DecodedLayer], name: &str, f: &planetore_core::mvt::DecodedFeature| {
                    layers
                        .iter()
                        .filter(|l| l.name == name)
                        .flat_map(|l| &l.features)
                        .any(|g| g.id == f.id && g.attrs == f.attrs && g.geometry == f.geometry)
                };
            for l in &after {
                for f in &l.features {
                    if is_inserted(f) {
                        inserted += 1;
                        continue;
                    }
                    if is_landmark(f) {
                        continue;
                    }
                    for p in probe_points(&f.geometry) {
                        assert!(
                            !deep_inside(&tm, p),
                            "clip: {tile} {} id={:?} has {p:?} inside the mask",
                            l.name,
                            f.id
                        );
                    }
                }
            }
            for l in &before {
                for f in &l.features {
                    let meets = tm.intersects(&f.geometry);
                    if is_landmark(f) || !meets {
                        assert!(
                            find(&after, &l.name, f),
                            "{mode}: {tile} {} id={:?} should be unchanged",
                            l.name,
                            f.id
                        );
                    } else if !find(&after, &l.name, f) {
                        changed += 1;
                    }
                }
            }
        }
        assert!(
            untouched > 0 && changed > 0,
            "{mode}: {untouched} untouched, {changed} changed"
        );
        assert!(inserted >= 2, "{mode}: inserted features missing");
        assert_inserted(&patched);
        // The fill tile under the second mask polygon is patched too.
        let fill = patched
            .get(&fill_tile)
            .map(|d| decode(d))
            .unwrap_or_default();
        let area = polygon_area(&fill[0].features[0].geometry);
        assert!(
            area < full_area,
            "clip: no hole in the region at {fill_tile}"
        );
    }
}

/// The inserted features are in the layers their rules name, at the detail tile.
fn assert_inserted(patched: &BTreeMap<TileCoord, Vec<u8>>) {
    let detail = decode(&patched[&DETAIL]);
    let names = |layer: &str| -> Vec<String> {
        detail
            .iter()
            .filter(|l| l.name == layer)
            .flat_map(|l| &l.features)
            .filter(|f| is_inserted(f))
            .filter_map(|f| {
                f.attrs
                    .iter()
                    .find(|(k, _)| k == "name")
                    .and_then(|(_, v)| v.as_str().map(str::to_string))
            })
            .collect()
    };
    assert_eq!(names("boundary"), ["Border C"]);
    assert_eq!(names("pois"), ["Label D"]);
}

/// The second mask polygon lies over a z14 tile holding only the fictional region polygon (a fill
/// tile).
fn patch_fill_tile() -> TileCoord {
    let w = planetore_core::geom::lonlat_to_world(141.383, 43.0425);
    TileCoord::new(14, (w[0] * 16384.0) as u32, (w[1] * 16384.0) as u32)
}

/// Features of a tile by layer (debug strings, sorted), leaving out inserted features.
fn tile_features(d: Option<&Vec<u8>>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for l in d.map(|d| decode(d)).unwrap_or_default() {
        for f in l.features.iter().filter(|f| !is_inserted(f)) {
            out.entry(l.name.clone())
                .or_default()
                .push(format!("{f:?}"));
        }
    }
    for v in out.values_mut() {
        v.sort();
    }
    out
}

/// `drop` removes every targeted feature meeting the mask as a whole: from every tile and zoom,
/// also where it runs far from the mask. Nothing else changes, and tiles without such features
/// stay byte for byte the same.
#[test]
fn patch_drop_removes_whole_features() {
    let dir = tempfile::tempdir().unwrap();
    let base = tile_map(&build_schema(
        &patch_fixture("base.yaml"),
        dir.path(),
        "base.pmtiles",
        &[],
    ));
    let patched = tile_map(&build_schema(
        &patch_fixture("patched.yaml"),
        dir.path(),
        "drop.pmtiles",
        &["--arg", "mode=drop"],
    ));
    let mask = planetore_patch::load_mask(&[patch_fixture("mask.geojson")], None).unwrap();
    // Targeted features meeting the mask, as (layer, id): found in the max-zoom tiles.
    let mut hit: BTreeSet<(String, Option<u64>)> = BTreeSet::new();
    for (tile, d) in base.iter().filter(|(t, _)| t.z == 14) {
        let Some(tm) = mask.in_tile(*tile) else {
            continue;
        };
        for l in decode(d) {
            for f in l.features.iter().filter(|f| !is_landmark(f)) {
                if tm.intersects(&f.geometry) {
                    hit.insert((l.name.clone(), f.id));
                }
            }
        }
    }
    assert!(hit.len() > 10, "too few features meet the mask: {hit:?}");
    let (mut same_bytes, mut far_removed) = (0, 0);
    let tiles: BTreeSet<TileCoord> = base.keys().chain(patched.keys()).copied().collect();
    for tile in tiles {
        let mut expected: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut removed = false;
        for l in base.get(&tile).map(|d| decode(d)).unwrap_or_default() {
            for f in &l.features {
                if hit.contains(&(l.name.clone(), f.id)) {
                    removed = true;
                    if !mask.touches(tile) {
                        far_removed += 1;
                    }
                } else {
                    expected
                        .entry(l.name.clone())
                        .or_default()
                        .push(format!("{f:?}"));
                }
            }
        }
        for v in expected.values_mut() {
            v.sort();
        }
        assert_eq!(tile_features(patched.get(&tile)), expected, "drop: {tile}");
        if !removed && !mask.touches(tile) {
            let after = tile_features(patched.get(&tile));
            if after == tile_features(base.get(&tile)) && base.get(&tile) == patched.get(&tile) {
                same_bytes += 1;
            } else {
                // Only inserted features reaching in through the buffer may differ.
                assert_eq!(after, tile_features(base.get(&tile)), "drop: {tile}");
            }
        }
    }
    assert!(same_bytes > 0, "no tile kept its bytes");
    // The long border line crosses the mask and runs several tiles away from it.
    assert!(far_removed > 0, "nothing was removed away from the mask");
    let border_far_away = base
        .iter()
        .filter(|(t, _)| t.z == 14 && !mask.touches(**t))
        .any(|(_, d)| {
            decode(d).iter().any(|l| {
                l.name == "boundary"
                    && l.features.iter().any(|f| {
                        f.attrs
                            .iter()
                            .any(|(k, v)| k == "name" && v.as_str() == Some("Border B"))
                    })
            })
        });
    assert!(
        border_far_away,
        "Border B should reach tiles away from the mask"
    );
    for d in patched.values() {
        for l in decode(d) {
            for f in &l.features {
                assert!(
                    !f.attrs
                        .iter()
                        .any(|(k, v)| k == "name" && v.as_str() == Some("Border B")),
                    "drop: Border B is left"
                );
            }
        }
    }
    // The region polygon meets the second mask polygon, so it is gone from its fill tile too.
    assert!(!patched.contains_key(&patch_fill_tile()));
    assert_inserted(&patched);
}

/// A patch whose `layers` limits the targets leaves other layers alone.
#[test]
fn patch_limited_to_layers() {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("layers.yaml");
    std::fs::write(
        &schema,
        format!(
            "extends: {}\npatches:\n  - name: roads-only\n    mask: {}\n    targets: [osm, ne]\n    mode: drop\n    layers: [roads]\n",
            patch_fixture("base.yaml").display(),
            patch_fixture("mask.geojson").display()
        ),
    )
    .unwrap();
    let base = tile_map(&build_schema(
        &patch_fixture("base.yaml"),
        dir.path(),
        "base.pmtiles",
        &[],
    ));
    let patched = tile_map(&build_schema(&schema, dir.path(), "layers.pmtiles", &[]));
    let mask = planetore_patch::load_mask(&[patch_fixture("mask.geojson")], None).unwrap();
    let tm = mask.in_tile(DETAIL).unwrap();
    let (before, after) = (decode(&base[&DETAIL]), decode(&patched[&DETAIL]));
    for l in &before {
        let kept = after
            .iter()
            .find(|a| a.name == l.name)
            .map_or(0, |a| a.features.len());
        if l.name == "roads" {
            let outside = l
                .features
                .iter()
                .filter(|f| !tm.intersects(&f.geometry))
                .count();
            assert!(outside < l.features.len());
            assert_eq!(kept, outside);
        } else {
            assert_eq!(kept, l.features.len(), "{} changed", l.name);
        }
    }
}

/// Bad patch definitions are reported.
#[test]
fn patch_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("targets: [nope]", "unknown target source 'nope'"),
        ("targets: [osm]\n    layers: [nope]", "unknown layer 'nope'"),
        ("targets: [osm]\n    mode: erase", "unknown variant `erase`"),
        (
            "targets: [osm, p]\n    insert: [x.geojson]",
            "cannot target its own inserted features",
        ),
    ];
    for (i, (body, expected)) in cases.iter().enumerate() {
        let schema = dir.path().join(format!("bad{i}.yaml"));
        std::fs::write(
            &schema,
            format!(
                "extends: {}\npatches:\n  - name: p\n    mask: {}\n    {body}\n",
                patch_fixture("base.yaml").display(),
                patch_fixture("mask.geojson").display()
            ),
        )
        .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .arg("build")
            .arg(&schema)
            .arg("-o")
            .arg(dir.path().join("bad.pmtiles"))
            .arg("--tmp-dir")
            .arg(dir.path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success() && err.contains(expected),
            "{body}: {err}"
        );
    }
}

/// `check` lists the patches and the source of the inserted files.
#[test]
fn patch_in_check() {
    let out = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .arg("check")
        .arg(patch_fixture("patched.yaml"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let p = &j["patches"][0];
    assert_eq!(p["name"], "alt-view");
    assert_eq!(p["mode"], "clip");
    assert_eq!(p["mask_polygons"], 2);
    assert_eq!(p["insert_source"], "alt-view");
    assert!(
        j["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "alt-view")
    );
}
