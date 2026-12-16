//! `planetore build --watch`: rebuilds when the schema or external data change.
//!
//! Polls modification time and size every 0.5 s instead of using inotify etc. Watches
//! schema-like files (by extension) under the schema's directory, e.g. `extends` bases or reading tables it
//! loads, plus source files. Other files such as logs are ignored, since writing a log
//! next to the schema would otherwise trigger a rebuild on every write.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// (modification time, size) per file.
pub type Snapshot = BTreeMap<PathBuf, Option<(SystemTime, u64)>>;

/// Depth and file-count limits for directory scans (for large directories next to the schema).
const MAX_DEPTH: usize = 4;
const MAX_FILES: usize = 20_000;

/// Extensions of files watched under directories.
const SCHEMA_EXTENSIONS: &[&str] = &["yaml", "yml", "json", "jsonc", "json5", "csv", "tsv"];

/// Collects the files to watch as absolute paths. Files under `dirs` are included too; anything
/// under `skip` (output, temp files) is not.
pub fn collect(files: &[PathBuf], dirs: &[PathBuf], skip: &[PathBuf]) -> Vec<PathBuf> {
    let skip: Vec<PathBuf> = skip.iter().map(|p| absolute(p)).collect();
    let skipped = |p: &Path| {
        let p = absolute(p);
        skip.iter().any(|s| p.starts_with(s))
    };
    let mut out: Vec<PathBuf> = files
        .iter()
        .filter(|p| !skipped(p))
        .map(|p| absolute(p))
        .collect();
    for d in dirs {
        walk(&absolute(d), 0, &skipped, &mut out);
    }
    out.sort();
    out.dedup();
    out
}

fn walk(dir: &Path, depth: usize, skipped: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES || skipped(dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = e.file_name();
        let name = name.to_string_lossy();
        // Skip hidden files, editor backups and build output.
        if name.starts_with('.') || name.ends_with('~') || name == "target" {
            continue;
        }
        let p = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            walk(&p, depth + 1, skipped, out);
        } else if is_schema_like(&p) && !skipped(&p) {
            out.push(p);
            if out.len() >= MAX_FILES {
                return;
            }
        }
    }
}

fn is_schema_like(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SCHEMA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn snapshot(files: &[PathBuf]) -> Snapshot {
    files
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            (p.clone(), m)
        })
        .collect()
}

/// Files that changed.
pub fn changed(before: &Snapshot, after: &Snapshot) -> Vec<PathBuf> {
    after
        .iter()
        .filter(|(p, m)| before.get(*p) != Some(m))
        .map(|(p, _)| p.clone())
        .collect()
}

/// Waits until something changes and has settled (unchanged for 0.3 s), then returns the changed
/// files.
pub fn wait_for_change(files: &[PathBuf], base: &Snapshot) -> Vec<PathBuf> {
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = snapshot(files);
        let ch = changed(base, &now);
        if ch.is_empty() {
            continue;
        }
        let mut last = now;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let again = snapshot(files);
            if again == last {
                return changed(base, &again);
            }
            last = again;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_files_and_changes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("schema.yaml"), "a").unwrap();
        std::fs::create_dir_all(d.join("lib/.git")).unwrap();
        std::fs::write(d.join("lib/layers.yaml"), "b").unwrap();
        std::fs::write(d.join("lib/.git/HEAD"), "x").unwrap();
        std::fs::write(d.join("schema.yaml~"), "x").unwrap();
        std::fs::write(d.join("build.log"), "x").unwrap();
        std::fs::create_dir_all(d.join("out")).unwrap();
        std::fs::write(d.join("out/stats.json"), "x").unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let data = elsewhere.path().join("data.geojson");
        std::fs::write(&data, "c").unwrap();

        let files = collect(
            std::slice::from_ref(&data),
            &[d.to_path_buf()],
            &[d.join("out")],
        );
        assert_eq!(files, {
            let mut v = vec![
                data.clone(),
                d.join("lib/layers.yaml"),
                d.join("schema.yaml"),
            ];
            v.sort();
            v
        });
        let before = snapshot(&files);
        assert!(changed(&before, &snapshot(&files)).is_empty());
        std::fs::write(d.join("lib/layers.yaml"), "bb").unwrap();
        std::fs::remove_file(&data).unwrap();
        let mut ch = changed(&before, &snapshot(&files));
        ch.sort();
        let mut want = vec![data, d.join("lib/layers.yaml")];
        want.sort();
        assert_eq!(ch, want);
    }
}
