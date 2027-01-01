//! Object storage that can be held, and a fleet on it: for what happens while the metadata's
//! owner still runs requests, or is slow to close.

use super::fleet::{Fleet, Kind, OPEN_WAIT};
use bytes::Bytes;
use futures::StreamExt;
use s3_store::{Backend, BlobAttrs, BlobSse, ByteStream, CopySource, Listed, Uploaded, UploadedPart};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;

/// What a handoff's entry in the metadata log says it is.
pub const HANDOFF: &[u8] = br#""kind":"handoff""#;
/// And a new owner's.
const TAKEOVER: &[u8] = br#""kind":"takeover""#;

/// Object storage that holds what a test asks it to: the next blobs stored, the second half of what is read of them, and a handoff's or
/// a new owner's entry in the metadata log.
pub struct Held {
    inner: Arc<dyn Backend>,
    /// How often somebody asked for an entry of the metadata's log: a standby, as a rule.
    pub entries: AtomicUsize,
    /// This many blobs wait before they're stored, until `blobs_go`.
    pub blobs: AtomicUsize,
    pub blobs_waiting: AtomicUsize,
    pub blobs_go: watch::Sender<bool>,
    /// A read of more than 1 MiB waits half way, until `reads_go`.
    pub reads: AtomicBool,
    pub reads_waiting: Arc<AtomicUsize>,
    pub reads_go: watch::Sender<bool>,
    /// The next handoff's entry waits, until `handoff_go`.
    pub handoff: AtomicBool,
    pub handoff_waiting: AtomicBool,
    pub handoff_go: watch::Sender<bool>,
    /// The next owner's store waits as it opens, until `takeover_go`.
    pub takeover: AtomicBool,
    pub takeover_waiting: AtomicBool,
    pub takeover_go: watch::Sender<bool>,
}

impl Held {
    /// Three nodes on it, whose handoffs wait up to `handoff` for requests in flight.
    pub async fn fleet(kind: Kind, name: &str, handoff: Duration) -> Option<(Arc<Held>, Fleet)> {
        Self::fleet_opening(kind, name, handoff, OPEN_WAIT).await
    }

    /// Whose requests wait up to `open_wait` for their owner's store to open.
    pub async fn fleet_opening(kind: Kind, name: &str, handoff: Duration, open_wait: Duration) -> Option<(Arc<Held>, Fleet)> {
        let mut held = None;
        let f = Fleet::start_held(kind, name, 3, (handoff, open_wait), |inner| {
            let h = Arc::new(Held {
                inner,
                entries: AtomicUsize::new(0),
                blobs: AtomicUsize::new(0),
                blobs_waiting: AtomicUsize::new(0),
                blobs_go: watch::channel(false).0,
                reads: AtomicBool::new(false),
                reads_waiting: Arc::default(),
                reads_go: watch::channel(false).0,
                handoff: AtomicBool::new(false),
                handoff_waiting: AtomicBool::new(false),
                handoff_go: watch::channel(false).0,
                takeover: AtomicBool::new(false),
                takeover_waiting: AtomicBool::new(false),
                takeover_go: watch::channel(false).0,
            });
            held = Some(h.clone());
            h
        })
        .await?;
        Some((held.unwrap(), f))
    }

    async fn go(gate: &watch::Sender<bool>) {
        gate.subscribe().wait_for(|go| *go).await.unwrap();
    }
}

#[async_trait::async_trait]
impl Backend for Held {
    fn describe(&self) -> String {
        self.inner.describe()
    }

    async fn put(&self, key: &str, body: ByteStream, len: u64, attrs: &BlobAttrs) -> anyhow::Result<Uploaded> {
        if self.blobs.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            self.blobs_waiting.fetch_add(1, Ordering::SeqCst);
            Self::go(&self.blobs_go).await;
        }
        self.inner.put(key, body, len, attrs).await
    }

    async fn put_small(&self, key: &str, data: Bytes) -> anyhow::Result<()> {
        self.inner.put_small(key, data).await
    }

    async fn put_create_only(&self, key: &str, data: Bytes) -> anyhow::Result<bool> {
        if data.windows(HANDOFF.len()).any(|w| w == HANDOFF) && self.handoff.swap(false, Ordering::SeqCst) {
            self.handoff_waiting.store(true, Ordering::SeqCst);
            Self::go(&self.handoff_go).await;
        }
        if data.windows(TAKEOVER.len()).any(|w| w == TAKEOVER) && self.takeover.swap(false, Ordering::SeqCst) {
            self.takeover_waiting.store(true, Ordering::SeqCst);
            Self::go(&self.takeover_go).await;
        }
        self.inner.put_create_only(key, data).await
    }

    async fn get_blob(&self, key: &str, range: Option<Range<u64>>, sse: Option<&BlobSse>) -> anyhow::Result<Option<(u64, ByteStream)>> {
        if key.contains("/wal/") {
            self.entries.fetch_add(1, Ordering::SeqCst);
        }
        let got = self.inner.get_blob(key, range, sse).await?;
        if !self.reads.load(Ordering::SeqCst) {
            return Ok(got);
        }
        Ok(got.map(|(len, body)| {
            let (waiting, go) = (self.reads_waiting.clone(), self.reads_go.subscribe());
            let held = body.scan(0, move |sent, b| {
                let half = len > 1 << 20 && *sent < len / 2;
                *sent += b.as_ref().map_or(0, |b| b.len() as u64);
                let (waits, waiting, mut go) = (half && *sent >= len / 2, waiting.clone(), go.clone());
                async move {
                    if waits {
                        waiting.fetch_add(1, Ordering::SeqCst);
                        go.wait_for(|go| *go).await.unwrap();
                    }
                    Some(b)
                }
            });
            (len, held.boxed())
        }))
    }

    async fn head(&self, key: &str) -> anyhow::Result<Option<Listed>> {
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> anyhow::Result<()> {
        self.inner.delete(key).await
    }

    async fn list_page(&self, prefix: &str, start_after: Option<&str>, max: usize) -> anyhow::Result<(Vec<Listed>, bool)> {
        self.inner.list_page(prefix, start_after, max).await
    }

    async fn create_multipart(&self, key: &str, attrs: &BlobAttrs) -> anyhow::Result<String> {
        self.inner.create_multipart(key, attrs).await
    }

    async fn upload_part(&self, key: &str, upload_id: &str, part: u32, body: ByteStream, len: u64, sse: Option<&BlobSse>) -> anyhow::Result<UploadedPart> {
        self.inner.upload_part(key, upload_id, part, body, len, sse).await
    }

    async fn upload_part_copy(&self, key: &str, upload_id: &str, part: u32, src: &CopySource<'_>, sse: Option<&BlobSse>) -> anyhow::Result<UploadedPart> {
        self.inner.upload_part_copy(key, upload_id, part, src, sse).await
    }

    async fn copy(&self, src: &CopySource<'_>, key: &str, attrs: &BlobAttrs) -> anyhow::Result<Uploaded> {
        self.inner.copy(src, key, attrs).await
    }

    async fn complete_multipart(&self, key: &str, upload_id: &str, parts: &[(u32, String)], sse: Option<&BlobSse>) -> anyhow::Result<()> {
        self.inner.complete_multipart(key, upload_id, parts, sse).await
    }

    async fn abort_multipart(&self, key: &str, upload_id: &str) -> anyhow::Result<()> {
        self.inner.abort_multipart(key, upload_id).await
    }
}
