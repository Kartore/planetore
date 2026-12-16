//! Path checks and temporary files shared by every writer.
//!
//! - [`resolve`], [`same_file`]: whether two paths name one file, also for files that do not
//!   exist yet (`fresh/../in.pbf`) and through symlinks
//! - [`protect`]: inputs of the running command; no output may replace them ([`check_not_protected`]
//!   runs again just before an output is renamed into place)
//! - [`Temp`]: temporary files and directories created under a new random name (never an existing
//!   path), removed on drop or on a signal unless persisted

use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};

/// Absolute path with symlinks resolved, also for a path that does not exist yet: the longest
/// existing ancestor is resolved, and the rest is applied as written (`.` dropped, `..` removing
/// the previous part, as for directories created on the way). `None` for object storage URLs.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    if crate::output::is_remote(path) {
        return None;
    }
    if let Ok(p) = path.canonicalize() {
        return Some(p);
    }
    let abs = std::path::absolute(path).ok()?;
    let parts: Vec<Component> = abs.components().collect();
    let (mut base, rest) = (1..parts.len()).rev().find_map(|i| {
        let prefix: PathBuf = parts[..i].iter().collect();
        prefix.canonicalize().ok().map(|c| (c, &parts[i..]))
    })?;
    for c in rest {
        match c {
            Component::Normal(n) => base.push(n),
            Component::ParentDir => {
                base.pop();
            }
            _ => {}
        }
    }
    Some(base)
}

/// The path to look at for `path`: [`resolve`]d if possible. A path through a directory that
/// does not exist yet (`fresh/../x`) then names the file it will be once the directory is made,
/// and the file system answers for letter case and links.
pub fn effective(path: &Path) -> PathBuf {
    resolve(path).unwrap_or_else(|| path.to_path_buf())
}

/// Whether two paths name the same file: the same inode if both exist (hard links too, and
/// letter-case aliases on case-insensitive file systems), else the same resolved path.
pub fn same_file(a: &Path, b: &Path) -> bool {
    let (Some(ra), Some(rb)) = (resolve(a), resolve(b)) else {
        return false;
    };
    #[cfg(unix)]
    if let (Ok(ma), Ok(mb)) = (std::fs::metadata(&ra), std::fs::metadata(&rb)) {
        use std::os::unix::fs::MetadataExt;
        return ma.dev() == mb.dev() && ma.ino() == mb.ino();
    }
    ra == rb
}

/// Like [`same_file`], but also when the resolved paths differ only in letter case: two new
/// outputs may be one file on a case-insensitive file system (macOS, Windows).
pub fn same_or_case_alias(a: &Path, b: &Path) -> bool {
    same_file(a, b)
        || match (resolve(a), resolve(b)) {
            (Some(a), Some(b)) => {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }
            _ => false,
        }
}

/// Whether `inner` is (or would be) under the directory `dir`
pub fn is_under(inner: &Path, dir: &Path) -> bool {
    match (resolve(inner), resolve(dir)) {
        (Some(i), Some(d)) => i != d && i.starts_with(&d),
        _ => false,
    }
}

/// Files that come with a Shapefile (attributes, index, projection, encoding, spatial indexes,
/// metadata)
const SHAPEFILE_COMPANIONS: &[&str] = &[
    "dbf", "shx", "prj", "cpg", "qix", "sbn", "sbx", "fbn", "fbx", "ain", "aih", "atx", "ixs",
    "mxs", "shp.xml",
];

/// The files read along with `path`: a Shapefile's `.dbf`, `.shx`, `.prj`, `.cpg`, ...
pub fn with_companions(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    let is_shp = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("shp"));
    let (true, Some(stem), Some(dir)) = (is_shp, path.file_stem(), path.parent()) else {
        return out;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let stem = stem.to_string_lossy().to_lowercase();
    // Listed whether or not they exist yet, in any letter case
    for ext in SHAPEFILE_COMPANIONS {
        out.push(dir.join(format!("{stem}.{ext}")));
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if SHAPEFILE_COMPANIONS
                .iter()
                .any(|ext| name == format!("{stem}.{ext}"))
            {
                out.push(e.path());
            }
        }
    }
    out
}

static PROTECTED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Registers inputs of the running command (with a Shapefile's companion files): no output may
/// replace them, nor an existing file inside an input directory.
pub fn protect<'a>(paths: impl IntoIterator<Item = &'a Path>) {
    let mut p = PROTECTED.lock().unwrap_or_else(|e| e.into_inner());
    for path in paths {
        if crate::output::is_remote(path) {
            continue;
        }
        for c in with_companions(path) {
            if !p.contains(&c) {
                p.push(c);
            }
        }
    }
}

/// Ends a run's protection when dropped: the inputs [`protect`]ed after [`protection_scope`]
/// are released (e.g. between the rebuilds of `build --watch`, whose inputs may change).
#[must_use]
pub struct ProtectionScope(usize);

/// Starts a scope of [`protect`]ed inputs (see [`ProtectionScope`]).
pub fn protection_scope() -> ProtectionScope {
    ProtectionScope(PROTECTED.lock().unwrap_or_else(|e| e.into_inner()).len())
}

impl Drop for ProtectionScope {
    fn drop(&mut self) {
        PROTECTED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .truncate(self.0);
    }
}

/// The registered input that writing `path` would replace, if any.
pub fn protected_input_at(path: &Path) -> Option<PathBuf> {
    let p = PROTECTED.lock().unwrap_or_else(|e| e.into_inner());
    p.iter()
        .find(|input| {
            same_file(path, input)
                || (input.is_dir() && effective(path).exists() && is_under(path, input))
        })
        .cloned()
}

/// Errors if writing `path` would replace a [`protect`]ed input.
pub fn check_not_protected(path: &Path) -> Result<()> {
    if let Some(input) = protected_input_at(path) {
        bail!(
            "{} is also an input ({}); writing it would replace the input (choose another path)",
            path.display(),
            input.display()
        );
    }
    Ok(())
}

/// A temporary file or directory this process created under a new name. Removed when dropped
/// (or on a signal) unless [`Temp::persist`]ed: it never names a file that existed before.
#[derive(Debug)]
pub struct Temp {
    path: PathBuf,
    dir: bool,
    done: bool,
    _cleanup: crate::cleanup::Registered,
}

/// A builder for temporary files and directories created with `mode` (on Unix, less the umask)
fn builder<'a>(prefix: &'a str, suffix: &'a str, mode: Option<u32>) -> tempfile::Builder<'a, 'a> {
    let mut b = tempfile::Builder::new();
    b.prefix(prefix).suffix(suffix);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        b.permissions(std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    b
}

/// The mode a temporary file (`dir` false) or directory that will replace `target` is created
/// with. As by `File::create` / `create_dir` (0666 / 0777, less the umask), not owner-only as
/// temporary files usually are, since it becomes the output; when it replaces an existing
/// `target`, never more open to others than `target` (it takes `target`'s permissions when
/// [`Temp::persist`]ed), so its contents are not exposed while it is written.
fn mode_for(target: Option<&Path>, dir: bool) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let usual = if dir { 0o777 } else { 0o666 };
        let owner = if dir { 0o700 } else { 0o600 };
        Some(match target.and_then(|t| std::fs::metadata(t).ok()) {
            Some(m) if m.is_dir() == dir => (m.permissions().mode() & usual) | owner,
            _ => usual,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (target, dir);
        None
    }
}

fn temp_name_parts(target: &Path) -> Result<(PathBuf, String)> {
    let name = target
        .file_name()
        .with_context(|| format!("{} is not a file path", target.display()))?;
    let dir = match target.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Ok((dir, format!(".{}.", name.to_string_lossy())))
}

impl Temp {
    /// A new empty file in `dir`, named `{prefix}XXXXXX{suffix}`.
    pub fn file_in(dir: &Path, prefix: &str, suffix: &str) -> Result<(File, Temp)> {
        Self::file_with(dir, prefix, suffix, mode_for(None, false))
    }

    fn file_with(
        dir: &Path,
        prefix: &str,
        suffix: &str,
        mode: Option<u32>,
    ) -> Result<(File, Temp)> {
        let (file, path) = builder(prefix, suffix, mode)
            .tempfile_in(dir)
            .with_context(|| format!("create a temporary file in {}", dir.display()))?
            .keep()
            .map_err(|e| e.error)
            .with_context(|| format!("create a temporary file in {}", dir.display()))?;
        Ok((file, Self::new(path, false)))
    }

    /// A new empty file next to `target` (`.NAME.XXXXXX.tmp`), to be renamed over it.
    pub fn file_beside(target: &Path) -> Result<(File, Temp)> {
        let (dir, prefix) = temp_name_parts(target)?;
        Self::file_with(&dir, &prefix, ".tmp", mode_for(Some(target), false))
    }

    /// A new empty directory in `dir`, named `{prefix}XXXXXX{suffix}`.
    pub fn dir_in(dir: &Path, prefix: &str, suffix: &str) -> Result<Temp> {
        Self::dir_with(dir, prefix, suffix, mode_for(None, true))
    }

    fn dir_with(dir: &Path, prefix: &str, suffix: &str, mode: Option<u32>) -> Result<Temp> {
        let path = builder(prefix, suffix, mode)
            .tempdir_in(dir)
            .with_context(|| format!("create a temporary directory in {}", dir.display()))?
            .keep();
        Ok(Self::new(path, true))
    }

    /// A new empty directory next to `target` (`.NAME.XXXXXX.tmp`), to be renamed to it.
    pub fn dir_beside(target: &Path) -> Result<Temp> {
        let (dir, prefix) = temp_name_parts(target)?;
        Self::dir_with(&dir, &prefix, ".tmp", mode_for(Some(target), true))
    }

    fn new(path: PathBuf, dir: bool) -> Self {
        Self {
            _cleanup: crate::cleanup::Registered::new(&path),
            path,
            dir,
            done: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Renames it to `to` (replacing a file there, whose permissions it takes). On error it is
    /// still removed on drop.
    pub fn persist(mut self, to: &Path) -> Result<()> {
        if let Ok(m) = std::fs::metadata(to)
            && m.is_dir() == self.dir
        {
            std::fs::set_permissions(&self.path, m.permissions())
                .with_context(|| format!("set the permissions of {}", self.path.display()))?;
        }
        std::fs::rename(&self.path, to)
            .with_context(|| format!("rename {} to {}", self.path.display(), to.display()))?;
        self.done = true;
        Ok(())
    }

    /// Keeps it where it is (no longer removed).
    pub fn keep(mut self) -> PathBuf {
        self.done = true;
        self.path.clone()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let _ = if self.dir {
            std::fs::remove_dir_all(&self.path)
        } else {
            std::fs::remove_file(&self.path)
        };
    }
}

/// Writes `data` to a new temporary file next to `path`, then renames it over `path` once the
/// final checks pass (`check`, then not a [`protect`]ed input): a failure leaves an existing file
/// as it was, and no other file is touched. Creates the parent directory.
pub fn write_replacing(
    path: &Path,
    data: &[u8],
    check: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    use std::io::Write;
    crate::output::create_parent_dir(path)?;
    let (mut file, tmp) = Temp::file_beside(path)?;
    file.write_all(data)
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write {}", tmp.path().display()))?;
    drop(file);
    check(path)?;
    check_not_protected(path)?;
    tmp.persist(path)
        .with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir(d.join("sub")).unwrap();
        std::fs::write(d.join("in.pbf"), "x").unwrap();
        assert!(same_file(&d.join("in.pbf"), &d.join("sub/../in.pbf")));
        assert!(!same_file(&d.join("in.pbf"), &d.join("out.pmtiles")));
        // New files: compared by resolved path
        assert!(same_file(&d.join("new.json"), &d.join("sub/../new.json")));
        assert!(same_file(&d.join("a/b.json"), &d.join("a/./b.json")));
        assert!(!same_file(&d.join("new.json"), &d.join("new2.json")));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("sub"), d.join("link")).unwrap();
            assert!(same_file(&d.join("link/new.json"), &d.join("sub/new.json")));
            std::fs::hard_link(d.join("in.pbf"), d.join("hard.pbf")).unwrap();
            assert!(same_file(&d.join("in.pbf"), &d.join("hard.pbf")));
            std::os::unix::fs::symlink(d.join("in.pbf"), d.join("alias.pbf")).unwrap();
            assert!(same_file(&d.join("fresh/../alias.pbf"), &d.join("in.pbf")));
        }
        assert!(!same_file(Path::new("s3://b/k"), Path::new("s3://b/k2")));
        // `..` after a directory that does not exist yet
        assert!(same_file(&d.join("fresh/../in.pbf"), &d.join("in.pbf")));
        assert!(same_file(
            &d.join("new/../four.pmtiles"),
            &d.join("four.pmtiles")
        ));
        assert!(same_file(&d.join("a/b/../../x"), &d.join("x")));
        assert!(!same_file(&d.join("a/b/../x"), &d.join("x")));
        assert_eq!(
            effective(&d.join("fresh/../in.pbf")),
            effective(&d.join("in.pbf"))
        );
        // Case: only between outputs
        assert!(same_or_case_alias(
            &d.join("case.pmtiles"),
            &d.join("CASE.pmtiles")
        ));
    }

    #[test]
    fn temp_files_never_reuse_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out.pmtiles");
        let (_, a) = Temp::file_beside(&target).unwrap();
        let (_, b) = Temp::file_beside(&target).unwrap();
        assert_ne!(a.path(), b.path());
        let name = a.path().file_name().unwrap().to_string_lossy().to_string();
        assert!(
            name.starts_with(".out.pmtiles.") && name.ends_with(".tmp"),
            "{name}"
        );
        let (pa, pb) = (a.path().to_path_buf(), b.path().to_path_buf());
        drop(a);
        assert!(!pa.exists() && pb.exists());
        b.persist(&target).unwrap();
        assert!(target.exists() && !pb.exists());
        let d = Temp::dir_beside(&dir.path().join("tiles")).unwrap();
        std::fs::write(d.path().join("x"), "x").unwrap();
        let dp = d.path().to_path_buf();
        drop(d);
        assert!(!dp.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn outputs_get_the_usual_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // Like a file the user makes (the umask of the test run decides the exact bits)
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "x").unwrap();
        let p = dir.path().join("a.json");
        write_replacing(&p, b"1", |_| Ok(())).unwrap();
        assert_eq!(mode(&p), mode(&plain));
        // Replacing keeps the permissions of the file replaced
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_replacing(&p, b"2", |_| Ok(())).unwrap();
        assert_eq!(mode(&p), 0o640);
        let d = Temp::dir_beside(&dir.path().join("tiles")).unwrap();
        let made = dir.path().join("made");
        std::fs::create_dir(&made).unwrap();
        assert_eq!(mode(d.path()), mode(&made));
        // While written, never more open to others than what it replaces
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        let (_, t) = Temp::file_beside(&p).unwrap();
        assert_eq!(mode(t.path()) & 0o077, 0);
        let tiles = dir.path().join("own");
        std::fs::create_dir(&tiles).unwrap();
        std::fs::set_permissions(&tiles, std::fs::Permissions::from_mode(0o700)).unwrap();
        let t = Temp::dir_beside(&tiles).unwrap();
        assert_eq!(mode(t.path()) & 0o077, 0);
        // Read-only for its owner: still writable while it is made
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
        let (_, t) = Temp::file_beside(&p).unwrap();
        assert_eq!(mode(t.path()) & 0o600, 0o600);
        write_replacing(&p, b"3", |_| Ok(())).unwrap();
        assert_eq!(mode(&p), 0o444);
    }

    #[test]
    fn replaces_only_when_written() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/a.json");
        let ok = |_: &Path| Ok(());
        write_replacing(&p, b"1", ok).unwrap();
        write_replacing(&p, b"2", ok).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"2");
        assert_eq!(
            std::fs::read_dir(dir.path().join("sub")).unwrap().count(),
            1
        );
        // A directory in the way: the error leaves no temp file
        let d = dir.path().join("d");
        std::fs::create_dir_all(d.join("x")).unwrap();
        std::fs::write(d.join("x/keep"), "k").unwrap();
        assert!(write_replacing(&d.join("x"), b"3", ok).is_err());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        // A failing final check leaves the file
        assert!(write_replacing(&p, b"3", |_| bail!("no")).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"2");
        assert_eq!(
            std::fs::read_dir(dir.path().join("sub")).unwrap().count(),
            1
        );
    }
}
