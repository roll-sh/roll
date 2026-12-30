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

/// The last owner cuts the log, says so and deletes what's before, while the next one opens it. That
/// one may have looked at the log's start before: it doesn't put the old one back.
#[tokio::test(start_paused = true)]
async fn what_the_last_owner_cut_stays_cut() {
    let mut cut_meanwhile = 0;
    for after in (0..1500).step_by(25) {
        let bucket = Arc::new(InMemory::new());
        let first = async || {
            let marker = bucket.get(&"logs/log/epoch".into()).await.unwrap().bytes().await.unwrap();
            serde_json::from_slice::<serde_json::Value>(&marker).unwrap()["first"].as_u64().unwrap()
        };
        let store = Wire::new(&bucket, 2).store(200);
        let log = store.open("log", 1).await.unwrap();
        for i in 0..60 {
            append(&log, format!("message {i}")).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let end = log.bounds().1;
        let next = Wire::new(&bucket, 100).store(1 << 20);
        let opens = tokio::spawn(async move {
            loop {
                // What it looks at can go before it's read. Its queue tries again then.
                match next.open("log", 2).await {
                    Ok(log) => return log,
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(after)).await;
        let _ = log.truncate_prefix(end - 5).await;
        drop(log);
        store.released("log").await;
        let said = first().await;
        cut_meanwhile += (said > 0 && !opens.is_finished()) as u32;
        let log = opens.await.unwrap();
        assert!(first().await >= said, "after {after} ms: it said {said}, and now {}", first().await);
        let (mut at, mut got) = (log.bounds().0, Vec::new());
        while at < log.bounds().1 {
            let b = log.read(at, 100, 1 << 20).await.unwrap();
            let Some((last, _)) = b.last() else { break };
            at = last + 1;
            got.extend(b.into_iter().map(|(_, e)| String::from_utf8(e.to_vec()).unwrap()).filter(|e| !e.is_empty()));
        }
        assert_eq!(got, (60 - got.len()..60).map(|i| format!("message {i}")).collect::<Vec<_>>(), "after {after} ms");
        assert!(got.len() >= 5, "after {after} ms: {got:?}");
    }
    assert!(cut_meanwhile > 5, "it never came to that");
}
