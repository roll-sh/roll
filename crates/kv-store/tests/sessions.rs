//! Several sessions at once on slow storage, with locks, flushes, merges, dropped tables,
//! transactions that spill, undone statements, deadlocks and timeouts, and now and then another node
//! that takes the database over. Every answer is checked against the history of commits afterwards:
//!
//! - what a transaction read with locks is what the commit just before its own left, ranges too
//!   (at REPEATABLE READ and SERIALIZABLE; at READ COMMITTED no row is missing that was there all
//!   the time);
//! - its plain reads all see one moment: not one before a commit it had been told of, or whose
//!   lock it was given; and not one that wasn't stored yet, but for those a lock let it see;
//! - when a transaction's end is answered, however it ends, all it was told of is stored, and stays;
//! - at the end, and opened elsewhere, there is what the last commit left, and of dropped tables
//!   nothing.
//!
//! The clock stands still while anybody has something to do.

mod common;
use budget::{Budget, Share, Who};
use bytes::Bytes;
use common::*;
use kv_store::*;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tenant_log::{At, Log};
use tokio::time::sleep;

type Map = BTreeMap<Bytes, Bytes>;
/// Changes on top of a state.
type Changes = BTreeMap<Bytes, Option<Bytes>>;

const KEYS: u32 = 250;
const TABLE: u64 = 1;

enum Seen {
    /// Plain reads with the same number share a snapshot. `after`: everything acknowledged when it
    /// was taken; `stored`: everything stored then; `when`: the moment.
    Plain { snapshot: u32, after: Version, stored: Version, when: u64, range: KeyRange, rows: Vec<(Bytes, Bytes)> },
    /// `all`: every row of the range; `most`: those that were there since `after`; else only those
    /// that aren't locked.
    Locked { all: bool, most: bool, after: Version, range: KeyRange, rows: Vec<(Bytes, Bytes)> },
    Insert { key: Bytes, found: Option<Bytes> },
}

/// A transaction, once its end was answered.
#[derive(Default)]
struct Done {
    /// Its commit's; 0 if that isn't known, or there was none.
    version: Version,
    /// The key of a row only this commit has written.
    mark: Bytes,
    /// When the commit was asked for.
    asked: u64,
    /// The last commit that was stored when the end was answered.
    stored: Version,
    changes: Changes,
    dropped: Option<Span>,
    /// With the changes it had made itself then.
    seen: Vec<(Changes, Seen)>,
    /// Rows locked, when, and whether alone.
    locks: Vec<(Bytes, u64, bool)>,
    /// When it was last given any lock, before each plain snapshot and at the end.
    granted: Vec<u64>,
}

/// The database on one node.
struct Life {
    db: Db,
    /// The last commit anybody was told of here.
    told: AtomicU64,
    /// The first byte of the table's keys. A dropped one isn't used again.
    prefix: Mutex<u8>,
    /// A truncation under way: its commit's mark, and the prefix before. (See also [`World::restored`].)
    truncating: Mutex<Option<(Bytes, u8)>>,
}

struct World {
    id: String,
    now: Mutex<Arc<Life>>,
    moment: AtomicU64,
    /// How many of a hundred statements are of the kind that makes a transaction spill.
    churn: u32,
    commits: Mutex<Vec<Done>>,
    /// Ended without a commit, and told so.
    ended: Mutex<Vec<Done>>,
    /// Told that the commit may or may not have happened.
    unknown: Mutex<Vec<Done>>,
    /// Where a node took it over: the marks it found, and the last version.
    taken: Mutex<Option<(BTreeSet<Bytes>, Version)>>,
    over: AtomicBool,
    /// Databases that are this one as it was at a version, made while it was in use.
    restored: Mutex<Vec<(String, Version)>>,
}

impl World {
    fn life(&self) -> Arc<Life> {
        self.now.lock().unwrap().clone()
    }

    fn moment(&self) -> u64 {
        self.moment.fetch_add(1, SeqCst)
    }

    /// The row a commit is known by.
    fn mark(&self) -> Bytes {
        [&[255, 1][..], &self.moment().to_be_bytes()].concat().into()
    }

    /// Another node has it, or will have in a moment.
    async fn moved(&self, from: &Arc<Life>) {
        while Arc::ptr_eq(&self.life(), from) {
            sleep(Duration::from_millis(5)).await;
        }
    }

    fn acknowledged(&self, life: &Life, done: Done) {
        life.told.fetch_max(done.version, SeqCst);
        self.commits.lock().unwrap().push(done);
    }
}

fn row(prefix: u8, n: u32) -> Bytes {
    vec![prefix, (n >> 8) as u8, n as u8].into()
}

struct Session<'a> {
    w: &'a World,
    life: Arc<Life>,
    tx: Tx,
    rng: &'a mut StdRng,
    done: Done,
    prefix: u8,
    isolation: Isolation,
    snapshot: u32,
}

impl Session<'_> {
    fn see(&mut self, seen: Seen) {
        self.done.seen.push((self.done.changes.clone(), seen));
    }

    /// Some lock was given, whether or not there was a row.
    fn granted(&mut self) {
        self.done.granted.push(self.w.moment());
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
        let after = self.life.told.load(SeqCst);
        let mut c = self.tx.scan_locked(LockScan { index: Span::prefix(vec![self.prefix]), range: range.clone(), direction, mode, on_locked, semi_consistent: false })?;
        let mut rows = Vec::new();
        loop {
            let next = c.next().await;
            self.granted();
            let Some(r) = next? else { break };
            self.done.locks.push((r.key.clone(), self.w.moment(), mode == LockMode::Exclusive));
            rows.push((r.key, r.value));
        }
        if direction == Direction::Backward {
            rows.reverse();
        }
        let waits = on_locked == OnLocked::Wait;
        self.see(Seen::Locked { all: self.isolation != Isolation::ReadCommitted && waits, most: waits, after, range, rows: rows.clone() });
        Ok(rows)
    }

    /// A change of a row that is locked.
    async fn change(&mut self, key: Bytes) -> Result<()> {
        let value = if self.rng.gen_bool(if self.w.churn > 50 { 0.7 } else { 0.4 }) { None } else { Some(self.value()) };
        match &value {
            Some(v) => self.tx.update(key.clone(), v.clone()).await?,
            None => self.tx.delete(key.clone()).await?,
        }
        self.granted();
        self.done.changes.insert(key, value);
        Ok(())
    }

    /// Change a row if it's there.
    async fn change_locked(&mut self) -> Result<()> {
        let key = self.key();
        if !self.locked(KeyRange::point(key.clone()), LockMode::Exclusive, OnLocked::Wait).await?.is_empty() {
            self.change(key).await?;
        }
        Ok(())
    }

    /// The statement's changes go if it fails; its locks stay.
    async fn statement(&mut self) -> Result<()> {
        let (start, before) = (self.tx.statement(), self.done.changes.clone());
        if self.isolation == Isolation::ReadCommitted {
            self.snapshot += 1;
        }
        let r = self.run().await;
        if let Err(Error::LockWaitTimeout | Error::NoMemory(_) | Error::TooManyLocks) = r {
            self.granted();
            self.tx.rollback_to(start)?;
            self.done.changes = before;
        }
        r
    }

    async fn run(&mut self) -> Result<()> {
        let mode = if self.rng.gen_bool(0.6) { LockMode::Exclusive } else { LockMode::Shared };
        let what = match self.rng.gen_range(0..100) < self.w.churn {
            true => 100,
            // Small deletions between large transactions.
            false if self.w.churn > 50 && self.rng.gen_bool(0.7) => 30,
            false => self.rng.gen_range(0..97),
        };
        match what {
            // SERIALIZABLE: a plain SELECT locks.
            0..30 if self.isolation == Isolation::Serializable => {
                let range = self.range();
                self.locked(range, LockMode::Shared, OnLocked::Wait).await?;
            }
            0..30 => {
                let range = self.range();
                let (after, stored, when) = (self.life.told.load(SeqCst), self.life.db.version(), self.w.moment());
                let rows = try_rows(&self.tx, range.clone(), ScanOptions::default()).await?;
                self.see(Seen::Plain { snapshot: self.snapshot, after, stored, when, range, rows });
            }
            30..55 => {
                // One key, there or not, and then what is done under its lock.
                if mode == LockMode::Exclusive {
                    self.change_locked().await?;
                } else {
                    let key = self.key();
                    self.locked(KeyRange::point(key), mode, OnLocked::Wait).await?;
                }
            }
            55..65 => {
                let range = self.range();
                let on_locked = if self.rng.gen_bool(0.8) { OnLocked::Wait } else { OnLocked::SkipLocked };
                self.locked(range, mode, on_locked).await?;
            }
            65..85 => {
                let (key, value) = (self.key(), self.value());
                let found = self.tx.insert(&Span::prefix(vec![self.prefix]), key.clone(), value.clone(), ROW).await;
                self.granted();
                let found = match found? {
                    Inserted::Yes => None,
                    Inserted::Duplicate(old) => Some(old),
                };
                self.done.locks.push((key.clone(), self.w.moment(), found.is_none()));
                self.see(Seen::Insert { key: key.clone(), found: found.clone() });
                if found.is_none() {
                    self.done.changes.insert(key, Some(value));
                }
            }
            85..90 => {
                let (save, before) = (self.tx.savepoint(), self.done.changes.clone());
                for _ in 0..self.rng.gen_range(1..4) {
                    self.change_locked().await?;
                }
                self.tx.rollback_to(save)?;
                self.done.changes = before;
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

    /// How the transaction ends, after `last`, its last statement.
    async fn end(mut self, last: Result<()>) {
        let (w, life) = (self.w, self.life.clone());
        let reads = self.done.changes.is_empty() && self.rng.gen_bool(0.5);
        let ended = match last {
            Err(e @ (Error::Deadlock | Error::Gone(_))) => Err(e),
            Err(Error::LockWaitTimeout | Error::NoMemory(_) | Error::TooManyLocks) => self.tx.rollback().await,
            Err(e) => panic!("{e}"),
            Ok(()) if self.rng.gen_bool(0.12) => self.tx.rollback().await,
            Ok(()) if reads => self.tx.commit().await.map(drop),
            Ok(()) => {
                // Something of its own, so that the commit has a place in the history.
                self.done.mark = w.mark();
                match self.tx.load(self.done.mark.clone(), Some(Bytes::new())).await {
                    Ok(()) | Err(Error::Gone(_)) => {}
                    Err(Error::NoMemory(_)) => {
                        if self.tx.rollback().await.is_ok() {
                            self.done.stored = life.db.version();
                            w.ended.lock().unwrap().push(self.done);
                        }
                        return;
                    }
                    Err(e) => panic!("{e}"),
                }
                self.done.changes.insert(self.done.mark.clone(), Some(Bytes::new()));
                self.done.asked = w.moment();
                match self.tx.commit().await {
                    Ok(version) => {
                        self.done.version = version;
                        w.acknowledged(&life, self.done);
                    }
                    Err(Error::Gone(_)) => w.unknown.lock().unwrap().push(self.done),
                    Err(e) => panic!("{e}"),
                }
                return;
            }
        };
        match ended {
            Ok(()) | Err(Error::Deadlock) => {
                self.done.stored = life.db.version();
                w.ended.lock().unwrap().push(self.done);
            }
            Err(Error::Gone(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

async fn session(w: Arc<World>, seed: u64, transactions: u32, statements: u32) {
    let mut rng = StdRng::seed_from_u64(seed);
    for _ in 0..transactions {
        sleep(Duration::from_millis(rng.gen_range(0..40))).await;
        let isolation = [Isolation::RepeatableRead, Isolation::ReadCommitted, Isolation::Serializable][[0, 0, 0, 1, 1, 2][rng.gen_range(0..6)]];
        let lock_wait = Duration::from_millis(if rng.gen_bool(0.8) { 20_000 } else { 60 });
        let life = w.life();
        let Ok(tx) = life.db.begin(TxOptions { isolation, lock_wait, ..Default::default() }) else {
            w.moved(&life).await;
            continue;
        };
        let n = rng.gen_range(1..=statements);
        let mut s = Session { w: &w, life, tx, rng: &mut rng, done: Done::default(), prefix: 0, isolation, snapshot: 0 };
        let last = async {
            s.tx.lock_table(TABLE, TableLock::IntentionExclusive, OnLocked::Wait).await?;
            s.granted();
            // Against a truncation's.
            s.done.locks.push((Bytes::new(), s.w.moment(), false));
            s.prefix = *s.life.prefix.lock().unwrap();
            for _ in 0..n {
                match s.statement().await {
                    // As in MySQL, the transaction goes on, if the application wants that.
                    Err(Error::LockWaitTimeout | Error::NoMemory(_) | Error::TooManyLocks) if s.rng.gen_bool(0.5) => {}
                    r => r?,
                }
            }
            Ok(())
        };
        let last = last.await;
        s.end(last).await;
    }
}

/// TRUNCATE TABLE, now and then: at once, so that merges of its rows are still under way, or with
/// rows for the new one.
/// Some of the time it is restored at once to just before that, while flushes and merges go on.
async fn truncate(w: Arc<World>, log: Arc<Log>, seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    while !w.over.load(SeqCst) {
        sleep(Duration::from_millis(rng.gen_range(100..1500))).await;
        let life = w.life();
        let Ok(tx) = life.db.begin(TxOptions::default()) else {
            w.moved(&life).await;
            continue;
        };
        let mut done = Done::default();
        let work = async {
            tx.lock_table(TABLE, TableLock::Exclusive, OnLocked::Wait).await?;
            done.locks.push((Bytes::new(), w.moment(), true));
            let old = *life.prefix.lock().unwrap();
            tx.drop_range(&Span::prefix(vec![old]))?;
            let rows = if rng.gen_bool(0.6) { 0 } else { KEYS };
            for n in (0..rows).step_by(3) {
                let v = Bytes::from(vec![n as u8; 200]);
                tx.load(row(old + 1, n), Some(v.clone())).await?;
                done.changes.insert(row(old + 1, n), Some(v));
            }
            done.mark = w.mark();
            tx.load(done.mark.clone(), Some(Bytes::new())).await?;
            done.changes.insert(done.mark.clone(), Some(Bytes::new()));
            done.dropped = Some(Span::prefix(vec![old]));
            // Before: whoever gets the lock next has to find it.
            *life.truncating.lock().unwrap() = Some((done.mark.clone(), old));
            *life.prefix.lock().unwrap() = old + 1;
            done.asked = w.moment();
            tx.commit().await
        };
        match work.await {
            Ok(version) => {
                done.version = version;
                life.truncating.lock().unwrap().take_if(|t| t.0 == done.mark);
                w.acknowledged(&life, done);
                if rng.gen_bool(0.3) {
                    restore(&w, &log, version - 1).await;
                }
            }
            Err(Error::Gone(_)) if done.asked > 0 => w.unknown.lock().unwrap().push(done),
            Err(Error::Gone(_) | Error::Deadlock | Error::LockWaitTimeout | Error::NoMemory(_)) => {}
            Err(e) => panic!("{e}"),
        }
    }
}

/// Make a database that is this one as it was. (It may be written faster than it can be read.)
async fn restore(w: &World, log: &Arc<Log>, at: Version) {
    let id = format!("{}-back{}", w.id, w.moment());
    if log.branch(&w.id, &id, At::Lsn(at), DAY).await.is_ok() {
        w.restored.lock().unwrap().push((id, at));
    }
}

async fn marks(db: &Db) -> BTreeSet<Bytes> {
    let tx = db.begin(TxOptions::default()).unwrap();
    rows(&tx, KeyRange::new(vec![255, 1], vec![255, 2]), ScanOptions::default()).await.into_iter().map(|r| r.0).collect()
}

/// Another node opens the database while the first is at work.
async fn take_over(w: Arc<World>, log: Arc<Log>, to: Arc<Store>, after: Duration) {
    sleep(after).await;
    if w.over.load(SeqCst) {
        return;
    }
    // (Storage may take too long over it.)
    while log.fence(&w.id).await.is_err() {}
    let db = to.open(&w.id).await.unwrap();
    let (found, version) = (marks(&db).await, db.version());
    let was = w.life();
    let prefix = match &*was.truncating.lock().unwrap() {
        Some((mark, old)) if !found.contains(mark) => *old,
        Some((_, old)) => old + 1,
        None => *was.prefix.lock().unwrap(),
    };
    *w.taken.lock().unwrap() = Some((found, version));
    *w.now.lock().unwrap() = Arc::new(Life { db, told: AtomicU64::new(version), prefix: Mutex::new(prefix), truncating: Mutex::default() });
}

/// The commits nobody knew the end of, those that happened, with their versions.
async fn resolve(w: &World, log: &Arc<Log>, store: &Arc<Store>, commits: &mut Vec<Done>) {
    let unknown = std::mem::take(&mut *w.unknown.lock().unwrap());
    let Some((found, last)) = w.taken.lock().unwrap().take() else {
        assert!(unknown.is_empty(), "nobody took it over, and it was gone");
        return;
    };
    let mut happened: Vec<Done> = unknown.into_iter().filter(|d| found.contains(&d.mark)).collect();
    let known: HashSet<Version> = commits.iter().map(|c| c.version).collect();
    // Every version is a commit.
    let missing: Vec<Version> = (1..=last).filter(|v| !known.contains(v)).collect();
    assert_eq!(missing.len(), happened.len(), "commits that happened without anybody asking for them, or the other way round");
    for (n, v) in missing.iter().enumerate() {
        let at = if happened.len() == 1 {
            0
        } else {
            let id = format!("{}-{n}", w.id);
            log.branch(&w.id, &id, At::Lsn(*v), DAY).await.unwrap();
            let there = marks(&store.open(&id).await.unwrap()).await;
            happened.iter().position(|d| there.contains(&d.mark)).expect("the commit at that version")
        };
        let mut d = happened.swap_remove(at);
        d.version = *v;
        commits.push(d);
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

/// Who locked what: commit, moment, alone.
type LockIndex<'a> = HashMap<&'a [u8], Vec<(Version, u64, bool)>>;

/// The last commit of those that had a row locked before it was given to `d`, before `when`.
fn through_locks(all: &LockIndex, d: &Done, when: u64) -> Version {
    let mine = d.locks.iter().filter(|l| l.1 < when);
    let before = mine.flat_map(|(k, at, alone)| all.get(&k[..]).into_iter().flatten().filter(move |o| o.1 < *at && (o.2 || *alone)).map(|o| o.0));
    before.filter(|v| d.version == 0 || *v < d.version).max().unwrap_or(0)
}

/// Whether the plain reads of `d` fit the states there were.
fn check_plain(d: &Done, commits: &[Done], states: &[(Version, Map)], locks: &LockIndex, wrong: &mut Vec<&'static str>) {
    let mut plain: BTreeMap<u32, Vec<(&Changes, &Seen)>> = BTreeMap::new();
    for (own, seen) in &d.seen {
        if let Seen::Plain { snapshot, .. } = seen {
            plain.entry(*snapshot).or_default().push((own, seen));
        }
    }
    for reads in plain.values() {
        let Seen::Plain { after, stored, when, .. } = reads[0].1 else { unreachable!() };
        let is_state = |s: &Map| reads.iter().all(|(own, r)| matches!(r, Seen::Plain { range, rows, .. } if overlay(s, own, range) == *rows));
        let known = through_locks(locks, d, *when);
        // With its last lock it may have seen what was in the queue then.
        let lock = d.granted.iter().filter(|g| *g < when).max().copied().unwrap_or(0);
        let led_to = commits.iter().filter(|o| o.asked < lock).map(|o| o.version).max().unwrap_or(0);
        let may = (*stored).max(led_to);
        let between = |from: Version, to: Version| states.iter().rev().filter(|s| s.0 <= to).take_while(|s| s.0 >= from).any(|(_, s)| is_state(s));
        // The state at a version stays until the next one.
        let at = |v: Version| states.iter().rev().find(|s| s.0 <= v).map_or(0, |s| s.0);
        if between(at(known.max(*after)), may) {
            continue;
        }
        // Only now, as it takes long: what kind of wrong it is.
        wrong.push(match () {
            _ if !between(0, Version::MAX) => "plain reads of one snapshot see no moment there was",
            _ if !between(0, may) => "a plain read sees what wasn't stored yet, and no lock led to",
            _ if !between(at(known), Version::MAX) => "a plain read misses what was done under a lock it was given",
            _ => "a plain read misses what was acknowledged",
        });
    }
}

/// What is wrong, by kind.
fn check(commits: &[Done], ended: &[Done]) -> (Vec<(Version, Map)>, Vec<&'static str>) {
    let mut states: Vec<(Version, Map)> = vec![(0, Map::new())];
    let mut wrong = Vec::new();
    let mut locks = LockIndex::new();
    for c in commits {
        c.locks.iter().for_each(|(k, at, alone)| locks.entry(&k[..]).or_default().push((c.version, *at, *alone)));
    }
    // Who wrote each key last, and every value there ever was.
    let mut wrote: HashMap<&[u8], Version> = HashMap::new();
    let mut values: HashSet<(&[u8], &[u8])> = HashSet::new();
    for c in commits {
        let before = states.last().unwrap().1.clone();
        for (own, seen) in &c.seen {
            match seen {
                Seen::Plain { .. } => {}
                Seen::Locked { all, most, after, range, rows } => {
                    let want = overlay(&before, own, range);
                    if *all && *rows != want {
                        wrong.push("a locked range isn't what the commit before left");
                    } else if rows.iter().any(|r| !want.contains(r)) {
                        wrong.push("a locked row isn't what the commit before left");
                    } else if *most && want.iter().any(|r| !own.contains_key(&r.0) && wrote[&r.0[..]] <= *after && !rows.contains(r)) {
                        wrong.push("a locking scan left out a row that was there all the time");
                    }
                }
                Seen::Insert { key, found } => {
                    if overlay(&before, own, &KeyRange::point(key.clone())).pop().map(|r| r.1) != *found {
                        wrong.push("an insert was told something else than the commit before left");
                    }
                }
            }
        }
        let mut next = before;
        if let Some(d) = &c.dropped {
            next.retain(|k, _| *k < d.start || *k >= d.end);
        }
        for (k, v) in &c.changes {
            wrote.insert(k, c.version);
            match v {
                Some(v) => {
                    values.insert((&k[..], &v[..]));
                    next.insert(k.clone(), v.clone())
                }
                None => next.remove(k),
            };
        }
        states.push((c.version, next));
        check_plain(c, commits, &states, &locks, &mut wrong);
    }
    for d in ended {
        check_plain(d, commits, &states, &locks, &mut wrong);
        if through_locks(&locks, d, u64::MAX) > d.stored {
            wrong.push("a transaction's end was answered before what it had seen was stored");
        }
        // Told of a row that is in no commit there is.
        let told = d.seen.iter().flat_map(|(own, s)| {
            let rows: Vec<(&[u8], &[u8])> = match s {
                Seen::Plain { rows, .. } | Seen::Locked { rows, .. } => rows.iter().map(|r| (&r.0[..], &r.1[..])).collect(),
                Seen::Insert { key, found } => found.iter().map(|v| (&key[..], &v[..])).collect(),
            };
            rows.into_iter().filter(|r| !own.contains_key(r.0))
        });
        if told.into_iter().any(|r| !values.contains(&r)) {
            wrong.push("somebody was told of a row that was lost");
        }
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
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let on = |n: usize, options: &StoreOptions| StoreOptions { spill_dir: Some(dirs[n].path().into()), ..options.clone() };
    let ms = Duration::from_millis;
    let bucket = Bucket::new(seed, Faults { latency: ms(6), jitter: ms(5), ..Default::default() });
    let options = StoreOptions {
        // Everything as on a node, but a few hundred times smaller.
        // Every other seed reads each block from storage each time.
        cache_bytes: if seed.is_multiple_of(2) { 0 } else { 60 << 10 },
        memtable_bytes: 8 << 10,
        merges: 1,
        tx_memory: 5 << 10,
        table_bytes: 6 << 10,
        block_bytes: 600,
        inline_bytes: 1 << 10,
        large_value: 380,
        ..Default::default()
    };
    let (_, store) = node(&bucket, on(0, &options)).await;
    // A third node, which only looks.
    let (looks, elsewhere) = node(&bucket.another(), on(2, &options)).await;
    // Databases of one node share its turn to merge. Crowded ones, and some with one session, whose
    // large transactions come one after the other: (sessions, transactions of each, churn, statements
    // of a transaction at most).
    let kinds = [(5, 40, 5, 6), (5, 40, 5, 6), (1, 150, 45, 2), (1, 200, 80, 1), (2, 60, 30, 3)];
    let (new_log, new_store) = node(&bucket.another(), on(1, &options)).await;
    // Every third seed has little memory for all of a database's transactions: they go to disk early, or
    // are refused a statement.
    let little = Budget::new(Share { node: 1 << 20, owner: 200 << 10, database: 200 << 10 });
    let mut worlds = Vec::new();
    for (n, (_, _, churn, _)) in kinds.into_iter().enumerate() {
        let id = format!("mysql/{n}");
        store.create(&id, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        if seed.is_multiple_of(3) {
            let (little, who) = (little.clone(), Who::new(&id, &id));
            db.counts_in(move || little.nothing(&who));
        }
        worlds.push(Arc::new(World {
            id,
            now: Mutex::new(Arc::new(Life { db, told: AtomicU64::new(0), prefix: Mutex::new(1), truncating: Mutex::default() })),
            moment: AtomicU64::new(1),
            churn,
            commits: Mutex::default(),
            ended: Mutex::default(),
            unknown: Mutex::default(),
            taken: Mutex::default(),
            over: AtomicBool::new(false),
            restored: Mutex::default(),
        }));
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
        helpers.push(tokio::spawn(truncate(w.clone(), looks.clone(), seed + 99)));
        helpers.push(tokio::spawn({
            let (w, mut rng) = (w.clone(), StdRng::seed_from_u64(seed + 98));
            async move {
                while !w.over.load(SeqCst) {
                    sleep(ms(rng.gen_range(0..400))).await;
                    let life = w.life();
                    match life.db.flush().await {
                        Ok(()) => {}
                        Err(Error::Gone(_)) => w.moved(&life).await,
                        Err(e) => panic!("{e}"),
                    }
                }
            }
        }));
        if StdRng::seed_from_u64(seed + 97).gen_bool(0.6) {
            let after = ms(StdRng::seed_from_u64(seed + 96).gen_range(300..8000));
            helpers.push(tokio::spawn(take_over(w.clone(), new_log.clone(), new_store.clone(), after)));
        }
        let (n, transactions, _, statements) = kinds[i];
        sessions.extend((0..n).map(|n| tokio::spawn(session(w.clone(), seed + n, transactions, statements))));
    }
    for (n, s) in sessions.into_iter().enumerate() {
        // By the clock of the test: two minutes are enough for all of it.
        match tokio::time::timeout(Duration::from_secs(300), s).await {
            Ok(done) => done.unwrap(),
            Err(_) => panic!("seed {seed}: session {n} hangs; {:?}", worlds.iter().map(|w| (w.commits.lock().unwrap().len(), w.life().db.open_transactions())).collect::<Vec<_>>()),
        }
    }
    worlds.iter().for_each(|w| w.over.store(true, SeqCst));
    for h in helpers {
        h.await.unwrap();
    }
    weather.abort();
    bucket.faults.lock().speed = 0;
    let mut wrong = Vec::new();
    for w in &worlds {
        let (life, moved) = (w.life(), w.taken.lock().unwrap().is_some());
        let mut commits = std::mem::take(&mut *w.commits.lock().unwrap());
        resolve(w, &new_log, &new_store, &mut commits).await;
        commits.sort_by_key(|c| c.version);
        let ended = std::mem::take(&mut *w.ended.lock().unwrap());
        assert!(commits.len() > 50, "only {} transactions got through", commits.len());
        let (states, what) = check(&commits, &ended);
        eprintln!("seed {seed}: {} commits, {} truncated, {} ended otherwise{}", commits.len(), commits.iter().filter(|c| c.dropped.is_some()).count(), ended.len(), if moved { ", moved" } else { "" });
        wrong.extend(what);
        let want = &states.last().unwrap().1;
        let dropped: Vec<Span> = commits.iter().filter_map(|c| c.dropped.clone()).collect();
        // Merges come to their end.
        life.db.flush().await.unwrap();
        sleep(Duration::from_secs(120)).await;
        compare(&life.db, want, &dropped, &mut wrong).await;
        for d in &dropped {
            if life.db.estimate(&d.clone().into()).await.unwrap().rows > 0 {
                wrong.push("a dropped table's rows are still stored");
            }
        }
        life.db.close().await.unwrap();
        compare(&elsewhere.open(&w.id).await.unwrap(), want, &dropped, &mut wrong).await;
        // What was restored meanwhile has the state of its moment, and so has what is restored now, from the
        // history: to around truncations, and anywhere.
        let mut back = std::mem::take(&mut *w.restored.lock().unwrap());
        let mut around: Vec<Version> = commits.iter().filter(|c| c.dropped.is_some()).map(|c| c.version - 1).collect();
        around.push(commits[commits.len() / 2].version);
        around.sort_unstable();
        around.dedup();
        for at in around.into_iter().step_by(3) {
            let id = format!("{}-then{at}", w.id);
            looks.branch(&w.id, &id, At::Lsn(at), DAY).await.unwrap();
            back.push((id, at));
        }
        let before = wrong.len();
        for (id, at) in &back {
            let empty = Map::new();
            let then = states.iter().rev().find(|s| s.0 <= *at).map_or(&empty, |s| &s.1);
            let gone: Vec<Span> = commits.iter().filter(|c| c.version <= *at).filter_map(|c| c.dropped.clone()).collect();
            compare(&elsewhere.open(id).await.unwrap(), then, &gone, &mut wrong).await;
        }
        eprintln!("seed {seed}: {} restores, {} wrong", back.len(), wrong.len() - before);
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

/// (By default few, for a suite that takes a minute: run a few hundred after a change of what they cover.)
/// Runs the seeds `from..to` on four threads, each with a clock of its own that stands still while
/// anybody has something to do. `KV_SEEDS=from-to` runs others.
/// The one who drops the wrong table, and wants it back as it was just before. Large transactions, rows of small
/// tables and drops in any order, all while the first flush still has much to write; and then restores to before
/// each of the drops, one after the other, as what is stored changes.
async fn wrong_tables(seed: u64) -> Vec<&'static str> {
    let (dir, mut rng, ms) = (tempfile::tempdir().unwrap(), StdRng::seed_from_u64(seed), Duration::from_millis);
    let bucket = Bucket::new(seed, Faults::default());
    let options = StoreOptions { tx_memory: 8 << 10, spill_dir: Some(dir.path().into()), ..Default::default() };
    let (log, store) = node(&bucket, options).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let mut want = Map::new();
    let load = async |want: &mut Map, rng: &mut StdRng, table: u8, rows: std::ops::Range<u32>, size: usize| {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in rows {
            let v = Bytes::from((0..size).map(|_| rng.r#gen()).collect::<Vec<u8>>());
            tx.load(row(table, n), Some(v.clone())).await.unwrap();
            want.insert(row(table, n), v);
        }
        tx.commit().await.unwrap()
    };
    for n in 0..rng.gen_range(10..50) {
        load(&mut want, &mut rng, 100, n * 5..n * 5 + 5, 1000).await;
    }
    bucket.faults.lock().speed = rng.gen_range(50_000..200_000);
    load(&mut want, &mut rng, 101, 0..12, 1000).await;
    // That is on its way, for a second or a few. Everything after it overtakes it.
    sleep(ms(20)).await;
    bucket.faults.lock().speed = 0;
    // Each table is one time there: its number isn't used again.
    let (mut table, mut dropped, mut drops) = (1u8, Vec::new(), Vec::new());
    for _ in 0..rng.gen_range(3..12) {
        match rng.gen_range(0..4) {
            0 | 1 => {
                let rows = rng.gen_range(1..8);
                load(&mut want, &mut rng, table, 0..rows, 100).await;
            }
            2 => _ = load(&mut want, &mut rng, 102, 0..12, 1000).await,
            _ => {
                let gone = Span::prefix(vec![table]);
                let tx = db.begin(TxOptions::default()).unwrap();
                tx.drop_range(&gone).unwrap();
                drops.push((tx.commit().await.unwrap() - 1, want.clone(), dropped.clone()));
                want.retain(|k, _| *k < gone.start || *k >= gone.end);
                dropped.push(gone);
                table += 1;
            }
        }
        sleep(ms(rng.gen_range(0..300))).await;
    }
    let mut back = Vec::new();
    for n in 0..6 {
        for (at, ..) in &drops {
            let id = format!("mysql/a-{at}-{n}");
            log.branch("mysql/a", &id, At::Lsn(*at), DAY).await.unwrap();
            back.push(id);
        }
        sleep(ms(rng.gen_range(200..2000) * (n + 1))).await;
    }
    sleep(ms(60_000)).await;
    let mut wrong = Vec::new();
    compare(&db, &want, &dropped, &mut wrong).await;
    for (id, (_, want, dropped)) in back.iter().zip(drops.iter().cycle()) {
        compare(&store.open(id).await.unwrap(), want, dropped, &mut wrong).await;
    }
    wrong
}

/// What stores states, all at once and on slow storage: flushes, merges, large transactions, tables dropped as they are
/// merged, and closes while a neighbour has the memory to write tables with. That each state names what it must, and
/// nothing that is gone, the store looks at itself (`DbInner::agrees`), and ends the process if not.
async fn states(seed: u64) -> Vec<&'static str> {
    let (dir, mut rng, ms) = (tempfile::tempdir().unwrap(), StdRng::seed_from_u64(seed), Duration::from_millis);
    let latency = rng.gen_range(5..150);
    // (Slower than that, a manifest takes longer than the log waits for an answer.)
    let bucket = Bucket::new(seed, Faults { latency: ms(latency), jitter: ms(latency / 2), speed: [40_000, 60_000, 100_000][rng.gen_range(0..3)], ..Default::default() });
    // (One flush at a time, and one merge.)
    let options = StoreOptions { cache_bytes: 0, memtable_bytes: [12 << 10, 64 << 10][rng.gen_range(0..2)], tx_memory: 5 << 10, table_bytes: 6 << 10, block_bytes: 600, inline_bytes: 300, large_value: 380, merges: 1, work_bytes: 64 << 10, spill_dir: Some(dir.path().into()), ..Default::default() };
    let (_, store) = node(&bucket, options).await;
    for id in ["mysql/a", "mysql/neighbour"] {
        store.create(id, DAY).await.unwrap();
    }
    async fn load(db: Db, rows: Vec<(Bytes, Bytes)>) {
        let tx = db.begin(TxOptions::default()).unwrap();
        for (k, v) in rows {
            tx.load(k, Some(v)).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    let some = |rng: &mut StdRng, table: u8, n: usize, size: usize| -> Vec<(Bytes, Bytes)> {
        let from = rng.gen_range(0..60);
        (0..n as u32).map(|i| (row(table, from + i), (0..size).map(|_| rng.r#gen()).collect::<Vec<u8>>().into())).collect()
    };
    let neighbour = store.open("mysql/neighbour").await.unwrap();
    let busy = tokio::spawn({
        let mut rng = StdRng::seed_from_u64(seed + 1_000_000);
        async move {
            loop {
                // (Small ones: a large transaction's rows aren't in memory, and take none to be written out.)
                let mut commits = tokio::task::JoinSet::new();
                for t in 0..15 {
                    commits.spawn(load(neighbour.clone(), some(&mut rng, t, 7, 370)));
                }
                while commits.join_next().await.is_some() {}
                let _ = neighbour.flush().await;
                sleep(ms(rng.gen_range(0..1000))).await;
            }
        }
    });
    let mut db = store.open("mysql/a").await.unwrap();
    // A table's number isn't used again; each has a commit under way at most, so that a map says what is there.
    let (mut want, mut dropped, mut tables) = (Map::new(), Vec::new(), [1u8, 2, 3]);
    for _ in 0..rng.gen_range(2..5) {
        for _ in 0..rng.gen_range(2..10) {
            let mut commits = tokio::task::JoinSet::new();
            for t in tables {
                let (n, size) = match rng.gen_range(0..6) {
                    0 | 1 => (rng.gen_range(1..6), 100),
                    2 => (rng.gen_range(1..5), 900),
                    3 => (rng.gen_range(12..40), 600),
                    _ => continue,
                };
                let rows = some(&mut rng, t, n, size);
                want.extend(rows.iter().cloned());
                commits.spawn(load(db.clone(), rows));
            }
            while let Some(r) = commits.join_next().await {
                r.unwrap();
            }
            if rng.gen_bool(0.3) {
                let its = db.clone();
                tokio::spawn(async move { its.flush().await });
                sleep(ms(rng.gen_range(0..1500))).await;
            }
            if rng.gen_bool(0.2) {
                let i = rng.gen_range(0..3);
                let gone = Span::prefix(vec![tables[i]]);
                let tx = db.begin(TxOptions::default()).unwrap();
                tx.drop_range(&gone).unwrap();
                tx.commit().await.unwrap();
                want.retain(|k, _| *k < gone.start || *k >= gone.end);
                dropped.push(gone);
                tables[i] = tables.iter().max().unwrap() + 1;
            }
        }
        // Just before it closes: what is in memory is on its way out, and two large commits come after it.
        if rng.gen_bool(0.7) {
            let small = rng.gen_range(0..10);
            for (n, size) in std::iter::repeat_n((8, 370), small).chain([(10, 600), (3, 100), (10, 600)]) {
                let rows = some(&mut rng, tables[0], n, size);
                want.extend(rows.iter().cloned());
                load(db.clone(), rows).await;
            }
            // The neighbour's uploads hang: it has that memory from its next turn on.
            bucket.hold(Some("neighbour/o/"));
            sleep(ms(rng.gen_range(0..2500))).await;
        } else {
            sleep(ms(rng.gen_range(0..5000))).await;
        }
        db.close().await.unwrap();
        bucket.hold(None);
        db = store.open("mysql/a").await.unwrap();
    }
    let mut wrong = Vec::new();
    compare(&db, &want, &dropped, &mut wrong).await;
    busy.abort();
    wrong
}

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
    let text: String = found.iter().map(|(what, seeds)| format!("{what}: {} times, seeds {:?}\n", seeds.len(), seeds.iter().collect::<BTreeSet<_>>())).collect();
    assert!(found.is_empty(), "\n{text}");
}

#[test]
fn every_answer_fits_the_history() {
    over_seeds(0, 3, run);
}

#[test]
fn jobs_on_the_same_tables_lose_and_bring_back_nothing() {
    over_seeds(0, 100, life);
}

#[test]
fn a_dropped_table_comes_back_with_a_restore() {
    over_seeds(0, 60, wrong_tables);
}

#[test]
fn every_state_names_what_it_must() {
    over_seeds(0, 50, states);
}
