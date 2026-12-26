//! Several sessions at once on slow storage, with locks, flushes, merges, dropped tables and
//! transactions that spill, and every answer checked against the history of commits afterwards:
//!
//! - what a transaction read with locks is what the commit just before its own left, ranges too
//!   (at REPEATABLE READ);
//! - its plain reads all see one moment, and not one before a commit it had been told of, or whose
//!   lock it was given;
//! - at the end, and opened elsewhere, there is what the last commit left, and of dropped tables
//!   nothing.
//!
//! The clock stands still while anybody has something to do, so a seed always goes the same way.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::sleep;

type Map = BTreeMap<Bytes, Bytes>;
/// Changes on top of a state.
type Changes = BTreeMap<Bytes, Option<Bytes>>;

const KEYS: u32 = 250;
const TABLE: u64 = 1;

enum Seen {
    /// Plain reads with the same number share a snapshot. `after`: everything acknowledged when it
    /// was taken; `when`: the moment.
    Plain { snapshot: u32, after: Version, when: u64, range: KeyRange, rows: Vec<(Bytes, Bytes)> },
    /// `all`: every row of the range, else only those.
    Locked { all: bool, range: KeyRange, rows: Vec<(Bytes, Bytes)> },
    Insert { key: Bytes, found: Option<Bytes> },
}

#[derive(Default)]
struct Committed {
    version: Version,
    changes: Changes,
    dropped: Option<Span>,
    /// With the changes it had made itself then.
    seen: Vec<(Changes, Seen)>,
    /// Rows locked, when, and whether alone.
    locks: Vec<(Bytes, u64, bool)>,
}

struct World {
    db: Db,
    moment: AtomicU64,
    /// The last commit anybody was told of.
    told: AtomicU64,
    /// How many of a hundred statements are of the kind that makes a transaction spill.
    churn: u32,
    /// The first byte of the table's keys. A dropped one isn't used again.
    prefix: Mutex<u8>,
    commits: Mutex<Vec<Committed>>,
    over: AtomicBool,
}

fn row(prefix: u8, n: u32) -> Bytes {
    vec![prefix, (n >> 8) as u8, n as u8].into()
}

struct Session<'a> {
    w: &'a World,
    tx: Tx,
    rng: &'a mut StdRng,
    done: Committed,
    prefix: u8,
    repeatable: bool,
    snapshot: u32,
}

impl Session<'_> {
    fn now(&self) -> u64 {
        self.w.moment.fetch_add(1, SeqCst)
    }

    fn see(&mut self, seen: Seen) {
        self.done.seen.push((self.done.changes.clone(), seen));
    }

    /// Every other time one of a few that everybody wants.
    fn key(&mut self) -> Bytes {
        let n = if self.rng.gen_bool(0.5) { self.rng.gen_range(0..12) * 20 + 3 } else { self.rng.gen_range(0..KEYS) };
        row(self.prefix, n)
    }

    fn range(&mut self) -> KeyRange {
        let from = self.rng.gen_range(0..KEYS);
        let n = if self.rng.gen_bool(0.2) { KEYS } else { self.rng.gen_range(1..12) };
        KeyRange::new(row(self.prefix, from), row(self.prefix, from + n))
    }

    fn value(&mut self) -> Bytes {
        let n = self.rng.gen_range(100..400);
        (0..n).map(|_| self.rng.r#gen()).collect::<Vec<u8>>().into()
    }

    async fn locked(&mut self, range: KeyRange, mode: LockMode, on_locked: OnLocked) -> Result<Vec<(Bytes, Bytes)>> {
        let direction = if self.rng.gen_bool(0.3) { Direction::Backward } else { Direction::Forward };
        let mut c = self.tx.scan_locked(LockScan { index: Span::prefix(vec![self.prefix]), range: range.clone(), direction, mode, on_locked, semi_consistent: false })?;
        let mut rows = Vec::new();
        while let Some(r) = c.next().await? {
            self.done.locks.push((r.key.clone(), self.now(), mode == LockMode::Exclusive));
            rows.push((r.key, r.value));
        }
        if direction == Direction::Backward {
            rows.reverse();
        }
        self.see(Seen::Locked { all: self.repeatable && on_locked == OnLocked::Wait, range, rows: rows.clone() });
        Ok(rows)
    }

    /// A change of a row that is locked.
    async fn change(&mut self, key: Bytes) -> Result<()> {
        let value = if self.rng.gen_bool(if self.w.churn > 50 { 0.7 } else { 0.4 }) { None } else { Some(self.value()) };
        match &value {
            Some(v) => self.tx.update(key.clone(), v.clone()).await?,
            None => self.tx.delete(key.clone()).await?,
        }
        self.done.changes.insert(key, value);
        Ok(())
    }

    async fn statement(&mut self) -> Result<()> {
        self.tx.statement();
        if !self.repeatable {
            self.snapshot += 1;
        }
        let exclusive = if self.rng.gen_bool(0.6) { LockMode::Exclusive } else { LockMode::Shared };
        let what = match self.rng.gen_range(0..100) < self.w.churn {
            true => 100,
            // Small deletions between large transactions.
            false if self.w.churn > 50 && self.rng.gen_bool(0.7) => 30,
            false => self.rng.gen_range(0..95),
        };
        match what {
            0..30 => {
                let range = self.range();
                let (after, when) = (self.w.told.load(SeqCst), self.now());
                let rows = try_rows(&self.tx, range.clone(), ScanOptions::default()).await?;
                self.see(Seen::Plain { snapshot: self.snapshot, after, when, range, rows });
            }
            30..55 => {
                // One key, there or not, and then what is done under its lock.
                let key = self.key();
                let found = self.locked(KeyRange::point(key.clone()), exclusive, OnLocked::Wait).await?;
                if exclusive == LockMode::Exclusive && !found.is_empty() {
                    self.change(key).await?;
                }
            }
            55..65 => {
                let range = self.range();
                let on_locked = if self.rng.gen_bool(0.8) { OnLocked::Wait } else { OnLocked::SkipLocked };
                self.locked(range, exclusive, on_locked).await?;
            }
            65..88 => {
                let (key, value) = (self.key(), self.value());
                let found = match self.tx.insert(&Span::prefix(vec![self.prefix]), key.clone(), value.clone(), ROW).await? {
                    Inserted::Yes => None,
                    Inserted::Duplicate(old) => Some(old),
                };
                self.done.locks.push((key.clone(), self.now(), found.is_none()));
                self.see(Seen::Insert { key: key.clone(), found: found.clone() });
                if found.is_none() {
                    self.done.changes.insert(key, Some(value));
                }
            }
            100 => {
                // Over and over: the transaction spills, and its tables are small.
                let key = self.key();
                if !self.locked(KeyRange::point(key.clone()), LockMode::Exclusive, OnLocked::Wait).await?.is_empty() {
                    // Enough of it to spill, whatever it is.
                    for _ in 0..self.rng.gen_range(25..40) {
                        self.tx.savepoint();
                        self.change(key.clone()).await?;
                    }
                }
            }
            _ => sleep(Duration::from_millis(self.rng.gen_range(0..60))).await,
        }
        Ok(())
    }

    async fn commit(mut self) -> Result<()> {
        // Something of its own, so that the commit has a place in the history.
        let mark: Bytes = [&[255, 1][..], &self.now().to_be_bytes()].concat().into();
        self.tx.load(mark.clone(), Some(Bytes::new())).await?;
        self.done.changes.insert(mark, Some(Bytes::new()));
        self.done.version = self.tx.commit().await?;
        self.w.told.fetch_max(self.done.version, SeqCst);
        self.w.commits.lock().unwrap().push(self.done);
        Ok(())
    }
}

/// The loser of a deadlock tries something else.
fn unless_lost(r: Result<()>) {
    match r {
        Ok(()) | Err(Error::Deadlock | Error::LockWaitTimeout) => {}
        Err(e) => panic!("{e}"),
    }
}

async fn session(w: Arc<World>, seed: u64, transactions: u32, statements: u32) {
    let mut rng = StdRng::seed_from_u64(seed);
    for _ in 0..transactions {
        sleep(Duration::from_millis(rng.gen_range(0..40))).await;
        let repeatable = rng.gen_bool(0.6);
        let isolation = if repeatable { Isolation::RepeatableRead } else { Isolation::ReadCommitted };
        let tx = w.db.begin(TxOptions { isolation, lock_wait: Duration::from_secs(20), ..Default::default() }).unwrap();
        let n = rng.gen_range(1..=statements);
        let mut s = Session { w: &w, tx, rng: &mut rng, done: Committed::default(), prefix: 0, repeatable, snapshot: 0 };
        let done = async {
            s.tx.lock_table(TABLE, TableLock::IntentionExclusive, OnLocked::Wait).await?;
            s.prefix = *w.prefix.lock().unwrap();
            for _ in 0..n {
                s.statement().await?;
            }
            s.commit().await
        };
        unless_lost(done.await);
    }
}

/// TRUNCATE TABLE, now and then: at once, so that merges of its rows are still under way, or with
/// rows for the new one.
async fn truncate(w: Arc<World>, seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    while !w.over.load(SeqCst) {
        sleep(Duration::from_millis(rng.gen_range(100..1500))).await;
        let tx = w.db.begin(TxOptions::default()).unwrap();
        let mut done = Committed::default();
        let work = async {
            tx.lock_table(TABLE, TableLock::Exclusive, OnLocked::Wait).await?;
            let old = *w.prefix.lock().unwrap();
            tx.drop_range(&Span::prefix(vec![old]))?;
            let rows = if rng.gen_bool(0.6) { 0 } else { KEYS };
            for n in (0..rows).step_by(3) {
                let v = Bytes::from(vec![n as u8; 200]);
                tx.load(row(old + 1, n), Some(v.clone())).await?;
                done.changes.insert(row(old + 1, n), Some(v));
            }
            done.dropped = Some(Span::prefix(vec![old]));
            *w.prefix.lock().unwrap() += 1;
            done.version = tx.commit().await?;
            w.told.fetch_max(done.version, SeqCst);
            w.commits.lock().unwrap().push(done);
            Ok(())
        };
        unless_lost(work.await);
    }
}

fn overlay(state: &Map, changes: &Changes, range: &KeyRange) -> Vec<(Bytes, Bytes)> {
    let r = range.from.clone()..range.to.clone();
    let mut m: Map = state.range(r.clone()).map(|(k, v)| (k.clone(), v.clone())).collect();
    for (k, v) in changes.range(r) {
        match v {
            Some(v) => m.insert(k.clone(), v.clone()),
            None => m.remove(k),
        };
    }
    m.into_iter().collect()
}

/// What is wrong, by kind.
fn check(commits: &[Committed]) -> (Vec<(Version, Map)>, Vec<&'static str>) {
    let mut states: Vec<(Version, Map)> = vec![(0, Map::new())];
    let mut wrong = Vec::new();
    for c in commits {
        let before = states.last().unwrap().1.clone();
        let mut plain: BTreeMap<u32, Vec<(&Changes, &Seen)>> = BTreeMap::new();
        for (own, seen) in &c.seen {
            match seen {
                Seen::Plain { snapshot, .. } => plain.entry(*snapshot).or_default().push((own, seen)),
                Seen::Locked { all, range, rows } => {
                    let want = overlay(&before, own, range);
                    if *all && *rows != want {
                        let keys = |rows: &[(Bytes, Bytes)]| rows.iter().map(|r| (r.0.to_vec(), r.1.len())).collect::<Vec<_>>();
                        let last = |k: &[u8]| commits.iter().filter(|o| o.version < c.version && o.changes.contains_key(k)).map(|o| o.version).max();
                        let (only_read, only_there): (Vec<_>, Vec<_>) = (rows.iter().filter(|r| !want.contains(r)).cloned().collect(), want.iter().filter(|r| !rows.contains(r)).cloned().collect());
                        eprintln!("commit {} read {:?}..{:?}: only read {:?}, only there {:?} (by commits {:?}); own changes {:?}, locks {:?}", c.version, range.from, range.to, keys(&only_read), keys(&only_there), only_there.iter().map(|r| last(&r.0)).collect::<Vec<_>>(), own.keys().collect::<Vec<_>>(), c.locks.iter().map(|l| (&l.0, l.1)).collect::<Vec<_>>());
                        wrong.push("a locked range isn't what the commit before left");
                    } else if rows.iter().any(|r| !want.contains(r)) {
                        wrong.push("a locked row isn't what the commit before left");
                    }
                }
                Seen::Insert { key, found } => {
                    if overlay(&before, own, &KeyRange::point(key.clone())).pop().map(|r| r.1) != *found {
                        wrong.push("an insert was told something else than the commit before left");
                    }
                }
            }
        }
        for reads in plain.values() {
            let Seen::Plain { after, when, .. } = reads[0].1 else { unreachable!() };
            let is_state = |s: &Map| reads.iter().all(|(own, r)| matches!(r, Seen::Plain { range, rows, .. } if overlay(s, own, range) == *rows));
            // Whoever had a row locked before it was given to this one.
            let through_locks = commits.iter().filter(|o| {
                o.version < c.version
                    && o.locks.iter().any(|(k, at, alone)| c.locks.iter().any(|(mine, mine_at, mine_alone)| k == mine && at < mine_at && mine_at < when && (*alone || *mine_alone)))
            });
            let known = through_locks.map(|o| o.version).max().unwrap_or(0);
            let since = |v: Version| states.iter().rev().take_while(|s| s.0 >= v).any(|(_, s)| is_state(s));
            if since(known.max(*after)) {
                continue;
            }
            // Only now, as it takes long: what kind of wrong it is.
            if !since(0) {
                wrong.push("plain reads of one snapshot see no moment there was");
            } else if !since(known) {
                wrong.push("a plain read misses what was done under a lock it was given");
            } else if !since(*after) {
                wrong.push("a plain read misses what was acknowledged");
            }
        }
        let mut next = before;
        if let Some(d) = &c.dropped {
            next.retain(|k, _| *k < d.start || *k >= d.end);
        }
        for (k, v) in &c.changes {
            match v {
                Some(v) => next.insert(k.clone(), v.clone()),
                None => next.remove(k),
            };
        }
        states.push((c.version, next));
    }
    (states, wrong)
}

async fn compare(db: &Db, want: &Map, dropped: &[Span], wrong: &mut Vec<&'static str>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    let got: Map = rows(&tx, KeyRange::new(vec![1], vec![255, 255]), ScanOptions::default()).await.into_iter().collect();
    let is_dropped = |k: &Bytes| dropped.iter().any(|d| d.start <= *k && *k < d.end);
    if got.keys().any(is_dropped) {
        wrong.push("rows of a dropped table are back");
    }
    if got.iter().filter(|r| !is_dropped(r.0)).ne(want.iter()) {
        wrong.push("the table isn't what the last commit left");
    }
}

async fn run(seed: u64) -> Vec<&'static str> {
    let dir = tempfile::tempdir().unwrap();
    let ms = Duration::from_millis;
    let bucket = Bucket::new(seed, Faults { latency: ms(6), jitter: ms(5), ..Default::default() });
    let options = StoreOptions {
        // Everything as on a node, but a few hundred times smaller.
        // Every other seed reads each block from storage each time.
        cache_bytes: if seed.is_multiple_of(2) { 0 } else { 60 << 10 },
        memtable_bytes: 8 << 10,
        merges: 1,
        tx_memory: 5 << 10,
        spill_dir: Some(dir.path().into()),
        table_bytes: 6 << 10,
        block_bytes: 600,
        inline_bytes: 1 << 10,
        large_value: 380,
        ..Default::default()
    };
    let (_, store) = node(&bucket, options.clone()).await;
    // Databases of one node share its turn to merge. Crowded ones, and some with one session, whose
    // large transactions come one after the other: (sessions, transactions of each, churn, statements
    // of a transaction at most).
    let kinds = [(5, 40, 5, 6), (5, 40, 5, 6), (1, 150, 45, 2), (1, 250, 80, 1), (1, 250, 80, 1), (2, 60, 30, 3)];
    let mut worlds = Vec::new();
    for (n, (_, _, churn, _)) in kinds.into_iter().enumerate() {
        let id = format!("mysql/{n}");
        store.create(&id, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        worlds.push(Arc::new(World { db, moment: AtomicU64::new(1), told: AtomicU64::new(0), churn, prefix: Mutex::new(1), commits: Mutex::default(), over: AtomicBool::new(false) }));
    }
    let weather = tokio::spawn({
        let (bucket, mut rng) = (bucket.clone(), StdRng::seed_from_u64(seed));
        async move {
            loop {
                bucket.faults.lock().speed = [0, 8_000, 30_000, 200_000][rng.gen_range(0..4)];
                sleep(ms(rng.gen_range(50..800))).await;
            }
        }
    });
    let mut helpers = Vec::new();
    let mut sessions = Vec::new();
    for (i, w) in worlds.iter().enumerate() {
        let seed = seed * 1000 + i as u64 * 100;
        helpers.push(tokio::spawn(truncate(w.clone(), seed + 99)));
        helpers.push(tokio::spawn({
            let (w, mut rng) = (w.clone(), StdRng::seed_from_u64(seed + 98));
            async move {
                while !w.over.load(SeqCst) {
                    sleep(ms(rng.gen_range(0..400))).await;
                    w.db.flush().await.unwrap();
                }
            }
        }));
        let (n, transactions, _, statements) = kinds[i];
        sessions.extend((0..n).map(|n| tokio::spawn(session(w.clone(), seed + n, transactions, statements))));
    }
    for (n, s) in sessions.into_iter().enumerate() {
        // By the clock of the test: two minutes are enough for all of it.
        match tokio::time::timeout(Duration::from_secs(600), s).await {
            Ok(done) => done.unwrap(),
            Err(_) => panic!("seed {seed}: session {n} hangs; {:?}", worlds.iter().map(|w| (w.commits.lock().unwrap().len(), w.db.open_transactions())).collect::<Vec<_>>()),
        }
    }
    worlds.iter().for_each(|w| w.over.store(true, SeqCst));
    for h in helpers {
        h.await.unwrap();
    }
    weather.abort();
    bucket.faults.lock().speed = 0;
    let mut wrong = Vec::new();
    let (_, elsewhere) = node(&bucket, options).await;
    for (n, w) in worlds.iter().enumerate() {
        let mut commits = std::mem::take(&mut *w.commits.lock().unwrap());
        commits.sort_by_key(|c| c.version);
        assert!(commits.len() > 50, "only {} transactions got through", commits.len());
        let (states, what) = check(&commits);
        eprintln!("seed {seed}: {} commits, {} truncated", commits.len(), commits.iter().filter(|c| c.dropped.is_some()).count());
        wrong.extend(what);
        let want = &states.last().unwrap().1;
        let dropped: Vec<Span> = commits.iter().filter_map(|c| c.dropped.clone()).collect();
        // Merges come to their end.
        w.db.flush().await.unwrap();
        sleep(Duration::from_secs(120)).await;
        compare(&w.db, want, &dropped, &mut wrong).await;
        for d in &dropped {
            if w.db.estimate(&d.clone().into()).await.unwrap().rows > 0 {
                wrong.push("a dropped table's rows are still stored");
            }
        }
        w.db.close().await.unwrap();
        compare(&elsewhere.open(&format!("mysql/{n}")).await.unwrap(), want, &dropped, &mut wrong).await;
    }
    wrong
}

/// One short life of a database whose turn to merge comes late, as a neighbour has it: large
/// transactions with tiny tables, small deletions, dropped ranges, and flushes nobody waits for.
/// Changes come one after the other, so a map says what has to be there: here, and opened again.
async fn life(seed: u64) -> Vec<&'static str> {
    let (dir, mut rng, ms) = (tempfile::tempdir().unwrap(), StdRng::seed_from_u64(seed), Duration::from_millis);
    let bucket = Bucket::new(seed, Faults::default());
    let options = StoreOptions { tx_memory: 6 << 10, merges: 1, spill_dir: Some(dir.path().into()), inline_bytes: 2 << 10, ..Default::default() };
    let (_, store) = node(&bucket, options.clone()).await;
    let load = async |db: &Db, rows: Vec<(Bytes, Option<Bytes>)>| {
        let tx = db.begin(TxOptions::default()).unwrap();
        for (k, v) in rows {
            tx.savepoint();
            tx.load(k, v).await.unwrap();
        }
        tx.commit().await.unwrap();
    };
    let noise = |rng: &mut StdRng, n: usize| Bytes::from((0..n).map(|_| rng.r#gen()).collect::<Vec<u8>>());
    store.create("mysql/neighbour", DAY).await.unwrap();
    let neighbour = store.open("mysql/neighbour").await.unwrap();
    for n in 0..4 {
        for i in 0..20 {
            load(&neighbour, vec![(row(n, i), Some(noise(&mut rng, 1000)))]).await;
        }
        if n == 3 {
            bucket.faults.lock().speed = 20_000;
        }
        let flushes = neighbour.clone();
        let flush = tokio::spawn(async move { flushes.flush().await.unwrap() });
        if n < 3 {
            flush.await.unwrap();
        }
    }
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let (mut want, mut dropped) = (Map::new(), Vec::new());
    let flush = || {
        let db = db.clone();
        tokio::spawn(async move { db.flush().await.unwrap() })
    };
    for prefix in 1..=rng.gen_range(1..4u8) {
        // What is done is always the same, how much of it and when isn't.
        for n in 0..rng.gen_range(3..7) {
            // The same row over and over: a large transaction with a tiny table.
            let rows: Vec<_> = (0..40).map(|_| (row(prefix, n), Some(noise(&mut rng, 100)))).collect();
            want.insert(row(prefix, n), rows[39].1.clone().unwrap());
            load(&db, rows).await;
        }
        for n in 0..7 {
            if rng.gen_bool(0.4) {
                want.remove(&row(prefix, n));
                load(&db, vec![(row(prefix, n), None)]).await;
            }
        }
        for n in 0..rng.gen_range(0..40) {
            let (k, v) = (row(200, n), noise(&mut rng, 900));
            want.insert(k.clone(), v.clone());
            load(&db, vec![(k, Some(v))]).await;
        }
        sleep(ms(rng.gen_range(0..4000))).await;
        bucket.faults.lock().speed = [3_000, 10_000, 30_000][rng.gen_range(0..3)];
        flush();
        sleep(ms(rng.gen_range(0..3000))).await;
        if rng.gen_bool(0.5) {
            let gone = Span::prefix(vec![prefix]);
            let tx = db.begin(TxOptions::default()).unwrap();
            tx.drop_range(&gone).unwrap();
            tx.commit().await.unwrap();
            want.retain(|k, _| *k < gone.start || *k >= gone.end);
            dropped.push(gone);
            flush();
        }
    }
    sleep(ms(60_000)).await;
    bucket.faults.lock().speed = 0;
    let mut wrong = Vec::new();
    db.flush().await.unwrap();
    sleep(ms(5000)).await;
    compare(&db, &want, &dropped, &mut wrong).await;
    db.close().await.unwrap();
    compare(&store.open("mysql/a").await.unwrap(), &want, &dropped, &mut wrong).await;
    wrong
}

/// Runs the seeds `from..to` on four threads, each with a clock of its own that stands still while
/// anybody has something to do. `KV_SEEDS=from-to` runs others.
fn over_seeds(from: u64, to: u64, one: impl AsyncFn(u64) -> Vec<&'static str> + Sync) {
    let (from, to) = std::env::var("KV_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((from, to));
    let next = AtomicU64::new(from);
    let found: Mutex<BTreeMap<&str, Vec<u64>>> = Mutex::default();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, SeqCst);
                    if seed >= to {
                        return;
                    }
                    let rt = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
                    let began = std::time::Instant::now();
                    let wrong = rt.block_on(one(seed));
                    if !wrong.is_empty() || began.elapsed() > Duration::from_secs(1) {
                        eprintln!("seed {seed}: {:.1} s, {} wrong", began.elapsed().as_secs_f64(), wrong.len());
                    }
                    for what in wrong {
                        found.lock().unwrap().entry(what).or_default().push(seed);
                    }
                }
            });
        }
    });
    let found = found.into_inner().unwrap();
    let text: String = found.iter().map(|(what, seeds)| format!("{what}: {} times, seeds {:?}\n", seeds.len(), seeds.iter().collect::<std::collections::BTreeSet<_>>())).collect();
    assert!(found.is_empty(), "\n{text}");
}

#[test]
fn every_answer_fits_the_history() {
    over_seeds(0, 8, run);
}

#[test]
fn jobs_on_the_same_tables_lose_and_bring_back_nothing() {
    over_seeds(0, 200, life);
}
