//! External data inside zip files (ocean polygons, Natural Earth, Japanese national land data and
//! other data distributed as zip) and gzip-compressed files (`roads.geojson.gz` etc.).
//!
//! Readable files (plus Shapefile `.shx` `.dbf` `.prj` `.cpg`) are extracted to a temp directory and
//! read from there. Shapefiles are reopened in parallel by multiple readers, so they are not read
//! directly from the zip. gzip files are extracted without the `.gz` suffix, and the remaining
//! extension decides the format.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::infer_type;

/// Files extracted alongside a Shapefile.
const SIDECARS: [&str; 4] = ["shx", "dbf", "prj", "cpg"];

/// zip (including `.kmz`, zipped KML).
pub fn is_zip(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("kmz"))
}

pub fn is_gzip(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gz"))
}

/// Files that are extracted before reading (zip or gzip).
pub fn is_archive(path: &Path) -> bool {
    is_zip(path) || is_gzip(path)
}

/// Decompresses a gzip into `dir` under the name without `.gz`. Returns the file and its size in
/// bytes.
fn gunzip_into(path: &Path, dir: &Path) -> Result<(PathBuf, u64)> {
    let name = path
        .file_stem()
        .with_context(|| format!("{} has no file name", path.display()))?;
    let dest = dir.join(name);
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    // Read multi-member gzip (e.g. bgzip) to the end.
    let mut input = flate2::read::MultiGzDecoder::new(BufReader::new(file));
    let mut w = BufWriter::new(
        std::fs::File::create(&dest).with_context(|| format!("create {}", dest.display()))?,
    );
    let bytes = std::io::copy(&mut input, &mut w)
        .with_context(|| format!("{}: decompress", path.display()))?;
    w.into_inner().map_err(|e| e.into_error())?;
    Ok((dest, bytes))
}

/// Readable files in the zip (relative extraction path) and their format.
fn entries(archive: &zip::ZipArchive<BufReader<std::fs::File>>) -> Vec<(usize, PathBuf)> {
    (0..archive.len())
        .filter_map(|i| {
            let entry = archive.by_index_data(i).ok()?;
            if !entry.is_file() {
                return None;
            }
            let path = entry.enclosed_name()?;
            // Skip macOS zip metadata (__MACOSX/, names starting with ._).
            if path.components().any(|c| c.as_os_str() == "__MACOSX")
                || path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("._"))
            {
                return None;
            }
            Some((i, path))
        })
        .collect()
}

fn open(path: &Path) -> Result<zip::ZipArchive<BufReader<std::fs::File>>> {
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    zip::ZipArchive::new(BufReader::new(file)).with_context(|| format!("read {}", path.display()))
}

/// Readable files in the zip (paths inside the zip).
pub fn list(path: &Path) -> Result<Vec<PathBuf>> {
    let archive = open(path)?;
    let mut out: Vec<PathBuf> = entries(&archive)
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| infer_type(p).is_some())
        .collect();
    out.sort();
    Ok(out)
}

/// Whether a path inside the zip (`/`-separated) matches a source `files` pattern.
/// `*` matches any string including `/`, `?` one character. Case-sensitive.
pub fn matches(pattern: &str, inner: &Path) -> bool {
    fn wildcard(p: &[u8], s: &[u8]) -> bool {
        match (p.split_first(), s.split_first()) {
            (None, None) => true,
            (Some((b'*', rest)), _) => wildcard(rest, s) || (!s.is_empty() && wildcard(p, &s[1..])),
            (Some((b'?', rest)), Some((_, t))) => wildcard(rest, t),
            (Some((a, rest)), Some((b, t))) if a == b => wildcard(rest, t),
            _ => false,
        }
    }
    let inner: Vec<String> = inner
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    wildcard(
        pattern.trim_start_matches('/').as_bytes(),
        inner.join("/").as_bytes(),
    )
}

/// Whether any `files` pattern matches (true when `files` is None).
pub fn matches_any(files: Option<&[String]>, inner: &Path) -> bool {
    files.is_none_or(|fs| fs.iter().any(|f| matches(f, inner)))
}

/// Readable files in the zip matching the `files` patterns (all if None).
pub fn list_matching(path: &Path, files: Option<&[String]>) -> Result<Vec<PathBuf>> {
    let mut out = list(path)?;
    out.retain(|p| matches_any(files, p));
    Ok(out)
}

/// Format of the files in the zip, if there is only one (used when `type` is omitted).
pub fn content_type(path: &Path) -> Result<Option<&'static str>> {
    content_type_matching(path, None)
}

/// Format of the files matching the `files` patterns, if there is only one.
pub fn content_type_matching(
    path: &Path,
    files: Option<&[String]>,
) -> Result<Option<&'static str>> {
    let mut kinds: Vec<&str> = list_matching(path, files)?
        .iter()
        .filter_map(|p| infer_type(p))
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    Ok(match kinds.as_slice() {
        [k] => Some(k),
        _ => None,
    })
}

/// Extraction key: (zip, format, `files`)
type UnpackKey = (PathBuf, Option<String>, Option<Vec<String>>);

/// Extracts zips. Extracted files are deleted when this is dropped; each zip is extracted only once.
pub struct Unpacker {
    tmp_dir: PathBuf,
    /// Extraction directories (registered so they are also removed when stopped by a signal).
    dirs: Vec<(tempfile::TempDir, planetore_core::cleanup::Registered)>,
    /// Extracted files and their paths in the zip, per (zip, format, `files`).
    done: HashMap<UnpackKey, Vec<(PathBuf, PathBuf)>>,
}

impl Unpacker {
    pub fn new(tmp_dir: &Path) -> Self {
        Self {
            tmp_dir: tmp_dir.to_path_buf(),
            dirs: Vec::new(),
            done: HashMap::new(),
        }
    }

    /// Resolves paths to files to read. Non-zip paths pass through; zips are extracted and their
    /// readable files (only of format `kind` if given) are returned in name order.
    pub fn expand(&mut self, paths: &[PathBuf], kind: Option<&str>) -> Result<Vec<PathBuf>> {
        self.expand_matching(paths, kind, None)
    }

    /// Like [`Self::expand`], but only returns files whose path in the zip matches the `files`
    /// patterns ([`matches()`]). With `files`, non-zip paths are an error.
    pub fn expand_matching(
        &mut self,
        paths: &[PathBuf],
        kind: Option<&str>,
        files: Option<&[String]>,
    ) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for path in paths {
            if !is_archive(path) {
                if files.is_some() {
                    bail!("files: is for a zip, but {} is not one", path.display());
                }
                out.push(path.clone());
                continue;
            }
            if files.is_some() && !is_zip(path) {
                bail!("files: is for a zip, but {} is not one", path.display());
            }
            let unpacked = self.unpack(path, kind, files)?;
            let before = out.len();
            out.extend(
                unpacked
                    .iter()
                    .filter(|(p, inner)| {
                        kind.is_none_or(|k| infer_type(p) == Some(k)) && matches_any(files, inner)
                    })
                    .map(|(p, _)| p.clone()),
            );
            if out.len() == before {
                match files {
                    Some(f) => bail!(
                        "{} has no {} file matching files: {} (it has: {})",
                        path.display(),
                        kind.unwrap_or("readable"),
                        f.join(", "),
                        list(path)?
                            .iter()
                            .map(|i| i.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    None => bail!(
                        "{} has no {} file",
                        path.display(),
                        kind.unwrap_or("readable")
                    ),
                }
            }
        }
        Ok(out)
    }

    /// Extracts a zip (files of format `kind` matching `files`, plus Shapefile sidecars).
    fn unpack(
        &mut self,
        path: &Path,
        kind: Option<&str>,
        files: Option<&[String]>,
    ) -> Result<&[(PathBuf, PathBuf)]> {
        let key = (
            path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
            kind.map(str::to_string),
            files.map(<[String]>::to_vec),
        );
        if !self.done.contains_key(&key) {
            let t = std::time::Instant::now();
            std::fs::create_dir_all(&self.tmp_dir)
                .with_context(|| format!("create {}", self.tmp_dir.display()))?;
            let dir = tempfile::Builder::new()
                .prefix("planetore-zip-")
                .tempdir_in(&self.tmp_dir)
                .with_context(|| format!("create a directory in {}", self.tmp_dir.display()))?;
            let registered = planetore_core::cleanup::Registered::new(dir.path());
            let files_filter = files;
            let mut files = Vec::new();
            let mut bytes = 0u64;
            if is_gzip(path) {
                let (dest, n) = gunzip_into(path, dir.path())?;
                bytes = n;
                if infer_type(&dest).is_some() {
                    let inner = PathBuf::from(dest.file_name().unwrap_or_default());
                    files.push((dest, inner));
                }
            } else {
                Self::unzip_into(path, dir.path(), kind, files_filter, &mut files, &mut bytes)?;
            }
            files.sort();
            log::info!(
                "unpacked {} files ({:.1} MiB) from {} in {:.1}s",
                files.len(),
                bytes as f64 / (1 << 20) as f64,
                path.display(),
                t.elapsed().as_secs_f64()
            );
            self.dirs.push((dir, registered));
            self.done.insert(key.clone(), files);
        }
        Ok(&self.done[&key])
    }

    /// Extracts the zip's readable files and Shapefile sidecars into `dir`.
    fn unzip_into(
        path: &Path,
        dir: &Path,
        kind: Option<&str>,
        filter: Option<&[String]>,
        files: &mut Vec<(PathBuf, PathBuf)>,
        bytes: &mut u64,
    ) -> Result<()> {
        let mut archive = open(path)?;
        for (i, rel) in entries(&archive) {
            let readable = infer_type(&rel).is_some_and(|k| kind.is_none_or(|w| w == k))
                && matches_any(filter, &rel);
            // Sidecars only when reading Shapefiles and the .shp of the same name matches `files`.
            let sidecar = rel
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| SIDECARS.iter().any(|s| e.eq_ignore_ascii_case(s)))
                && kind.is_none_or(|k| k == "shapefile")
                && ["shp", "SHP"]
                    .iter()
                    .any(|x| matches_any(filter, &rel.with_extension(x)));
            if !readable && !sidecar {
                continue;
            }
            let dest = dir.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut entry = archive
                .by_index(i)
                .with_context(|| format!("{}: {}", path.display(), rel.display()))?;
            let mut w = BufWriter::new(
                std::fs::File::create(&dest)
                    .with_context(|| format!("create {}", dest.display()))?,
            );
            *bytes += std::io::copy(&mut entry, &mut w)
                .with_context(|| format!("{}: unpack {}", path.display(), rel.display()))?;
            w.into_inner().map_err(|e| e.into_error())?;
            if readable {
                files.push((dest, rel));
            }
        }
        Ok(())
    }
}

/// Extracts a zip so that `expect` exists. Extraction goes to a new temp directory in the same
/// directory, and files are moved into place only if none of them is there yet; if a move fails,
/// the files moved so far are taken back out. An interrupted run leaves no partial files and
/// replaces nothing.
pub fn unzip_for(zip_path: &Path, expect: &Path) -> Result<()> {
    let file =
        std::fs::File::open(zip_path).with_context(|| format!("open {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(BufReader::new(file))
        .with_context(|| format!("read {}", zip_path.display()))?;
    let want = expect.file_name().context("no file name")?;
    let parent = expect.parent().unwrap_or(Path::new(""));
    // Entries named like `expect` whose directory matches the end of `expect`'s directory.
    let mut root = None;
    for i in 0..archive.len() {
        let Some(inner) = archive.by_index_raw(i)?.enclosed_name() else {
            continue;
        };
        if inner.file_name() != Some(want) {
            continue;
        }
        let inner_dir = inner.parent().unwrap_or(Path::new(""));
        let n = inner_dir.components().count();
        let pc: Vec<_> = parent.components().collect();
        if pc.len() >= n
            && pc[pc.len() - n..]
                .iter()
                .copied()
                .eq(inner_dir.components())
        {
            root = Some(pc[..pc.len() - n].iter().collect::<PathBuf>());
            break;
        }
    }
    let Some(root) = root else {
        bail!(
            "{} has no {} (so it cannot be unpacked to {})",
            zip_path.display(),
            want.to_string_lossy(),
            expect.display()
        );
    };
    let root = if root.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        root
    };
    std::fs::create_dir_all(&root).with_context(|| format!("create {}", root.display()))?;
    let tmp = planetore_core::paths::Temp::dir_in(&root, ".planetore-unzip-", "")?;
    let t = std::time::Instant::now();
    let mut files = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(inner) = entry.enclosed_name() else {
            continue;
        };
        if entry.is_dir() {
            continue;
        }
        let dest = tmp.path().join(&inner);
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        std::io::copy(&mut entry, &mut out)
            .with_context(|| format!("unpack {} from {}", inner.display(), zip_path.display()))?;
        files.push(inner);
    }
    // Everything is unpacked: nothing is moved if any destination is taken
    for inner in &files {
        let to = root.join(inner);
        if to.symlink_metadata().is_ok() {
            bail!(
                "{} is already there (from {}); nothing was extracted. Move it away, or remove the \
                 files of an earlier extraction, and run again",
                to.display(),
                zip_path.display()
            );
        }
    }
    let mut placed: Vec<PathBuf> = Vec::new();
    let mut made_dirs: Vec<PathBuf> = Vec::new();
    let moved = files.iter().try_for_each(|inner| -> Result<()> {
        let to = root.join(inner);
        if let Some(d) = to.parent() {
            // Remember directories made here, to remove them again on failure
            let mut missing: Vec<PathBuf> = d
                .ancestors()
                .take_while(|a| !a.exists())
                .map(Path::to_path_buf)
                .collect();
            std::fs::create_dir_all(d)?;
            missing.reverse();
            made_dirs.extend(missing);
        }
        if to.symlink_metadata().is_ok() {
            bail!("{} appeared while extracting", to.display());
        }
        std::fs::rename(tmp.path().join(inner), &to)
            .with_context(|| format!("move {} into {}", inner.display(), root.display()))?;
        placed.push(to);
        Ok(())
    });
    if let Err(e) = moved {
        for p in placed.iter().rev() {
            let _ = std::fs::remove_file(p);
        }
        for d in made_dirs.iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
        return Err(e.context(format!("extract {}", zip_path.display())));
    }
    drop(tmp);
    log::info!(
        "unpacked {} files from {} into {} in {:.1}s",
        files.len(),
        zip_path.display(),
        root.display(),
        t.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn files_patterns_match_inner_paths() {
        let p = Path::new("N02-25_GML/UTF-8/N02-25_RailroadSection.geojson");
        assert!(matches("*/UTF-8/*_RailroadSection.geojson", p));
        assert!(matches("*RailroadSection.geojson", p));
        assert!(matches(
            "/N02-25_GML/UTF-8/N02-25_RailroadSection.geojson",
            p
        ));
        assert!(!matches("UTF-8/*.geojson", p));
        assert!(!matches("*/utf-8/*.geojson", p));
        assert!(matches_any(None, p));
        let fs = ["*.shp".to_string(), "*/UTF-8/*.geojson".to_string()];
        assert!(matches_any(Some(&fs), p));
        assert!(!matches_any(Some(&fs[..1]), p));
    }

    #[test]
    fn expand_picks_files_in_the_zip() {
        let dir = tempfile::tempdir().unwrap();
        let z = dir.path().join("ksj.zip");
        let fc = br#"{"type":"FeatureCollection","features":[]}"#;
        write_zip(
            &z,
            &[
                ("d/UTF-8/a.geojson", fc),
                ("d/UTF-8/b.geojson", fc),
                ("d/Shift-JIS/a.geojson", fc),
            ],
        );
        let mut u = Unpacker::new(dir.path());
        let files = ["*/UTF-8/a.geojson".to_string()];
        let got = u
            .expand_matching(std::slice::from_ref(&z), Some("geojson"), Some(&files))
            .unwrap();
        assert_eq!(got.len(), 1);
        assert!(
            got[0].ends_with("d/UTF-8/a.geojson"),
            "{}",
            got[0].display()
        );
        // Non-matching files are not extracted.
        assert!(!got[0].with_file_name("b.geojson").exists());
        assert_eq!(list_matching(&z, Some(&files)).unwrap().len(), 1);
        assert_eq!(list_matching(&z, None).unwrap().len(), 3);
        // No match is an error listing the files inside.
        let e = u
            .expand_matching(std::slice::from_ref(&z), None, Some(&["*.shp".to_string()]))
            .unwrap_err();
        assert!(format!("{e:#}").contains("d/UTF-8/b.geojson"), "{e:#}");
        // Not usable with non-zip paths.
        let plain = dir.path().join("x.geojson");
        std::fs::write(&plain, fc).unwrap();
        assert!(u.expand_matching(&[plain], None, Some(&files)).is_err());
    }

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn unzips_to_where_the_path_expects() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("w.zip");
        write_zip(
            &zip_path,
            &[
                ("water-polygons-split-4326/water_polygons.shp", b"shp"),
                ("water-polygons-split-4326/water_polygons.dbf", b"dbf"),
                ("README.txt", b"r"),
            ],
        );
        // The zip's directory matches the end of the path: extract above it.
        let expect = dir
            .path()
            .join("data/water-polygons-split-4326/water_polygons.shp");
        unzip_for(&zip_path, &expect).unwrap();
        assert_eq!(std::fs::read(&expect).unwrap(), b"shp");
        assert!(
            dir.path()
                .join("data/water-polygons-split-4326/water_polygons.dbf")
                .exists()
        );
        assert!(dir.path().join("data/README.txt").exists());
        // A file at the top of the zip goes into the path's directory.
        let ne = dir.path().join("ne.zip");
        write_zip(
            &ne,
            &[("ne_10m_lakes.shp", b"a"), ("ne_10m_lakes.dbf", b"b")],
        );
        let expect = dir.path().join("natural_earth/ne_10m_lakes.shp");
        unzip_for(&ne, &expect).unwrap();
        assert!(dir.path().join("natural_earth/ne_10m_lakes.dbf").exists());
        // No partially extracted directory is left.
        let left: Vec<_> = std::fs::read_dir(dir.path().join("natural_earth"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".planetore-unzip-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // Missing files or mismatched directories are errors.
        assert!(unzip_for(&ne, &dir.path().join("x/other.shp")).is_err());
        assert!(
            unzip_for(
                &zip_path,
                &dir.path().join("data/other-dir/water_polygons.shp")
            )
            .is_err()
        );
    }

    #[test]
    fn unzipping_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("w.zip");
        write_zip(
            &zip_path,
            &[
                ("a/new.shp", b"shp"),
                ("a/new.dbf", b"dbf"),
                ("README.txt", b"zip readme"),
            ],
        );
        let out = dir.path().join("data");
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("README.txt"), "mine").unwrap();
        let expect = out.join("a/new.shp");
        let e = unzip_for(&zip_path, &expect).unwrap_err();
        assert!(e.to_string().contains("already there"), "{e}");
        // Nothing moved, the existing file kept, no temp directory left
        assert_eq!(std::fs::read(out.join("README.txt")).unwrap(), b"mine");
        let names: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["README.txt"]);
        std::fs::remove_file(out.join("README.txt")).unwrap();
        unzip_for(&zip_path, &expect).unwrap();
        assert_eq!(std::fs::read(&expect).unwrap(), b"shp");
        assert_eq!(
            std::fs::read(out.join("README.txt")).unwrap(),
            b"zip readme"
        );
    }

    #[test]
    fn unpacks_readable_files() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("data.zip");
        write_zip(
            &zip_path,
            &[
                ("README.txt", b"hello"),
                ("sub/a.shp", b"shp"),
                ("sub/a.dbf", b"dbf"),
                ("sub/a.cpg", b"UTF-8"),
                ("b.geojson", b"{}"),
                ("__MACOSX/sub/._a.shp", b"junk"),
                ("../evil.geojson", b"{}"),
            ],
        );
        assert_eq!(
            list(&zip_path).unwrap(),
            vec![PathBuf::from("b.geojson"), PathBuf::from("sub/a.shp")]
        );
        assert_eq!(content_type(&zip_path).unwrap(), None);

        let tmp = dir.path().join("tmp");
        let mut u = Unpacker::new(&tmp);
        let shp = u
            .expand(std::slice::from_ref(&zip_path), Some("shapefile"))
            .unwrap();
        assert_eq!(shp.len(), 1);
        assert!(shp[0].ends_with("sub/a.shp"));
        assert_eq!(std::fs::read(shp[0].with_extension("dbf")).unwrap(), b"dbf");
        assert_eq!(
            std::fs::read(shp[0].with_extension("cpg")).unwrap(),
            b"UTF-8"
        );
        // Not extracted again the second time.
        let again = u
            .expand(std::slice::from_ref(&zip_path), Some("shapefile"))
            .unwrap();
        assert_eq!(again, shp);
        assert_eq!(u.dirs.len(), 1);
        // A different format re-extracts the files of that format.
        let all = u.expand(std::slice::from_ref(&zip_path), None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(u.dirs.len(), 2);
        assert!(!dir.path().join("evil.geojson").exists());
        assert!(u.expand(&[zip_path], Some("csv")).is_err());
        // Deleted on drop.
        let unpacked = u.dirs[0].0.path().to_path_buf();
        drop(u);
        assert!(!unpacked.exists());

        let one = dir.path().join("one.zip");
        write_zip(&one, &[("x.fgb", b""), ("x.txt", b"")]);
        assert_eq!(content_type(&one).unwrap(), Some("flatgeobuf"));
    }

    #[test]
    fn gunzips_into_the_name_without_gz() {
        let dir = tempfile::tempdir().unwrap();
        let gz = dir.path().join("roads.GeoJSON.gz");
        // gzip with two members.
        let mut data = Vec::new();
        for part in [
            &b"{\"type\": "[..],
            &b"\"FeatureCollection\", \"features\": []}"[..],
        ] {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(part).unwrap();
            data.extend(e.finish().unwrap());
        }
        std::fs::write(&gz, data).unwrap();
        assert_eq!(infer_type(&gz), Some("geojson"));
        let tmp = dir.path().join("tmp");
        let mut u = Unpacker::new(&tmp);
        let files = u
            .expand(std::slice::from_ref(&gz), Some("geojson"))
            .unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name().unwrap(), "roads.GeoJSON");
        assert_eq!(
            std::fs::read_to_string(&files[0]).unwrap(),
            r#"{"type": "FeatureCollection", "features": []}"#
        );
        // Unreadable format inside.
        let bin = dir.path().join("x.bin.gz");
        std::fs::write(&bin, std::fs::read(&gz).unwrap()).unwrap();
        assert!(u.expand(&[bin], None).is_err());
        drop(u);
        assert_eq!(
            std::fs::read_dir(&tmp).unwrap().count(),
            0,
            "unpacked files are removed"
        );
    }
}
