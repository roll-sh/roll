//! What lies between the log and object storage: it counts the requests ([`Stats`]), and gives one up
//! that gets no answer. Whoever waits for it sends it again, on another connection: the one it was
//! on is closed with it.

use crate::Stats;
use crate::tuning::tuning;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMode, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct Counters {
    puts: AtomicU64,
    gets: AtomicU64,
    deletes: AtomicU64,
    lists: AtomicU64,
    bytes_put: AtomicU64,
    bytes_got: AtomicU64,
    /// Requests in a row that got no answer in time, up to three.
    silent: AtomicU32,
}

impl Counters {
    pub fn stats(&self) -> Stats {
        Stats {
            puts: self.puts.load(Relaxed),
            gets: self.gets.load(Relaxed),
            deletes: self.deletes.load(Relaxed),
            lists: self.lists.load(Relaxed),
            bytes_put: self.bytes_put.load(Relaxed),
            bytes_got: self.bytes_got.load(Relaxed),
        }
    }

    fn put(&self, bytes: usize) {
        self.puts.fetch_add(1, Relaxed);
        self.bytes_put.fetch_add(bytes as u64, Relaxed);
    }
}

/// The sizes of objects no manifest names yet, by key: put in here with 0 when the key is given out.
pub type Sizes = Mutex<HashMap<String, u64>>;

/// Keys S3 returns for one LIST request.
const PAGE: u64 = 1000;

#[derive(Debug)]
pub struct Counted {
    pub inner: Arc<dyn ObjectStore>,
    pub counters: Arc<Counters>,
    pub sizes: Arc<Sizes>,
}

fn sized(sizes: &Sizes, key: &str, bytes: u64) {
    if let Some(s) = sizes.lock().get_mut(key) {
        *s = bytes;
    }
}

impl std::fmt::Display for Counted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl Counted {
    fn listed(&self, list: BoxStream<'static, Result<ObjectMeta>>) -> BoxStream<'static, Result<ObjectMeta>> {
        let counters = self.counters.clone();
        counters.lists.fetch_add(1, Relaxed);
        list.enumerate()
            .map(move |(i, m)| {
                if i > 0 && (i as u64).is_multiple_of(PAGE) {
                    counters.lists.fetch_add(1, Relaxed);
                }
                m
            })
            .boxed()
    }
}

/// How often a request is sent that may be: reads, and writes that don't depend on what is there. The
/// store under this one has its own patience with answers that say to come again.
const TRIES: u32 = 4;

impl Counters {
    /// Wait for `answer` as long as `bytes` may take. After one that didn't come the next may take twice as
    /// long, and so on up to eight times: a line that is only slow must not be asked for ever.
    async fn within<T>(&self, bytes: usize, answer: impl Future<Output = Result<T>>) -> Option<Result<T>> {
        let silent = self.silent.load(Relaxed);
        let limit = (tuning().answer + Duration::from_micros(bytes as u64)) * (1 << silent);
        let r = tokio::time::timeout(limit, answer).await.ok();
        self.silent.store(if r.is_some() { 0 } else { (silent + 1).min(3) }, Relaxed);
        r
    }
}

fn silent(location: &Path) -> object_store::Error {
    object_store::Error::Generic { store: "log", source: format!("no answer about {location}").into() }
}

#[async_trait::async_trait]
impl ObjectStore for Counted {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let bytes = payload.content_length();
        sized(&self.sizes, location.as_ref(), bytes as u64);
        for _ in 0..if matches!(opts.mode, PutMode::Overwrite) { TRIES } else { 1 } {
            self.counters.put(bytes);
            if let Some(r) = self.counters.within(bytes, self.inner.put_opts(location, payload.clone(), opts.clone())).await {
                return r;
            }
        }
        Err(silent(location))
    }

    async fn put_multipart_opts(&self, location: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.counters.put(0);
        let inner = self.inner.put_multipart_opts(location, opts).await?;
        Ok(Box::new(CountedUpload { inner, counters: self.counters.clone(), sizes: self.sizes.clone(), key: location.to_string(), bytes: 0 }))
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        for _ in 0..TRIES {
            self.counters.gets.fetch_add(1, Relaxed);
            if let Some(r) = self.counters.within(0, self.inner.get_opts(location, options.clone())).await {
                let r = r?;
                if !options.head {
                    self.counters.bytes_got.fetch_add(r.range.end - r.range.start, Relaxed);
                }
                return Ok(r);
            }
        }
        Err(silent(location))
    }

    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let counters = self.counters.clone();
        self.inner.delete_stream(locations.inspect(move |_| _ = counters.deletes.fetch_add(1, Relaxed)).boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.listed(self.inner.list(prefix))
    }

    fn list_with_offset(&self, prefix: Option<&Path>, offset: &Path) -> BoxStream<'static, Result<ObjectMeta>> {
        self.listed(self.inner.list_with_offset(prefix, offset))
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.counters.lists.fetch_add(1, Relaxed);
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.counters.put(0);
        self.inner.copy_opts(from, to, options).await
    }
}

#[derive(Debug)]
struct CountedUpload {
    inner: Box<dyn MultipartUpload>,
    counters: Arc<Counters>,
    sizes: Arc<Sizes>,
    key: String,
    bytes: u64,
}

#[async_trait::async_trait]
impl MultipartUpload for CountedUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        self.counters.put(data.content_length());
        self.bytes += data.content_length() as u64;
        self.inner.put_part(data)
    }

    async fn complete(&mut self) -> Result<PutResult> {
        self.counters.put(0);
        sized(&self.sizes, &self.key, self.bytes);
        self.inner.complete().await
    }

    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}
