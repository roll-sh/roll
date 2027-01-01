//! Object storage: AWS S3 (or any S3-compatible service) in production, a local directory in dev.
//!
//! Layout, per branch:
//! ```text
//! branches/<branch>/wal/<segment>.zst           completed 16 MiB WAL segments (zstd)
//! branches/<branch>/wal/<segment>.partial.zst   the segment being written, refreshed every few seconds
//! branches/<branch>/wal/<timeline>.history      timeline history files
//! branches/<branch>/base/<name>.tar.zst         base images (online backups and cold snapshots)
//! branches/<branch>/base/<name>.json            their metadata, so state can be rebuilt from S3 alone
//! ```

use crate::pages::PAGE;
use bytes::Bytes;
use futures::{FutureExt, StreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::path::Path as ObjPath;
use object_store::prefix::PrefixStore;
use object_store::signer::{Method, Signer};
use object_store::{GetOptions, GetRange, MultipartUpload, ObjectStore, ObjectStoreExt, PutPayload, PutResult, UploadPart, WriteMultipart};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Debug)]
pub enum StorageConfig {
    /// A directory on this machine (zero-setup development).
    Local(PathBuf),
    /// S3 or an S3-compatible endpoint (MinIO, R2, …). Credentials come from the usual AWS env vars,
    /// a web identity, the container credentials endpoint (task role; see
    /// [`crate::container_credentials`]) or the instance role, in the AWS SDKs' order.
    S3 { bucket: String, region: Option<String>, endpoint: Option<String>, prefix: Option<String> },
}

#[derive(Clone)]
pub struct Objects {
    store: Arc<dyn ObjectStore>,
    signer: Option<Arc<dyn Signer>>,
    pub description: String,
    durable: bool,
    /// A local directory: conditional replaces are emulated ([`Objects::put_if`]).
    local: bool,
    /// A listing can begin after a key without reading what comes before it: not in a directory, nor in
    /// a directory bucket, which doesn't sort its listings either.
    seeks: bool,
}

/// Which version of an object a conditional write expects to replace (its ETag, and its version
/// id on a versioned bucket).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectVersion {
    pub e_tag: Option<String>,
    pub version: Option<String>,
}

impl ObjectVersion {
    fn of_put(r: object_store::PutResult) -> Self {
        Self { e_tag: r.e_tag, version: r.version }
    }

    fn update(&self) -> object_store::UpdateVersion {
        object_store::UpdateVersion { e_tag: self.e_tag.clone(), version: self.version.clone() }
    }
}

/// Nothing is wrong with storage or with what is stored: others were quicker each time. It passes by itself.
#[derive(Debug)]
pub struct Passing(pub String);

impl std::fmt::Display for Passing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Passing {}

/// Serialises a local directory's emulated compare-and-swap: as strong as one process.
fn local_cas_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// `dir` and what it is in. With `fsync` their entries are on the disk too: the store itself sees only to those within `dir`. That of
/// `dir` also when it was there, as whoever made it a moment ago may not have seen to it.
pub fn create_dir(dir: &std::path::Path, fsync: bool) -> std::io::Result<()> {
    let dir = std::path::absolute(dir)?;
    let new = dir.ancestors().take_while(|d| !d.exists()).count();
    std::fs::create_dir_all(&dir)?;
    if fsync && cfg!(unix) {
        // Each is an entry of the one it is in.
        for d in dir.ancestors().skip(1).take(new.max(1)) {
            match std::fs::File::open(d).and_then(|f| f.sync_all()) {
                // (One may make something in a directory that one can't read. And where nothing was made, nothing may fail: not every file
                // system syncs directories.)
                Err(e) if new == 0 || e.kind() == std::io::ErrorKind::PermissionDenied => tracing::warn!(dir = %d.display(), error = %e, "a directory can't be synced"),
                r => r?,
            }
        }
    }
    Ok(())
}

/// An S3 Express One Zone directory bucket: AWS reserves the suffix for them.
fn express(bucket: &str) -> bool {
    bucket.ends_with("--x-s3")
}

/// The S3 client of every [`Objects`], before it's built: for whoever looks at what goes over the wire
/// (`storage-check`).
pub fn s3_builder(bucket: &str, region: Option<&str>, endpoint: Option<&str>) -> anyhow::Result<AmazonS3Builder> {
    let mut b = AmazonS3Builder::from_env().with_bucket_name(bucket);
    // They need session authentication and zonal endpoints.
    if express(bucket) {
        b = b.with_s3_express(true);
    }
    if let Some(r) = region {
        b = b.with_region(r);
    }
    if let Some(e) = endpoint {
        b = b.with_endpoint(e).with_allow_http(e.starts_with("http://"));
    }
    if let Some(c) = crate::container_credentials::ContainerCredentials::from_env()? {
        b = b.with_credentials(Arc::new(c));
    }
    Ok(b)
}

/// How large the parts are in which an object is sent.
pub const PART_SIZE: usize = 8 * 1024 * 1024;
/// So many parts of one object are under way at once, at most.
const PARTS: usize = 4;

/// What [`Objects::highest`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Highest {
    pub number: Option<u64>,
    /// The pages of the listing it took.
    pub pages: usize,
}

/// The last number [`Objects::highest`] looks for: sixteen digits.
const LAST_NUMBER: u64 = 9_999_999_999_999_999;

/// An upload in parts that is ended when it fails and when whoever makes it goes away: S3 keeps the
/// parts of one that nobody ends, and bills them, where no list of objects shows them.
///
/// Best effort: a part still under way may arrive after the end, and a process that is killed ends
/// nothing. A bucket needs a rule for those all the same (`AbortIncompleteMultipartUpload`).
#[derive(Debug)]
struct Ending(Option<Box<dyn MultipartUpload>>);

impl Ending {
    fn open(&mut self) -> object_store::Result<&mut Box<dyn MultipartUpload>> {
        self.0.as_mut().ok_or_else(|| object_store::Error::Generic { store: "upload", source: "it has ended".into() })
    }
}

#[async_trait::async_trait]
impl MultipartUpload for Ending {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        match self.open() {
            Ok(u) => u.put_part(data),
            Err(e) => Box::pin(std::future::ready(Err(e))),
        }
    }

    async fn complete(&mut self) -> object_store::Result<PutResult> {
        let r = self.open()?.complete().await?;
        self.0 = None;
        Ok(r)
    }

    /// After a failure, whose error is what the caller has to hear: this one's own is only logged. An
    /// upload that was completed, though its answer was lost, has nothing left to end, and the object
    /// stays.
    async fn abort(&mut self) -> object_store::Result<()> {
        if let Some(u) = &mut self.0
            && let Err(error) = u.abort().await
        {
            tracing::debug!(%error, "ending an upload in parts");
        }
        self.0 = None;
        Ok(())
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        if let (Some(mut u), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(async move {
                if let Err(error) = u.abort().await {
                    tracing::debug!(%error, "ending an upload in parts that was given up");
                }
            });
        }
    }
}

impl Objects {
    /// A store over `config` whose writes to a local directory aren't fsynced: for tests, and for what is only read.
    /// Everything a product keeps goes to one of [`Objects::new_durable`] (rolld's `local_storage.rs` has the exceptions).
    pub fn new(config: &StorageConfig) -> anyhow::Result<Self> {
        Self::open(config, false)
    }

    /// Like [`Objects::new`], but a local directory fsyncs every blob it writes, and the
    /// directories it creates, before the write returns, so whatever references a blob after a
    /// successful write can rely on it surviving power loss. S3 is unchanged: its writes are
    /// durable when they return.
    pub fn new_durable(config: &StorageConfig) -> anyhow::Result<Self> {
        Self::open(config, true)
    }

    /// Like [`Objects::new_durable`], over a bucket reached with a key of its own rather than this
    /// server's.
    pub fn with_key(config: &StorageConfig, key_id: &str, secret: &str) -> anyhow::Result<Self> {
        let StorageConfig::S3 { bucket, region, endpoint, prefix } = config else { anyhow::bail!("only a bucket is reached with a key") };
        let mut b = AmazonS3Builder::new().with_bucket_name(bucket).with_access_key_id(key_id).with_secret_access_key(secret).with_region(region.as_deref().unwrap_or("auto"));
        if let Some(e) = endpoint {
            b = b.with_endpoint(e).with_allow_http(e.starts_with("http://"));
        }
        let store = Arc::new(PrefixStore::new(b.build()?, prefix.as_deref().unwrap_or_default()));
        Ok(Self { store: store.clone(), signer: Some(store), description: format!("s3://{bucket}"), durable: true, local: false, seeks: !express(bucket) })
    }

    /// Over an object store of the caller's own, whose writes are durable when they return (tests
    /// that hold a request up).
    pub fn over(store: Arc<dyn ObjectStore>, description: &str) -> Self {
        Self { store, signer: None, description: description.into(), durable: true, local: false, seeks: true }
    }

    /// The same storage with every request going through `layer` (one that counts them, say).
    pub fn wrap(&self, layer: impl FnOnce(Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore>) -> Self {
        Self { store: layer(self.store.clone()), ..self.clone() }
    }

    /// Whether a write is on stable storage when it returns.
    pub fn durable(&self) -> bool {
        self.durable
    }

    fn open(config: &StorageConfig, fsync: bool) -> anyhow::Result<Self> {
        Ok(match config {
            StorageConfig::Local(dir) => {
                create_dir(dir, fsync)?;
                let store = LocalFileSystem::new_with_prefix(dir)?.with_automatic_cleanup(true).with_fsync(fsync);
                Self { store: Arc::new(store), signer: None, description: format!("file://{}", dir.display()), durable: fsync, local: true, seeks: false }
            }
            StorageConfig::S3 { bucket, region, endpoint, prefix } => {
                let s3 = s3_builder(bucket, region.as_deref(), endpoint.as_deref())?.build()?;
                let description = match prefix {
                    Some(p) => format!("s3://{bucket}/{p}"),
                    None => format!("s3://{bucket}"),
                };
                let store = Arc::new(PrefixStore::new(s3, prefix.as_deref().unwrap_or_default()));
                Self { store: store.clone(), signer: Some(store), description, durable: true, local: false, seeks: !express(bucket) }
            }
        })
    }

    /// A temporary GET capability for this key, with the same bucket prefix as reads.
    /// A local directory has no HTTP endpoint.
    pub async fn signed_get(&self, key: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>> {
        self.signed(Method::GET, key, ttl).await
    }

    /// The same to put it, whole, in one request.
    pub async fn signed_put(&self, key: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>> {
        self.signed(Method::PUT, key, ttl).await
    }

    async fn signed(&self, method: Method, key: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>> {
        let Some(signer) = &self.signer else { return Ok(None) };
        Ok(Some(signer.signed_url(method, &ObjPath::from(key), ttl).await?.into()))
    }

    pub async fn put(&self, key: &str, data: Bytes) -> anyhow::Result<()> {
        self.store.put(&ObjPath::from(key), PutPayload::from_bytes(data)).await?;
        Ok(())
    }

    /// `from`'s bytes under `to` as well, without them passing through here (S3 copies them; at
    /// most 5 GB). One that's gone is an error.
    pub async fn copy(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.store.copy(&ObjPath::from(from), &ObjPath::from(to)).await?;
        Ok(())
    }

    /// An object and its version (for [`Objects::put_if`]).
    pub async fn get_versioned(&self, key: &str) -> anyhow::Result<Option<(Bytes, ObjectVersion)>> {
        match self.store.get(&ObjPath::from(key)).await {
            Ok(r) => {
                let v = ObjectVersion { e_tag: r.meta.e_tag.clone(), version: r.meta.version.clone() };
                Ok(Some((r.bytes().await?, v)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The current version of an object (one HEAD), `None` when it doesn't exist.
    pub async fn version(&self, key: &str) -> anyhow::Result<Option<ObjectVersion>> {
        match self.store.head(&ObjPath::from(key)).await {
            Ok(m) => Ok(Some(ObjectVersion { e_tag: m.e_tag, version: m.version })),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Create `key` only if no object is there (S3 `If-None-Match: *`). `None` when another
    /// object is there. A retried request that finds its own earlier attempt stored (same bytes)
    /// counts as created. S3 also refuses (409) while another request for the key is under way,
    /// maybe this one's earlier attempt: then it's asked again until something is there.
    pub async fn put_new(&self, key: &str, data: Bytes) -> anyhow::Result<Option<ObjectVersion>> {
        for tries in 0..8 {
            let opts = object_store::PutOptions { mode: object_store::PutMode::Create, ..Default::default() };
            match self.store.put_opts(&ObjPath::from(key), PutPayload::from_bytes(data.clone()), opts).await {
                Ok(r) => return Ok(Some(ObjectVersion::of_put(r))),
                Err(object_store::Error::AlreadyExists { .. }) => {}
                Err(e) => return Err(e.into()),
            }
            if let Some((there, v)) = self.get_versioned(key).await? {
                return Ok((there == data).then_some(v));
            }
            tokio::time::sleep(std::time::Duration::from_millis(25 << tries)).await;
        }
        anyhow::bail!(Passing(format!("{key} is being written by another request, and doesn't get there")))
    }

    /// Compare-and-swap: replace `key` only if it's still at version `expected` (S3 `If-Match`),
    /// or, with `None`, create it only where nothing is (as [`Objects::put_new`]). `None` back
    /// when it changed, is gone or appeared meanwhile. A retried request whose earlier attempt
    /// went through (the object holds these bytes) counts as written.
    ///
    /// A local directory has no conditional replace; it's emulated under a lock, which makes it a
    /// compare-and-swap between the writers of one process only.
    pub async fn put_if(&self, key: &str, data: Bytes, expected: Option<&ObjectVersion>) -> anyhow::Result<Option<ObjectVersion>> {
        let Some(expected) = expected else { return self.put_new(key, data).await };
        if self.local {
            let _cas = local_cas_lock().lock().await;
            if self.version(key).await?.is_none_or(|v| v.e_tag != expected.e_tag) {
                return Ok(None);
            }
            let r = self.store.put(&ObjPath::from(key), PutPayload::from_bytes(data)).await?;
            return Ok(Some(ObjectVersion::of_put(r)));
        }
        let opts = object_store::PutOptions { mode: object_store::PutMode::Update(expected.update()), ..Default::default() };
        match self.store.put_opts(&ObjPath::from(key), PutPayload::from_bytes(data.clone()), opts).await {
            Ok(r) => Ok(Some(ObjectVersion::of_put(r))),
            Err(object_store::Error::Precondition { .. } | object_store::Error::NotFound { .. }) => self.same_bytes(key, &data).await,
            Err(e) => Err(e.into()),
        }
    }

    /// The object's version if it holds exactly `data` (an earlier attempt of this write).
    async fn same_bytes(&self, key: &str, data: &Bytes) -> anyhow::Result<Option<ObjectVersion>> {
        Ok(self.get_versioned(key).await?.filter(|(b, _)| b == data).map(|(_, v)| v))
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Option<Bytes>> {
        match self.store.get(&ObjPath::from(key)).await {
            Ok(r) => Ok(Some(r.bytes().await?)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Bytes `range` of an object (one ranged GET). `None` when the object doesn't exist.
    pub async fn get_range(&self, key: &str, range: std::ops::Range<u64>) -> anyhow::Result<Option<Bytes>> {
        match self.store.get_range(&ObjPath::from(key), range).await {
            Ok(b) => Ok(Some(b)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// An object's bytes as a stream, or `range` of them (inclusive of the start, exclusive of
    /// the end, clamped to the object), and the object's total size: what serves a big object
    /// without holding it in memory (`get_range` returns one `Bytes`). `None` when it doesn't
    /// exist. A range must be non-empty and start inside the object.
    pub async fn get_stream(&self, key: &str, range: Option<std::ops::Range<u64>>) -> anyhow::Result<Option<(futures::stream::BoxStream<'static, anyhow::Result<Bytes>>, u64)>> {
        let opts = GetOptions { range: range.map(GetRange::Bounded), ..Default::default() };
        match self.store.get_opts(&ObjPath::from(key), opts).await {
            Ok(r) => {
                let size = r.meta.size;
                Ok(Some((r.into_stream().map(|c| c.map_err(anyhow::Error::from)).boxed(), size)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The size of an object, `None` when it doesn't exist.
    pub async fn size(&self, key: &str) -> anyhow::Result<Option<u64>> {
        match self.store.head(&ObjPath::from(key)).await {
            Ok(m) => Ok(Some(m.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Bytes `range` of an object (clamped to its end) and the object's total size. `None` if it
    /// doesn't exist. The range must be non-empty and start inside the object.
    pub async fn get_range_sized(&self, key: &str, range: std::ops::Range<u64>) -> anyhow::Result<Option<(Bytes, u64)>> {
        self.get_with(key, GetRange::Bounded(range)).await
    }

    /// The last `n` bytes of an object (all of it when it is shorter) and its total size, in one
    /// request: how a reader finds a trailer without a HEAD first.
    pub async fn get_suffix(&self, key: &str, n: u64) -> anyhow::Result<Option<(Bytes, u64)>> {
        self.get_with(key, GetRange::Suffix(n)).await
    }

    async fn get_with(&self, key: &str, range: GetRange) -> anyhow::Result<Option<(Bytes, u64)>> {
        let opts = GetOptions { range: Some(range), ..Default::default() };
        match self.store.get_opts(&ObjPath::from(key), opts).await {
            Ok(r) => {
                let size = r.meta.size;
                Ok(Some((r.bytes().await?, size)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn exists(&self, key: &str) -> anyhow::Result<bool> {
        match self.store.head(&ObjPath::from(key)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        match self.store.delete(&ObjPath::from(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// All objects under `prefix` as `(key, size)`.
    pub async fn list(&self, prefix: &str) -> anyhow::Result<Vec<(String, u64)>> {
        Self::listed(self.store.list(Some(&ObjPath::from(prefix.trim_end_matches('/'))))).await
    }

    /// The objects under `prefix` whose keys sort after `after`, as `(key, size)`: on S3 only they
    /// are listed (`start-after`).
    pub async fn list_after(&self, prefix: &str, after: &str) -> anyhow::Result<Vec<(String, u64)>> {
        Self::listed(self.store.list_with_offset(Some(&ObjPath::from(prefix.trim_end_matches('/'))), &ObjPath::from(after))).await
    }

    /// The objects under `prefix` whose keys don't sort after `last`, as `(key, size)`: on S3, which
    /// lists them in order, no pages past it are asked for.
    pub async fn list_upto(&self, prefix: &str, last: &str) -> anyhow::Result<Vec<(String, u64)>> {
        let (all, last) = (self.store.list(Some(&ObjPath::from(prefix.trim_end_matches('/')))), ObjPath::from(last));
        let upto = move |m: &object_store::Result<object_store::ObjectMeta>| futures::future::ready(m.as_ref().map_or(true, |m| m.location <= last));
        Self::listed(if self.seeks { all.take_while(upto).boxed() } else { all.filter(upto).boxed() }).await
    }

    /// [`Objects::list`] for more keys than belong in memory: each goes to `f` with its size.
    pub async fn list_each(&self, prefix: &str, f: impl FnMut(&str, u64)) -> anyhow::Result<()> {
        Self::each(self.store.list(Some(&ObjPath::from(prefix.trim_end_matches('/')))), f).await
    }

    /// The highest number among the objects under `prefix`, in a few dozen requests however many there
    /// are: what a log needs to go on after its last entry. `number` reads an object's, and `key(n)`
    /// sorts after every object numbered `n` and before those with higher ones (sixteen digits, filled
    /// with zeros). Numbers may be missing anywhere.
    pub async fn highest(&self, prefix: &str, key: impl Fn(u64) -> String, number: impl Fn(&str) -> Option<u64>) -> anyhow::Result<Highest> {
        if !self.seeks {
            return self.highest_of_all(prefix, number, 0).await;
        }
        let under = ObjPath::from(prefix.trim_end_matches('/'));
        let (mut top, mut pages) = (None, 0);
        // Where the last page began, how far ahead the next one does, and a number nothing is above.
        let (mut after, mut step, mut end) = (None, PAGE as u64, None);
        loop {
            pages += 1;
            let listed = match after {
                None => self.store.list(Some(&under)),
                Some(n) => self.store.list_with_offset(Some(&under), &ObjPath::from(key(n))),
            };
            let (mut keys, mut highest) = (0, None);
            Self::each(listed.take(PAGE).boxed(), |k, _| {
                keys += 1;
                highest = highest.max(number(k));
            })
            .await?;
            if keys < PAGE && highest.is_some() {
                return Ok(Highest { number: top.max(highest), pages });
            } else if keys < PAGE {
                // No number after `after`, but there may be some between `top` and it.
                if after == top {
                    return Ok(Highest { number: top, pages });
                }
                end = after;
            } else if highest > top {
                top = highest;
            } else {
                // A page of something else: that's no log to jump about in.
                return self.highest_of_all(prefix, number, pages).await;
            }
            let low = top.unwrap_or(0);
            after = Some(match end {
                Some(end) if end - low <= PAGE as u64 => low,
                Some(end) => low + (end - low) / 2,
                None => (low + step).min(LAST_NUMBER).max(low),
            });
            step *= 2;
        }
    }

    /// [`Objects::highest`] from the whole listing, after `pages` of it.
    async fn highest_of_all(&self, prefix: &str, number: impl Fn(&str) -> Option<u64>, pages: usize) -> anyhow::Result<Highest> {
        let (mut top, mut keys) = (None, 0);
        self.list_each(prefix, |k, _| {
            keys += 1;
            top = top.max(number(k));
        })
        .await?;
        Ok(Highest { number: top, pages: pages + keys / PAGE + 1 })
    }

    async fn listed(stream: futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>) -> anyhow::Result<Vec<(String, u64)>> {
        let mut out = Vec::new();
        Self::each(stream, |key, size| out.push((key.to_string(), size))).await?;
        Ok(out)
    }

    async fn each(mut stream: futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>, mut f: impl FnMut(&str, u64)) -> anyhow::Result<()> {
        while let Some(meta) = stream.next().await {
            match meta {
                Ok(m) => f(m.location.as_ref(), m.size),
                Err(object_store::Error::NotFound { .. }) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Delete many objects, on S3 a thousand to a request. Those that aren't there are fine.
    pub async fn delete_all(&self, keys: impl Iterator<Item = String> + Send + 'static) -> anyhow::Result<()> {
        let mut gone = self.store.delete_stream(futures::stream::iter(keys.map(|k| Ok(ObjPath::from(k)))).boxed());
        while let Some(r) = gone.next().await {
            match r {
                Ok(_) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<usize> {
        let keys = self.list(prefix).await?;
        let n = keys.len();
        let futs = keys.into_iter().map(|(k, _)| async move { self.delete(&k).await });
        futures::stream::iter(futs).buffer_unordered(16).collect::<Vec<_>>().await.into_iter().collect::<anyhow::Result<Vec<_>>>()?;
        Ok(n)
    }

    /// Begin an object that is sent in parts.
    async fn in_parts(&self, key: &str) -> anyhow::Result<WriteMultipart> {
        let upload = Ending(Some(self.store.put_multipart(&ObjPath::from(key)).await?));
        Ok(WriteMultipart::new_with_chunk_size(Box::new(upload), PART_SIZE))
    }

    /// Stream a reader into one object (multipart). Returns the number of bytes stored. If it fails or
    /// is dropped, the parts sent so far go ([`Ending`]).
    pub async fn upload(&self, key: &str, reader: impl AsyncRead + Unpin) -> anyhow::Result<u64> {
        self.upload_within(key, reader, || true).await
    }

    /// [`Objects::upload`] with one part under way at first, and one more each time that isn't enough (the reader is faster than
    /// storage) and `another` says there's room for it: [`PART_SIZE`] of memory. It has 2 MiB besides.
    pub async fn upload_within(&self, key: &str, mut reader: impl AsyncRead + Unpin, mut another: impl FnMut() -> bool) -> anyhow::Result<u64> {
        let mut writer = self.in_parts(key).await?;
        let mut buf = vec![0u8; 1024 * 1024];
        let (mut total, mut parts) = (0u64, 1);
        let result: anyhow::Result<()> = async {
            loop {
                // Whole, before storage is asked: a line's many little pieces come faster than any part is stored.
                let mut n = 0;
                while n < buf.len() {
                    match reader.read(&mut buf[n..]).await? {
                        0 => break,
                        more => n += more,
                    }
                }
                if n == 0 {
                    return Ok(());
                }
                match writer.wait_for_capacity(parts).now_or_never() {
                    Some(there) => there?,
                    None => {
                        if parts < PARTS && another() {
                            parts += 1;
                        }
                        writer.wait_for_capacity(parts).await?;
                    }
                }
                writer.write(&buf[..n]);
                total += n as u64;
                if n < buf.len() {
                    return Ok(());
                }
            }
        }
        .await;
        if let Err(e) = result {
            // Whoever is at its other end (a client, a pipe) needn't wait while storage is asked.
            drop(reader);
            let _ = writer.abort().await;
            return Err(e);
        }
        writer.finish().await?;
        Ok(total)
    }

    /// Stream a reader into one zstd-compressed object, letting `inspect` see the raw bytes.
    /// Returns `(raw bytes, stored bytes)`.
    pub async fn upload_zstd(
        &self,
        key: &str,
        mut reader: impl AsyncRead + Unpin,
        mut inspect: impl FnMut(&[u8]),
    ) -> anyhow::Result<(u64, u64)> {
        use std::io::Write;
        let mut writer = self.in_parts(key).await?;
        let mut encoder = zstd::stream::Encoder::new(Vec::with_capacity(PART_SIZE * 2), 1)?;
        let mut buf = vec![0u8; 1024 * 1024];
        let (mut raw, mut stored) = (0u64, 0u64);
        let result: anyhow::Result<()> = async {
            loop {
                let n = reader.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                inspect(&buf[..n]);
                raw += n as u64;
                encoder.write_all(&buf[..n])?;
                if encoder.get_ref().len() >= PART_SIZE {
                    let chunk = std::mem::take(encoder.get_mut());
                    stored += chunk.len() as u64;
                    writer.wait_for_capacity(PARTS).await?;
                    writer.write(&chunk);
                }
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            let _ = writer.abort().await;
            return Err(e);
        }
        let rest = encoder.finish()?;
        stored += rest.len() as u64;
        writer.write(&rest);
        writer.finish().await?;
        Ok((raw, stored))
    }

    /// Stream one object into a writer. Returns the number of bytes written.
    pub async fn download(&self, key: &str, mut writer: impl AsyncWrite + Unpin) -> anyhow::Result<u64> {
        let mut stream = self.store.get(&ObjPath::from(key)).await?.into_stream();
        let mut total = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            writer.write_all(&chunk).await?;
            total += chunk.len() as u64;
        }
        writer.flush().await?;
        Ok(total)
    }
}

pub fn branch_prefix(branch: &str) -> String {
    format!("branches/{branch}/")
}

pub fn wal_key(branch: &str, file: &str) -> String {
    format!("branches/{branch}/wal/{file}")
}

pub fn base_key(branch: &str, name: &str) -> String {
    format!("branches/{branch}/base/{name}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    pub(crate) fn temp_objects(name: &str) -> (Objects, PathBuf) {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("roll-objects-{name}-{n}"));
        (Objects::new(&StorageConfig::Local(dir.clone())).unwrap(), dir)
    }

    #[tokio::test]
    async fn put_get_list_delete() {
        let (o, _) = temp_objects("crud");
        assert_eq!(o.get("a/b").await.unwrap(), None);
        assert!(!o.exists("a/b").await.unwrap());
        o.put("a/b", Bytes::from_static(b"hello")).await.unwrap();
        o.put("a/c/d", Bytes::from_static(b"!")).await.unwrap();
        o.put("z", Bytes::from_static(b"z")).await.unwrap();
        assert_eq!(o.get("a/b").await.unwrap().unwrap(), "hello");
        let mut listed = o.list("a/").await.unwrap();
        listed.sort();
        assert_eq!(listed, vec![("a/b".to_string(), 5), ("a/c/d".to_string(), 1)]);
        assert_eq!(o.list("missing/").await.unwrap(), vec![]);
        assert_eq!(o.list_after("a/", "a/b").await.unwrap(), vec![("a/c/d".to_string(), 1)]);
        assert_eq!(o.list_after("missing/", "missing/x").await.unwrap(), vec![]);
        assert_eq!(o.delete_prefix("a/").await.unwrap(), 2);
        assert!(o.get("a/b").await.unwrap().is_none());
        assert!(o.get("z").await.unwrap().is_some());
        o.delete("never-existed").await.unwrap();
        o.put("a/x", Bytes::from_static(b"!")).await.unwrap();
        o.delete_all(["a/x", "a/never", "z"].map(String::from).into_iter()).await.unwrap();
        assert_eq!(o.list("").await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn conditional_writes() {
        let (o, _) = temp_objects("cas");
        let v1 = o.put_new("m", Bytes::from_static(b"one")).await.unwrap().expect("created");
        assert!(o.put_new("m", Bytes::from_static(b"other")).await.unwrap().is_none(), "create-only");
        assert_eq!(o.put_new("m", Bytes::from_static(b"one")).await.unwrap(), Some(v1.clone()), "a retry of the same create");
        let v2 = o.put_if("m", Bytes::from_static(b"two"), Some(&v1)).await.unwrap().expect("swapped");
        assert!(o.put_if("m", Bytes::from_static(b"three"), Some(&v1)).await.unwrap().is_none(), "stale version");
        assert_eq!(o.get_versioned("m").await.unwrap().unwrap(), (Bytes::from_static(b"two"), v2.clone()));
        assert_eq!(o.version("m").await.unwrap(), Some(v2.clone()));
        o.delete("m").await.unwrap();
        assert!(o.put_if("m", Bytes::from_static(b"four"), Some(&v2)).await.unwrap().is_none(), "gone");
    }

    #[tokio::test]
    async fn ranges_and_sizes() {
        let (o, _) = temp_objects("range");
        o.put("r", Bytes::from_static(b"0123456789")).await.unwrap();
        assert_eq!(o.get_range("r", 2..5).await.unwrap().unwrap(), "234");
        assert_eq!(o.size("r").await.unwrap(), Some(10));
        assert_eq!(o.size("missing").await.unwrap(), None);
        assert!(o.get_range("missing", 0..1).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn ranged_reads() {
        let (o, _) = temp_objects("range");
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        o.put("r", Bytes::from(data.clone())).await.unwrap();
        let (b, size) = o.get_range_sized("r", 10..20).await.unwrap().unwrap();
        assert_eq!((&b[..], size), (&data[10..20], 1000));
        // Clamped to the end.
        let (b, size) = o.get_range_sized("r", 990..2000).await.unwrap().unwrap();
        assert_eq!((&b[..], size), (&data[990..], 1000));
        let (b, size) = o.get_suffix("r", 24).await.unwrap().unwrap();
        assert_eq!((&b[..], size), (&data[976..], 1000));
        let (b, _) = o.get_suffix("r", 5000).await.unwrap().unwrap();
        assert_eq!(&b[..], &data[..]);
        assert!(o.get_range_sized("missing", 0..10).await.unwrap().is_none());
        assert!(o.get_suffix("missing", 10).await.unwrap().is_none());
        assert!(o.get_range_sized("r", 1000..1010).await.is_err(), "a range past the end is an error");
    }

    #[tokio::test]
    async fn streaming_upload_and_download() {
        let (o, _) = temp_objects("stream");
        let data: Vec<u8> = (0..20 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(o.upload("big", &data[..]).await.unwrap(), data.len() as u64);
        let mut out = Vec::new();
        assert_eq!(o.download("big", &mut out).await.unwrap(), data.len() as u64);
        assert_eq!(out, data);
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Does {
        Works,
        Fails,
        Hangs,
        TakesASecond,
        /// Of completing: it's done, and the answer is lost.
        IsLost,
    }

    /// Uploads in parts as on S3, where nobody ends one that is given up. Every part after the first does
    /// `part`, and completing does `complete`.
    #[derive(Clone, Debug)]
    struct Parts {
        inner: Arc<object_store::memory::InMemory>,
        part: Does,
        complete: Does,
        sent: Arc<AtomicUsize>,
        completing: Arc<AtomicUsize>,
        ended: Arc<AtomicUsize>,
    }

    impl std::fmt::Display for Parts {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("parts")
        }
    }

    async fn does(what: Does, name: &'static str) -> object_store::Result<()> {
        match what {
            Does::Works => Ok(()),
            Does::Fails | Does::IsLost => Err(object_store::Error::Generic { store: "test", source: name.into() }),
            Does::Hangs => std::future::pending().await,
            Does::TakesASecond => {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                Ok(())
            }
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for Parts {
        async fn put_opts(&self, to: &ObjPath, b: PutPayload, o: object_store::PutOptions) -> object_store::Result<PutResult> {
            self.inner.put_opts(to, b, o).await
        }
        async fn put_multipart_opts(&self, to: &ObjPath, o: object_store::PutMultipartOptions) -> object_store::Result<Box<dyn MultipartUpload>> {
            Ok(Box::new(Part { of: self.clone(), inner: self.inner.put_multipart_opts(to, o).await? }))
        }
        async fn get_opts(&self, from: &ObjPath, o: GetOptions) -> object_store::Result<object_store::GetResult> {
            self.inner.get_opts(from, o).await
        }
        fn delete_stream(&self, keys: futures::stream::BoxStream<'static, object_store::Result<ObjPath>>) -> futures::stream::BoxStream<'static, object_store::Result<ObjPath>> {
            self.inner.delete_stream(keys)
        }
        fn list(&self, prefix: Option<&ObjPath>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
            self.inner.list(prefix)
        }
        async fn list_with_delimiter(&self, prefix: Option<&ObjPath>) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }
        async fn copy_opts(&self, from: &ObjPath, to: &ObjPath, o: object_store::CopyOptions) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, o).await
        }
    }

    #[derive(Debug)]
    struct Part {
        of: Parts,
        inner: Box<dyn MultipartUpload>,
    }

    #[async_trait::async_trait]
    impl MultipartUpload for Part {
        fn put_part(&mut self, data: PutPayload) -> UploadPart {
            let what = if self.of.sent.fetch_add(1, SeqCst) == 0 { Does::Works } else { self.of.part };
            let sent = self.inner.put_part(data);
            Box::pin(async move {
                does(what, "a part failed").await?;
                sent.await
            })
        }
        async fn complete(&mut self) -> object_store::Result<PutResult> {
            self.of.completing.fetch_add(1, SeqCst);
            if self.of.complete == Does::IsLost {
                self.inner.complete().await?;
            }
            does(self.of.complete, "completing failed").await?;
            self.inner.complete().await
        }
        /// Its answer never helps.
        async fn abort(&mut self) -> object_store::Result<()> {
            self.of.ended.fetch_add(1, SeqCst);
            does(Does::Fails, "ending failed").await
        }
    }

    fn parts(part: Does, complete: Does) -> (Objects, Parts) {
        let p = Parts { inner: Arc::default(), part, complete, sent: Arc::default(), completing: Arc::default(), ended: Arc::default() };
        (Objects::over(Arc::new(p.clone()), "parts"), p)
    }

    /// Bytes that don't pack.
    fn noise(n: usize) -> Vec<u8> {
        let mut x = 7u64;
        (0..n.div_ceil(8)).flat_map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x.to_le_bytes() }).take(n).collect()
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..500 {
            if f() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    /// The last number of a log, in a few requests however long the log is, and the same as from all of
    /// its keys: with numbers missing, two objects of one number, and others that have none.
    #[tokio::test]
    async fn the_highest_number_of_a_long_log_takes_a_few_pages() {
        let key = |n: u64| format!("log/n1/{n:016}.zst");
        let number = |k: &str| k.rsplit('/').next()?.split_once('.')?.0.parse().ok();
        let filled = async |o: &Objects, keys: Vec<String>| {
            for k in keys {
                o.put(&k, Bytes::new()).await.unwrap();
            }
        };
        // More than a hundred pages' worth. Its neighbours' logs don't count.
        let (o, asked) = crate::pages::counted();
        filled(&o, (1..=120_000).map(key).collect()).await;
        filled(&o, vec!["log/n10/0000000000999999.zst".into(), "log/n0/0000000000999999.zst".into()]).await;
        assert_eq!(o.highest("log/n1/", key, number).await.unwrap(), Highest { number: Some(120_000), pages: asked.load(SeqCst) });
        assert!(asked.load(SeqCst) <= 20, "{} pages", asked.load(SeqCst));
        assert_eq!(o.highest("log/none/", key, number).await.unwrap().number, None);

        let marker = |n: u64| format!("log/n1/{n:016}.run");
        let all = |r: std::ops::RangeInclusive<u64>| r.map(key).collect::<Vec<_>>();
        let logs: Vec<Vec<String>> = vec![
            all(1..=1),
            all(1..=999),
            all(1..=1000),
            all(1..=1001),
            all(5_000_000..=5_002_500),
            [all(1..=1500), all(9_000_000..=9_000_000)].concat(),
            [all(1..=1500), all(40_000..=42_000), vec![marker(42_001)]].concat(),
            (1..=2500).flat_map(|n| [key(n), marker(n)]).collect(),
            (1..=4000).map(|n| key(n * 977)).collect(),
            [all(1..=1200), all(LAST_NUMBER..=LAST_NUMBER)].concat(),
            [(0..1200).map(|n| format!("log/n1/0-{n:04}")).collect(), all(1..=1200)].concat(),
            [all(1..=10), vec!["log/n1/other".into()]].concat(),
            [all(1..=1500), vec!["log/n1/other".into()]].concat(),
            [all(1..=30_000), vec!["log/n1/other".into()]].concat(),
            [all(1..=3000), (0..1500).map(|n| format!("log/n1/other-{n:04}")).collect()].concat(),
            vec!["log/n1/other".into()],
        ];
        for keys in logs {
            let (o, asked) = crate::pages::counted();
            let (count, last) = (keys.len(), keys.iter().filter_map(|k| number(k)).max());
            filled(&o, keys).await;
            assert_eq!(o.highest("log/n1/", key, number).await.unwrap().number, last, "{count} keys, the last is {last:?}");
            assert!(asked.load(SeqCst) <= 100, "{} pages for {count} keys", asked.load(SeqCst));
        }

        // A directory's listing has no order to go by.
        let dir = std::env::temp_dir().join(format!("roll-highest-{}", std::process::id()));
        let o = Objects::new(&StorageConfig::Local(dir.clone())).unwrap();
        filled(&o, all(1..=1100)).await;
        assert_eq!(o.highest("log/n1/", key, number).await.unwrap().number, Some(1100));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_upload_that_fails_is_ended_before_its_caller_hears_of_it() {
        // It never ends by itself, so this isn't found by finishing.
        let (o, p) = parts(Does::Fails, Does::Works);
        let e = o.upload("k", tokio::io::repeat(7)).await.unwrap_err();
        assert!(format!("{e:#}").contains("a part failed"), "{e:#}");
        assert_eq!((p.ended.load(SeqCst), p.completing.load(SeqCst)), (1, 0));
        let (o, p) = parts(Does::Works, Does::Fails);
        let e = o.upload("k", &noise(PART_SIZE * 2)[..]).await.unwrap_err();
        assert!(format!("{e:#}").contains("completing failed"), "{e:#}");
        assert_eq!(p.ended.load(SeqCst), 1);
        assert_eq!(o.list("").await.unwrap(), vec![]);
    }

    #[tokio::test]
    async fn an_upload_has_more_parts_under_way_only_where_there_is_room() {
        let data = noise(PART_SIZE * 8);
        for (room, under_way) in [(0, 1), (2, 3), (9, 4)] {
            let (o, p) = parts(Does::Hangs, Does::Works);
            let mut left: usize = room;
            let another = || {
                let there = left > 0;
                left -= usize::from(there);
                there
            };
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), o.upload_within("k", &data[..], another)).await.unwrap_err();
            // (The first is stored at once, the others never are.)
            assert_eq!(p.sent.load(SeqCst), 1 + under_way, "room for {room} more");
        }
    }

    /// What counts is a MiB against a part, not how small the pieces are that a line brings.
    #[tokio::test(start_paused = true)]
    async fn only_a_line_faster_than_storage_asks_for_more() {
        for (pause, asks) in [(20, false), (10, true)] {
            let (o, _) = parts(Does::TakesASecond, Does::Works);
            let (mut line, reader) = tokio::io::duplex(16 << 10);
            tokio::spawn(async move {
                for _ in 0..PART_SIZE * 3 / (16 << 10) {
                    tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
                    line.write_all(&[7; 16 << 10]).await.unwrap();
                }
            });
            let mut asked = 0;
            assert_eq!(o.upload_within("k", reader, || { asked += 1; false }).await.unwrap(), PART_SIZE as u64 * 3);
            assert_eq!(asked > 0, asks, "a MiB in {} ms: asked {asked} times", pause * 64);
        }
    }

    #[tokio::test]
    async fn an_upload_nobody_waits_for_any_more_is_ended() {
        let data = noise(PART_SIZE * 3);
        for (part, complete) in [(Does::Hangs, Does::Works), (Does::Works, Does::Hangs)] {
            for packed in [false, true] {
                let (o, p) = parts(part, complete);
                let upload = async {
                    if packed { o.upload_zstd("k", &data[..], |_| {}).await.map(|_| ()) } else { o.upload("k", &data[..]).await.map(|_| ()) }
                };
                let there = until("it doesn't get there", || if part == Does::Hangs { p.sent.load(SeqCst) > 1 } else { p.completing.load(SeqCst) == 1 });
                tokio::select! {
                    r = upload => panic!("it can't end: {r:?}"),
                    () = there => assert_eq!(p.ended.load(SeqCst), 0),
                }
                until("nobody ends it", || p.ended.load(SeqCst) == 1).await;
                assert_eq!(o.list("").await.unwrap(), vec![]);
            }
        }
        // Without a runtime there is nobody to do it. That's no reason to panic.
        let (_, p) = parts(Does::Works, Does::Works);
        let upload = Ending(Some(p.put_multipart_opts(&ObjPath::from("k"), Default::default()).await.unwrap()));
        std::thread::spawn(move || drop(upload)).join().unwrap();
        assert_eq!(p.ended.load(SeqCst), 0);
    }

    /// Storage has the object, and says that it failed: ending the upload leaves the object.
    #[tokio::test]
    async fn an_object_whose_last_answer_was_lost_stays() {
        let (o, p) = parts(Does::Works, Does::IsLost);
        let data = noise(PART_SIZE + 5);
        let e = o.upload("k", &data[..]).await.unwrap_err();
        assert!(format!("{e:#}").contains("completing failed"), "{e:#}");
        assert_eq!(p.ended.load(SeqCst), 1);
        assert_eq!(o.get("k").await.unwrap().unwrap(), data);
    }

    /// In a directory an upload is a file of its own beside the key's (`k#1`) until it's completed.
    #[tokio::test]
    async fn an_upload_that_was_given_up_is_nobodys_trouble() {
        let (o, dir) = temp_objects("given-up");
        let files = || std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
        let (old, new) = (noise(PART_SIZE * 2), vec![9u8; PART_SIZE + 5]);
        // Its reader has two parts and then nothing more, without an end.
        let (_open, rest) = tokio::io::duplex(1);
        let given_up = tokio::time::timeout(std::time::Duration::from_millis(300), o.upload("k", (&old[..]).chain(rest))).await;
        assert!(given_up.is_err() && files().iter().any(|f| f.contains('#')), "{:?}", files());
        o.upload("k", &new[..]).await.unwrap();
        until("a part is left", || files() == ["k"]).await;
        assert_eq!(o.get("k").await.unwrap().unwrap(), new);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_upload_that_succeeds_isnt_ended() {
        let (o, p) = parts(Does::Works, Does::Works);
        let data = noise(PART_SIZE * 2 + 5);
        o.upload("a", &data[..]).await.unwrap();
        o.upload_zstd("b", &data[..], |_| {}).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!((p.completing.load(SeqCst), p.ended.load(SeqCst)), (2, 0));
        assert_eq!(o.get("a").await.unwrap().unwrap(), data);
    }

    #[tokio::test]
    async fn zstd_upload_sees_raw_bytes() {
        let (o, _) = temp_objects("zstd");
        let data = vec![7u8; 12 * 1024 * 1024];
        let mut seen = 0usize;
        let (raw, stored) = o.upload_zstd("z.zst", &data[..], |c| seen += c.len()).await.unwrap();
        assert_eq!((raw as usize, seen), (data.len(), data.len()));
        assert!(stored < raw / 100, "repetitive data should compress well");
        let back = zstd::decode_all(&o.get("z.zst").await.unwrap().unwrap()[..]).unwrap();
        assert_eq!(back, data);
    }

    #[tokio::test]
    async fn durable_local_store_fsyncs_and_works_the_same() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("roll-objects-durable-{n}"));
        let o = Objects::new_durable(&StorageConfig::Local(dir.clone())).unwrap();
        assert!(o.durable());
        assert!(!Objects::new(&StorageConfig::Local(dir.clone())).unwrap().durable(), "plain local stores don't fsync");
        // Puts into new directories, multipart uploads and zstd uploads all go through the
        // fsyncing paths and read back the same.
        o.put("code/blobs/ab/cdef", Bytes::from_static(b"blob")).await.unwrap();
        assert_eq!(o.get("code/blobs/ab/cdef").await.unwrap().unwrap(), "blob");
        let data: Vec<u8> = (0..(PART_SIZE as u32 * 2 + 12345)).map(|i| (i % 253) as u8).collect();
        assert_eq!(o.upload("code/packs/big", &data[..]).await.unwrap(), data.len() as u64);
        let mut out = Vec::new();
        o.download("code/packs/big", &mut out).await.unwrap();
        assert_eq!(out, data);
        o.upload_zstd("z.zst", &data[..], |_| {}).await.unwrap();
        assert_eq!(zstd::decode_all(&o.get("z.zst").await.unwrap().unwrap()[..]).unwrap(), data);
        // Overwrites replace atomically; nothing staged is left behind.
        o.put("code/blobs/ab/cdef", Bytes::from_static(b"again")).await.unwrap();
        assert_eq!(o.get("code/blobs/ab/cdef").await.unwrap().unwrap(), "again");
        let mut listed: Vec<String> = o.list("").await.unwrap().into_iter().map(|(k, _)| k).collect();
        listed.sort();
        assert_eq!(listed, ["code/blobs/ab/cdef", "code/packs/big", "z.zst"]);
        o.delete_prefix("code/").await.unwrap();
        assert!(o.get("code/packs/big").await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn s3_is_durable_either_way() {
        let config = StorageConfig::S3 {
            bucket: "b".into(),
            region: Some("us-east-1".into()),
            endpoint: Some("http://[IP]:9".into()),
            prefix: Some("p".into()),
        };
        let (plain, durable) = (Objects::new(&config).unwrap(), Objects::new_durable(&config).unwrap());
        assert!(plain.durable() && durable.durable());
        assert_eq!(plain.description, durable.description);
    }

    /// A durable store opens in a directory whose own one can't be read, only used.
    #[cfg(unix)]
    #[test]
    fn a_durable_store_opens_where_the_directory_above_cant_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let (_, above) = temp_objects("unreadable");
        let mode = |m| std::fs::set_permissions(&above, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o300);
        let opened = Objects::new_durable(&StorageConfig::Local(above.join("new")));
        mode(0o700);
        opened.unwrap();
        // Nor does one that was there fail where directories can't be synced.
        #[cfg(target_os = "linux")]
        create_dir(std::path::Path::new("/proc/self"), true).unwrap();
    }

    #[test]
    fn keys() {
        assert_eq!(wal_key("br_1", "000000010000000000000001.zst"), "branches/br_1/wal/000000010000000000000001.zst");
        assert_eq!(base_key("br_1", "x.tar.zst"), "branches/br_1/base/x.tar.zst");
        assert_eq!(branch_prefix("br_1"), "branches/br_1/");
    }
}
