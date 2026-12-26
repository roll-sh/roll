//! Object storage for tests: in memory, with S3's latency and its failures when asked for.
#![allow(dead_code)]

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result};
use parking_lot::Mutex;
use pg_storage::Objects;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::{Frame, LogConfig, Lsn, Opened, State};

#[derive(Debug, Clone, Copy, Default)]
pub struct Faults {
    /// Each request takes this long, ± `jitter`.
    pub latency: Duration,
    pub jitter: Duration,
    /// A write fails without having happened.
    pub refused: f64,
    /// A write happens and its answer is lost.
    pub unanswered: f64,
}

#[derive(Debug)]
pub struct Bucket {
    inner: Arc<InMemory>,
    pub faults: Mutex<Faults>,
    rng: Mutex<StdRng>,
}

impl std::fmt::Display for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "test bucket")
    }
}

impl Bucket {
    pub fn new(seed: u64, faults: Faults) -> Arc<Self> {
        Arc::new(Self { inner: Arc::new(InMemory::new()), faults: Mutex::new(faults), rng: Mutex::new(StdRng::seed_from_u64(seed)) })
    }

    /// One view of it, for one node.
    pub fn objects(self: &Arc<Self>) -> Objects {
        Objects::over(self.clone(), "test bucket")
    }

    async fn travel(&self) {
        let f = *self.faults.lock();
        if !f.latency.is_zero() {
            let ms = f.jitter.as_secs_f64() * (self.rng.lock().r#gen::<f64>() * 2.0 - 1.0);
            tokio::time::sleep(Duration::from_secs_f64((f.latency.as_secs_f64() + ms).max(0.0))).await;
        }
    }

    fn fails(&self, p: f64) -> bool {
        p > 0.0 && self.rng.lock().gen_bool(p)
    }
}

fn lost() -> object_store::Error {
    object_store::Error::Generic { store: "test", source: "the network".into() }
}

#[async_trait::async_trait]
impl ObjectStore for Bucket {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        self.travel().await;
        let f = *self.faults.lock();
        if self.fails(f.refused) {
            return Err(lost());
        }
        let r = self.inner.put_opts(location, payload, opts).await;
        if self.fails(f.unanswered) {
            return Err(lost());
        }
        r
    }

    async fn put_multipart_opts(&self, location: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.travel().await;
        self.inner.get_opts(location, options).await
    }

    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    fn list_with_offset(&self, prefix: Option<&Path>, offset: &Path) -> BoxStream<'static, Result<ObjectMeta>> {
        self.inner.list_with_offset(prefix, offset)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// Uploads as fast as they can go.
pub fn quick() -> LogConfig {
    LogConfig { min_gap: Duration::ZERO, ..Default::default() }
}

pub fn state(covered: Lsn, refs: &[&str]) -> State {
    State { state: serde_json::json!({ "at": covered }), covered, refs: refs.iter().map(|r| r.to_string()).collect() }
}

pub async fn frames(o: &mut Opened) -> Vec<Frame> {
    let mut out = Vec::new();
    while let Some(f) = o.replay.next().await {
        out.push(f.expect("replay"));
    }
    out
}

/// The payloads the log replays, as text.
pub async fn texts(o: &mut Opened) -> Vec<String> {
    frames(o).await.into_iter().map(|f| String::from_utf8(f.payload.to_vec()).unwrap()).collect()
}

pub fn bytes(s: &str) -> Bytes {
    Bytes::copy_from_slice(s.as_bytes())
}
