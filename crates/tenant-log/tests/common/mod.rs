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
    /// A write takes 250 ms.
    pub slow: f64,
    /// Bytes a second of one write. 0: no limit.
    pub speed: usize,
    /// What time it is, in ms. A write that was sent more than 15 minutes before it arrives is refused, as S3 does by its
    /// signature (RequestTimeTooSkewed). object_store signs a request once, however often it sends it.
    pub clock: Option<fn() -> i64>,
}

/// Requests with this in their key wait. They go on in the order they came (tokio's `watch` would wake them in
/// any).
#[derive(Debug, Default)]
struct Hold {
    what: Mutex<Option<String>>,
    changed: tokio::sync::Notify,
}

impl Hold {
    async fn pass(&self, key: &str) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.what.lock().as_ref().is_none_or(|h| !key.contains(h.as_str())) {
                return;
            }
            changed.await;
        }
    }
}

#[derive(Debug)]
pub struct Bucket {
    inner: Arc<InMemory>,
    pub faults: Arc<Mutex<Faults>>,
    rng: Mutex<StdRng>,
    dead: tokio::sync::watch::Sender<bool>,
    hold: Arc<Hold>,
    answers: Hold,
    /// Creates on their way, by key. S3 answers 409 to one that meets another (ConditionalRequestConflict).
    pub conflicts: std::sync::atomic::AtomicBool,
    /// So many writes get no answer, ever, and don't happen.
    pub hangs: std::sync::atomic::AtomicUsize,
    /// Of so many reads of manifests every second one fails. (A write that met another reads what is there itself first.)
    pub unread: std::sync::atomic::AtomicUsize,
    /// Deletions of what has this in its key are refused.
    pub undeletable: Arc<Mutex<Option<String>>>,
    creating: Mutex<std::collections::HashSet<String>>,
    /// What became of writes that arrived after their sender had given up on them ([`Late`]).
    pub late: Arc<Mutex<Vec<&'static str>>>,
}

impl std::fmt::Display for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "test bucket")
    }
}

impl Bucket {
    pub fn new(seed: u64, faults: Faults) -> Arc<Self> {
        Arc::new(Self { inner: Arc::new(InMemory::new()), faults: Arc::new(Mutex::new(faults)), rng: Mutex::new(StdRng::seed_from_u64(seed)), dead: Default::default(), hold: Default::default(), answers: Default::default(), conflicts: Default::default(), hangs: Default::default(), unread: Default::default(), undeletable: Default::default(), creating: Default::default(), late: Default::default() })
    }

    /// Every object there is, and one with just those.
    pub async fn all(self: &Arc<Self>) -> Vec<(String, Vec<u8>)> {
        let (objects, mut all) = (self.objects(), Vec::new());
        for (key, _) in objects.list("").await.unwrap() {
            let bytes = objects.get(&key).await.unwrap().unwrap().to_vec();
            all.push((key, bytes));
        }
        all.sort();
        all
    }

    pub async fn of(all: Vec<(String, Vec<u8>)>) -> Arc<Self> {
        let b = Self::new(1, Faults::default());
        for (key, bytes) in all {
            b.objects().put(&key, bytes.into()).await.unwrap();
        }
        b
    }

    /// The same objects over a connection of its own, which can [`Bucket::die`].
    pub fn another(&self) -> Arc<Self> {
        let rng = StdRng::seed_from_u64(self.rng.lock().r#gen());
        Arc::new(Self { inner: self.inner.clone(), faults: self.faults.clone(), rng: Mutex::new(rng), dead: Default::default(), hold: Default::default(), answers: Default::default(), conflicts: Default::default(), hangs: Default::default(), unread: Default::default(), undeletable: Default::default(), creating: Default::default(), late: self.late.clone() })
    }

    /// Writes, lists and deletions of this connection whose key has `what` in it wait until it's `None`.
    pub fn hold(&self, what: Option<&str>) {
        *self.hold.what.lock() = what.map(String::from);
        self.hold.changed.notify_waiters();
    }

    /// Writes of this connection whose key has `what` in it are stored, and their answers wait until it's `None`.
    pub fn hold_answers(&self, what: Option<&str>) {
        *self.answers.what.lock() = what.map(String::from);
        self.answers.changed.notify_waiters();
    }

    async fn held(&self, key: &Path) {
        self.hold.pass(key.as_ref()).await;
    }

    /// Whoever uses this connection is no more: no answer comes, and of the requests on their way
    /// some arrive.
    pub fn die(&self) {
        self.dead.send_replace(true);
    }

    async fn alive(&self) {
        if *self.dead.borrow() {
            std::future::pending::<()>().await;
        }
    }

    /// One view of it, for one node. With `LATE=1` as in life: see [`Late`].
    pub fn objects(self: &Arc<Self>) -> Objects {
        if std::env::var_os("LATE").is_some() { self.late() } else { Objects::over(self.clone(), "test bucket") }
    }

    pub fn late(self: &Arc<Self>) -> Objects {
        Objects::over(Arc::new(Late(self.clone())), "test bucket")
    }

    /// To the bucket: half the time of a request.
    async fn travel(&self) {
        self.alive().await;
        let f = *self.faults.lock();
        if !f.latency.is_zero() {
            let ms = f.jitter.as_secs_f64() * (self.rng.lock().r#gen::<f64>() * 2.0 - 1.0);
            tokio::time::sleep(Duration::from_secs_f64((f.latency.as_secs_f64() + ms).max(0.0) / 2.0)).await;
        }
    }

    /// What is there half a round trip from now.
    fn slowly(&self, inner: Arc<InMemory>, prefix: Option<Path>, offset: Option<Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let (half, dead, hold) = (self.faults.lock().latency / 2, *self.dead.borrow(), self.hold.clone());
        futures::stream::once(async move {
            let key = prefix.as_ref().map_or(String::new(), |p| p.to_string());
            hold.pass(&key).await;
            if dead {
                std::future::pending::<()>().await;
            }
            if !half.is_zero() {
                tokio::time::sleep(half).await;
            }
            let listed = match &offset {
                Some(o) => inner.list_with_offset(prefix.as_ref(), o),
                None => inner.list(prefix.as_ref()),
            };
            let all: Vec<_> = listed.collect().await;
            if !half.is_zero() {
                tokio::time::sleep(half).await;
            }
            futures::stream::iter(all)
        })
        .flatten()
        .boxed()
    }

    /// What a write that came late found there.
    async fn met(&self, key: &Path, sent: &Bytes, stored: bool) -> &'static str {
        let there = match self.inner.get_opts(key, GetOptions::default()).await {
            Ok(r) => r.bytes().await.unwrap(),
            Err(_) => return "late: gone",
        };
        if stored || there == *sent {
            return if stored { "late: stored" } else { "late: there already" };
        }
        if !key.as_ref().ends_with("/manifest.json") {
            return "late: after a fence";
        }
        let read = |raw: &[u8]| serde_json::from_slice::<serde_json::Value>(raw).unwrap();
        let (there, sent) = (read(&there), read(sent));
        match () {
            _ if !there["deleted_ms"].is_null() => "late: after a delete",
            _ if there["epoch"].as_u64() > sent["epoch"].as_u64() => "late: after a takeover",
            _ => "late: after another write",
        }
    }

    fn fails(&self, p: f64) -> bool {
        p > 0.0 && self.rng.lock().gen_bool(p)
    }
}

/// Also when it fails, or nobody waits for it any more.
struct OnItsWay<'a>(&'a Bucket, &'a str);

impl Drop for OnItsWay<'_> {
    fn drop(&mut self) {
        self.0.creating.lock().remove(self.1);
    }
}

/// (Review rv-log.) A write whose sender has given up on it goes on: the bytes are on their way, and may
/// land long after. Without this, dropping the future takes the request back, which nobody can.
#[derive(Debug)]
pub struct Late(Arc<Bucket>);

impl std::fmt::Display for Late {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "test bucket")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Late {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let (b, to, sender) = (self.0.clone(), location.clone(), Arc::new(()));
        let waits = Arc::downgrade(&sender);
        let r = tokio::spawn(async move {
            let r = b.put_opts(&to, payload.clone(), opts).await;
            if waits.strong_count() == 0 {
                let what = b.met(&to, &Bytes::from(payload), r.is_ok()).await;
                b.late.lock().push(what);
            }
            r
        })
        .await;
        drop(sender);
        r.expect("a write")
    }
    async fn put_multipart_opts(&self, location: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.0.put_multipart_opts(location, opts).await
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.0.get_opts(location, options).await
    }
    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.0.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.0.list(prefix)
    }
    fn list_with_offset(&self, prefix: Option<&Path>, offset: &Path) -> BoxStream<'static, Result<ObjectMeta>> {
        self.0.list_with_offset(prefix, offset)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.0.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.0.copy_opts(from, to, options).await
    }
}

fn lost() -> object_store::Error {
    object_store::Error::Generic { store: "test", source: "the network".into() }
}

#[async_trait::async_trait]
impl ObjectStore for Bucket {
    async fn put_opts(&self, location: &Path, payload: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let time = || self.faults.lock().clock.map_or(0, |now| now());
        let signed = time();
        self.travel().await;
        let f = *self.faults.lock();
        self.held(location).await;
        if self.hangs.try_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
            std::future::pending::<()>().await;
        }
        let create = matches!(opts.mode, object_store::PutMode::Create) && self.conflicts.load(std::sync::atomic::Ordering::Relaxed);
        if create && !self.creating.lock().insert(location.to_string()) {
            self.travel().await;
            // What object_store makes of a 409 (client/retry.rs, `RetryError::error`).
            return Err(object_store::Error::AlreadyExists { path: location.to_string(), source: "409 ConditionalRequestConflict".into() });
        }
        let on_its_way = create.then(|| OnItsWay(self, location.as_ref()));
        if f.speed > 0 {
            tokio::time::sleep(Duration::from_secs_f64(payload.content_length() as f64 / f.speed as f64)).await;
        }
        if self.fails(f.slow) {
            tokio::time::sleep(Duration::from_millis(225)).await;
        }
        if self.fails(f.refused) {
            return Err(lost());
        }
        if *self.dead.borrow() && self.fails(0.5) {
            self.alive().await;
        }
        if time() - signed > 15 * 60_000 {
            return Err(object_store::Error::PermissionDenied { path: location.to_string(), source: "403 RequestTimeTooSkewed".into() });
        }
        let r = self.inner.put_opts(location, payload, opts).await;
        drop(on_its_way);
        self.answers.pass(location.as_ref()).await;
        self.travel().await;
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
        let unread = location.as_ref().ends_with("/manifest.json") && !options.head;
        if unread && self.unread.try_update(std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed, |n| n.checked_sub(1)).is_ok_and(|n| n % 2 == 1) {
            return Err(lost());
        }
        let r = self.inner.get_opts(location, options).await;
        self.travel().await;
        if self.fails(self.faults.lock().refused) { Err(lost()) } else { r }
    }

    fn delete_stream(&self, locations: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let (hold, undeletable) = (self.hold.clone(), self.undeletable.clone());
        let held = move |l: Result<Path>| {
            let (hold, undeletable) = (hold.clone(), undeletable.clone());
            async move {
                let key = l?;
                hold.pass(key.as_ref()).await;
                let refused = undeletable.lock().as_ref().is_some_and(|u| key.as_ref().contains(u.as_str()));
                if refused { Err(lost()) } else { Ok(key) }
            }
        };
        self.inner.delete_stream(locations.then(held).boxed())
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.slowly(self.inner.clone(), prefix.cloned(), None)
    }

    fn list_with_offset(&self, prefix: Option<&Path>, offset: &Path) -> BoxStream<'static, Result<ObjectMeta>> {
        self.slowly(self.inner.clone(), prefix.cloned(), Some(offset.clone()))
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// Uploads as fast as they can go. Storage may be as slow as a test likes: who commits waits for it.
pub fn quick() -> LogConfig {
    LogConfig { min_gap: Duration::ZERO, answer: Duration::from_secs(3600), ..Default::default() }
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

/// Unix ms that go by tokio's clock, which tests stop and which then runs only while all wait.
pub fn virtual_ms() -> i64 {
    static START: std::sync::OnceLock<tokio::time::Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(tokio::time::Instant::now);
    // Runtimes started before the first asked are a little behind it.
    1_800_000_000_000 + (tokio::time::Instant::now() + Duration::from_secs(3600) - start).as_millis() as i64
}
