//! Review rv-log (8e2e4afc2a): a merge's state is stored, and storage's answer is lost. The database goes on with the layers it had, and
//! its next state names them again. So they have to be there still, also when it was branched from a database that is deleted.
//! The same for a state that waits for its turn meanwhile: a flush's beside a merge, and a large commit's.
//! (The clock is the process's: one test a file.)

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
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{At, Log, LogConfig, Tuning};

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
const PAGES: u32 = 200;
/// A commit of so many pages brings layers of its own, which a merge folds in, not a flush.
const SPILL: u32 = 160;
const MANIFEST: &str = "dblog/t/sqlite/b/manifest.json";

static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

/// One node's way to storage. 1: the first manifest that doesn't name `layer` is stored, and that isn't answered. 2: after that nothing is,
/// for the manifest. 3: once that state was given up, what is asked of the manifest waits.
#[derive(Debug)]
struct Lossy {
    s3: Arc<S3>,
    how: AtomicU64,
    layer: std::sync::OnceLock<String>,
    refused: AtomicU64,
}

impl std::fmt::Display for Lossy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("lossy")
    }
}

impl Lossy {
    fn lost(&self) -> Error {
        // (Written once, and five times more.)
        if self.refused.fetch_add(1, SeqCst) + 1 == TRIES {
            self.how.store(3, SeqCst);
        }
        Error::Generic { store: "test", source: "the network".into() }
    }
}

const TRIES: u64 = 6;

impl Lossy {
    async fn turn(&self, key: &Path) {
        while key.as_ref() == MANIFEST && self.how.load(SeqCst) == 3 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Lossy {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> Result<PutResult> {
        self.turn(to).await;
        if to.as_ref() == MANIFEST && self.how.load(SeqCst) == 2 {
            return Err(self.lost());
        }
        let lets_go = to.as_ref() == MANIFEST && self.layer.get().is_some_and(|l| !String::from_utf8_lossy(&Bytes::from(body.clone())).contains(l.as_str()));
        let r = self.s3.put_opts(to, body, opts).await;
        if lets_go && r.is_ok() && self.how.compare_exchange(1, 2, SeqCst, SeqCst).is_ok() {
            return Err(self.lost());
        }
        r
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        self.s3.put_multipart_opts(to, opts).await
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> Result<GetResult> {
        self.turn(from).await;
        if from.as_ref() == MANIFEST && self.how.load(SeqCst) == 2 {
            return Err(self.lost());
        }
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

async fn node(name: &str, objects: Objects) -> Arc<Store> {
    let log = Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }).await.unwrap();
    Store::start(log, StoreConfig { flush_commits: 1, spill_bytes: SPILL as usize * PAGE, ..Default::default() }).unwrap()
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

/// What waits for its turn to store a state while the one before, a merge's then, isn't answered.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Second {
    Nobody,
    Flush,
    LargeCommit,
}

/// `deleted`: the database it was branched from is, for longer than the quarantine.
async fn play(deleted: bool, second: Second) -> (bool, Vec<bool>) {
    let s3 = S3::new(Duration::ZERO);
    let plain = Objects::over(s3.clone(), "back");
    let way = Arc::new(Lossy { s3: s3.clone(), how: AtomicU64::new(0), layer: Default::default(), refused: AtomicU64::new(0) });
    let (one, two) = (node("one", plain.clone()).await, node("two", Objects::over(way.clone(), "back")).await);
    one.create("sqlite/a", DAY).await.unwrap();
    let a = one.open("sqlite/a").await.unwrap();
    commit(&a, 1, 1..=PAGES).await;
    a.settled().await;
    a.close().await.unwrap();
    // (No history: with some, that names the layers for as long as it goes back.)
    one.branch("sqlite/a", "sqlite/b", At::Now, Duration::ZERO).await.unwrap();
    let keys = async || plain.list("dblog/t/sqlite/a/o/").await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
    let theirs = keys().await;
    assert!(!theirs.is_empty());
    if deleted {
        one.delete("sqlite/a").await.unwrap();
    }
    one.log().flush().await.unwrap();
    AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
    // (The first commits go into the manifest.)
    let b = two.open("sqlite/b").await.unwrap();
    for i in 0..4 {
        commit(&b, 10 + i, 1..=1).await;
        b.settled().await;
    }
    let names = async || String::from_utf8(plain.get(MANIFEST).await.unwrap().unwrap().to_vec()).unwrap();
    let first = names().await;
    let theirs: Vec<String> = theirs.into_iter().filter(|k| first.contains(k.as_str())).collect();
    assert!(!theirs.is_empty(), "it still needs what it was branched with");

    way.layer.set(theirs[0].clone()).unwrap();
    way.how.store(1, SeqCst);
    // (Behind a flush's state, which has a commit more, the log refuses one from before. Not behind a merge's.)
    let last = if second == Second::Nobody { 150 } else { SPILL };
    commit(&b, 2, 1..=last).await;
    let refused = async |n: u64| {
        let there = async {
            while way.refused.load(SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), there).await.expect("a state without them is stored, and not answered");
    };
    refused(1).await;
    // Whoever comes now waits.
    let waits = (second != Second::Nobody).then(|| {
        let b = b.clone();
        tokio::spawn(async move {
            let mut w = b.write(None, SOON).await.unwrap();
            let pages = if second == Second::Flush { 3..=3 } else { 1..=PAGES };
            w.put(pages.map(|p| (p, noise(4, p))).collect()).await.unwrap();
            let v = w.commit(vec![], PAGES).await?.version;
            b.durable(v).await
        })
    });
    refused(TRIES).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let stored = names().await;
    assert!(theirs.iter().all(|k| !stored.contains(k.as_str())), "that state is stored, without them");
    let passed = one.log().collect_garbage().await.unwrap();
    let left = keys().await;
    assert!(theirs.iter().all(|k| left.contains(k)), "the branch let go of them only now");
    if deleted {
        // A collection of an earlier release, which may have its turn while nodes are replaced, deletes them at once.
        for k in &theirs {
            plain.delete(k).await.unwrap();
        }
    }
    let left = keys().await;
    let there = theirs.iter().all(|k| left.contains(k));
    way.how.store(0, SeqCst);
    // (A database that says that it can't go on is opened again, as sqlite-control does.)
    let gave_up = tokio::time::timeout(Duration::from_millis(100), b.lost()).await.is_ok();
    let heard = match waits {
        Some(w) => Some(tokio::time::timeout(SOON, w).await.unwrap().unwrap()),
        None => None,
    };
    let b = if gave_up {
        assert!(b.close().await.is_err());
        two.open("sqlite/b").await.unwrap()
    } else {
        b
    };
    commit(&b, 3, 2..=2).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let again = names().await;
    println!("deleted {deleted}, {second:?} waited and heard {heard:?}: opened again: {gave_up}; {} gone in the pass, all of a's there: {there}; named again: {}", passed.gone, theirs.iter().any(|k| again.contains(k.as_str())));
    // That node is gone. All of this was acknowledged.
    drop(b);
    let three = node("three", plain.clone()).await;
    let c = three.open("sqlite/b").await.unwrap();
    let mut right = Vec::new();
    // Of a large commit that failed nothing is there; a small one is in the log, whatever became of the state.
    let third = if second == Second::Flush { 4 } else { 2 };
    assert!(second != Second::Flush || matches!(heard, Some(Ok(()))), "{heard:?}");
    assert!(second != Second::LargeCommit || matches!(heard, Some(Err(_))), "{heard:?}");
    for (p, round) in [(1, 2), (2, 3), (3, third), (150, 2), (last + 1, 1), (PAGES, 1)] {
        let read = c.snapshot().unwrap().read(&[p]).await;
        if let Err(e) = &read {
            println!("deleted {deleted}: page {p}: {e}");
        }
        right.push(read.is_ok_and(|r| r[0] == noise(round, p)));
    }
    (there, right)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_whose_answer_was_lost_does_not_cost_the_layers_before_it() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let all = vec![true; 6];
    for second in [Second::Nobody, Second::Flush, Second::LargeCommit] {
        assert_eq!(play(false, second).await, (true, all.clone()), "{second:?}, with the database there that it was branched from");
        let (there, right) = play(true, second).await;
        assert_eq!((there, right), (false, all.clone()), "{second:?}, with that one deleted, and its layers");
    }
}
