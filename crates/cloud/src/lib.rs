//! Object storage outputs (`s3://bucket/key`, `gs://bucket/key`) for planetore.
//!
//! Register [`ObjectStorage`] with `planetore_core::output::set_remote` to let every command
//! that writes tiles write to a bucket. Credentials come from the environment as in
//! `object_store` (`AWS_*`, `GOOGLE_*`, instance metadata, gcloud application default
//! credentials).
//!
//! A PMTiles archive is streamed with a multipart upload: its header and root directory are only
//! known at the end, so the first part (which holds them) is kept in memory and uploaded last,
//! while later parts are uploaded as they fill. The output never needs local disk.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use object_store::multipart::{MultipartStore, PartId};
use object_store::path::Path as ObjPath;
use object_store::{
    Attribute, Attributes, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload,
};
use planetore_core::output::{ObjectHeaders, Remote, Uploader};
use planetore_core::pmtiles::Sink;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

/// Object store that also takes multipart uploads with explicit part numbers.
pub trait Backend: ObjectStore + MultipartStore {}
impl<T: ObjectStore + MultipartStore> Backend for T {}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("planetore-upload")
            .enable_all()
            .build()
            .expect("start the upload runtime")
    })
}

/// `s3://` and `gs://` outputs, one client per bucket.
#[derive(Default)]
pub struct ObjectStorage {
    stores: Mutex<HashMap<String, Arc<dyn Backend>>>,
}

impl ObjectStorage {
    pub fn new() -> Self {
        Self::default()
    }

    fn open(&self, url: &str) -> Result<(Arc<dyn Backend>, String)> {
        let (scheme, rest) = url
            .split_once("://")
            .with_context(|| format!("{url}: not a URL"))?;
        let (bucket, key) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.is_empty() {
            bail!("{url}: no bucket name");
        }
        let id = format!("{scheme}://{bucket}");
        let mut stores = self.stores.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = stores.get(&id) {
            return Ok((s.clone(), key.to_string()));
        }
        let store: Arc<dyn Backend> = match scheme {
            "s3" => Arc::new(s3(bucket)?),
            "gs" => Arc::new(
                object_store::gcp::GoogleCloudStorageBuilder::from_env()
                    .with_bucket_name(bucket)
                    .build()
                    .with_context(|| format!("{id}: set up Google Cloud Storage"))?,
            ),
            _ => bail!("{url}: unsupported scheme (use s3:// or gs://)"),
        };
        stores.insert(id, store.clone());
        Ok((store, key.to_string()))
    }
}

fn s3(bucket: &str) -> Result<object_store::aws::AmazonS3> {
    use object_store::aws::{AmazonS3Builder, AmazonS3ConfigKey};
    let mut b = AmazonS3Builder::from_env().with_bucket_name(bucket);
    // Without a region (and a custom endpoint), ask S3 where the bucket is instead of failing
    // with a redirect from us-east-1.
    let unset = |k: AmazonS3ConfigKey| b.get_config_value(&k).is_none();
    if unset(AmazonS3ConfigKey::Region)
        && unset(AmazonS3ConfigKey::Endpoint)
        && unset(AmazonS3ConfigKey::S3Endpoint)
    {
        let region = runtime()
            .block_on(object_store::aws::resolve_bucket_region(
                bucket,
                &Default::default(),
            ))
            .with_context(|| {
                format!("s3://{bucket}: find the bucket's region (or set AWS_REGION)")
            })?;
        b = b.with_region(region);
    }
    b.build()
        .with_context(|| format!("s3://{bucket}: set up S3"))
}

fn obj_path(url: &str, key: &str) -> Result<ObjPath> {
    if key.is_empty() || key.ends_with('/') {
        bail!("{url}: give an object name after the bucket (e.g. s3://bucket/tiles.pmtiles)");
    }
    ObjPath::parse(key).with_context(|| format!("{url}: bad object name"))
}

/// Prefix for a directory output (`tiles/` of `s3://bucket/tiles/`; empty for the bucket root).
fn prefix(url: &str, key: &str) -> Result<String> {
    let key = key.trim_end_matches('/');
    if key.is_empty() {
        return Ok(String::new());
    }
    ObjPath::parse(key).with_context(|| format!("{url}: bad prefix"))?;
    Ok(format!("{key}/"))
}

impl Remote for ObjectStorage {
    fn create(&self, url: &str) -> Result<Box<dyn Sink>> {
        let (store, key) = self.open(url)?;
        Ok(Box::new(MultipartSink::new(
            store,
            obj_path(url, &key)?,
            url.to_string(),
            PART_SIZE,
        )))
    }

    fn head(&self, url: &str, len: usize) -> Result<Option<Vec<u8>>> {
        let (store, key) = self.open(url)?;
        let path = obj_path(url, &key)?;
        runtime().block_on(async {
            let meta = match store.head(&path).await {
                Ok(m) => m,
                Err(object_store::Error::NotFound { .. }) => return Ok(None),
                Err(e) => return Err(e).with_context(|| format!("look up {url}")),
            };
            let n = meta.size.min(len as u64);
            if n == 0 {
                return Ok(Some(Vec::new()));
            }
            let b = store
                .get_range(&path, 0..n)
                .await
                .with_context(|| format!("read {url}"))?;
            Ok(Some(b.to_vec()))
        })
    }

    fn has_objects_under(&self, url: &str) -> Result<bool> {
        use futures::StreamExt;
        let (store, key) = self.open(url)?;
        let prefix = prefix(url, &key)?;
        let p = (!prefix.is_empty()).then(|| ObjPath::from(prefix.trim_end_matches('/')));
        runtime().block_on(async {
            match store.list(p.as_ref()).next().await {
                None => Ok(false),
                Some(Ok(_)) => Ok(true),
                Some(Err(e)) => Err(e).with_context(|| format!("list {url}")),
            }
        })
    }

    fn uploader(&self, url: &str) -> Result<Box<dyn Uploader>> {
        let (store, key) = self.open(url)?;
        Ok(Box::new(ObjectUploader {
            store,
            prefix: prefix(url, &key)?,
            url: url.to_string(),
            tasks: VecDeque::new(),
        }))
    }
}

/// Size of the first parts. S3 and GCS need at least 5 MiB for every part but the last.
const PART_SIZE: usize = 16 << 20;

/// Size of part `idx` (0-based). Parts grow so that 10,000 parts (the S3 limit) reach far beyond
/// planet size: `base` for the first 1,000 parts (16 GiB), then doubling every 1,000 parts.
fn part_size(idx: usize, base: usize) -> usize {
    base << (idx / 1000).min(6)
}

/// Bytes of parts uploading at once (at least two parts).
const INFLIGHT_BYTES: usize = 256 << 20;

/// Streams an object with a multipart upload, keeping the first part for [`Sink::commit`].
struct MultipartSink {
    store: Arc<dyn Backend>,
    path: ObjPath,
    url: String,
    part_base: usize,
    /// Part 0, uploaded at commit after the head is written into it.
    first: Vec<u8>,
    first_full: bool,
    /// Part being filled (its index is `parts.len()`).
    cur: Vec<u8>,
    upload: Option<String>,
    /// Ids of parts started so far, by index (part 0 stays `None` until commit).
    parts: Vec<Option<PartId>>,
    inflight: VecDeque<(usize, usize, JoinHandle<object_store::Result<PartId>>)>,
    inflight_bytes: usize,
    total: u64,
    /// Aborts the multipart upload if the process is stopped by a signal.
    cleanup: Option<planetore_core::cleanup::RegisteredAction>,
}

impl MultipartSink {
    fn new(store: Arc<dyn Backend>, path: ObjPath, url: String, part_base: usize) -> Self {
        Self {
            store,
            path,
            url,
            part_base,
            first: Vec::new(),
            first_full: false,
            cur: Vec::new(),
            upload: None,
            parts: vec![None],
            inflight: VecDeque::new(),
            inflight_bytes: 0,
            total: 0,
            cleanup: None,
        }
    }

    fn upload_id(&mut self) -> Result<String> {
        if let Some(id) = &self.upload {
            return Ok(id.clone());
        }
        let (store, path) = (self.store.clone(), self.path.clone());
        let id = runtime()
            .block_on(store.create_multipart_opts(&path, PutMultipartOptions::default()))
            .with_context(|| format!("start uploading {}", self.url))?;
        let (abort_id, url) = (id.clone(), self.url.clone());
        self.cleanup = Some(planetore_core::cleanup::RegisteredAction::new(move || {
            runtime()
                .block_on(store.abort_multipart(&path, &abort_id))
                .ok()
                .map(|_| format!("aborted the upload of {url}"))
        }));
        self.upload = Some(id.clone());
        Ok(id)
    }

    fn start_part(&mut self, idx: usize, data: Vec<u8>) -> Result<()> {
        let id = self.upload_id()?;
        let (store, path) = (self.store.clone(), self.path.clone());
        let len = data.len();
        let task = runtime().spawn(async move {
            store
                .put_part(&path, &id, idx, PutPayload::from(data))
                .await
        });
        self.inflight.push_back((idx, len, task));
        self.inflight_bytes += len;
        while self.inflight.len() > 2 && self.inflight_bytes > INFLIGHT_BYTES {
            self.wait_one()?;
        }
        Ok(())
    }

    fn wait_one(&mut self) -> Result<()> {
        let Some((idx, len, task)) = self.inflight.pop_front() else {
            return Ok(());
        };
        self.inflight_bytes -= len;
        let part = runtime()
            .block_on(task)
            .context("upload task failed")?
            .with_context(|| format!("upload part {} of {}", idx + 1, self.url))?;
        self.parts[idx] = Some(part);
        Ok(())
    }

    fn append(&mut self, mut buf: &[u8]) -> Result<()> {
        self.total += buf.len() as u64;
        while !buf.is_empty() {
            let idx = if self.first_full { self.parts.len() } else { 0 };
            let size = part_size(idx, self.part_base);
            let target = if idx == 0 {
                &mut self.first
            } else {
                &mut self.cur
            };
            if target.capacity() == 0 {
                target.reserve_exact(size);
            }
            let n = (size - target.len()).min(buf.len());
            target.extend_from_slice(&buf[..n]);
            buf = &buf[n..];
            if target.len() < size {
                continue;
            }
            if idx == 0 {
                self.first_full = true;
            } else {
                let data = std::mem::take(&mut self.cur);
                self.parts.push(None);
                self.start_part(idx, data)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self, head: &[u8]) -> Result<u64> {
        let first = if self.first.len() >= head.len() {
            let mut first = std::mem::take(&mut self.first);
            first[..head.len()].copy_from_slice(head);
            first
        } else {
            bail!(
                "{}: the head ({} bytes) is longer than what was written",
                self.url,
                head.len()
            );
        };
        if self.upload.is_none() && self.cur.is_empty() {
            // Small output: one plain upload.
            let (store, path) = (self.store.clone(), self.path.clone());
            runtime()
                .block_on(store.put(&path, PutPayload::from(first)))
                .with_context(|| format!("upload {}", self.url))?;
            return Ok(self.total);
        }
        if !self.cur.is_empty() {
            let idx = self.parts.len();
            let data = std::mem::take(&mut self.cur);
            self.parts.push(None);
            self.start_part(idx, data)?;
        }
        self.start_part(0, first)?;
        while !self.inflight.is_empty() {
            self.wait_one()?;
        }
        let parts = self
            .parts
            .iter_mut()
            .map(|p| p.take().context("a part was not uploaded"))
            .collect::<Result<Vec<_>>>()?;
        let id = self.upload.clone().context("no upload")?;
        let (store, path) = (self.store.clone(), self.path.clone());
        runtime()
            .block_on(store.complete_multipart(&path, &id, parts))
            .with_context(|| format!("finish uploading {}", self.url))?;
        self.upload = None;
        self.cleanup = None;
        Ok(self.total)
    }
}

impl Write for MultipartSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.append(buf).map_err(std::io::Error::other)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink for MultipartSink {
    fn commit(mut self: Box<Self>, head: &[u8]) -> Result<u64> {
        self.finish(head)
    }
}

impl Drop for MultipartSink {
    fn drop(&mut self) {
        // Not committed (an error or an early return): discard the uploaded parts.
        if let Some(id) = self.upload.take() {
            for (_, _, t) in self.inflight.drain(..) {
                t.abort();
            }
            let (store, path) = (self.store.clone(), self.path.clone());
            if let Err(e) = runtime().block_on(store.abort_multipart(&path, &id)) {
                log::warn!("could not abort the upload of {}: {e}", self.url);
            }
        }
    }
}

/// Uploads at once for directory outputs.
const CONCURRENT_PUTS: usize = 64;

struct ObjectUploader {
    store: Arc<dyn Backend>,
    prefix: String,
    url: String,
    tasks: VecDeque<(String, JoinHandle<object_store::Result<()>>)>,
}

impl ObjectUploader {
    fn wait_one(&mut self) -> Result<()> {
        if let Some((key, t)) = self.tasks.pop_front() {
            runtime()
                .block_on(t)
                .context("upload task failed")?
                .with_context(|| format!("upload {}{key}", self.url_prefix()))?;
        }
        Ok(())
    }

    fn url_prefix(&self) -> String {
        if self.url.ends_with('/') {
            self.url.clone()
        } else {
            format!("{}/", self.url)
        }
    }
}

impl Uploader for ObjectUploader {
    fn put(&mut self, key: String, data: Vec<u8>, headers: ObjectHeaders) -> Result<()> {
        while self.tasks.len() >= CONCURRENT_PUTS {
            self.wait_one()?;
        }
        let path = ObjPath::parse(format!("{}{key}", self.prefix))
            .with_context(|| format!("bad object name {key}"))?;
        let mut attributes = Attributes::new();
        if let Some(t) = headers.content_type {
            attributes.insert(Attribute::ContentType, t.into());
        }
        if let Some(e) = headers.content_encoding {
            attributes.insert(Attribute::ContentEncoding, e.into());
        }
        let opts = PutOptions {
            attributes,
            ..Default::default()
        };
        let store = self.store.clone();
        let task = runtime().spawn(async move {
            store
                .put_opts(&path, PutPayload::from(data), opts)
                .await
                .map(drop)
        });
        self.tasks.push_back((key, task));
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<()> {
        while !self.tasks.is_empty() {
            self.wait_one()?;
        }
        Ok(())
    }
}

impl Drop for ObjectUploader {
    fn drop(&mut self) {
        for (_, t) in self.tasks.drain(..) {
            t.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::memory::InMemory;
    use planetore_core::TileCoord;
    use planetore_core::pmtiles::{Writer, WriterOptions};

    fn read(store: &InMemory, key: &str) -> Vec<u8> {
        runtime()
            .block_on(async { store.get(&ObjPath::from(key)).await?.bytes().await })
            .unwrap()
            .to_vec()
    }

    /// Tiles with varied sizes and repeats (dedup), in tile id order.
    fn sorted_tiles(w: &mut Writer) {
        let mut tiles = Vec::new();
        let mut n = 0u64;
        for z in 0..=8u8 {
            for x in 0..(1u32 << z).min(40) {
                for y in 0..(1u32 << z).min(40) {
                    n = n
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    tiles.push((TileCoord { z, x, y }, n));
                }
            }
        }
        tiles.sort_by_key(|(t, _)| t.tile_id());
        for (t, n) in tiles {
            let len = (n >> 52) as usize;
            let data: Vec<u8> = if n % 5 == 0 {
                b"ocean".to_vec()
            } else {
                (0..len).map(|i| (i as u64 ^ n) as u8).collect()
            };
            w.add_tile(t, &data).unwrap();
        }
    }

    #[test]
    fn multipart_pmtiles_matches_local_file() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("a.pmtiles");
        let mut w = Writer::create(&local).unwrap();
        sorted_tiles(&mut w);
        let opts = WriterOptions::default();
        let (_, local_len) = w.finish_with_len(&opts).unwrap();
        let want = std::fs::read(&local).unwrap();
        assert_eq!(local_len, want.len() as u64);

        // Parts of 20 KB (the first part holds the 16 KiB head) and of 1 MB.
        for base in [20_000, 1 << 20, 64 << 20] {
            let store = Arc::new(InMemory::new());
            let sink = MultipartSink::new(
                store.clone(),
                ObjPath::from("t/a.pmtiles"),
                "mem://t/a.pmtiles".into(),
                base,
            );
            let mut w = Writer::with_sink(Box::new(sink)).unwrap();
            sorted_tiles(&mut w);
            let (_, len) = w.finish_with_len(&opts).unwrap();
            assert_eq!(len, want.len() as u64, "part size {base}");
            assert!(read(&store, "t/a.pmtiles") == want, "part size {base}");
        }
    }

    #[test]
    fn dropped_sink_leaves_no_object() {
        let store = Arc::new(InMemory::new());
        let mut sink = MultipartSink::new(
            store.clone(),
            ObjPath::from("a.pmtiles"),
            "mem://a.pmtiles".into(),
            1000,
        );
        sink.write_all(&[7u8; 5000]).unwrap();
        assert!(sink.upload.is_some());
        drop(sink);
        let r = runtime().block_on(store.head(&ObjPath::from("a.pmtiles")));
        assert!(matches!(r, Err(object_store::Error::NotFound { .. })));
    }

    #[test]
    fn part_sizes_cover_planet() {
        let total: u64 = (0..10_000).map(|i| part_size(i, PART_SIZE) as u64).sum();
        assert!(total > 1 << 40, "{total}");
        assert!(part_size(9_999, PART_SIZE) <= 1 << 30);
    }

    #[test]
    fn uploader_sets_headers() {
        let store = Arc::new(InMemory::new());
        let mut up = ObjectUploader {
            store: store.clone(),
            prefix: "tiles/".into(),
            url: "mem://b/tiles".into(),
            tasks: VecDeque::new(),
        };
        for i in 0..200 {
            let h = ObjectHeaders {
                content_type: Some("application/x-protobuf"),
                content_encoding: Some("gzip"),
            };
            up.put(format!("0/0/{i}.pbf"), vec![i as u8], h).unwrap();
        }
        Box::new(up).finish().unwrap();
        let r = runtime()
            .block_on(store.get(&ObjPath::from("tiles/0/0/7.pbf")))
            .unwrap();
        assert_eq!(
            r.attributes
                .get(&Attribute::ContentEncoding)
                .map(|v| v.as_ref()),
            Some("gzip")
        );
        assert_eq!(read(&store, "tiles/0/0/199.pbf"), vec![199]);
    }

    #[test]
    fn urls() {
        assert_eq!(prefix("s3://b", "").unwrap(), "");
        assert_eq!(prefix("s3://b/t/", "t/").unwrap(), "t/");
        assert_eq!(prefix("s3://b/t", "t").unwrap(), "t/");
        assert!(obj_path("s3://b/", "").is_err());
        assert!(obj_path("s3://b/a/", "a/").is_err());
        assert!(ObjectStorage::new().open("ftp://b/x").is_err());
        assert!(ObjectStorage::new().open("s3:///x").is_err());
    }
}
