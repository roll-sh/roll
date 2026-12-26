//! Random transactions, flushes, crashes, storage that fails, branches and drops, compared with a
//! plain map a commit.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::{At, Log};

type Map = BTreeMap<Bytes, Bytes>;

const KEYS: u32 = 300;

/// Tables, blocks and large values small enough that a few hundred rows make many of each.
fn tiny(spill: &std::path::Path) -> StoreOptions {
    StoreOptions {
        cache_bytes: 256 << 10,
        disk_cache: None,
        memtable_bytes: 24 << 10,
        tx_memory: 6 << 10,
        spill_dir: Some(spill.into()),
        table_bytes: 20 << 10,
        block_bytes: 512,
        large_value: 700,
        ..Default::default()
    }
}

struct OpenTx {
    tx: Tx,
    isolation: Isolation,
    /// What its plain reads see, but for its own changes.
    snapshot: Option<Arc<Map>>,
    own: BTreeMap<Bytes, Option<Bytes>>,
    saves: Vec<(Savepoint, BTreeMap<Bytes, Option<Bytes>>)>,
}

impl OpenTx {
    fn view(&self, base: &Map) -> Map {
        let mut m = base.clone();
        for (k, v) in &self.own {
            match v {
                Some(v) => m.insert(k.clone(), v.clone()),
                None => m.remove(k),
            };
        }
        m
    }
}

/// However often it takes. `None`: the database is gone.
async fn read_rows(tx: &Tx, range: KeyRange, options: ScanOptions) -> Option<Vec<(Bytes, Bytes)>> {
    loop {
        match try_rows(tx, range.clone(), options.clone()).await {
            Ok(rows) => return Some(rows),
            Err(Error::Storage(_)) => {}
            Err(Error::Gone(_)) => return None,
            Err(e) => panic!("{e}"),
        }
    }
}

/// However often it takes.
async fn open(store: &Arc<Store>, id: &str) -> Db {
    for _ in 0..50 {
        if let Ok(db) = store.open(id).await {
            return db;
        }
    }
    panic!("{id} can't be opened: {:?}", store.open(id).await.err());
}

struct World {
    bucket: Arc<Bucket>,
    options: StoreOptions,
    log: Arc<Log>,
    store: Arc<Store>,
    db: Db,
    /// After each commit.
    history: BTreeMap<Version, Arc<Map>>,
    open: Vec<OpenTx>,
    rng: StdRng,
    /// The first byte of keys: a dropped one isn't used again.
    prefix: u8,
    branches: u32,
}

impl World {
    async fn new(seed: u64, spill: &std::path::Path) -> Self {
        let bucket = Bucket::new(seed, Faults::default());
        let mut options = tiny(spill);
        if seed % 4 >= 2 {
            // One request in a hundred fails, and as many writes do after they happened.
            *bucket.faults.lock() = Faults { refused: 0.01, unanswered: 0.01, ..Default::default() };
        }
        if seed % 2 == 1 {
            options.disk_cache = Some((spill.join("cache"), 200 << 10));
            options.cache_bytes = 0;
        }
        let (log, store) = node(&bucket, options.clone()).await;
        while !matches!(store.create("mysql/m", DAY).await, Ok(()) | Err(Error::Log(tenant_log::Error::Exists(_)))) {}
        let db = open(&store, "mysql/m").await;
        Self { bucket, options, log, store, db, history: BTreeMap::from([(0, Arc::default())]), open: Vec::new(), rng: StdRng::seed_from_u64(seed), prefix: 1, branches: 0 }
    }

    fn newest(&self) -> Arc<Map> {
        self.history.last_key_value().unwrap().1.clone()
    }

    fn key(&mut self) -> Bytes {
        let n: u32 = self.rng.gen_range(0..KEYS);
        // Some keys begin with others.
        let mut k = vec![self.prefix, (n >> 6) as u8, (n & 63) as u8];
        k.truncate(if n.is_multiple_of(7) { 2 } else { 3 });
        k.into()
    }

    fn value(&mut self) -> Bytes {
        let n = match self.rng.gen_range(0..20) {
            0 => self.rng.gen_range(700..3000),
            1..5 => 0,
            _ => self.rng.gen_range(1..120),
        };
        let b: u8 = self.rng.r#gen();
        (0..n).map(|i| if i % 3 == 0 { b } else { self.rng.r#gen() }).collect::<Vec<u8>>().into()
    }

    fn span(&self) -> Span {
        Span::prefix(vec![self.prefix])
    }

    fn range(&mut self) -> KeyRange {
        let (a, b) = (self.key(), self.key());
        if self.rng.gen_bool(0.3) { self.span().into() } else { KeyRange::new(a.clone().min(b.clone()), a.max(b)) }
    }

    async fn write(&mut self, i: usize) {
        let key = self.key();
        let value = self.value();
        let newest = self.newest();
        let span = self.span();
        let what = self.rng.gen_range(0..10);
        let t = &mut self.open[i];
        let now = match t.own.get(&key) {
            Some(own) => own.clone(),
            None => newest.get(&key).cloned(),
        };
        let start = t.tx.statement();
        if t.isolation == Isolation::ReadCommitted {
            t.snapshot = None;
        }
        let r = match (what, &now) {
            (0..5, _) => match t.tx.insert(&span, key.clone(), value.clone(), ROW).await {
                Ok(Inserted::Yes) => {
                    assert_eq!(now, None, "inserted over a row");
                    Ok(Some(Some(value)))
                }
                Ok(Inserted::Duplicate(old)) => {
                    assert_eq!(now, Some(old), "the duplicate's value");
                    Ok(None)
                }
                Err(e) => Err(e),
            },
            (5..8, Some(_)) => t.tx.update(key.clone(), value.clone()).await.map(|()| Some(Some(value))),
            (8.., Some(_)) => t.tx.delete(key.clone()).await.map(|()| Some(None)),
            _ => match t.tx.get_locked(&span, &key, LockMode::Exclusive, OnLocked::NoWait).await {
                Ok(got) => {
                    assert_eq!(got, now, "a locking read");
                    Ok(None)
                }
                Err(e) => Err(e),
            },
        };
        match r {
            Ok(Some(new)) => {
                t.own.insert(key, new);
            }
            Ok(None) => {}
            Err(Error::LockWaitTimeout | Error::NoWait | Error::Storage(_)) => t.tx.rollback_to(start).unwrap(),
            Err(Error::Deadlock) => {
                self.open.swap_remove(i);
            }
            // A flush in the background couldn't write the manifest.
            Err(Error::Gone(_)) => self.reopen(true, None).await,
            Err(e) => panic!("{e}"),
        }
    }

    async fn read(&mut self, i: usize) {
        let newest = self.newest();
        let (key, range) = (self.key(), self.range());
        let direction = if self.rng.gen_bool(0.5) { Direction::Forward } else { Direction::Backward };
        let limit_hint = if self.rng.gen_bool(0.5) { 0 } else { self.rng.gen_range(1..50) };
        let t = &mut self.open[i];
        let base = t.snapshot.get_or_insert(newest).clone();
        let view = t.view(&base);
        match t.tx.get(&key).await {
            Ok(got) => assert_eq!(got, view.get(&key).cloned(), "{key:?}"),
            Err(Error::Storage(_) | Error::Gone(_)) => {}
            Err(e) => panic!("{e}"),
        }
        let mut want: Vec<_> = if range.from < range.to { view.range(range.from.clone()..range.to.clone()).map(|(k, v)| (k.clone(), v.clone())).collect() } else { Vec::new() };
        if direction == Direction::Backward {
            want.reverse();
        }
        if let Some(got) = read_rows(&t.tx, range, ScanOptions { direction, limit_hint, keys_only: false }).await {
            assert_eq!(got, want);
        }
    }

    /// Every row with a lock, unless somebody else has one.
    async fn read_locked(&mut self, i: usize) {
        let newest = self.newest();
        let range = self.range();
        let direction = if self.rng.gen_bool(0.5) { Direction::Forward } else { Direction::Backward };
        let index = self.span();
        let t = &self.open[i];
        let view = t.view(&newest);
        let mut c = t.tx.scan_locked(LockScan { index, range: range.clone(), direction, mode: LockMode::Shared, on_locked: OnLocked::NoWait, semi_consistent: false }).unwrap();
        let mut got = Vec::new();
        loop {
            match c.next().await {
                Ok(Some(r)) => got.push((r.key, r.value)),
                Ok(None) => break,
                Err(Error::NoWait | Error::Storage(_) | Error::Gone(_)) => return,
                Err(e) => panic!("{e}"),
            }
        }
        if direction == Direction::Backward {
            got.reverse();
        }
        let want: Vec<_> = if range.from < range.to { view.range(range.from..range.to).map(|(k, v)| (k.clone(), v.clone())).collect() } else { Vec::new() };
        assert_eq!(got, want, "a locking scan {direction:?}");
    }

    async fn commit(&mut self, i: usize) {
        let t = self.open.swap_remove(i);
        let after = Arc::new(t.view(&self.newest()));
        match t.tx.commit().await {
            Ok(version) => {
                self.history.entry(version).or_insert(after);
            }
            Err(Error::Gone(_)) => self.reopen(true, Some((*after).clone())).await,
            // It said that nothing was committed.
            Err(_) => self.reopen(true, None).await,
        }
    }

    /// `unknown`: what it may be now, instead of the last known commit.
    async fn reopen(&mut self, crash: bool, mut unknown: Option<Map>) {
        // A commit nobody waits for: it happened, or it didn't.
        if crash && unknown.is_none() && !self.open.is_empty() {
            let t = self.open.swap_remove(0);
            unknown = Some(t.view(&self.newest()));
            let _ = tokio::time::timeout(Duration::from_micros(self.rng.gen_range(0..300)), t.tx.commit()).await;
        }
        self.open.clear();
        if crash {
            // Of what it had on its way some arrives, and nothing later.
            self.bucket.die();
            tokio::time::sleep(Duration::from_millis(1)).await;
            self.bucket = self.bucket.another();
            let (log, store) = node(&self.bucket, self.options.clone()).await;
            self.log = log;
            self.store = store;
        } else {
            // If that fails it's a crash.
            let _ = self.db.close().await;
        }
        let got: Map = loop {
            self.db = open(&self.store, "mysql/m").await;
            let Ok(tx) = self.db.begin(TxOptions::default()) else { continue };
            if let Some(rows) = read_rows(&tx, KeyRange::new(vec![1], vec![255]), ScanOptions::default()).await {
                break rows.into_iter().collect();
            }
        };
        if got != *self.newest() {
            assert_eq!(Some(&got), unknown.as_ref(), "after a crash");
            self.history.insert(self.db.version(), Arc::new(got));
        }
    }

    /// The database as it was at some commit.
    async fn branch(&mut self) {
        let i = self.rng.gen_range(0..self.history.len());
        let (version, want) = self.history.iter().nth(i).map(|(v, m)| (*v, m.clone())).unwrap();
        let id = loop {
            self.branches += 1;
            let id = format!("mysql/b{}", self.branches);
            if self.log.branch("mysql/m", &id, At::Lsn(version), DAY).await.is_ok() {
                break id;
            }
        };
        let db = open(&self.store, &id).await;
        let Ok(tx) = db.begin(TxOptions::default()) else { return };
        if let Some(rows) = read_rows(&tx, KeyRange::new(vec![1], vec![255]), ScanOptions::default()).await {
            assert_eq!(rows.into_iter().collect::<Map>(), *want, "the branch at {version}");
        }
    }

    async fn drop_all(&mut self) {
        // As DROP TABLE does: nobody uses it.
        self.open.clear();
        let Ok(tx) = self.db.begin(TxOptions::default()) else { return };
        tx.drop_range(&self.span()).unwrap();
        self.prefix += 1;
        match tx.commit().await {
            Ok(version) => drop(self.history.insert(version, Arc::default())),
            Err(_) => self.reopen(true, Some(Map::new())).await,
        }
    }

    async fn step(&mut self) {
        let what = self.rng.gen_range(0..1000);
        if let Err(Error::Gone(_)) = self.db.begin(TxOptions::default()) {
            self.reopen(true, None).await;
        }
        if self.open.is_empty() || (what < 80 && self.open.len() < 4) {
            let isolation = if self.rng.gen_bool(0.7) { Isolation::RepeatableRead } else { Isolation::ReadCommitted };
            let Ok(tx) = self.db.begin(TxOptions { isolation, lock_wait: Duration::from_millis(1), ..Default::default() }) else { return };
            self.open.push(OpenTx { tx, isolation, snapshot: None, own: BTreeMap::new(), saves: Vec::new() });
            return;
        }
        let i = self.rng.gen_range(0..self.open.len());
        match what {
            0..650 => self.write(i).await,
            650..750 => self.read(i).await,
            750..800 => self.read_locked(i).await,
            800..840 => {
                let t = &mut self.open[i];
                t.saves.push((t.tx.savepoint(), t.own.clone()));
            }
            840..870 => {
                let t = &mut self.open[i];
                if let Some((save, own)) = t.saves.pop() {
                    t.tx.rollback_to(save).unwrap();
                    t.own = own;
                }
            }
            870..950 => self.commit(i).await,
            950..960 => {
                self.open.swap_remove(i);
            }
            960..975 => {
                // It's done later if it fails.
                let _ = self.db.flush().await;
            }
            975..982 => self.reopen(true, None).await,
            982..986 => self.reopen(false, None).await,
            986..996 => self.branch().await,
            996..998 => self.drop_all().await,
            _ => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
}

async fn run(seed: u64, steps: usize) {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(seed, dir.path()).await;
    for _ in 0..steps {
        w.step().await;
    }
    w.reopen(true, None).await;
}

/// `KV_SEEDS=from-to` runs others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn it_is_a_map_with_a_history() {
    let (from, to) = std::env::var("KV_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((0, 24));
    let runs: Vec<_> = (from..to).map(|seed| (seed, tokio::spawn(run(seed, 2500)))).collect();
    let mut failed = Vec::new();
    for (seed, r) in runs {
        if r.await.is_err() {
            failed.push(seed);
        }
    }
    assert!(failed.is_empty(), "seeds {failed:?}");
}

/// Transfers between accounts at every isolation level that locks what it reads, while others look
/// at the sum, tables are written and merged, and the losers of deadlocks try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn money_is_neither_made_nor_lost() {
    const ACCOUNTS: u32 = 5;
    let dir = tempfile::tempdir().unwrap();
    let (bucket, store, db) = database(StoreOptions { memtable_bytes: 16 << 10, ..tiny(dir.path()) }).await;
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in 0..ACCOUNTS {
        insert(&tx, n, 1000u64.to_be_bytes().to_vec()).await.unwrap();
    }
    tx.commit().await.unwrap();
    let money = |b: &[u8]| u64::from_be_bytes(b.try_into().unwrap());
    let tasks: Vec<_> = (0..12u64)
        .map(|n| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut rng = StdRng::seed_from_u64(n);
                let (mut deadlocks, mut done) = (0, 0);
                while done < 150 {
                    let isolation = [Isolation::RepeatableRead, Isolation::ReadCommitted, Isolation::Serializable][n as usize % 3];
                    let tx = db.begin(TxOptions { isolation, ..Default::default() }).unwrap();
                    let (a, b) = (rng.gen_range(0..ACCOUNTS), rng.gen_range(0..ACCOUNTS));
                    let sum: u64 = all(&tx).await.iter().map(|r| money(&r.1)).sum();
                    assert_eq!(sum, u64::from(ACCOUNTS) * 1000);
                    let moved: Result<()> = async {
                        for (n, up) in [(a, false), (b, true)] {
                            let v = tx.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await?.expect("accounts stay");
                            let v = if up { money(&v) + 1 } else { money(&v) - 1 };
                            tx.update(key(n), v.to_be_bytes().to_vec().into()).await?;
                        }
                        Ok(())
                    }
                    .await;
                    match moved {
                        Ok(()) => {
                            tx.commit().await.unwrap();
                            done += 1;
                        }
                        Err(Error::Deadlock) => deadlocks += 1,
                        Err(e) => panic!("{e}"),
                    }
                }
                deadlocks
            })
        })
        .collect();
    let mut deadlocks = 0;
    for t in tasks {
        deadlocks += t.await.unwrap();
    }
    assert!(deadlocks > 0, "the test is too easy");
    drop((db, store));
    let (_, store) = node(&bucket, StoreOptions::default()).await;
    let tx = store.open("mysql/a").await.unwrap().begin(TxOptions::default()).unwrap();
    let rows = all(&tx).await;
    assert_eq!((rows.len(), rows.iter().map(|r| money(&r.1)).sum::<u64>()), (ACCOUNTS as usize, u64::from(ACCOUNTS) * 1000));
}
