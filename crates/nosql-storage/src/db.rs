//! A database: its tables, its commit log stream and its manifest.
//!
//! Opening a database reads its manifest and the commit log frames not yet in SSTables (the
//! base logs of a branch or restore first, then its own, then whatever its last node shipped
//! after the manifest was written). Frames are kept per table until the engine attaches the
//! table with its comparator ([`Database::table`]): schema lives in the system tables, so the
//! engine attaches those first, reads the schema, then attaches the rest.
//!
//! A write takes the next log position, appends its frame to the node's shipper, applies to
//! the memtable and, with `durability = sync`, waits for its segment. Positions in flight are
//! tracked so a flush knows exactly which frames its SSTable covers (`flushed_lsn`).
//!
//! **Fencing.** Opening claims the database with a compare-and-swap of its manifest
//! ([`crate::manifest::swap_manifest`]) *before* looking for the last owner's unlisted
//! segments, and every later manifest write swaps over the version this node wrote last. Once
//! another node opens the database, this one's next manifest write fails ([`Fenced`]): the
//! database closes here and accepts no more writes. A `sync` write is acknowledged only after
//! its segment is stored *and* the manifest is still this node's (one HEAD per shipped
//! generation, under the manifest lock): a node that opened the database after that check
//! lists the segment and replays it, so no acknowledged `sync` write is lost to a takeover.

use crate::codec::{decode_update, encode_update};
use crate::log::{Durability, SegmentSink, Shipper, decode_payload, read_segment, to_its_end};
use crate::manifest::{self, Fenced, Manifest, SegRef, TableId};
use crate::memory::{DbMemory, DbMemoryStats};
use crate::model::PartitionUpdate;
use crate::options::TableOptions;
use crate::sstable::SsTable;
use crate::table::{Change, Env, Table, TableHost, TableStats};
use anyhow::{Result, bail};
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeSet, HashMap, HashSet};
use pg_storage::ObjectVersion;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::OwnedMutexGuard;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DbConfig {
    pub durability: Durability,
    /// How long older manifest versions and segments are kept for point-in-time restore.
    pub history_retention_ms: i64,
    /// Cap on this database's memtables (its plan; `None`: the node's per-database default).
    /// Never above the node's memtable budget.
    #[serde(default)]
    pub memtable_space_bytes: Option<u64>,
    /// A structure-only branch: its history counts from [`Manifest::structure`] on.
    #[serde(default)]
    pub structure_only: bool,
}

impl Default for DbConfig {
    fn default() -> Self {
        Self { durability: Durability::Async, history_retention_ms: 7 * 86_400_000, memtable_space_bytes: None, structure_only: false }
    }
}

struct LogState {
    next_lsn: u64,
    in_flight: BTreeSet<u64>,
}

struct Meta {
    m: Manifest,
    dirty: bool,
}

/// Segments fetched ahead while replaying.
pub(crate) const PREFETCH: usize = 8;

pub struct Database {
    pub id: String,
    /// The id this database's frames are written under.
    stream: String,
    pub(crate) env: Arc<Env>,
    pub(crate) shipper: Arc<Shipper>,
    cfg: RwLock<DbConfig>,
    log: Mutex<LogState>,
    meta: Mutex<Meta>,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    /// The numbered copy of a stored manifest that couldn't be stored: it goes before the next
    /// manifest, so there's one at most.
    owed_version: Mutex<Option<Manifest>>,
    attach_lock: tokio::sync::Mutex<()>,
    tables: RwLock<HashMap<TableId, Arc<Table>>>,
    /// Replayed frames of tables not attached yet: `(lsn, update)`; base-log frames have lsn 0.
    pending: Mutex<HashMap<TableId, Vec<(u64, Bytes)>>>,
    closed: AtomicBool,
    /// The stored manifest may name no node (an unload got that far): one that names this node is
    /// stored before anything is written here again ([`Database::reopen`]).
    unnamed: AtomicBool,
    /// Unloaded: the stored manifest is the next load's, or whoever makes the database again.
    put_away: AtomicBool,
    weak: Weak<Database>,
    /// Its memtable memory ([`crate::memory`]).
    memory: Arc<DbMemory>,
    /// The node's per-database cap, for a config without one.
    default_memtable_space: u64,
    /// The version of `manifest.json` this node wrote last (what the next write swaps over).
    etag: Mutex<Option<ObjectVersion>>,
    /// Another node opened the database since: nothing more is written here.
    fenced: AtomicBool,
    /// Shipped generations up to this one were confirmed to be this node's ([`Database::confirm_owner`]).
    confirmed: AtomicU64,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database").field("id", &self.id).finish()
    }
}

struct Replay {
    pending: HashMap<TableId, Vec<(u64, Bytes)>>,
    own_max: u64,
    found: Vec<SegRef>,
}

/// Read the frames a manifest says must be replayed.
async fn load_replay(objects: &pg_storage::Objects, m: &Manifest) -> Result<Replay> {
    let mut pending: HashMap<TableId, Vec<(u64, Bytes)>> = HashMap::new();
    for base in &m.bases {
        let low = m.tables.iter().filter(|(t, _)| base.replays(t)).map(|(t, _)| base.flushed.get(t).copied().unwrap_or(0)).min().unwrap_or(0);
        let segs: Vec<SegRef> = dedupe(base.segments.iter().filter(|s| s.last_lsn > low && s.first_lsn <= base.until_lsn).cloned().collect());
        let mut fetched = futures::stream::iter(segs.into_iter().map(|s| async move {
            read_segment(objects, &s.node, s.seq).await?.ok_or_else(|| anyhow::anyhow!("segment {} is missing", manifest::segment_key(&s.node, s.seq)))
        }))
        .buffered(PREFETCH);
        while let Some(frames) = fetched.try_next().await? {
            for f in frames {
                if f.db != base.stream || f.lsn < base.min_lsn || f.lsn > base.until_lsn || f.at_ms > base.until_ms {
                    continue;
                }
                for (t, u) in decode_payload(&f.payload)? {
                    if m.dropped.contains(&t) || !base.replays(&t) || m.tables.get(&t).is_some_and(|e| e.base_done) {
                        continue;
                    }
                    if f.lsn <= base.flushed.get(&t).copied().unwrap_or(0) {
                        continue;
                    }
                    pending.entry(t).or_default().push((0, u));
                }
            }
        }
    }
    // Own frames: listed segments, plus the last node's later ones (it may have crashed
    // before rewriting the manifest).
    let low = m.min_flushed().max(m.replay_from.saturating_sub(1));
    let mut segs: Vec<SegRef> = m.segments.iter().filter(|s| s.last_lsn > low).cloned().collect();
    let listed: HashSet<(String, u64)> = m.segments.iter().map(|s| (s.node.clone(), s.seq)).collect();
    let mut unlisted = HashSet::new();
    if let Some(node) = &m.node {
        for (k, _) in objects.list_after(&manifest::log_prefix(node), &manifest::segment_key(node, m.after_seq)).await? {
            if let Some(seq) = manifest::segment_seq(&k)
                && seq > m.after_seq
                && !listed.contains(&(node.clone(), seq))
            {
                unlisted.insert((node.clone(), seq));
                segs.push(SegRef { node: node.clone(), seq, first_lsn: 0, last_lsn: u64::MAX, last_ms: 0 });
            }
        }
    }
    segs = dedupe(segs);
    let mut own_max = 0;
    let mut found = Vec::new();
    let mut fetched = futures::stream::iter(segs.into_iter().map(|s| async move {
        let frames = read_segment(objects, &s.node, s.seq).await?;
        anyhow::Ok((s, frames))
    }))
    .buffered(PREFETCH);
    while let Some((seg, frames)) = fetched.try_next().await? {
        let Some(frames) = frames else {
            if unlisted.contains(&(seg.node.clone(), seg.seq)) {
                continue;
            }
            bail!("segment {} is missing", manifest::segment_key(&seg.node, seg.seq));
        };
        let mut range: Option<(u64, u64, i64)> = None;
        for f in frames {
            if f.db != m.stream {
                continue;
            }
            let r = range.get_or_insert((f.lsn, f.lsn, f.at_ms));
            r.0 = r.0.min(f.lsn);
            r.1 = r.1.max(f.lsn);
            r.2 = r.2.max(f.at_ms);
            if f.lsn < m.replay_from {
                continue;
            }
            own_max = own_max.max(f.lsn);
            for (t, u) in decode_payload(&f.payload)? {
                if m.dropped.contains(&t) || f.lsn <= m.tables.get(&t).map_or(0, |e| e.flushed_lsn) {
                    continue;
                }
                pending.entry(t).or_default().push((f.lsn, u));
            }
        }
        if unlisted.contains(&(seg.node.clone(), seg.seq))
            && let Some((first, last, ms)) = range
        {
            found.push(SegRef { node: seg.node, seq: seg.seq, first_lsn: first, last_lsn: last, last_ms: ms });
        }
    }
    Ok(Replay { pending, own_max, found })
}

fn dedupe(mut segs: Vec<SegRef>) -> Vec<SegRef> {
    let mut seen = HashSet::new();
    segs.retain(|s| seen.insert((s.node.clone(), s.seq)));
    segs.sort_by(|a, b| (a.node.as_str(), a.seq).cmp(&(b.node.as_str(), b.seq)));
    segs
}

impl Database {
    /// Load a database (an absent manifest starts an empty one, written as the first numbered
    /// version so point-in-time branches and restores between creation and the first flush
    /// find the empty state).
    pub(crate) async fn open(env: Arc<Env>, shipper: Arc<Shipper>, id: &str, cfg: DbConfig, default_memtable_space: u64) -> Result<Arc<Self>> {
        let objects = env.objects.clone();
        let stored = manifest::read_manifest_versioned(&objects, id).await?;
        let first = stored.is_none();
        let (mut m, read) = match stored {
            Some((m, v)) => (m, Some(v)),
            None => (Manifest::new(id), None),
        };
        // Frames of an earlier stay here still in the buffer go to the log now: the replay finds them
        // if this node still had the database then, and never mixes them with the ones to come.
        if shipper.holds(&m.stream) {
            shipper.flush().await?;
        }
        // Claim it first: from here on the last owner can't write its manifest, so the segments
        // it shipped are all listed below (and a `sync` write it acknowledged among them). The
        // last owner stays in `node` until the replay is recorded, so a failed open loses
        // nothing for the next one.
        m.fence += 1;
        m.opening = Some(format!("{:032x}", rand::random::<u128>()));
        // One made (or written) by a server from before the mark: its history begins with what it
        // holds, since that was written. That gets a numbered version of its own.
        let begins = cfg.structure_only && m.structure.is_none() && m.written_ms > 0;
        if begins {
            m.version += 1;
            m.structure = Some(m.written_ms);
        }
        let claimed = manifest::swap_manifest(&objects, id, &m, begins, read.as_ref()).await?;
        let replay = load_replay(&objects, &m).await?;
        m.segments.extend(replay.found);
        m.segments = dedupe(std::mem::take(&mut m.segments));
        m.next_lsn = m.next_lsn.max(replay.own_max + 1).max(1);
        m.node = Some(shipper.node.clone());
        let next_lsn = m.next_lsn;
        let stream = m.stream.clone();
        let memory = env.memory.account(cfg.memtable_space_bytes.unwrap_or(default_memtable_space));
        let db = Arc::new_cyclic(|weak| Database {
            id: id.to_string(),
            stream,
            env,
            shipper: shipper.clone(),
            cfg: RwLock::new(cfg),
            log: Mutex::new(LogState { next_lsn, in_flight: BTreeSet::new() }),
            meta: Mutex::new(Meta { m, dirty: true }),
            write_lock: Default::default(),
            owed_version: Default::default(),
            attach_lock: tokio::sync::Mutex::new(()),
            tables: RwLock::new(HashMap::new()),
            pending: Mutex::new(replay.pending),
            closed: AtomicBool::new(false),
            unnamed: AtomicBool::new(false),
            put_away: AtomicBool::new(false),
            weak: weak.clone(),
            memory,
            default_memtable_space,
            etag: Mutex::new(Some(claimed)),
            fenced: AtomicBool::new(false),
            confirmed: AtomicU64::new(0),
        });
        let sink: Weak<dyn SegmentSink> = db.weak.clone();
        shipper.register(id, sink);
        // Record ownership now, so a crash before the next lazy write is recoverable.
        db.write_manifest(first).await?;
        Ok(db)
    }

    pub fn config(&self) -> DbConfig {
        *self.cfg.read()
    }

    pub fn set_config(&self, cfg: DbConfig) {
        self.memory.set_cap(cfg.memtable_space_bytes.unwrap_or(self.default_memtable_space));
        *self.cfg.write() = cfg;
    }

    /// Its memtable memory: bytes held and the cap.
    pub fn memory(&self) -> &Arc<DbMemory> {
        &self.memory
    }

    /// The node's block cache.
    pub fn cache(&self) -> &Arc<crate::cache::BlockCache> {
        &self.env.cache
    }

    /// Its memory now (`nodetool`-like stats, the control plane's activity).
    pub fn memory_stats(&self) -> DbMemoryStats {
        let mut s = DbMemoryStats { memtable_bytes: self.memory.used(), memtable_cap_bytes: self.memory.cap(), ..Default::default() };
        for t in self.tables() {
            s.sstable_index_bytes += t.index_bytes();
            s.cache_bytes += t.state().sstables.iter().map(|x| self.env.cache.sstable_bytes(x.uid)).sum::<u64>();
        }
        s
    }

    /// The current manifest (as it would be written now).
    pub fn manifest(&self) -> Manifest {
        self.meta.lock().m.clone()
    }

    /// The login this state still has to be given ([`Manifest::login`]).
    pub fn login(&self) -> Option<manifest::Login> {
        self.meta.lock().m.login.clone()
    }

    /// The login was written to `roles`. Once that is in object storage it's gone from the
    /// manifest: from here on the roles say who gets in. Until then every open does it again.
    pub async fn login_stored(&self, roles: &Table) -> Result<()> {
        roles.flush().await?;
        let login = self.meta.lock().m.login.take();
        let gone = self.write_manifest(true).await;
        if gone.is_err() {
            self.meta.lock().m.login = login;
        }
        gone
    }

    /// Attach a table (or update its options): its SSTables from the manifest, its replayed
    /// frames into the memtable.
    pub async fn table(&self, id: TableId, opts: TableOptions) -> Result<Arc<Table>> {
        if let Some(t) = self.tables.read().get(&id) {
            t.set_options(opts);
            return Ok(t.clone());
        }
        let _g = self.attach_lock.lock().await;
        if let Some(t) = self.tables.read().get(&id) {
            t.set_options(opts);
            return Ok(t.clone());
        }
        let entry = {
            let meta = self.meta.lock();
            if meta.m.dropped.contains(&id) {
                bail!("table {id} was dropped");
            }
            meta.m.tables.get(&id).cloned().unwrap_or_default()
        };
        let objects = &self.env.objects;
        // Owned items: a closure taking `&SstRef` makes this future `Send` only for one lifetime
        // (rust-lang/rust#110338), which callers can't spawn.
        let ssts: Vec<Arc<SsTable>> = futures::stream::iter(entry.sstables.iter().cloned().map(|s| async move {
            let t = SsTable::open(objects, s.key.clone(), s.level, s.created_ms).await?;
            anyhow::Ok(Arc::new(t.with_run(s.run)))
        }))
        .buffered(16)
        .try_collect()
        .await?;
        let host: Weak<dyn TableHost> = self.weak.clone();
        let table = Table::new(id, self.id.clone(), self.env.clone(), opts, ssts, Some(host), Some(self.memory.clone()));
        let pending = self.pending.lock().remove(&id).unwrap_or_default();
        for (lsn, bytes) in pending {
            let u = decode_update(&bytes)?;
            table.apply_local(u, lsn);
        }
        let new = {
            let mut meta = self.meta.lock();
            let new = !meta.m.tables.contains_key(&id);
            meta.m.tables.entry(id).or_insert(entry);
            new
        };
        self.tables.write().insert(id, table.clone());
        if new {
            // Replay must know about the table before it has frames.
            self.write_manifest(false).await?;
        }
        Ok(table)
    }

    pub fn get_table(&self, id: TableId) -> Option<Arc<Table>> {
        self.tables.read().get(&id).cloned()
    }

    pub fn tables(&self) -> Vec<Arc<Table>> {
        self.tables.read().values().cloned().collect()
    }

    /// Table ids in the manifest (attached or not).
    pub fn table_ids(&self) -> Vec<TableId> {
        self.meta.lock().m.tables.keys().copied().collect()
    }

    /// Apply writes to several tables atomically (one frame: a logged batch).
    pub async fn apply_batch(&self, updates: Vec<(TableId, PartitionUpdate)>) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            bail!("database {} is unloaded", self.id);
        }
        TableHost::admit(self).await?;
        let mut items = Vec::with_capacity(updates.len());
        for (id, mut u) in updates {
            let Some(t) = self.get_table(id) else { bail!("table {id} is not attached") };
            t.normalize(&mut u);
            items.push((t, id, encode_update(&u)));
        }
        let payload = {
            let mut p = Vec::new();
            crate::codec::put_uvarint(&mut p, items.len() as u64);
            for (_, id, b) in &items {
                p.extend_from_slice(&id.0.to_be_bytes());
                crate::codec::put_bytes(&mut p, b);
            }
            p
        };
        let (lsn, generation) = self.log_frame(&payload);
        let mut result = Ok(());
        for (t, _, b) in &items {
            match decode_update(b) {
                Ok(u) => t.apply_local(u, lsn),
                Err(e) => result = Err(e),
            }
        }
        self.end_write(lsn);
        result?;
        if self.config().durability == Durability::Sync {
            self.shipper.wait_stored(generation).await?;
            self.confirm_owner(generation).await?;
        }
        Ok(())
    }

    /// Whether another node opened the database since this one did (it's closed here).
    pub fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst)
    }

    fn fence_off(&self) {
        if !self.fenced.swap(true, Ordering::SeqCst) {
            tracing::warn!(db = self.id, "nosql database opened by another node; this node stops writing it");
        }
        self.closed.store(true, Ordering::SeqCst);
    }

    /// Write no manifest from here on, not even one that's on its way: what's stored is the next load's.
    pub(crate) async fn retire(&self) {
        let _w = self.write_lock.lock().await;
        self.fenced.store(true, Ordering::SeqCst);
    }

    /// Make sure frames of `generation` (stored) are in a log the database's current owner
    /// replays: the manifest is still the one this node wrote, so whoever opens the database next
    /// claims it after these segments were stored and lists them. One HEAD covers every
    /// generation stored before it.
    async fn confirm_owner(&self, generation: u64) -> Result<()> {
        if self.confirmed.load(Ordering::SeqCst) >= generation {
            return Ok(());
        }
        // No manifest write of this node's in flight: the version can only be ours or another's.
        let _w = self.write_lock.lock().await;
        if self.confirmed.load(Ordering::SeqCst) >= generation {
            return Ok(());
        }
        if self.is_fenced() {
            return Err(Fenced { db: self.id.clone() }.into());
        }
        let covered = self.shipper.stored_generation();
        if !self.owns_stored_manifest().await? {
            self.fence_off();
            return Err(Fenced { db: self.id.clone() }.into());
        }
        self.confirmed.fetch_max(covered, Ordering::SeqCst);
        Ok(())
    }

    /// Whether the stored manifest is the one this node wrote. Called with `write_lock` held.
    async fn owns_stored_manifest(&self) -> Result<bool> {
        let current = self.env.objects.version(&manifest::manifest_key(&self.id)).await?;
        let mine = self.etag.lock().clone();
        Ok(current.map(|v| v.e_tag) == mine.map(|v| v.e_tag) || self.find_own_manifest().await?)
    }

    /// Whether the stored manifest is this node's after all, noting its version. Storage can keep a
    /// write whose answer is lost (a timeout, a broken connection); the manifest then has a version
    /// this node doesn't know. It carries this opening's random [`Manifest::opening`], which
    /// whoever opens, restores or remakes the database, or gives it a login, replaces. `fence` can't tell: it starts
    /// again with a database made anew. Called with `write_lock` held.
    async fn find_own_manifest(&self) -> Result<bool> {
        let opening = self.meta.lock().m.opening.clone();
        let Some((m, v)) = manifest::read_manifest_versioned(&self.env.objects, &self.id).await? else { return Ok(false) };
        if m.opening.is_none() || m.opening != opening {
            return Ok(false);
        }
        tracing::info!(db = self.id, "a manifest write whose answer was lost had gone through");
        *self.etag.lock() = Some(v);
        Ok(true)
    }

    fn log_frame(&self, payload: &[u8]) -> (u64, u64) {
        self.log_frame_parts(&[payload])
    }

    fn log_frame_parts(&self, parts: &[&[u8]]) -> (u64, u64) {
        let mut log = self.log.lock();
        let lsn = log.next_lsn;
        log.next_lsn += 1;
        log.in_flight.insert(lsn);
        // (Its moment is taken with both held, so moments go up with positions.)
        let generation = self.shipper.append_now(&self.stream, lsn, || self.env.now_ms(), parts);
        (lsn, generation)
    }

    /// Flush every attached table's memtables, then write the manifest.
    pub async fn flush(&self) -> Result<()> {
        self.flush_tables().await?;
        self.write_manifest(false).await
    }

    /// Flush every table, as many at once as the node's flush concurrency allows.
    async fn flush_tables(&self) -> Result<()> {
        let tables = self.tables();
        futures::future::try_join_all(tables.iter().map(|t| t.flush())).await?;
        Ok(())
    }

    /// Discard a table's data (`TRUNCATE`).
    pub async fn truncate(&self, id: TableId) -> Result<()> {
        let Some(t) = self.get_table(id) else { bail!("table {id} is not attached") };
        t.truncate().await
    }

    /// Forget a table (`DROP TABLE`). Its objects stay referenced by older manifest versions
    /// until they expire.
    pub async fn drop_table(&self, id: TableId) -> Result<()> {
        let t = self.tables.write().remove(&id);
        if let Some(t) = &t {
            t.mark_dropped();
            for s in &t.state().sstables {
                self.env.cache.forget(s.uid);
            }
        }
        self.pending.lock().remove(&id);
        {
            let mut meta = self.meta.lock();
            meta.m.tables.remove(&id);
            meta.m.dropped.insert(id);
        }
        self.write_manifest(true).await
    }

    fn low_watermark_now(&self) -> u64 {
        let log = self.log.lock();
        log.in_flight.first().copied().unwrap_or(log.next_lsn)
    }

    /// Ship the log and write the manifest: every acknowledged write is then in object storage,
    /// replayable by whichever node opens the database next (a handoff's first step).
    pub async fn checkpoint(&self) -> Result<()> {
        self.shipper.flush().await?;
        self.write_manifest(false).await
    }

    /// Write the manifest (with `history`, also as a numbered version): a compare-and-swap over
    /// the version this node wrote last, [`Fenced`] once another node opened the database. Written
    /// to its end whatever becomes of the caller: a version stored but not noted here would look
    /// like another node's.
    pub async fn write_manifest(&self, history: bool) -> Result<()> {
        // A caller that gives up before its turn leaves the change to the lazy writer.
        self.meta.lock().dirty = true;
        let Some(me) = self.weak.upgrade() else { bail!("database {} is gone", self.id) };
        let turn = self.write_lock.clone().lock_owned().await;
        to_its_end("a nosql manifest write", me.write_manifest_now(history, turn)).await
    }

    async fn write_manifest_now(self: Arc<Self>, history: bool, _turn: OwnedMutexGuard<()>) -> Result<()> {
        if self.is_fenced() || self.put_away.load(Ordering::SeqCst) {
            return Err(Fenced { db: self.id.clone() }.into());
        }
        let w = self.low_watermark_now();
        // (Before the position is taken.)
        let logged_ms = self.env.now_ms();
        let next_lsn = self.log.lock().next_lsn;
        let tables = self.tables();
        let now = self.env.now_ms();
        let DbConfig { history_retention_ms: retention, structure_only, .. } = self.config();
        let m = {
            let mut meta = self.meta.lock();
            meta.m.next_lsn = next_lsn;
            meta.m.logged_ms = logged_ms;
            for t in &tables {
                if t.all_recorded()
                    && let Some(e) = meta.m.tables.get_mut(&t.id)
                {
                    e.flushed_lsn = e.flushed_lsn.max(w.saturating_sub(1));
                }
            }
            if meta.m.node.is_some() {
                meta.m.after_seq = self.shipper.completed_seq();
            }
            meta.m.prune_segments(now - retention);
            if history {
                meta.m.version += 1;
            }
            meta.m.written_ms = now;
            if structure_only {
                meta.m.structure.get_or_insert(now);
            }
            meta.dirty = false;
            meta.m.clone()
        };
        let swap = || async {
            let expected = self.etag.lock().clone();
            manifest::swap_manifest(&self.env.objects, &self.id, &m, false, expected.as_ref()).await
        };
        let stored = async {
            // Not beside another owner's: a branch that was reset would have a state from before again.
            if self.owed_version.lock().is_some() && !self.owns_stored_manifest().await? {
                return Err(Fenced { db: self.id.clone() }.into());
            }
            self.store_owed_version().await?;
            let v = match swap().await {
                Err(e) if manifest::is_fenced(&e) && self.find_own_manifest().await? => swap().await?,
                r => r?,
            };
            *self.etag.lock() = Some(v);
            if history {
                *self.owed_version.lock() = Some(m.clone());
                self.store_owed_version().await?;
            }
            Ok(())
        };
        match stored.await {
            Ok(()) => Ok(()),
            Err(e) => {
                if manifest::is_fenced(&e) {
                    self.fence_off();
                } else {
                    // Not stored: the lazy manifest writer must retry it (a dropped or truncated
                    // table would otherwise come back after a crash).
                    self.meta.lock().dirty = true;
                }
                Err(e)
            }
        }
    }

    async fn store_owed_version(&self) -> Result<()> {
        let Some(m) = self.owed_version.lock().clone() else { return Ok(()) };
        manifest::put_version(&self.env.objects, &self.id, &m).await?;
        *self.owed_version.lock() = None;
        Ok(())
    }

    pub(crate) fn is_dirty(&self) -> bool {
        if self.is_fenced() {
            return false;
        }
        let meta = self.meta.lock();
        meta.dirty || self.shipper.completed_seq().saturating_sub(meta.m.after_seq) >= 600
    }

    /// Closed to writes: unloading, unloaded, or an unload that failed and can't be taken back yet.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Unload: flush everything, record a clean manifest, release memory. After an error the
    /// database takes writes again, or stays closed until it can ([`Database::reopen`]).
    pub(crate) async fn close(&self) -> Result<()> {
        if self.is_fenced() {
            self.forget();
            return Ok(());
        }
        self.closed.store(true, Ordering::SeqCst);
        // No compaction may record a manifest once another node could own the database.
        for t in self.tables() {
            t.stop_compactions().await;
        }
        let done = async {
            self.flush_tables().await?;
            self.unnamed.store(true, Ordering::SeqCst);
            self.meta.lock().m.node = None;
            self.write_manifest(false).await
        }
        .await;
        if let Err(e) = done
            && !manifest::is_fenced(&e)
            && !self.reopen().await.is_err_and(|e| manifest::is_fenced(&e))
        {
            return Err(e);
        }
        // Everything is stored, or another node owns it now: there's nothing left to write here, not
        // even for a writer that found the database loaded. One that's waiting goes first.
        let _w = self.write_lock.lock().await;
        self.put_away.store(true, Ordering::SeqCst);
        self.forget();
        Ok(())
    }

    /// Take writes again after an unload that failed or was cut off. If the stored manifest may name
    /// no node, one that does comes first: without it nobody would look for the segments this
    /// node ships from here on, and a crash would lose them. An error leaves the database closed.
    pub(crate) async fn reopen(&self) -> Result<()> {
        if self.is_fenced() {
            return Err(Fenced { db: self.id.clone() }.into());
        }
        if self.unnamed.load(Ordering::SeqCst) {
            self.meta.lock().m.node = Some(self.shipper.node.clone());
            self.write_manifest(false).await?;
            self.unnamed.store(false, Ordering::SeqCst);
        }
        for t in self.tables() {
            t.resume_compactions();
        }
        self.closed.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Let go of the database without writing anything (closed, or fenced).
    pub(crate) fn forget(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.shipper.unregister(&self.id);
        for t in self.tables() {
            for s in &t.state().sstables {
                self.env.cache.forget(s.uid);
            }
        }
    }

    /// Drop manifest versions older than the retention (keeping the newest one before it, so
    /// a restore to the horizon still works), and let segments only they needed go. The manifest is
    /// written first: that fails once another node has the database, whose history it is then.
    pub async fn expire_history(&self) -> Result<usize> {
        let horizon = self.env.now_ms() - self.config().history_retention_ms;
        let (expired, floor) = crate::gc::expired_versions(&self.env.objects, &self.id, horizon).await?;
        if !expired.is_empty() {
            self.write_manifest(false).await?;
        }
        for key in &expired {
            self.env.objects.delete(key).await?;
        }
        if let Some(f) = floor {
            let mut meta = self.meta.lock();
            meta.m.history_floor = meta.m.history_floor.max(f);
            meta.dirty = true;
        }
        Ok(expired.len())
    }

    /// A named snapshot: a copy of the current manifest (`nodetool snapshot`).
    pub async fn snapshot(&self, name: &str) -> Result<()> {
        self.shipper.flush().await?;
        self.write_manifest(false).await?;
        let m = self.manifest();
        let raw = Bytes::from(serde_json::to_vec(&m)?);
        self.env.objects.put(&manifest::snapshot_key(&self.id, name), raw).await
    }

    pub async fn clear_snapshot(&self, name: &str) -> Result<()> {
        self.env.objects.delete(&manifest::snapshot_key(&self.id, name)).await?;
        self.env.objects.delete(&manifest::snapshot_info_key(&self.id, name)).await
    }

    /// Keeps a caller's description beside the snapshot `name` (what the REST API lists after
    /// the database was unloaded); [`Database::clear_snapshot`] deletes it with the snapshot.
    pub async fn put_snapshot_info(&self, name: &str, info: Bytes) -> Result<()> {
        self.env.objects.put(&manifest::snapshot_info_key(&self.id, name), info).await
    }

    /// Every snapshot description, by snapshot name.
    pub async fn snapshot_infos(&self) -> Result<Vec<(String, Bytes)>> {
        let prefix = manifest::snapshot_info_key(&self.id, "");
        let prefix = prefix.trim_end_matches(".json");
        let mut out = Vec::new();
        for (key, _) in self.env.objects.list(prefix).await? {
            let Some(name) = key.strip_prefix(prefix).and_then(|k| k.strip_suffix(".json")) else { continue };
            if let Some(raw) = self.env.objects.get(&key).await? {
                out.push((name.to_string(), raw));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Record what changed in some tables in one manifest version. [`Change::Replaced`]: the frames
    /// so far are never replayed into the table again.
    pub(crate) async fn record_tables(&self, changes: &[(&Table, Change)]) -> Result<()> {
        // Before the tables are looked at: what's below it is in them by then.
        let watermark = self.low_watermark_now();
        let now = self.env.now_ms();
        let mut noted = false;
        {
            let mut meta = self.meta.lock();
            for (t, change) in changes {
                if !meta.m.dropped.contains(&t.id) {
                    t.note_in(meta.m.tables.entry(t.id).or_default(), *change, watermark, now);
                    noted = true;
                }
            }
        }
        if !noted {
            return Ok(());
        }
        self.write_manifest(true).await
    }

    pub fn stats(&self) -> HashMap<TableId, TableStats> {
        self.tables().into_iter().map(|t| (t.id, t.stats())).collect()
    }

    /// The next log position (tests, diagnostics).
    pub fn next_lsn(&self) -> u64 {
        self.log.lock().next_lsn
    }
}

impl SegmentSink for Database {
    fn shipped(&self, seg: SegRef) {
        let mut meta = self.meta.lock();
        meta.m.segments.push(seg);
        meta.dirty = true;
    }
}

impl TableHost for Database {
    fn begin_write(&self, table: TableId, update: &[u8]) -> Result<(u64, u64)> {
        if self.closed.load(Ordering::SeqCst) {
            bail!("database {} is unloaded", self.id);
        }
        let mut head = Vec::with_capacity(32);
        crate::codec::put_uvarint(&mut head, 1);
        head.extend_from_slice(&table.0.to_be_bytes());
        crate::codec::put_uvarint(&mut head, update.len() as u64);
        Ok(self.log_frame_parts(&[&head, update]))
    }

    fn end_write(&self, lsn: u64) {
        self.log.lock().in_flight.remove(&lsn);
    }

    fn wait_durable(&self, generation: u64) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.shipper.wait_stored(generation).await?;
            self.confirm_owner(generation).await
        })
    }

    fn logged(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(self.shipper.wait_appended())
    }

    fn sync_durability(&self) -> bool {
        self.config().durability == Durability::Sync
    }

    fn admit(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let timeout = self.env.write_timeout;
            self.memory.admit(timeout).await?;
            self.shipper.admit(timeout).await?;
            Ok(())
        })
    }

    fn table_changed<'a>(&'a self, table: &'a Table, change: Change) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.record_tables(&[(table, change)]).await })
    }
}
