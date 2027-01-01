//! For tests: storage in memory that lists as S3 does, at most a thousand keys to a request, and
//! counts those requests.

use crate::Objects;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

/// Keys to a request.
pub(crate) const PAGE: usize = 1000;

#[derive(Debug)]
struct Pages {
    inner: InMemory,
    asked: Arc<AtomicUsize>,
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
    (Objects::over(Arc::new(Pages { inner: InMemory::new(), asked: asked.clone() }), "pages"), asked)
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
        self.inner.put_opts(to, b, o).await
    }
    async fn put_multipart_opts(&self, to: &Path, o: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(to, o).await
    }
    async fn get_opts(&self, from: &Path, o: GetOptions) -> Result<GetResult> {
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
