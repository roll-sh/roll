//! Object storage that is away when a test says so, and counts who asks for it.

use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::path::Path;
use object_store::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

/// A way to storage. While it's [`Asked::away`] every request is refused at once, and nothing of it happened, but for the first few
/// writes: those land, and only their answer is lost.
#[derive(Debug)]
pub struct Outage {
    inner: Arc<dyn ObjectStore>,
    pub all: Arc<Asked>,
}

/// What all of its ways share.
#[derive(Debug, Default)]
pub struct Asked {
    away: AtomicBool,
    /// So many writes land yet though they're refused, and so many did.
    lands: AtomicU64,
    pub landed: AtomicU64,
    pub reads: AtomicU64,
    pub writes: AtomicU64,
    pub others: AtomicU64,
}

const LAND: u64 = 6;

impl Asked {
    pub fn away(&self, yes: bool) {
        self.lands.store(if yes { LAND } else { 0 }, SeqCst);
        self.away.store(yes, SeqCst);
    }

    /// Requests so far: reads, writes, and lists and deletions.
    pub fn so_far(&self) -> [u64; 3] {
        [&self.reads, &self.writes, &self.others].map(|n| n.load(SeqCst))
    }

    fn asks(&self, what: &AtomicU64) -> Result<()> {
        what.fetch_add(1, SeqCst);
        match self.away.load(SeqCst) {
            true => Err(Error::Generic { store: "test", source: "storage is away".into() }),
            false => Ok(()),
        }
    }
}

impl std::fmt::Display for Outage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("storage that may be away")
    }
}

impl Outage {
    /// `objects`, by a way of its own.
    pub fn over(objects: &pg_storage::Objects, all: &Arc<Asked>) -> pg_storage::Objects {
        objects.wrap(|inner| Arc::new(Outage { inner, all: all.clone() }))
    }
}

#[async_trait::async_trait]
impl ObjectStore for Outage {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let refused = self.all.asks(&self.all.writes);
        if refused.is_err() && self.all.lands.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() && self.inner.put_opts(to, body.clone(), opts.clone()).await.is_ok() {
            self.all.landed.fetch_add(1, SeqCst);
        }
        refused?;
        self.inner.put_opts(to, body, opts).await
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.all.asks(&self.all.writes)?;
        self.inner.put_multipart_opts(to, opts).await
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> Result<GetResult> {
        self.all.asks(&self.all.reads)?;
        self.inner.get_opts(from, opts).await
    }
    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        match self.all.asks(&self.all.others) {
            Ok(()) => self.inner.delete_stream(paths),
            Err(e) => futures::stream::once(async { Err(e) }).boxed(),
        }
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        match self.all.asks(&self.all.others) {
            Ok(()) => self.inner.list(prefix),
            Err(e) => futures::stream::once(async { Err(e) }).boxed(),
        }
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.all.asks(&self.all.others)?;
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> Result<()> {
        self.all.asks(&self.all.writes)?;
        self.inner.copy_opts(from, to, opts).await
    }
}
