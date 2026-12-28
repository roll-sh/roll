//! A machine is suspended for more than a day while it writes a database out: a layer is stored, and no state names it yet.
//! The collector has deleted the layer when the machine wakes up, as nobody named it for longer than the quarantine. A state
//! that names it now would lose what was acknowledged. So it's refused, the database ends, and its next open writes that
//! layer anew. (The clock is the process's: one test a file.)

mod common;

use bytes::Bytes;
use common::S3;
use futures::stream::BoxStream;
use object_store::path::Path;
use object_store::*;
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use sqlite_store::{Db, PAGE, Store, StoreConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
const PAGES: u32 = 200;
const LAYERS: &str = "dblog/t/sqlite/a/o/";

static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

/// One node's way to storage. While it's `asleep` no layer's answer comes, though the layer is stored.
#[derive(Debug)]
struct Sleeps {
    s3: Arc<S3>,
    asleep: AtomicBool,
}

impl std::fmt::Display for Sleeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sleeps")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Sleeps {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
        let r = self.s3.put_opts(to, body, opts).await;
        while to.as_ref().starts_with(LAYERS) && self.asleep.load(SeqCst) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        r
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.s3.put_multipart_opts(to, opts).await
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> Result<GetResult> {
        self.s3.get_opts(from, opts).await
    }
    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        self.s3.delete_stream(paths)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        self.s3.list(prefix)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.s3.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> Result<()> {
        self.s3.copy_opts(from, to, opts).await
    }
}

fn config() -> LogConfig {
    LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }
}

fn noise(round: u64, p: u32) -> Bytes {
    let mut b = vec![0; PAGE];
    StdRng::seed_from_u64(round << 32 | u64::from(p)).fill(&mut b[..]);
    b[0] = 13;
    b.into()
}

async fn commit(db: &Db, round: u64, pages: std::ops::RangeInclusive<u32>) {
    let mut w = db.write(None, SOON).await.unwrap();
    w.put(pages.map(|p| (p, noise(round, p))).collect()).await.unwrap();
    let v = w.commit(vec![], PAGES).await.unwrap().version;
    db.durable(v).await.unwrap();
}

/// How many of 200 acknowledged pages are lost. `hours`: how long the machine was suspended. The collector makes a pass
/// every six of them. It looks for what nobody names once an owner died, so one did.
async fn lost(hours: i64) -> (usize, String) {
    let s3 = S3::new(Duration::ZERO);
    let plain = Objects::over(s3.clone(), "suspended");
    let way = Arc::new(Sleeps { s3, asleep: AtomicBool::new(false) });
    let log = Log::start("one", Objects::over(way.clone(), "suspended"), config()).await.unwrap();
    let store = Store::start(log.clone(), StoreConfig { flush_commits: 4, ..Default::default() }).unwrap();
    let collector = Log::start("collector", plain.clone(), config()).await.unwrap();
    store.create("sqlite/a", Duration::ZERO).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    // (Three commits, so that the last is in the log. Not closed.)
    for _ in 0..3 {
        commit(&db, 1, 1..=1).await;
    }
    drop(db);
    let db = store.open("sqlite/a").await.unwrap();
    way.asleep.store(true, SeqCst);
    for n in 0..8 {
        commit(&db, 1, n * 25 + 1..=n * 25 + 25).await;
    }
    let layers = async || plain.list(LAYERS).await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
    for _ in 0..2000 {
        if !layers().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let before = layers().await;
    assert!(!before.is_empty(), "nothing is being written out");
    log.flush().await.unwrap();
    let mut gone = 0;
    for _ in 0..hours / 6 {
        AHEAD.fetch_add(6 * 3_600_000, SeqCst);
        gone += collector.collect_garbage().await.unwrap().gone;
    }
    let after = layers().await.len();
    assert_eq!(after == 0, hours >= 72, "after {hours} hours {after} of {} layers are there", before.len());
    way.asleep.store(false, SeqCst);
    // It stores its state now, or gives up.
    let ended = tokio::time::timeout(Duration::from_secs(2), db.lost()).await.is_ok();
    let manifest = plain.get("dblog/t/sqlite/a/manifest.json").await.unwrap().unwrap();
    let named = before.iter().filter(|k| String::from_utf8_lossy(&manifest).contains(k.as_str())).count();
    drop((db, store));
    let two = Store::start(Log::start("two", plain.clone(), config()).await.unwrap(), StoreConfig::default()).unwrap();
    let db = two.open("sqlite/a").await.unwrap();
    let mut lost = 0;
    for p in 1..=PAGES {
        lost += usize::from(!db.snapshot().unwrap().read(&[p]).await.is_ok_and(|r| r[0] == noise(1, p)));
    }
    (lost, format!("suspended for {hours} hours: {} layers stored before, {after} after a collection of {gone}; given up: {ended}; {named} of them named; {lost} of {PAGES} acknowledged pages are lost", before.len()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_that_was_suspended_names_no_layer_that_is_gone() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let mut wrong = 0;
    for hours in [0, 6, 24, 72, 120] {
        let (lost, how) = lost(hours).await;
        println!("{how}");
        wrong += lost;
    }
    assert_eq!(wrong, 0, "acknowledged pages are lost");
}
