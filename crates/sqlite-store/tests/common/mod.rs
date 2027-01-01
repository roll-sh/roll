//! Object storage in memory that answers as S3 does: after a while, and counting.
#![allow(dead_code)]

use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::*;
use parking_lot::Mutex;
use pg_storage::Objects;
use sqlite_store::{Store, StoreConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::{Log, LogConfig};

/// Bytes a second of one connection.
const THROUGHPUT: u64 = 90 << 20;

#[derive(Debug, Default)]
pub struct S3 {
    inner: InMemory,
    /// To the first byte of an answer.
    pub latency: Duration,
    pub gets: AtomicU64,
    pub got: AtomicU64,
    pub puts: AtomicU64,
    pub put: AtomicU64,
    /// Bytes written under `dblog/seg/` and in how many objects: the log.
    pub logged: AtomicU64,
    pub segments: AtomicU64,
    /// Of a thousand requests for a database's own objects, so many fail; a write may have happened.
    pub failing: AtomicU64,
    /// How long after it stored something the answer comes.
    pub answers: Mutex<Duration>,
    /// Writes of up to so many bytes to keys with this in them wait until it's gone from here.
    pub stuck: Mutex<Vec<(&'static str, u64)>>,
    /// The keys of all that had to.
    pub waited: Mutex<Vec<String>>,
    /// Every request whose key has this in it is refused, and does nothing. And how many were.
    pub away: Mutex<Option<&'static str>>,
    pub refused: AtomicU64,
    /// How uploads in parts end from now on, the keys of all that were begun, and how many were completed.
    pub parts: Mutex<Parts>,
    pub begun: Mutex<Vec<String>>,
    pub completed: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Parts {
    #[default]
    Stored,
    /// The second part is refused.
    PartFails,
    CompleteFails,
    /// S3 has ended the upload by itself: whatever comes after the first part is a 404.
    Ended,
}

#[derive(Debug)]
struct Upload {
    inner: Box<dyn MultipartUpload>,
    how: Parts,
    parts: u32,
    completed: Arc<AtomicU64>,
}

impl Upload {
    fn refused(&self) -> Error {
        match self.how {
            Parts::Ended => Error::NotFound { path: "the upload".into(), source: "NoSuchUpload".into() },
            _ => Error::Generic { store: "test", source: "refused".into() },
        }
    }
}

#[async_trait::async_trait]
impl MultipartUpload for Upload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        self.parts += 1;
        if self.parts > 1 && matches!(self.how, Parts::PartFails | Parts::Ended) {
            let e = self.refused();
            return Box::pin(async { Err(e) });
        }
        self.inner.put_part(data)
    }
    async fn complete(&mut self) -> Result<PutResult> {
        if self.how != Parts::Stored {
            return Err(self.refused());
        }
        self.completed.fetch_add(1, Relaxed);
        self.inner.complete().await
    }
    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}

impl std::fmt::Display for S3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a model of S3")
    }
}

impl S3 {
    pub fn new(latency: Duration) -> Arc<Self> {
        Arc::new(Self { latency, ..Default::default() })
    }

    /// Requests and bytes since the last call: gets, bytes got, puts, bytes put.
    pub fn take(&self) -> [u64; 4] {
        [&self.gets, &self.got, &self.puts, &self.put].map(|c| c.swap(0, Relaxed))
    }

    fn check(&self, key: &Path) -> Result<()> {
        let fails = key.as_ref().contains("/o/") && rand::random::<u64>() % 1000 < self.failing.load(Relaxed);
        if fails { Err(Error::Generic { store: "test", source: "the network".into() }) } else { Ok(()) }
    }

    fn there(&self, key: &Path) -> Result<()> {
        if !self.away.lock().is_some_and(|of| key.as_ref().contains(of)) {
            return Ok(());
        }
        self.refused.fetch_add(1, Relaxed);
        Err(Error::Generic { store: "test", source: "it's away".into() })
    }

    async fn wait(&self, bytes: u64) {
        if !self.latency.is_zero() {
            tokio::time::sleep(self.latency + Duration::from_micros(bytes * 1_000_000 / THROUGHPUT)).await;
        }
    }

    /// Bytes in the bucket under `prefix`.
    pub async fn stored(self: &Arc<Self>, prefix: &str) -> u64 {
        Objects::over(self.clone(), "").list(prefix).await.unwrap().iter().map(|o| o.1).sum()
    }
}

#[async_trait::async_trait]
impl ObjectStore for S3 {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let n = body.content_length() as u64;
        self.puts.fetch_add(1, Relaxed);
        self.put.fetch_add(n, Relaxed);
        if to.as_ref().starts_with("dblog/seg") {
            self.logged.fetch_add(n, Relaxed);
            self.segments.fetch_add(1, Relaxed);
        }
        self.wait(n).await;
        let stuck = || self.stuck.lock().iter().any(|of| n <= of.1 && to.as_ref().contains(of.0));
        if stuck() {
            self.waited.lock().push(to.to_string());
        }
        while stuck() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.check(to)?;
        self.there(to)?;
        let r = self.inner.put_opts(to, body, opts).await;
        let answers = *self.answers.lock();
        if !answers.is_zero() {
            tokio::time::sleep(answers).await;
        }
        self.check(to)?;
        r
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.puts.fetch_add(2, Relaxed);
        self.begun.lock().push(to.to_string());
        let inner = self.inner.put_multipart_opts(to, opts).await?;
        Ok(Box::new(Upload { inner, how: *self.parts.lock(), parts: 0, completed: self.completed.clone() }))
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> Result<GetResult> {
        self.gets.fetch_add(1, Relaxed);
        self.there(from)?;
        let r = self.inner.get_opts(from, opts).await;
        let n = r.as_ref().map_or(0, |r| r.range.end - r.range.start);
        self.got.fetch_add(n, Relaxed);
        self.wait(n).await;
        self.check(from)?;
        r
    }
    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(paths)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

/// A node over the bucket. Nodes of one bucket have its name.
pub async fn node(s3: &Arc<S3>, bucket: &str, cfg: StoreConfig) -> Arc<Store> {
    let log = Log::start("test", Objects::over(s3.clone(), bucket), LogConfig { min_gap: Duration::ZERO, quarantine: Duration::ZERO, ..Default::default() }).await.unwrap();
    Store::start(log, cfg).unwrap()
}
