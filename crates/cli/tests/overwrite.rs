//! Regression tests: no command replaces a file it must not (an input, a file of another kind, a
//! file reached through `..`, a link or another letter case), and temporary files never take an
//! existing name. Each case runs the real binary in a fresh directory of copies and checks that
//! every file there is unchanged afterwards.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn planetore(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(args)
        .current_dir(dir)
        .env("RUST_LOG", "warn")
        // Nothing here may reach the network
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .expect("run planetore")
}

fn run_ok(dir: &Path, args: &[&str]) {
    let o = planetore(dir, args);
    assert!(
        o.status.success(),
        "planetore {args:?} failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

/// Every file and directory under `dir` (relative path -> contents; links as their target)
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let rel = p.strip_prefix(dir).unwrap().to_path_buf();
            let t = e.file_type().unwrap();
            if t.is_symlink() {
                let target = std::fs::read_link(&p).unwrap();
                out.insert(rel, format!("-> {}", target.display()).into_bytes());
            } else if t.is_dir() {
                out.insert(rel, b"<dir>".to_vec());
                stack.push(p);
            } else {
                out.insert(rel, std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// A directory with copies of the fixtures: an OSM PBF, GeoJSON places (a second source), a
/// GeoPackage that is no input, a schema reading both, a small PMTiles and a style.
fn setup() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::copy(
        root().join("tests/fixtures/sapporo.osm.pbf"),
        d.join("sapporo.osm.pbf"),
    )
    .unwrap();
    let ext = root().join("tests/fixtures/external");
    std::fs::copy(ext.join("areas.gpkg"), d.join("areas.gpkg")).unwrap();
    std::fs::copy(ext.join("areas.geojson"), d.join("places.geojson")).unwrap();
    std::fs::write(
        d.join("schema.yaml"),
        "name: t
maxzoom: 10
sources:
  osm: {type: osm, path: sapporo.osm.pbf}
  places: {path: places.geojson}
layers:
  - id: roads
    features:
      - source: osm
        geometry: line
        include_when: {highway: [primary, secondary]}
  - id: places
    features:
      - {source: places, geometry: polygon}
",
    )
    .unwrap();
    std::fs::write(
        d.join("style.json"),
        r#"{"version":8,"sources":{"t":{"type":"vector","url":"pmtiles://x"}},
            "layers":[{"id":"r","type":"line","source":"t","source-layer":"places"}]}"#,
    )
    .unwrap();
    std::fs::write(d.join("notes.pmtiles"), "PMTiles notes: keep these\n").unwrap();
    run_ok(
        d,
        &[
            "tile",
            "places.geojson",
            "-o",
            "base.pmtiles",
            "--tmp-dir",
            ".",
        ],
    );
    dir
}

/// Commands that must be refused, leaving every file as it was (`{d}` is the directory)
/// (case, arguments, part of the expected error)
const REFUSED: &[(&str, &[&str], &str)] = &[
    // A GeoPackage reached through a directory that does not exist yet
    (
        "build to a GeoPackage via fresh/..",
        &["build", "schema.yaml", "-o", "fresh/../areas.gpkg"],
        "not MBTiles",
    ),
    (
        "tile to a GeoPackage via fresh/..",
        &["tile", "places.geojson", "-o", "fresh/../areas.gpkg"],
        "not MBTiles",
    ),
    (
        "convert to a GeoPackage via fresh/..",
        &["convert", "base.pmtiles", "fresh/../areas.gpkg"],
        "not MBTiles",
    ),
    (
        "join to a GeoPackage via fresh/..",
        &["join", "base.pmtiles", "-o", "fresh/../areas.gpkg"],
        "not MBTiles",
    ),
    (
        "merge to a GeoPackage via fresh/..",
        &["merge", "base.pmtiles", "-o", "fresh/../areas.gpkg"],
        "not MBTiles",
    ),
    (
        "extract to a GeoPackage via fresh/..",
        &[
            "extract",
            "base.pmtiles",
            "--zoom",
            "0..5",
            "-o",
            "fresh/../areas.gpkg",
        ],
        "not MBTiles",
    ),
    (
        "prune to a GeoPackage via fresh/..",
        &[
            "prune",
            "base.pmtiles",
            "--style",
            "style.json",
            "-o",
            "fresh/../areas.gpkg",
        ],
        "not MBTiles",
    ),
    // Inputs, also through `..` and links
    (
        "build over its PBF",
        &["build", "schema.yaml", "-o", "fresh/../sapporo.osm.pbf"],
        "also an input",
    ),
    (
        "build over another source",
        &["build", "schema.yaml", "-o", "places.geojson"],
        "also an input",
    ),
    (
        "build stats over the schema",
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--stats-json",
            "fresh/../schema.yaml",
        ],
        "also an input",
    ),
    (
        "convert over its input via a link",
        &["convert", "base.pmtiles", "fresh/../link.pmtiles"],
        "also an input",
    ),
    (
        "join over its input",
        &["join", "base.pmtiles", "-o", "sub/../base.pmtiles"],
        "also an input",
    ),
    (
        "merge over its input via a link",
        &["merge", "base.pmtiles", "-o", "link.pmtiles"],
        "also an input",
    ),
    (
        "extract over its input",
        &[
            "extract",
            "base.pmtiles",
            "--zoom",
            "0..5",
            "-o",
            "fresh/../base.pmtiles",
        ],
        "also an input",
    ),
    (
        "prune over its style",
        &[
            "prune",
            "base.pmtiles",
            "--style",
            "style.json",
            "-o",
            "fresh/../style.json",
        ],
        "also an input",
    ),
    (
        "tile over its input",
        &["tile", "places.geojson", "-o", "fresh/../places.geojson"],
        "also an input",
    ),
    (
        "tile saving the schema over its input",
        &[
            "tile",
            "places.geojson",
            "--save-schema",
            "fresh/../places.geojson",
        ],
        "also an input",
    ),
    (
        "readings over another source of the schema",
        &["readings", "schema.yaml", "-o", "places.geojson"],
        "also an input",
    ),
    (
        "readings over the schema's PBF",
        &["readings", "schema.yaml", "-o", "fresh/../sapporo.osm.pbf"],
        "also an input",
    ),
    (
        "wikidata over another source of the schema",
        &["wikidata", "schema.yaml", "-o", "places.geojson"],
        "also an input",
    ),
    // A file that only starts like PMTiles
    (
        "build over a text file named .pmtiles",
        &["build", "schema.yaml", "-o", "notes.pmtiles"],
        "not a complete PMTiles",
    ),
    (
        "convert over a text file named .pmtiles",
        &["convert", "base.pmtiles", "notes.pmtiles"],
        "not a complete PMTiles",
    ),
    // Two outputs that are one file
    (
        "stats over the output",
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--stats-json",
            "fresh/../out.pmtiles",
        ],
        "same file",
    ),
];

#[test]
fn refused_commands_change_nothing() {
    let mut failures = Vec::new();
    for (name, args, reason) in REFUSED {
        if cfg!(not(unix)) && args.iter().any(|a| a.contains("link.pmtiles")) {
            continue;
        }
        let dir = setup();
        let d = dir.path();
        #[cfg(unix)]
        std::os::unix::fs::symlink("base.pmtiles", d.join("link.pmtiles")).unwrap();
        let before = snapshot(d);
        let o = planetore(d, args);
        let stderr = String::from_utf8_lossy(&o.stderr);
        let after = snapshot(d);
        let mut problems = Vec::new();
        if o.status.success() {
            problems.push("succeeded".to_string());
        } else if !stderr.contains(reason) {
            problems.push(format!(
                "failed for another reason than '{reason}': {stderr}"
            ));
        }
        for p in before.keys().filter(|p| !after.contains_key(*p)) {
            problems.push(format!("removed {}", p.display()));
        }
        for p in after.keys().filter(|p| !before.contains_key(*p)) {
            problems.push(format!("added {}", p.display()));
        }
        for (p, data) in &before {
            if after.get(p).is_some_and(|a| a != data) {
                problems.push(format!("changed {}", p.display()));
            }
        }
        if !problems.is_empty() {
            failures.push(format!("{name} {args:?}: {}", problems.join("; ")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// On a case-insensitive file system (macOS, Windows), another letter case is the same file.
#[test]
fn letter_case_aliases_are_refused() {
    let dir = setup();
    let d = dir.path();
    if !d.join("BASE.PMTILES").exists() {
        eprintln!("case-sensitive file system: skipped");
        return;
    }
    let before = snapshot(d);
    for args in [
        &["convert", "base.pmtiles", "fresh/../BASE.pmtiles"][..],
        &["merge", "base.pmtiles", "-o", "Base.PMTiles"],
        &["build", "schema.yaml", "-o", "fresh/../Places.GeoJSON"],
        &[
            "build",
            "schema.yaml",
            "-o",
            "o.pmtiles",
            "--stats-json",
            "O.PMTILES",
        ],
    ] {
        let o = planetore(d, args);
        assert!(!o.status.success(), "{args:?} succeeded");
        assert_eq!(snapshot(d), before, "{args:?}");
    }
}

/// Successful runs replace their own outputs and leave no temporary file; files named like the
/// temporary files of earlier versions (`.NAME.PID.tmp`, `planetore-tile-PID.yaml`) are not
/// touched.
#[test]
fn outputs_are_replaced_and_temp_names_are_new() {
    let dir = setup();
    let d = dir.path();
    let decoys = [
        ".out.pmtiles.tmp",
        ".out.pmtiles.1.tmp",
        ".out.mbtiles.1.tmp",
        ".tiles.1.tmp",
        ".stats.json.1.tmp",
        "planetore-tile-1.yaml",
        "planetore-tile-1.json",
        ".places.geojson.part",
        "terms.tmp",
    ];
    for name in decoys {
        std::fs::write(d.join(name), format!("decoy {name}")).unwrap();
    }
    let before: Vec<PathBuf> = snapshot(d).into_keys().collect();
    for args in [
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--tmp-dir",
            ".",
        ][..],
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--tmp-dir",
            ".",
        ],
        &[
            "build",
            "schema.yaml",
            "-o",
            "fresh/../out.mbtiles",
            "--tmp-dir",
            ".",
            "--stats-json",
            "stats.json",
        ],
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.mbtiles",
            "--tmp-dir",
            ".",
        ],
        &["build", "schema.yaml", "-o", "tiles/", "--tmp-dir", "."],
        &["convert", "out.pmtiles", "out2.pmtiles"],
        &["convert", "out.pmtiles", "out2.pmtiles"],
        &[
            "tile",
            "places.geojson",
            "-o",
            "out.pmtiles",
            "--tmp-dir",
            ".",
        ],
    ] {
        run_ok(d, args);
    }
    for name in decoys {
        assert_eq!(
            std::fs::read_to_string(d.join(name)).unwrap(),
            format!("decoy {name}"),
            "{name}"
        );
    }
    let mut want = before;
    // `fresh/` is made for `fresh/../out.mbtiles`, as asked
    for p in [
        "out.pmtiles",
        "out.mbtiles",
        "stats.json",
        "out2.pmtiles",
        "tiles",
        "fresh",
    ] {
        want.push(PathBuf::from(p));
    }
    want.sort();
    let got: Vec<PathBuf> = snapshot(d)
        .into_keys()
        .filter(|p| p.components().count() == 1)
        .collect();
    assert_eq!(got, want, "only the outputs were added");
}

/// How the test server answers one path
#[derive(Clone, Default)]
struct Reply {
    body: Vec<u8>,
    /// Extra header lines (`Name: value\r\n`); none means ETag and Last-Modified
    headers: Option<String>,
    /// Content-Length to declare: the body's length if `None`, nothing if `Some(None)`
    length: Option<Option<usize>>,
    /// Content-Length to declare on HEAD (default: like GET)
    head_length: Option<usize>,
    /// Send this many bytes, wait, then send the rest
    pause_after: Option<(usize, std::time::Duration)>,
    /// Answer `Range: bytes=N-` with the rest of the body (206)
    ranges: bool,
    /// The answer to the first GET, if another
    first: Option<Box<Reply>>,
    /// Status line instead of `200 OK`
    status: Option<&'static str>,
}

impl Reply {
    fn file(body: Vec<u8>) -> Self {
        Reply {
            body,
            ..Default::default()
        }
    }
}

/// Serves `replies` (path -> reply) over HTTP on 127.0.0.1 (GET and HEAD; whole files only).
/// Returns the base URL.
fn serve_replies(replies: BTreeMap<&'static str, Reply>) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let replies = std::sync::Arc::new(replies);
    let answered = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let replies = replies.clone();
            let answered = answered.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                r.read_line(&mut first).unwrap_or(0);
                let (mut from, mut to) = (0, None);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                        && let Some((a, b)) = v.trim().trim_start_matches("bytes=").split_once('-')
                    {
                        from = a.parse().unwrap_or(0);
                        to = b.parse::<usize>().ok();
                    }
                }
                let mut parts = first.split_whitespace();
                let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let path = path.trim_start_matches('/').split('?').next().unwrap_or("");
                let Some(mut reply) = replies.get(path) else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return;
                };
                if method == "GET"
                    && let Some(f) = &reply.first
                    && answered.lock().unwrap().insert(path.to_string())
                {
                    reply = f;
                }
                let headers = reply.headers.clone().unwrap_or_else(|| {
                    format!(
                        "ETag: \"{}\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n",
                        reply.body.len()
                    )
                });
                let declared = match (method, reply.head_length) {
                    ("HEAD", Some(n)) => Some(n),
                    _ => reply.length.unwrap_or(Some(reply.body.len())),
                };
                let n = reply.body.len();
                let ranged = from > 0 || to.is_some_and(|t| t + 1 < n);
                let (status, body) = if reply.ranges && ranged && from < n {
                    let end = to.map_or(n - 1, |t| t.min(n - 1));
                    (
                        format!("206 Partial Content\r\nContent-Range: bytes {from}-{end}/{n}"),
                        &reply.body[from..=end],
                    )
                } else {
                    (
                        reply.status.unwrap_or("200 OK").to_string(),
                        &reply.body[..],
                    )
                };
                let declared = declared.map(|n| n - (reply.body.len() - body.len()));
                let length = declared.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{length}{headers}Connection: close\r\n\r\n"
                );
                if method != "GET" {
                    return;
                }
                match reply.pause_after {
                    Some((n, wait)) => {
                        let _ = stream.write_all(&body[..n]);
                        let _ = stream.flush();
                        std::thread::sleep(wait);
                        let _ = stream.write_all(&body[n..]);
                    }
                    None => {
                        let _ = stream.write_all(body);
                    }
                }
            });
        }
    });
    base
}

/// Serves the files of `files` (name -> bytes) with Content-Length, ETag and Last-Modified
fn serve(files: BTreeMap<&'static str, Vec<u8>>) -> String {
    serve_replies(
        files
            .into_iter()
            .map(|(k, v)| (k, Reply::file(v)))
            .collect(),
    )
}

fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        z.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}

/// `build --download`: files appear only when complete, a zip is never put next to the data, and
/// nothing is extracted over an existing file.
#[test]
fn downloads_replace_nothing() {
    let places = std::fs::read(root().join("tests/fixtures/external/areas.geojson")).unwrap();
    let zipped = zip_of(&[
        ("z/areas.geojson", places.as_slice()),
        ("README.txt", b"from the zip"),
    ]);
    let base = serve(BTreeMap::from([
        ("places.geojson", places.clone()),
        ("z.zip", zipped),
    ]));
    let schema = format!(
        "name: t
maxzoom: 8
sources:
  places: {{path: dl/places.geojson, url: \"{base}/places.geojson\"}}
  zipped: {{path: dl/z/areas.geojson, url: \"{base}/z.zip\"}}
layers:
  - id: a
    features:
      - {{source: places, geometry: polygon}}
      - {{source: zipped, geometry: polygon}}
"
    );
    let list = |d: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    };

    // Everything downloaded; a file named like the zip next to the data is left alone
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("dl.yaml"), &schema).unwrap();
    std::fs::create_dir(d.join("dl")).unwrap();
    std::fs::write(d.join("dl/z.zip"), "mine").unwrap();
    run_ok(
        d,
        &[
            "build",
            "dl.yaml",
            "-o",
            "out.pmtiles",
            "--download",
            "--tmp-dir",
            ".",
        ],
    );
    assert_eq!(
        list(&d.join("dl")),
        ["README.txt", "places.geojson", "z", "z.zip"]
    );
    assert_eq!(std::fs::read(d.join("dl/places.geojson")).unwrap(), places);
    assert_eq!(std::fs::read(d.join("dl/z/areas.geojson")).unwrap(), places);
    assert_eq!(std::fs::read(d.join("dl/z.zip")).unwrap(), b"mine");
    // No work directory is left
    assert_eq!(list(&d.join("dl/z")), ["areas.geojson"]);

    // A file the zip would replace: nothing is extracted, the file is kept
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("dl.yaml"), &schema).unwrap();
    std::fs::create_dir(d.join("dl")).unwrap();
    std::fs::write(d.join("dl/README.txt"), "mine").unwrap();
    let o = planetore(
        d,
        &[
            "build",
            "dl.yaml",
            "-o",
            "out.pmtiles",
            "--download",
            "--tmp-dir",
            ".",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && stderr.contains("already there"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(d.join("dl/README.txt")).unwrap(), b"mine");
    assert!(!d.join("dl/z/areas.geojson").exists() && !d.join("out.pmtiles").exists());
    // Once the file is moved away, the kept download is extracted
    std::fs::rename(d.join("dl/README.txt"), d.join("mine.txt")).unwrap();
    run_ok(
        d,
        &[
            "build",
            "dl.yaml",
            "-o",
            "out.pmtiles",
            "--download",
            "--tmp-dir",
            ".",
        ],
    );
    assert_eq!(list(&d.join("dl")), ["README.txt", "places.geojson", "z"]);
    assert_eq!(list(&d.join("dl/z")), ["areas.geojson"]);

    // An output that is a source to download is refused before downloading
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("dl.yaml"), &schema).unwrap();
    let o = planetore(
        d,
        &["build", "dl.yaml", "-o", "dl/places.geojson", "--download"],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && stderr.contains("also an input"),
        "{stderr}"
    );
    assert!(!d.join("dl").exists());
}

/// Three GeoJSON features, one per line (ids 1, 2, 3)
fn three_points() -> Vec<u8> {
    points(&[1, 2, 3])
}

/// GeoJSONL points of `ids` (one digit each: every list of the same length is of the same size)
fn points(ids: &[u8]) -> Vec<u8> {
    ids.iter()
        .map(|i| {
            format!(
                "{{\"type\":\"Feature\",\"id\":{i},\"properties\":{{}},\"geometry\":{{\"type\":\"Point\",\"coordinates\":[141.3{i},43.06]}}}}\n"
            )
        })
        .collect::<String>()
        .into_bytes()
}

fn points_schema(url: &str) -> String {
    format!(
        "name: t
maxzoom: 6
sources:
  pts: {{type: geojson, path: dl/points.geojsonl, url: \"{url}\"}}
layers:
  - id: p
    features:
      - {{source: pts, geometry: point}}
"
    )
}

/// Two builds downloading to one place at once: one downloads, the other waits and uses it.
#[test]
fn concurrent_downloads_do_not_mix() {
    let data = three_points();
    let base = serve_replies(BTreeMap::from([(
        "points.geojsonl",
        Reply {
            pause_after: Some((99, std::time::Duration::from_millis(1500))),
            ..Reply::file(data.clone())
        },
    )]));
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(
        d.join("s.yaml"),
        points_schema(&format!("{base}/points.geojsonl")),
    )
    .unwrap();
    let spawn = |out: &str| {
        Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args([
                "build",
                "s.yaml",
                "-o",
                out,
                "--download",
                "--bounds",
                "world",
            ])
            .current_dir(d)
            .env("RUST_LOG", "info")
            .env("NO_PROXY", "127.0.0.1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = spawn("a.pmtiles");
    std::thread::sleep(std::time::Duration::from_millis(500));
    let b = spawn("b.pmtiles");
    let (a, b) = (a.wait_with_output().unwrap(), b.wait_with_output().unwrap());
    let (ea, eb) = (
        String::from_utf8_lossy(&a.stderr),
        String::from_utf8_lossy(&b.stderr),
    );
    assert!(a.status.success(), "{ea}");
    assert!(b.status.success(), "{eb}");
    assert_eq!(std::fs::read(d.join("dl/points.geojsonl")).unwrap(), data);
    let names: Vec<_> = std::fs::read_dir(d.join("dl"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["points.geojsonl"], "{ea}\n{eb}");
}

/// Whole-file answers are checked against the size HEAD gave, with or without validators; a
/// weak ETag alone is no reason to refuse a whole file.
#[test]
fn whole_downloads_are_checked_against_head() {
    let data = three_points();
    let n = data.len();
    let short = data[..n * 2 / 3].to_vec();
    let no_validators = Some(String::new());
    let base = serve_replies(BTreeMap::from([
        (
            "declared-short",
            Reply {
                headers: no_validators.clone(),
                head_length: Some(n),
                ..Reply::file(short.clone())
            },
        ),
        (
            "undeclared-short",
            Reply {
                headers: no_validators.clone(),
                length: Some(None),
                head_length: Some(n),
                ..Reply::file(short.clone())
            },
        ),
        (
            "weak",
            Reply {
                headers: Some("ETag: W/\"w\"\r\n".into()),
                ..Reply::file(data.clone())
            },
        ),
    ]));
    for (path, ok) in [
        ("declared-short", false),
        ("undeclared-short", false),
        ("weak", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("s.yaml"), points_schema(&format!("{base}/{path}"))).unwrap();
        let o = planetore(
            d,
            &[
                "build",
                "s.yaml",
                "-o",
                "o.pmtiles",
                "--download",
                "--bounds",
                "world",
            ],
        );
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.success(), ok, "{path}: {stderr}");
        let got = std::fs::read(d.join("dl/points.geojsonl")).ok();
        if ok {
            assert_eq!(got.as_deref(), Some(data.as_slice()), "{path}");
        } else {
            assert_eq!(got, None, "{path}: a short file was put in place");
            assert!(!d.join("o.pmtiles").exists(), "{path}");
        }
    }
}

/// Files the download keeps in its work directory are known to be its own: an input there, or
/// data no planetore left, is not removed. The URL is not written down or shown with its query.
#[test]
fn download_work_files_are_only_its_own() {
    let data = three_points();
    let base = serve(BTreeMap::from([("points.geojsonl", data.clone())]));
    let url = format!("{base}/points.geojsonl?token=secret123");
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let work = d.join("dl/.points.geojsonl.download");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("data"),
        "{\"type\":\"FeatureCollection\",\"features\":[]}",
    )
    .unwrap();
    std::fs::write(work.join("state"), "mine").unwrap();
    // A schema reading the work directory's `data` as another source
    let schema = format!(
        "{}  other: {{type: geojson, path: dl/.points.geojsonl.download/data}}\n",
        points_schema(&url)
            .replace("layers:", "")
            .split("  - id")
            .next()
            .unwrap()
    ) + "layers:\n  - id: p\n    features:\n      - {source: pts, geometry: point}\n      - {source: other, geometry: point}\n";
    std::fs::write(d.join("s.yaml"), &schema).unwrap();
    let before = snapshot(d);
    let o = planetore(
        d,
        &[
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && stderr.contains("is an input"),
        "{stderr}"
    );
    let after = snapshot(d);
    let added: Vec<_> = after.keys().filter(|p| !before.contains_key(*p)).collect();
    // Not even a lock file is left behind
    assert!(added.is_empty(), "{added:?}");
    for (p, v) in &before {
        assert!(after.get(p) == Some(v), "{} changed", p.display());
    }

    // Data with an unknown state, not an input: kept, and the download stops
    std::fs::write(d.join("s.yaml"), points_schema(&url)).unwrap();
    let o = planetore(
        d,
        &[
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && stderr.contains("not written by planetore"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(work.join("state")).unwrap(), b"mine");

    // A fresh download: the state has a hash of the URL, and nothing shows the query
    std::fs::remove_dir_all(&work).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args([
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ])
        .current_dir(d)
        .env("RUST_LOG", "info")
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{stderr}");
    assert!(
        stderr.contains("points.geojsonl?…") && !stderr.contains("secret123"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(d.join("dl/points.geojsonl")).unwrap(), data);
    // A zip that cannot be extracted keeps its state: still no query in it
    let zipped = zip_of(&[("README.txt", b"r"), ("z/a.geojsonl", &data)]);
    let base = serve(BTreeMap::from([("z.zip", zipped)]));
    std::fs::write(d.join("dl/README.txt"), "mine").unwrap();
    std::fs::write(
        d.join("z.yaml"),
        points_schema(&format!("{base}/z.zip?sig=secret456"))
            .replace("dl/points.geojsonl", "dl/z/a.geojsonl"),
    )
    .unwrap();
    let o = planetore(
        d,
        &[
            "build",
            "z.yaml",
            "-o",
            "z.pmtiles",
            "--download",
            "--bounds",
            "world",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        !o.status.success() && !stderr.contains("secret456"),
        "{stderr}"
    );
    let state = std::fs::read_to_string(d.join("dl/z/.z.zip.download/state")).unwrap();
    assert!(
        !state.contains("secret456") && !state.contains("z.zip"),
        "{state}"
    );
}

/// What a command writes is never one of the files its schema reads in another role.
#[test]
fn every_role_of_an_input_is_kept() {
    let dir = setup();
    let d = dir.path();
    // A base schema that is also named as the readings table
    std::fs::write(d.join("base.yaml"), "name: base\nmaxzoom: 6\n").unwrap();
    std::fs::write(
        d.join("r.yaml"),
        "extends: base.yaml
sources:
  osm: {type: osm, path: sapporo.osm.pbf}
  places: {path: places.geojson}
segmenter: {dictionary: missing.dic, optional: true, readings: [base.yaml, places.geojson]}
layers:
  - id: roads
    features:
      - {source: osm, geometry: line, include_when: {highway: [primary]}}
",
    )
    .unwrap();
    // A source pattern whose file has `?` in its name
    std::fs::create_dir(d.join("literal")).unwrap();
    std::fs::copy(d.join("places.geojson"), d.join("literal/x?1.geojson")).unwrap();
    std::fs::write(
        d.join("g.yaml"),
        "name: g
maxzoom: 6
sources:
  lit: {type: geojson, path: literal/*.geojson}
layers:
  - id: l
    features:
      - {source: lit, geometry: polygon}
",
    )
    .unwrap();
    let before = snapshot(d);
    for (args, reason) in [
        (&["readings", "r.yaml"][..], "also an input"),
        (&["readings", "r.yaml", "-o", "base.yaml"], "also an input"),
        (
            &["readings", "r.yaml", "-o", "places.geojson"],
            "also an input",
        ),
        (
            &[
                "build",
                "g.yaml",
                "-o",
                "o.pmtiles",
                "--stats-json",
                "literal/x?1.geojson",
            ],
            "also an input",
        ),
    ] {
        let o = planetore(d, args);
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && stderr.contains(reason),
            "{args:?}: {stderr}"
        );
        assert_eq!(snapshot(d), before, "{args:?}");
    }
}

/// Outputs get the permissions of a new file (umask), or keep those of the file they replace.
#[cfg(unix)]
#[test]
fn outputs_keep_the_usual_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = setup();
    let d = dir.path();
    let mode = |p: &str| std::fs::metadata(d.join(p)).unwrap().permissions().mode() & 0o777;
    std::fs::write(d.join("plain"), "x").unwrap();
    for (args, outs) in [
        (
            &[
                "build",
                "schema.yaml",
                "-o",
                "o.pmtiles",
                "--stats-json",
                "s.json",
            ][..],
            &["o.pmtiles", "s.json"][..],
        ),
        (&["convert", "o.pmtiles", "o.mbtiles"], &["o.mbtiles"]),
        (
            &["tile", "places.geojson", "--save-schema", "t.yaml"],
            &["t.yaml"],
        ),
    ] {
        run_ok(d, args);
        for o in outs {
            assert_eq!(mode(o), mode("plain"), "{o}");
        }
        for o in outs {
            std::fs::set_permissions(d.join(o), std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        run_ok(d, args);
        for o in outs {
            assert_eq!(mode(o), 0o640, "{o} after replacing");
        }
    }
}

/// `build --watch`: the inputs checked are those of the schema at each rebuild, not of earlier
/// ones.
#[test]
fn watch_checks_the_inputs_of_each_rebuild() {
    use std::io::BufRead;
    let dir = setup();
    let d = dir.path();
    std::fs::copy(d.join("places.geojson"), d.join("metrics.json")).unwrap();
    let schema = |with_metrics: bool| {
        format!(
            "name: w
maxzoom: 6
sources:
  places: {{path: places.geojson}}
{}layers:
  - id: p
    features:
      - {{source: places, geometry: polygon}}
",
            if with_metrics {
                "  metrics: {type: geojson, path: metrics.json}\n"
            } else {
                ""
            }
        )
    };
    std::fs::write(d.join("w.yaml"), schema(true)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args([
            "build",
            "w.yaml",
            "-o",
            "o.pmtiles",
            "--watch",
            "--stats-json",
            "metrics.json",
            "--bounds",
            "world",
        ])
        .current_dir(d)
        .env("RUST_LOG", "info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            let _ = tx.send(line);
        }
    });
    let mut log = String::new();
    let mut wait_for = |what: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while let Ok(line) = rx.recv_timeout(deadline - std::time::Instant::now()) {
            log.push_str(&line);
            log.push('\n');
            if line.contains(what) {
                return true;
            }
        }
        false
    };
    let refused = wait_for("also an input");
    let metrics = std::fs::read(d.join("metrics.json")).unwrap();
    let places = std::fs::read(d.join("places.geojson")).unwrap();
    // The source is gone from the schema: metrics.json is an output now
    std::fs::write(d.join("w.yaml"), schema(false)).unwrap();
    let rebuilt = wait_for("built ");
    let _ = child.kill();
    let _ = child.wait();
    assert!(refused, "{log}");
    assert_eq!(metrics, places, "refused without writing");
    assert!(rebuilt, "{log}");
    let stats: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("metrics.json")).unwrap()).unwrap();
    assert!(stats.is_object());
}

/// The `state` planetore writes for a download of `url` that cannot be continued
fn state_of(url: &str) -> String {
    use sha2::Digest;
    let hash: String = sha2::Sha256::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("planetore download 3\nurl-sha256: {hash}\nresumable: no\n")
}

fn download_build(d: &Path) -> Output {
    planetore(
        d,
        &[
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ],
    )
}

/// The bytes kept of a download are of the version of the answer that sent them: a whole-file
/// answer of another version than HEAD gave, cut short or stopped, is never continued with the
/// bytes of another version.
#[test]
fn downloads_keep_to_one_version() {
    let (a, b) = (points(&[1, 2, 3]), points(&[9, 8, 7]));
    let n = a.len();
    let tag = |t: &str| Some(format!("ETag: \"{t}\"\r\n"));
    let current = |first: Reply| Reply {
        headers: tag("v1"),
        ranges: true,
        first: Some(Box::new(first)),
        ..Reply::file(a.clone())
    };
    let base = serve_replies(BTreeMap::from([
        // Cut short after a third, of another version than HEAD gives
        (
            "cut",
            current(Reply {
                headers: tag("v2"),
                length: Some(Some(n)),
                ..Reply::file(b[..n / 3].to_vec())
            }),
        ),
        // The same without a validator
        (
            "untagged",
            current(Reply {
                headers: Some(String::new()),
                length: Some(Some(n)),
                ..Reply::file(b[..n / 3].to_vec())
            }),
        ),
        // Stopped after a third, of another version than HEAD gives
        (
            "stopped",
            current(Reply {
                headers: tag("v2"),
                pause_after: Some((n / 3, std::time::Duration::from_secs(30))),
                ..Reply::file(b.clone())
            }),
        ),
    ]));
    for path in ["cut", "untagged"] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("s.yaml"), points_schema(&format!("{base}/{path}"))).unwrap();
        let o = download_build(d);
        assert!(
            o.status.success(),
            "{path}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(
            std::fs::read(d.join("dl/points.geojsonl")).unwrap(),
            a,
            "{path}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("s.yaml"), points_schema(&format!("{base}/stopped"))).unwrap();
    let mut first = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args([
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ])
        .current_dir(d)
        .env("NO_PROXY", "127.0.0.1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let part = d.join("dl/.points.geojsonl.download/data");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::fs::metadata(&part).map_or(true, |m| m.len() < (n / 3) as u64) {
        assert!(
            std::time::Instant::now() < until,
            "the download did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // Without a chance to clean up
    first.kill().unwrap();
    first.wait().unwrap();
    let o = download_build(d);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(std::fs::read(d.join("dl/points.geojsonl")).unwrap(), a);
}

/// Files named on the command line are inputs from the start: a download's work files that are
/// one of them are not removed.
#[test]
fn named_inputs_are_kept_from_downloads() {
    let base = serve(BTreeMap::from([("points.geojsonl", three_points())]));
    let url = format!("{base}/points.geojsonl");
    let wikidata = b"[\"1490\",{\"en\":\"Tokyo\"}]\n".to_vec();
    let poly = b"extent\n1\n 0 0\n 0 5\n 5 5\n 5 0\n 0 0\nEND\nEND\n".to_vec();
    for (flag, contents) in [("--wikidata", &wikidata), ("--polygon", &poly)] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("s.yaml"), points_schema(&url)).unwrap();
        let work = d.join("dl/.points.geojsonl.download");
        std::fs::create_dir_all(&work).unwrap();
        // As a download planetore left would be
        std::fs::write(work.join("state"), state_of(&url)).unwrap();
        std::fs::write(work.join("data"), contents).unwrap();
        let named = if flag == "--polygon" {
            #[cfg(unix)]
            std::os::unix::fs::symlink(work.join("data"), d.join("area.poly")).unwrap();
            #[cfg(not(unix))]
            std::fs::copy(work.join("data"), d.join("area.poly")).unwrap();
            "area.poly".to_string()
        } else {
            "dl/.points.geojsonl.download/data".to_string()
        };
        let before = snapshot(d);
        let o = planetore(
            d,
            &[
                "build",
                "s.yaml",
                "-o",
                "o.pmtiles",
                "--download",
                "--bounds",
                "world",
                flag,
                &named,
            ],
        );
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && stderr.contains("is an input"),
            "{flag}: {stderr}"
        );
        let after = snapshot(d);
        for (p, v) in &before {
            assert!(after.get(p) == Some(v), "{flag}: {} changed", p.display());
        }
    }
}

/// A URL's query (often a signature or a token) is never shown, whatever fails.
#[test]
fn urls_are_shown_without_their_query() {
    let tiles = setup();
    let base = serve_replies(BTreeMap::from([
        (
            "loop",
            Reply {
                status: Some("302 Found"),
                headers: Some("Location: /loop?sig=SECRET_QUERY\r\n".into()),
                ..Reply::file(Vec::new())
            },
        ),
        ("junk.pmtiles", Reply::file(vec![b'x'; 200])),
        ("style.json", Reply::file(b"{".to_vec())),
        ("text.json", Reply::file(b"\xff".to_vec())),
        ("map.geojson", Reply::file(three_points())),
        (
            "map.pmtiles",
            Reply {
                ranges: true,
                ..Reply::file(std::fs::read(tiles.path().join("base.pmtiles")).unwrap())
            },
        ),
    ]));
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::copy(tiles.path().join("base.pmtiles"), d.join("base.pmtiles")).unwrap();
    std::fs::write(
        d.join("wild.yaml"),
        points_schema(&format!("{base}/map.geojson?sig=SECRET_QUERY"))
            .replace("dl/points.geojsonl", "many/*.geojson"),
    )
    .unwrap();
    let url = |name: &str| format!("{base}/{name}?sig=SECRET_QUERY");
    let (map, style, text) = (url("map.pmtiles"), url("style.json"), url("text.json"));
    std::fs::write(
        d.join("s.yaml"),
        points_schema(&format!("{base}/loop?sig=SECRET_QUERY")),
    )
    .unwrap();
    let inspect = format!("{base}/junk.pmtiles?sig=SECRET_QUERY");
    for args in [
        // Without --download: where to get it
        &["build", "s.yaml", "-o", "o.pmtiles", "--bounds", "world"][..],
        // Redirected in circles
        &[
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--download",
            "--bounds",
            "world",
        ],
        // Not a PMTiles file
        &["inspect", &inspect],
        // Reading every tile of a URL
        &["inspect", &map, "--layers"],
        // A tile that is not there
        &["inspect", &map, "--tile", "14/0/0"],
        // A style that is not JSON, or not text
        &["check-style", &style, "base.pmtiles"],
        &["check-style", &text, "base.pmtiles"],
        &[
            "prune",
            "base.pmtiles",
            "--style",
            &style,
            "-o",
            "p.pmtiles",
        ],
        // A file URL for a wildcard path
        &["build", "wild.yaml", "-o", "w.pmtiles", "--download"],
    ] {
        let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
            .args(args)
            .current_dir(d)
            .env("RUST_LOG", "info")
            .env("NO_PROXY", "127.0.0.1")
            .output()
            .unwrap();
        let out = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!o.status.success(), "{args:?}: {out}");
        assert!(!out.contains("SECRET_QUERY"), "{args:?}: {out}");
        assert!(out.contains("?…"), "{args:?}: {out}");
    }
}

/// A proxy on 127.0.0.1 that refuses every request (nothing leaves the machine); its URL and the
/// number of requests it refused
fn refusing_proxy() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut r = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (url, hits)
}

/// `--area` downloads after the schema's inputs (also those `--source` gives) are known: a work
/// file of its download that is one of them is not removed, and nothing is fetched.
#[test]
fn area_downloads_keep_the_schemas_inputs() {
    let (proxy, hits) = refusing_proxy();
    let wikidata = b"[\"1490\",{\"en\":\"Tokyo\"}]\n".to_vec();
    let geojson = b"{\"type\":\"FeatureCollection\",\"features\":[]}\n".to_vec();
    let data = ".planet-latest.osm.pbf.download/data";
    for case in ["schema wikidata", "schema source", "--source"] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let work = d.join(".planet-latest.osm.pbf.download");
        std::fs::create_dir(&work).unwrap();
        // As a download planetore left would be
        std::fs::write(work.join("state"), state_of("http://127.0.0.1/old")).unwrap();
        let contents = if case == "schema wikidata" {
            &wikidata
        } else {
            &geojson
        };
        std::fs::write(work.join("data"), contents).unwrap();
        let other = match case {
            "schema source" => format!("  other: {{type: geojson, path: {data}}}\n"),
            "--source" => "  other: {type: geojson, path: other.geojson}\n".to_string(),
            _ => String::new(),
        };
        let wikidata_line = if case == "schema wikidata" {
            format!("wikidata: {{path: {data}}}\n")
        } else {
            String::new()
        };
        std::fs::write(
            d.join("s.yaml"),
            format!(
                "name: t\nmaxzoom: 1\n{wikidata_line}sources:\n  osm: {{type: osm, path: ordinary.osm.pbf}}\n{other}layers:\n  - id: p\n    features:\n      - {{source: osm, geometry: point}}\n"
            ),
        )
        .unwrap();
        let mut args = vec![
            "build",
            "s.yaml",
            "-o",
            "o.pmtiles",
            "--area",
            "planet",
            "--bounds",
            "world",
        ];
        let source = format!("other={data}");
        if case == "--source" {
            args.extend(["--source", &source]);
        }
        let before = snapshot(d);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_planetore"));
        cmd.args(&args).current_dir(d);
        for k in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            cmd.env(k, &proxy).env(k.to_lowercase(), &proxy);
        }
        let o = cmd
            .env("NO_PROXY", "")
            .env("no_proxy", "")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&o.stderr);
        assert!(
            !o.status.success() && stderr.contains("is an input"),
            "{case}: {stderr}"
        );
        assert_eq!(snapshot(d), before, "{case}");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
}
