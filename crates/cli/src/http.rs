//! HTTP(S) for downloads, URL reads and Wikidata queries, without an external program.
//!
//! The proxy comes from `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY`; certificates from
//! the OS store (`SSL_CERT_FILE` / `SSL_CERT_DIR` also work on Linux).
//! Redirects are followed. Transient failures (connection errors, timeouts, HTTP 408, 429 and
//! 5xx gateway errors) are retried a few times.

use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use reqwest::StatusCode;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderMap, IF_RANGE, LAST_MODIFIED, RANGE,
};

pub const USER_AGENT: &str = concat!(
    "planetore/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/Kartore/planetore)"
);

/// Retries after the first attempt
pub const RETRIES: u32 = 3;

/// Shared client (connection reuse)
pub fn client() -> Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let c = Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        // For the blocking client this bounds each wait (for the response, then for each read of
        // the body), not the whole transfer: hours-long downloads are fine, stalls are not
        .timeout(Duration::from_secs(300))
        .build()
        .context("set up the HTTP client")?;
    Ok(CLIENT.get_or_init(|| c))
}

/// Why an attempt failed
pub enum Failure {
    /// Worth trying again (connection dropped, timeout, 503, ...)
    Transient(anyhow::Error),
    Fatal(anyhow::Error),
}

impl Failure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Failure::Transient(e) | Failure::Fatal(e) => e,
        }
    }
}

/// A request error, classified
pub fn request_failure(url: &str, e: reqwest::Error) -> Failure {
    let shown = shown(url);
    // As with curl --retry: timeouts and dropped connections are retried, a refused connection or
    // an unknown host is not
    let transient = e.is_timeout() || e.is_body() || (e.is_request() && !e.is_connect());
    // The error names the URL it failed on (also after redirects): only `shown` is kept
    let e = anyhow!(e.without_url()).context(format!("request {shown}"));
    if transient {
        Failure::Transient(e)
    } else {
        Failure::Fatal(e)
    }
}

/// An error reading a response body, without the URL a request error in it names
pub fn read_error(e: std::io::Error) -> anyhow::Error {
    if e.get_ref().is_some_and(|i| i.is::<reqwest::Error>()) {
        let kind = e.kind();
        if let Some(inner) = e.into_inner()
            && let Ok(r) = inner.downcast::<reqwest::Error>()
        {
            return anyhow!(r.without_url());
        }
        return anyhow!(std::io::Error::from(kind));
    }
    anyhow!(e)
}

/// Whether the server says to try again later
fn transient_status(s: StatusCode) -> bool {
    matches!(s.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
}

/// Error for a non-success status
pub fn status_failure(url: &str, s: StatusCode) -> Failure {
    let shown = shown(url);
    let e = anyhow!("{shown}: the server answered HTTP {s}");
    if transient_status(s) {
        Failure::Transient(e)
    } else {
        Failure::Fatal(e)
    }
}

/// Sends a request, returning the response if its status is a success
pub fn send(url: &str, req: RequestBuilder) -> std::result::Result<Response, Failure> {
    let r = req.send().map_err(|e| request_failure(url, e))?;
    if !r.status().is_success() {
        return Err(status_failure(url, r.status()));
    }
    Ok(r)
}

/// Runs `f` up to `1 + retries` times while it fails transiently (waiting 2, 4, 6 s, ...)
pub fn retry<T>(retries: u32, mut f: impl FnMut() -> std::result::Result<T, Failure>) -> Result<T> {
    let mut attempt = 0;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(Failure::Transient(e)) if attempt < retries => {
                attempt += 1;
                let wait = retry_wait(attempt);
                log::warn!(
                    "{e:#}; trying again in {}s ({attempt}/{retries})",
                    wait.as_secs()
                );
                std::thread::sleep(wait);
            }
            Err(e) => return Err(e.into_error()),
        }
    }
}

/// GETs `url` whole (for small files such as styles)
pub fn get_bytes(url: &str) -> Result<Vec<u8>> {
    let client = client()?;
    retry(RETRIES, || {
        let r = send(url, client.get(url))?;
        let body = r.bytes().map_err(|e| request_failure(url, e))?;
        Ok(body.to_vec())
    })
}

/// The version of the file at `url` (after redirects) as a HEAD request describes it (where
/// it is, ETag, Last-Modified, Content-Length). `None` if the request fails. A length alone
/// still tells when a whole-file answer is cut short; continuing a partial download needs more
/// ([`Expected::can_resume`]).
pub fn version(url: &str) -> Option<Expected> {
    let client = client().ok()?;
    let r = retry(2, || send(url, client.head(url))).ok()?;
    Some(Expected::of(&r))
}

/// A version of the server's file: where it was served from, what tells it apart from another
/// (the validators) and its size
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expected {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub len: Option<u64>,
    /// SHA-256 of the URL the answer came from, after redirects, without user info and, in a
    /// signed URL, without the parameters of its signature ([`location_of`]): another file is not
    /// continued because its validators and size happen to agree, while a redirect to a URL
    /// signed anew each time can still be continued
    pub location: Option<String>,
}

/// Query parameters that sign a URL (AWS, Google Cloud, Azure SAS, CloudFront and the common
/// generic names), compared in lower case: a query with one of them is a signed URL
const SIGNATURE_PARAMS: [&str; 4] = ["signature", "sig", "x-amz-signature", "x-goog-signature"];

/// Parameters that only go with a signature (when it was made, how long it holds, by whom, with
/// which rights): in a signed URL they change with it, and tell nothing of which file it is
const SIGNING_PARAMS: [&str; 30] = [
    // AWS (SigV4) and Google Cloud (V4)
    "x-amz-algorithm",
    "x-amz-credential",
    "x-amz-date",
    "x-amz-expires",
    "x-amz-signedheaders",
    "x-amz-security-token",
    "x-goog-algorithm",
    "x-goog-credential",
    "x-goog-date",
    "x-goog-expires",
    "x-goog-signedheaders",
    // AWS (V2), Google Cloud (V2), CloudFront and generic
    "awsaccesskeyid",
    "googleaccessid",
    "expires",
    "policy",
    "key-pair-id",
    // Azure SAS
    "sv",
    "ss",
    "srt",
    "sp",
    "se",
    "st",
    "spr",
    "sip",
    "si",
    "sr",
    "skoid",
    "sktid",
    "skt",
    "ske",
];

/// [`Expected::location`] of `url`: the URL without user info and fragment, and, if it is signed
/// (a parameter in [`SIGNATURE_PARAMS`]), without the parameters of the signature. Any other
/// query (an edition, a version, a file name) is part of it, so a URL that differs from another
/// only in such a parameter is another place.
pub(crate) fn location_of(url: &reqwest::Url) -> String {
    use sha2::Digest;
    let mut u = url.clone();
    u.set_fragment(None);
    let _ = u.set_username("");
    let _ = u.set_password(None);
    if let Some(query) = url.query() {
        let name = |pair: &str| {
            let k = pair.split_once('=').map_or(pair, |(k, _)| k);
            percent_decoded(k).to_lowercase()
        };
        let pairs: Vec<&str> = query.split('&').collect();
        if pairs
            .iter()
            .any(|p| SIGNATURE_PARAMS.contains(&name(p).as_str()))
        {
            let kept: Vec<&str> = pairs
                .into_iter()
                .filter(|p| {
                    let n = name(p);
                    !SIGNATURE_PARAMS.contains(&n.as_str()) && !SIGNING_PARAMS.contains(&n.as_str())
                })
                .collect();
            u.set_query((!kept.is_empty()).then(|| kept.join("&")).as_deref());
        }
    }
    sha2::Sha256::digest(u.as_str().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A query parameter name decoded (`X%2DAmz%2DSignature` is `X-Amz-Signature`, `+` a space)
fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match b[i] {
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Expected {
    /// The version a response (or a HEAD answer) is of
    pub fn of(r: &Response) -> Self {
        Self {
            location: Some(location_of(r.url())),
            ..Self::of_headers(r.headers())
        }
    }

    fn of_headers(h: &HeaderMap) -> Self {
        let header = |k| {
            h.get(k)
                .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        Expected {
            etag: header(ETAG),
            last_modified: header(LAST_MODIFIED),
            len: header(CONTENT_LENGTH).and_then(|v| v.parse().ok()),
            location: None,
        }
    }

    /// As sorted `name: value` lines (read back by [`Expected::parse`])
    pub fn lines(&self) -> String {
        let mut out = Vec::new();
        if let Some(n) = self.len {
            out.push(format!("content-length: {n}"));
        }
        if let Some(t) = &self.etag {
            out.push(format!("etag: {t}"));
        }
        if let Some(d) = &self.last_modified {
            out.push(format!("last-modified: {d}"));
        }
        if let Some(l) = &self.location {
            out.push(format!("location-sha256: {l}"));
        }
        out.join("\n")
    }

    /// Reads [`Expected::lines`] back; `None` if anything else is there
    pub fn parse(text: &str) -> Option<Self> {
        let mut e = Expected::default();
        for line in text.lines() {
            let (k, v) = line.split_once(": ")?;
            let v = v.trim();
            if v.is_empty() {
                return None;
            }
            let slot_taken = match k {
                "etag" => e.etag.replace(v.to_string()).is_some(),
                "last-modified" => e.last_modified.replace(v.to_string()).is_some(),
                "content-length" => e.len.replace(v.parse().ok()?).is_some(),
                "location-sha256"
                    if v.len() == 64
                        && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
                {
                    e.location.replace(v.to_string()).is_some()
                }
                _ => return None,
            };
            if slot_taken {
                return None;
            }
        }
        Some(e)
    }

    /// `If-Range` value: a strong ETag, else Last-Modified (the server then sends the whole file
    /// if it changed, instead of a range of the new one)
    fn if_range(&self) -> Option<&str> {
        self.strong_etag().or(self.last_modified.as_deref())
    }

    pub fn strong_etag(&self) -> Option<&str> {
        self.etag.as_deref().filter(|t| !t.starts_with("W/"))
    }

    /// Whether a partial download can be continued: the size is known, and the server's file can
    /// be told apart from a changed one (a strong ETag, or Last-Modified)
    pub fn can_resume(&self) -> bool {
        self.len.is_some() && (self.strong_etag().is_some() || self.last_modified.is_some())
    }

    /// Why `got` is of another version of the file, if something given on both sides differs:
    /// where it came from, the ETag (also a weak one) or Last-Modified (a missing one tells
    /// nothing)
    pub fn changed(&self, got: &Expected) -> Option<String> {
        if let (Some(w), Some(g)) = (&self.location, &got.location)
            && w != g
        {
            return Some(
                "the server sent the file from another place (redirected elsewhere)".into(),
            );
        }
        let differs = |name: &str, want: &Option<String>, got: &Option<String>| match (want, got) {
            (Some(w), Some(g)) if w != g => {
                Some(format!("the server's file changed ({name} {w} -> {g})"))
            }
            _ => None,
        };
        differs("ETag", &self.etag, &got.etag)
            .or_else(|| differs("Last-Modified", &self.last_modified, &got.last_modified))
    }

    /// Why `got` is not known to be of this version (for several reads of one file): a validator
    /// this one has (ETag, Last-Modified) is missing from it, or [`Expected::changed`]
    pub fn differs(&self, got: &Expected) -> Option<String> {
        for (name, want, have) in [
            ("ETag", &self.etag, &got.etag),
            ("Last-Modified", &self.last_modified, &got.last_modified),
        ] {
            if want.is_some() && have.is_none() {
                return Some(format!(
                    "the server's answer has no {name} to confirm the file (the first one had)"
                ));
            }
        }
        self.changed(got)
    }

    /// Why `got` is not of this version of the file, if it is not: its validators (the strong
    /// ETag if known, else Last-Modified) must be there and equal, and nothing else differ
    fn mismatch(&self, got: &Expected) -> Option<String> {
        let (name, want, have) = match (self.strong_etag(), self.last_modified.as_deref()) {
            (Some(want), _) => ("ETag", want, got.etag.as_deref()),
            (None, Some(want)) => ("Last-Modified", want, got.last_modified.as_deref()),
            (None, None) => return Some("nothing tells the server's file versions apart".into()),
        };
        match have {
            Some(have) if have == want => self.changed(got),
            Some(have) => Some(format!(
                "the server's file changed ({name} {want} -> {have})"
            )),
            None => Some(format!(
                "the server's answer has no {name} to confirm the file"
            )),
        }
    }
}

/// `url` for messages and logs: without a query or user info, which may hold credentials
/// (signed URLs, tokens)
pub fn shown(url: &str) -> String {
    let (base, query) = match url.split_once(['?', '#']) {
        Some((b, _)) => (b, "?…"),
        None => (url, ""),
    };
    let base = match base.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('/') {
            Some((auth, path)) => {
                let host = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
                format!("{scheme}://{host}/{path}")
            }
            None => format!(
                "{scheme}://{}",
                rest.rsplit_once('@').map_or(rest, |(_, h)| h)
            ),
        },
        None => base.to_string(),
    };
    format!("{base}{query}")
}

/// Wait before retry number `attempt`
fn retry_wait(attempt: u32) -> Duration {
    if cfg!(test) {
        Duration::from_millis(10)
    } else {
        Duration::from_secs(2 * u64::from(attempt))
    }
}

/// Downloads `url` into the file `part` (only into that file: one put at its path by something
/// else meanwhile stops the download, see [`Part`]).
///
/// - `head`: the server's file as [`version`] described it before; a whole-file answer must be
///   of its size, and without a size of its own, of its version.
/// - `resume`: the version the bytes already in `part` are of (recorded from the response that
///   sent them). If it [`Expected::can_resume`], the download continues after them, also on
///   retries after a dropped connection; otherwise `part` is started over.
/// - `record` is called with the version of the bytes a whole-file answer is about to write
///   (`None` if they cannot be continued), before any is written, so that what is kept of `part`
///   is always known to be of one version.
///
/// A continuation is appended only if the server answers with exactly the bytes that follow, of
/// the same file (same validators and size); otherwise the download starts over (once). Returns
/// `Ok` only when the file is complete: of the size the server gave (in the response or in
/// `head`), or, with no size known at all, when the response ended normally. Fails, leaving
/// `part` as received, if the file is still incomplete after the retries.
pub fn download(
    url: &str,
    part: &mut Part,
    head: Option<&Expected>,
    resume: Option<&Expected>,
    record: &mut dyn FnMut(Option<&Expected>) -> Result<()>,
) -> Result<()> {
    let shown = shown(url);
    let client = client()?;
    let mut of_part = resume.filter(|e| e.can_resume()).cloned();
    let mut restarted = false;
    let mut attempt = 0;
    loop {
        match download_once(client, url, part, head, &mut of_part, record) {
            Ok(()) => return Ok(()),
            // Start over once without counting it as a retry
            Err(Restart::Yes(why)) if !restarted => {
                log::warn!("{shown}: {why}; starting over");
                part.create()?;
                of_part = None;
                restarted = true;
            }
            Err(Restart::Yes(why)) => {
                return Err(anyhow!("{shown}: {why}; the download cannot be continued"));
            }
            Err(Restart::No(Failure::Transient(e))) if attempt < RETRIES => {
                attempt += 1;
                let wait = retry_wait(attempt);
                log::warn!(
                    "{e:#}; trying again in {}s ({attempt}/{RETRIES})",
                    wait.as_secs()
                );
                std::thread::sleep(wait);
            }
            Err(Restart::No(e)) => return Err(e.into_error()),
        }
    }
}

enum Restart {
    /// The partial file cannot be continued (why)
    Yes(String),
    No(Failure),
}

impl From<Failure> for Restart {
    fn from(f: Failure) -> Self {
        Restart::No(f)
    }
}

/// Identity of a file (device and inode), to tell it from another put at its path
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId(u64, u64);

impl FileId {
    pub fn of(m: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            FileId(m.dev(), m.ino())
        }
        #[cfg(not(unix))]
        {
            // Best effort: size and modification time
            let t = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64);
            FileId(m.len(), t)
        }
    }

    /// The file at `path` itself (a link is not followed), `None` if there is nothing
    pub fn at(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::symlink_metadata(path) {
            Ok(m) => Ok(Some(Self::of(&m))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Removes `path` if it is still the file `id` (not replaced by another since)
pub fn remove_if_same(path: &Path, id: FileId) -> std::io::Result<bool> {
    if FileId::at(path)? != Some(id) {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// The file a download writes into, held open. Only this file is written, emptied, removed or
/// taken as the download: if something else is put at its path meanwhile (or it is removed),
/// the download stops and leaves that alone. A file that is not there yet is created new
/// (exclusively), never taken over.
pub struct Part {
    path: std::path::PathBuf,
    /// `None` until made by [`Part::create`] (or the first bytes)
    file: Option<std::fs::File>,
}

impl Part {
    /// The regular file at `path` if there is one (a link is not followed), else a new one to be
    /// made there
    pub fn at(path: &Path) -> Result<Self> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW);
        }
        let file = match o.open(path) {
            Ok(f) => {
                if !f.metadata()?.is_file() {
                    anyhow::bail!("{} is not a regular file", path.display());
                }
                Some(f)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("open {} (a link or another kind of file?)", path.display())
                });
            }
        };
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    /// A file to be made at `path` (nothing there is taken)
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            file: None,
        }
    }

    /// `file`, just created at `path`
    pub fn of(path: &Path, file: std::fs::File) -> Self {
        Self {
            path: path.to_path_buf(),
            file: Some(file),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file was made (or found)
    pub fn exists(&self) -> bool {
        self.file.is_some()
    }

    /// The file's identity, once made
    pub fn id(&self) -> Option<FileId> {
        self.file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| FileId::of(&m))
    }

    /// Bytes in the file
    pub fn len(&self) -> u64 {
        self.file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map_or(0, |m| m.len())
    }

    /// Errors unless the path holds this file (or, before it is made, nothing)
    pub fn check(&self) -> Result<()> {
        let at = FileId::at(&self.path).with_context(|| format!("read {}", self.path.display()))?;
        match (self.id(), at) {
            (None, None) => Ok(()),
            (None, Some(_)) => Err(anyhow!(
                "{} appeared while downloading (planetore did not make it); it is left as it is",
                self.path.display()
            )),
            (Some(mine), Some(there)) if mine == there => Ok(()),
            (Some(_), _) => Err(anyhow!(
                "{} was replaced or removed by something else while downloading; what is there \
                 is left as it is",
                self.path.display()
            )),
        }
    }

    /// Errors unless the path holds this file, of `len` bytes
    pub fn check_len(&self, len: u64) -> Result<()> {
        self.check()?;
        let there = std::fs::symlink_metadata(&self.path)
            .with_context(|| format!("read {}", self.path.display()))?
            .len();
        if !self.exists() || there != len {
            anyhow::bail!(
                "{} has {there} bytes, not the {len} downloaded; it is left as it is",
                self.path.display()
            );
        }
        Ok(())
    }

    /// Makes the file empty: this one emptied, or a new one created where nothing is
    pub fn create(&mut self) -> Result<()> {
        self.check()?;
        match &mut self.file {
            Some(f) => {
                use std::io::Seek;
                f.set_len(0)
                    .and_then(|()| f.seek(std::io::SeekFrom::Start(0)).map(drop))
                    .with_context(|| format!("empty {}", self.path.display()))?;
            }
            None => {
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&self.path)
                    .map_err(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            anyhow!(
                                "{} appeared while downloading (planetore did not make it); it \
                                 is left as it is",
                                self.path.display()
                            )
                        } else {
                            anyhow::Error::new(e).context(format!("create {}", self.path.display()))
                        }
                    })?;
                self.file = Some(f);
            }
        }
        Ok(())
    }

    /// The file to append to (made if not yet)
    fn writer(&mut self) -> Result<&mut std::fs::File> {
        if self.file.is_none() {
            self.create()?;
        } else {
            self.check()?;
        }
        let f = self.file.as_mut().expect("made above");
        use std::io::Seek;
        f.seek(std::io::SeekFrom::End(0))
            .with_context(|| format!("write {}", self.path.display()))?;
        Ok(f)
    }

    /// Removes the file from its path if it is still this one (something else put there is
    /// left); afterwards this part is not made
    pub fn remove(&mut self) -> Result<()> {
        if let Some(id) = self.id() {
            remove_if_same(&self.path, id)
                .with_context(|| format!("remove {}", self.path.display()))?;
        }
        self.file = None;
        Ok(())
    }

    /// Moves the file to `dest` (which must not be there) if the path holds this file, of `len`
    /// bytes
    pub fn rename_to(&mut self, dest: &Path, len: u64) -> Result<()> {
        self.check_len(len)?;
        let id = self.id();
        std::fs::rename(&self.path, dest)
            .with_context(|| format!("move the download to {}", dest.display()))?;
        self.file = None;
        // Replaced in the instant between the check and the move
        if FileId::at(dest)? != id {
            anyhow::bail!(
                "{} was replaced by something else while it was moved to {}; {} is not the download",
                self.path.display(),
                dest.display(),
                dest.display()
            );
        }
        Ok(())
    }
}

/// `Content-Range: bytes first-last/total` (total `None` for `*`)
pub fn content_range(r: &Response) -> Option<(u64, u64, Option<u64>)> {
    let v = r.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    let (range, total) = v.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    (a <= b && total.is_none_or(|t| b < t)).then_some((a, b, total))
}

fn download_once(
    client: &Client,
    url: &str,
    part: &mut Part,
    head: Option<&Expected>,
    of_part: &mut Option<Expected>,
    record: &mut dyn FnMut(Option<&Expected>) -> Result<()>,
) -> std::result::Result<(), Restart> {
    let shown = shown(url);
    // Continued only when the bytes are known to be of a version that can be confirmed
    part.check().map_err(Failure::Fatal)?;
    let have = match of_part {
        Some(_) => part.len(),
        None => 0,
    };
    let mut req = client.get(url);
    if have > 0 {
        req = req.header(RANGE, format!("bytes={have}-"));
        if let Some(v) = of_part.as_ref().and_then(Expected::if_range) {
            req = req.header(IF_RANGE, v);
        }
    }
    let mut r = req.send().map_err(|e| request_failure(url, e))?;
    let status = r.status();
    if have > 0 && status == StatusCode::RANGE_NOT_SATISFIABLE {
        return Err(Restart::Yes(format!(
            "the server has no bytes after the {have} already downloaded"
        )));
    }
    if !status.is_success() {
        return Err(status_failure(url, status).into());
    }
    // (offset the body starts at, bytes the body should have, size of the whole file)
    let (start, body_len, total) = if status == StatusCode::PARTIAL_CONTENT {
        // Appended only to bytes of a known version, whose size is known
        let Some(e) = of_part.as_ref().filter(|_| have > 0) else {
            return Err(Failure::Fatal(anyhow!(
                "{shown}: the server sent part of the file without being asked"
            ))
            .into());
        };
        let Some((a, b, total)) = content_range(&r) else {
            return Err(Restart::Yes(
                "the server's answer to the range request has no valid Content-Range".into(),
            ));
        };
        if a != have {
            return Err(Restart::Yes(format!(
                "asked for the bytes from {have} but the server sent {a}-{b}"
            )));
        }
        if let Some(why) = e.mismatch(&Expected::of(&r)) {
            return Err(Restart::Yes(why));
        }
        let total = match (e.len, total) {
            (Some(want), Some(got)) if want != got => {
                return Err(Restart::Yes(format!(
                    "the server's file changed (size {want} -> {got})"
                )));
            }
            (want, got) => match got.or(want) {
                Some(t) => t,
                None => {
                    return Err(Restart::Yes(
                        "the size of the server's file is not known".into(),
                    ));
                }
            },
        };
        if r.content_length().is_some_and(|n| n != b - a + 1) {
            return Err(Restart::Yes(format!(
                "Content-Length does not match Content-Range {a}-{b}"
            )));
        }
        (have, Some(b - a + 1), Some(total))
    } else {
        if have > 0 {
            log::warn!(
                "{shown}: the server sent the whole file (it changed, or ranges are not supported); starting over"
            );
        }
        // The whole file: of the size `head` gave, if any. The bytes must reach it; an answer of
        // another size, or without one and of another version, is not trusted
        let got = Expected::of(&r);
        let recorded = head.and_then(|e| e.len);
        if let (Some(want), Some(len)) = (recorded, got.len)
            && want != len
        {
            return Err(Failure::Fatal(anyhow!(
                "{shown}: the server's file changed while downloading (size {want} -> {len}); run again"
            ))
            .into());
        }
        if got.len.is_none()
            && recorded.is_some()
            && let Some(why) = head.and_then(|e| e.changed(&got))
        {
            return Err(
                Failure::Fatal(anyhow!("{shown}: {why} while downloading; run again")).into(),
            );
        }
        let total = got.len.or(recorded);
        // From here `part` holds this answer's bytes: of its version (its own validators, which
        // may not be those `head` gave), continued only if they tell it apart
        *of_part = None;
        part.create().map_err(Failure::Fatal)?;
        let version = Expected { len: total, ..got };
        let version = version.can_resume().then_some(version);
        record(version.as_ref()).map_err(Failure::Fatal)?;
        *of_part = version;
        (0, got.len, total)
    };
    let path = part.path().to_path_buf();
    let out = part.writer().map_err(Failure::Fatal)?;
    let mut progress = Progress::new(start, total);
    let mut buf = vec![0u8; 1 << 16];
    // Never write past what the body should have
    let mut left = body_len.unwrap_or(u64::MAX);
    while left > 0 {
        let want = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = r.read(&mut buf[..want]).map_err(|e| {
            Failure::Transient(read_error(e).context(format!("read {shown} (connection lost?)")))
        })?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .with_context(|| format!("write {}", path.display()))
            .map_err(Failure::Fatal)?;
        progress.add(n as u64);
        left -= n as u64;
    }
    out.flush()
        .with_context(|| format!("write {}", path.display()))
        .map_err(Failure::Fatal)?;
    progress.finish();
    let done = progress.done;
    if let Some(n) = body_len
        && done - start != n
    {
        // What arrived is at the right offsets: the next attempt continues after it
        return Err(Failure::Transient(anyhow!(
            "{shown}: got {} of {n} bytes (connection lost?)",
            done - start
        ))
        .into());
    }
    if let Some(total) = total
        && done != total
    {
        if done > total {
            return Err(Restart::Yes(format!(
                "got {done} bytes of a {total}-byte file"
            )));
        }
        return Err(Failure::Transient(anyhow!(
            "{shown}: the server sent bytes up to {done} of {total}"
        ))
        .into());
    }
    Ok(())
}

/// Progress line on a terminal (bytes, percentage, speed), updated every half second
struct Progress {
    done: u64,
    total: Option<u64>,
    first: u64,
    started: Instant,
    shown: Option<Instant>,
    on: bool,
}

impl Progress {
    fn new(done: u64, total: Option<u64>) -> Self {
        Self {
            done,
            total,
            first: done,
            started: Instant::now(),
            shown: None,
            on: std::io::stderr().is_terminal(),
        }
    }

    fn add(&mut self, n: u64) {
        self.done += n;
        if self.on
            && self
                .shown
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.shown = Some(Instant::now());
            self.show();
        }
    }

    fn show(&self) {
        let mib = |b: u64| b as f64 / (1 << 20) as f64;
        let secs = self.started.elapsed().as_secs_f64().max(1e-3);
        let rate = mib(self.done - self.first) / secs;
        let line = match self.total {
            Some(t) if t > 0 => format!(
                "{:.1} / {:.1} MiB ({:.0}%), {rate:.1} MiB/s",
                mib(self.done),
                mib(t),
                self.done as f64 * 100.0 / t as f64
            ),
            _ => format!("{:.1} MiB, {rate:.1} MiB/s", mib(self.done)),
        };
        eprint!("\r\x1b[K{line}");
    }

    fn finish(&self) {
        if self.on && self.shown.is_some() {
            self.show();
            eprintln!();
        }
    }
}

#[cfg(test)]
pub mod test_server {
    //! HTTP server on 127.0.0.1 serving files from a directory (GET / HEAD, Range, ETag), for
    //! tests

    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;

    /// Serves `dir`; returns its base URL (`http://127.0.0.1:PORT`)
    pub fn serve_dir(dir: PathBuf) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let dir = dir.clone();
                std::thread::spawn(move || handle(stream, &dir));
            }
        });
        base
    }

    fn handle(mut stream: std::net::TcpStream, dir: &std::path::Path) {
        let mut r = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if r.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let mut range = None;
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("range")
                && let Some(from) = v.trim().strip_prefix("bytes=")
                && let Some((a, _)) = from.split_once('-')
            {
                range = a.parse::<usize>().ok();
            }
        }
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("/").trim_start_matches('/');
        let path = path.split('?').next().unwrap_or("");
        let Ok(data) = std::fs::read(dir.join(path)) else {
            let _ = write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            return;
        };
        let etag = format!(
            "\"{:x}\"",
            data.iter()
                .fold(data.len() as u64, |h, &b| h.wrapping_mul(31) ^ u64::from(b))
        );
        let (status, body, extra) = match range {
            Some(a) if a >= data.len() => (
                "416 Range Not Satisfiable",
                &data[..0],
                format!("Content-Range: bytes */{}\r\n", data.len()),
            ),
            Some(a) => (
                "206 Partial Content",
                &data[a..],
                format!(
                    "Content-Range: bytes {a}-{}/{}\r\n",
                    data.len() - 1,
                    data.len()
                ),
            ),
            None => ("200 OK", &data[..], String::new()),
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nETag: {etag}\r\n{extra}Connection: close\r\n\r\n",
            body.len()
        );
        if method != "HEAD" {
            let _ = stream.write_all(body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Expected that parses
    fn ex(text: &str) -> Expected {
        Expected::parse(text).unwrap()
    }

    /// [`download`] of a file whose bytes in `part` are of `e`, also the version HEAD gave
    fn resume(url: &str, part: &Path, e: &Expected) -> Result<()> {
        download(url, &mut Part::at(part)?, Some(e), Some(e), &mut |_| Ok(()))
    }

    #[test]
    fn versions_need_a_validator_to_resume() {
        let mut h = HeaderMap::new();
        assert_eq!(Expected::of_headers(&h), Expected::default());
        h.insert(CONTENT_LENGTH, "10".parse().unwrap());
        // A length alone checks a whole download, but cannot continue one
        assert_eq!(Expected::of_headers(&h).lines(), "content-length: 10");
        assert!(!ex("content-length: 10").can_resume());
        assert!(!ex("content-length: 10\netag: W/\"a\"").can_resume());
        h.insert(ETAG, "\"a\"".parse().unwrap());
        h.insert(
            LAST_MODIFIED,
            "Mon, 01 Jan 2024 00:00:00 GMT".parse().unwrap(),
        );
        let lines = Expected::of_headers(&h).lines();
        assert_eq!(
            lines,
            "content-length: 10\netag: \"a\"\nlast-modified: Mon, 01 Jan 2024 00:00:00 GMT"
        );
        assert_eq!(ex(&lines), Expected::of_headers(&h));
        assert!(ex(&lines).can_resume());
        let placed = Expected {
            location: Some("ab".repeat(32)),
            ..ex(&lines)
        };
        assert_eq!(ex(&placed.lines()), placed);
        // Anything else is not a version
        for bad in [
            "location-sha256: abc",
            "location-sha256: ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB",
            "etag",
            "etag: ",
            "size: 10",
            "content-length: ten",
            "etag: a\netag: b",
            "\netag: a",
        ] {
            assert_eq!(Expected::parse(bad), None, "{bad:?}");
        }
        assert_eq!(Expected::parse(""), Some(Expected::default()));
    }

    /// Where a file comes from: the URL with its query, but without user info, fragment and, in a
    /// signed URL, the parameters of the signature
    #[test]
    fn places_keep_their_query_but_not_their_signature() {
        let at = |u: &str| location_of(&reqwest::Url::parse(u).unwrap());
        let plain = at("https://h.example/f.pbf");
        let hash = |u: &str| {
            use sha2::Digest;
            sha2::Sha256::digest(u.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(plain, hash("https://h.example/f.pbf"));
        for same in [
            "https://user:pw@h.example/f.pbf#part",
            "https://h.example/f.pbf?signature=abc",
            "https://h.example/f.pbf?Signature=a&Expires=1&Key-Pair-Id=k",
            "https://h.example/f.pbf?X-Amz-Algorithm=A&X-Amz-Credential=c&X-Amz-Date=d&X-Amz-Expires=9&X-Amz-SignedHeaders=host&X-Amz-Signature=s",
            "https://h.example/f.pbf?X-Goog-Date=d&X%2DGoog%2DSignature=s",
            "https://h.example/f.pbf?sv=1&se=2&sr=b&sp=r&sig=s",
        ] {
            assert_eq!(at(same), plain, "{same}");
        }
        for other in [
            "https://h.example/f.pbf?edition=A",
            "https://h.example/f.pbf?edition=A&signature=s",
            // Without a signature, parameters that may go with one are kept too
            "https://h.example/f.pbf?expires=1",
            "https://h.example/f.pbf?sv=1",
            "https://h.example/g.pbf",
        ] {
            assert_ne!(at(other), plain, "{other}");
        }
        assert_eq!(
            at("https://h.example/f.pbf?edition=A&signature=1&expires=1"),
            at("https://h.example/f.pbf?edition=A&signature=2&expires=2")
        );
        assert_ne!(
            at("https://h.example/f.pbf?edition=A&signature=1"),
            at("https://h.example/f.pbf?edition=B&signature=1")
        );
    }

    #[test]
    fn retries_only_transient_failures() {
        let mut n = 0;
        let r: Result<()> = retry(0, || {
            n += 1;
            Err(Failure::Fatal(anyhow!("no")))
        });
        assert!(r.is_err() && n == 1);
        assert!(transient_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!transient_status(StatusCode::NOT_FOUND));
    }

    #[test]
    fn downloads_and_continues() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.path().join("f.bin"), &data).unwrap();
        let base = test_server::serve_dir(dir.path().to_path_buf());
        let url = format!("{base}/f.bin");
        assert_eq!(get_bytes(&url).unwrap(), data);
        let expected = version(&url).unwrap();
        assert_eq!(expected.len, Some(200_000));
        let part = dir.path().join("part");
        // The version of the bytes written is recorded before them (the file is empty then)
        let mut recorded = Vec::new();
        download(
            &url,
            &mut Part::at(&part).unwrap(),
            Some(&expected),
            None,
            &mut |v| {
                recorded.push((v.cloned(), std::fs::metadata(&part).map_or(0, |m| m.len())));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);
        assert_eq!(recorded, [(Some(expected.clone()), 0)]);
        // Continue from the first half
        std::fs::write(&part, &data[..50_000]).unwrap();
        resume(&url, &part, &expected).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);
        // Longer than the file: the server cannot continue, so start over
        let mut long = data.clone();
        long.extend_from_slice(b"extra");
        std::fs::write(&part, &long).unwrap();
        resume(&url, &part, &expected).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);
        let e = format!("{:#}", get_bytes(&format!("{base}/missing")).unwrap_err());
        assert!(e.contains("HTTP 404"), "{e}");
    }

    /// Server answering each request with `respond(start of the Range asked for)`:
    /// (status, extra headers, body)
    fn scripted(
        respond: impl Fn(Option<u64>) -> (&'static str, String, Vec<u8>) + Send + Sync + 'static,
    ) -> String {
        scripted_with(true, respond)
    }

    /// Like [`scripted`]; without `content_length` the body ends with the connection
    fn scripted_with(
        content_length: bool,
        respond: impl Fn(Option<u64>) -> (&'static str, String, Vec<u8>) + Send + Sync + 'static,
    ) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let respond = std::sync::Arc::new(respond);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut r = BufReader::new(stream.try_clone().unwrap());
                let mut start = None;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("range")
                    {
                        start = v
                            .trim()
                            .trim_start_matches("bytes=")
                            .trim_end_matches('-')
                            .parse()
                            .ok();
                    }
                }
                let (status, headers, body) = respond(start);
                let length = if content_length {
                    format!("Content-Length: {}\r\n", body.len())
                } else {
                    String::new()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\n{length}{headers}Connection: close\r\n\r\n"
                );
                let _ = stream.write_all(&body);
            }
        });
        url
    }

    /// 297 bytes (three 99-byte lines), the first 99 already downloaded
    fn three_lines() -> Vec<u8> {
        (0..3)
            .flat_map(|i| {
                let mut l = vec![b'a' + i as u8; 98];
                l.push(b'\n');
                l
            })
            .collect()
    }

    #[test]
    fn continuations_must_follow_the_bytes_downloaded() {
        let data = three_lines();
        let expected = Expected {
            etag: Some("\"v1\"".into()),
            len: Some(297),
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part");
        let range = |data: &[u8], a: usize, b: usize, etag: &str| {
            (
                "206 Partial Content",
                format!("Content-Range: bytes {a}-{b}/297\r\nETag: {etag}\r\n"),
                data[a..=b].to_vec(),
            )
        };
        let whole = |data: &[u8]| ("200 OK", "ETag: \"v1\"\r\n".to_string(), data.to_vec());

        // Only part of the rest (99-197 of 297): continue for the rest, never finish early
        let d = data.clone();
        let url = scripted(move |start| match start {
            Some(99) => range(&d, 99, 197, "\"v1\""),
            Some(a) => range(&d, a as usize, 296, "\"v1\""),
            None => whole(&d),
        });
        std::fs::write(&part, &data[..99]).unwrap();
        resume(&url, &part, &expected).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);

        // The server never sends the end: fail, keeping only bytes at their right offsets
        let d = data.clone();
        let url = scripted(move |start| match start {
            Some(a) => range(&d, a as usize, a as usize + 9, "\"v1\""),
            None => whole(&d),
        });
        std::fs::write(&part, &data[..99]).unwrap();
        let e = format!("{:#}", resume(&url, &part, &expected).unwrap_err());
        assert!(e.contains("up to"), "{e}");
        let got = std::fs::read(&part).unwrap();
        assert!(got.len() < 297 && data.starts_with(&got), "{}", got.len());

        // A range that does not start where the file ends, another version or another size:
        // nothing is appended, the whole file is fetched again
        for bad in 0..3 {
            let d = data.clone();
            let url = scripted(move |start| match (start, bad) {
                (Some(_), 0) => range(&d, 0, 296, "\"v1\""),
                (Some(a), 1) => range(&d, a as usize, 296, "\"v2\""),
                (Some(a), _) => (
                    "206 Partial Content",
                    format!("Content-Range: bytes {a}-296/300\r\nETag: \"v1\"\r\n"),
                    d[a as usize..].to_vec(),
                ),
                (None, _) => whole(&d),
            });
            let mut stale = data[..99].to_vec();
            stale[0] = b'X';
            std::fs::write(&part, &stale).unwrap();
            resume(&url, &part, &expected).unwrap();
            assert_eq!(std::fs::read(&part).unwrap(), data, "case {bad}");
        }

        // Changed Last-Modified on a 206 (no ETag): not appended
        let by_date = Expected {
            last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
            len: Some(297),
            ..Default::default()
        };
        let d = data.clone();
        let url = scripted(move |start| match start {
            Some(a) => (
                "206 Partial Content",
                format!(
                    "Content-Range: bytes {a}-296/*\r\nLast-Modified: Tue, 02 Jan 2024 00:00:00 GMT\r\n"
                ),
                d[a as usize..].to_vec(),
            ),
            None => (
                "200 OK",
                "Last-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\n".into(),
                d.clone(),
            ),
        });
        std::fs::write(&part, b"stale bytes of another version").unwrap();
        resume(&url, &part, &by_date).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);

        // Size unknown (`bytes 99-197/*`, no recorded length): never continued, never finished
        // early
        let no_len = Expected {
            len: None,
            ..expected.clone()
        };
        assert!(!no_len.can_resume());
        let d = data.clone();
        let url = scripted(move |start| match start {
            Some(_) => (
                "206 Partial Content",
                "Content-Range: bytes 99-197/*\r\nETag: \"v1\"\r\n".into(),
                d[99..=197].to_vec(),
            ),
            None => whole(&d),
        });
        std::fs::write(&part, &data[..99]).unwrap();
        resume(&url, &part, &no_len).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);

        // A whole-file answer shorter than the recorded size, with the same ETag: an error
        let d = data.clone();
        let url = scripted(move |_| ("200 OK", "ETag: \"v1\"\r\n".into(), d[..200].to_vec()));
        std::fs::remove_file(&part).unwrap();
        let e = format!("{:#}", resume(&url, &part, &expected).unwrap_err());
        assert!(e.contains("changed"), "{e}");
        // No validators at all, HEAD said 297: a shorter answer (declared or not) is never
        // complete
        let len_only = ex("content-length: 297");
        for declared in [true, false] {
            let d = data.clone();
            let url = scripted_with(declared, move |_| {
                ("200 OK", String::new(), d[..198].to_vec())
            });
            let _ = std::fs::remove_file(&part);
            assert!(
                resume(&url, &part, &len_only).is_err(),
                "declared {declared}"
            );
        }
        // A weak ETag only, same on HEAD and GET, the whole file: accepted (never continued)
        let weak = ex("content-length: 297\netag: W/\"w\"");
        let d = data.clone();
        let url = scripted(move |_| ("200 OK", "ETag: W/\"w\"\r\n".into(), d.clone()));
        std::fs::write(&part, &data[..99]).unwrap();
        resume(&url, &part, &weak).unwrap();
        assert_eq!(std::fs::read(&part).unwrap(), data);
    }

    /// The bytes kept are those of one answer's version: a cut-short whole-file answer of another
    /// version than HEAD gave, or one that cannot be told apart, is never continued with the
    /// bytes of another version
    #[test]
    fn bytes_are_continued_only_with_their_own_version() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let a = three_lines();
        let b: Vec<u8> = a.iter().map(|c| c.to_ascii_uppercase()).collect();
        let date = "Last-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n";
        let head = ex("content-length: 297\netag: \"v1\"");
        let weak_head =
            ex("content-length: 297\netag: W/\"v1\"\nlast-modified: Wed, 21 Oct 2015 07:28:00 GMT");
        // (case, HEAD, first answer's headers and body; later answers are A, ranges of version
        // `later_tag`)
        let cases = [
            (
                "other version",
                &head,
                "ETag: \"v2\"\r\n".to_string(),
                &b,
                "\"v1\"",
            ),
            ("no validator", &head, String::new(), &b, "\"v1\""),
            (
                "weak ETag changes",
                &weak_head,
                format!("ETag: W/\"v1\"\r\n{date}"),
                &a,
                "W/\"v2\"",
            ),
        ];
        for (case, head, first, first_body, later_tag) in cases {
            let calls = AtomicUsize::new(0);
            let (a, b) = (a.clone(), b.clone());
            let first_body = first_body.clone();
            let url = scripted_with(false, move |start| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                match (n, start) {
                    // Cut short after 99 bytes
                    (0, _) => (
                        "200 OK",
                        format!("Content-Length: 297\r\n{first}"),
                        first_body[..99].to_vec(),
                    ),
                    // The rest of B (in the weak-ETag case, of another version than the first
                    // answer's), or of A: appending it would mix versions either way
                    (_, Some(s)) => {
                        let rest = if later_tag == "W/\"v2\"" { &b } else { &a };
                        (
                            "206 Partial Content",
                            format!(
                                "Content-Length: {}\r\nContent-Range: bytes {s}-296/297\r\nETag: {later_tag}\r\n{date}",
                                297 - s
                            ),
                            rest[s as usize..].to_vec(),
                        )
                    }
                    (_, None) => (
                        "200 OK",
                        format!("Content-Length: 297\r\nETag: {later_tag}\r\n{date}"),
                        a.clone(),
                    ),
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let part = dir.path().join("part");
            let mut recorded = Vec::new();
            download(
                &url,
                &mut Part::at(&part).unwrap(),
                Some(head),
                None,
                &mut |v| {
                    recorded.push(v.cloned());
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(std::fs::read(&part).unwrap(), three_lines(), "{case}");
            // What was recorded for the first bytes is the first answer's version, not HEAD's
            if case != "weak ETag changes" {
                assert_ne!(recorded.first().unwrap().as_ref(), Some(head), "{case}");
            }
        }
    }

    /// A redirect that now leads elsewhere: the bytes from the first place are not continued
    /// with those of the other, even when their validators and size agree
    #[test]
    fn continuations_come_from_the_same_place() {
        use std::io::{BufRead, BufReader};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let a = three_lines();
        let b: Vec<u8> = a.iter().map(|c| c.to_ascii_uppercase()).collect();
        // (first place, second place, whether they are one file): another path, another query
        // (also with a signature), or only another signature
        for (one, two, same_file) in [
            ("/one", "/two", false),
            ("/f?edition=A", "/f?edition=B", false),
            (
                "/f?edition=A&X-Amz-Signature=1",
                "/f?edition=B&X-Amz-Signature=2",
                false,
            ),
            (
                "/f?signature=1&expires=10",
                "/f?signature=2&expires=20",
                true,
            ),
            (
                "/f?X-Amz-Date=1&X-Amz-Signature=1",
                "/f?X-Amz-Date=2&X%2DAmz%2DSignature=2",
                true,
            ),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let (sa, sb) = (a.clone(), if same_file { a.clone() } else { b.clone() });
            let ranges = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = ranges.clone();
            std::thread::spawn(move || {
                let redirects = AtomicUsize::new(0);
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut r = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    r.read_line(&mut first).unwrap_or(0);
                    let mut from = 0usize;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.eq_ignore_ascii_case("range")
                        {
                            from = v
                                .trim()
                                .trim_start_matches("bytes=")
                                .trim_end_matches('-')
                                .parse()
                                .unwrap_or(0);
                        }
                    }
                    let path = first.split_whitespace().nth(1).unwrap_or("");
                    // Same ETag, date and size at both places
                    let same = "ETag: \"v1\"\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n";
                    if path == "/latest" {
                        let to = if redirects.fetch_add(1, Ordering::SeqCst) == 0 {
                            one
                        } else {
                            two
                        };
                        let _ = write!(
                            stream,
                            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                    } else if path == one {
                        // Cut short after 99 bytes
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: 297\r\n{same}Connection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(&sa[..99]);
                    } else {
                        seen.lock().unwrap().push(from);
                        let status = if from > 0 {
                            format!("206 Partial Content\r\nContent-Range: bytes {from}-296/297")
                        } else {
                            "200 OK".into()
                        };
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{same}Connection: close\r\n\r\n",
                            297 - from
                        );
                        let _ = stream.write_all(&sb[from..]);
                    }
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let part = dir.path().join("part");
            let url = format!("{base}/latest");
            download(&url, &mut Part::at(&part).unwrap(), None, None, &mut |_| {
                Ok(())
            })
            .unwrap();
            let ranges = ranges.lock().unwrap().clone();
            if same_file {
                // Continued after the 99 bytes
                assert_eq!(std::fs::read(&part).unwrap(), a, "{two}");
                assert_eq!(ranges, [99], "{two}");
            } else {
                // Asked to continue, then started over at the other place
                assert_eq!(std::fs::read(&part).unwrap(), b, "{two}");
                assert_eq!(ranges.last(), Some(&0), "{two}");
            }
        }
    }

    #[test]
    fn urls_are_shown_without_credentials() {
        assert_eq!(
            shown("https://u:p@example.com/a/b.zip?X-Amz-Signature=s&t=1"),
            "https://example.com/a/b.zip?…"
        );
        assert_eq!(shown("http://example.com"), "http://example.com");
        assert_eq!(
            shown("https://example.com/a#frag"),
            "https://example.com/a?…"
        );
    }

    #[test]
    fn parses_versions_and_ranges() {
        let e = ex("content-length: 10\netag: W/\"a\"\nlast-modified: Mon");
        assert_eq!(e.len, Some(10));
        // Weak ETags cannot be used with If-Range
        assert_eq!(e.if_range(), Some("Mon"));
    }
}
