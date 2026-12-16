//! Temporary files and directories to remove when interrupted (Ctrl-C, SIGTERM), and other
//! cleanup such as aborting an unfinished upload.
//!
//! A signal skips `Drop`, so half-written outputs (tens of GB for planet) and unzipped directories
//! would be left behind. Register temporary paths with [`Registered`]; on a signal the CLI handler
//! calls [`remove_registered`] before exiting. Normal cleanup is still left to each owner's `Drop`
//! or rename.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

static PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

type Action = Box<dyn FnOnce() -> Option<String> + Send>;

static ACTIONS: Mutex<Vec<(u64, Action)>> = Mutex::new(Vec::new());
static NEXT_ACTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// An action run if the process is stopped by a signal while registered (it returns a message
/// to print, if any). Dropping it only unregisters.
pub struct RegisteredAction(u64);

impl RegisteredAction {
    pub fn new(f: impl FnOnce() -> Option<String> + Send + 'static) -> Self {
        let id = NEXT_ACTION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ACTIONS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((id, Box::new(f)));
        Self(id)
    }
}

impl Drop for RegisteredAction {
    fn drop(&mut self) {
        let mut actions = ACTIONS.lock().unwrap_or_else(|e| e.into_inner());
        actions.retain(|(id, _)| *id != self.0);
    }
}

/// A path removed if the process is stopped by a signal while registered. Dropping it only
/// unregisters (the path itself is kept).
#[derive(Debug)]
pub struct Registered(PathBuf);

impl Registered {
    pub fn new(path: &Path) -> Self {
        PATHS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        Self(path.to_path_buf())
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut paths = PATHS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = paths.iter().rposition(|p| *p == self.0) {
            paths.swap_remove(i);
        }
    }
}

/// Removes every registered path (file or directory) and runs the registered actions. Returns
/// what was done, one message per line to print.
pub fn remove_registered() -> Vec<String> {
    let mut done: Vec<String> = remove_where(|_| true)
        .into_iter()
        .map(|p| format!("removed {}", p.display()))
        .collect();
    let actions = std::mem::take(&mut *ACTIONS.lock().unwrap_or_else(|e| e.into_inner()));
    done.extend(actions.into_iter().filter_map(|(_, f)| f()));
    done
}

/// Removes registered paths matching `pred` and unregisters them.
fn remove_where(pred: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let taken: Vec<PathBuf> = {
        let mut paths = PATHS.lock().unwrap_or_else(|e| e.into_inner());
        let (taken, rest) = std::mem::take(&mut *paths)
            .into_iter()
            .partition(|p| pred(p));
        *paths = rest;
        taken
    };
    taken
        .into_iter()
        .filter(|p| {
            let removed = if p.is_dir() {
                std::fs::remove_dir_all(p)
            } else {
                std::fs::remove_file(p)
            };
            removed.is_ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_what_is_still_registered() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("out.pmtiles.tmp");
        let sub = dir.path().join("unpacked");
        let kept = dir.path().join("done.pmtiles");
        std::fs::write(&file, b"x").unwrap();
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("a.shp"), b"x").unwrap();
        std::fs::write(&kept, b"x").unwrap();
        let _file = Registered::new(&file);
        let _sub = Registered::new(&sub);
        drop(Registered::new(&kept));
        // Do not touch paths registered by other tests running in parallel.
        let removed = remove_where(|p| p.starts_with(dir.path()));
        assert!(
            removed.contains(&file) && removed.contains(&sub),
            "{removed:?}"
        );
        assert!(!file.exists() && !sub.exists());
        assert!(kept.exists());
    }
}
