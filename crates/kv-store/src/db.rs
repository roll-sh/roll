//! The node's store, and an open database: commits, flushes, compaction, opening and closing.

use crate::cache::{Cache, CacheStats};
use crate::codec::{Value, put_bytes};
use crate::locks::{Locks, TxId};
use crate::freeing::Freeing;
use crate::merge::{Dropped, Head, NEWEST, Run};
use crate::room::Room;
use crate::table::{Table, TableRef};
use crate::tree::*;
use crate::tx::{Snapshot, Tx, TxInner};
use crate::work::Work;
use crate::writes::OwnDrop;
use crate::*;
use anyhow::Context;
use budget::{Budget, Hold, Who};
use futures::{FutureExt, StreamExt};
use hashbrown::{HashMap, HashSet};
use parking_lot::{Mutex, RwLock};
use std::collections::BTreeMap;
use std::sync::{OnceLock, Weak};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering::*};
use tenant_log::{Log, Opened, State, Tenant, apart};
use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;

/// Pieces of the log a wake-up would have to fetch, after which a database is written out ([`tenant_log::apart`]: or a few less).
const BACKLOG_PIECES: usize = 512;
/// A database closes without a flush while its log holds no more bytes than this.
const ASLEEP: u64 = 64 << 10;
/// How long a database that closes waits for memory to write its last commits out. Without it they stay frames of
/// the log, which the close keeps for the tenant, beyond 32 KiB in objects of its own (4 MiB each, about). The
/// next wake reads those too, once: more than [`ASLEEP`] of them doesn't rest, so that wake's close writes the
/// tables, also if it only read. From then on a wake that only reads writes nothing again.
const LAST_TURN: Duration = Duration::from_secs(2);
/// What a merge for drops has to end before its database closes.
const LAST_MERGE: Duration = Duration::from_secs(3);
/// A merge that takes longer lets the next one begin: its upload may hang, for the three minutes that
/// the storage client waits.
const MERGE_TURN: Duration = Duration::from_secs(30);
/// Merges under way for each turn, those that take long included. Each may hold a table in memory.
const MERGES_A_TURN: usize = 4;
/// Tables whose indexes are fetched while a database opens.
const PREFETCH: usize = 64;
/// Keys of the store's own: AUTO_INCREMENT counters.
pub(crate) const COUNTER: &[u8] = b"\0c";

/// The node's store: its caches and limits. One a process; the spill and cache directories are
/// its alone.
pub struct Store {
    pub(crate) log: Arc<Log>,
    pub(crate) cache: Arc<Cache>,
    pub(crate) options: StoreOptions,
    dbs: Mutex<HashMap<String, Weak<DbInner>>>,
    /// Merges at a time, and with those that take long.
    merging: Semaphore,
    all_merges: Semaphore,
    pub work: Work,
    /// Merges that make room for who has none.
    freeing: Freeing,
    /// Commits that aren't in tables yet, of all databases.
    pub unflushed: Arc<Budget>,
    /// Who needs somebody's written out.
    pub short: Mutex<crate::unflushed::Short>,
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
    /// Changes of open transactions on local disk.
    pub spilled_bytes: u64,
    /// What was written anew to make room in full databases, since the process began.
    pub freeing_bytes: u64,
}

/// What became of what was deleted in a database that may not grow ([`Db::may_grow`]), for who is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deleted {
    /// There is nothing that would make room.
    Nothing,
    /// It makes room soon, by itself.
    Comes,
    /// Too little for that so far: under a fiftieth of what it lies among.
    Little,
    /// A transaction reads from before the deletion.
    Read,
    /// It's another database's, of which this one is a branch: it never counted here.
    Shared,
    /// So much was deleted and written again that it has to wait, for an hour or longer.
    Later,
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
            cache: Cache::new(log.objects().clone(), options.cache_bytes, options.disk_cache.clone(), options.spill_dir.clone())?,
            log,
            merging: Semaphore::new(options.merges.max(1)),
            all_merges: Semaphore::new(options.merges.max(1) * MERGES_A_TURN),
            work: Work::new(&options),
            freeing: Freeing::new(options.freeing_bytes),
            unflushed: crate::unflushed::budget(&options),
            short: Mutex::default(),
            options,
            dbs: Mutex::default(),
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
        self.open_claiming(id, false).await
    }

    /// The same. `claim`: whoever had it may still have it open ([`tenant_log::Log::open_claiming`]).
    pub async fn open_claiming(self: &Arc<Self>, id: &str, claim: bool) -> Result<Db> {
        let mut early = None;
        let Opened { tenant, state, mut replay } = self
            .log
            .open_claiming(id, claim, |s| {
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
            tree: RwLock::new(Arc::new(Tree { mem: Arc::default(), frozen: Vec::new(), drops: Arc::new(levels.drops.clone()), levels: Arc::new(levels), claimed: Arc::default() })),
            order: Mutex::default(),
            committed: AtomicU64::new(state.covered),
            visible: AtomicU64::new(state.covered),
            snapshots: Mutex::default(),
            locks: Mutex::new(Locks::new(self.options.lock_bytes)),
            txs: Mutex::default(),
            next_tx: AtomicU64::new(1),
            counters: Mutex::default(),
            dirty: Mutex::default(),
            flushing: tokio::sync::Mutex::default(),
            flush_running: AtomicBool::new(false),
            flush_again: AtomicBool::new(false),
            published: tokio::sync::Mutex::new(0),
            merging: Mutex::default(),
            ahead: Mutex::default(),
            #[cfg(debug_assertions)]
            names: Mutex::new(Names { covered: state.covered, named: state.refs.iter().cloned().collect(), gone: HashSet::new() }),
            is_gone: AtomicBool::new(false),
            stored: Mutex::default(),
            gone: Mutex::default(),
            gone_now: Notify::new(),
            meter: OnceLock::new(),
            room: OnceLock::new(),
            owner: OnceLock::new(),
            most: AtomicU64::new(u64::MAX),
            until: AtomicI64::new(0),
            is_full: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            frees: AtomicBool::new(false),
            waits: Mutex::default(),
            freeing: AtomicU8::new(0),
        });
        // As much as an owner that died may leave, and a commit: who takes over from one waits for no table.
        let in_memory = self.unflushed.share().database + self.options.tx_memory;
        let mut wrote = false;
        while let Some(frame) = replay.next().await {
            let frame = frame?;
            let c = Commit::decode(&frame.payload)?;
            {
                let _order = db.order.lock();
                db.apply(frame.lsn, c.rows.into_iter(), c.drops, db.no_room());
                db.committed.store(frame.lsn, Release);
                if !c.tables.is_empty() {
                    db.ahead.lock().push((frame.lsn, named(&c.tables)));
                    db.add_tables(frame.lsn, c.tables);
                }
            }
            // One that goes back to an earlier moment may have a lot to replay, and only so much of it is in memory.
            if db.unflushed() > in_memory {
                db.visible.store(db.committed(), Release);
                db.freeze_in_order(None);
                db.write_out(None).await?;
                wrote = true;
            }
        }
        db.visible.store(db.committed.load(Acquire), Release);
        if wrote {
            // Not before: what a commit wrote ahead is only known once that is replayed, and a state without its names would let go of
            // it. If this dies first, the next open finds all as it was.
            db.publish(false).await?;
        }
        self.dbs.lock().insert(id.into(), Arc::downgrade(&db));
        db.want_flush();
        if wrote {
            // Nobody else starts one before something is written, and all that was written here lies in level 0.
            db.want_merge();
        }
        db.carry_out_drops();
        Ok(Db(db))
    }

    pub fn stats(&self) -> StoreStats {
        StoreStats { cache: self.cache.stats(), open_databases: self.dbs.lock().len(), unflushed_bytes: self.unflushed.held(), spilled_bytes: self.cache.spilled.load(Relaxed), freeing_bytes: self.freeing.all() }
    }

    pub(crate) fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// A new file for a transaction: its number and path.
    pub(crate) fn spill_file(&self) -> Option<(u64, std::path::PathBuf)> {
        let n = self.spill_files.fetch_add(1, Relaxed);
        Some((n, self.cache.spill_file(n)?))
    }

    /// `db` is no more. Opened again meanwhile, the name is another's.
    fn unlist(&self, db: &DbInner) {
        let mut dbs = self.dbs.lock();
        if dbs.get(&db.id).is_some_and(|d| std::ptr::eq(d.as_ptr(), db)) {
            dbs.remove(&db.id);
        }
        if dbs.is_empty() {
            dbs.shrink_to_fit();
        }
    }

    /// Write out those that hold most, of the databases that aren't at it already: one of each of these owners, and as many as
    /// have `bytes` together.
    pub fn flush_largest(&self, owners: &HashSet<Arc<str>>, bytes: usize) {
        let mut idle: Vec<_> = self.open_dbs().into_iter().map(|d| (d.unflushed(), d)).filter(|(n, d)| *n > 0 && !d.flush_running.load(Acquire) && !d.is_gone.load(Acquire)).collect();
        idle.sort_unstable_by_key(|(n, _)| std::cmp::Reverse(*n));
        let (mut served, mut had) = (HashSet::new(), 0);
        for (n, d) in idle {
            let owner = d.whose().owner;
            if had < bytes || owners.contains(&owner) && !served.contains(&owner) {
                had += n;
                served.insert(owner);
                d.flush_in_background();
            }
        }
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

/// What stays until a commit is over ([`crate::Tx::commit_holding`]).
pub type Held = Box<dyn Send>;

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
    /// The last commit that is in object storage: what plain reads see at least.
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
    /// Somebody asked for another one since it began.
    flush_again: AtomicBool,
    /// [`Levels::change`] of the manifest that was last stored.
    published: tokio::sync::Mutex<u64>,
    merging: Mutex<Merging>,
    /// The objects that commits after [`Levels::covered`] name ([`DbInner::commit_tables`]), and
    /// those commits; [`NEWEST`] for one that is about to be.
    ahead: Mutex<Vec<(u64, Vec<String>)>>,
    #[cfg(debug_assertions)]
    names: Mutex<Names>,
    is_gone: AtomicBool,
    /// [`Db::stored_bytes`].
    stored: Mutex<Option<(u64, u64)>>,
    gone: Mutex<Option<String>>,
    gone_now: Notify,
    meter: OnceLock<Box<dyn Fn(Used) + Send + Sync>>,
    /// Whose memory its transactions' is.
    pub room: OnceLock<Room>,
    /// [`Db::owned_by`].
    owner: OnceLock<Box<dyn Fn() -> Who + Send + Sync>>,
    /// The size that it may have ([`Db::may_grow`]).
    most: AtomicU64,
    /// So many bytes may be written before anybody looks again how large it is: that goes through all of its tables.
    until: AtomicI64,
    /// Somebody was refused, or is from the start.
    is_full: AtomicBool,
    /// Somebody was, since it was opened.
    refused: AtomicBool,
    /// The task that merges is to do what makes room, too, and does one of those.
    frees: AtomicBool,
    /// Where it stood ([`DbInner::drops_now`]) when nothing was to be done about its drops for now.
    waits: Mutex<Option<(u64, u64)>>,
    /// The task that sees to that: 0 if there is none, 1 while it's at work, 2 if it's to look again.
    freeing: AtomicU8,
}


/// What [`DbInner::state`] makes.
struct Next {
    state: State,
    change: u64,
    /// With names for commits after it.
    ahead: bool,
}

/// What the states of an open database name, for [`DbInner::agrees`].
#[cfg(debug_assertions)]
#[derive(Default)]
struct Names {
    covered: u64,
    /// By the last one, whether or not its answer was heard.
    named: HashSet<String>,
    /// By one before that, and not any more.
    gone: HashSet<String>,
}

/// The task that merges tables, while there is one.
#[derive(Default)]
struct Merging {
    task: Option<tokio::task::JoinHandle<()>>,
    running: bool,
    /// Something changed since the task last looked for work.
    again: bool,
}

impl DbInner {
    /// Whether `bytes` more, which a transaction has among its changes already, don't make it larger than it may be. What open
    /// transactions have changed counts as if it was stored. One that isn't `held` to it is never refused, but what it writes is
    /// gone from what is left. Not to be asked with any of their states locked, nor `order`.
    pub(crate) fn has_room(self: &Arc<Self>, bytes: u64, held: bool) -> bool {
        if self.most.load(Relaxed) == u64::MAX || self.until.fetch_sub(bytes as i64, Relaxed) >= bytes as i64 || !held {
            return true;
        }
        // Meanwhile nothing goes from a transaction to the tree, and nobody says anything else.
        let _order = self.order.lock();
        let most = self.most.load(Relaxed);
        // (What others write from here on may count twice until the next look, and never not at all.)
        let was = self.until.load(Relaxed);
        let open: Vec<_> = self.txs.lock().values().filter_map(Weak::upgrade).collect();
        let size = open.iter().map(|t| t.changed_bytes()).fold(self.tree().size(), u64::saturating_add);
        let left = most.checked_sub(size);
        self.until.fetch_add(left.map_or(0, |n| n.min(i64::MAX as u64 / 2) as i64) - was, Relaxed);
        if left.is_none() {
            self.is_full.store(true, Relaxed);
            self.refused.store(true, Relaxed);
            self.want_room();
        }
        left.is_some()
    }

    /// See to it that what was deleted makes room, in the background: `freeing.rs`.
    fn want_room(self: &Arc<Self>) {
        if !self.is_full.load(Relaxed) || self.is_gone.load(Acquire) || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self.freeing.swap(2, SeqCst) == 0 {
            let db = self.clone();
            tokio::spawn(async move {
                loop {
                    db.freeing.store(1, SeqCst);
                    let made = tokio::select! {
                        biased;
                        () = db.closing() => return,
                        made = db.free() => made,
                    };
                    if let Err(e) = made {
                        if db.is_gone.load(Acquire) {
                            return;
                        }
                        tracing::warn!(id = db.id, error = %e, "couldn't make room of what was deleted in a full database");
                    }
                    if db.freeing.compare_exchange(1, 0, SeqCst, SeqCst).is_ok() {
                        return;
                    }
                }
            });
        }
    }

    async fn free(self: &Arc<Self>) -> Result<()> {
        tokio::time::sleep(self.store.options.freeing_after).await;
        let account = self.whose().owner;
        // (All that is worth it, not just what this one needs: its account may be far over, and only hears of it after a while.)
        while self.is_full.load(Relaxed) && !self.nothing_to_free() {
            match self.pick_freeing(&self.tree(), self.oldest()) {
                // (Not if the merge has to wait: small tables would pile up until they are merged as any others, each time anew.)
                Some(Frees::Flush(cost)) if self.store.freeing.may(&account, cost) => {
                    self.store.freeing.writes(&account, self.tree().mems().map(|m| m.row_bytes() as u64).sum());
                    self.flush().await?;
                    continue;
                }
                Some(Frees::Flush(_)) => break,
                _ => {}
            }
            // A merge at a time, and then it's others' turn. What takes long doesn't hold them up either.
            let mut turn = self.store.freeing.turn(&account).await;
            let mut done = std::pin::pin!(self.free_some(&account));
            let goes_on = tokio::select! {
                biased;
                done = &mut done => done?,
                () = tokio::time::sleep(MERGE_TURN) => {
                    turn.step_aside();
                    done.await?
                }
            };
            if !goes_on {
                break;
            }
        }
        Ok(())
    }

    /// One merge that makes room. False: there is none, or the account has had its share.
    async fn free_some(self: &Arc<Self>, account: &Arc<str>) -> Result<bool> {
        let freeing = &self.store.freeing;
        for t in self.uncounted() {
            if !freeing.may(account, t.meta.size) {
                return Ok(false);
            }
            freeing.writes(account, t.meta.size);
            let _room = self.store.work.merge(1, false).await;
            t.count_deletions(self.store.work.window(1)).await?;
        }
        match self.pick_freeing(&self.tree(), self.oldest()) {
            Some(Frees::Flush(_)) => Ok(true),
            Some(Frees::Merge(job)) if freeing.may(account, job.bytes()) => {
                self.frees.store(true, SeqCst);
                self.want_merge();
                // (The task does first what is due by itself.)
                while self.frees.load(SeqCst) && self.merging.lock().running {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // It may have failed, or another one was done that left nothing of this.
                Ok(!self.frees.swap(false, SeqCst))
            }
            _ => Ok(false),
        }
    }

    /// Tables to read for what is deleted in them: once somebody was refused. (Opened again and again it costs nothing.)
    fn uncounted(&self) -> Vec<Arc<Table>> {
        if self.refused.load(Relaxed) { self.tree().uncounted() } else { Vec::new() }
    }

    fn pick_freeing(&self, t: &Tree, oldest: u64) -> Option<Frees> {
        t.pick_freeing(oldest, &|object| tenant_log::is_own(object, &self.id))
    }

    fn nothing_to_free(&self) -> bool {
        !self.tree().has_deletions() && self.uncounted().is_empty()
    }

    pub(crate) fn count(&self, used: Used) {
        if let Some(meter) = self.meter.get()
            && used != Used::default()
        {
            meter(used);
        }
    }
}

impl Drop for DbInner {
    fn drop(&mut self) {
        self.tree.get_mut().mems().for_each(|m| m.let_go());
        self.store.unlist(self);
    }
}

impl Db {
    /// Tell `f` what every transaction did, as it ends. Set once.
    pub fn meter(&self, f: impl Fn(Used) + Send + Sync + 'static) {
        let _ = self.0.meter.set(Box::new(f));
    }

    /// What open transactions keep in memory, their changes and their locks, is held in what `room`
    /// gives, an empty hold each time. Set once, before the first of them.
    pub fn counts_in(&self, room: impl Fn() -> budget::Hold + Send + Sync + 'static) {
        let room: Room = Arc::new(room);
        self.0.locks.lock().room = Some(room.clone());
        let _ = self.0.room.set(room);
    }

    /// Whose commits these are, for the part of the node's memory that they may take until they are in tables. Without it
    /// the database is its own owner. Set once.
    pub fn owned_by(&self, who: impl Fn() -> Who + Send + Sync + 'static) {
        let _ = self.0.owner.set(Box::new(who));
        // What was replayed when it was opened.
        self.0.tree().mems().for_each(|m| m.counts_for(self.0.no_room()));
    }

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
                let key = counter_key(table);
                let next = match self.0.tree().get(&key, NEWEST).await? {
                    Some(Value::Put(b)) => u64::from_be_bytes(b[..].try_into().context("a counter has eight bytes")?),
                    _ => 1,
                };
                let new = Arc::new(CounterInner { key, next: AtomicU64::new(next), dirty: AtomicBool::new(false), dropped: AtomicBool::new(false) });
                self.0.counters.lock().entry(table).or_insert(new).clone()
            }
        };
        Ok(Counter { db: self.0.clone(), c })
    }

    /// How much `range` holds, by the indexes, without reading it: for the planner. What isn't written out yet is counted,
    /// up to an amount that takes some milliseconds and makes a good guess of the rest.
    pub async fn estimate(&self, range: &KeyRange) -> Result<Estimate> {
        self.estimate_within(range, 100_000).await
    }

    /// The same for one who asks with each statement: of what isn't written out at most `most` entries are looked at.
    pub async fn estimate_within(&self, range: &KeyRange, most: usize) -> Result<Estimate> {
        self.0.check()?;
        let (rows, bytes) = self.0.tree().estimate(&range.from, &range.to, most).await?;
        Ok(Estimate { rows, bytes })
    }

    /// About how many bytes the database has stored now, with what isn't written out yet: from memory, without
    /// a request or a wait. Less than [`Db::stored_bytes`] says after a close, which knows the history too.
    /// Old versions of rows count until a merge drops them, and rows in memory as they are before packing.
    pub fn size_now(&self) -> u64 {
        self.0.tree().size()
    }

    /// It may get so many bytes larger than it is now; `None`: any. That holds for transactions that say so ([`crate::Tx::grows`]),
    /// from their next change on, and until this is said again.
    pub fn may_grow(&self, by: Option<u64>) {
        let _order = self.0.order.lock();
        self.0.most.store(by.map_or(u64::MAX, |n| self.size_now().saturating_add(n).min(u64::MAX - 1)), Relaxed);
        self.0.until.store(0, Relaxed);
        self.0.is_full.store(by == Some(0), Relaxed);
        drop(_order);
        // (Opened on another node, or after somebody's snapshot ended, there may be something to free that nobody has asked for.)
        self.0.want_room();
    }

    /// Somebody was refused before they wrote anything, as it's known that nothing is left ([`Db::may_grow`]).
    pub fn has_refused(&self) {
        self.0.refused.store(true, Relaxed);
        self.0.want_room();
    }

    /// It's full, and being made smaller by what was deleted in it. That ends when it's closed.
    pub fn makes_room(&self) -> bool {
        self.0.is_full.load(Relaxed) && (self.deleted() == Deleted::Comes || !self.0.uncounted().is_empty())
    }

    /// What was deleted in it and doesn't make room yet. It looks at every table's record: for an error, not for each statement.
    pub fn deleted(&self) -> Deleted {
        let (db, t) = (&self.0, self.0.tree());
        if db.nothing_to_free() {
            return Deleted::Nothing;
        }
        // (What is being merged isn't to be picked again.)
        if db.frees.load(SeqCst) {
            return Deleted::Comes;
        }
        let bytes = match db.pick_freeing(&t, db.oldest()) {
            Some(Frees::Merge(job)) => job.bytes(),
            Some(Frees::Flush(cost)) => cost,
            // (Just opened: in a moment it's known.)
            None if !t.has_deletions() => return Deleted::Nothing,
            None if db.pick_freeing(&t, u64::MAX).is_some() => return Deleted::Read,
            None if t.pick_freeing(u64::MAX, &|_| true).is_some() => return Deleted::Shared,
            None => return Deleted::Little,
        };
        if db.store.freeing.may(&db.whose().owner, bytes) { Deleted::Comes } else { Deleted::Later }
    }

    /// What it needs of its own making by now, with so much history, though it's open ([`Tenant::stores_now`]).
    pub fn own_now(&self, history: Duration) -> Option<u64> {
        let tenant = self.0.tenant.lock().clone()?;
        tenant.stores_now(history)
    }

    /// How far back it is to go at most: what [`Db::stored_bytes`] counts ([`Tenant::keeps`]).
    pub fn keeps(&self, history: Duration) {
        if let Some(t) = self.0.tenant.lock().as_ref() {
            t.keeps(history);
        }
    }

    /// Bytes of its commits that aren't in tables yet: what [`Db::close`] writes out.
    pub fn unflushed(&self) -> usize {
        self.0.unflushed()
    }

    /// How many tables are in each level, level 0 first: for tests that need a certain shape. None while tables are merged, which begins
    /// before a flush that gives cause for it returns.
    #[doc(hidden)]
    pub fn shape(&self) -> Option<Vec<usize>> {
        let merging = self.0.merging.lock();
        let l = &self.0.tree().levels;
        (!merging.running).then(|| std::iter::once(l.level0.iter().map(|r| r.len()).sum()).chain(l.deep.iter().map(|r| r.len())).collect())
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
    /// log failed, or it is being closed).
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

    /// Bytes in object storage once it was closed: of its own making, and all it needs, history
    /// included ([`tenant_log::Log::stored_bytes`], without asking).
    pub fn stored_bytes(&self) -> Option<(u64, u64)> {
        *self.0.stored.lock()
    }

    /// Flush and forget it: nothing of it stays in memory. [`Error::Busy`] while transactions
    /// are open.
    pub async fn close(&self) -> Result<()> {
        let db = &self.0;
        db.check()?;
        // A database may never be in use for as long as a merge takes. The one that makes room of what was
        // dropped is a few tables, and has a moment to end.
        let until = Instant::now() + LAST_MERGE;
        while matches!(db.drops_due(), Due::Merge) && db.merging.lock().running && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // A large one that nobody waited for may be about to commit yet, or to let go of its locks.
        while db.open_txs().iter().any(|t| t.is_ending()) && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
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
        // They have the tenant, which is needed whole.
        db.gone_now.notify_waiters();
        let merge = db.merging.lock().task.take();
        if let Some(m) = merge {
            m.abort();
            let _ = m.await;
        }
        let done = async {
            // The next wake-up replays a little from the manifest, which has it: no write now, and
            // one flush for many wake-ups.
            if !db.rests().await? {
                let _one = db.flushing.lock().await;
                db.freeze()?;
                // Others may be waiting for this database on another node: they don't wait for strangers' uploads too.
                db.write_out(Some(LAST_TURN)).await?;
                db.sweep();
            }
            // The manifest is written once, with the state and without the log.
            // (As in `publish`: first the turn, and then what there is. A flush may be storing a newer one, and what that
            // let go of may be deleted by now. Without the tenant nobody stores one after this.)
            let published = db.published.lock().await;
            let next = db.state()?;
            // One with names for commits to come has to be kept by the history (`advance_kept`), which a close can't
            // say. Then the state that is stored stays: it has those names too, and the log all that came after it.
            let state = (next.change > *published && !next.ahead).then_some(next.state);
            #[cfg(debug_assertions)]
            db.agrees(state.as_ref());
            let mut tenant = db.tenant.lock().take().ok_or_else(|| db.gone_error())?;
            drop(published);
            // Somebody may still be hearing about the last commit.
            let tenant = loop {
                match Arc::try_unwrap(tenant) {
                    Ok(t) => break t,
                    Err(t) => tenant = t,
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            *db.stored.lock() = Some(tenant.close_with(state).await?);
            Ok(())
        }
        .await;
        db.fail("it was closed");
        db.store.unlist(db);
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

    /// Bytes its transactions have on disk.
    pub fn spilled(&self) -> u64 {
        self.open_txs().iter().map(|t| t.spilled()).sum()
    }

    fn open_txs(&self) -> Vec<Arc<TxInner>> {
        self.txs.lock().values().filter_map(Weak::upgrade).collect()
    }

    pub fn tx(&self, id: TxId) -> Option<Arc<TxInner>> {
        self.txs.lock().get(&id)?.upgrade()
    }

    /// What a plain read that begins now sees; nothing it needs goes until it's dropped. That is all
    /// that is stored, and what the reader's transaction `saw` already: a lock it was given may
    /// come from a commit that is still on its way.
    pub fn snapshot(self: &Arc<Self>, saw: u64) -> Arc<Snapshot> {
        let mut s = self.snapshots.lock();
        let version = self.visible().max(saw);
        *s.entry(version).or_default() += 1;
        Arc::new(Snapshot { db: self.clone(), version })
    }

    pub fn end_snapshot(self: &Arc<Self>, version: u64) {
        {
            let mut s = self.snapshots.lock();
            if let Some(n) = s.get_mut(&version) {
                *n -= 1;
                if *n == 0 {
                    s.remove(&version);
                }
            }
        }
        self.carry_out_drops();
    }

    /// See to it that what was dropped goes from storage. That can begin when nobody sees it any more:
    /// when the drop is stored, and the last snapshot from before it is over. Asked at each of these,
    /// and when the database is opened: nothing else may ever be written to it. Without drops that wait
    /// this is nothing, and an idle database has none.
    fn carry_out_drops(self: &Arc<Self>) {
        // (What is cut of its parent's may wait for as long as a branch is there, and this is asked at every transaction's end.)
        let now = self.drops_now();
        if now.is_none() || *self.waits.lock() == now {
            return;
        }
        // (What somebody works on can't be chosen, and is as it was if they fail.)
        let busy = !self.tree().claimed.is_empty();
        match self.drops_due() {
            _ if self.is_gone.load(Acquire) || tokio::runtime::Handle::try_current().is_err() => {}
            Due::Nothing => {}
            Due::Flush => self.flush_in_background(),
            Due::Merge if !busy && self.next_merge().is_none() => *self.waits.lock() = now,
            Due::Merge => self.want_merge(),
        }
    }

    /// What there is to be done about drops changes with this: the tables, and the last drop that everybody sees. `None` without one.
    fn drops_now(&self) -> Option<(u64, u64)> {
        let (drops, change) = {
            let t = self.tree.read();
            if t.drops.is_empty() {
                return None;
            }
            (t.drops.clone(), t.levels.change)
        };
        let oldest = self.oldest();
        Some((change, drops.iter().map(|d| d.version).filter(|v| *v <= oldest).max()?))
    }

    fn drops_due(&self) -> Due {
        let t = {
            let t = self.tree.read();
            if t.drops.is_empty() {
                return Due::Nothing;
            }
            t.clone()
        };
        let oldest = self.oldest();
        let tables = || t.levels.tables().chain(t.frozen.iter().flat_map(|f| f.tables.iter().flat_map(|r| r.iter())));
        let hides = |d: &Dropped| tables().any(|x| x.is_cut_by(&d.from, &d.to, d.version));
        let due: Vec<&Dropped> = t.drops.iter().filter(|d| d.version <= oldest && hides(d)).collect();
        if t.levels.has_gone(oldest) || due.iter().any(|d| d.version > t.levels.covered) {
            Due::Flush
        } else if due.is_empty() {
            Due::Nothing
        } else {
            Due::Merge
        }
    }

    /// The moments a merge has to keep, newest first.
    fn moments(&self) -> Vec<u64> {
        let s = self.snapshots.lock();
        let now = self.visible();
        std::iter::once(now).chain(s.keys().rev().copied().filter(|v| *v < now)).collect()
    }

    /// Bytes that aren't in tables yet.
    pub fn unflushed(&self) -> usize {
        self.tree().mems().map(|m| m.bytes()).sum()
    }

    pub fn whose(&self) -> Who {
        self.owner.get().map_or_else(|| Who::new(&self.id, &self.id), |f| f())
    }

    /// Nothing yet, for what is there already or has to be: that never waits.
    fn no_room(&self) -> Hold {
        self.store.unflushed.nothing(&self.whose())
    }

    /// Wait while the log is behind with writing, but not for ever: whoever commits has locks.
    pub async fn ready(&self) -> Result<()> {
        let tenant = self.tenant()?;
        match tokio::time::timeout(crate::unflushed::FOR_THE_LOG, tenant.ready()).await {
            Ok(r) => r.map_err(|e| self.fail(&e.to_string())),
            Err(_) => Err(Error::Behind),
        }
    }

    /// Whether the log would take a commit now. (Of one that can't take any more the commit is told.)
    pub fn log_has_room(&self) -> bool {
        self.tenant().is_ok_and(|t| t.ready().now_or_never().is_some())
    }

    /// Commit `body` (a [`Commit`]'s pieces), whose rows and drops are `rows` and `drops`: it is in
    /// the log's queue and in memory when this returns, and stored after [`DbInner::stored`].
    /// `counters`: of tables that go with it. `room`: what counts the rows until they are in tables. `of`: whose they are.
    pub fn append(self: &Arc<Self>, body: &[Bytes], rows: Vec<(Bytes, Value)>, drops: Vec<(Bytes, Bytes)>, counters: &[u64], room: Hold, of: &TxInner) -> Result<u64> {
        let order = self.order.lock();
        let lsn = self.append_in_order(body, rows, drops, counters, room)?;
        of.is_in_tree();
        drop(order);
        self.want_flush();
        Ok(lsn)
    }

    /// With `order` held.
    fn append_in_order(&self, body: &[Bytes], rows: Vec<(Bytes, Value)>, drops: Vec<(Bytes, Bytes)>, gone: &[u64], room: Hold) -> Result<u64> {
        let tenant = self.tenant()?;
        // Now, and not before: until here the commit may still fail, and its tables stay.
        self.forget_counters(gone);
        let counters: Vec<(Bytes, Value)> = std::mem::take(&mut *self.dirty.lock()).iter().map(|c| c.saved()).collect();
        let mut more = Vec::new();
        for (k, v) in &counters {
            more.push(v.kind());
            put_bytes(&mut more, k);
            put_bytes(&mut more, &v.payload());
        }
        let parts: Vec<&[u8]> = body.iter().map(|b| &b[..]).chain([&more[..]]).collect();
        let lsn = tenant.append(&parts).map_err(|e| self.fail(&e.to_string()))?;
        self.apply(lsn, rows.into_iter().chain(counters), drops, room);
        self.committed.store(lsn, Release);
        Ok(lsn)
    }

    fn apply(&self, lsn: u64, rows: impl Iterator<Item = (Bytes, Value)>, drops: Vec<(Bytes, Bytes)>, mut room: Hold) {
        let mem = self.tree.read().mem.clone();
        let before = mem.bytes();
        for (k, v) in rows {
            mem.insert(k, lsn, v);
        }
        // (With the counters, and exactly.)
        let took = mem.bytes() - before;
        room.must_grow(took.saturating_sub(room.size()));
        room.shrink_to(took);
        mem.keep(room);
        if !drops.is_empty() {
            self.change_tree(|t| Arc::make_mut(&mut t.drops).extend(drops.into_iter().map(|(from, to)| Dropped { from, to, version: lsn })));
        }
    }

    /// Returns once commit `lsn` is in object storage, and plain reads see it.
    pub async fn stored(self: &Arc<Self>, lsn: u64) -> Result<()> {
        self.stored_holding(lsn, None).await
    }

    /// `held` is there until then, whether or not somebody waits.
    pub async fn stored_holding(self: &Arc<Self>, lsn: u64, held: Option<Held>) -> Result<()> {
        /// Whoever committed may be gone; the commit isn't, and has to become visible.
        struct Ack(Option<(Arc<DbInner>, u64, Option<Held>)>);
        impl Drop for Ack {
            fn drop(&mut self) {
                if let (Some((db, lsn, held)), Ok(rt)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
                    rt.spawn(async move {
                        let _ = db.stored_here(lsn).await;
                        drop(held);
                    });
                }
            }
        }
        let mut ack = Ack(Some((self.clone(), lsn, held)));
        let r = self.stored_here(lsn).await;
        ack.0 = None;
        r
    }

    async fn stored_here(self: &Arc<Self>, lsn: u64) -> Result<()> {
        self.tenant()?.durable(lsn).await.map_err(|e| self.fail(&e.to_string()))?;
        self.visible.fetch_max(lsn, AcqRel);
        self.carry_out_drops();
        self.want_room();
        Ok(())
    }

    /// Commit a transaction whose rows are in `tables`, in object storage already. The commit only
    /// names them. So that they are there for whoever replays it, or restores to a moment after
    /// it, the manifest refers to them first, and until its tables have the commit.
    pub async fn commit_tables(self: &Arc<Self>, tables: Vec<Arc<Table>>, drops: Vec<(Bytes, Bytes)>, counters: &[u64], of: &TxInner) -> Result<u64> {
        let c = Commit { rows: Vec::new(), drops, tables: tables.iter().map(|t| t.meta.clone()).collect() };
        let (body, names) = (c.pieces()?, named(&c.tables));
        self.ahead.lock().push((NEWEST, names.clone()));
        self.publish(true).await?;
        let lsn = {
            let _order = self.order.lock();
            let lsn = self.append_in_order(&body, c.rows, c.drops, counters, self.no_room())?;
            self.add_tables(lsn, c.tables);
            of.is_in_tree();
            if let Some(a) = self.ahead.lock().iter_mut().find(|a| a.0 == NEWEST && a.1 == names) {
                a.0 = lsn;
            }
            lsn
        };
        self.flush_in_background();
        Ok(lsn)
    }

    /// The commit that is made just now deletes these tables' counters: it is not to store them too.
    fn forget_counters(&self, tables: &[u64]) {
        if tables.is_empty() {
            return;
        }
        let gone: Vec<_> = {
            let mut all = self.counters.lock();
            tables.iter().filter_map(|t| all.remove(t)).collect()
        };
        let mut dirty = self.dirty.lock();
        gone.iter().for_each(|c| c.dropped.store(true, SeqCst));
        dirty.retain(|c| !c.dropped.load(SeqCst));
    }

    /// The last commit, `lsn`, wrote these ahead. With `order` held.
    fn add_tables(&self, lsn: u64, tables: Vec<TableRef>) {
        let at = |mut meta: TableRef| {
            meta.version = Some(lsn);
            meta.versions = (lsn, lsn);
            Table::new(&self.store.cache, meta, None)
        };
        self.freeze_in_order(Some(Arc::new(tables.into_iter().map(at).collect())));
    }

    fn freeze(&self) -> Result<()> {
        let _order = self.order.lock();
        // Counters nobody committed since.
        if !self.dirty.lock().is_empty() {
            self.append_in_order(&[], Vec::new(), Vec::new(), &[], self.no_room())?;
        }
        self.freeze_in_order(None);
        Ok(())
    }

    /// The memtable takes no more: a new one does.
    fn freeze_in_order(&self, tables: Option<Run>) {
        self.change_tree(|t| {
            let covered = self.committed();
            if covered > t.frozen.first().map_or(t.levels.covered, |f| f.covered) {
                t.frozen.insert(0, Arc::new(Frozen { mem: std::mem::take(&mut t.mem), covered, tables }));
            }
        });
    }

    pub async fn flush(self: &Arc<Self>) -> Result<()> {
        let _one = self.flushing.lock().await;
        self.freeze()?;
        self.write_out(None).await?;
        self.sweep();
        self.publish(false).await?;
        self.want_merge();
        Ok(())
    }

    /// Choose what a job works on, and its tables, which are its alone from then on: in one step, or
    /// another job could choose them too. With the tree as it was then.
    fn claim<T>(&self, choose: impl FnOnce(&Tree) -> Option<(T, Vec<Arc<Table>>)>) -> Option<(T, Arc<Tree>, Claim<'_>)> {
        let mut tree = self.tree.write();
        let (what, tables) = choose(&tree)?;
        let was = tree.clone();
        let ids = tables.iter().map(|t| t.id).collect();
        Arc::make_mut(&mut Arc::make_mut(&mut tree).claimed).extend(tables.into_iter().map(|t| (t.id, t)));
        Some((what, was, Claim { db: self, ids }))
    }

    /// Returns when it is being closed, or can't go on.
    pub async fn closing(&self) {
        let told = self.gone_now.notified();
        tokio::pin!(told);
        told.as_mut().enable();
        if !self.is_gone.load(Acquire) {
            told.await;
        }
    }

    /// Write frozen memtables to tables, oldest first. With `flushing` held. False: there was no memory for it
    /// `within` that time, and what isn't written is in the log. (`None`: as long as it takes, unless the
    /// database is closed: then it's for [`Db::close`] to write.)
    async fn write_out(&self, within: Option<Duration>) -> Result<bool> {
        // Small runs that came just before go along: they are in the manifest, in memory.
        let next = |t: &Tree| {
            let f = t.frozen.last()?.clone();
            let goes = |r: &&Run| !f.mem.is_empty() && r.iter().all(|x| x.is_inline() && !t.claimed.contains_key(&x.id));
            let small: Vec<Run> = t.levels.level0.iter().take_while(goes).cloned().collect();
            // Nothing lies below, nor can come there: all of level 0 is claimed.
            let last = small.len() == t.levels.level0.len() && t.levels.deep.iter().all(|r| r.is_empty());
            let tables = small.iter().flat_map(|r| r.iter()).cloned().collect();
            Some(((f, small, last), tables))
        };
        while let Some(((f, small, last), tree, claim)) = self.claim(next) {
            let run = if f.mem.is_empty() {
                Vec::new()
            } else {
                let tenant = self.tenant()?;
                let turn = self.store.work.flush(f.mem.bytes());
                let turn = match within {
                    // Whoever closes the database waits for this flush, and would wait for its turn too.
                    None => tokio::select! {
                        biased;
                        () = self.closing() => return Err(self.gone_error()),
                        turn = turn => turn,
                    },
                    Some(d) => match tokio::time::timeout(d, turn).await {
                        Ok(turn) => turn,
                        Err(_) => return Ok(false),
                    },
                };
                // Not those that came after what is written here: somebody may go back to the moment before them, and
                // finds this state and the log from there on.
                let drops = tree.drops.iter().filter(|d| d.version <= f.covered).cloned().collect();
                let keep = Keep { snapshots: self.moments(), drops, bottom: last };
                let heads = std::iter::once(Head::whole_mem(&f.mem)).chain(small.iter().map(|r| Head::whole_run(r.clone(), 1))).collect();
                turn.run(write(heads, Some(&keep), &self.out(&tenant, f.mem.bytes(), small.iter().flat_map(|r| r.iter()), HashSet::new()))).await?
            };
            self.done(claim, |t, l| {
                t.frozen.pop();
                l.level0.splice(0..0, f.tables.iter().cloned().chain((!run.is_empty()).then(|| Arc::new(run))));
                l.covered = f.covered;
                l.drops = t.drops.iter().filter(|d| d.version <= f.covered).cloned().collect();
            });
            f.mem.let_go();
        }
        Ok(true)
    }

    /// A job has made something of the tables it claimed: they go, and `put` puts that in their place.
    fn done(&self, claim: Claim<'_>, put: impl FnOnce(&mut Tree, &mut Levels)) {
        let oldest = self.oldest();
        self.change_tree(|t| {
            let mut l = Levels::clone(&t.levels);
            l.remove(&claim.ids);
            put(t, &mut l);
            Arc::make_mut(&mut t.claimed).retain(|id, _| !claim.ids.contains(id));
            t.tidied(l, oldest);
        });
    }

    /// They are nobody's alone any more, and nothing was made of them.
    fn unclaim(&self, ids: &HashSet<u64>) {
        if self.tree().claimed.keys().any(|id| ids.contains(id)) {
            self.change_tree(|t| {
                Arc::make_mut(&mut t.claimed).retain(|id, _| !ids.contains(id));
                // A state may name those that a drop took meanwhile, for this job alone.
                let there = t.levels.tables().filter(|x| ids.contains(&x.id)).count();
                if there < ids.len() {
                    Arc::make_mut(&mut t.levels).change += 1;
                }
            });
        }
    }

    /// Forget tables that became nobody's since a drop was written down.
    fn sweep(&self) {
        let oldest = self.oldest();
        if self.tree().levels.has_gone(oldest) {
            self.change_tree(|t| t.tidied(Levels::clone(&t.levels), oldest));
        }
    }

    fn oldest(&self) -> u64 {
        *self.moments().last().expect("there is always now")
    }

    /// `more`: bytes to write beside the `input`.
    fn out<'a>(&'a self, tenant: &'a Tenant, more: usize, input: impl Iterator<Item = &'a Arc<Table>> + Clone, sparse: HashSet<String>) -> Out<'a> {
        let bytes = more + input.clone().map(|t| t.meta.size as usize).sum::<usize>();
        Out { cache: &self.store.cache, tenant, options: &self.store.options, sparse, bytes, sizes: large_sizes(input), own: None, around: Vec::new(), counters_apart: false }
    }

    /// A transaction's own changes as tables, without a version yet. `bytes`: of its files but for large values, of which
    /// the `largest` takes so much.
    pub async fn write_unversioned(&self, heads: Vec<Head>, bytes: usize, largest: usize, drops: &[OwnDrop]) -> Result<Vec<Arc<Table>>> {
        let tenant = self.tenant()?;
        // (What of it is in memory still may have large values too.)
        let table = self.store.options.table_bytes;
        let turn = self.store.work.files(heads.len(), largest.max(table + largest.min(table))).await;
        let window = self.store.work.window(heads.len());
        let heads = heads.into_iter().map(|h| h.for_all_of_it(window)).collect();
        Ok(turn.run(write(heads, None, &Out { own: Some(drops), ..self.out(&tenant, bytes, std::iter::empty(), HashSet::new()) })).await?)
    }

    /// Store the manifest, unless it has everything already (`again`: also then).
    ///
    /// Whoever changes the tables does so in the tree before this, and never takes it back; and what is stored is what
    /// the tree has once it's this one's turn. So a state that waited behind one whose answer was lost doesn't name what
    /// that one let go of.
    async fn publish(&self, again: bool) -> Result<()> {
        let mut done = self.published.lock().await;
        self.check()?;
        if self.tree().levels.change <= *done && !again {
            return Ok(());
        }
        let Next { state, change, ahead } = self.state()?;
        #[cfg(debug_assertions)]
        self.agrees(Some(&state));
        let (tenant, covered) = (self.tenant()?, state.covered);
        let stored = if ahead { tenant.advance_kept(state).await } else { tenant.advance(state).await };
        // The database ends here, and has to: if the state was NOT stored, it would go on with new tables that no stored
        // manifest names, and those may be collected after a day.
        stored.map_err(|e| self.fail(&e.to_string()))?;
        self.ahead.lock().retain(|a| a.0 > covered);
        *done = change;
        Ok(())
    }

    /// The state to store now, with `published` held. **It names every object that its tables need, and every one that a
    /// commit after it names; and never one that a state before it let go of**, stored or not, as that may be deleted.
    /// Every state comes from here.
    fn state(&self) -> Result<Next> {
        let tree = self.tree();
        let mut state = tree.levels.state()?;
        let ahead: Vec<String> = self.ahead.lock().iter().filter(|a| a.0 > state.covered).flat_map(|a| a.1.clone()).collect();
        let next = Next { change: tree.levels.change, ahead: !ahead.is_empty(), state: State::default() };
        state.refs.extend(ahead);
        // What a job reads, too, though a drop may have taken it from the tables: what the job makes of it still has
        // those rows, and with them the names of their large values.
        let jobs: Vec<TableRef> = tree.claimed.values().map(|t| t.meta.clone()).collect();
        state.refs.extend(named(&jobs));
        state.refs.sort_unstable();
        state.refs.dedup();
        Ok(Next { state, ..next })
    }

    /// Whether what is stored from now on, `state` or else the one before, is as [`DbInner::state`] says. If not the
    /// process ends: most states are stored by tasks whose panic nobody would hear of.
    #[cfg(debug_assertions)]
    fn agrees(&self, state: Option<&State>) {
        let mut n = self.names.lock();
        if let Some(s) = state {
            let new: HashSet<String> = s.refs.iter().cloned().collect();
            let back: Vec<_> = new.intersection(&n.gone).collect();
            if !back.is_empty() {
                self.disagrees(&format!("a state up to {} names again what one before it let go of: {back:?}", s.covered));
            }
            let old = std::mem::replace(&mut n.named, new);
            let gone: Vec<String> = old.difference(&n.named).cloned().collect();
            n.gone.extend(gone);
            n.covered = s.covered;
        }
        // By the tree, not by what is said to be ahead.
        let tree = self.tree();
        let later = tree.frozen.iter().filter(|f| f.covered > n.covered).filter_map(|f| f.tables.as_ref());
        let metas: Vec<TableRef> = later.flat_map(|r| r.iter()).map(|t| t.meta.clone()).collect();
        let missing: Vec<String> = named(&metas).into_iter().filter(|k| !n.named.contains(k)).collect();
        if !missing.is_empty() {
            self.disagrees(&format!("the state up to {} doesn't name what a commit after it does: {missing:?}", n.covered));
        }
    }

    #[cfg(debug_assertions)]
    fn disagrees(&self, how: &str) -> ! {
        // (Not `eprintln`: a test would keep that to itself.)
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{}: {how}\n", self.id).as_bytes());
        std::process::abort()
    }

    /// Whether everything is in the stored manifest, and little enough of it is still to be flushed.
    async fn rests(&self) -> Result<bool> {
        let tenant = self.tenant()?;
        tenant.durable(self.committed.load(Acquire)).await.map_err(|e| self.fail(&e.to_string()))?;
        // A counter that went on without a commit is only in memory.
        let dropped = matches!(self.drops_due(), Due::Flush);
        Ok(!dropped && tenant.rests() && tenant.backlog().0 <= ASLEEP && self.dirty.lock().is_empty() && self.tree().levels.change <= *self.published.lock().await)
    }

    /// Flush in the background if it's time to.
    fn want_flush(self: &Arc<Self>) {
        let o = &self.store.options;
        let own = |most: usize| apart(&self.id, most as u64) as usize;
        let full = |db: &Self| db.tree.read().mem.bytes() >= own(o.memtable_bytes);
        let long_log = |db: &Self| db.tenant().is_ok_and(|t| t.backlog().1 >= own(BACKLOG_PIECES));
        if full(self) || long_log(self) {
            self.flush_in_background();
        } else {
            self.filled();
        }
    }

    pub fn flush_in_background(self: &Arc<Self>) {
        // (In this order: either this one starts it, or whoever is at it finds this when it ends.)
        self.flush_again.store(true, SeqCst);
        if self.flush_running.swap(true, SeqCst) {
            return;
        }
        let db = self.clone();
        tokio::spawn(async move {
            // What was committed until here goes along.
            db.flush_again.store(false, SeqCst);
            let done = db.flush().await;
            if let Err(e) = &done
                && !db.is_gone.load(Acquire)
            {
                // The next commit tries again, and waits for it once too much is behind.
                tracing::warn!(id = db.id, error = %e, "couldn't write a database's memory out");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            db.flush_running.store(false, SeqCst);
            // What came meanwhile isn't in it, and nobody may commit after that.
            if db.flush_again.load(SeqCst) && !db.is_gone.load(Acquire) {
                match db.tree().frozen.is_empty() {
                    true => db.want_flush(),
                    false => db.flush_in_background(),
                }
            }
            if done.is_ok() {
                // What was dropped while this one was at work found it running.
                db.carry_out_drops();
            }
        });
    }

    /// Merge tables in the background while there is something to merge.
    fn want_merge(self: &Arc<Self>) {
        let mut m = self.merging.lock();
        m.again = true;
        if m.running || self.is_gone.load(Acquire) || self.next_merge().is_none() {
            return;
        }
        m.running = true;
        let db = self.clone();
        m.task = Some(tokio::spawn(async move {
            loop {
                db.merging.lock().again = false;
                while let Some(next) = db.next_merge() {
                    // First its turn, then what to merge: meanwhile a flush may take tables along.
                    let Ok(_place) = db.store.all_merges.acquire().await else { return };
                    // (One that makes room has the node's turn for those, and takes nobody else's.)
                    let turn = match next.frees {
                        true => None,
                        false => match db.store.merging.acquire().await {
                            Ok(turn) => Some(turn),
                            Err(_) => return,
                        },
                    };
                    let merged = {
                        let mut merge = std::pin::pin!(db.merge());
                        tokio::select! {
                            biased;
                            r = &mut merge => r,
                            () = tokio::time::sleep(MERGE_TURN) => {
                                drop(turn);
                                merge.await
                            }
                        }
                    };
                    if let Err(e) = merged {
                        if !db.is_gone.load(Acquire) {
                            // The next flush tries again.
                            tracing::warn!(id = db.id, error = %e, "couldn't merge a database's tables");
                        }
                        db.merging.lock().running = false;
                        return;
                    }
                }
                let mut m = db.merging.lock();
                if !m.again {
                    m.running = false;
                    return;
                }
            }
        }));
    }

    /// (A flush that has claimed some of it looks for merges when it's through.)
    fn next_merge(&self) -> Option<Job> {
        self.choose(&self.tree(), self.oldest())
    }

    fn choose(&self, t: &Tree, oldest: u64) -> Option<Job> {
        t.pick(oldest, self.store.options.table_bytes, &|object| tenant_log::is_own(object, &self.id)).or_else(|| {
            let frees = self.frees.load(SeqCst).then(|| self.pick_freeing(t, oldest))?;
            if let Some(Frees::Merge(job)) = frees { Some(job) } else { None }
        })
    }

    async fn merge(&self) -> Result<()> {
        let oldest = self.oldest();
        // Before it claims anything. (What is chosen then may be another job, of about the same size.)
        let turn = match self.next_merge() {
            Some(job) if !job.is_move(&self.tree().levels.drops) => Some(self.store.work.merge(job.runs(), job.tables().any(|t| !t.meta.large.is_empty())).await),
            _ => None,
        };
        let next = |t: &Tree| {
            let job = self.choose(t, oldest)?;
            let tables = job.tables().cloned().collect();
            Some((job, tables))
        };
        let Some((mut job, tree, mut claim)) = self.claim(next) else { return Ok(()) };
        let made = if job.is_move(&tree.levels.drops) {
            job.above[0].to_vec()
        } else {
            let left = job.leave(self.store.options.table_bytes).await?;
            claim.let_go(left.iter().map(|t| t.id).collect());
            // Flushes only add on top, and there is one merge at a time: this stays true.
            let keep = Keep { snapshots: self.moments(), drops: tree.levels.drops.clone(), bottom: !job.has_below(&tree.levels) };
            let window = self.store.work.window(job.runs());
            let heads = job.above.iter().cloned().chain((!job.under.is_empty()).then(|| Arc::new(job.under.clone()))).map(|r| Head::whole_run(r, window)).collect();
            let tenant = self.tenant()?;
            let sparse = tree.levels.sparse().into_iter().chain(job.leaves.objects.iter().cloned()).collect();
            let out = Out { around: left, counters_apart: !job.stays, ..self.out(&tenant, 0, job.tables(), sparse) };
            let writes = write(heads, Some(&keep), &out);
            // (A branch's own runs are merged for the same reason, if it's full.)
            let freed = (job.frees || (job.stays && self.is_full.load(Relaxed))).then(|| (self.whose().owner, job.bytes()));
            if let Some((account, bytes)) = &freed {
                self.store.freeing.writes(account, *bytes);
            }
            let made = match turn {
                Some(turn) => turn.run(writes).await,
                None => writes.await,
            };
            if let (Err(_), Some((account, bytes))) = (&made, &freed) {
                self.store.freeing.give_back(account, *bytes);
            }
            made?
        };
        // What was dropped meanwhile is still in it; the drop is still known, as these were claimed.
        self.done(claim, |_, l| match job.stays {
            true if made.is_empty() => {}
            // (Flushes since then are newer, and before it.)
            true => {
                let older: HashSet<u64> = tree.levels.level0[job.above.len()..].iter().flat_map(|r| r.iter()).map(|t| t.id).collect();
                let at = l.level0.iter().position(|r| r.iter().any(|t| older.contains(&t.id))).unwrap_or(l.level0.len());
                l.level0.insert(at, Arc::new(made));
            }
            false => l.insert(job.level, made),
        });
        if job.frees {
            self.frees.store(false, SeqCst);
        }
        self.publish(false).await
    }
}

/// What is to be done about drops ([`DbInner::carry_out_drops`]).
enum Due {
    Nothing,
    /// One isn't written down yet, or tables go that hold nothing else.
    Flush,
    /// It goes through tables that hold more.
    Merge,
}

/// Tables that are one job's until it's done, or gave up.
struct Claim<'a> {
    db: &'a DbInner,
    ids: HashSet<u64>,
}

impl Claim<'_> {
    /// The job leaves these as they are.
    fn let_go(&mut self, ids: HashSet<u64>) {
        self.ids.retain(|id| !ids.contains(id));
        self.db.unclaim(&ids);
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.db.unclaim(&self.ids);
    }
}

/// Every object that `tables` need.
fn named(tables: &[TableRef]) -> Vec<String> {
    let large = tables.iter().flat_map(|t| t.large.keys());
    tables.iter().map(|t| &t.object).filter(|o| !o.is_empty()).chain(large).cloned().collect()
}

struct CounterInner {
    key: Bytes,
    next: AtomicU64,
    dirty: AtomicBool,
    /// Its table is gone: whatever is still done with it isn't stored.
    dropped: AtomicBool,
}

pub(crate) fn counter_key(table: u64) -> Bytes {
    [COUNTER, &table.to_be_bytes()].concat().into()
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
            let mut dirty = self.db.dirty.lock();
            // Asked with the list held: [`DbInner::forget_counters`] has been there, or comes.
            if !self.c.dropped.load(SeqCst) {
                dirty.push(self.c.clone());
            }
        }
    }
}
