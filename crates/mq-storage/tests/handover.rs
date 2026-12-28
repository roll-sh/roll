//! Two owners of one log. Time is tokio's paused clock.

use futures::StreamExt;
use futures::stream::BoxStream;
use mq_core::log::{Log, LogStore};
use mq_storage::{ExpressConfig, FencedError, GroupConfig, S3ExpressStore};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::*;
use std::sync::Arc;
use std::time::Duration;

/// One node's way to the bucket.
#[derive(Clone, Debug)]
struct Wire {
    bucket: Arc<InMemory>,
    delay: Duration,
}

impl std::fmt::Display for Wire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("wire")
    }
}

impl Wire {
    fn new(bucket: &Arc<InMemory>, delay_ms: u64) -> Wire {
        Wire { bucket: bucket.clone(), delay: Duration::from_millis(delay_ms) }
    }

    fn store(&self, flush_bytes: usize) -> Arc<S3ExpressStore> {
        let group = GroupConfig { flush_bytes, ..GroupConfig::default() };
        S3ExpressStore::new(ExpressConfig { group: Some(group), ..ExpressConfig::new(Arc::new(self.clone()), "logs") })
    }

    async fn travel(&self) {
        tokio::time::sleep(self.delay / 2).await;
    }
}

#[async_trait::async_trait]
impl ObjectStore for Wire {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        self.travel().await;
        let r = self.bucket.put_opts(location, payload, opts).await;
        self.travel().await;
        r
    }
    async fn put_multipart_opts(&self, _: &Path, _: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        unimplemented!()
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.travel().await;
        let r = self.bucket.get_opts(location, options).await;
        self.travel().await;
        r
    }
    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let me = self.clone();
        let deleted = locations.then(move |l| {
            let me = me.clone();
            async move {
                me.travel().await;
                me.bucket.delete(l.as_ref().unwrap()).await?;
                me.travel().await;
                l
            }
        });
        deleted.boxed()
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let (me, prefix) = (self.clone(), prefix.cloned());
        let listed = async move {
            me.travel().await;
            let all: Vec<_> = me.bucket.list(prefix.as_ref()).collect().await;
            me.travel().await;
            futures::stream::iter(all)
        };
        futures::stream::once(listed).flatten().boxed()
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.bucket.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, _: &Path, _: &Path, _: CopyOptions) -> Result<()> {
        unimplemented!()
    }
}

async fn append(log: &Arc<dyn Log>, entry: String) -> anyhow::Result<()> {
    log.append(vec![entry.into()]).await.map(|_| ())
}

/// An open that comes too late, when a later owner has the log, leaves that one alone.
#[tokio::test(start_paused = true)]
async fn a_late_open_leaves_the_later_owner_alone() {
    let bucket = Arc::new(InMemory::new());
    let store = Wire::new(&bucket, 20).store(1 << 20);
    let log = store.open("log", 9).await.unwrap();
    append(&log, "message 0".into()).await.unwrap();
    let late = Wire::new(&bucket, 20).store(1 << 20);
    let e = late.open("log", 3).await.err().expect("it's a later owner's");
    assert!(e.downcast_ref::<FencedError>().is_some(), "{e:#}");
    append(&log, "message 1".into()).await.unwrap();
    // Still the one stream it began with, and nothing in it but its two writes.
    let streams: Vec<_> = bucket.list(Some(&"logs/_streams".into())).map(|m| m.unwrap()).collect().await;
    assert!(streams.len() == 2 && streams.iter().all(|m| m.size > 24), "{streams:?}");
}
