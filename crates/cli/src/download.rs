//! Downloads missing source files from their `url` (`build --download`).
//!
//! HTTP is done in-process ([`crate::http`]: proxy from `HTTPS_PROXY` etc., retries of transient
//! failures). Downloads go to a [`WorkDir`] (`.NAME.download/`) next to the result and are moved
//! there when complete, so an interrupted download never leaves a broken file. The work directory
//! is kept on interruption and resumed next time if the URL and the server's file are unchanged.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use planetore_core::text::dictionaries::{Dictionary, Layout};
use planetore_schema::Schema;

/// What to download
pub enum Fetch {
    /// Placed at `path` as-is
    File,
    /// A zip, extracted under `dir` so that `expect` exists
    Unzip { dir: PathBuf, expect: PathBuf },
}

fn is_zip_url(url: &str) -> bool {
    url_file_name(url).to_ascii_lowercase().ends_with(".zip")
}

/// Source `url`s to download (excluding sources whose files exist)
pub fn missing_urls<'a>(
    name: &str,
    def: &'a planetore_schema::SourceDef,
) -> Result<Vec<(&'a str, Fetch)>> {
    let urls = def.urls();
    for url in urls {
        if !is_url(url) {
            bail!(
                "source '{name}': url must start with http:// or https:// ({})",
                crate::http::shown(url)
            );
        }
    }
    let path = &def.path;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut out = Vec::new();
    if file_name.contains(['*', '?']) {
        // Pattern path: each zip is extracted into the path's directory
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let ext = Path::new(file_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.contains(['*', '?']));
        let Some(ext) = ext else {
            bail!(
                "source '{name}': to download into {}, the path needs an extension like *.shp",
                path.display()
            );
        };
        for url in urls {
            if !is_zip_url(url) {
                bail!(
                    "source '{name}': a path with wildcards ({}) can only be downloaded from zip urls, not {}",
                    path.display(),
                    crate::http::shown(url)
                );
            }
            let zip_name = url_file_name(url);
            let stem = &zip_name[..zip_name.len() - 4];
            let expect = dir.join(format!("{stem}.{ext}"));
            if !expect.exists() {
                out.push((
                    url.as_str(),
                    Fetch::Unzip {
                        dir: dir.clone(),
                        expect,
                    },
                ));
            }
        }
        return Ok(out);
    }
    if path.exists() || urls.is_empty() {
        return Ok(out);
    }
    if urls.len() > 1 {
        bail!(
            "source '{name}': give one url for {} (a list is for a path with wildcards like *.shp)",
            path.display()
        );
    }
    let url = urls[0].as_str();
    if is_zip_url(url) && !planetore_sources::archive::is_zip(path) {
        out.push((
            url,
            Fetch::Unzip {
                dir: path.parent().unwrap_or(Path::new(".")).to_path_buf(),
                expect: path.clone(),
            },
        ));
    } else {
        out.push((url, Fetch::File));
    }
    Ok(out)
}

/// Downloads missing files of sources with a `url`. If `download` is false, reports them and
/// fails instead (`optional` sources do not fail).
pub fn missing_sources(schema: &Schema, download: bool) -> Result<()> {
    for (name, def) in &schema.sources {
        let todo = missing_urls(name, def)?;
        let Some((first, _)) = todo.first() else {
            continue;
        };
        if !download {
            if def.optional {
                continue;
            }
            bail!(
                "source '{name}': {} is not there (add --download to fetch it from {}{})",
                def.path.display(),
                crate::http::shown(first),
                match todo.len() {
                    1 => String::new(),
                    n => format!(" and {} more", n - 1),
                }
            );
        }
        for (url, how) in todo {
            match how {
                Fetch::File => {
                    fetch_resumable(url, &def.path).with_context(|| format!("source '{name}'"))?
                }
                Fetch::Unzip { dir, expect } => fetch_and_unzip(url, &dir, &expect)
                    .with_context(|| format!("source '{name}': {}", crate::http::shown(url)))?,
            }
        }
    }
    Ok(())
}

/// Downloads the `segmenter:` dictionary (`download: NAME`) when it is missing and starts opening
/// it; returns whether it did. Without `download`, fails instead (with `optional: true`, warns and
/// leaves labels unsegmented).
pub fn segmenter_dictionary(schema: &Schema, download: bool) -> Result<bool> {
    let (Some(d), Some(sg)) = (schema.segmenter_download(), &schema.joins.segmenter) else {
        return Ok(false);
    };
    let name = d.dictionary.name;
    if !download {
        if d.optional {
            log::warn!(
                "segmenter: dictionary {} not found; labels are not segmented \
                 (add --download to fetch {name})",
                d.path.display()
            );
            return Ok(false);
        }
        bail!(
            "segmenter: dictionary {} is not there (add --download to fetch {name}, {}, or run \
             `planetore dict download {name} {}`)",
            d.path.display(),
            mb(d.dictionary.size),
            d.path.display()
        );
    }
    install_dictionary(d.dictionary, &d.path).with_context(|| format!("segmenter: {name}"))?;
    sg.start();
    Ok(true)
}

fn mb(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

/// Downloads dictionary `d`, checks its SHA-256 and unpacks it to `path` (the `dictionary:` of
/// the schema: the system.dic file for Sudachi, the directory for Lindera). The licenses of a
/// one-file dictionary go into the directory [`licenses_dir`] next to it.
///
/// The download is kept in a [`WorkDir`] next to `path` (`.NAME.zip.download/`, so an interrupted
/// download can be continued), which holds nothing else: a directory there with other files is an
/// error, and only the download's own files are removed from it. The archive is unpacked into a new temporary
/// directory of this run, and moved into place once everything is there and nothing would be
/// overwritten, the dictionary last.
pub fn install_dictionary(d: &Dictionary, path: &Path) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    match d.layout {
        Layout::Dir { .. } => {
            if path.exists() && std::fs::read_dir(path)?.next().is_some() {
                bail!(
                    "{} is there but has no metadata.json; remove it or give another directory",
                    path.display()
                );
            }
        }
        Layout::File { .. } => {
            if path.exists() {
                bail!(
                    "{} is already there; remove it or give another path",
                    path.display()
                );
            }
            let licenses = licenses_dir(d, path);
            if licenses.exists() && !licenses.is_dir() {
                bail!(
                    "{} is there and is not a directory; remove it to put the licenses of {} there",
                    licenses.display(),
                    d.name
                );
            }
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    // On failure the partial download stays to be continued next time
    let work = WorkDir::for_dest(&dir.join(format!("{}.zip", d.name)))?;
    let installed = match d.layout {
        Layout::File { .. } => path.exists(),
        Layout::Dir { .. } => path.join("metadata.json").is_file(),
    };
    if installed {
        // Installed by another run while this one waited
        log::info!("{} is there now (installed by another run)", path.display());
        work.remove();
        return Ok(());
    }
    let work = work.fetch_or_clean(d.url)?;
    let archive = work.data();
    let registered = planetore_core::cleanup::Registered::new(&archive);
    let unpack_dir = planetore_core::paths::Temp::dir_in(dir, &format!(".{}.unpack", d.name), "")?;
    let r = check_sha256(&archive, d.sha256)
        .and_then(|()| unpack(d, &archive, unpack_dir.path(), path));
    drop(unpack_dir);
    drop(registered);
    // A complete download that did not unpack is not continued but fetched again
    work.remove();
    r?;
    log::info!(
        "{} {} ({}) is in {}",
        d.name,
        d.version,
        d.license,
        path.display()
    );
    Ok(())
}

/// Where the licenses of a one-file dictionary go: `NAME-licenses/` next to the dictionary file
/// (e.g. `data/sudachi/sudachidict-core-licenses/`), so they do not mix with other files there
pub fn licenses_dir(d: &Dictionary, path: &Path) -> PathBuf {
    path.with_file_name(format!("{}-licenses", d.name))
}

/// Unpacks into the empty directory `tmp`, then moves the result to `path` (and the licenses to
/// [`licenses_dir`]).
fn unpack(d: &Dictionary, archive: &Path, tmp: &Path, path: &Path) -> Result<()> {
    let f = std::fs::File::open(archive)?;
    let mut zip =
        zip::ZipArchive::new(f).with_context(|| format!("read zip {}", archive.display()))?;
    match d.layout {
        Layout::File { member, licenses } => {
            let dic = tmp.join("dictionary");
            {
                let mut m = zip
                    .by_name(member)
                    .with_context(|| format!("{member} is not in {}", archive.display()))?;
                std::fs::File::create(&dic)
                    .and_then(|mut out| std::io::copy(&mut m, &mut out))
                    .with_context(|| format!("write {}", dic.display()))?;
            }
            let lic_tmp = tmp.join("licenses");
            std::fs::create_dir(&lic_tmp)?;
            let mut names = Vec::new();
            for i in 0..zip.len() {
                let mut e = zip.by_index(i)?;
                let Some(name) = e.enclosed_name() else {
                    continue;
                };
                if let (Ok(rest), false) = (name.strip_prefix(licenses), e.is_dir())
                    && let Some(file) = rest.file_name()
                {
                    let mut out = std::fs::File::create(lic_tmp.join(file))?;
                    std::io::copy(&mut e, &mut out)?;
                    names.push(file.to_os_string());
                }
            }
            // Everything is written; check the destinations once more before moving
            let lic_dir = licenses_dir(d, path);
            if path.exists() {
                bail!(
                    "{} appeared while downloading; remove it or give another path",
                    path.display()
                );
            }
            if lic_dir.exists() {
                // Only files of an earlier install (same names) may be replaced
                let entries = std::fs::read_dir(&lic_dir)
                    .with_context(|| format!("read {}", lic_dir.display()))?;
                for e in entries {
                    let e = e?;
                    if !e.file_type()?.is_file() || !names.contains(&e.file_name()) {
                        bail!(
                            "{} has other files ({}); remove it or give the dictionary another directory",
                            lic_dir.display(),
                            e.file_name().to_string_lossy()
                        );
                    }
                }
            }
            if !names.is_empty() {
                std::fs::create_dir_all(&lic_dir)
                    .with_context(|| format!("create {}", lic_dir.display()))?;
                for n in &names {
                    let to = lic_dir.join(n);
                    std::fs::rename(lic_tmp.join(n), &to)
                        .with_context(|| format!("write {}", to.display()))?;
                }
            }
            std::fs::rename(&dic, path)
                .with_context(|| format!("move the dictionary to {}", path.display()))?;
        }
        Layout::Dir { root } => {
            for i in 0..zip.len() {
                let mut e = zip.by_index(i)?;
                let Some(name) = e.enclosed_name() else {
                    continue;
                };
                let Ok(rest) = name.strip_prefix(root) else {
                    continue;
                };
                if e.is_dir() || rest.as_os_str().is_empty() {
                    continue;
                }
                let out = tmp.join(rest);
                if let Some(p) = out.parent() {
                    std::fs::create_dir_all(p)?;
                }
                std::io::copy(&mut e, &mut std::fs::File::create(&out)?)?;
            }
            if !tmp.join("metadata.json").is_file() {
                bail!("{root}/metadata.json is not in {}", archive.display());
            }
            if path.exists() {
                std::fs::remove_dir(path)
                    .with_context(|| format!("remove empty {}", path.display()))?;
            }
            std::fs::rename(tmp, path)
                .with_context(|| format!("move the dictionary to {}", path.display()))?;
        }
    }
    Ok(())
}

fn check_sha256(file: &Path, expect: &str) -> Result<()> {
    use sha2::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(file).with_context(|| format!("open {}", file.display()))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != expect {
        bail!(
            "{}: SHA-256 is {got}, expected {expect} (a broken or changed download)",
            file.display()
        );
    }
    Ok(())
}

/// Downloads a zip (into a [`WorkDir`] in `dir`, never next to the data under the URL's file
/// name) and extracts it. Where `expect` sits inside the zip decides where it is extracted (e.g.
/// `dir` `data/water-polygons-split-4326` with `water-polygons-split-4326/water_polygons.shp` in
/// the zip extracts into `data/`). Nothing is extracted if any file of the zip is already there.
fn fetch_and_unzip(url: &str, dir: &Path, expect: &Path) -> Result<()> {
    let work = WorkDir::for_dest(&dir.join(url_file_name(url)))?;
    if expect.exists() {
        // Extracted by another run while this one waited
        work.remove();
        return Ok(());
    }
    let work = work.fetch_or_clean(url)?;
    planetore_sources::archive::unzip_for(&work.data(), expect)?;
    work.remove();
    Ok(())
}

/// Geofabrik extract index (without geometries)
const GEOFABRIK_INDEX: &str = "https://download.geofabrik.de/index-v1-nogeom.json";
const PLANET_URL: &str = "https://planet.openstreetmap.org/pbf/planet-latest.osm.pbf";

/// `build --area NAME`: replaces the schema's OSM source with the PBF of Geofabrik extract NAME
/// (`hokkaido`, `japan`, `monaco`, ...; `planet` for the whole planet), downloading
/// `NAME-latest.osm.pbf` into that source's directory if missing (Planetiler's `--area`).
/// `overridden` names sources replaced by `--source`, which are left alone.
pub fn apply_area(
    schema: &mut Schema,
    area: &str,
    overridden: &[String],
    allow_download: bool,
) -> Result<()> {
    let osm: Vec<String> = schema
        .sources
        .iter()
        .filter(|(_, d)| {
            d.kind.as_deref() == Some("osm")
                || d.path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("pbf"))
        })
        .map(|(n, _)| n.clone())
        .collect();
    let name = match osm.as_slice() {
        [n] => n.clone(),
        [] => bail!("--area {area}: the schema has no OSM source"),
        _ => bail!(
            "--area {area}: the schema has several OSM sources ({}); give the PBF with --source NAME=PATH",
            osm.join(", ")
        ),
    };
    if overridden
        .iter()
        .any(|o| o.split_once('=').is_some_and(|(n, _)| n == name))
    {
        bail!("--area {area} and --source {name}=... both set the source '{name}'; give one");
    }
    let def = schema.sources.get_mut(&name).expect("listed above");
    let dir = def.path.parent().unwrap_or(Path::new("")).to_path_buf();
    let path = dir.join(format!("{}-latest.osm.pbf", area.replace(['/', '\\'], "-")));
    if !path.exists() {
        if !allow_download {
            bail!(
                "--area {area}: {} is not there and downloads are disabled \
                 (offline or dry-run mode)",
                path.display()
            );
        }
        let url = area_url(area)?;
        log::info!("--area {area}: {}", crate::http::shown(&url));
        fetch_resumable(&url, &path).with_context(|| format!("--area {area}"))?;
    }
    def.path = path;
    def.url = None;
    def.optional = false;
    Ok(())
}

/// Checks that a build can run without the network: no source is a URL and every required source
/// file and dictionary is already present. Used by `build --offline`.
pub fn check_offline(schema: &Schema) -> Result<()> {
    for (name, def) in &schema.sources {
        if is_url(&def.path.to_string_lossy()) {
            bail!(
                "source '{name}': {} is a URL, but --offline forbids network access",
                def.path.display()
            );
        }
        let todo = missing_urls(name, def)?;
        if !todo.is_empty() && !def.optional {
            bail!(
                "source '{name}': {} is not there (offline mode: network downloads are disabled)",
                def.path.display()
            );
        }
    }
    if let Some(d) = schema.segmenter_download() {
        let there = match d.dictionary.layout {
            Layout::File { .. } => d.path.is_file(),
            Layout::Dir { .. } => d.path.join("metadata.json").is_file(),
        };
        if !there && !d.optional {
            bail!(
                "segmenter: dictionary {} is not there (offline mode: network downloads are disabled)",
                d.path.display()
            );
        }
    }
    Ok(())
}

/// PBF URL of a Geofabrik extract (exact ID match first, then case-insensitive ID or name)
fn area_url(area: &str) -> Result<String> {
    if area.eq_ignore_ascii_case("planet") {
        return Ok(PLANET_URL.to_string());
    }
    let text = read_text(Path::new(GEOFABRIK_INDEX))
        .context("read the list of Geofabrik extracts (needed by --area)")?;
    area_url_in(&text, area)
}

fn area_url_in(index: &str, area: &str) -> Result<String> {
    let v: serde_json::Value =
        serde_json::from_str(index).context("the list of Geofabrik extracts is not JSON")?;
    let features = v
        .get("features")
        .and_then(|f| f.as_array())
        .context("the list of Geofabrik extracts has no features")?;
    let props = |f: &serde_json::Value, k: &str| {
        f.pointer(&format!("/properties/{k}"))
            .and_then(|s| s.as_str())
            .map(str::to_string)
    };
    fn pbf(f: &serde_json::Value) -> Option<&str> {
        f.pointer("/properties/urls/pbf").and_then(|s| s.as_str())
    }
    let lower = area.to_lowercase();
    let found = features
        .iter()
        .find(|f| props(f, "id").as_deref() == Some(area))
        .or_else(|| {
            features.iter().find(|f| {
                props(f, "id").is_some_and(|i| i.to_lowercase() == lower)
                    || props(f, "name").is_some_and(|n| n.to_lowercase() == lower)
            })
        });
    match found.and_then(pbf) {
        Some(u) => Ok(u.to_string()),
        None => {
            let mut near: Vec<String> = features
                .iter()
                .filter_map(|f| props(f, "id"))
                .filter(|i| i.to_lowercase().contains(&lower) || lower.contains(&i.to_lowercase()))
                .collect();
            near.truncate(10);
            bail!(
                "--area {area}: no such Geofabrik extract{} (see https://download.geofabrik.de/)",
                if near.is_empty() {
                    String::new()
                } else {
                    format!("; similar: {}", near.join(", "))
                }
            )
        }
    }
}

/// Starts with `http://` or `https://`
pub fn is_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

/// Reads a small text file such as a style; `https://...` URLs are fetched
pub fn read_text(path: &Path) -> Result<String> {
    let s = path.to_string_lossy();
    if !is_url(&s) {
        return std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()));
    }
    String::from_utf8(crate::http::get_bytes(&s)?)
        .with_context(|| format!("{} is not UTF-8 text", shown_path(path)))
}

/// A path or URL for messages: a URL without its query or user info ([`crate::http::shown`])
pub fn shown_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if is_url(&s) {
        crate::http::shown(&s)
    } else {
        path.display().to_string()
    }
}

/// Last path segment of a URL (without `?` and `#` parts), or `download` if empty
pub fn url_file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    match path.split_once('/') {
        Some((_, p)) => p
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty() && *n != "." && *n != ".."),
        None => None,
    }
    .unwrap_or("download")
    .to_string()
}

/// Temporary directory for downloaded files (removed on drop, and on Ctrl-C)
pub struct Downloads {
    _dir: tempfile::TempDir,
    _registered: planetore_core::cleanup::Registered,
}

/// Downloads sources whose path is a URL (`--source NAME=URL`) into a temporary directory under
/// `tmp_dir` and replaces the path. If neither the extension nor `type` tells the format, the
/// extension is chosen from the content.
pub fn url_sources(schema: &mut Schema, tmp_dir: &Path) -> Result<Option<Downloads>> {
    let mut downloads: Option<Downloads> = None;
    for (name, def) in schema.sources.iter_mut() {
        let url = def.path.to_string_lossy().to_string();
        if !is_url(&url) {
            continue;
        }
        let dir = match &downloads {
            Some(d) => d._dir.path().to_path_buf(),
            None => {
                std::fs::create_dir_all(tmp_dir)
                    .with_context(|| format!("create {}", tmp_dir.display()))?;
                let dir = tempfile::Builder::new()
                    .prefix("planetore-url-")
                    .tempdir_in(tmp_dir)
                    .context("create a temp directory for downloads")?;
                let registered = planetore_core::cleanup::Registered::new(dir.path());
                let path = dir.path().to_path_buf();
                downloads = Some(Downloads {
                    _dir: dir,
                    _registered: registered,
                });
                path
            }
        };
        // One directory per source, so URLs with the same file name do not collide
        let file = url_file_name(&url);
        let dest = dir.join(name).join(&file);
        fetch(&url, &dest).with_context(|| format!("source '{name}'"))?;
        def.path = if def.kind.is_none()
            && planetore_sources::infer_type(&dest).is_none()
            && !planetore_sources::archive::is_archive(&dest)
        {
            let ext = crate::tile::sniff_extension(&dest)?;
            let named = dest.with_file_name(format!("{file}.{ext}"));
            std::fs::rename(&dest, &named)?;
            named
        } else {
            dest
        };
    }
    Ok(downloads)
}

/// Where one download is kept until it is complete: the directory `.NAME.download/` next to its
/// result, holding only `lock`, `state` (what the bytes are: a hash of the URL and the server's
/// file version) and `data` (the bytes so far). It survives an interruption, so the next run can
/// continue.
///
/// - One process at a time: [`WorkDir::for_dest`] takes a lock on `lock` (waiting for another
///   planetore downloading to the same place) and holds it until the `WorkDir` is dropped, so
///   two runs never write to one `data`. Check again whether the result is there once it returns.
/// - Only its own files are touched: anything else in the directory, a `data` without a `state`
///   written by planetore, or a file the running command reads (an input) stops it.
pub struct WorkDir {
    dir: PathBuf,
    _lock: std::fs::File,
    /// `state` as this process last checked or wrote it (`None`: there was none): a `state`
    /// changed by something else meanwhile is neither replaced nor removed
    state_seen: std::sync::Mutex<Option<Vec<u8>>>,
    /// `data`: the file there when the directory was checked, or one this process makes. Only
    /// this file is written, removed or moved to the result
    part: std::sync::Mutex<crate::http::Part>,
}

const WORK_DATA: &str = "data";
const WORK_STATE: &str = "state";
/// `state` while it is written (renamed over it)
const WORK_STATE_NEW: &str = "state.new";
/// Always empty
const WORK_LOCK: &str = "lock";
/// First line of `state`
const STATE_MAGIC: &str = "planetore download 3";
/// First lines of `state` written by earlier planetore, whose `data` was not known to be of the
/// version (1) or of the place (2) its `state` gives: still known as planetore's, never continued
const OLD_STATE_MAGICS: [&str; 2] = ["planetore download 1", "planetore download 2"];

/// What a `state` planetore wrote says
#[derive(Debug, PartialEq)]
struct State {
    url_sha256: String,
    /// The version `data` is of, if it can be continued
    version: Option<crate::http::Expected>,
}

impl State {
    /// `None` unless the whole of `bytes` is a `state` planetore writes
    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let (magic, rest) = text.split_once('\n')?;
        let current = match magic {
            STATE_MAGIC => true,
            m if OLD_STATE_MAGICS.contains(&m) => false,
            _ => return None,
        };
        let (url, rest) = rest.split_once('\n')?;
        let url_sha256 = url.strip_prefix("url-sha256: ")?;
        if url_sha256.len() != 64
            || !url_sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
        let (resumable, version) = rest.split_once('\n').unwrap_or((rest, ""));
        let resumable = match resumable {
            "resumable: yes" => true,
            "resumable: no" => false,
            _ => return None,
        };
        let version = crate::http::Expected::parse(version)?;
        // What every planetore wrote with `resumable: yes`: the size and a validator (and, since
        // the place is recorded, the place). A state without them was cut short or written by
        // something else, whatever its version
        if resumable && (!version.can_resume() || current && version.location.is_none()) {
            return None;
        }
        // (planetore 1 also wrote what it knew of a version it could not continue)
        if current && !resumable && version != crate::http::Expected::default() {
            return None;
        }
        Some(State {
            url_sha256: url_sha256.to_string(),
            version: (resumable && current).then_some(version),
        })
    }

    /// The `state` of a download of `url` whose `data` is of `version` (`None`: it cannot be
    /// continued). The URL is kept as a hash: it may hold credentials (signed URLs).
    fn text(url: &str, version: Option<&crate::http::Expected>) -> String {
        format!(
            "{STATE_MAGIC}\nurl-sha256: {}\nresumable: {}\n{}",
            url_hash(url),
            if version.is_some() { "yes" } else { "no" },
            version
                .map(crate::http::Expected::lines)
                .unwrap_or_default()
        )
    }
}

fn url_hash(url: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The contents of `path`, `None` if there is no such file
fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Whether `file` (open) is still the file at `path` (not removed or replaced meanwhile)
fn is_same_file(file: &std::fs::File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (file.metadata(), std::fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        path.exists()
    }
}

impl WorkDir {
    /// The work directory for a download whose result is `dest`, locked for this process.
    pub fn for_dest(dest: &Path) -> Result<Self> {
        let name = dest
            .file_name()
            .with_context(|| format!("{} is not a file path", dest.display()))?;
        let parent = dest
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        let dir = parent.join(format!(".{}.download", name.to_string_lossy()));
        let lock = loop {
            match std::fs::symlink_metadata(&dir) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => bail!(
                    "{} is there and is not a directory; move it away to download {}",
                    dir.display(),
                    dest.display()
                ),
                Err(_) => match std::fs::create_dir(&dir) {
                    Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                        return Err(e).with_context(|| format!("create {}", dir.display()));
                    }
                    _ => {}
                },
            }
            let lock_path = dir.join(WORK_LOCK);
            if planetore_core::paths::protected_input_at(&lock_path).is_some() {
                bail!(
                    "{} is an input of this command; it cannot be used to download {}",
                    lock_path.display(),
                    dest.display()
                );
            }
            let opened = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(f) => Ok((f, true)),
                // A lock of another run, or something that is not one (a link, even to nothing,
                // or another kind of file): only a regular file is opened, the path itself
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::symlink_metadata(&lock_path) {
                        Ok(m) if !m.file_type().is_file() => bail!(
                            "{} is not a lock planetore made (it is a link or not a regular \
                             file); move it away or remove the directory",
                            lock_path.display()
                        ),
                        _ => {}
                    }
                    let mut o = std::fs::OpenOptions::new();
                    o.write(true);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::OpenOptionsExt;
                        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
                    }
                    o.open(&lock_path).map(|f| (f, false))
                }
                Err(e) => Err(e),
            };
            let (file, made) = match opened {
                Ok(f) => f,
                // Removed with its directory by the run that finished: start again
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        && std::fs::symlink_metadata(&lock_path).is_err() =>
                {
                    continue;
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!(
                            "open {} (is it a lock planetore made? move it away or remove the \
                             directory)",
                            lock_path.display()
                        )
                    });
                }
            };
            if !file.metadata().is_ok_and(|m| m.is_file()) {
                bail!(
                    "{} is not a lock planetore made (not a regular file); move it away or \
                     remove the directory",
                    lock_path.display()
                );
            }
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    log::info!(
                        "another planetore is downloading to {}; waiting for it",
                        dest.display()
                    );
                    file.lock()
                        .with_context(|| format!("lock {}", lock_path.display()))?;
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("lock {}", lock_path.display()));
                }
            }
            // The run before may have finished and removed it while this one waited
            if is_same_file(&file, &lock_path) {
                // planetore never writes to it
                if file.metadata().map(|m| m.len()).unwrap_or(1) != 0 {
                    bail!(
                        "{} was not made by planetore (it is not empty); move it away or remove \
                         the directory",
                        lock_path.display()
                    );
                }
                break (file, made);
            }
        };
        let (lock, made_lock) = lock;
        let work = Self {
            part: std::sync::Mutex::new(crate::http::Part::new(&dir.join(WORK_DATA))),
            dir,
            _lock: lock,
            state_seen: std::sync::Mutex::new(None),
        };
        if let Err(e) = work.check_contents() {
            // Leave the directory as it was found
            if made_lock {
                work.remove_lock();
            }
            return Err(e);
        }
        Ok(work)
    }

    /// Errors unless the directory holds only this download's files, none an input
    fn check_contents(&self) -> Result<()> {
        let dir = &self.dir;
        let entries = std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))?;
        for e in entries {
            let e = e?;
            let n = e.file_name();
            if ![WORK_DATA, WORK_STATE, WORK_STATE_NEW, WORK_LOCK].contains(&&*n.to_string_lossy())
                || !e.file_type()?.is_file()
            {
                bail!(
                    "{} has a file a download did not make ({}); move it away or remove the directory",
                    dir.display(),
                    e.path().display()
                );
            }
            if let Some(input) = planetore_core::paths::protected_input_at(&e.path()) {
                bail!(
                    "{} is an input of this command ({}); move it out of {} to download there",
                    e.path().display(),
                    input.display(),
                    dir.display()
                );
            }
        }
        // Only files planetore wrote whole are its own. Everything is checked before anything
        // is removed
        let state_bytes = read_if_there(&self.state())?;
        if let Some(b) = &state_bytes
            && State::parse(b).is_none()
        {
            bail!(
                "{} was not written by planetore; move it away or remove the directory",
                self.state().display()
            );
        }
        let new = self.dir.join(WORK_STATE_NEW);
        let new_bytes = read_if_there(&new)?;
        if let Some(b) = &new_bytes
            && State::parse(b).is_none()
        {
            bail!(
                "{} was not written by planetore; move it away or remove the directory",
                new.display()
            );
        }
        if self.data().symlink_metadata().is_ok() && state_bytes.is_none() {
            bail!(
                "{} is not a download planetore left (it has no state); move it away or remove \
                 the directory",
                self.data().display()
            );
        }
        // The data is this download's from here: held open, so that only this file is used
        *self.part() = crate::http::Part::at(&self.data())?;
        // Left by a run stopped while writing it (unchanged since it was read)
        if let Some(b) = new_bytes {
            remove_if_unchanged(&new, &b)?;
        }
        *self.seen() = state_bytes;
        Ok(())
    }

    fn part(&self) -> std::sync::MutexGuard<'_, crate::http::Part> {
        self.part.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Option<Vec<u8>>> {
        self.state_seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What `state` says (checked by [`WorkDir::check_contents`])
    fn read_state(&self) -> Option<State> {
        self.seen().as_deref().and_then(State::parse)
    }

    /// Errors unless `state` is as this process last saw it
    fn check_state_unchanged(&self) -> Result<()> {
        if read_if_there(&self.state())? != *self.seen() {
            bail!(
                "{} was changed by something else while downloading; it is left as it is",
                self.state().display()
            );
        }
        Ok(())
    }

    /// Replaces `state` whole, through a `state.new` this process creates (never one that is
    /// there), and only if `state` is as this process last saw it
    fn write_state(&self, url: &str, version: Option<&crate::http::Expected>) -> Result<()> {
        use std::io::Write;
        self.check_state_unchanged()?;
        let new = self.dir.join(WORK_STATE_NEW);
        let text = State::text(url, version);
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&new)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!(
                "{} appeared while downloading (planetore did not make it); it is left as it is",
                new.display()
            ),
            Err(e) => return Err(e).with_context(|| format!("create {}", new.display())),
        };
        let written = f
            .write_all(text.as_bytes())
            .and_then(|()| f.sync_all())
            .and_then(|()| std::fs::rename(&new, self.state()));
        if let Err(e) = written {
            let _ = remove_if_unchanged(&new, text.as_bytes());
            return Err(e).with_context(|| format!("write {}", self.state().display()));
        }
        *self.seen() = Some(text.into_bytes());
        Ok(())
    }

    /// Removes `state` if it is as this process last saw it
    fn remove_state(&self) {
        if let Some(b) = self.seen().as_deref() {
            let _ = remove_if_unchanged(&self.state(), b);
        }
    }

    /// The downloaded bytes (complete after [`WorkDir::fetch`])
    pub fn data(&self) -> PathBuf {
        self.dir.join(WORK_DATA)
    }

    fn state(&self) -> PathBuf {
        self.dir.join(WORK_STATE)
    }

    /// Downloads `url` into [`WorkDir::data`], continuing what an earlier run left if it is of the
    /// same URL and of the version the server has now (the version of the response that sent
    /// those bytes: strong ETag or Last-Modified, and size). Returns only once the file is
    /// complete (see [`crate::http::download`]). On failure the bytes are kept for the next run
    /// if they can be continued, else removed.
    pub fn fetch(&self, url: &str) -> Result<()> {
        let shown = crate::http::shown(url);
        let mut part = self.part();
        let head = crate::http::version(url);
        let have = part.len();
        let resume = self
            .read_state()
            .filter(|s| s.url_sha256 == url_hash(url))
            .and_then(|s| s.version)
            .filter(|v| have > 0 && head.as_ref() == Some(v));
        // Bytes that cannot be continued are removed on failure and on interruption
        let mut continuable = resume.is_some();
        let got = self.fetch_into(
            &mut part,
            url,
            head.as_ref(),
            resume.as_ref(),
            &mut continuable,
        );
        let Err(e) = got else {
            return Ok(());
        };
        if part.check().is_err() {
            // Something else is at `data` now: it is left as it is, and the state, which is
            // not of it, removed (the next run stops there instead of taking it as a download)
            self.remove_state();
            return Err(e.context(format!("download {shown}")));
        }
        if continuable && part.len() > 0 {
            return Err(e.context(format!(
                "download {shown}; the part already downloaded is kept in {} and the next \
                 --download continues from it",
                self.dir.display()
            )));
        }
        let _ = part.remove();
        self.remove_state();
        Err(e.context(format!("download {shown}")))
    }

    fn fetch_into(
        &self,
        part: &mut crate::http::Part,
        url: &str,
        head: Option<&crate::http::Expected>,
        resume: Option<&crate::http::Expected>,
        continuable: &mut bool,
    ) -> Result<()> {
        let shown = crate::http::shown(url);
        let have = part.len();
        if resume.is_none() {
            // Written before any data, so the data is always known to be a download's
            self.write_state(url, None)?;
            part.create()?;
            log::info!("downloading {shown}");
        } else {
            log::info!(
                "continuing the download of {shown} from {:.1} MiB",
                have as f64 / (1 << 20) as f64
            );
            // Complete already (stopped before it was moved into place)
            if resume.and_then(|v| v.len) == Some(have) {
                return part.check();
            }
        }
        let t = std::time::Instant::now();
        let (path, id) = (part.path().to_path_buf(), part.id());
        let mut cleanup = None;
        let mut record = |v: Option<&crate::http::Expected>| {
            self.write_state(url, v)?;
            *continuable = v.is_some();
            cleanup = v.is_none().then(|| removal_on_signal(&path, id));
            Ok(())
        };
        crate::http::download(url, part, head, resume, &mut record)?;
        drop(cleanup);
        // Still this download's file (the result is only ever made from it)
        part.check()?;
        log::info!(
            "downloaded {:.1} MiB in {:.1}s",
            part.len() as f64 / (1 << 20) as f64,
            t.elapsed().as_secs_f64()
        );
        Ok(())
    }

    /// Moves the downloaded file to `dest`, which must not exist (a download only makes a file
    /// that is not there; it is usually a source of the command, so it is not checked against
    /// the inputs). Only this download's file is moved, whole: if something else is at `data`
    /// now, it is left there and the state removed.
    pub fn commit_to(&self, dest: &Path) -> Result<()> {
        if dest.symlink_metadata().is_ok() {
            bail!(
                "{} appeared while downloading; remove it or give another path",
                dest.display()
            );
        }
        let mut part = self.part();
        let len = part.len();
        let moved = part.rename_to(dest, len);
        if moved.is_err() && part.check().is_err() {
            self.remove_state();
        }
        moved
    }

    /// [`WorkDir::fetch`], removing the directory when it failed with nothing to continue
    pub fn fetch_or_clean(self, url: &str) -> Result<Self> {
        match self.fetch(url) {
            Ok(()) => Ok(self),
            Err(e) => {
                let made = self.part().exists();
                if !made {
                    self.remove();
                }
                Err(e)
            }
        }
    }

    /// Removes the download's own files and the directory (if nothing else is in it), then
    /// releases the lock
    pub fn remove(self) {
        let _ = self.part().remove();
        // Only a `state` as this process left it; a `state.new` is never this process's here
        self.remove_state();
        self.remove_lock();
        let _ = std::fs::remove_dir(&self.dir);
    }

    /// Removes the lock file if it is the one this process holds, still empty
    fn remove_lock(&self) {
        let lock = self.dir.join(WORK_LOCK);
        if is_same_file(&self._lock, &lock) && self._lock.metadata().is_ok_and(|m| m.len() == 0) {
            let _ = std::fs::remove_file(&lock);
        }
    }
}

/// Removes the file `id` at `path` if the process is stopped by a signal (and it is still there)
fn removal_on_signal(
    path: &Path,
    id: Option<crate::http::FileId>,
) -> Option<planetore_core::cleanup::RegisteredAction> {
    let (path, id) = (path.to_path_buf(), id?);
    Some(planetore_core::cleanup::RegisteredAction::new(move || {
        crate::http::remove_if_same(&path, id)
            .ok()
            .filter(|&removed| removed)
            .map(|_| format!("removed {}", path.display()))
    }))
}

/// Removes `p` if it still holds `contents` (not replaced by something else since)
fn remove_if_unchanged(p: &Path, contents: &[u8]) -> Result<()> {
    if read_if_there(p)?.as_deref() == Some(contents) {
        remove_if_there(p)?;
    }
    Ok(())
}

fn remove_if_there(p: &Path) -> Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove {}", p.display()))
        }
        _ => Ok(()),
    }
}

/// Downloads `url` to `dest` (for temporary files; nothing is left on failure): into a new
/// temporary file next to `dest`, renamed when complete
pub fn fetch(url: &str, dest: &Path) -> Result<()> {
    planetore_core::output::create_parent_dir(dest)?;
    let (file, tmp) = planetore_core::paths::Temp::file_beside(dest)?;
    let shown = crate::http::shown(url);
    log::info!("downloading {shown} to {}", dest.display());
    let mut part = crate::http::Part::of(tmp.path(), file);
    crate::http::download(url, &mut part, None, None, &mut |_| Ok(()))
        .with_context(|| format!("download {shown}"))?;
    tmp.persist(dest)
}

/// Downloads `url` to `dest` (`build --download`) through a [`WorkDir`], so that an interrupted
/// download (dropped connection, Ctrl-C) is continued next time if the server's file is unchanged
/// (a planet PBF is over 80 GB). `dest` appears only when complete.
pub fn fetch_resumable(url: &str, dest: &Path) -> Result<()> {
    let work = WorkDir::for_dest(dest)?;
    if dest.exists() {
        // Downloaded by another run while this one waited
        log::info!(
            "{} is there now (downloaded by another run)",
            dest.display()
        );
        work.remove();
        return Ok(());
    }
    let work = work.fetch_or_clean(url)?;
    work.commit_to(dest)?;
    work.remove();
    log::info!(
        "downloaded {} to {}",
        crate::http::shown(url),
        dest.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(dir: &Path, source: &str) -> Schema {
        let yaml = format!(
            "name: t\nsources:\n  s: {source}\nlayers:\n  - id: a\n    features:\n      - {{source: s, geometry: point}}\n"
        );
        Schema::from_yaml(&yaml, dir).unwrap()
    }

    #[test]
    fn needs_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let s = schema(
            dir.path(),
            "{path: x.geojson, url: \"https://example.com/x.geojson\"}",
        );
        let e = missing_sources(&s, false).unwrap_err().to_string();
        assert!(e.contains("--download"), "{e}");
        // optional sources do not fail
        let s = schema(
            dir.path(),
            "{path: x.geojson, optional: true, url: \"https://example.com/x.geojson\"}",
        );
        missing_sources(&s, false).unwrap();
        // Existing files are not downloaded
        std::fs::write(dir.path().join("x.geojson"), "{}").unwrap();
        let s = schema(
            dir.path(),
            "{path: x.geojson, url: \"https://example.com/x.geojson\"}",
        );
        missing_sources(&s, true).unwrap();
    }

    #[test]
    fn zip_urls() {
        let dir = tempfile::tempdir().unwrap();
        let ne = "{path: ne/*.shp, url: [\"https://e.com/a/ne_10m_lakes.zip\", \"https://e.com/b/ne_50m_ocean.zip\"]}";
        let s = schema(dir.path(), ne);
        let todo = missing_urls("s", &s.sources["s"]).unwrap();
        let expect: Vec<PathBuf> = todo
            .iter()
            .map(|(_, f)| match f {
                Fetch::Unzip { expect, .. } => expect.clone(),
                Fetch::File => panic!("not a zip"),
            })
            .collect();
        assert_eq!(
            expect,
            [
                dir.path().join("ne/ne_10m_lakes.shp"),
                dir.path().join("ne/ne_50m_ocean.shp")
            ]
        );
        // Extracted files are not downloaded
        std::fs::create_dir_all(dir.path().join("ne")).unwrap();
        std::fs::write(dir.path().join("ne/ne_10m_lakes.shp"), "").unwrap();
        assert_eq!(missing_urls("s", &s.sources["s"]).unwrap().len(), 1);
        let e = missing_sources(&s, false).unwrap_err().to_string();
        assert!(e.contains("ne_50m_ocean.zip"), "{e}");
        // Pattern paths cannot have a non-zip URL, nor can patterns without an extension
        let s = schema(dir.path(), "{path: ne/*.shp, url: \"https://e.com/x.shp\"}");
        assert!(missing_urls("s", &s.sources["s"]).is_err());
        let s = schema(dir.path(), "{path: ne/*, url: \"https://e.com/x.zip\"}");
        assert!(missing_urls("s", &s.sources["s"]).is_err());
        // zip for a single file: extracted; with a zip path it is kept as a zip
        let s = schema(
            dir.path(),
            "{path: w/water.shp, url: \"https://e.com/w.zip?x=1\"}",
        );
        assert!(matches!(
            missing_urls("s", &s.sources["s"]).unwrap()[..],
            [(_, Fetch::Unzip { .. })]
        ));
        let s = schema(
            dir.path(),
            "{path: w/water.zip, url: \"https://e.com/w.zip\"}",
        );
        assert!(matches!(
            missing_urls("s", &s.sources["s"]).unwrap()[..],
            [(_, Fetch::File)]
        ));
        // A single file cannot have a list of URLs
        let s = schema(
            dir.path(),
            "{path: w/water.shp, url: [\"https://e.com/a.zip\", \"https://e.com/b.zip\"]}",
        );
        assert!(missing_urls("s", &s.sources["s"]).is_err());
    }

    #[test]
    fn geofabrik_areas() {
        let index = r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"id":"japan","name":"Japan","urls":{"pbf":"https://download.geofabrik.de/asia/japan-latest.osm.pbf"}}},
            {"type":"Feature","properties":{"id":"hokkaido","parent":"japan","name":"Hokkaidō","urls":{"pbf":"https://download.geofabrik.de/asia/japan/hokkaido-latest.osm.pbf"}}},
            {"type":"Feature","properties":{"id":"us/georgia","parent":"us","name":"Georgia","urls":{"pbf":"https://download.geofabrik.de/north-america/us/georgia-latest.osm.pbf"}}},
            {"type":"Feature","properties":{"id":"georgia","parent":"asia","name":"Georgia","urls":{"pbf":"https://download.geofabrik.de/asia/georgia-latest.osm.pbf"}}}
        ]}"#;
        assert!(
            area_url_in(index, "hokkaido")
                .unwrap()
                .ends_with("/japan/hokkaido-latest.osm.pbf")
        );
        assert!(
            area_url_in(index, "Japan")
                .unwrap()
                .ends_with("/asia/japan-latest.osm.pbf")
        );
        // ID matches win over name matches
        assert!(
            area_url_in(index, "georgia")
                .unwrap()
                .contains("/asia/georgia")
        );
        assert!(
            area_url_in(index, "us/georgia")
                .unwrap()
                .contains("/us/georgia")
        );
        let e = area_url_in(index, "hokkai").unwrap_err().to_string();
        assert!(e.contains("similar: hokkaido"), "{e}");
        assert_eq!(area_url("planet").unwrap(), PLANET_URL);
    }

    #[test]
    fn area_replaces_the_osm_source() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("data")).unwrap();
        // Not downloaded if already there
        std::fs::write(dir.path().join("data/monaco-latest.osm.pbf"), "").unwrap();
        let mut s = schema(
            dir.path(),
            "{type: osm, path: data/hokkaido-latest.osm.pbf, url: \"https://e.com/h.pbf\"}",
        );
        apply_area(&mut s, "monaco", &[], true).unwrap();
        assert_eq!(
            s.sources["s"].path,
            dir.path().join("data/monaco-latest.osm.pbf")
        );
        assert!(s.sources["s"].url.is_none());
        let mut s = schema(dir.path(), "{type: osm, path: data/x.osm.pbf}");
        assert!(apply_area(&mut s, "monaco", &["s=other.pbf".into()], true).is_err());
        let mut s = schema(dir.path(), "{path: x.geojson}");
        assert!(apply_area(&mut s, "monaco", &[], true).is_err());
    }

    #[test]
    fn url_file_names() {
        assert_eq!(
            url_file_name("https://example.com/data/parks.geojson?x=1#a"),
            "parks.geojson"
        );
        assert_eq!(
            url_file_name("https://example.com/api/query?f=geojson"),
            "query"
        );
        assert_eq!(url_file_name("https://example.com/"), "download");
        assert_eq!(url_file_name("https://example.com"), "download");
        assert_eq!(url_file_name("https://example.com/a/.."), "download");
    }

    /// HTTP server on 127.0.0.1 that returns `body` once; returns its URL
    fn serve_once(body: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        format!("http://127.0.0.1:{port}/api/query?f=geojson")
    }

    #[test]
    fn url_sources_are_fetched_to_a_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmp");
        // Not a URL: nothing to do
        let mut s = schema(dir.path(), "{path: x.geojson}");
        assert!(url_sources(&mut s, &tmp).unwrap().is_none());
        // Same as build --source s=URL (the path holds a URL)
        let url = serve_once(r#"{"type":"FeatureCollection","features":[]}"#);
        s.sources.get_mut("s").unwrap().path = PathBuf::from(&url);
        let downloads = url_sources(&mut s, &tmp).unwrap().unwrap();
        let path = s.sources["s"].path.clone();
        // A response without an extension gets one from its content
        assert_eq!(path.file_name().unwrap(), "query.geojson");
        assert!(path.starts_with(&tmp));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("FeatureCollection")
        );
        drop(downloads);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
    }

    #[test]
    fn rejects_bad_urls_and_globs() {
        let dir = tempfile::tempdir().unwrap();
        let s = schema(
            dir.path(),
            "{path: x.geojson, url: \"ftp://example.com/x\"}",
        );
        assert!(missing_sources(&s, true).is_err());
        let s = schema(
            dir.path(),
            "{path: \"d/*.shp\", url: \"https://example.com/x.shp\"}",
        );
        let e = missing_sources(&s, true).unwrap_err().to_string();
        assert!(e.contains("wildcards"), "{e}");
    }

    /// URL of `file` served by a local HTTP server
    fn served(file: &Path) -> String {
        let base = crate::http::test_server::serve_dir(file.parent().unwrap().to_path_buf());
        format!("{base}/{}", file.file_name().unwrap().to_string_lossy())
    }

    #[test]
    fn fetches_and_unzips() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("w.zip");
        {
            use std::io::Write;
            let mut z = zip::ZipWriter::new(std::fs::File::create(&src).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("w/water.shp", o).unwrap();
            z.write_all(b"shp").unwrap();
            z.start_file("w/water.dbf", o).unwrap();
            z.write_all(b"dbf").unwrap();
            z.finish().unwrap();
        }
        let expect = dir.path().join("data/w/water.shp");
        fetch_and_unzip(&served(&src), &dir.path().join("data/w"), &expect).unwrap();
        assert_eq!(std::fs::read(&expect).unwrap(), b"shp");
        // Nothing else is left: the zip was never put next to the data
        let mut names: Vec<_> = std::fs::read_dir(dir.path().join("data/w"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["water.dbf", "water.shp"]);
        // A file of the URL's name next to the data is not touched, and a file the zip would
        // replace stops the extraction
        let mine = dir.path().join("data/w/w.zip");
        std::fs::write(&mine, "mine").unwrap();
        std::fs::remove_file(&expect).unwrap();
        let dbf = dir.path().join("data/w/water.dbf");
        std::fs::write(&dbf, "mine").unwrap();
        let e = format!(
            "{:#}",
            fetch_and_unzip(&served(&src), &dir.path().join("data/w"), &expect).unwrap_err()
        );
        assert!(e.contains("already there"), "{e}");
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
        assert_eq!(std::fs::read(&dbf).unwrap(), b"mine");
        assert!(!expect.exists());
    }

    #[test]
    fn fetches_urls() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.txt");
        std::fs::write(&src, "hello").unwrap();
        let dest = dir.path().join("sub/dest.txt");
        fetch(&served(&src), &dest).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello");
        assert_eq!(
            std::fs::read_dir(dir.path().join("sub")).unwrap().count(),
            1
        );
        // Nothing is left on failure
        let missing = dir.path().join("sub/missing.txt");
        let e = format!(
            "{:#}",
            fetch(&served(&dir.path().join("nope")), &missing).unwrap_err()
        );
        assert!(e.contains("HTTP 404"), "{e}");
        assert!(!missing.exists());
        assert_eq!(
            std::fs::read_dir(dir.path().join("sub")).unwrap().count(),
            1
        );
    }

    #[test]
    fn continues_a_cut_short_download() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let url = served(&src);
        let dest = dir.path().join("out/big.bin");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let version = crate::http::version(&url).expect("the test server gives an ETag");
        assert_eq!(version.len, Some(300_000));
        assert!(version.can_resume());
        let work = |dest: &Path| {
            let w = WorkDir::for_dest(dest).unwrap();
            (w.data(), w.state())
        };
        let (data_file, state_file) = work(&dest);
        let state = State::text(&url, Some(&version));
        assert!(!state.contains(&url), "the URL is kept as a hash");
        assert_eq!(
            State::parse(state.as_bytes()),
            Some(State {
                url_sha256: url_hash(&url),
                version: Some(version.clone())
            })
        );
        let only_dest = || {
            let names: Vec<_> = std::fs::read_dir(dir.path().join("out"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(names, ["big.bin"]);
        };

        // Interrupted after the first half: resume (the first half is not rewritten, so a marker
        // in it survives)
        let mut head = data[..100_000].to_vec();
        head[0] = 0xEE;
        std::fs::write(&data_file, &head).unwrap();
        std::fs::write(&state_file, &state).unwrap();
        fetch_resumable(&url, &dest).unwrap();
        let got = std::fs::read(&dest).unwrap();
        assert_eq!(got.len(), data.len());
        assert_eq!(got[0], 0xEE);
        assert_eq!(&got[1..], &data[1..]);
        only_dest();

        // Start over if the server's file changed, the bytes are of another URL, cannot be
        // continued, or are of an older planetore (whose state gave HEAD's version, not
        // necessarily the bytes')
        let old = crate::http::Expected {
            etag: Some("\"old\"".into()),
            len: Some(300_000),
            ..version.clone()
        };
        for state in [
            State::text(&url, Some(&old)),
            State::text("http://other.example/big.bin", Some(&version)),
            State::text(&url, None),
            State::text(&url, Some(&version)).replace(STATE_MAGIC, OLD_STATE_MAGICS[0]),
            State::text(&url, Some(&version)).replace(STATE_MAGIC, OLD_STATE_MAGICS[1]),
        ] {
            std::fs::remove_file(&dest).unwrap();
            let (data_file, state_file) = work(&dest);
            std::fs::write(&data_file, &head).unwrap();
            std::fs::write(&state_file, &state).unwrap();
            fetch_resumable(&url, &dest).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), data, "{state:?}");
            only_dest();
        }

        // Files nothing says planetore wrote (data without a state; a state, or the state being
        // written, of another program, unreadable as text, or right only in its first line; a lock
        // that is not empty): kept, and the download stops
        let ours = State::text(&url, Some(&version));
        let other = format!("url: {url}");
        let half = format!("{STATE_MAGIC}\nnot a state");
        /// (file, a state beside it, the file's contents, why the download stops)
        type Case<'a> = (&'a str, Option<&'a [u8]>, &'a [u8], &'a str);
        let cases: [Case; 8] = [
            ("data", None, &head, "not a download planetore left"),
            (
                "data",
                Some(other.as_bytes()),
                &head,
                "not written by planetore",
            ),
            (
                "data",
                Some(half.as_bytes()),
                &head,
                "not written by planetore",
            ),
            ("state", None, half.as_bytes(), "not written by planetore"),
            (
                "state",
                None,
                b"\xff\x00my-file",
                "not written by planetore",
            ),
            (
                "state.new",
                Some(ours.as_bytes()),
                b"my-file",
                "not written by planetore",
            ),
            ("lock", None, b"my-file", "not made by planetore"),
            (
                "lock",
                Some(ours.as_bytes()),
                b"[\"1490\"]",
                "not made by planetore",
            ),
        ];
        for (name, state, contents, why) in cases {
            std::fs::remove_file(&dest).unwrap();
            let work_dir = dest.with_file_name(".big.bin.download");
            std::fs::create_dir_all(&work_dir).unwrap();
            let file = work_dir.join(name);
            std::fs::write(&file, contents).unwrap();
            if let Some(s) = state {
                std::fs::write(work_dir.join("state"), s).unwrap();
            }
            let e = format!("{:#}", fetch_resumable(&url, &dest).unwrap_err());
            assert!(e.contains(why), "{name}: {e}");
            assert_eq!(std::fs::read(&file).unwrap(), contents, "{name}");
            if let Some(s) = state {
                assert_eq!(std::fs::read(work_dir.join("state")).unwrap(), s, "{name}");
            }
            assert!(!dest.exists());
            std::fs::remove_dir_all(&work_dir).unwrap();
            std::fs::write(&dest, "x").unwrap();
        }
        // A state left half way through being replaced: planetore's, removed
        std::fs::remove_file(&dest).unwrap();
        let (_, state_file) = work(&dest);
        std::fs::write(state_file.with_file_name("state.new"), &ours).unwrap();
        fetch_resumable(&url, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        only_dest();

        // ... but only once everything else is known to be planetore's (here `data` has no
        // state: nothing is removed)
        std::fs::remove_file(&dest).unwrap();
        let (data_file, state_file) = work(&dest);
        let new = state_file.with_file_name("state.new");
        std::fs::write(&new, &ours).unwrap();
        std::fs::write(&data_file, &head).unwrap();
        let e = format!("{:#}", fetch_resumable(&url, &dest).unwrap_err());
        assert!(e.contains("not a download planetore left"), "{e}");
        assert_eq!(std::fs::read(&new).unwrap(), ours.as_bytes());
        assert_eq!(std::fs::read(&data_file).unwrap(), head);
        std::fs::remove_dir_all(data_file.parent().unwrap()).unwrap();

        // Files put there by something else while downloading: a `state.new` is never written
        // over, a changed `state` is neither replaced nor removed
        let w = WorkDir::for_dest(&dest).unwrap();
        let (new, state_file) = (w.dir.join(WORK_STATE_NEW), w.state());
        std::fs::write(&new, "theirs").unwrap();
        let e = format!("{:#}", w.write_state(&url, None).unwrap_err());
        assert!(e.contains("appeared while downloading"), "{e}");
        assert_eq!(std::fs::read(&new).unwrap(), b"theirs");
        std::fs::remove_file(&new).unwrap();
        w.write_state(&url, None).unwrap();
        std::fs::write(&state_file, "theirs").unwrap();
        let e = format!("{:#}", w.write_state(&url, Some(&version)).unwrap_err());
        assert!(e.contains("changed by something else"), "{e}");
        w.remove();
        assert_eq!(std::fs::read(&state_file).unwrap(), b"theirs");
        std::fs::remove_dir_all(state_file.parent().unwrap()).unwrap();
        std::fs::write(&dest, "x").unwrap();

        // A work directory with someone else's file is left alone
        std::fs::remove_file(&dest).unwrap();
        let (data_file, _) = work(&dest);
        let theirs = data_file.with_file_name("notes.txt");
        std::fs::write(&theirs, "keep").unwrap();
        let e = format!("{:#}", fetch_resumable(&url, &dest).unwrap_err());
        assert!(e.contains("did not make"), "{e}");
        assert_eq!(std::fs::read(&theirs).unwrap(), b"keep");
        assert!(!dest.exists());
        std::fs::remove_file(&theirs).unwrap();

        // The result is never put over a file that appeared meanwhile
        let w = WorkDir::for_dest(&dest).unwrap();
        w.fetch(&url).unwrap();
        std::fs::write(&dest, "theirs").unwrap();
        assert!(w.commit_to(&dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs");
        w.remove();

        // On failure nothing is kept when the server has no such file
        let gone = dir.path().join("gone.bin");
        std::fs::write(&gone, &data).unwrap();
        let gone_url = served(&gone);
        let dest2 = dir.path().join("out/gone.bin");
        std::fs::remove_file(&gone).unwrap();
        let e = format!("{:#}", fetch_resumable(&gone_url, &dest2).unwrap_err());
        assert!(e.contains("HTTP 404"), "{e}");
        assert!(!dir.path().join("out/.gone.bin.download").exists());

        // An input of the command inside the work directory is never removed or written
        let (data_file, state_file) = work(&dest2);
        std::fs::write(&data_file, "an input").unwrap();
        std::fs::write(&state_file, State::text(&url, Some(&version))).unwrap();
        planetore_core::paths::protect([data_file.as_path()]);
        let e = format!("{:#}", fetch_resumable(&url, &dest2).unwrap_err());
        assert!(e.contains("is an input"), "{e}");
        assert_eq!(std::fs::read(&data_file).unwrap(), b"an input");
    }

    /// What a state must have: a state cut short (or with more than planetore writes) is not
    /// planetore's, whatever its version; a whole one of an earlier planetore is, but its data is
    /// not continued
    #[test]
    fn states_are_read_whole() {
        let url_line = format!("url-sha256: {}", "ab".repeat(32));
        let place = format!("location-sha256: {}", "cd".repeat(32));
        let tag = "content-length: 297\netag: \"a\"";
        for (magic, text, ok) in [
            (
                "planetore download 1",
                "resumable: yes\n".to_string(),
                false,
            ),
            (
                "planetore download 2",
                "resumable: yes\n".to_string(),
                false,
            ),
            (
                "planetore download 2",
                "resumable: yes\ncontent-length: 297".into(),
                false,
            ),
            (
                "planetore download 2",
                "resumable: yes\netag: \"a\"".into(),
                false,
            ),
            (
                "planetore download 1",
                format!("resumable: yes\n{tag}"),
                true,
            ),
            (
                "planetore download 2",
                format!("resumable: yes\n{tag}"),
                true,
            ),
            (
                "planetore download 1",
                "resumable: no\ncontent-length: 297".into(),
                true,
            ),
            ("planetore download 2", "resumable: no\n".into(), true),
            (STATE_MAGIC, format!("resumable: yes\n{tag}\n"), false),
            (STATE_MAGIC, format!("resumable: yes\n{tag}\n{place}"), true),
            (
                STATE_MAGIC,
                format!("resumable: yes\netag: \"a\"\n{place}"),
                false,
            ),
            (STATE_MAGIC, "resumable: no\n".into(), true),
            (
                STATE_MAGIC,
                "resumable: no\ncontent-length: 297".into(),
                false,
            ),
            (STATE_MAGIC, "resumable: maybe\n".into(), false),
        ] {
            let state = format!("{magic}\n{url_line}\n{text}");
            let parsed = State::parse(state.as_bytes());
            assert_eq!(parsed.is_some(), ok, "{state:?}");
            if let Some(p) = parsed {
                // Only a current state's data is continued
                assert_eq!(
                    p.version.is_some(),
                    magic == STATE_MAGIC && text.starts_with("resumable: yes"),
                    "{state:?}"
                );
            }
        }
    }

    /// Only the data file this download found or made is written, removed or moved to the
    /// result: a file put at its path by something else (before, during or after the transfer)
    /// is left as it is and stops the download, and the state is no longer said to be of it
    #[cfg(unix)]
    #[test]
    fn data_put_there_by_others_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.bin");
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let url = served(&src);
        let dest = dir.path().join("out/big.bin");
        let theirs = b"a file of someone else";
        let put = |at: &Path| {
            let note = dir.path().join("note");
            std::fs::write(&note, theirs).unwrap();
            std::fs::rename(&note, at).unwrap();
        };
        let left_alone = |w: WorkDir| {
            let (data_file, state_file) = (w.data(), w.state());
            drop(w);
            assert_eq!(std::fs::read(&data_file).unwrap(), theirs);
            assert!(!state_file.exists());
            assert!(!dest.exists());
            // The next run stops at it instead of taking it for a download
            let e = format!("{:#}", fetch_resumable(&url, &dest).unwrap_err());
            assert!(e.contains("not a download planetore left"), "{e}");
            assert_eq!(std::fs::read(&data_file).unwrap(), theirs);
            std::fs::remove_dir_all(data_file.parent().unwrap()).unwrap();
        };

        // Appeared after the directory was checked (where there was none)
        let w = WorkDir::for_dest(&dest).unwrap();
        put(&w.data());
        let e = format!("{:#}", w.fetch(&url).unwrap_err());
        assert!(e.contains("appeared while downloading"), "{e}");
        left_alone(w);

        // Put over the bytes of an earlier run (to be continued, or started over)
        let state_of = |v: Option<&crate::http::Expected>| State::text(&url, v);
        let version = crate::http::version(&url).unwrap();
        for state in [state_of(Some(&version)), state_of(None)] {
            let w = WorkDir::for_dest(&dest).unwrap();
            drop(w);
            let work_dir = dest.with_file_name(".big.bin.download");
            std::fs::write(work_dir.join("data"), &data[..1000]).unwrap();
            std::fs::write(work_dir.join("state"), &state).unwrap();
            let w = WorkDir::for_dest(&dest).unwrap();
            put(&w.data());
            let e = format!("{:#}", w.fetch(&url).unwrap_err());
            assert!(e.contains("replaced or removed"), "{e}");
            left_alone(w);
        }

        // Replaced once complete: not moved to the result (also of the same size)
        for other in [theirs.to_vec(), vec![b'x'; data.len()]] {
            let w = WorkDir::for_dest(&dest).unwrap();
            w.fetch(&url).unwrap();
            let note = dir.path().join("note");
            std::fs::write(&note, &other).unwrap();
            std::fs::rename(&note, w.data()).unwrap();
            let e = format!("{:#}", w.commit_to(&dest).unwrap_err());
            assert!(e.contains("replaced or removed"), "{e}");
            assert!(!dest.exists());
            assert!(!w.state().exists());
            assert_eq!(std::fs::read(w.data()).unwrap(), other);
            // Not removed with the download's own files either
            let data_file = w.data();
            w.remove();
            assert_eq!(std::fs::read(&data_file).unwrap(), other);
            std::fs::remove_dir_all(data_file.parent().unwrap()).unwrap();
        }

        // Replaced during the transfer: the download fails (also for a dictionary or a zip, read
        // from `data` without being moved)
        {
            use std::io::{BufRead, BufReader, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let paused = format!("http://{}/big.bin", listener.local_addr().unwrap());
            let (sent, wait_sent) = std::sync::mpsc::channel();
            let (go, wait_go) = std::sync::mpsc::channel::<()>();
            let body = data.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut r = BufReader::new(stream.try_clone().unwrap());
                    let mut get = false;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                        get |= line.starts_with("GET");
                    }
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"p\"\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    if get {
                        let _ = stream.write_all(&body[..1000]);
                        let _ = stream.flush();
                        let _ = sent.send(());
                        let _ = wait_go.recv();
                        let _ = stream.write_all(&body[1000..]);
                    }
                }
            });
            let w = WorkDir::for_dest(&dest).unwrap();
            let e = std::thread::scope(|scope| {
                let fetching = scope.spawn(|| w.fetch(&paused));
                wait_sent.recv().unwrap();
                // Once the first bytes are written
                let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while std::fs::metadata(w.data()).map_or(0, |m| m.len()) < 1000 {
                    assert!(std::time::Instant::now() < until, "nothing written");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                put(&w.data());
                go.send(()).unwrap();
                format!("{:#}", fetching.join().unwrap().unwrap_err())
            });
            assert!(e.contains("replaced or removed"), "{e}");
            left_alone(w);
        }

        // A stop by a signal removes the file only if it is still the download's
        let file = dir.path().join("part");
        std::fs::write(&file, "x").unwrap();
        let id = crate::http::FileId::at(&file).unwrap();
        put(&file);
        assert!(!crate::http::remove_if_same(&file, id.unwrap()).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), theirs);
        let id = crate::http::FileId::at(&file).unwrap().unwrap();
        assert!(crate::http::remove_if_same(&file, id).unwrap());

        // Nothing replaced: the download is moved whole
        fetch_resumable(&url, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), data);
    }

    /// A `lock` that is a link (even to nothing) or not a regular file stops the download at
    /// once, and is left as it is
    #[cfg(unix)]
    #[test]
    fn locks_are_only_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.bin");
        let work_dir = dir.path().join(".out.bin.download");
        std::fs::create_dir(&work_dir).unwrap();
        let lock = work_dir.join("lock");
        let target = dir.path().join("elsewhere");
        for (case, make) in [
            ("dangling link", 0),
            ("link to a file", 1),
            ("directory", 2),
        ] {
            match make {
                0 => std::os::unix::fs::symlink(&target, &lock).unwrap(),
                1 => {
                    std::fs::write(&target, "").unwrap();
                    std::os::unix::fs::symlink(&target, &lock).unwrap();
                }
                _ => std::fs::create_dir(&lock).unwrap(),
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let d = dest.clone();
            std::thread::spawn(move || {
                let _ = tx.send(
                    WorkDir::for_dest(&d)
                        .map(drop)
                        .map_err(|e| format!("{e:#}")),
                );
            });
            let got = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("{case}: still waiting"));
            let e = got.unwrap_err();
            assert!(e.contains("not a lock planetore made"), "{case}: {e}");
            let m = std::fs::symlink_metadata(&lock).unwrap();
            assert_eq!(m.is_symlink(), make < 2, "{case}");
            if make == 0 {
                assert!(!target.exists());
            }
            if make == 2 {
                std::fs::remove_dir(&lock).unwrap();
            } else {
                std::fs::remove_file(&lock).unwrap();
            }
            let _ = std::fs::remove_file(&target);
        }
    }

    #[test]
    fn one_download_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let served = tempfile::tempdir().unwrap();
        std::fs::write(served.path().join("out.bin"), "done").unwrap();
        let url = format!(
            "{}/out.bin",
            crate::http::test_server::serve_dir(served.path().to_path_buf())
        );
        let dest = dir.path().join("out.bin");
        let first = WorkDir::for_dest(&dest).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let d = dest.clone();
        let waiter = std::thread::spawn(move || {
            let w = WorkDir::for_dest(&d).unwrap();
            tx.send(d.exists()).unwrap();
            w.remove();
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(rx.try_recv().is_err(), "the second waits for the first");
        first.fetch(&url).unwrap();
        first.commit_to(&dest).unwrap();
        first.remove();
        // It then sees the result
        assert!(rx.recv().unwrap());
        waiter.join().unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A zip with `files` at `src` and a dictionary entry pointing at it (served over HTTP)
    fn dictionary_zip(src: &Path, files: &[(&str, &str)], layout: Layout) -> Dictionary {
        use sha2::Digest;
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(src).unwrap());
        for (name, body) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        let sha: String = sha2::Sha256::digest(std::fs::read(src).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let leak = |s: String| &*Box::leak(s.into_boxed_str());
        Dictionary {
            name: "test",
            engine: "sudachi",
            version: "1",
            license: "MIT",
            url: leak(served(src)),
            sha256: leak(sha),
            size: 1,
            layout,
        }
    }

    #[test]
    fn installs_dictionaries() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        // A wheel: one file, plus its licenses next to it
        let d = dictionary_zip(
            &src_dir.path().join("d.whl"),
            &[
                ("pkg/resources/system.dic", "DIC"),
                ("pkg-1.dist-info/licenses/LICENSE", "L"),
                ("pkg-1.dist-info/METADATA", "M"),
            ],
            Layout::File {
                member: "pkg/resources/system.dic",
                licenses: "pkg-1.dist-info/licenses",
            },
        );
        let dic = dir.path().join("sudachi/system.dic");
        // A file of the user's next to the dictionary is left alone
        std::fs::create_dir(dir.path().join("sudachi")).unwrap();
        std::fs::write(dir.path().join("sudachi/LICENSE"), "MINE").unwrap();
        // A file in the download directory that the download did not make: stop, keep it
        let stage = dir.path().join("sudachi/.test.zip.download");
        std::fs::create_dir(&stage).unwrap();
        std::fs::write(stage.join("user-file.txt"), "U").unwrap();
        let e = format!("{:#}", install_dictionary(&d, &dic).unwrap_err());
        assert!(e.contains("did not make"), "{e}");
        assert_eq!(
            std::fs::read_to_string(stage.join("user-file.txt")).unwrap(),
            "U"
        );
        assert!(!dic.exists());
        std::fs::remove_file(stage.join("user-file.txt")).unwrap();
        install_dictionary(&d, &dic).unwrap();
        // The download directory is gone once done (it held only the download)
        assert!(!stage.exists());
        assert_eq!(std::fs::read_to_string(&dic).unwrap(), "DIC");
        let list = |p: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            list(&dir.path().join("sudachi")),
            ["LICENSE", "system.dic", "test-licenses"]
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sudachi/LICENSE")).unwrap(),
            "MINE"
        );
        let lic = dir.path().join("sudachi/test-licenses");
        assert_eq!(std::fs::read_to_string(lic.join("LICENSE")).unwrap(), "L");
        // Installing again over the licenses of an earlier install is fine
        std::fs::remove_file(&dic).unwrap();
        install_dictionary(&d, &dic).unwrap();
        assert!(dic.is_file());
        // An existing dictionary file is not replaced
        let e = format!("{:#}", install_dictionary(&d, &dic).unwrap_err());
        assert!(e.contains("already there"), "{e}");
        // Other files in the licenses directory: nothing is installed or changed
        std::fs::remove_file(&dic).unwrap();
        std::fs::write(lic.join("NOTES"), "N").unwrap();
        let e = format!("{:#}", install_dictionary(&d, &dic).unwrap_err());
        assert!(e.contains("has other files"), "{e}");
        assert!(!dic.exists());
        assert_eq!(list(&lic), ["LICENSE", "NOTES"]);
        assert_eq!(
            list(&dir.path().join("sudachi")),
            ["LICENSE", "test-licenses"]
        );

        // A directory; an empty directory may be there already
        let layout = Layout::Dir { root: "lindera-x" };
        let files = [
            ("lindera-x/metadata.json", "{}"),
            ("lindera-x/sub/dict.words", "W"),
            ("other/ignored", "I"),
        ];
        let d = dictionary_zip(&src_dir.path().join("x.zip"), &files, layout);
        let target = dir.path().join("x");
        std::fs::create_dir(&target).unwrap();
        install_dictionary(&d, &target).unwrap();
        assert!(target.join("metadata.json").is_file());
        assert_eq!(
            std::fs::read_to_string(target.join("sub/dict.words")).unwrap(),
            "W"
        );
        assert!(!dir.path().join("x.zip").exists());
        // Not over a non-empty directory
        let e = format!("{:#}", install_dictionary(&d, &target).unwrap_err());
        assert!(e.contains("no metadata.json"), "{e}");
        assert!(target.join("metadata.json").is_file());

        // A wrong checksum leaves nothing behind
        let bad = Dictionary { sha256: "00", ..d };
        let target = dir.path().join("y");
        let e = format!("{:#}", install_dictionary(&bad, &target).unwrap_err());
        assert!(e.contains("SHA-256"), "{e}");
        assert!(!target.exists() && !dir.path().join("x.zip").exists());
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }

    #[test]
    fn segmenter_dictionary_needs_download() {
        let dir = tempfile::tempdir().unwrap();
        let yaml = |extra: &str| {
            format!(
                "name: t\nsources: {{osm: {{type: osm, path: x.osm.pbf}}}}\n\
                 segmenter: {{dictionary: d/system.dic, download: sudachidict-core{extra}}}\n\
                 layers: [{{id: l, features: [{{source: osm, geometry: point}}]}}]\n"
            )
        };
        let s = Schema::from_yaml(&yaml(""), dir.path()).unwrap();
        let e = format!("{:#}", segmenter_dictionary(&s, false).unwrap_err());
        assert!(
            e.contains("add --download to fetch sudachidict-core"),
            "{e}"
        );
        assert!(
            e.contains("planetore dict download sudachidict-core"),
            "{e}"
        );
        let s = Schema::from_yaml(&yaml(", optional: true"), dir.path()).unwrap();
        assert!(!segmenter_dictionary(&s, false).unwrap());
        assert!(s.segmenter_download().is_some());
    }
}
