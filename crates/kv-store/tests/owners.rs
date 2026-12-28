//! (By rv-log.) A branch of a database that was deleted long ago goes from node to node, while the one
//! before still has it open, stands still, and has its writes land late; with answers that are lost, transactions too
//! large for memory, tables that are dropped, and a collector that deletes at once what no state names. After each
//! takeover: all that was acknowledged is there, a transaction whose end nobody knows is there whole or not at all, and
//! nothing that the one before still does counts any more.
//!
//! `KV_OWNERS=from-to` runs other seeds. Time is virtual, and the clock is the process's: one test, one seed at a time.

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults};
use kv_store::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{At, Log, LogConfig, Tuning};
use tokio::time::sleep;

const MS: Duration = Duration::from_millis(1);
const B: &str = "mysql/b";
static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

type Key = (u8, u32);
/// Which round wrote a row.
type Rows = BTreeMap<Key, u64>;

fn key(k: Key) -> Bytes {
    [&[k.0][..], &k.1.to_be_bytes()].concat().into()
}

fn value(round: u64, k: Key) -> Bytes {
    let mut b = vec![0; if k.1 % 16 == 7 { 9000 } else { 700 }];
    StdRng::seed_from_u64(round << 32 | u64::from(k.0) << 24 | u64::from(k.1)).fill(&mut b[..]);
    b[..8].copy_from_slice(&round.to_be_bytes());
    b.into()
}

struct Machine {
    bucket: Arc<Bucket>,
    log: Arc<Log>,
    store: Arc<Store>,
}

async fn machine(name: &str, bucket: Arc<Bucket>, dir: &std::path::Path) -> Machine {
    let config = || LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() };
    let log = loop {
        if let Ok(l) = Log::start(name, bucket.late(), config()).await {
            break l;
        }
    };
    let options = StoreOptions { cache_bytes: 1, table_bytes: 48 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, large_value: 8 << 10, tx_memory: 32 << 10, memtable_bytes: 40 << 10, spill_dir: Some(dir.join(name)), ..Default::default() };
    Machine { store: Store::new(log.clone(), options).unwrap(), log, bucket }
}

/// `KV_TRACE=1` tells what happens.
macro_rules! tell {
    ($($t:tt)*) => { if std::env::var_os("KV_TRACE").is_some() { println!("{:?} {}", tokio::time::Instant::now().duration_since(*BEGAN.get_or_init(tokio::time::Instant::now)), format!($($t)*)) } };
}
static BEGAN: std::sync::OnceLock<tokio::time::Instant> = std::sync::OnceLock::new();

/// One transaction: these rows of `round`, or `None` for a table that is dropped.
#[derive(Clone, Debug)]
struct Change {
    round: u64,
    rows: Vec<Key>,
    drops: Option<u8>,
}

impl Change {
    fn on(&self, rows: &Rows) -> Rows {
        let mut out = rows.clone();
        if let Some(t) = self.drops {
            out.retain(|k, _| k.0 != t);
        }
        self.rows.iter().for_each(|k| _ = out.insert(*k, self.round));
        out
    }

    async fn make(&self, db: &Db) -> Result<Version> {
        let tx = db.begin(TxOptions::default())?;
        if let Some(t) = self.drops {
            tx.drop_range(&Span::prefix(vec![t]))?;
        }
        for k in &self.rows {
            tx.load(key(*k), Some(value(self.round, *k))).await?;
        }
        tx.commit().await
    }
}

async fn read(db: &Db) -> std::result::Result<Rows, String> {
    let tx = db.begin(TxOptions::default()).map_err(|e| format!("GONE {e}"))?;
    let mut c = tx.scan(KeyRange::new(vec![1], vec![255]), ScanOptions::default()).map_err(|e| e.to_string())?;
    let mut out = Rows::new();
    loop {
        let b = match c.next_batch().await {
            Ok(b) => b,
            Err(Error::Gone(e)) => return Err(format!("GONE {e}")),
            Err(e) => return Err(format!("{e:?}")),
        };
        if b.is_empty() {
            return Ok(out);
        }
        for (k, v) in b.iter() {
            let k = (k[0], u32::from_be_bytes(k[1..5].try_into().unwrap()));
            let round = u64::from_be_bytes(v[..8].try_into().unwrap());
            if *v != value(round, k) {
                return Err(format!("row {k:?} isn't what round {round} wrote"));
            }
            out.insert(k, round);
        }
    }
}

fn differs(got: &Rows, want: &Rows) -> String {
    let all: std::collections::BTreeSet<_> = got.keys().chain(want.keys()).collect();
    let d: Vec<_> = all.into_iter().filter(|k| got.get(*k) != want.get(*k)).map(|k| (k, got.get(k), want.get(k))).collect();
    format!("{} rows differ (row, there, expected): {:?}", d.len(), &d[..d.len().min(6)])
}

#[derive(Debug, Default)]
struct Did {
    takeovers: u32,
    overlapped: u32,
    late: u32,
    unknown: u32,
    landed: u32,
    gone: u32,
    collected: u64,
    branches: u32,
    drops: u32,
    large: u32,
    outages: u32,
    suspended: u32,
    gave_up: u32,
}

struct World {
    seed: u64,
    rng: StdRng,
    bucket: Arc<Bucket>,
    dir: tempfile::TempDir,
    all: Vec<Machine>,
    collector: Arc<Log>,
    at: usize,
    db: Db,
    rows: Rows,
    history: Vec<(Version, Rows)>,
    /// What may have been committed as well.
    unknown: Option<Change>,
    round: u64,
    table: u8,
    names: u32,
    keeps: Duration,
    /// The machine that stands still.
    still: Option<usize>,
    did: Did,
}

impl World {
    async fn new(seed: u64) -> World {
        Tuning { clock: now, ..Tuning::DEFAULT }.set();
        let dir = tempfile::tempdir().unwrap();
        let mut rng = StdRng::seed_from_u64(seed);
        let bucket = Bucket::new(seed, Faults { latency: MS * 6, jitter: MS * 4, clock: Some(now), ..Default::default() });
        let mut all = Vec::new();
        for n in 0..3 {
            all.push(machine(&format!("n{n}"), bucket.another(), dir.path()).await);
        }
        let collector = Log::start("collector", bucket.another().objects(), LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() }).await.unwrap();
        all[0].store.create("mysql/a", DAY).await.unwrap();
        let a = all[0].store.open("mysql/a").await.unwrap();
        let mut rows = Rows::new();
        for (t, round) in [(1, 1), (2, 2)] {
            let c = Change { round, rows: (0..50).map(|n| (t, n)).collect(), drops: None };
            c.make(&a).await.unwrap();
            a.flush().await.unwrap();
            rows = c.on(&rows);
        }
        a.close().await.unwrap();
        let keeps = [Duration::ZERO, DAY * 7][usize::from(rng.gen_bool(0.4))];
        collector.branch("mysql/a", B, At::Now, keeps).await.unwrap();
        collector.delete("mysql/a").await.unwrap();
        collector.flush().await.unwrap();
        AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
        let db = all[0].store.open_claiming(B, true).await.unwrap();
        {
            let mut f = bucket.faults.lock();
            f.unanswered = [0.0, 0.02, 0.05][rng.gen_range(0..3)];
            f.refused = [0.0, 0.02][rng.gen_range(0..2)];
            f.slow = 0.05;
        }
        // Each has its own connection to the same objects; the faults are everybody's.
        World { seed, rng, bucket, dir, all, collector, at: 0, db, rows, history: Vec::new(), unknown: None, round: 10, table: 2, names: 3, keeps, still: None, did: Did::default() }
    }

    fn anywhere(&mut self) -> usize {
        loop {
            let at = self.rng.gen_range(0..self.all.len());
            if self.still != Some(at) {
                return at;
            }
        }
    }

    fn change(&mut self) -> Change {
        self.round += 1;
        let (t, large) = (self.rng.gen_range(1..=self.table), self.rng.gen_bool(0.2));
        let t = if self.rows.keys().any(|k| k.0 == t) { t } else { self.table };
        if self.rng.gen_bool(0.06) && self.rows.keys().any(|k| k.0 == t) {
            // Its name isn't used again.
            self.table = self.table.max(t + 1);
            self.did.drops += 1;
            let n = self.table;
            return Change { round: self.round, rows: (0..10).map(|k| (n, k)).collect(), drops: (t != n).then_some(t) };
        }
        let rows = if large {
            self.did.large += 1;
            let from = self.rng.gen_range(0..80);
            (from..from + 70).map(|n| (t, n)).collect()
        } else {
            (0..self.rng.gen_range(1..12)).map(|_| (t, self.rng.gen_range(0..50))).collect()
        };
        Change { round: self.round, rows, drops: None }
    }

    fn heard(&mut self, c: Change, r: Result<Version>) {
        match r {
            Ok(v) => {
                self.rows = c.on(&self.rows);
                self.history.push((v, self.rows.clone()));
            }
            Err(Error::Gone(_)) => {
                self.did.unknown += 1;
                self.unknown = Some(c);
            }
            // Nothing was committed.
            Err(_) => {}
        }
    }

    async fn write(&mut self) {
        let c = self.change();
        tell!("write {} rows {} drops {:?} at n{}", c.round, c.rows.len(), c.drops, self.at);
        let r = c.make(&self.db).await;
        tell!("  wrote: {r:?}");
        self.heard(c, r);
    }

    /// Open it at `at`, and see what is there. `also`: what another owner has on its way meanwhile.
    async fn take(&mut self, at: usize, also: Option<Change>) {
        assert!(also.is_none() || self.unknown.is_none());
        let also = also.or(self.unknown.take());
        self.did.takeovers += 1;
        tell!("take at n{at}, on its way {:?}", also.as_ref().map(|c| c.round));
        let mut failed = 0;
        loop {
            let r = self.all[at].store.open_claiming(B, true).await;
            let why = match r {
                Ok(db) => match read(&db).await {
                    Ok(got) => {
                        let with = also.as_ref().map(|c| c.on(&self.rows));
                        if with.as_ref() == Some(&got) && got != self.rows {
                            self.did.landed += 1;
                            self.history.push((db.version(), got.clone()));
                            self.rows = got;
                        } else {
                            assert!(got == self.rows, "seed {}: after a takeover, {} (on its way: {:?})", self.seed, differs(&got, &self.rows), also.as_ref().map(|c| (c.round, c.rows.len(), c.drops)));
                        }
                        (self.db, self.at) = (db, at);
                        return;
                    }
                    Err(e) => e,
                },
                Err(e) => format!("{e:?}"),
            };
            failed += 1;
            tell!("  failed: {why}");
            assert!(failed < 40, "seed {}: it can't be opened: {why}", self.seed);
        }
    }

    async fn see(&mut self) {
        // (Storage may refuse a read. What isn't there any more isn't there the next time either.)
        for n in 0.. {
            match read(&self.db).await {
                Ok(got) => assert!(got == self.rows, "seed {}: {}", self.seed, differs(&got, &self.rows)),
                Err(e) if e.starts_with("GONE") => {}
                Err(e) if n == 20 => panic!("seed {}: {e}", self.seed),
                Err(_) => continue,
            }
            return;
        }
    }

    async fn collect(&mut self) {
        // (Some of its writes fail too, and it goes on in an hour.)
        let _ = self.collector.flush().await;
        if let Ok(c) = self.collector.collect_garbage().await {
            assert!(c.held.is_empty(), "seed {}: {:?}", self.seed, c.held);
            self.did.collected += c.gone;
            tell!("collected {}", c.gone);
        }
    }

    /// The owner stands still with something on its way, another takes over and goes on, and then all of it lands.
    async fn overlap(&mut self) {
        self.did.overlapped += 1;
        tell!("overlap");
        let (old, from) = (self.db.clone(), self.at);
        let hold = ["dblog/", "manifest.json", "/o/", "dblog/seg/"][self.rng.gen_range(0..4)];
        let still = self.rng.gen_bool(0.7);
        if still {
            self.all[from].bucket.hold(Some(hold));
            self.still = Some(from);
        }
        let c = self.change();
        let its = tokio::spawn({
            let (c, old, flush) = (c.clone(), old.clone(), self.rng.gen_bool(0.3));
            async move {
                let r = c.make(&old).await;
                if flush {
                    let _ = old.flush().await;
                }
                r
            }
        });
        sleep(MS * self.rng.gen_range(0..60)).await;
        let to = (from + self.rng.gen_range(1..3)) % self.all.len();
        self.take(to, Some(c.clone())).await;
        let landed = self.rows.values().any(|r| *r == c.round);
        for _ in 0..self.rng.gen_range(0..4) {
            Box::pin(self.step(false)).await;
        }
        if self.rng.gen_bool(0.5) {
            self.collect().await;
        }
        self.all[from].bucket.hold(None);
        self.still = None;
        sleep(MS * self.rng.gen_range(0..400)).await;
        let said = its.await.unwrap();
        if said.is_ok() {
            assert!(landed, "seed {}: round {} was acknowledged by the one before, and whoever took over doesn't have it", self.seed, c.round);
        }
        // Whatever it still does counts for nothing.
        let more = Change { round: 1_000_000 + self.round, rows: vec![(self.table, 1)], drops: None };
        let r = more.make(&old).await;
        assert!(r.is_err(), "seed {}: the one before was told that a commit is stored", self.seed);
        let _ = old.flush().await;
        if self.rng.gen_bool(0.5) {
            let _ = old.close().await;
        }
        self.did.late += self.bucket.late.lock().len() as u32;
        self.bucket.late.lock().clear();
        self.see().await;
    }

    /// For some time no write is answered; most of them land all the same.
    async fn outage(&mut self) {
        self.did.outages += 1;
        let was = *self.bucket.faults.lock();
        tell!("outage");
        let lands = self.rng.gen_bool(0.8);
        *self.bucket.faults.lock() = Faults { unanswered: if lands { 1.0 } else { 0.0 }, refused: if lands { 0.0 } else { 1.0 }, ..was };
        let (faults, long) = (self.bucket.faults.clone(), MS * self.rng.gen_range(100..15_000));
        let over = tokio::spawn(async move {
            sleep(long).await;
            *faults.lock() = was;
        });
        if self.rng.gen_bool(0.5) {
            let _ = self.db.flush().await;
        }
        self.write().await;
        if self.db.begin(TxOptions::default()).is_ok() {
            match self.rng.gen_range(0..3) {
                0 => _ = self.db.flush().await,
                1 => _ = self.db.close().await,
                _ => {}
            }
        }
        // Some time to delete what those let go of.
        over.await.unwrap();
        self.collect().await;
    }

    /// The owner's machine is suspended for days once it has stored a table and before it stores the state that names it,
    /// and goes on before anybody else wants the database.
    async fn suspended(&mut self) {
        if self.db.begin(TxOptions::default()).is_err() {
            self.take(self.at, None).await;
        }
        self.write().await;
        let bucket = self.all[self.at].bucket.clone();
        bucket.hold_answers(Some("/o/"));
        let flush = tokio::spawn({
            let db = self.db.clone();
            async move { db.flush().await }
        });
        sleep(MS * 100).await;
        for _ in 0..3 {
            AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
            self.collect().await;
        }
        bucket.hold_answers(None);
        let r = flush.await.unwrap();
        tell!("suspended at n{}: {r:?}", self.at);
        self.did.suspended += 1;
        self.did.gave_up += u32::from(self.db.begin(TxOptions::default()).is_err());
        self.take(self.at, None).await;
    }

    async fn step(&mut self, all: bool) {
        if self.db.begin(TxOptions::default()).is_err() {
            self.did.gone += 1;
            let at = self.anywhere();
            self.take(at, None).await;
        }
        match self.rng.gen_range(0..100) {
            0..50 => self.write().await,
            50..65 => {
                let r = self.db.flush().await;
                tell!("flush at n{}: {r:?}", self.at);
            }
            65..72 => {
                let r = self.db.close().await;
                tell!("close at n{}: {r:?}", self.at);
                let at = self.anywhere();
                self.take(at, None).await;
            }
            72..80 => self.see().await,
            80..88 => self.collect().await,
            88..90 if all => {
                // Whoever has it open gives it up after so long a sleep, and has to.
                tell!("a day");
                AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
                self.collect().await;
            }
            90..92 if !self.keeps.is_zero() && !self.history.is_empty() => self.branch().await,
            92..95 => self.outage().await,
            _ if all => self.overlap().await,
            _ => self.write().await,
        }
    }

    async fn branch(&mut self) {
        let (v, want) = self.history[self.rng.gen_range(0..self.history.len())].clone();
        self.names += 1;
        let id = format!("mysql/b{}", self.names);
        match self.collector.branch(B, &id, At::Lsn(v), Duration::ZERO).await {
            Ok(_) => {}
            // (Older than the history, or storage failed.)
            Err(_) => return,
        }
        for _ in 0..20 {
            let Ok(db) = self.all[self.at].store.open(&id).await else { continue };
            if let Ok(got) = read(&db).await {
                assert!(got == want, "seed {}: the branch at {v}: {}", self.seed, differs(&got, &want));
                self.did.branches += 1;
                return;
            }
        }
        panic!("seed {}: the branch at {v} can't be read", self.seed);
    }
}

async fn run(seed: u64, steps: usize) -> Did {
    let mut w = World::new(seed).await;
    for _ in 0..steps {
        w.step(true).await;
    }
    *w.bucket.faults.lock() = Faults { clock: Some(now), ..Default::default() };
    for _ in 0..2 {
        w.suspended().await;
    }
    for _ in 0..3 {
        AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
        w.collect().await;
    }
    let last = machine("judge", w.bucket.another(), w.dir.path()).await;
    let _ = last.log.flush().await;
    w.all.push(last);
    w.take(w.all.len() - 1, None).await;
    w.did
}

#[tokio::test(start_paused = true)]
async fn whoever_has_it_has_all_that_was_acknowledged() {
    let (from, to) = std::env::var("KV_OWNERS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((0, 8));
    for seed in from..to {
        let did = run(seed, 60).await;
        println!("seed {seed}: {did:?}");
    }
}
