//! Incremental builds: a manifest of the inputs, options and output of a build.
//!
//! `planetore build --incremental` reads the manifest written by the previous build and skips
//! building when the schema, every input file, and every option that affects the output are
//! unchanged. The manifest also lets callers see which inputs changed since the last build, and
//! carries the statistics of the last build so a skipped build can still report them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use sha2::{Digest, Sha256};

/// Version of the manifest layout.
pub const MANIFEST_VERSION: u32 = 1;

/// Fingerprint of one input file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputFingerprint {
    /// Absolute path (stable across working directories).
    pub path: String,
    /// Whether the file existed when the build read it (optional sources may be missing).
    pub exists: bool,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (0 if unknown).
    pub modified_ns: u64,
    /// SHA-256 of the contents, lowercase hex (empty if the file is missing).
    pub sha256: String,
}

impl InputFingerprint {
    /// Same path and same observed content identity.
    pub fn same_content(&self, other: &Self) -> bool {
        self.path == other.path
            && self.exists == other.exists
            && self.size == other.size
            && self.sha256 == other.sha256
    }
}

/// The output a manifest describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputFingerprint {
    pub path: String,
    pub size: u64,
    pub tiles: u64,
    pub tile_entries: u64,
    pub tile_contents: u64,
    pub output_bytes: u64,
}

/// Build manifest, stored as JSON next to the output (`<output>.manifest.json` by default).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildManifest {
    pub manifest_version: u32,
    pub planetore_version: String,
    /// Hash of the options and all input fingerprints.
    pub fingerprint: String,
    pub output: OutputFingerprint,
    pub inputs: Vec<InputFingerprint>,
    /// Options that affect the output (schema arguments, zooms, tile format, ...).
    pub options: J,
    pub created_at: String,
    pub created_at_unix: u64,
    pub duration_seconds: f64,
    /// Statistics of the build (the JSON written by `--stats-json`).
    pub stats: J,
}

impl BuildManifest {
    /// Reads a manifest; `Ok(None)` if the file is not there.
    pub fn load(path: &Path) -> Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let m: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse build manifest {}", path.display()))?;
                Ok(Some(m))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read build manifest {}", path.display())),
        }
    }

    /// Serializes the manifest as pretty JSON.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(self)?)
    }

    /// Whether this manifest describes an up-to-date build of `output_path` with `fingerprint`.
    pub fn is_up_to_date(&self, fingerprint: &str, output_path: &Path) -> bool {
        if self.manifest_version != MANIFEST_VERSION || self.fingerprint != fingerprint {
            return false;
        }
        let Ok(meta) = std::fs::metadata(output_path) else {
            return false;
        };
        meta.is_file() && meta.len() == self.output.size
    }
}

/// SHA-256 of a byte slice, lowercase hex.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex(&h.finalize())
}

fn hex(digest: &[u8]) -> String {
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// SHA-256 and size of a file, streamed in chunks.
pub fn sha256_file(path: &Path) -> Result<(u64, String)> {
    let mut f = std::fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f
            .read(&mut buf)
            .with_context(|| format!("read {}", path.display()))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        h.update(&buf[..n]);
    }
    Ok((size, hex(&h.finalize())))
}

/// Modification time in nanoseconds since the Unix epoch (0 if unknown).
fn modified_ns(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Fingerprints of the given input paths, sorted and deduplicated.
///
/// A file whose path, size and modification time match an entry of `previous` keeps the SHA-256
/// recorded there, so unchanged large inputs (such as a planet PBF) are not read again. Changed
/// files are hashed.
pub fn fingerprint_inputs(
    paths: &[PathBuf],
    previous: Option<&BuildManifest>,
    rehash: bool,
) -> Result<Vec<InputFingerprint>> {
    let prev: BTreeMap<&str, &InputFingerprint> = previous
        .map(|m| m.inputs.iter().map(|i| (i.path.as_str(), i)).collect())
        .unwrap_or_default();
    let mut abs: Vec<PathBuf> = paths
        .iter()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()))
        .collect();
    abs.sort();
    abs.dedup();
    let mut out = Vec::with_capacity(abs.len());
    for path in abs {
        let key = path.to_string_lossy();
        let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file());
        let fp = match meta {
            None => InputFingerprint {
                path: key.into_owned(),
                exists: false,
                size: 0,
                modified_ns: 0,
                sha256: String::new(),
            },
            Some(meta) => {
                let size = meta.len();
                let mtime = modified_ns(&meta);
                if !rehash
                    && let Some(old) = prev.get(key.as_ref())
                    && old.exists
                    && old.size == size
                    && old.modified_ns == mtime
                {
                    (*old).clone()
                } else {
                    let (size, sha256) = sha256_file(&path)?;
                    InputFingerprint {
                        path: key.into_owned(),
                        exists: true,
                        size,
                        modified_ns: mtime,
                        sha256,
                    }
                }
            }
        };
        out.push(fp);
    }
    Ok(out)
}

/// Fingerprint of the build: options plus every input.
pub fn fingerprint(options: &J, inputs: &[InputFingerprint]) -> String {
    let mut h = Sha256::new();
    h.update(options.to_string().as_bytes());
    h.update([0]);
    for i in inputs {
        h.update(i.path.as_bytes());
        h.update([0]);
        h.update([i.exists as u8]);
        h.update(i.size.to_le_bytes());
        h.update(i.modified_ns.to_le_bytes());
        h.update(i.sha256.as_bytes());
        h.update([0]);
    }
    hex(&h.finalize())
}

/// Input paths that were added, removed or changed between two manifests.
pub fn changed_inputs(previous: &BuildManifest, current: &[InputFingerprint]) -> Vec<String> {
    let old: BTreeMap<&str, &InputFingerprint> = previous
        .inputs
        .iter()
        .map(|i| (i.path.as_str(), i))
        .collect();
    let new: BTreeMap<&str, &InputFingerprint> =
        current.iter().map(|i| (i.path.as_str(), i)).collect();
    let mut changed = Vec::new();
    for (path, fp) in &new {
        match old.get(path) {
            Some(o) if o.same_content(fp) => {}
            Some(_) => changed.push((*path).to_string()),
            None => changed.push((*path).to_string()),
        }
    }
    for path in old.keys() {
        if !new.contains_key(path) {
            changed.push((*path).to_string());
        }
    }
    changed.sort();
    changed
}

/// Builds a manifest for a finished build.
pub fn manifest_for(
    planetore_version: &str,
    fingerprint: String,
    inputs: Vec<InputFingerprint>,
    options: J,
    duration_seconds: f64,
    stats: J,
    output: OutputFingerprint,
) -> BuildManifest {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    BuildManifest {
        manifest_version: MANIFEST_VERSION,
        planetore_version: planetore_version.to_string(),
        fingerprint,
        output,
        inputs,
        options,
        created_at: format_utc(now),
        created_at_unix: now,
        duration_seconds,
        stats,
    }
}

/// UTC timestamp as `YYYY-MM-DDTHH:MM:SSZ`.
fn format_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fingerprints_change_with_content_and_reuse_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "hello").unwrap();
        let first = fingerprint_inputs(&[a.clone(), b.clone()], None, false).unwrap();
        assert!(first[0].exists);
        assert_eq!(first[0].size, 5);
        assert_eq!(first[0].sha256, sha256_bytes(b"hello"));
        assert!(!first[1].exists);

        let opts = json!({"min_zoom": 0, "max_zoom": 14});
        let fp1 = fingerprint(&opts, &first);
        // A manifest with the same inputs and options is up to date.
        let manifest = manifest_for(
            "test",
            fp1.clone(),
            first.clone(),
            opts.clone(),
            0.0,
            json!({}),
            OutputFingerprint {
                path: a.to_string_lossy().into_owned(),
                size: 5,
                tiles: 0,
                tile_entries: 0,
                tile_contents: 0,
                output_bytes: 5,
            },
        );
        assert!(manifest.is_up_to_date(&fp1, &a));
        let again = fingerprint_inputs(&[a.clone(), b.clone()], Some(&manifest), false).unwrap();
        assert_eq!(again, first);
        assert!(changed_inputs(&manifest, &again).is_empty());

        // Changing the content changes the fingerprint and is reported as changed.
        std::fs::write(&b, "new").unwrap();
        let changed = fingerprint_inputs(&[a.clone(), b.clone()], Some(&manifest), false).unwrap();
        assert!(changed[1].exists);
        let fp2 = fingerprint(&opts, &changed);
        assert_ne!(fp1, fp2);
        assert!(!manifest.is_up_to_date(&fp2, &a));
        assert_eq!(
            changed_inputs(&manifest, &changed),
            vec![b.to_string_lossy().to_string()]
        );
        // Options also matter.
        assert_ne!(fp2, fingerprint(&json!({"min_zoom": 1}), &changed));
    }
}
