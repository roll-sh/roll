//! For tests: storage in memory that lists as S3 does, at most a thousand keys to a request, and
//! counts those requests. It can take its time, or refuse to store.

use crate::Objects;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

/// Keys to a request.
pub(crate) const PAGE: usize = 1000;

#[derive(Debug)]
struct Pages {
    inner: InMemory,
    asked: Arc<AtomicUsize>,
    /// Keys with this in them take this long to read.
    slow: Option<(&'static str, Duration)>,
    refuses: Arc<AtomicBool>,
}

impl std::fmt::Display for Pages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pages")
    }
}

/// The storage, and how many pages of listings it was asked for.
#[doc(hidden)]
pub fn counted() -> (Objects, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    (Objects::over(Arc::new(Pages { inner: InMemory::new(), asked: asked.clone(), slow: None, refuses: Arc::default() }), "pages"), asked)
}

/// The storage, where reading an object with `part` in its key takes `time`.
#[doc(hidden)]
pub fn slow(part: &'static str, time: Duration) -> Objects {
    Objects::over(Arc::new(Pages { inner: InMemory::new(), asked: Arc::default(), slow: Some((part, time)), refuses: Arc::default() }), "pages")
}

/// The storage, which fails every write while this is set.
#[doc(hidden)]
pub fn refusing() -> (Objects, Arc<AtomicBool>) {
    let refuses = Arc::new(AtomicBool::new(false));
    (Objects::over(Arc::new(Pages { inner: InMemory::new(), asked: Arc::default(), slow: None, refuses: refuses.clone() }), "pages"), refuses)
}

impl Pages {
    fn paged(&self, listed: BoxStream<'static, Result<ObjectMeta>>) -> BoxStream<'static, Result<ObjectMeta>> {
        let asked = self.asked.clone();
        asked.fetch_add(1, SeqCst);
        listed
            .enumerate()
            .map(move |(i, o)| {
                if i > 0 && i % PAGE == 0 {
                    asked.fetch_add(1, SeqCst);
                }
                o
            })
            .boxed()
    }
}

#[async_trait::async_trait]
impl ObjectStore for Pages {
    async fn put_opts(&self, to: &Path, b: PutPayload, o: PutOptions) -> Result<PutResult> {
        if self.refuses.load(SeqCst) {
            return Err(object_store::Error::Generic { store: "pages", source: "it's told to refuse".into() });
        }
        self.inner.put_opts(to, b, o).await
    }
    async fn put_multipart_opts(&self, to: &Path, o: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(to, o).await
    }
    async fn get_opts(&self, from: &Path, o: GetOptions) -> Result<GetResult> {
        if let Some((part, time)) = self.slow
            && from.as_ref().contains(part)
        {
            tokio::time::sleep(time).await;
        }
        self.inner.get_opts(from, o).await
    }
    fn delete_stream(&self, keys: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(keys)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.paged(self.inner.list(prefix))
    }
    fn list_with_offset(&self, prefix: Option<&Path>, offset: &Path) -> BoxStream<'static, Result<ObjectMeta>> {
        self.paged(self.inner.list_with_offset(prefix, offset))
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, o: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, o).await
    }
}
