//! A write lands, and storage's answer is lost, that to every retry too. Whoever wrote doesn't know it, and what that write
//! let go of may be deleted at once: the tables that a branch has of a database deleted long ago, by a node of a release that did so
//! (`Play::collect`). Nothing that was acknowledged may be lost by that. (These tests move the clock of the process: a file of their own.)

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults, key};
use futures::stream::BoxStream;
use kv_store::*;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult};
use parking_lot::Mutex;
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{At, Log, LogConfig, Tuning};

const MS: Duration = Duration::from_millis(1);
const PARENT: &str = "dblog/t/mysql/a/";
const BRANCH: &str = "dblog/t/mysql/b/";
/// A write that fails is tried so often.
const TRIES: usize = 6;

static AHEAD: AtomicI64 = AtomicI64::new(0);
/// The clock is everybody's. A day that passes in the middle of another test's write is a machine that slept that long:
/// its log gives up all open databases, as it should.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

/// Which write's answer is lost.
#[derive(Clone, Debug, PartialEq)]
enum Lose {
    Nobodys,
    /// Of the first manifest that doesn't name this.
    Without(String),
    /// Of the branch's so many-th write: of its manifest, or (`tables`) of its tables and large values.
    Nth { n: usize, tables: bool },
}

#[derive(Debug, Default)]
struct Way {
    lose: Option<Lose>,
    /// The key whose write landed unanswered. From then on nothing is heard of it, asked or written.
    silent: Option<String>,
    /// There was one.
    lost: bool,
    refused: usize,
    /// Writes of manifests, of the others.
    writes: [usize; 2],
}

/// One node's way to storage.
#[derive(Debug)]
struct Lossy(Arc<Bucket>, Mutex<Way>);

impl std::fmt::Display for Lossy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("lossy")
    }
}

fn no_answer() -> object_store::Error {
    object_store::Error::Generic { store: "test", source: "the network".into() }
}

impl Lossy {
    fn is_silent(&self, key: &Path) -> bool {
        let mut w = self.1.lock();
        let is = w.silent.as_deref() == Some(key.as_ref());
        w.refused += usize::from(is);
        is
    }

    /// Whether this write is the one, once it's stored.
    fn loses(&self, key: &str, body: &Bytes) -> bool {
        let Some(name) = key.strip_prefix(BRANCH) else { return false };
        let tables = name != "manifest.json";
        if tables && !name.starts_with("o/") {
            return false;
        }
        let mut w = self.1.lock();
        let n = w.writes[usize::from(tables)];
        w.writes[usize::from(tables)] += 1;
        match &w.lose {
            Some(Lose::Without(k)) => !tables && !String::from_utf8_lossy(body).contains(k),
            Some(l @ Lose::Nth { .. }) => *l == Lose::Nth { n, tables },
            _ => false,
        }
    }

    fn heard_again(&self) {
        let mut w = self.1.lock();
        (w.lose, w.silent) = (None, None);
    }
}

#[async_trait::async_trait]
impl ObjectStore for Lossy {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> object_store::Result<PutResult> {
        if self.is_silent(to) {
            return Err(no_answer());
        }
        let loses = self.loses(to.as_ref(), &Bytes::from(body.clone()));
        let r = self.0.put_opts(to, body, opts).await;
        if loses && r.is_ok() {
            let mut w = self.1.lock();
            (w.silent, w.lose, w.lost, w.refused) = (Some(to.to_string()), None, true, 1);
            return Err(no_answer());
        }
        r
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.0.put_multipart_opts(to, opts).await
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> object_store::Result<GetResult> {
        if self.is_silent(from) {
            return Err(no_answer());
        }
        self.0.get_opts(from, opts).await
    }
    fn delete_stream(&self, paths: BoxStream<'static, object_store::Result<Path>>) -> BoxStream<'static, object_store::Result<Path>> {
        self.0.delete_stream(paths)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.0.list(prefix)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.0.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> object_store::Result<()> {
        self.0.copy_opts(from, to, opts).await
    }
}

async fn node(name: &str, objects: Objects, spill: &std::path::Path) -> (Arc<Log>, Arc<Store>) {
    let log = Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }).await.unwrap();
    // No cache to speak of: what is read is in storage.
    let options = StoreOptions { cache_bytes: 1, table_bytes: 64 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, large_value: 8 << 10, tx_memory: 32 << 10, spill_dir: Some(spill.join(name)), ..Default::default() };
    (log.clone(), Store::new(log, options).unwrap())
}

/// What doesn't pack.
fn value(round: u64, n: u32) -> Bytes {
    let mut b = vec![0; if n % 16 == 7 { 9000 } else { 1000 }];
    StdRng::seed_from_u64(round << 32 | u64::from(n)).fill(&mut b[..]);
    b.into()
}

/// By row: the round that wrote it, or of several which of them isn't known.
type Rows = BTreeMap<u32, Vec<u64>>;

async fn write(db: &Db, round: u64, rows: impl IntoIterator<Item = u32>, known: &mut Rows) -> Result<()> {
    let rows: Vec<u32> = rows.into_iter().collect();
    for n in &rows {
        known.entry(*n).or_default().push(round);
    }
    let tx = db.begin(TxOptions::default())?;
    for n in &rows {
        tx.load(key(*n), Some(value(round, *n))).await?;
    }
    tx.commit().await?;
    rows.iter().for_each(|n| *known.get_mut(n).unwrap() = vec![round]);
    Ok(())
}

/// What is wrong with what `db` has.
async fn wrong(db: &Db, known: &Rows) -> Vec<String> {
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut out = Vec::new();
    for (n, rounds) in known {
        match tx.get(&key(*n)).await {
            Ok(Some(v)) if rounds.iter().any(|r| v == value(*r, *n)) => {}
            // (Nobody was told that it's there.)
            Ok(None) if rounds.len() > 1 && rounds[0] == NEVER => {}
            Ok(v) => out.push(format!("row {n}: {} instead of round {rounds:?}", v.map_or("nothing", |_| "another"))),
            Err(e) => out.push(format!("row {n}: {e}")),
        }
    }
    out
}

/// The round of a row that isn't there yet.
const NEVER: u64 = 0;

struct Play {
    way: Arc<Lossy>,
    plain: Objects,
    /// `one` made the parent and collects garbage; `two` has the branch.
    one: Arc<Log>,
    two: Arc<Store>,
    known: Rows,
    /// The parent's tables that the branch began with.
    theirs: BTreeSet<String>,
    deleted: bool,
    dir: tempfile::TempDir,
}

impl Play {
    /// A branch without history of a database, which is `deleted` for longer than the quarantine.
    async fn new(deleted: bool) -> Play {
        Tuning { clock: now, ..Tuning::DEFAULT }.set();
        let dir = tempfile::tempdir().unwrap();
        let bucket = Bucket::new(1, Faults::default());
        let way = Arc::new(Lossy(bucket.clone(), Default::default()));
        let plain = Objects::over(bucket, "lost");
        let (one, store) = node("one", plain.clone(), dir.path()).await;
        let (_, two) = node("two", Objects::over(way.clone(), "lost"), dir.path()).await;
        store.create("mysql/a", DAY).await.unwrap();
        let a = store.open("mysql/a").await.unwrap();
        let mut known = Rows::new();
        write(&a, 1, 0..40, &mut known).await.unwrap();
        a.flush().await.unwrap();
        a.close().await.unwrap();
        one.branch("mysql/a", "mysql/b", At::Now, Duration::ZERO).await.unwrap();
        let mut p = Play { way, plain, one, two, known, theirs: BTreeSet::new(), deleted, dir };
        p.theirs = p.tables_of(PARENT).await;
        assert!(!p.theirs.is_empty());
        if deleted {
            p.one.delete("mysql/a").await.unwrap();
        }
        p.one.flush().await.unwrap();
        AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
        p
    }

    async fn tables_of(&self, whose: &str) -> BTreeSet<String> {
        self.plain.list(&format!("{whose}o/")).await.unwrap().into_iter().map(|o| o.0).collect()
    }

    /// The parent's tables that the branch's stored manifest names.
    async fn named(&self) -> BTreeSet<String> {
        let m = self.plain.get(&format!("{BRANCH}manifest.json")).await.unwrap().unwrap();
        let m = String::from_utf8_lossy(&m);
        self.theirs.iter().filter(|k| m.contains(k.as_str())).cloned().collect()
    }

    /// A collection leaves what the branch let go of a moment ago. One of an earlier release, which may have its turn while nodes are
    /// replaced, deletes what it has of a deleted parent's.
    async fn collect(&self) {
        let before = self.tables_of(PARENT).await;
        self.one.collect_garbage().await.unwrap();
        assert_eq!(self.tables_of(PARENT).await, before);
        if self.deleted {
            for key in self.theirs.difference(&self.named().await) {
                self.plain.delete(key).await.unwrap();
            }
        }
    }

    /// If an answer was lost by now, everybody has given up by then: what isn't needed any more is deleted, and storage is
    /// heard again. Whether that was so.
    async fn collected(&self) -> bool {
        if self.way.1.lock().silent.is_none() {
            return false;
        }
        for _ in 0..2000 {
            if self.way.1.lock().refused >= TRIES {
                break;
            }
            tokio::time::sleep(MS * 5).await;
        }
        tokio::time::sleep(MS * 50).await;
        self.collect().await;
        self.way.heard_again();
        true
    }

    /// The branch: `db`, or opened again if that one says that it can't go on, as whoever serves it does.
    async fn go_on(&self, db: Db) -> (Db, bool) {
        if tokio::time::timeout(MS * 20, db.gone()).await.is_err() {
            return (db, false);
        }
        drop(db);
        (self.open().await, true)
    }

    /// Whoever had it may have it still: that is claimed with a write of its own.
    async fn open(&self) -> Db {
        match self.two.open_claiming("mysql/b", true).await {
            Ok(db) => db,
            Err(e) => {
                assert!(self.collected().await, "{e}");
                self.two.open_claiming("mysql/b", true).await.unwrap()
            }
        }
    }

    /// That node is gone. What does another find?
    async fn found_by_another(&self) -> Vec<String> {
        let (_, three) = node("three", self.plain.clone(), self.dir.path()).await;
        let db = three.open("mysql/b").await.unwrap();
        wrong(&db, &self.known).await
    }
}

/// The first state without the parent's table is stored, and nobody hears so. The table is deleted at once. The next state may
/// not name it.
///
/// Two things see to that, and either would do: a database whose state couldn't be stored ends (`DbInner::publish`), and
/// a merge puts its tables in the old ones' place before it stores a state, and never takes that back (`DbInner::merge`).
/// Without both this fails, and so does the test below.
async fn a_merge_whose_answer_is_lost(deleted: bool) {
    let mut p = Play::new(deleted).await;
    let mut db = p.two.open("mysql/b").await.unwrap();
    // (The first commits go into the manifest.)
    for round in 2..6 {
        write(&db, round, [round as u32], &mut p.known).await.unwrap();
    }
    assert_eq!(p.named().await, p.theirs, "it needs what it was branched with");
    let first = p.theirs.iter().find(|k| k.contains("/o/table-")).unwrap().clone();
    p.way.1.lock().lose = Some(Lose::Without(first.clone()));
    let mut round = 10;
    while p.way.1.lock().silent.is_none() {
        assert!(round < 60, "no merge took the parent's table along");
        // Rows of the parent that nobody writes stay: from 25 on.
        write(&db, round, (0..25).filter(|n| (n + round as u32).is_multiple_of(2)), &mut p.known).await.unwrap();
        db.flush().await.unwrap();
        tokio::time::sleep(MS * 200).await;
        round += 1;
    }
    let before = p.tables_of(PARENT).await;
    assert!(before.contains(&first), "it's there until the state without it is stored");
    assert!(p.collected().await);
    // That is the case: the state is stored, and without it; and it's gone.
    assert!(!p.named().await.contains(&first), "the state without the parent's table isn't stored");
    let there = p.tables_of(PARENT).await;
    assert_eq!(there.contains(&first), !deleted, "whether the parent's table is there");
    let gave_up;
    (db, gave_up) = p.go_on(db).await;
    let now = wrong(&db, &p.known).await;
    // Another commit, and with it another state.
    write(&db, 100, [3, 30], &mut p.known).await.unwrap();
    let flushed = db.flush().await;
    tokio::time::sleep(MS * 200).await;
    let again = p.named().await;
    println!("deleted {deleted}: merged after round {round}; opened again: {gave_up}; the parent's tables: {} of {} there, named again: {again:?}; flushed: {flushed:?}", there.len(), p.theirs.len());
    drop(db);
    let later = p.found_by_another().await;
    assert!(now.is_empty() && later.is_empty(), "deleted {deleted}, opened again: {gave_up}: wrong then: {now:?}; wrong for another node: {later:?}");
    assert!(!again.contains(&first), "a state names what an earlier one let go of");
}

#[tokio::test(start_paused = true)]
async fn a_state_whose_answer_was_lost_doesnt_cost_what_it_let_go_of() {
    let _alone = ONE_AT_A_TIME.lock().await;
    a_merge_whose_answer_is_lost(false).await;
    a_merge_whose_answer_is_lost(true).await;
}

/// Another state waits for its turn behind that one, of a flush or of a transaction too large for memory. The database is
/// given up, and it isn't stored any more. The parent's table is deleted in between.
async fn a_state_that_waited(large: bool) {
    let mut p = Play::new(true).await;
    let db = p.two.open("mysql/b").await.unwrap();
    let first = p.theirs.iter().find(|k| k.contains("/o/table-")).unwrap().clone();
    assert!(p.named().await.contains(&first));
    p.way.1.lock().lose = Some(Lose::Without(first.clone()));
    let silent = || p.way.1.lock().silent.is_some();
    let number = async || {
        let m = p.plain.get(&format!("{BRANCH}manifest.json")).await.unwrap().unwrap();
        serde_json::from_slice::<serde_json::Value>(&m).unwrap()["number"].as_u64().unwrap()
    };
    let mut round = 10;
    // Something that no table has yet: a commit is there for a flush at once, stored or not.
    let more = loop {
        assert!(round < 60, "no merge took the parent's table along");
        write(&db, round, (0..25).filter(|n| (n + round as u32).is_multiple_of(2)), &mut p.known).await.unwrap();
        db.flush().await.unwrap();
        p.known.get_mut(&3).unwrap().push(round + 100);
        let (its, r) = (db.clone(), round + 100);
        let more = tokio::spawn(async move { write(&its, r, [3], &mut Rows::new()).await });
        for _ in 0..200 {
            if silent() {
                break;
            }
            tokio::time::sleep(MS).await;
        }
        if silent() {
            break more;
        }
        more.await.unwrap().unwrap();
        *p.known.get_mut(&3).unwrap() = vec![round + 100];
        round += 1;
    };
    if large {
        (40..140).for_each(|n| p.known.entry(n).or_insert_with(|| vec![NEVER]).push(500));
    }
    let its = db.clone();
    let waits = tokio::spawn(async move { if large { write(&its, 500, 40..140, &mut Rows::new()).await } else { its.flush().await } });
    tokio::time::sleep(MS * 20).await;
    assert!(!waits.is_finished() && p.way.1.lock().refused < TRIES);
    let lost = number().await;
    p.collect().await;
    assert!(!p.tables_of(PARENT).await.contains(&first), "the parent's table is there");
    while p.way.1.lock().refused < TRIES {
        tokio::time::sleep(MS).await;
    }
    p.way.heard_again();
    let waited = waits.await.unwrap();
    let _ = more.await.unwrap();
    assert!(matches!(waited, Err(Error::Gone(_))) && number().await == lost, "the state that waited is stored: {waited:?}");
    let (db, gave_up) = p.go_on(db).await;
    println!("large {large}: opened again: {gave_up}; the state that waited: {waited:?}; it names {:?}", p.named().await);
    assert!(!p.named().await.contains(&first), "it names what the one before let go of");
    let now = wrong(&db, &p.known).await;
    drop(db);
    let later = p.found_by_another().await;
    assert!(now.is_empty() && later.is_empty(), "large {large}: wrong then: {now:?}; wrong for another node: {later:?}");
}

#[tokio::test(start_paused = true)]
async fn a_state_that_waited_behind_a_lost_answer_names_nothing_that_is_gone() {
    let _alone = ONE_AT_A_TIME.lock().await;
    a_state_that_waited(false).await;
    a_state_that_waited(true).await;
}

/// What a database does in its life, with the answer to one of its writes lost: each in turn. How many writes there were.
async fn a_life(lose: Lose) -> [usize; 2] {
    let mut p = Play::new(true).await;
    p.way.1.lock().lose = Some(lose.clone());
    let mut db = p.open().await;
    let mut opened = 0;
    for step in 0..26u64 {
        let round = 10 + step;
        let done = match step {
            // Too much for memory: its tables are named before it commits.
            9 | 19 => {
                (40..140).for_each(|n| _ = p.known.entry(n).or_insert_with(|| vec![NEVER]));
                write(&db, round, 40..140, &mut p.known).await
            }
            14 | 22 => db.close().await,
            _ => {
                let w = write(&db, round, (0..25).filter(|n| (n + step as u32) % 3 != 1), &mut p.known).await;
                if w.is_ok() { db.flush().await } else { w }
            }
        };
        tokio::time::sleep(MS * 100).await;
        let now = p.collected().await;
        let lost = p.way.1.lock().lost;
        assert!(done.is_ok() || lost, "{lose:?}: step {step}: {done:?}");
        let again;
        (db, again) = p.go_on(db).await;
        opened += usize::from(again);
        if now {
            let bad = wrong(&db, &p.known).await;
            assert!(bad.is_empty(), "{lose:?}, lost at step {step}, opened again: {again}: {bad:?}");
        }
    }
    let (writes, lost) = { let w = p.way.1.lock(); (w.writes, w.lost) };
    drop(db);
    let bad = p.found_by_another().await;
    assert!(bad.is_empty(), "{lose:?}, opened {opened} times: {bad:?}");
    assert_eq!(lost, lose != Lose::Nobodys, "{lose:?}");
    writes
}

#[tokio::test(start_paused = true)]
async fn no_write_whose_answer_was_lost_costs_anything() {
    let _alone = ONE_AT_A_TIME.lock().await;
    let [manifests, tables] = a_life(Lose::Nobodys).await;
    println!("{manifests} manifests, {tables} tables and large values");
    assert!(manifests > 40 && tables > 30, "{manifests}, {tables}");
    // (Which of them there are changes with the first that is lost, so not quite all of the last ones are reached.)
    for n in 0..manifests.min(tables) - 4 {
        a_life(Lose::Nth { n, tables: true }).await;
    }
    for n in 0..manifests - 6 {
        a_life(Lose::Nth { n, tables: false }).await;
    }
}
