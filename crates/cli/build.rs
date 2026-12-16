//! Embeds the built commit in `--version` and the output metadata (`planetore:githash`).
//! Takes `PLANETORE_GIT_HASH` if set (e.g. Docker builds without .git), otherwise asks git.
//! Left empty if unknown.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=PLANETORE_GIT_HASH");
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let hash = match std::env::var("PLANETORE_GIT_HASH") {
        Ok(h) => Some(h.trim().to_string()).filter(|h| !h.is_empty()),
        Err(_) => {
            // Rerun when HEAD or the branch it points to moves. Only existing files are watched:
            // a missing file would force a rerun on every build.
            let abs = |p: String| {
                let p = PathBuf::from(p);
                if p.is_absolute() { p } else { dir.join(p) }
            };
            if let (Some(git_dir), Some(common)) = (
                git(&dir, &["rev-parse", "--git-dir"]).map(abs),
                git(&dir, &["rev-parse", "--git-common-dir"]).map(abs),
            ) {
                let mut watch = vec![git_dir.join("HEAD"), common.join("packed-refs")];
                if let Some(r) = git(&dir, &["symbolic-ref", "-q", "HEAD"]) {
                    watch.push(common.join(r));
                }
                for p in watch.iter().filter(|p| p.exists()) {
                    println!("cargo:rerun-if-changed={}", p.display());
                }
            }
            git(&dir, &["rev-parse", "--short=12", "HEAD"])
        }
    };
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let (hash, version) = match hash {
        Some(h) => (h.clone(), format!("{version} ({h})")),
        None => (String::new(), version),
    };
    println!("cargo:rustc-env=PLANETORE_GIT_HASH={hash}");
    println!("cargo:rustc-env=PLANETORE_VERSION={version}");
}
