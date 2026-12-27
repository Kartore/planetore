//! Container / batch-tool tests: incremental builds, dry runs, offline mode and structured logs.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn planetore(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(args)
        .current_dir(dir)
        .env("RUST_LOG", "info")
        .env_remove("PLANETORE_LOG_FORMAT")
        .env_remove("PLANETORE_LOG_LEVEL")
        .env_remove("PLANETORE_DRY_RUN")
        .env_remove("PLANETORE_OFFLINE")
        .env_remove("PLANETORE_DOWNLOAD")
        .env_remove("PLANETORE_TMP_DIR")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .expect("run planetore")
}

fn run_ok(dir: &Path, args: &[&str]) -> Output {
    let o = planetore(dir, args);
    assert!(
        o.status.success(),
        "planetore {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o
}

/// A tiny schema + GeoJSON input and its built PMTiles.
fn build_fixture() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(
        d.join("places.geojson"),
        r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"name":"A"},"geometry":{"type":"Polygon","coordinates":[[[141.34,43.06],[141.36,43.06],[141.36,43.08],[141.34,43.08],[141.34,43.06]]]}}
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        d.join("schema.yaml"),
        "name: test\nmaxzoom: 3\nsources:\n  places: {path: places.geojson}\nlayers:\n  - id: places\n    features:\n      - {source: places, geometry: polygon}\n",
    )
    .unwrap();
    let out = d.join("out.pmtiles");
    run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--tmp-dir",
            ".",
        ],
    );
    (dir, out)
}

#[test]
fn incremental_build_skips_and_rebuilds_on_change() {
    let (dir, out) = build_fixture();
    let d = dir.path();
    let first = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
            "--stats-json",
            "stats.json",
        ],
    );
    let stderr = String::from_utf8_lossy(&first.stderr);
    assert!(!stderr.contains("skipping build"), "{stderr}");
    let manifest_path = d.join("out.pmtiles.manifest.json");
    assert!(manifest_path.is_file());
    let m1: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    assert_eq!(m1["manifest_version"], 1);
    assert_eq!(m1["inputs"].as_array().unwrap().len(), 2);
    assert!(m1["fingerprint"].as_str().is_some());
    assert_eq!(m1["output"]["size"], std::fs::metadata(&out).unwrap().len());
    let mtime = std::fs::metadata(&out).unwrap().modified().unwrap();

    // Nothing changed: the build is skipped and the stored stats are written.
    let second = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
            "--stats-json",
            "stats2.json",
        ],
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("skipping build"), "{stderr}");
    assert_eq!(
        std::fs::metadata(&out).unwrap().modified().unwrap(),
        mtime,
        "the output must not be rewritten"
    );
    let stats: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("stats2.json")).unwrap()).unwrap();
    assert!(stats["tiles"].as_u64().unwrap() > 0, "{stats}");

    // Changing an input triggers a rebuild and logs the changed file.
    std::fs::write(
        d.join("places.geojson"),
        r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"name":"B"},"geometry":{"type":"Polygon","coordinates":[[[141.35,43.06],[141.37,43.06],[141.37,43.08],[141.35,43.08],[141.35,43.06]]]}}
        ]}"#,
    )
    .unwrap();
    let third = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
        ],
    );
    let stderr = String::from_utf8_lossy(&third.stderr);
    assert!(stderr.contains("changed since the last build"), "{stderr}");
    assert!(stderr.contains("places.geojson"), "{stderr}");
    let m2: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    assert_ne!(m1["fingerprint"], m2["fingerprint"]);

    // Changing an option also rebuilds.
    let fourth = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
            "--maxzoom",
            "2",
        ],
    );
    let stderr = String::from_utf8_lossy(&fourth.stderr);
    assert!(stderr.contains("options changed"), "{stderr}");
}

#[test]
fn dry_run_reports_without_writing_or_downloading() {
    let (dir, _out) = build_fixture();
    let d = dir.path();
    let o = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "dry.pmtiles",
            "--dry-run",
            "--tmp-dir",
            ".",
            "--stats-json",
            "dry.json",
        ],
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("dry run: would build"), "{stdout}");
    assert!(stdout.contains("source places"), "{stdout}");
    assert!(stdout.contains("layers (1): places"), "{stdout}");
    assert!(!d.join("dry.pmtiles").exists(), "dry run wrote the output");
    assert!(
        !d.join("dry.pmtiles.manifest.json").exists(),
        "dry run wrote the manifest"
    );
    let stats: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("dry.json")).unwrap()).unwrap();
    assert_eq!(stats["dry_run"], true);
    assert_eq!(stats["layers"][0], "places");
    assert_eq!(stats["sources"][0]["name"], "places");

    // A missing source fails the dry run without creating the output.
    std::fs::write(
        d.join("missing.yaml"),
        "name: t\nmaxzoom: 3\nsources:\n  places: {path: nope.geojson}\nlayers:\n  - id: places\n    features:\n      - {source: places, geometry: polygon}\n",
    )
    .unwrap();
    let o = planetore(
        d,
        &[
            "build",
            "missing.yaml",
            "-o",
            "dry.pmtiles",
            "--dry-run",
            "--tmp-dir",
            ".",
        ],
    );
    assert!(!o.status.success());
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("missing input"), "{stderr}");
    assert!(!d.join("dry.pmtiles").exists());

    // With --download a missing source with a URL is reported as downloadable, and dry run does
    // not touch the network.
    std::fs::write(
        d.join("url.yaml"),
        "name: t\nmaxzoom: 3\nsources:\n  places:\n    path: remote.geojson\n    url: http://example.invalid/remote.geojson\nlayers:\n  - id: places\n    features:\n      - {source: places, geometry: polygon}\n",
    )
    .unwrap();
    let o = run_ok(
        d,
        &[
            "build",
            "url.yaml",
            "-o",
            "dry.pmtiles",
            "--download",
            "--dry-run",
            "--tmp-dir",
            ".",
        ],
    );
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("would download from"), "{stdout}");
    assert!(!d.join("remote.geojson").exists());
    assert!(!d.join("dry.pmtiles").exists());

    // The environment variable is equivalent to the flag.
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args([
            "build",
            "schema.yaml",
            "-o",
            "env.pmtiles",
            "--tmp-dir",
            ".",
        ])
        .current_dir(d)
        .env("PLANETORE_DRY_RUN", "true")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("dry run"));
    assert!(!d.join("env.pmtiles").exists());
}

#[test]
fn offline_mode_never_downloads() {
    let (dir, _out) = build_fixture();
    let d = dir.path();
    // An existing local input builds fine offline.
    run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "offline.pmtiles",
            "--offline",
            "--tmp-dir",
            ".",
        ],
    );
    assert!(d.join("offline.pmtiles").is_file());

    // A missing source fails before any network access.
    std::fs::write(
        d.join("url.yaml"),
        "name: t\nmaxzoom: 3\nsources:\n  places:\n    path: remote.geojson\n    url: http://example.invalid/remote.geojson\nlayers:\n  - id: places\n    features:\n      - {source: places, geometry: polygon}\n",
    )
    .unwrap();
    let o = planetore(
        d,
        &[
            "build",
            "url.yaml",
            "-o",
            "remote.pmtiles",
            "--offline",
            "--tmp-dir",
            ".",
        ],
    );
    assert!(!o.status.success());
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("offline"), "{stderr}");
    assert!(!d.join("remote.pmtiles").exists());

    // --offline and --download contradict each other.
    let o = planetore(
        d,
        &[
            "build",
            "url.yaml",
            "-o",
            "remote.pmtiles",
            "--offline",
            "--download",
        ],
    );
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("cannot be combined"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
}

#[test]
fn json_logs_are_one_object_per_line() {
    let (dir, _out) = build_fixture();
    let d = dir.path();
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args([
            "build",
            "schema.yaml",
            "-o",
            "json.pmtiles",
            "--tmp-dir",
            ".",
        ])
        .current_dir(d)
        .env("RUST_LOG", "info")
        .env("PLANETORE_LOG_FORMAT", "json")
        .env("PLANETORE_LOG_LEVEL", "info")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let stderr = String::from_utf8_lossy(&o.stderr);
    let mut lines = stderr.lines().filter(|l| !l.trim().is_empty());
    let mut saw_stats = false;
    for line in &mut lines {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("log line is not JSON ({e}): {line}"));
        assert!(v["time"].is_string(), "{v}");
        assert!(v["level"].is_string(), "{v}");
        assert!(v["message"].is_string(), "{v}");
        if v["message"].as_str().unwrap().contains("source features") {
            saw_stats = true;
        }
    }
    assert!(saw_stats, "stats summary was not logged as JSON:\n{stderr}");

    // Plain is still the default.
    let o = planetore(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "plain.pmtiles",
            "--tmp-dir",
            ".",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("source features"), "{stderr}");
}

#[test]
fn verify_inputs_rehashes_when_mtime_is_preserved() {
    let (dir, _out) = build_fixture();
    let d = dir.path();
    run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
        ],
    );
    let path = d.join("places.geojson");
    let old_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    // Same length, different content, same modification time.
    let changed = text.replace("\"A\"", "\"B\"");
    assert_eq!(changed.len(), text.len());
    std::fs::write(&path, &changed).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_mtime)
        .unwrap();

    // Without verification the size and mtime still match, so the build is skipped.
    let o = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--tmp-dir",
            ".",
        ],
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("skipping build"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    // With --verify-inputs the changed hash is noticed and the build runs.
    let o = run_ok(
        d,
        &[
            "build",
            "schema.yaml",
            "-o",
            "out.pmtiles",
            "--incremental",
            "--verify-inputs",
            "--tmp-dir",
            ".",
        ],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("changed since the last build"), "{stderr}");
    assert!(stderr.contains("places.geojson"), "{stderr}");
}

#[test]
fn download_only_fetches_and_exits_without_building() {
    let (dir, out) = build_fixture();
    let d = dir.path();
    let before = std::fs::metadata(&out).unwrap().modified().unwrap();
    let o = run_ok(
        d,
        &["build", "schema.yaml", "--download-only", "--tmp-dir", "."],
    );
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(stderr.contains("downloads complete"), "{stderr}");
    assert!(!d.join("download-only.pmtiles").exists());
    assert_eq!(std::fs::metadata(&out).unwrap().modified().unwrap(), before);

    // A required source that is missing and has no URL is an error.
    std::fs::write(
        d.join("missing.yaml"),
        "name: t\nmaxzoom: 3\nsources:\n  places: {path: nope.geojson}\nlayers:\n  - id: places\n    features:\n      - {source: places, geometry: polygon}\n",
    )
    .unwrap();
    let o = planetore(d, &["build", "missing.yaml", "--download-only"]);
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("still missing"),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let o = planetore(d, &["build", "schema.yaml", "--download-only", "--offline"]);
    assert!(!o.status.success());
}

#[test]
fn doctor_reports_the_environment() {
    let (dir, _out) = build_fixture();
    let d = dir.path();
    let o = run_ok(
        d,
        &["doctor", "--json", "--tmp-dir", ".", "--output-dir", "."],
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["version"].is_string(), "{v}");
    assert_eq!(v["tmp_dir"]["writable"], true, "{v}");
    assert_eq!(v["output_dir"]["writable"], true, "{v}");
    assert!(v["cpus"].as_u64().unwrap() >= 1, "{v}");
    assert!(v["total_memory_bytes"].as_u64().unwrap() > 0, "{v}");

    let o = run_ok(d, &["doctor", "--tmp-dir", "."]);
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(text.contains("planetore"), "{text}");
    assert!(text.contains("tmp-dir"), "{text}");

    // PLANETORE_TMP_DIR is used when --tmp-dir is not given.
    std::fs::create_dir(d.join("scratch")).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_planetore"))
        .args(["doctor", "--json"])
        .current_dir(d)
        .env("PLANETORE_TMP_DIR", "scratch")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["tmp_dir"]["path"], "scratch");
}
