//! Reads a PMTiles archive over HTTP(S) with Range requests, fetching only what is needed
//! (`inspect URL`, `inspect URL --tile`, `check-style STYLE URL`).
//!
//! Meant for checking a deployed tileset without downloading it. `serve` also reads local
//! PMTiles through this ([`RemotePmtiles::open_file`]): without mmap, a file rewritten in place
//! while being served yields an error for the unreadable tile instead of a SIGBUS crash. HTTP is
//! done by [`crate::http`]. The first 16 KiB (which normally holds the header
//! and root directory) is read up front; metadata, leaves and tiles are read by range on demand.
//! A server that ignores Range requests is an error rather than a full download.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use planetore_core::TileCoord;
use planetore_core::pmtiles::{
    COMPRESSION_GZIP, COMPRESSION_NONE, Entry, Header, count_per_zoom, deserialize_directory,
    find_in_directories, gunzip,
};

use crate::dump::Summary;

/// Bytes read up front (the PMTiles spec puts the header and root directory within this)
const HEAD_LEN: u64 = 16384;

pub struct RemotePmtiles {
    /// URL read (empty for a local file)
    url: String,
    /// Name shown in messages: the path, or the URL without its query ([`crate::http::shown`])
    name: String,
    /// The server's file as the first answer gave it: every later range must be of it
    version: crate::http::Expected,
    /// Local file, read with positioned reads; `None` means fetch the URL
    file: Option<Mutex<std::fs::File>>,
    pub header: Header,
    /// Start of the file, up to `HEAD_LEN` (or the whole file if smaller)
    head: Vec<u8>,
    /// Leaf directories read so far (leaf offset -> entries), reused when `serve` reads tiles
    leaves: Mutex<HashMap<u64, Arc<[Entry]>>>,
    metadata: OnceLock<serde_json::Value>,
}

/// Cap on cached leaves (keeps it to a few MB even for planet)
const MAX_CACHED_LEAVES: usize = 256;

impl RemotePmtiles {
    pub fn open(url: &str) -> Result<Self> {
        let (head, version) = fetch_range(url, 0, HEAD_LEN, true, None)?;
        let shown = crate::http::shown(url);
        let header = Header::from_bytes(&head).with_context(|| format!("read {shown}"))?;
        if let Some(size) = version.len {
            header
                .check_sections(size)
                .with_context(|| format!("read {shown}"))?;
        }
        Ok(Self {
            url: url.to_string(),
            name: shown,
            version,
            file: None,
            header,
            head,
            leaves: Mutex::new(HashMap::new()),
            metadata: OnceLock::new(),
        })
    }

    /// Opens a local PMTiles without mmap, reading only what is needed (for `serve`; survives
    /// the file being rewritten while served)
    pub fn open_file(path: &std::path::Path) -> Result<Self> {
        use std::io::Read;
        let name = path.display().to_string();
        let mut f = std::fs::File::open(path).with_context(|| format!("open {name}"))?;
        let size = f.metadata().with_context(|| format!("read {name}"))?.len();
        let mut head = Vec::new();
        (&mut f)
            .take(HEAD_LEN)
            .read_to_end(&mut head)
            .with_context(|| format!("read {name}"))?;
        let header = Header::from_bytes(&head).with_context(|| format!("read {name}"))?;
        header
            .check_sections(size)
            .with_context(|| format!("read {name}"))?;
        Ok(Self {
            url: String::new(),
            name,
            version: crate::http::Expected::default(),
            file: Some(Mutex::new(f)),
            header,
            head,
            leaves: Mutex::new(HashMap::new()),
            metadata: OnceLock::new(),
        })
    }

    /// `len` bytes from `offset`: from the head if already read, otherwise from the server or file
    fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len)
            .with_context(|| format!("{}: bad range {offset}+{len}", self.name))?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if end <= self.head.len() as u64 {
            return Ok(self.head[offset as usize..end as usize].to_vec());
        }
        if let Some(f) = &self.file {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = f.lock().unwrap_or_else(|e| e.into_inner());
            let mut buf = vec![0; len as usize];
            f.seek(SeekFrom::Start(offset))
                .and_then(|_| f.read_exact(&mut buf))
                .with_context(|| {
                    format!(
                        "{}: read bytes {offset}..{end} (the file was cut short or changed while \
                         it was being read?)",
                        self.name
                    )
                })?;
            return Ok(buf);
        }
        Ok(fetch_range(&self.url, offset, len, false, Some(&self.version))?.0)
    }

    pub fn metadata(&self) -> Result<serde_json::Value> {
        if let Some(m) = self.metadata.get() {
            return Ok(m.clone());
        }
        let raw = self.read(self.header.metadata_offset, self.header.metadata_length)?;
        let json = match self.header.internal_compression {
            COMPRESSION_GZIP => {
                gunzip(&raw).with_context(|| format!("{}: read the metadata", self.name))?
            }
            COMPRESSION_NONE => raw,
            c => bail!("unsupported internal compression {c}"),
        };
        let m: serde_json::Value = serde_json::from_slice(&json)
            .with_context(|| format!("{}: read the metadata", self.name))?;
        Ok(self.metadata.get_or_init(|| m).clone())
    }

    fn root(&self) -> Result<Vec<Entry>> {
        deserialize_directory(&self.read(self.header.root_offset, self.header.root_length)?)
            .with_context(|| format!("{}: read the root directory", self.name))
    }

    /// Leaf directory (cached)
    fn leaf(&self, e: &Entry) -> Result<Arc<[Entry]>> {
        if let Some(l) = self
            .leaves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&e.offset)
        {
            return Ok(l.clone());
        }
        let l: Arc<[Entry]> =
            deserialize_directory(&self.read(self.header.leaf_offset + e.offset, e.length as u64)?)
                .with_context(|| {
                    format!(
                        "{}: read the leaf directory for tiles from {}",
                        self.name,
                        TileCoord::from_tile_id(e.tile_id)
                    )
                })?
                .into();
        let mut cache = self.leaves.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= MAX_CACHED_LEAVES {
            cache.clear();
        }
        cache.insert(e.offset, l.clone());
        Ok(l)
    }

    /// Tile as stored (compressed with the header's `tile_compression`); reads only the leaves
    /// needed from the root
    pub fn raw_tile(&self, tile: TileCoord) -> Result<Option<Vec<u8>>> {
        let root: Arc<[Entry]> = self.root()?.into();
        let found = find_in_directories(root, tile.tile_id(), |e| self.leaf(e))?;
        found
            .map(|e| self.read(self.header.data_offset + e.offset, e.length as u64))
            .transpose()
    }

    /// Decompressed tile
    pub fn tile(&self, tile: TileCoord) -> Result<Option<Vec<u8>>> {
        let Some(data) = self.raw_tile(tile)? else {
            return Ok(None);
        };
        Ok(Some(match self.header.tile_compression {
            COMPRESSION_GZIP => {
                gunzip(&data).with_context(|| format!("{}: decompress tile {tile}", self.name))?
            }
            _ => data,
        }))
    }

    /// All entries (each run of leaves is read in a single request)
    fn entries(&self) -> Result<Vec<Entry>> {
        let h = &self.header;
        let root = self.root()?;
        let leaves = if root.iter().any(|e| e.run_length == 0) {
            self.read(h.leaf_offset, h.leaf_length)?
        } else {
            Vec::new()
        };
        let mut out = Vec::new();
        // (directory, nesting depth). The spec allows at most 3 levels of leaves.
        let mut stack = vec![(root.into_iter().rev().collect::<Vec<_>>(), 0)];
        while let Some((dir, depth)) = stack.last_mut() {
            let depth = *depth;
            let Some(e) = dir.pop() else {
                stack.pop();
                continue;
            };
            if e.run_length > 0 {
                out.push(e);
                continue;
            }
            ensure!(
                depth < 4,
                "{}: leaf directories are nested too deeply",
                self.name
            );
            let raw = e
                .offset
                .checked_add(e.length as u64)
                .and_then(|end| leaves.get(e.offset as usize..end as usize))
                .with_context(|| {
                    format!(
                        "{}: a leaf directory is outside the leaf section: the file is damaged",
                        self.name
                    )
                })?;
            let leaf = deserialize_directory(raw).with_context(|| {
                format!(
                    "{}: read the leaf directory for tiles from {}",
                    self.name,
                    TileCoord::from_tile_id(e.tile_id)
                )
            })?;
            stack.push((leaf.into_iter().rev().collect(), depth + 1));
        }
        Ok(out)
    }

    pub fn summary(&self) -> Result<Summary> {
        Ok(Summary {
            header: self.header.clone(),
            per_zoom: count_per_zoom(self.entries()?.into_iter().map(Ok))?,
            metadata: self.metadata()?,
        })
    }
}

/// Fetches `len` bytes at `offset` from `url`; with `short_ok`, a short read at end of file is
/// fine. Also returns the version of the file the bytes are of (its size after the `/` in
/// `Content-Range`, when known). With `known` (the version an earlier read gave), the bytes must
/// be of it: same validators, place and size (a strong ETag is also sent as `If-Match`), and
/// exactly the range asked for; otherwise it is an error, as the parts read would not be of one
/// file.
fn fetch_range(
    url: &str,
    offset: u64,
    len: u64,
    short_ok: bool,
    known: Option<&crate::http::Expected>,
) -> Result<(Vec<u8>, crate::http::Expected)> {
    use crate::http::Failure;
    use std::io::Read;
    debug_assert!(len > 0);
    let shown = crate::http::shown(url);
    let client = crate::http::client()?;
    let no_ranges = || {
        anyhow::anyhow!(
            "{shown}: the server sent the whole file instead of the bytes asked for \
             (it does not answer range requests); download the file and give its path"
        )
    };
    let changed = |why: &str| {
        Failure::Fatal(anyhow::anyhow!(
            "{shown}: {why} while it was being read; run again"
        ))
    };
    let last = offset + len - 1;
    let (body, version) = crate::http::retry(crate::http::RETRIES, || {
        let mut req = client
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={offset}-{last}"));
        if let Some(tag) = known.and_then(crate::http::Expected::strong_etag) {
            req = req.header(reqwest::header::IF_MATCH, tag);
        }
        let r = req
            .send()
            .map_err(|e| crate::http::request_failure(url, e))?;
        if r.status() == reqwest::StatusCode::PRECONDITION_FAILED {
            return Err(changed("the server's file changed (ETag)"));
        }
        if !r.status().is_success() {
            return Err(crate::http::status_failure(url, r.status()));
        }
        let mut version = crate::http::Expected::of(&r);
        // The bytes the body should have
        let want = match r.status().as_u16() {
            206 => {
                let Some((a, b, total)) = crate::http::content_range(&r) else {
                    return Err(Failure::Fatal(anyhow::anyhow!(
                        "{shown}: the server's answer to a range request has no valid Content-Range"
                    )));
                };
                // Exactly the bytes asked for; fewer only at the end of the file
                let to_end = short_ok && total == Some(b + 1);
                if a != offset || b > last || (b < last && !to_end) {
                    return Err(changed(&format!(
                        "asked for the bytes {offset}-{last} but the server sent {a}-{b}"
                    )));
                }
                version.len = total;
                Some(b - a + 1)
            }
            // Range ignored: fine if we wanted the start and the whole file fits; otherwise stop
            // before downloading it
            200 if offset == 0 && r.content_length().is_none_or(|n| n <= len) => None,
            200 => return Err(Failure::Fatal(no_ranges())),
            _ => return Err(crate::http::status_failure(url, r.status())),
        };
        if let Some(k) = known {
            if let Some(why) = k.differs(&version) {
                return Err(changed(&why));
            }
            if let (Some(w), Some(g)) = (k.len, version.len)
                && w != g
            {
                return Err(changed(&format!(
                    "the server's file changed (size {w} -> {g})"
                )));
            }
        }
        // Read at most one byte more than asked, to notice a longer answer without reading it all
        let mut body = Vec::new();
        r.take(len + 1).read_to_end(&mut body).map_err(|e| {
            Failure::Transient(crate::http::read_error(e).context(format!("read {shown}")))
        })?;
        match want {
            Some(n) if body.len() as u64 != n => {
                return Err(Failure::Transient(anyhow::anyhow!(
                    "{shown}: got {} of the {n} bytes the server announced (connection lost?)",
                    body.len()
                )));
            }
            None if body.len() as u64 > len => return Err(Failure::Fatal(no_ranges())),
            // The whole file
            None => version.len = Some(body.len() as u64),
            Some(_) => {}
        }
        Ok((body, version))
    })?;
    if body.len() as u64 != len && !(short_ok && (body.len() as u64) < len) {
        bail!(
            "{shown}: asked for {len} bytes at {offset} but got {}: the file may have changed or is damaged",
            body.len()
        );
    }
    Ok((body, version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// Server answering each range request `bytes=a-b` with `respond(a, b, If-Match)`:
    /// (status line and headers, body)
    fn scripted(
        respond: impl Fn(u64, u64, Option<String>) -> (String, Vec<u8>) + Send + Sync + 'static,
    ) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/t.pmtiles?sig=SECRET",
            listener.local_addr().unwrap()
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let (mut range, mut if_match) = ((0, 0), None);
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    let Some((k, v)) = line.split_once(':') else {
                        continue;
                    };
                    if k.eq_ignore_ascii_case("range")
                        && let Some((a, b)) = v.trim().trim_start_matches("bytes=").split_once('-')
                    {
                        range = (a.parse().unwrap_or(0), b.parse().unwrap_or(0));
                    }
                    if k.eq_ignore_ascii_case("if-match") {
                        if_match = Some(v.trim().to_string());
                    }
                }
                let (head, body) = respond(range.0, range.1, if_match);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    fn file() -> Vec<u8> {
        (0..1000u32).map(|i| (i % 251) as u8).collect()
    }

    /// `206` of `bytes a-b` of `data`, said to start at `a + shift`, with `etag`
    fn part(data: &[u8], a: u64, b: u64, shift: i64, etag: &str) -> (String, Vec<u8>) {
        let start = a as i64 + shift;
        (
            format!(
                "206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nETag: {etag}",
                start + (b - a) as i64,
                data.len()
            ),
            data[a as usize..=b as usize].to_vec(),
        )
    }

    /// Every range read is of the file the first answer was of: another version, another range
    /// or another size is an error, never bytes of another file
    #[test]
    fn ranges_are_of_one_file() {
        let data = file();
        let d = data.clone();
        let url = scripted(move |a, b, _| part(&d, a, b, 0, "\"v1\""));
        let (got, v) = fetch_range(&url, 0, 100, true, None).unwrap();
        assert_eq!(got, &data[..100]);
        assert_eq!((v.etag.as_deref(), v.len), (Some("\"v1\""), Some(1000)));
        assert_eq!(
            fetch_range(&url, 500, 10, false, Some(&v)).unwrap().0,
            &data[500..510]
        );

        // (case, server, what the error says)
        type Respond = Box<dyn Fn(u64, u64, Option<String>) -> (String, Vec<u8>) + Send + Sync>;
        let d = || data.clone();
        let cases: Vec<(&str, Respond, &str)> = vec![
            (
                "another ETag",
                Box::new({
                    let d = d();
                    move |a, b, _| part(&d, a, b, 0, "\"v2\"")
                }),
                "changed",
            ),
            (
                "If-Match refused",
                Box::new({
                    let d = d();
                    move |a, b, m| {
                        if m.as_deref() == Some("\"v1\"") {
                            ("412 Precondition Failed".into(), Vec::new())
                        } else {
                            part(&d, a, b, 0, "\"v1\"")
                        }
                    }
                }),
                "changed",
            ),
            (
                "another range",
                Box::new({
                    let d = d();
                    move |a, b, _| part(&d, a, b, -100, "\"v1\"")
                }),
                "asked for the bytes 500-509",
            ),
            (
                "no ETag",
                Box::new({
                    let d = d();
                    move |a, b, _| {
                        let (h, body) = part(&d, a, b, 0, "\"v1\"");
                        (h.replace("\r\nETag: \"v1\"", ""), body)
                    }
                }),
                "no ETag",
            ),
            (
                "another size",
                Box::new({
                    let d = d();
                    move |a, b, _| {
                        let (h, body) = part(&d, a, b, 0, "\"v1\"");
                        (h.replace("/1000", "/2000"), body)
                    }
                }),
                "size 1000 -> 2000",
            ),
        ];
        for (case, respond, why) in cases {
            // The start of the file as usual, then the case
            let d = data.clone();
            let url = scripted(move |a, b, m| {
                if a == 0 {
                    part(&d, a, b, 0, "\"v1\"")
                } else {
                    respond(a, b, m)
                }
            });
            let v = fetch_range(&url, 0, 100, true, None).unwrap().1;
            let e = format!(
                "{:#}",
                fetch_range(&url, 500, 10, false, Some(&v)).unwrap_err()
            );
            assert!(e.contains(why), "{case}: {e}");
            assert!(!e.contains("SECRET"), "{case}: {e}");
        }

        // Known by its date only: a later answer must have the same date too
        let by_date = |a: u64, b: u64, date: &str| {
            let (h, body) = part(&file(), a, b, 0, "\"v1\"");
            (h.replace("ETag: \"v1\"", date), body)
        };
        for (case, later, why) in [
            (
                "no Last-Modified",
                "Cache-Control: no-cache",
                "no Last-Modified",
            ),
            (
                "another Last-Modified",
                "Last-Modified: Thu, 22 Oct 2015 07:28:00 GMT",
                "changed",
            ),
        ] {
            let url = scripted(move |a, b, _| {
                by_date(
                    a,
                    b,
                    if a == 0 {
                        "Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT"
                    } else {
                        later
                    },
                )
            });
            let v = fetch_range(&url, 0, 100, true, None).unwrap().1;
            assert!(v.etag.is_none() && v.last_modified.is_some());
            let e = format!(
                "{:#}",
                fetch_range(&url, 500, 10, false, Some(&v)).unwrap_err()
            );
            assert!(e.contains(why), "{case}: {e}");
        }
    }
}
