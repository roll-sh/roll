//! The node's store, and an open database: commits, flushes, compaction, opening and closing.

use crate::cache::{Cache, CacheStats};
use crate::codec::{Value, put_bytes};
use crate::locks::{Locks, TxId};
use crate::merge::{Dropped, Head, NEWEST, Run};
use crate::table::{Table, TableRef};
use crate::tree::*;
use crate::tx::{Snapshot, Tx, TxInner};
use crate::*;
use anyhow::Context;
use futures::StreamExt;
use hashbrown::{HashMap, HashSet};
use parking_lot::{Mutex, RwLock};
use std::collections::BTreeMap;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;
use tenant_log::{Log, Opened, State, Tenant};
use tokio::sync::{Notify, Semaphore};

/// Pieces of the log a wake-up would have to fetch, after which a database is written out.
const BACKLOG_PIECES: usize = 512;
/// A database closes without a flush while its log holds no more bytes than this.
const ASLEEP: u64 = 64 << 10;
/// Tables whose indexes are fetched while a database opens.
const PREFETCH: usize = 64;
/// Keys of the store's own: AUTO_INCREMENT counters.
const COUNTER: &[u8] = b"\0c";

/// The node's store: its caches and limits. One a process; the spill and cache directories are
/// its alone.
pub struct Store {
    pub(crate) log: Arc<Log>,
    pub(crate) cache: Arc<Cache>,
    pub(crate) options: StoreOptions,
    dbs: Mutex<HashMap<String, Weak<DbInner>>>,
    /// Merges at a time.
    merging: Semaphore,
    /// Unflushed bytes of all databases.
    unflushed: AtomicUsize,
    reaping: AtomicBool,
    started: Instant,
    spill_files: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreStats {
    pub cache: CacheStats,
    pub open_databases: usize,
    /// Commits in memory that aren't in tables yet.
    pub unflushed_bytes: usize,
}

impl Store {
    /// Called in a Tokio runtime.
    pub fn new(log: Arc<Log>, options: StoreOptions) -> Result<Arc<Store>> {
        if let Some(dir) = &options.spill_dir {
            std::fs::create_dir_all(dir).with_context(|| format!("the directory for large transactions, {}", dir.display()))?;
            // What a process that crashed left.
            for f in std::fs::read_dir(dir).map_err(anyhow::Error::from)?.flatten() {
                if f.file_name().to_string_lossy().ends_with(".kvspill") {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
        Ok(Arc::new(Store {
            cache: Cache::new(log.objects().clone(), options.cache_bytes, options.disk_cache.clone())?,
            log,
            options,
            dbs: Mutex::default(),
            merging: Semaphore::new(2),
            unflushed: AtomicUsize::new(0),
            reaping: AtomicBool::new(false),
            started: Instant::now(),
            spill_files: AtomicU64::new(0),
        }))
    }

    /// Make an empty database. `id` is the log's tenant id, `mysql/<id>`.
    pub async fn create(&self, id: &str, retention: Duration) -> Result<()> {
        Ok(self.log.create(id, State::default(), retention).await?)
    }

    /// Take a database over, here. What the log holds after the last flush is replayed.
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Db> {
        let mut early = None;
        let Opened { tenant, state, mut replay } = self
            .log
            .open_with(id, |s| {
                // The indexes come while the tenant is being taken over: a round trip less.
                let levels = Levels::load(&s.state, s.covered, &self.cache);
                if let Ok(l) = &levels {
                    for t in l.tables().filter(|t| !t.is_inline()).take(PREFETCH) {
                        let t = t.clone();
                        tokio::spawn(async move { t.index().await.map(drop) });
                    }
                }
                early = Some((s.clone(), levels));
            })
            .await?;
        let levels = match early {
            Some((s, levels)) if s == state => levels?,
            _ => Levels::load(&state.state, state.covered, &self.cache)?,
        };
        let db = Arc::new(DbInner {
            id: id.into(),
            store: self.clone(),
            tenant: Mutex::new(Some(Arc::new(tenant))),
            tree: RwLock::new(Arc::new(Tree { mem: Arc::default(), frozen: Vec::new(), drops: Arc::new(levels.drops.clone()), levels: Arc::new(levels) })),
            order: Mutex::default(),
            committed: AtomicU64::new(state.covered),
            visible: AtomicU64::new(state.covered),
            snapshots: Mutex::default(),
            locks: Mutex::new(Locks::new(self.options.max_locks)),
            txs: Mutex::default(),
            next_tx: AtomicU64::new(1),
            counters: Mutex::default(),
            dirty: Mutex::default(),
            flushing: tokio::sync::Mutex::default(),
            flush_running: AtomicBool::new(false),
            published: tokio::sync::Mutex::new(0),
            merging: Mutex::default(),
            busy: Mutex::default(),
            barriers: Mutex::default(),
            passed: Notify::new(),
            is_gone: AtomicBool::new(false),
            gone: Mutex::default(),
            gone_now: Notify::new(),
        });
        // Replayed one after the other; after a commit whose tables are missing nothing counts:
        // it was never acknowledged, and so nothing after it was (see `commit_tables`).
        let mut lost = false;
        while let Some(frame) = replay.next().await {
            let frame = frame?;
            lost = lost || !db.replay(frame.lsn, &frame.payload).await?;
            db.committed.store(frame.lsn, Release);
        }
        db.visible.store(db.committed.load(Acquire), Release);
        if lost {
            tracing::warn!(id, "dropped the end of the log: a large commit that never finished");
            let _one = db.flushing.lock().await;
            db.freeze(true, None)?;
            db.write_out().await?;
        }
        self.dbs.lock().insert(id.into(), Arc::downgrade(&db));
        db.want_flush();
        Ok(Db(db))
    }

    pub fn stats(&self) -> StoreStats {
        StoreStats { cache: self.cache.stats(), open_databases: self.dbs.lock().len(), unflushed_bytes: self.unflushed.load(Relaxed) }
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    pub(crate) fn spill_file(&self) -> Option<std::path::PathBuf> {
        let n = self.spill_files.fetch_add(1, Relaxed);
        Some(self.options.spill_dir.as_ref()?.join(format!("{n}.kvspill")))
    }

    fn open_dbs(&self) -> Vec<Arc<DbInner>> {
        self.dbs.lock().values().filter_map(Weak::upgrade).collect()
    }

    /// End transactions nobody uses. The task lives only while there are transactions.
    fn reap(self: &Arc<Self>) {
        if self.reaping.swap(true, AcqRel) {
            return;
        }
        let store = Arc::downgrade(self);
        let idle = self.options.tx_idle;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep((idle / 4).clamp(Duration::from_millis(20), Duration::from_secs(30))).await;
                let Some(store) = store.upgrade() else { return };
                let open = |s: &Store| s.open_dbs().iter().flat_map(|d| d.open_txs()).collect::<Vec<_>>();
                let txs = open(&store);
                let since = store.now_ms().saturating_sub(idle.as_millis() as u64);
                txs.iter().for_each(|t| t.end_if_idle(since));
                if txs.is_empty() {
                    store.reaping.store(false, Release);
                    // One may have begun since they were counted.
                    if open(&store).is_empty() || store.reaping.swap(true, AcqRel) {
                        return;
                    }
                }
            }
        });
    }
}

/// An open database. Clones are the same one.
#[derive(Clone)]
pub struct Db(pub(crate) Arc<DbInner>);

pub(crate) struct DbInner {
    id: String,
    pub store: Arc<Store>,
    /// Gone once it's closed.
    tenant: Mutex<Option<Arc<Tenant>>>,
    tree: RwLock<Arc<Tree>>,
    /// Commits happen one after the other: held while one goes to the log and to memory.
    order: Mutex<()>,
    /// The last commit.
    committed: AtomicU64,
    /// The last commit that is in object storage: what plain reads see.
    visible: AtomicU64,
    /// Moments open snapshots read at, and how many do.
    snapshots: Mutex<BTreeMap<u64, usize>>,
    pub locks: Mutex<Locks>,
    pub txs: Mutex<HashMap<TxId, Weak<TxInner>>>,
    next_tx: AtomicU64,
    counters: Mutex<HashMap<u64, Arc<CounterInner>>>,
    /// Counters the log doesn't know the value of.
    dirty: Mutex<Vec<Arc<CounterInner>>>,
    /// One flush at a time.
    flushing: tokio::sync::Mutex<()>,
    flush_running: AtomicBool,
    /// [`Levels::change`] of the manifest that was last stored.
    published: tokio::sync::Mutex<u64>,
    merging: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Tables being merged.
    busy: Mutex<HashSet<u64>>,
    /// Commits that aren't acknowledged before their tables are in the manifest.
    barriers: Mutex<Vec<u64>>,
    passed: Notify,
    is_gone: AtomicBool,
    gone: Mutex<Option<String>>,
    gone_now: Notify,
}

impl Drop for DbInner {
    fn drop(&mut self) {
        let t = self.tree.get_mut();
        let left = t.mem.bytes() + t.frozen.iter().map(|f| f.mem.bytes()).sum::<usize>();
        self.store.unflushed.fetch_sub(left, Relaxed);
        let mut dbs = self.store.dbs.lock();
        // Opened again meanwhile, the name is another's.
        if dbs.get(&self.id).is_some_and(|d| d.strong_count() == 0) {
            dbs.remove(&self.id);
        }
        if dbs.is_empty() {
            dbs.shrink_to_fit();
        }
    }
}

impl Db {
    pub fn begin(&self, options: TxOptions) -> Result<Tx> {
        self.0.check()?;
        let id = self.0.next_tx.fetch_add(1, Relaxed);
        let tx = TxInner::new(self.0.clone(), id, options);
        self.0.txs.lock().insert(id, Arc::downgrade(&tx));
        // It was closed while this began.
        if let Err(e) = self.0.check() {
            self.0.txs.lock().remove(&id);
            return Err(e);
        }
        self.0.store.reap();
        Ok(Tx::new(tx))
    }

    /// The AUTO_INCREMENT counter of `table`.
    pub async fn counter(&self, table: u64) -> Result<Counter> {
        self.0.check()?;
        let have = self.0.counters.lock().get(&table).cloned();
        let c = match have {
            Some(c) => c,
            None => {
                let key: Bytes = [COUNTER, &table.to_be_bytes()].concat().into();
                let next = match self.0.tree().get(&key, NEWEST).await? {
                    Some(Value::Put(b)) => u64::from_be_bytes(b[..].try_into().context("a counter has eight bytes")?),
                    _ => 1,
                };
                let new = Arc::new(CounterInner { key, next: AtomicU64::new(next), dirty: AtomicBool::new(false) });
                self.0.counters.lock().entry(table).or_insert(new).clone()
            }
        };
        Ok(Counter { db: self.0.clone(), c })
    }

    /// How much `range` holds, by the indexes, without reading it: for the planner.
    pub async fn estimate(&self, range: &KeyRange) -> Result<Estimate> {
        self.0.check()?;
        let (rows, bytes) = self.0.tree().estimate(&range.from, &range.to).await?;
        Ok(Estimate { rows, bytes })
    }

    /// Transactions open now: with none, the database may be closed.
    pub fn open_transactions(&self) -> usize {
        self.0.txs.lock().len()
    }

    /// The last commit plain reads see.
    pub fn version(&self) -> Version {
        self.0.visible.load(Acquire)
    }

    /// Resolves once the database can't be used here any more (another node took it over, the
    /// log failed, or it was closed).
    pub async fn gone(&self) {
        let told = self.0.gone_now.notified();
        tokio::pin!(told);
        told.as_mut().enable();
        if self.0.is_gone.load(Acquire) {
            return;
        }
        let Ok(tenant) = self.0.tenant() else { return };
        tokio::select! {
            _ = told => {}
            _ = tenant.fenced() => {
                self.0.fail("another node took it over");
            }
        }
    }

    /// Write what is in memory to tables, and shorten the log.
    pub async fn flush(&self) -> Result<()> {
        self.0.check()?;
        self.0.flush().await
    }

    /// Flush and forget it: nothing of it stays in memory. [`Error::Busy`] while transactions
    /// are open.
    pub async fn close(&self) -> Result<()> {
        let db = &self.0;
        db.check()?;
        {
            let txs = db.txs.lock();
            if !txs.is_empty() {
                return Err(Error::Busy(txs.len()));
            }
            debug_assert!(db.locks.lock().is_empty(), "locks outlived their transactions");
            // From here on nothing begins.
            db.is_gone.store(true, Release);
            *db.gone.lock() = Some("it was closed".into());
        }
        let merge = db.merging.lock().take();
        if let Some(m) = merge {
            m.abort();
            let _ = m.await;
        }
        let done = async {
            // The next wake-up replays a little from the manifest, which has it: no write now, and
            // one flush for many wake-ups.
            if !db.rests().await? {
                db.flush().await?;
            }
            let mut tenant = db.tenant.lock().take().ok_or_else(|| db.gone_error())?;
            // Somebody may still be hearing about the last commit.
            let tenant = loop {
                match Arc::try_unwrap(tenant) {
                    Ok(t) => break t,
                    Err(t) => tenant = t,
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            Ok(tenant.close().await?)
        }
        .await;
        db.fail("it was closed");
        self.0.store.dbs.lock().remove(&db.id);
        done
    }
}

impl DbInner {
    pub fn check(&self) -> Result<()> {
        if self.is_gone.load(Acquire) { Err(self.gone_error()) } else { Ok(()) }
    }

    pub fn gone_error(&self) -> Error {
        Error::Gone(self.gone.lock().clone().unwrap_or_else(|| "it is being closed".into()))
    }

    /// The database can't go on here.
    pub fn fail(&self, why: &str) -> Error {
        self.gone.lock().get_or_insert_with(|| why.into());
        self.is_gone.store(true, Release);
        self.locks.lock().fail();
        self.passed.notify_waiters();
        self.gone_now.notify_waiters();
        self.gone_error()
    }

    fn tenant(&self) -> Result<Arc<Tenant>> {
        self.tenant.lock().clone().ok_or_else(|| self.gone_error())
    }

    pub fn tree(&self) -> Arc<Tree> {
        self.tree.read().clone()
    }

    fn change_tree(&self, change: impl FnOnce(&mut Tree)) {
        let mut t = self.tree.write();
        change(Arc::make_mut(&mut t));
    }

    pub fn committed(&self) -> u64 {
        self.committed.load(Acquire)
    }

    pub fn visible(&self) -> u64 {
        self.visible.load(Acquire)
    }

    fn open_txs(&self) -> Vec<Arc<TxInner>> {
        self.txs.lock().values().filter_map(Weak::upgrade).collect()
    }

    pub fn tx(&self, id: TxId) -> Option<Arc<TxInner>> {
        self.txs.lock().get(&id)?.upgrade()
    }

    /// What a plain read that begins now sees; nothing it needs goes until it's dropped.
    pub fn snapshot(self: &Arc<Self>) -> Arc<Snapshot> {
        let mut s = self.snapshots.lock();
        let version = self.visible();
        *s.entry(version).or_default() += 1;
        Arc::new(Snapshot { db: self.clone(), version })
    }

    pub fn end_snapshot(&self, version: u64) {
        let mut s = self.snapshots.lock();
        if let Some(n) = s.get_mut(&version) {
            *n -= 1;
            if *n == 0 {
                s.remove(&version);
            }
        }
    }

    /// The moments a merge has to keep, newest first.
    fn moments(&self) -> Vec<u64> {
        let s = self.snapshots.lock();
        let now = self.visible();
        std::iter::once(now).chain(s.keys().rev().copied().filter(|v| *v < now)).collect()
    }

    /// Wait while the node or this database is behind with writing.
    pub async fn ready(self: &Arc<Self>) -> Result<()> {
        let t = self.tree();
        let behind = t.frozen.iter().map(|f| f.mem.bytes()).sum::<usize>() + t.mem.bytes();
        if behind > self.store.options.memtable_bytes * 4 {
            self.flush().await?;
        }
        self.tenant()?.ready().await.map_err(|e| self.fail(&e.to_string()))
    }

    /// Commit `body` (an encoded [`Commit`]), whose rows and drops are `rows` and `drops`: it is in
    /// the log's queue and in memory when this returns, and stored after [`DbInner::stored`].
    pub fn append(self: &Arc<Self>, body: &[u8], rows: Vec<(Bytes, Value)>, drops: Vec<(Bytes, Bytes)>) -> Result<u64> {
        let order = self.order.lock();
        let lsn = self.append_in_order(body, rows, drops)?;
        drop(order);
        self.want_flush();
        Ok(lsn)
    }

    /// With `order` held.
    fn append_in_order(&self, body: &[u8], rows: Vec<(Bytes, Value)>, drops: Vec<(Bytes, Bytes)>) -> Result<u64> {
        let tenant = self.tenant()?;
        let counters: Vec<(Bytes, Value)> = std::mem::take(&mut *self.dirty.lock()).iter().map(|c| c.saved()).collect();
        let mut more = Vec::new();
        for (k, v) in &counters {
            more.push(v.kind());
            put_bytes(&mut more, k);
            put_bytes(&mut more, &v.payload());
        }
        let lsn = tenant.append(&[body, &more]).map_err(|e| self.fail(&e.to_string()))?;
        self.apply(lsn, rows.into_iter().chain(counters), drops);
        self.committed.store(lsn, Release);
        Ok(lsn)
    }

    fn apply(&self, lsn: u64, rows: impl Iterator<Item = (Bytes, Value)>, drops: Vec<(Bytes, Bytes)>) {
        let mem = self.tree.read().mem.clone();
        let before = mem.bytes();
        for (k, v) in rows {
            mem.insert(k, lsn, v);
        }
        self.store.unflushed.fetch_add(mem.bytes() - before, Relaxed);
        if !drops.is_empty() {
            self.change_tree(|t| Arc::make_mut(&mut t.drops).extend(drops.into_iter().map(|(from, to)| Dropped { from, to, version: lsn })));
        }
    }

    /// Returns once commit `lsn` is in object storage, and plain reads see it.
    pub async fn stored(self: &Arc<Self>, lsn: u64) -> Result<()> {
        /// Whoever committed may be gone; the commit isn't, and has to become visible.
        struct Ack(Option<(Arc<DbInner>, u64)>);
        impl Drop for Ack {
            fn drop(&mut self) {
                if let (Some((db, lsn)), Ok(rt)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
                    rt.spawn(async move { db.stored_here(lsn).await.map(drop) });
                }
            }
        }
        let mut ack = Ack(Some((self.clone(), lsn)));
        let r = self.stored_here(lsn).await;
        ack.0 = None;
        r
    }

    async fn stored_here(&self, lsn: u64) -> Result<()> {
        self.tenant()?.durable(lsn).await.map_err(|e| self.fail(&e.to_string()))?;
        loop {
            let passed = self.passed.notified();
            tokio::pin!(passed);
            passed.as_mut().enable();
            if !self.barriers.lock().iter().any(|b| *b <= lsn) {
                break;
            }
            // (Closing sets it too, but only without transactions.)
            self.check()?;
            passed.await;
        }
        self.visible.fetch_max(lsn, AcqRel);
        Ok(())
    }

    /// Commit a transaction whose rows are in `tables`, in object storage already, but nowhere
    /// named: until the manifest has them they could be collected as garbage. So this commit, and
    /// those after it, are acknowledged only when the manifest is written.
    pub async fn commit_tables(self: &Arc<Self>, tables: Vec<Arc<Table>>, rows: Vec<(Bytes, Value)>, drops: Vec<(Bytes, Bytes)>) -> Result<u64> {
        let _one = self.flushing.lock().await;
        let c = Commit { rows, drops, tables: tables.iter().map(|t| t.meta.clone()).collect() };
        let body = c.encode()?;
        let lsn = {
            let _order = self.order.lock();
            let lsn = self.append_in_order(&body, c.rows, c.drops)?;
            self.barriers.lock().push(lsn);
            let run = tables.iter().map(|t| self.table_at(t.meta.clone(), lsn)).collect::<Vec<_>>();
            self.freeze_in_order(true, Some(Arc::new(run)));
            lsn
        };
        if let Err(e) = self.write_out().await {
            return Err(self.fail(&format!("a large commit's tables: {e}")));
        }
        self.barriers.lock().retain(|b| *b != lsn);
        self.visible.fetch_max(lsn, AcqRel);
        self.passed.notify_waiters();
        self.want_merge();
        Ok(lsn)
    }

    fn table_at(&self, mut meta: TableRef, version: u64) -> Arc<Table> {
        meta.version = Some(version);
        meta.versions = (version, version);
        Table::new(&self.store.cache, meta, None)
    }

    /// False: the commit was never acknowledged, and can't be had.
    async fn replay(self: &Arc<Self>, lsn: u64, frame: &Bytes) -> Result<bool> {
        let c = Commit::decode(frame)?;
        for t in c.tables.iter().filter(|t| !t.object.is_empty()) {
            if !self.store.cache.objects().exists(&t.object).await? {
                return Ok(false);
            }
        }
        self.apply(lsn, c.rows.into_iter(), c.drops);
        self.committed.store(lsn, Release);
        if !c.tables.is_empty() {
            // Into the manifest before anyone hears of it.
            let run = c.tables.into_iter().map(|t| self.table_at(t, lsn)).collect::<Vec<_>>();
            let _one = self.flushing.lock().await;
            self.freeze(true, Some(Arc::new(run)))?;
            self.write_out().await?;
        }
        Ok(true)
    }

    fn freeze(&self, even_empty: bool, tables: Option<Run>) -> Result<()> {
        let _order = self.order.lock();
        // Counters nobody committed since.
        if !self.dirty.lock().is_empty() {
            self.append_in_order(&[], Vec::new(), Vec::new())?;
        }
        self.freeze_in_order(even_empty, tables);
        Ok(())
    }

    /// The memtable takes no more: a new one does.
    fn freeze_in_order(&self, even_empty: bool, tables: Option<Run>) {
        self.change_tree(|t| {
            let covered = self.committed();
            if even_empty || covered > t.frozen.first().map_or(t.levels.covered, |f| f.covered) {
                t.frozen.insert(0, Arc::new(Frozen { mem: std::mem::take(&mut t.mem), covered, tables }));
            }
        });
    }

    pub async fn flush(self: &Arc<Self>) -> Result<()> {
        let _one = self.flushing.lock().await;
        self.freeze(false, None)?;
        self.write_out().await?;
        self.want_merge();
        Ok(())
    }

    /// Write frozen memtables to tables, oldest first, and the manifest. With `flushing` held.
    async fn write_out(&self) -> Result<()> {
        loop {
            let tree = self.tree();
            let Some(f) = tree.frozen.last() else { break };
            // Small runs that came just before go along: they are in the manifest, in memory.
            let small: Vec<Run> = {
                let busy = self.busy.lock();
                let goes = |r: &&Run| r.iter().all(|t| t.is_inline() && !busy.contains(&t.id));
                tree.levels.level0.iter().take_while(goes).cloned().collect()
            };
            let last = small.len() == tree.levels.level0.len() && tree.levels.deep.iter().all(|r| r.is_empty());
            let tenant = self.tenant()?;
            let run = if f.mem.is_empty() {
                Vec::new()
            } else {
                let keep = Keep { snapshots: self.moments(), drops: tree.drops.to_vec(), bottom: last };
                let heads = std::iter::once(Head::whole_mem(&f.mem)).chain(small.iter().cloned().map(Head::whole_run)).collect();
                write(heads, Some(&keep), &self.out(&tenant, small.iter().flat_map(|r| r.iter()), HashSet::new())).await?
            };
            let merged = if f.mem.is_empty() { HashSet::new() } else { small.iter().flat_map(|r| r.iter()).map(|t| t.id).collect() };
            let oldest = self.oldest();
            self.change_tree(|t| {
                t.frozen.pop();
                let drops = t.drops.iter().filter(|d| d.version <= f.covered).cloned().collect();
                Self::change_levels(t, oldest, |l| {
                    l.remove(&merged);
                    l.level0.splice(0..0, f.tables.iter().cloned().chain((!run.is_empty()).then(|| Arc::new(run))));
                    l.covered = f.covered;
                    l.drops = drops;
                });
            });
            self.store.unflushed.fetch_sub(f.mem.bytes(), Relaxed);
        }
        self.publish().await
    }

    fn change_levels(t: &mut Tree, oldest: u64, change: impl FnOnce(&mut Levels)) {
        let mut l = Levels::clone(&t.levels);
        change(&mut l);
        l.tidy(oldest);
        l.change += 1;
        let later = t.drops.iter().filter(|d| d.version > l.covered);
        t.drops = Arc::new(l.drops.iter().chain(later).cloned().collect());
        t.levels = Arc::new(l);
    }

    fn oldest(&self) -> u64 {
        *self.moments().last().expect("there is always now")
    }

    fn out<'a>(&'a self, tenant: &'a Tenant, input: impl Iterator<Item = &'a Arc<Table>>, sparse: HashSet<String>) -> Out<'a> {
        Out { cache: &self.store.cache, tenant, options: &self.store.options, sparse, sizes: large_sizes(input), unversioned: false }
    }

    /// A transaction's own changes as tables, without a version yet.
    pub async fn write_unversioned(&self, heads: Vec<Head>) -> Result<Vec<Arc<Table>>> {
        let tenant = self.tenant()?;
        Ok(write(heads, None, &Out { unversioned: true, ..self.out(&tenant, std::iter::empty(), HashSet::new()) }).await?)
    }

    /// Store the manifest, unless it has everything already.
    async fn publish(&self) -> Result<()> {
        let mut done = self.published.lock().await;
        let levels = self.tree().levels.clone();
        if levels.change <= *done {
            return Ok(());
        }
        self.tenant()?.advance(levels.state()?).await.map_err(|e| self.fail(&e.to_string()))?;
        *done = levels.change;
        Ok(())
    }

    /// Whether everything is in the stored manifest, and little enough of it is still to be flushed.
    async fn rests(&self) -> Result<bool> {
        let tenant = self.tenant()?;
        tenant.durable(self.committed.load(Acquire)).await.map_err(|e| self.fail(&e.to_string()))?;
        Ok(tenant.rests() && tenant.backlog().0 <= ASLEEP && self.tree().levels.change <= *self.published.lock().await)
    }

    /// Flush in the background if it's time to.
    fn want_flush(self: &Arc<Self>) {
        let o = &self.store.options;
        let full = |db: &Self| db.tree.read().mem.bytes() >= o.memtable_bytes;
        let long_log = |db: &Self| db.tenant().is_ok_and(|t| t.backlog().1 >= BACKLOG_PIECES);
        if full(self) || long_log(self) {
            self.flush_in_background();
        } else if self.store.unflushed.load(Relaxed) > o.memtables_bytes {
            let dbs = self.store.open_dbs();
            if let Some(db) = dbs.iter().max_by_key(|d| d.tree.read().mem.bytes()) {
                db.flush_in_background();
            }
        }
    }

    fn flush_in_background(self: &Arc<Self>) {
        if self.flush_running.swap(true, AcqRel) {
            return;
        }
        let db = self.clone();
        tokio::spawn(async move {
            if let Err(e) = db.flush().await
                && !db.is_gone.load(Acquire)
            {
                // The next commit tries again, and waits for it once too much is behind.
                tracing::warn!(id = db.id, error = %e, "couldn't write a database's memory out");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            db.flush_running.store(false, Release);
        });
    }

    /// Merge tables in the background while there is something to merge.
    fn want_merge(self: &Arc<Self>) {
        let mut m = self.merging.lock();
        if self.is_gone.load(Acquire) || m.as_ref().is_some_and(|m| !m.is_finished()) || self.tree().levels.pick(self.oldest(), self.store.options.table_bytes).is_none() {
            return;
        }
        let db = self.clone();
        *m = Some(tokio::spawn(async move {
            while let Some(job) = db.tree().levels.pick(db.oldest(), db.store.options.table_bytes) {
                let Ok(_turn) = db.store.merging.acquire().await else { return };
                if let Err(e) = db.merge(job).await {
                    db.busy.lock().clear();
                    if !db.is_gone.load(Acquire) {
                        // The next flush tries again.
                        tracing::warn!(id = db.id, error = %e, "couldn't merge a database's tables");
                    }
                    return;
                }
            }
        }));
    }

    async fn merge(&self, job: Job) -> Result<()> {
        let input: Vec<&Arc<Table>> = job.above.iter().flat_map(|r| r.iter()).chain(&job.under).collect();
        let ids: HashSet<u64> = input.iter().map(|t| t.id).collect();
        // Chosen before a flush took one of them along: look again.
        {
            let mut busy = self.busy.lock();
            let levels = self.tree().levels.clone();
            if levels.tables().filter(|t| ids.contains(&t.id)).count() != ids.len() {
                return Ok(());
            }
            busy.extend(&ids);
        }
        let tree = self.tree();
        let made = if job.is_move(&tree.levels.drops) {
            job.above[0].to_vec()
        } else {
            let below = tree.levels.deep.iter().skip(job.level + 1).flat_map(|r| r.iter()).any(|t| t.overlaps(&job.from, &job.to));
            let keep = Keep { snapshots: self.moments(), drops: tree.levels.drops.clone(), bottom: !below };
            let heads = job.above.iter().cloned().chain((!job.under.is_empty()).then(|| Arc::new(job.under.clone()))).map(Head::whole_run).collect();
            let tenant = self.tenant()?;
            write(heads, Some(&keep), &self.out(&tenant, input.iter().copied(), tree.levels.sparse())).await?
        };
        let oldest = self.oldest();
        self.change_tree(|t| {
            Self::change_levels(t, oldest, |l| {
                l.remove(&ids);
                l.insert(job.level, made);
            });
        });
        self.busy.lock().clear();
        self.publish().await
    }
}

struct CounterInner {
    key: Bytes,
    next: AtomicU64,
    dirty: AtomicBool,
}

impl CounterInner {
    fn saved(&self) -> (Bytes, Value) {
        // First: a change from here on makes it dirty again.
        self.dirty.store(false, SeqCst);
        (self.key.clone(), Value::Put(self.next.load(SeqCst).to_be_bytes().to_vec().into()))
    }
}

/// An AUTO_INCREMENT counter as MySQL 8 keeps them: never rolled back, kept over a restart.
/// Values are handed out at once and without a lock (`innodb_autoinc_lock_mode` 2). A crash forgets
/// only values no commit came after.
#[derive(Clone)]
pub struct Counter {
    db: Arc<DbInner>,
    c: Arc<CounterInner>,
}

impl Counter {
    /// The next value (what SHOW CREATE TABLE prints): at least 1.
    pub fn next(&self) -> u64 {
        self.c.next.load(SeqCst)
    }

    /// Take `n` values, `increment` apart, each `offset` plus a multiple of `increment`
    /// (`auto_increment_increment` and `_offset`). Returns the first. `None` if the last would
    /// be over `max`, the column's largest value; then nothing is taken.
    pub fn take(&self, n: u64, increment: u64, offset: u64, max: u64) -> Option<u64> {
        let step = increment.max(1);
        // MySQL ignores an offset over the increment.
        let offset = if offset > step { 0 } else { offset };
        let first = |next: u64| if next <= offset { Some(offset.max(1)) } else { (next - offset).div_ceil(step).checked_mul(step)?.checked_add(offset) };
        let took = self.c.next.try_update(SeqCst, SeqCst, |next| {
            let last = first(next)?.checked_add(n.checked_sub(1)?.checked_mul(step)?)?;
            // As MySQL shows it: the next value of the same series.
            (last <= max).then(|| last.saturating_add(step))
        });
        let before = took.ok()?;
        self.changed();
        first(before)
    }

    /// A row was written with this value by hand: later ones come after it.
    pub fn at_least(&self, used: u64) {
        let next = used.saturating_add(1);
        if self.c.next.fetch_max(next, SeqCst) < next {
            self.changed();
        }
    }

    /// `ALTER TABLE … AUTO_INCREMENT = n`: the caller checked it's over the largest in use.
    pub fn set(&self, next: u64) {
        self.c.next.store(next.max(1), SeqCst);
        self.changed();
    }

    fn changed(&self) {
        if !self.c.dirty.swap(true, SeqCst) {
            self.db.dirty.lock().push(self.c.clone());
        }
    }
}
