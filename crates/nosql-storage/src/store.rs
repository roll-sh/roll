//! The node's storage: every database it serves, the commit log shipper, the block cache, and
//! the lifecycle operations — open, unload, branch, point-in-time restore — plus background
//! maintenance (memory pressure flushes, periodic flushes, lazy manifests, history expiry).
//!
//! Branches and restores copy nothing. A branch's first manifest references its parent's
//! SSTables by key and the parent's commit log frames up to the branch point (a *base log*);
//! an in-place restore archives the current manifest under `<db>.<unix ms>` and rewinds to the
//! newest manifest version written before the target, replaying the database's own frames up
//! to it. Follows `redis_server::node` / `persist` of the Redis product.

use crate::cache::{BlockCache, CacheConfig};
use crate::db::{Database, DbConfig, PREFETCH};
use crate::gc::{self, GcStats, LogKept};
use crate::log::{LogConfig, Shipper, decode_segment};
use crate::memory::{MemoryStats, MemtableBudget};
use crate::manifest::{self, BaseLog, Gap, Login, Manifest, Origin, SegRef, TableEntry, TableId};
use crate::table::{Clock, Env, system_clock};
use anyhow::{Result, bail};
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use pg_storage::{ObjectVersion, Objects};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;

/// How long [`Store::open`] waits for storage to take back an unload that failed.
const REOPEN_WAIT: Duration = Duration::from_secs(3);

/// Databases read from storage at the same moment: each holds what it replays in memory.
const LOADS: usize = 8;

/// Turns kept before those nobody holds or waits for are forgotten.
const TURNS_KEPT: usize = 1024;

/// How often a copy starts over because the owner of its source wrote the manifest meanwhile.
const COPY_TRIES: usize = 8;

/// How long after its source was read a branch may still be written. What only the source listed, its
/// next manifest may not, and garbage collection lets go of what no manifest lists after an hour.
const BRANCH_WITHIN: Duration = Duration::from_secs(20 * 60);

#[derive(Clone)]
pub struct StoreConfig {
    /// This node's id: commit log segments go under `nosql/log/<node>/`.
    pub node: String,
    pub cache: CacheConfig,
    pub log: LogConfig,
    /// Scratch space for compaction (in memory without one).
    pub tmp_dir: Option<PathBuf>,
    /// Memtables of all databases together ([`crate::memory`]): past half of it the largest
    /// are flushed; at it, writes of the databases holding more than their share wait.
    pub memtable_budget_bytes: u64,
    /// A database's memtable cap unless its config sets one (`DbConfig::memtable_space_bytes`).
    pub memtable_db_bytes: u64,
    /// Memtables written out at once (Cassandra's `memtable_flush_writers`).
    pub flush_concurrency: usize,
    /// How long a write waits for memtable memory before it fails (`write_request_timeout`).
    pub write_timeout: Duration,
    pub maintenance_interval: Duration,
    /// How often changed manifests are rewritten (new segments, idle tables).
    pub manifest_interval: Duration,
    pub compaction_concurrency: usize,
    /// Decoded blocks one compaction reads ahead, over all its inputs.
    pub compaction_read_bytes: u64,
    pub auto_compaction: bool,
    /// What of the log garbage collection keeps.
    pub log_kept: LogKept,
    pub clock: Option<Clock>,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            node: "node-1".into(),
            cache: CacheConfig::default(),
            log: LogConfig::default(),
            tmp_dir: None,
            memtable_budget_bytes: 512 << 20,
            memtable_db_bytes: 256 << 20,
            flush_concurrency: 2,
            write_timeout: Duration::from_secs(2),
            maintenance_interval: Duration::from_secs(1),
            manifest_interval: Duration::from_secs(10),
            compaction_concurrency: 2,
            compaction_read_bytes: 16 << 20,
            auto_compaction: true,
            log_kept: LogKept::default(),
            clock: None,
        }
    }
}

pub struct Store {
    pub env: Arc<Env>,
    pub shipper: Arc<Shipper>,
    cfg: StoreConfig,
    dbs: Mutex<HashMap<String, Arc<Database>>>,
    /// By database id: one open, unload, branch, restore or deletion at a time ([`Store::turn`]).
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    loads: tokio::sync::Semaphore,
}

impl Store {
    pub async fn start(objects: Objects, cfg: StoreConfig) -> Result<Arc<Self>> {
        let cache = BlockCache::new(cfg.cache.clone())?;
        if let Some(d) = &cfg.tmp_dir {
            std::fs::create_dir_all(d)?;
        }
        let env = Arc::new(Env {
            objects: objects.clone(),
            cache,
            tmp_dir: cfg.tmp_dir.clone(),
            compactions: Arc::new(tokio::sync::Semaphore::new(cfg.compaction_concurrency.max(1))),
            auto_compaction: cfg.auto_compaction,
            clock: cfg.clock.clone().unwrap_or_else(system_clock),
            memory: MemtableBudget::new(cfg.memtable_budget_bytes),
            flushes: Arc::new(tokio::sync::Semaphore::new(cfg.flush_concurrency.max(1))),
            compaction_read_bytes: cfg.compaction_read_bytes,
            write_timeout: cfg.write_timeout,
        });
        let shipper = Shipper::start(cfg.node.clone(), objects, cfg.log.clone()).await?;
        let store = Arc::new(Self { env, shipper, cfg, dbs: Mutex::new(HashMap::new()), turns: Mutex::default(), loads: tokio::sync::Semaphore::new(LOADS) });
        let weak = Arc::downgrade(&store);
        let interval = store.cfg.maintenance_interval;
        tokio::spawn(async move { maintenance_loop(weak, interval).await });
        let weak = Arc::downgrade(&store);
        let budget = store.env.memory.clone();
        tokio::spawn(async move {
            loop {
                budget.relief_requested(Duration::from_secs(1)).await;
                let Some(store) = weak.upgrade() else { return };
                store.relieve();
                drop(store);
                // Writers ask again with every write past a threshold: at most 100 passes a second.
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
        Ok(store)
    }

    pub fn config(&self) -> &StoreConfig {
        &self.cfg
    }

    /// The node's memory: budgets, what memtables, caches and indexes hold, the allocator.
    pub fn memory_stats(&self) -> MemoryStats {
        let budget = &self.env.memory;
        let m = &budget.metrics;
        let get = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
        let mut s = MemoryStats {
            memtable_budget_bytes: budget.limit(),
            memtable_db_bytes: self.cfg.memtable_db_bytes.min(budget.limit()),
            memtable_bytes: budget.used(),
            databases_with_memtables: budget.holders(),
            blocked_writes: get(&m.blocked_writes),
            blocked_writes_now: get(&m.blocked_now),
            write_timeouts: get(&m.write_timeouts),
            pressure_flushes: get(&m.pressure_flushes),
            flush_concurrency: self.cfg.flush_concurrency.max(1) as u64,
            flushes_running: (self.cfg.flush_concurrency.max(1) - self.env.flushes.available_permits()) as u64,
            compaction_concurrency: self.cfg.compaction_concurrency.max(1) as u64,
            compactions_running: (self.cfg.compaction_concurrency.max(1) - self.env.compactions.available_permits()) as u64,
            cache_memory_bytes: self.env.cache.memory_bytes(),
            cache_memory_budget_bytes: self.cfg.cache.memory_bytes,
            cache_disk_bytes: self.env.cache.disk_bytes(),
            cache_disk_budget_bytes: if self.cfg.cache.disk_dir.is_some() { self.cfg.cache.disk_bytes } else { 0 },
            log_pending_bytes: self.shipper.pending_bytes() as u64,
            log_pending_limit_bytes: self.shipper.max_pending_bytes() as u64,
            process: crate::memory::process_memory(),
            ..Default::default()
        };
        for d in self.loaded() {
            for t in d.tables() {
                s.memtable_flushing_bytes += t.frozen_bytes();
                s.sstable_index_bytes += t.index_bytes();
            }
        }
        s
    }

    /// Flush memtables that hold too much ([`crate::memory`]): a database's largest active
    /// memtables while its unflushed ones hold half its cap or more, then the node's largest
    /// while all unflushed ones hold half the budget or more. Flushes run in the background.
    pub fn relieve(&self) {
        let budget = &self.env.memory;
        let mut node_unflushed = 0u64;
        let mut candidates: Vec<(u64, Arc<crate::table::Table>)> = Vec::new();
        let mut started = 0u64;
        for d in self.loaded() {
            let mut active: Vec<(u64, Arc<crate::table::Table>)> = d.tables().into_iter().map(|t| (t.active_bytes(), t)).filter(|(b, _)| *b > 0).collect();
            active.sort_by_key(|(b, _)| std::cmp::Reverse(*b));
            let mut unflushed: u64 = active.iter().map(|(b, _)| *b).sum();
            let soft = d.memory().cap() / 2;
            for (b, t) in active {
                if unflushed >= soft && unflushed > 0 {
                    t.request_flush();
                    started += 1;
                    unflushed -= b;
                } else {
                    candidates.push((b, t));
                }
            }
            node_unflushed += unflushed;
        }
        candidates.sort_by_key(|(b, _)| std::cmp::Reverse(*b));
        for (b, t) in candidates {
            if node_unflushed < budget.limit() / 2 {
                break;
            }
            t.request_flush();
            started += 1;
            node_unflushed -= b;
        }
        budget.metrics.pressure_flushes.fetch_add(started, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn objects(&self) -> &Objects {
        &self.env.objects
    }

    pub fn now_ms(&self) -> i64 {
        self.env.now_ms()
    }

    /// Wait for `id`'s turn and keep it until the guard goes. No other database waits, however long
    /// storage takes for this one.
    async fn turn(&self, id: &str) -> OwnedMutexGuard<()> {
        let turn = {
            let mut turns = self.turns.lock();
            if turns.len() >= TURNS_KEPT {
                // Handed out under this lock only, so one with no other holder has nobody waiting.
                turns.retain(|_, t| Arc::strong_count(t) > 1);
            }
            turns.entry(id.to_string()).or_default().clone()
        };
        turn.lock_owned().await
    }

    /// Both databases' turns, always in the same order, so two callers never wait for each other.
    async fn turns_of(&self, a: &str, b: &str) -> (OwnedMutexGuard<()>, Option<OwnedMutexGuard<()>>) {
        let (first, second) = if a <= b { (a, b) } else { (b, a) };
        let held = self.turn(first).await;
        (held, if first == second { None } else { Some(self.turn(second).await) })
    }

    /// Load a database (or return it if loaded: one an unload left closed takes writes again, or
    /// it's an error).
    pub async fn open(&self, id: &str, cfg: DbConfig) -> Result<Arc<Database>> {
        if let Some(db) = self.get(id).filter(|db| !db.is_closed()) {
            return Ok(db);
        }
        let _t = self.turn(id).await;
        if let Some(db) = self.get(id) {
            if db.is_closed() {
                // Not for as long as storage takes: whoever asks for this database waits meanwhile.
                match tokio::time::timeout(REOPEN_WAIT, db.reopen()).await {
                    Ok(r) => r?,
                    Err(_) => bail!("database {id} is closing, and storage doesn't answer; retry"),
                }
            }
            return Ok(db);
        }
        let _load = self.loads.acquire().await?;
        let db = Database::open(self.env.clone(), self.shipper.clone(), id, cfg, self.cfg.memtable_db_bytes).await?;
        self.dbs.lock().insert(id.to_string(), db.clone());
        tracing::info!(db = id, "nosql database loaded");
        Ok(db)
    }

    pub fn get(&self, id: &str) -> Option<Arc<Database>> {
        self.dbs.lock().get(id).cloned()
    }

    pub fn loaded(&self) -> Vec<Arc<Database>> {
        self.dbs.lock().values().cloned().collect()
    }

    /// Unload a database: flush its memtables, write its manifest, release it. `false` when it
    /// wasn't loaded.
    pub async fn unload(&self, id: &str) -> Result<bool> {
        let _t = self.turn(id).await;
        self.unload_locked(id).await
    }

    async fn unload_locked(&self, id: &str) -> Result<bool> {
        let Some(db) = self.get(id) else { return Ok(false) };
        db.close().await?;
        self.dbs.lock().remove(id);
        drop(db);
        crate::memory::release_to_os();
        tracing::info!(db = id, "nosql database unloaded");
        Ok(true)
    }

    /// Ship buffered frames and rewrite a loaded database's manifest, so storage reflects it. One
    /// another node opened since is stored as it is.
    async fn sync_to_storage(&self, id: &str) -> Result<()> {
        let Some(db) = self.get(id) else { return Ok(()) };
        match db.checkpoint().await {
            Err(e) if manifest::is_fenced(&e) => Ok(()),
            r => r,
        }
    }

    /// Put away what a failed load left, so that the next one reads what's stored: written out, or
    /// dropped if another node opened the database since. If it can't be written out though storage
    /// takes the log and the manifest, the next load has every row from the log: each was logged
    /// before memory had it, replayed or written. An error keeps it. Only the last look is limited
    /// in time: the unload itself takes as long as storage does.
    pub async fn clear(&self, id: &str) -> Result<()> {
        let Err(error) = self.unload(id).await else { return Ok(()) };
        let Some(db) = self.get(id) else { return Ok(()) };
        // The log is retried until it's stored, for as long as that takes.
        match tokio::time::timeout(REOPEN_WAIT, db.checkpoint()).await {
            Err(_) => bail!("database {id} can't be written out, and storage doesn't answer; retry"),
            Ok(Err(e)) if !manifest::is_fenced(&e) => return Err(e),
            Ok(_) => {}
        }
        tracing::error!(db = id, error = %format!("{error:#}"), "flushing a nosql database failed; it's loaded from its log");
        self.abandon(id).await;
        Ok(())
    }

    /// Drop a database without writing anything (another node opened it since:
    /// [`Database::is_fenced`]; or its flush keeps failing and the log has it). `false` when it
    /// wasn't loaded.
    pub async fn abandon(&self, id: &str) -> bool {
        let Some(db) = self.get(id) else { return false };
        let fenced = db.is_fenced();
        // Before it stops hearing of stored segments: a manifest written after that would lead the
        // next load past those it doesn't list.
        db.retire().await;
        let _t = self.turn(id).await;
        if !self.get(id).is_some_and(|d| Arc::ptr_eq(&d, &db)) {
            return false;
        }
        db.forget();
        self.dbs.lock().remove(id);
        tracing::warn!(db = id, fenced, "nosql database dropped without writing");
        true
    }

    /// Create an empty database without loading it: its first manifest, as a numbered version
    /// (so it can be branched and restored at once). Create-only; `Ok(false)` when it exists.
    pub async fn create(&self, id: &str) -> Result<bool> {
        let mut m = Manifest::new(id);
        m.version = 1;
        m.written_ms = self.now_ms();
        m.logged_ms = m.written_ms;
        match manifest::swap_manifest(self.objects(), id, &m, true, None).await {
            Ok(_) => Ok(true),
            Err(e) if manifest::is_fenced(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Create `child` from `parent`'s state at `at_ms` (latest when `None`). Copies nothing.
    pub async fn branch(&self, parent: &str, child: &str, at_ms: Option<i64>) -> Result<()> {
        self.branch_with(parent, child, at_ms, None, None).await
    }

    /// [`Store::branch`] with the contents of the tables in `keep` only (the schema, the roles).
    /// Every other table starts empty: the child's first manifest already leaves its rows out, so
    /// there is no moment, and nothing in the child's history, that has them.
    pub async fn branch_structure(&self, parent: &str, child: &str, at_ms: Option<i64>, keep: &BTreeSet<TableId>) -> Result<()> {
        self.branch_with(parent, child, at_ms, Some(keep), None).await
    }

    /// [`Store::branch`], or with `keep` [`Store::branch_structure`], that opens with `login`
    /// whatever the parent's roles said then ([`Manifest::login`]). One that fails leaves nothing in
    /// storage.
    pub async fn branch_with(&self, parent: &str, child: &str, at_ms: Option<i64>, keep: Option<&BTreeSet<TableId>>, login: Option<Login>) -> Result<()> {
        let _t = self.turns_of(parent, child).await;
        let objects = self.objects();
        if manifest::read_manifest(objects, child).await?.is_some() {
            bail!("database {child} already exists");
        }
        let (m, read_ms) = self.branched(parent, child, at_ms, keep, login).await?;
        self.still_there(parent, read_ms)?;
        // Create-only: two branches racing for one id can't both be created.
        let Err(e) = manifest::swap_manifest(objects, child, &m, true, None).await else { return Ok(()) };
        if manifest::is_fenced(&e) {
            bail!("database {child} already exists");
        }
        // Storage may have it all the same: the manifest without its numbered copy, or both and
        // the answer got lost. Whoever asked is told it isn't there, so nobody would ever delete it,
        // and it'd keep what its parent deletes for good.
        if manifest::read_manifest(objects, child).await.is_ok_and(|stored| stored.as_ref() == Some(&m))
            && let Err(e) = gc::delete_database(objects, child).await
        {
            tracing::warn!(db = child, parent, error = %format!("{e:#}"), "a nosql branch that failed is still in storage");
        }
        Err(e)
    }

    /// Make the branch `id` again from `parent`, as [`Store::branch_with`] would. Its new state takes
    /// the old one's place in one write: whatever stops this, `id` is as it was or as it was to be.
    /// It can't go back to what was before.
    pub async fn rebranch(&self, parent: &str, id: &str, at_ms: Option<i64>, keep: Option<&BTreeSet<TableId>>, login: Option<Login>) -> Result<()> {
        // What an open or an unload that failed left may not write itself out any more.
        self.clear(id).await?;
        let _t = self.turns_of(parent, id).await;
        self.unload_locked(id).await?;
        let objects = self.objects();
        let there = manifest::read_manifest_versioned(objects, id).await?;
        let (mut m, read_ms) = self.branched(parent, id, at_ms, keep, login).await?;
        // None: a server that deleted the old state first stopped before it made the new one.
        if let Some((current, _)) = &there {
            goes_on(&mut m, current);
        }
        // Copies that a deletion broken off left can have higher numbers than the manifest: numbers
        // go up with time.
        if let Some((last, _)) = manifest::list_versions(objects, id).await?.last() {
            m.version = m.version.max(last + 1);
        }
        self.still_there(parent, read_ms)?;
        manifest::swap_manifest(objects, id, &m, false, there.as_ref().map(|(_, read)| read)).await?;
        // It's done by now, so nothing fails it any more. Without its own copy, going back to right
        // after it is refused. Only if the old copies are left as well does that find one of them.
        if let Err(e) = manifest::put_version(objects, id, &m).await {
            tracing::warn!(db = id, error = %format!("{e:#}"), "a nosql branch was reset, but the copy of its new state isn't stored");
        }
        if let Err(e) = gc::forget_before(objects, id, m.version).await {
            tracing::warn!(db = id, error = %format!("{e:#}"), "a nosql branch's states from before its reset are still there");
        }
        Ok(())
    }

    /// Fails if `parent`, read at `read_ms`, may have let go of something since ([`BRANCH_WITHIN`]).
    fn still_there(&self, parent: &str, read_ms: i64) -> Result<()> {
        if self.now_ms() - read_ms > BRANCH_WITHIN.as_millis() as i64 {
            return Err(pg_storage::Passing(format!("branching {parent} took too long; try again")).into());
        }
        Ok(())
    }

    /// The first manifest of `child` as a branch of `parent`, and when that was read.
    async fn branched(&self, parent: &str, child: &str, at_ms: Option<i64>, keep: Option<&BTreeSet<TableId>>, login: Option<Login>) -> Result<(Manifest, i64)> {
        let objects = self.objects();
        self.sync_to_storage(parent).await?;
        let read_ms = self.now_ms();
        let Some(source) = Source::read(objects, parent).await? else { bail!("database {parent} does not exist") };
        let mut m = based_on(objects, parent, &source, at_ms, child).await?;
        if let Some(keep) = keep {
            leave_out_rows(&mut m, &source.m, keep);
        }
        m.origin = Some(Origin { parent: parent.to_string(), at_ms: at_ms.unwrap_or_else(|| self.now_ms()), restore: false });
        m.version = 1;
        m.written_ms = self.now_ms();
        m.logged_ms = m.written_ms;
        if keep.is_some() {
            m.structure = Some(m.written_ms);
        }
        m.login = opens_with(login, m.login);
        Ok((m, read_ms))
    }

    /// Restore `id` to its state at `at_ms`. With `into`, as a new database (a branch);
    /// otherwise in place: clients must reconnect, and the replaced state is archived under the
    /// returned id (`<id>.<unix ms>`), from which it can be branched back.
    pub async fn restore_at(&self, id: &str, at_ms: i64, into: Option<&str>) -> Result<Option<String>> {
        if let Some(new) = into {
            self.branch(id, new, Some(at_ms)).await?;
            return Ok(None);
        }
        self.restore_with(id, at_ms, None).await.map(Some)
    }

    /// Restore `id` in place to its state at `at_ms`, to open with `login` whatever its roles
    /// said then ([`Manifest::login`]). The id the replaced state is archived under.
    pub async fn restore_with(&self, id: &str, at_ms: i64, login: Option<Login>) -> Result<String> {
        let _t = self.turn(id).await;
        self.unload_locked(id).await?;
        let objects = self.objects();
        let Some(mut source) = Source::read(objects, id).await? else { bail!("database {id} does not exist") };
        let now = self.now_ms();
        source.list_later(objects, id, now).await?;
        let archive = format!("{id}.{now}");
        let mut m = based_on(objects, id, &source, Some(at_ms), id).await?;
        let archived = Manifest { node: None, opening: None, ..source.m.clone() };
        manifest::swap_manifest(objects, &archive, &archived, true, None).await?;
        goes_on(&mut m, &source.m);
        m.written_ms = now;
        m.logged_ms = now;
        m.origin = Some(Origin { parent: archive.clone(), at_ms, restore: true });
        m.login = opens_with(login, m.login);
        manifest::swap_manifest(objects, id, &m, true, Some(&source.read)).await?;
        Ok(archive)
    }

    /// Whoever opens `id` next gives it `login` first ([`Manifest::login`]); what it holds stays. It's
    /// one write: whatever stops this, `id` opens as before or with `login`.
    pub async fn sign_in_with(&self, id: &str, login: Login) -> Result<()> {
        // What an open or an unload that failed left may not write itself out any more.
        self.clear(id).await?;
        let _t = self.turn(id).await;
        self.unload_locked(id).await?;
        let objects = self.objects();
        let Some((current, read)) = manifest::read_manifest_versioned(objects, id).await? else { bail!("database {id} does not exist") };
        let m = Manifest { version: current.version + 1, fence: current.fence + 1, written_ms: self.now_ms(), login: Some(login), opening: None, ..current };
        manifest::swap_manifest(objects, id, &m, false, Some(&read)).await?;
        // It's done by now, so nothing fails it any more.
        if let Err(e) = manifest::put_version(objects, id, &m).await {
            tracing::warn!(db = id, error = %format!("{e:#}"), "a nosql database has its new login, but the copy of that state isn't stored");
        }
        Ok(())
    }

    /// Delete a database's manifests (control plane). Unloads it first.
    pub async fn delete_database(&self, id: &str) -> Result<usize> {
        let _t = self.turn(id).await;
        if let Some(db) = self.dbs.lock().remove(id) {
            self.shipper.unregister(&db.id);
        }
        gc::delete_database(self.objects(), id).await
    }

    pub async fn collect_garbage(&self, min_age: Duration) -> Result<GcStats> {
        gc::collect_garbage(self.objects(), min_age, || self.now_ms(), self.cfg.log_kept).await
    }

    /// One maintenance pass (the background loop runs this every `maintenance_interval`).
    pub async fn maintain(&self) -> Result<()> {
        let dbs = self.loaded();
        // Memory pressure (also relieved at once when writes cross a threshold).
        self.relieve();
        // memtable_flush_period_in_ms.
        for d in &dbs {
            for t in d.tables() {
                let period = t.options().memtable_flush_period_ms;
                if period > 0 && !t.memtables_empty() && t.active_age_ms() >= period {
                    t.flush().await?;
                }
            }
        }
        Ok(())
    }

    /// Rewrite manifests that changed, and expire old history. One that fails doesn't stop the others;
    /// the first error is the answer.
    pub async fn write_manifests(&self, expire: bool) -> Result<()> {
        let mut result = Ok(());
        for d in self.loaded() {
            let done = async {
                if expire {
                    d.expire_history().await?;
                }
                if d.is_dirty() {
                    d.write_manifest(false).await?;
                }
                Ok(())
            };
            match done.await {
                // Another node's now, and its history with it.
                Err(e) if manifest::is_fenced(&e) => {}
                r => result = result.and(r),
            }
        }
        result
    }
}

async fn maintenance_loop(weak: Weak<Store>, interval: Duration) {
    let mut last_manifests = tokio::time::Instant::now();
    let mut last_expiry = tokio::time::Instant::now();
    loop {
        tokio::time::sleep(interval).await;
        let Some(store) = weak.upgrade() else { return };
        if let Err(e) = store.maintain().await {
            tracing::warn!(error = %e, "nosql maintenance failed");
        }
        if last_manifests.elapsed() >= store.cfg.manifest_interval {
            last_manifests = tokio::time::Instant::now();
            let expire = last_expiry.elapsed() >= Duration::from_secs(600);
            if expire {
                last_expiry = tokio::time::Instant::now();
            }
            if let Err(e) = store.write_manifests(expire).await {
                tracing::warn!(error = %e, "nosql manifest write failed");
            }
        }
    }
}

/// The login of a state that's given `now` and was made from one that still had `was` to give: the
/// logins that one was to leave out stay out.
fn opens_with(now: Option<Login>, was: Option<Login>) -> Option<Login> {
    let own = was.as_ref().is_some_and(|l| l.own);
    now.or(was).map(|l| Login { own: l.own || own, ..l })
}

/// Makes the new state `m` the next one of the database whose manifest is `current`. It keeps its
/// stream; frames of the replaced timeline are never replayed as its own again.
fn goes_on(m: &mut Manifest, current: &Manifest) {
    m.stream = current.stream.clone();
    m.replay_from = current.next_lsn;
    m.next_lsn = current.next_lsn;
    for e in m.tables.values_mut() {
        e.flushed_lsn = current.next_lsn.saturating_sub(1);
    }
    m.segments = current.segments.clone();
    m.gaps = current.gaps.clone();
    m.history_floor = current.history_floor;
    m.version = current.version + 1;
    // A claim like an open's: a node that had the database open can't write over this.
    m.fence = current.fence + 1;
}

/// Empties every table of a new state but those in `keep`, as TRUNCATE leaves a table: no
/// SSTables, and nothing of the source's log to replay. `current` is the source's manifest now: a
/// table made after the version `m` starts from is only in there. `skip` names each as well,
/// because a server from before `only` obeys that alone.
fn leave_out_rows(m: &mut Manifest, current: &Manifest, keep: &BTreeSet<TableId>) {
    let left_out: BTreeSet<TableId> = m.tables.keys().chain(current.tables.keys()).chain(&current.dropped).filter(|t| !keep.contains(t)).copied().collect();
    for (_, e) in m.tables.iter_mut().filter(|(t, _)| !keep.contains(t)) {
        *e = TableEntry { base_done: true, ..Default::default() };
    }
    for b in &mut m.bases {
        b.skip.extend(&left_out);
        b.only = Some(match b.only.take() {
            Some(o) => o.intersection(keep).copied().collect(),
            None => keep.clone(),
        });
    }
}

/// A database as storage has it: its manifest, and what its owner logged after writing that.
struct Source {
    m: Manifest,
    read: ObjectVersion,
    /// Segments of the owner's that the manifest doesn't list yet.
    later: Vec<SegRef>,
    /// The last frame that counts.
    until_lsn: u64,
}

impl Source {
    async fn read(objects: &Objects, id: &str) -> Result<Option<Self>> {
        let mut tries = 0;
        loop {
            let Some((m, read)) = manifest::read_manifest_versioned(objects, id).await? else { return Ok(None) };
            #[cfg(test)]
            crate::failpoint::turn(&format!("source:{id}")).await;
            let mut later = Vec::new();
            let mut until_lsn = m.next_lsn.saturating_sub(1);
            if let Some(node) = &m.node {
                for (k, _) in objects.list_after(&manifest::log_prefix(node), &manifest::segment_key(node, m.after_seq)).await? {
                    if let Some(seq) = manifest::segment_seq(&k)
                        && seq > m.after_seq
                        && !m.segments.iter().any(|s| s.node == *node && s.seq == seq)
                    {
                        later.push(SegRef { node: node.clone(), seq, first_lsn: 0, last_lsn: u64::MAX, last_ms: 0 });
                    }
                }
                // Their frames count as long as the manifest is still the same: a table emptied
                // since would otherwise get its old rows and the new ones. An owner that never
                // stops writing manifests leaves the state of the last one.
                tries += 1;
                let now = objects.version(&manifest::manifest_key(id)).await?;
                if now.is_some_and(|v| v.e_tag == read.e_tag) {
                    until_lsn = u64::MAX;
                } else if tries < COPY_TRIES {
                    continue;
                }
            }
            return Ok(Some(Self { m, read, later, until_lsn }));
        }
    }

    /// Puts what the manifest didn't list yet into it, for states that go on without its node: an
    /// archive has it then, and so has the history that's carried on. Nobody looks for it later. What
    /// can't be read is no reason to fail: the states before it are there ([`manifest::Gap`]).
    async fn list_later(&mut self, objects: &Objects, id: &str, now: i64) -> Result<()> {
        // (An owner that kept writing: what counts of its log ends where the manifest does.)
        if self.until_lsn < u64::MAX {
            return Ok(());
        }
        let Logged { found, damaged, before_ms } = logged(objects, &self.m.stream, std::mem::take(&mut self.later)).await?;
        let mut gaps = Vec::new();
        if !damaged.is_empty() {
            let versions = manifest::list_versions(objects, id).await?;
            let mut read = futures::stream::iter(versions.into_iter().map(|(_, key)| async move { manifest::read_json(objects, &key).await })).buffered(PREFETCH);
            let mut marks = vec![Mark::of(&self.m)];
            while let Some(m) = read.try_next().await? {
                marks.extend(m.as_ref().map(Mark::of));
            }
            gaps = self::gaps(&self.m, &found, &damaged, before_ms, &marks, now);
        }
        // (A position for what's missing, so that what's written from here on isn't taken for the next.)
        let next = gaps.iter().map(|g| g.after_lsn + 2).max().unwrap_or(0);
        self.m.next_lsn = self.m.next_lsn.max(next);
        self.m.gaps.extend(gaps);
        self.m.segments.extend(found);
        // Past every one that's listed: the owner may have stored the last while it wrote the manifest.
        let last = self.m.segments.iter().map(|s| s.last_lsn).max().unwrap_or(0);
        self.m.next_lsn = self.m.next_lsn.max(last.saturating_add(1));
        Ok(())
    }
}

/// What a look into segments found.
#[derive(Default)]
struct Logged {
    /// Those with frames of the database, in order, and which.
    found: Vec<SegRef>,
    /// Those that can't be read.
    damaged: Vec<SegRef>,
    /// The newest frame before the first of those, whoever's: what's in them was written later. (Not if
    /// two processes logged under one name just then, and one was held up.)
    before_ms: i64,
}

async fn logged(objects: &Objects, stream: &str, later: Vec<SegRef>) -> Result<Logged> {
    let mut out = Logged::default();
    let mut read = futures::stream::iter(later.into_iter().map(|s| async move {
        let key = manifest::segment_key(&s.node, s.seq);
        let Some(data) = objects.get(&key).await? else { return anyhow::Ok(None) };
        Ok(Some((s, decode_segment(&key, data).await?)))
    }))
    .buffered(PREFETCH);
    while let Some(next) = read.try_next().await? {
        match next {
            Some((s, Ok(frames))) => {
                if out.damaged.is_empty() {
                    out.before_ms = frames.iter().map(|f| f.at_ms).fold(out.before_ms, i64::max);
                }
                let own = || frames.iter().filter(|f| f.db == stream);
                if let (Some(first_lsn), Some(last_lsn), Some(last_ms)) = (own().map(|f| f.lsn).min(), own().map(|f| f.lsn).max(), own().map(|f| f.at_ms).max()) {
                    out.found.push(SegRef { first_lsn, last_lsn, last_ms, ..s });
                }
            }
            Some((s, Err(e))) => {
                tracing::error!(error = %format!("{e:#}"), "a nosql log segment is damaged");
                out.damaged.push(SegRef { first_lsn: 0, last_lsn: 0, last_ms: 0, ..s });
            }
            None => {}
        }
    }
    Ok(out)
}

/// What a manifest tells of a database's positions: those from `next_lsn` on were given after `ms`, and
/// those up to `flushed` are in its SSTables.
struct Mark {
    next_lsn: u64,
    ms: i64,
    flushed: u64,
}

impl Mark {
    fn of(m: &Manifest) -> Self {
        Self { next_lsn: m.next_lsn, ms: m.logged_ms, flushed: m.min_flushed() }
    }
}

/// What `damaged` may have had of the database whose manifest is `m`, which also logged `found` after
/// it: positions are given in order, so what's missing between those that are there was in them. (After
/// a crash there are some that nobody has: those are taken for missing, too. Nobody would notice a
/// write in the very millisecond that the last whole state is from, or what clocks get wrong: one that
/// was set back, or the next server's that's behind.) `marks`: of every manifest there
/// is. What's missing is cut where one's SSTables end, since a state needs only what comes after its own.
fn gaps(m: &Manifest, found: &[SegRef], damaged: &[SegRef], before_ms: i64, marks: &[Mark], found_ms: i64) -> Vec<Gap> {
    let Some(last_damaged) = damaged.iter().map(|s| s.seq).max() else { return Vec::new() };
    // The last position before it that's there, of this timeline, and its moment.
    let (mut last, mut last_ms) = match m.segments.iter().filter(|s| s.last_lsn >= m.replay_from).max_by_key(|s| s.last_lsn) {
        Some(s) => (s.last_lsn, s.last_ms),
        // (Those that are no longer listed are in every version's SSTables.)
        None => (m.min_flushed().min(m.history_floor).max(m.replay_from.saturating_sub(1)), 0),
    };
    let mut out = Vec::new();
    let mut gap = |after: u64, until: u64, last_ms: i64| {
        let mut cuts: Vec<u64> = marks.iter().map(|k| k.flushed).filter(|f| *f > after && f.saturating_add(1) < until).collect();
        cuts.push(after);
        cuts.sort_unstable();
        cuts.dedup();
        for (i, &after_lsn) in cuts.iter().enumerate() {
            // The next one was given after every manifest that didn't know it.
            let given = marks.iter().filter(|k| k.next_lsn <= after_lsn + 1).map(|k| k.ms).max().unwrap_or(0);
            let whole_ms = if after_lsn == after { last_ms } else { 0 }.max(before_ms).max(given);
            out.push(Gap { segments: damaged.to_vec(), after_lsn, until_lsn: cuts.get(i + 1).map_or(until, |c| c + 1), whole_ms, found_ms });
        }
    };
    for s in found {
        if s.first_lsn > last + 1 {
            gap(last, s.first_lsn, last_ms);
        }
        if s.last_lsn > last {
            (last, last_ms) = (s.last_lsn, s.last_ms);
        }
    }
    // After the last one that's there, nothing tells.
    if found.iter().all(|s| s.seq < last_damaged) {
        gap(last, u64::MAX, last_ms);
    }
    out
}

/// What the state at `at_ms` that begins with `v` lacks for good. (It needs nothing of a gap that `v`'s
/// SSTables cover, or that its timeline began after.)
fn lacks<'a>(current: &'a Manifest, v: &Manifest, at_ms: Option<i64>) -> Option<&'a Gap> {
    let of = |g: &&Gap| at_ms.is_none_or(|t| t > g.whole_ms) && v.replay_from <= g.after_lsn + 1 && v.min_flushed().saturating_add(1) < g.until_lsn;
    current.gaps.iter().filter(of).min_by_key(|g| g.whole_ms)
}

/// The manifest of a new state equal to `source`'s at `at_ms`: `source`'s SSTables of the
/// newest version written by then, and its frames from there up to `at_ms` as a base log.
async fn based_on(objects: &Objects, id: &str, source: &Source, at_ms: Option<i64>, new_id: &str) -> Result<Manifest> {
    let current = &source.m;
    let v = match at_ms {
        None => current.clone(),
        Some(t) => match manifest::manifest_at(objects, id, current, t).await? {
            Some(v) => v,
            None => bail!("{id}: the requested point is older than the retained history"),
        },
    };
    if let Some(g) = lacks(current, &v, at_ms) {
        // The moment it names is one that isn't refused again: a state from before may lack more.
        let mut t = g.whole_ms.div_euclid(1000) * 1000;
        loop {
            let older = if t > 0 { manifest::manifest_at(objects, id, current, t).await? } else { None };
            let Some(older) = older else { bail!("{id}: part of its log is damaged, and nothing tells the last state that is whole") };
            let Some(g) = lacks(current, &older, Some(t)) else { break };
            t = g.whole_ms.div_euclid(1000) * 1000;
        }
        bail!("{id}: part of its log is damaged, and the last state that is whole is from {} (Unix time)", t / 1000);
    }
    // Segments the base needs: the current manifest's (complete within retention), plus any
    // the owning node shipped after it.
    let listed = current.segments.iter().filter(|s| s.last_lsn >= v.replay_from && s.first_lsn <= source.until_lsn);
    let segments: Vec<SegRef> = listed.chain(&source.later).cloned().collect();
    let mut bases: Vec<BaseLog> = v
        .bases
        .iter()
        .map(|b| {
            let mut b = b.clone();
            for (t, e) in &v.tables {
                if e.base_done {
                    b.skip.insert(*t);
                }
            }
            b
        })
        .collect();
    bases.push(BaseLog {
        stream: v.stream.clone(),
        segments,
        min_lsn: v.replay_from,
        until_lsn: source.until_lsn,
        until_ms: at_ms.unwrap_or(i64::MAX),
        flushed: v.tables.iter().map(|(t, e)| (*t, e.flushed_lsn)).collect(),
        skip: Default::default(),
        only: None,
    });
    let tables: BTreeMap<_, _> = v.tables.iter().map(|(t, e)| (*t, TableEntry { sstables: e.sstables.clone(), flushed_lsn: 0, base_done: false, truncated_ms: e.truncated_ms })).collect();
    let mut m = Manifest::new(new_id);
    m.tables = tables;
    m.dropped = v.dropped.clone();
    m.bases = bases;
    m.structure = v.structure;
    m.login = v.login;
    Ok(m)
}
