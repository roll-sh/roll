//! Relation files as Postgres would have them on disk. Every table's heap
//! (`catalog::heapsim`) and btree index (`catalog::btsim`) is modelled alongside the rows
//! written, so pg_relation_size and friends, VACUUM's and ANALYZE's relpages and the
//! planner's size estimates come out as Postgres's do.
//!
//! The models live in the database (`Database::relfiles`); a relation not modelled yet
//! (written before the engine started, or by a path that doesn't report here) is laid out
//! afresh from its rows the first time it is needed.

use super::ExecCtx;
use super::dml::index_values;
use super::scan::decode_table_row;
use crate::catalog::btsim::{Btree, BtreeOpts, InsertHint, Key};
use crate::catalog::heapsim::{self, Heap, InsertMode, Tid, Vis};
use crate::catalog::{Catalog, Table, relsize};
use crate::error::{Error, Result, code};
use crate::sql::expr::Expr;
use crate::sql::plan::BoundIndex;
use crate::storage::keys::{encode_value, index_prefix, prefix_end};
use crate::txn::Database;
use crate::txn::locks::RowLockMode;
use crate::txn::xids::Xids;
use crate::types::{DataType, Value};
use crate::exec::fasthash::{HashMap as FastMap, HashSet as FastSet};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub(crate) mod amkeep;
pub mod btest;
pub mod estkeep;
pub mod estlocks;
mod estpages;
pub mod gistlog;
pub mod kept;
pub mod packed;

/// Tables with more row versions than this aren't modelled (their sizes are estimated).
/// Packed line pointers (`heapsim::lps`) and leaf buffers (`btsim::leaf`) make a modelled
/// row cost well under PostgreSQL's page bytes for it, but keeping a big table's model
/// costs its bulk writes (COPY, DELETE, CREATE INDEX) a model update per row: the limit
/// stays at 400,000 versions until those are cheaper than the estimates' paths. Tests lower
/// it (`with_max_versions`) to take the estimates' paths.
const MAX_VERSIONS: usize = 400_000;

/// `MAX_VERSIONS`, or the operator's `ROLL_MODEL_MAX_VERSIONS` (a higher limit models bigger
/// tables, at the cost above; the size models' measurements compare limits with one binary).
fn default_max_versions() -> usize {
    static N: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| {
        std::env::var("ROLL_MODEL_MAX_VERSIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(MAX_VERSIONS)
    });
    *N
}

thread_local! {
    /// The limit on this thread (`with_max_versions`; 0: `default_max_versions`).
    static MAX_VERSIONS_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with tables of more than `n` row versions too big to model, on this thread (so a
/// test's small tables take the big ones' paths).
#[doc(hidden)]
pub fn with_max_versions<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&MAX_VERSIONS_HERE, n, "sizing::MAX_VERSIONS_HERE");
    f()
}

/// `max_versions`, as a table's estimate keeps it (`EstHeap::limit`).
fn max_limit() -> u32 {
    max_versions().min(u32::MAX as usize) as u32
}

pub(crate) fn max_versions() -> usize {
    match MAX_VERSIONS_HERE.with(|m| m.get()) {
        0 => default_max_versions(),
        n => n,
    }
}

thread_local! {
    /// `DEFER_AFTER` on this thread (`with_defer_after`).
    static DEFER_AFTER_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(DEFER_AFTER) };
}

/// Run `f` with bulk statements modelling their first `n` rows as they go in and the rest
/// when they end (`Defer`), on this thread (usize::MAX: every row as it goes in).
#[doc(hidden)]
pub fn with_defer_after<R>(n: usize, f: impl FnOnce() -> R) -> R {
    let _g = crate::scoped::set(&DEFER_AFTER_HERE, n, "sizing::DEFER_AFTER_HERE");
    f()
}

fn defer_after() -> usize {
    DEFER_AFTER_HERE.with(|m| m.get())
}
/// COPY's multi-insert buffer limits (MAX_BUFFERED_TUPLES, MAX_BUFFERED_BYTES).
pub const COPY_TUPLES: usize = 1000;
pub const COPY_BYTES: usize = 65535;

/// A database's size models, locked per shard of tables. Everything modelled for a table
/// (its heap, its indexes', its TOAST relation's and index's, and the bookkeeping kept by
/// its oid) is in the shard of the table's oid, so writes to different tables don't wait
/// for one lock, and each table's models change in the order its writers take its shard.
/// Nothing locks two shards at once.
pub struct Models {
    shards: Box<[parking_lot::RwLock<RelFiles>]>,
    /// The database's stored TIDs were checked (`tids_checked`).
    tids_checked: std::sync::atomic::AtomicBool,
    /// Signalled when a kept table's models are laid out (`kept::Building`).
    built: (parking_lot::Mutex<()>, parking_lot::Condvar),
    /// A bit per group of table oids, set (for good) before any of them becomes
    /// untracked: `is_estimated` answers most tables without a shard lock, so a scan of a
    /// table doesn't wait behind writers of its shard to learn it is modelled.
    untracked_maybe: [std::sync::atomic::AtomicU64; 16],
    /// A bit per shard where an estimate changed since the last commit took them
    /// (`estkeep`): a commit locks those shards alone, never one another session's statement
    /// may be reading (a heap-order scan ranking its rows holds its table's).
    est_dirty: std::sync::atomic::AtomicU64,
    /// A bit per group of table oids, set (for good) once one of them, too big to model, may
    /// keep a row's lock (`estlocks`): writes past the model look no further for the others.
    locks_maybe: [std::sync::atomic::AtomicU64; 16],
    /// A bit per group of table oids, set (for good) once a VACUUM of one of them, too big to
    /// model, made its visibility map known (`EstHeap::vm`): deletes and index-only scans of
    /// the others look no further.
    vm_maybe: [std::sync::atomic::AtomicU64; 16],
    /// The pages updates past the model changed, for all tables (`estpages`).
    /// When both locks are needed, always take the shard first.
    pages: parking_lot::RwLock<estpages::Record>,
    /// Bytes of the models `kept::build_in_background` laid out for this database.
    laid_out_ahead: std::sync::atomic::AtomicUsize,
    /// The file single leaves are in while memory is short (`packed::leaves_go`).
    leaves: parking_lot::Mutex<Option<std::sync::Arc<crate::catalog::btsim::cell::LeafFile>>>,
    /// Held while a kept table is measured (`kept::pages_of`): one at a time, as each is laid out for a moment.
    measuring: parking_lot::Mutex<()>,
    /// The tables kept and not laid out yet, or being laid out (`RelFiles::kept`, `building`), or packed: what `Database::models` asks.
    saved: std::sync::Arc<Saved>,
}

impl Drop for Models {
    fn drop(&mut self) {
        kept::gone(*self.laid_out_ahead.get_mut());
    }
}

/// (A power of two: hot tables' oids are usually close together, and land in shards of
/// their own.)
const SHARDS: usize = 64;
/// A set of tables that is asked before every use of a model, nearly always to say no: how many of each group of oids are in it
/// (no lock), then the set. Its lock is its own, held for nothing else: whoever asks may hold a shard's.
struct Saved {
    groups: Box<[std::sync::atomic::AtomicU32]>,
    tables: parking_lot::RwLock<FastSet<u32>>,
    /// Those of them whose models can't be read back (`packed::damaged`).
    damaged: parking_lot::Mutex<FastSet<u32>>,
}

impl Default for Saved {
    fn default() -> Saved {
        Saved { groups: (0..1024).map(|_| Default::default()).collect(), tables: Default::default(), damaged: Default::default() }
    }
}

impl Saved {
    fn group(&self, table: u32) -> &std::sync::atomic::AtomicU32 {
        &self.groups[table as usize % self.groups.len()]
    }

    fn has(&self, table: u32) -> bool {
        self.group(table).load(std::sync::atomic::Ordering::Acquire) != 0 && self.tables.read().contains(&table)
    }

    fn is_empty(&self) -> bool {
        self.tables.read().is_empty()
    }

    fn add(&self, table: u32) {
        if self.tables.write().insert(table) {
            self.group(table).fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    fn remove(&self, table: u32) {
        if self.tables.write().remove(&table) {
            self.group(table).fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
    }
}

impl Default for Models {
    fn default() -> Models {
        let saved = std::sync::Arc::<Saved>::default();
        Models {
            shards: (0..SHARDS).map(|_| parking_lot::RwLock::new(RelFiles { saved: saved.clone(), ..Default::default() })).collect(),
            tids_checked: Default::default(),
            built: Default::default(),
            untracked_maybe: Default::default(),
            est_dirty: Default::default(),
            locks_maybe: Default::default(),
            vm_maybe: Default::default(),
            pages: Default::default(),
            laid_out_ahead: Default::default(),
            measuring: Default::default(),
            leaves: Default::default(),
            saved,
        }
    }
}

impl crate::txn::Database {
    /// The lock of the shard with table `table`'s models, those kept at the last clean close or packed since laid out first: every
    /// way to a model that reads or changes it. (Only what asks for such a table's sizes, or for an estimate, which none has, goes
    /// past this.)
    pub fn models(&self, table: u32) -> ModelLock<'_> {
        if packed::fetched() {
            packed::make_room(None);
        }
        ModelLock { db: self, table }
    }
}

/// `Database::models`: a shard's lock which, once held, has the table's models laid out if there are any. (They may be packed
/// at any time while nobody holds it: what one reads and then changes by it is under one lock, or looked up again.)
pub struct ModelLock<'a> {
    db: &'a crate::txn::Database,
    table: u32,
}

impl<'a> ModelLock<'a> {
    fn shard(&self) -> &'a parking_lot::RwLock<RelFiles> {
        self.db.relfiles.of(self.table)
    }

    fn away(&self) -> bool {
        self.db.relfiles.saved.has(self.table)
    }

    pub fn read(&self) -> parking_lot::RwLockReadGuard<'a, RelFiles> {
        loop {
            if self.away() {
                kept::load(self.db, self.table);
            }
            let g = self.shard().read();
            if !self.away() {
                return g;
            }
        }
    }

    pub fn write(&self) -> parking_lot::RwLockWriteGuard<'a, RelFiles> {
        loop {
            if self.away() {
                kept::load(self.db, self.table);
            }
            let mut g = self.shard().write();
            if !self.away() {
                g.changes(self.table);
                return g;
            }
        }
    }

    /// `try_read`, `try_write`: whether the models are here, or can be without waiting for somebody who has them in hand.
    fn here_at_once(&self) -> bool {
        if self.away() {
            return !self.db.relfiles.busy(self.table) && kept::load_at_once(self.db, self.table);
        }
        true
    }

    /// None: somebody has the lock, or the models in hand.
    pub fn try_read(&self) -> Option<parking_lot::RwLockReadGuard<'a, RelFiles>> {
        if !self.here_at_once() {
            return None;
        }
        self.shard().try_read().filter(|_| !self.away())
    }

    pub fn try_write(&self) -> Option<parking_lot::RwLockWriteGuard<'a, RelFiles>> {
        if !self.here_at_once() {
            return None;
        }
        let mut g = self.shard().try_write().filter(|_| !self.away())?;
        g.changes(self.table);
        Some(g)
    }
}

impl RelFiles {
    /// Table `table`'s models are about to be changed: the file they came from isn't theirs any more.
    fn changes(&mut self, table: u32) {
        if !self.clean.is_empty() {
            self.clean.remove(&table);
        }
        if !self.as_kept.is_empty() {
            self.as_kept.remove(&table);
        }
    }

    /// About the memory table `t`'s models take: its heap's, its out-of-line values' and its btrees'.
    fn model_bytes(&self, t: &Table) -> usize {
        let toast = self.toast.get(&t.oid).map_or(0, |x| x.rows.iter().map(|(k, v)| k.len() + v.len() * size_of::<Ext>() + 48).sum());
        let btrees: usize = t.indexes.iter().chain(&t.pkey_index).filter_map(|i| self.btrees.get(i)).map(Btree::bytes).sum();
        self.heaps.get(&t.oid).map_or(0, Heap::bytes) + toast + btrees
    }
}

/// How long somebody waits for a table's models in another's hand (`Models::wait_built`). Packing or laying out the largest takes about
/// a second, some on a machine with too much to do.
const TAKEN_OVER: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 2 } else { 15 });

impl Models {
    /// The shard with table `table`'s models. An index's or a TOAST relation's are in its
    /// table's: pass the table's oid.
    pub fn of(&self, table: u32) -> &parking_lot::RwLock<RelFiles> {
        &self.shards[table as usize % SHARDS]
    }

    fn untracked_bit(table: u32) -> (usize, u64) {
        let h = (table as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54;
        ((h / 64) as usize, 1 << (h % 64))
    }

    /// Table `table` may be untracked (false: it isn't).
    fn maybe_untracked(&self, table: u32) -> bool {
        let (w, b) = Self::untracked_bit(table);
        self.untracked_maybe[w].load(std::sync::atomic::Ordering::Acquire) & b != 0
    }

    /// Table `table` is about to become untracked (`set_estimated`, under its shard's lock).
    fn note_untracked(&self, table: u32) {
        let (w, b) = Self::untracked_bit(table);
        self.untracked_maybe[w].fetch_or(b, std::sync::atomic::Ordering::Release);
    }

    /// Table `table`, too big to model, may keep row locks (false: it doesn't).
    fn maybe_locks(&self, table: u32) -> bool {
        let (w, b) = Self::untracked_bit(table);
        self.locks_maybe[w].load(std::sync::atomic::Ordering::Acquire) & b != 0
    }

    /// Table `table`, too big to model, may have a visibility map known (`EstHeap::vm`).
    fn maybe_vm(&self, table: u32) -> bool {
        let (w, b) = Self::untracked_bit(table);
        self.vm_maybe[w].load(std::sync::atomic::Ordering::Acquire) & b != 0
    }

    /// A VACUUM made table `table`'s map past the model known.
    fn note_vm(&self, table: u32) {
        let (w, b) = Self::untracked_bit(table);
        self.vm_maybe[w].fetch_or(b, std::sync::atomic::Ordering::Release);
    }

    /// Table `table` keeps a row lock past the model (`estlocks`).
    fn note_locks(&self, table: u32) {
        let (w, b) = Self::untracked_bit(table);
        self.locks_maybe[w].fetch_or(b, std::sync::atomic::Ordering::Release);
    }

    /// Every shard, one at a time.
    fn all(&self) -> impl Iterator<Item = &parking_lot::RwLock<RelFiles>> {
        self.shards.iter()
    }

    /// Wait until table `table`'s models are no longer being laid out, or packed, by whoever can't give up (`waits` has who can).
    fn wait_built(&self, db: &Database, table: u32) {
        let _ = self.waits(db, table, || Ok(()));
    }

    /// `wait_built`, or `go_on`'s error.
    ///
    /// Not for ever: nobody knows what holds the other up, a disk that doesn't answer or a fault. After `TAKEN_OVER` its hand is void
    /// (`packed::take_over`).
    #[cold]
    fn waits(&self, db: &Database, table: u32, go_on: impl Fn() -> Result<()>) -> Result<()> {
        let began = std::time::Instant::now();
        while self.busy(table) {
            self.wait_a_moment(table);
            go_on()?;
            if began.elapsed() > TAKEN_OVER {
                packed::take_over(db, table);
                break;
            }
        }
        Ok(())
    }

    /// Whether somebody has table `table`'s models in hand: lays them out, or packs them. (It ends whichever way that somebody goes:
    /// `kept::Building`, `packed::OnTheWay`.)
    fn busy(&self, table: u32) -> bool {
        let rf = self.of(table).read();
        rf.building.contains(&table) || rf.packed.get(&table).is_some_and(packed::Packed::moving)
    }

    fn wait_a_moment(&self, table: u32) {
        let mut g = self.built.0.lock();
        // (Checked again under the mutex the builder signals under; and a timeout, as
        // `kept::forget` clears the mark without a signal.)
        if self.busy(table) {
            self.built.1.wait_for(&mut g, std::time::Duration::from_millis(20));
        }
    }

    fn notify_built(&self) {
        let _g = self.built.0.lock();
        self.built.1.notify_all();
    }
}

/// One shard of a database's models (`Models`): the tables whose oids fall in it.
#[derive(Default)]
pub struct RelFiles {
    // (The maps every model read and write looks a table up in: the fast hasher.)
    heaps: FastMap<u32, Heap>,
    btrees: FastMap<u32, Btree>,
    /// Out-of-line values of each table's rows, by table.
    toast: FastMap<u32, Toast>,
    /// Tables too big to model.
    untracked: FastSet<u32>,
    /// Tables whose models this process dropped (a model built for one of the others is
    /// the first since the database was opened).
    dropped: HashSet<u32>,
    /// Their heaps' estimated sizes.
    estimated: FastMap<u32, EstHeap>,
    /// Their btree indexes' leaves, summarized (`btest`), by index.
    est_btrees: FastMap<u32, btest::BtEst>,
    /// What the store holds of their estimates (`estkeep`), and tables whose records go.
    est_saved: HashMap<u32, estkeep::Saved>,
    est_gone: Vec<u32>,
    /// Estimates of replacement heaps, private until the rewriting transaction commits.
    est_replacing: FastSet<u32>,
    /// Bulk loads (COPY) in progress, by (table, transaction).
    bulk: FastMap<(u32, u64), Bulk>,
    /// Hash indexes: the heap's estimated tuples when each was built (its initial
    /// buckets).
    hash_est: HashMap<u32, f64>,
    /// GIN indexes: the rows (data keys) their build read; rows written later went to the
    /// pending list.
    gin_built: HashMap<u32, Vec<HashSet<Vec<u8>>>>,
    /// GiST point_ops / range_ops indexes' histories (`gistlog`), by index.
    gist_logs: FastMap<u32, Arc<gistlog::GistLog>>,
    /// BRIN indexes: which page ranges have a summary.
    brin: HashMap<u32, BrinRanges>,
    /// The dead tuples the last VACUUM of each table had to keep (what it reports as the
    /// table's dead tuples), until reported.
    vacuum_kept: HashMap<u32, i64>,
    /// Tables whose models the last clean close kept (`kept`), not laid out yet.
    kept: HashSet<u32>,
    /// Kept tables whose models are being laid out (`kept::Building`).
    building: HashSet<u32>,
    /// `Models::saved`, for `kept`, `building` and `packed`.
    saved: std::sync::Arc<Saved>,
    /// Tables whose models are packed (`packed`), or on their way there or back.
    packed: HashMap<u32, packed::Packed>,
    /// The files of models laid out again and only read since: whoever takes the lock to change them removes theirs (`ModelLock`).
    /// With whose models each holds.
    clean: HashMap<u32, (packed::PackedBytes, Vec<u32>)>,
    /// Tables with a kept record in the store.
    kept_stored: HashSet<u32>,
    /// Those whose models came from it and were only read since: the storage and definition it is of (`kept::persist`).
    as_kept: HashMap<u32, (u32, u64)>,
    /// The kept records loaded, by table (a hash: what the close needn't write again).
    kept_hash: HashMap<u32, u64>,
    /// Kept tables' sizes as their records' headers have them (`kept::sizes`; None: the
    /// record has none), read before their models are laid out.
    kept_sizes: HashMap<u32, Option<kept::Sizes>>,
    /// Kept tables' relations by table: each one's main, fsm and vm pages, as somebody asked for them (`kept::pages_of`).
    kept_pages: HashMap<u32, HashMap<u32, [u32; 3]>>,
}

/// A BRIN index's summarized page ranges: those its build covered (the heap's pages then,
/// at least the first range), plus those summarized since, less those desummarized.
#[derive(Clone, Default)]
struct BrinRanges {
    built_blocks: u32,
    added: std::collections::BTreeSet<u32>,
    removed: std::collections::BTreeSet<u32>,
}

impl BrinRanges {
    fn summarized(&self, range: u32, ppr: u32) -> bool {
        let built = self.built_blocks.max(1).div_ceil(ppr);
        self.added.contains(&range) || range < built && !self.removed.contains(&range)
    }
}

/// A table too big to model (`untracked`): its heap's size as Postgres's file would have
/// it, estimated by putting every row version written after the last one (into the space a
/// VACUUM found free first). What the planner's current page count, VACUUM's and ANALYZE's
/// relpages and pg_relation_size read for it. Each version put at the end of the file gets
/// the TID it has in PostgreSQL's (`add_in`), kept for a scan's heap order without
/// rewriting any row: the pages that rows going in in key order started (`runs`), and the
/// TIDs of the versions put out of key order (`moved`).
#[derive(Clone, Default)]
struct EstHeap {
    pages: u32,
    /// The page being filled, its free bytes and its line pointers.
    fill: u32,
    room: usize,
    items: u16,
    /// Free bytes in the pages before it.
    reusable: usize,
    /// The pages record may have slots from VACUUM. After reopen try
    /// the restored map once, then stop looking when it is exhausted.
    search_fsm: bool,
    /// The last inserter's cached FSM page (session, block). A new
    /// session or a relcache invalidation resumes at the next page.
    fsm_target: Option<(u64, u32)>,
    /// Upper bound on retained pages with dead versions. Eviction can
    /// leave it high until VACUUM. At zero, scans skip placement lookups.
    prune_pages: usize,
    /// The pages a bulk extension added at the end and nothing used yet: filled before the
    /// file grows (the free space map has them), as new pages, not as space a VACUUM freed.
    fresh: u32,
    /// The fresh pages are a bulk insert's that skipped the free space map (a rewrite,
    /// CREATE TABLE AS): until a VACUUM records them, a writer with no page of its own
    /// finds none of them but the file's last (RelationGetBufferForTuple's nblocks - 1).
    skip_fsm: bool,
    order: EstOrder,
    /// Versions placed (`placed`): what a scan that found the order checks is unchanged.
    writes: u64,
    /// The fill page was taken by a bulk load (whose state keeps it as its target).
    fill_bulk: bool,
    /// The transaction whose bulk load took the fill page, while its state is in
    /// `RelFiles::bulk` (`CopyLoad`'s drop clears it): its rows needn't look the state up.
    fill_owner: Option<u64>,
    /// The last update's new version stayed on its old one's page (`add_in`).
    in_place: bool,
    /// The key of the first row put on the fill page while rows went in in key order: the
    /// rows of that key and after are on it.
    fill_key: Option<Vec<u8>>,
    /// The last page left that rows filled in key order (`fill_key`), with its room: an
    /// update of one of its rows keeps the new version on it while it has room (heap_update).
    tail: Option<Tail>,
    /// Where rows that went in in key order without a stored TID begin each page: (the
    /// first one's key, the page, its line pointer). A row's place is the last run at or
    /// before its key, its offset counted from there in storage order.
    runs: Vec<(Vec<u8>, u32, u16)>,
    /// Where the last run's next row goes: a row that goes in anywhere else begins a run of its
    /// own (another version took the line pointers between, as an update's new version on the
    /// page being filled does). None: not known (a restart), and the next row begins one.
    run_next: Option<Tid>,
    /// The TIDs of versions put out of key order (an update's new version), by a hash of
    /// their rows' keys (`key_hash`), at most `moved_max`.
    moved: HashedMap<Tid>,
    /// Each page's line pointers and free bytes as the page being filled left it (`add_in`),
    /// by page, the first `LEFT_MAX` (`u16::MAX` line pointers: not known): an update's or
    /// delete's page entering the pages record (`estpages`) starts from them, not from a
    /// guess of rows like the new version, which a page of narrower rows has more of (one
    /// took a line pointer another row had: two rows of one ctid).
    left: Vec<(u16, u16)>,
    /// Changed since the last commit took it (`estkeep`), and what changed.
    dirty: bool,
    log: estkeep::Log,
    /// Its fields as last made durable (None: never, or not since a temporary or unlogged
    /// table's changes were dropped: the next record is a full one).
    sent: Option<estkeep::Sent>,
    /// The model's limit the table was too big for (`max_versions` then): a build with a
    /// higher one models it instead of using its kept estimate.
    limit: u32,
    /// Rows whose latest version has a lock's xmax (`estlocks`), by their keys' hashes.
    locks: estlocks::Locks,
    /// The pages a lazy VACUUM could not mark all-visible. Keep its
    /// exceptions until the next VACUUM, even if a scan prunes the page.
    /// None before VACUUM or after a write invalidates this in-memory map.
    vm: Option<Arc<[u32]>>,
}

/// A map keyed by hashes already mixed (`key_hash`): used as they are.
type HashedMap<V> = std::collections::HashMap<u64, V, std::hash::BuildHasherDefault<Hashed>>;

#[derive(Default)]
struct Hashed(u64);

impl std::hash::Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, b: &[u8]) {
        for &x in b {
            self.0 = self.0.rotate_left(8) ^ x as u64;
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

/// A row key's hash for `EstHeap::moved` (64 bits: a clash puts one row out of place). The
/// estimate's records keep these (`estkeep`), so it is the same in every process and build,
/// not seeded per process as `fasthash`'s is: a change to it needs a new record tag.
fn key_hash(key: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = 0x243f_6a88_85a3_08d3u64 ^ key.len() as u64;
    let mut add = |w: u64| {
        let m = u128::from(h ^ w) * u128::from(K);
        h = m as u64 ^ (m >> 64) as u64;
    };
    let (words, rest) = key.as_chunks::<8>();
    for w in words {
        add(u64::from_le_bytes(*w));
    }
    if !rest.is_empty() {
        let mut w = [0u8; 8];
        w[..rest.len()].copy_from_slice(rest);
        add(u64::from_le_bytes(w));
    }
    h ^= h >> 32;
    h = h.wrapping_mul(K);
    h ^ (h >> 29)
}

/// The versions out of key order an estimate keeps the TIDs of (about 20 bytes each, 40 MB
/// at most a table): past them its rows come as stored (`EstOrder::Unplaced`).
fn moved_max() -> usize {
    1 << 21
}

/// The pages whose line pointers an estimate keeps (`EstHeap::left`): 4 bytes each, 8 MiB
/// at most (16 GiB of heap). Past them a page entering the pages record is taken as full.
const LEFT_MAX: usize = 1 << 21;

/// A page an `EstHeap` left with room, its rows those from `key` on.
#[derive(Clone)]
struct Tail {
    page: u32,
    room: usize,
    items: u16,
    key: Vec<u8>,
}

/// The bulk loads in progress of a shard (`RelFiles::bulk`) and the writer's (table,
/// transaction): its state, when it is one (`EstHeap::add_in`).
type BulkOf<'a> = (&'a mut FastMap<(u32, u64), Bulk>, (u32, u64));

/// What an `EstHeap` places: a new row (its key, when known) or an update's new version
/// (the old one's key).
#[derive(Clone, Copy)]
enum Put<'a> {
    Row(Option<&'a [u8]>),
    Update(&'a [u8]),
    /// An UPDATE that already tried the old page and the free space map.
    Moved,
}

/// Whether the rows of a table too big to model are stored in its heap order
/// (`EstHeap::order`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum EstOrder {
    /// As stored (by key) is as in its heap: every version went in at the end, in key order.
    InOrder,
    /// Not: a version went in out of key order (an update's new one at the end), and the
    /// estimate places every row (`EstHeap::rank`). A scan in heap order sorts by it.
    Placed,
    /// Some version's place isn't known (e.g. the estimate reached
    /// its limit on moved versions). Rows come as stored.
    #[default]
    Unplaced,
}

impl EstHeap {
    fn from_heap(h: &Heap) -> EstHeap {
        let fresh = h.trailing_fresh();
        let pages = h.nblocks();
        let order = if h.unstamped {
            EstOrder::Unplaced
        } else if h.in_key_order() {
            EstOrder::InOrder
        } else {
            EstOrder::Placed
        };
        // (The page being filled is the last one used: a load going on fills it first.)
        let fill = pages.saturating_sub(fresh + 1);
        // (Its bytes between line pointers and tuples, as `add_in` counts `room`: PageGetHeapFreeSpace
        // is a line pointer short of them, and the page left later carried it to `left`.)
        let (room, items) = h.page_bytes(fill);
        // (The pages before it as the model has them, exactly: their bytes between line
        // pointers and tuples, as `add_in`'s `room` counts them, not PageGetHeapFreeSpace's.)
        let left = (0..fill.min(LEFT_MAX as u32))
            .map(|p| {
                let (room, items) = h.page_bytes(p);
                (items, room.min(u16::MAX as usize) as u16)
            })
            .collect();
        EstHeap {
            left,
            pages,
            fill,
            room,
            items,
            reusable: 0,
            search_fsm: false,
            fsm_target: None,
            prune_pages: 0,
            fresh,
            order,
            writes: 0,
            fill_bulk: fresh > 0,
            skip_fsm: false,
            fill_owner: None,
            in_place: false,
            fill_key: None,
            tail: None,
            runs: Vec::new(),
            run_next: None,
            moved: HashedMap::default(),
            dirty: false,
            log: estkeep::Log::default(),
            sent: None,
            limit: 0,
            locks: Default::default(),
            vm: None,
        }
    }

    /// A tuple of `len` bytes written (RelationGetBufferForTuple keeps a page's fillfactor
    /// free for updates; a new page takes any tuple). None if an already
    /// unplaced heap drew on its estimate of free space.
    fn add(&mut self, len: usize, fillfactor: usize) -> Option<Tid> {
        self.add_in(len, fillfactor, None, Put::Row(None))
    }

    /// `add` for a bulk insert (`bi`: its state): a new page past the fresh ones extends
    /// the file as far as the bulk insert has extended it so far (RelationAddBlocks), the
    /// pages past the first fresh.
    fn add_in(&mut self, len: usize, fillfactor: usize, mut bulk: Option<BulkOf>, put: Put) -> Option<Tid> {
        // (heap_insert and heap_update clear the page's all-visible bit: `vm`.)
        self.vm = None;
        let need = heapsim::maxalign(len) + heapsim::ITEM_ID;
        // The space measured by packing live rows afresh can be split
        // over many pages. Once the actual page search failed, place the
        // version at the end instead of losing every row's known TID.
        if self.reusable >= need && self.order == EstOrder::Unplaced {
            self.reusable -= need;
            return None;
        }
        let full = |items: u16| items as usize >= relsize::MAX_HEAP_TUPLES;
        self.in_place = matches!(put, Put::Update(_));
        // heap_update keeps a new version on its old one's page when that has room (no
        // fillfactor for it): the page being filled, or the tail, for a row of theirs.
        if let Put::Update(old) = put {
            if self.fill_key.as_deref().is_some_and(|k| old >= k) && need <= self.room && !full(self.items) {
                self.room -= need;
                self.items += 1;
                return Some((self.fill, self.items));
            }
            if let Some(t) = &mut self.tail
                && old >= &t.key[..]
                && need <= t.room
                && !full(t.items)
            {
                t.room -= need;
                t.items += 1;
                return Some((t.page, t.items));
            }
        }
        self.in_place = false;
        // (The bulk load's state, looked up only when it decides something.)
        fn state<'a>(bulk: &'a mut Option<BulkOf>) -> Option<&'a mut heapsim::Bistate> {
            let (m, k) = bulk.as_mut()?;
            m.get_mut(k)?.mode.bistate.as_mut()
        }
        let reserve = heapsim::BLCKSZ * (100 - fillfactor.min(100)) / 100;
        // (A writer other than the bulk load filling the page has no target page of its own:
        // the free space map gives it the bulk extension's fresh pages first.)
        let writer = bulk.as_ref().map(|b| b.1.1);
        let leave = self.fill_bulk
            && self.fresh > 0
            && (self.fill_owner.is_none() || self.fill_owner != writer)
            && state(&mut bulk).is_none();
        if leave || self.pages == 0 || need + reserve > self.room || full(self.items) {
            let is_bulk = state(&mut bulk).is_some();
            // (The page it leaves, and the tail a new one replaces, as they are now.)
            if self.pages > 0 {
                self.note_left(self.fill, self.items, self.room);
            }
            if self.fill_key.is_some()
                && let Some(t) = self.tail.take()
            {
                self.note_left(t.page, t.items, t.room);
            }
            if let Some(key) = self.fill_key.take() {
                self.tail = Some(Tail { page: self.fill, room: self.room, items: self.items, key });
            }
            if self.skip_fsm && is_bulk {
                // (A bulk insert of its own goes on as one into fresh pages would.)
                self.skip_fsm = false;
            }
            if self.skip_fsm {
                // (A writer without a target page: the last page while the load's
                // extension left it new; else, or one whose target is full, a new one.)
                if leave && self.fresh > 0 && self.fill + 1 < self.pages {
                    self.fill = self.pages - 1;
                    self.fresh -= 1;
                } else {
                    self.fill = self.pages;
                    self.pages += 1;
                }
            } else if self.fresh > 0 {
                // (The next fresh page.)
                self.fill = self.pages - self.fresh;
                self.fresh -= 1;
            } else {
                let by = state(&mut bulk).map_or(1, |b| b.extend()) as u32;
                self.fill = self.pages;
                self.pages += by;
                self.fresh = by - 1;
            }
            self.room = heapsim::BLCKSZ - heapsim::PAGE_HEADER;
            self.items = 0;
            self.fill_bulk = is_bulk;
            self.fill_owner = if is_bulk { writer } else { None };
            self.fill_key = match put {
                Put::Row(Some(k)) if self.order == EstOrder::InOrder => Some(k.to_vec()),
                _ => None,
            };
        }
        self.room = self.room.saturating_sub(need);
        self.items += 1;
        Some((self.fill, self.items))
    }

    /// Reusing a line pointer puts the new row out of key order. Record
    /// its own TID, and start a new run at the next append because this
    /// row consumed a row id without extending the previous run.
    fn insert(&mut self, db: &Database, bulk: BulkOf<'_>, key: &[u8], len: usize, fillfactor: usize, rowid: bool) {
        if self.search_fsm && self.order != EstOrder::Unplaced {
            let (_, (table, _)) = bulk;
            let tid = db.relfiles.pages.write().fsm_page(self, table, len, fillfactor, None);
            if let Some(tid) = tid {
                self.reusable = self.reusable.saturating_sub(heapsim::maxalign(len) + heapsim::ITEM_ID);
                self.run_next = None;
                self.in_place = false;
                self.placed(key, Some(tid), false);
                return;
            }
            self.search_fsm = false;
        }
        let tid = self.add_in(len, fillfactor, Some(bulk), Put::Row(Some(key)));
        self.placed(key, tid, rowid);
    }

    /// The version under `key` went in at `tid` (None: not placed).
    /// Appends extend the current run. Other writes have their own TID.
    fn placed(&mut self, key: &[u8], tid: Option<Tid>, appended: bool) {
        self.writes += 1;
        self.vm = None;
        let Some(tid) = tid else {
            self.unplace();
            return;
        };
        if self.order == EstOrder::Unplaced {
            return;
        }
        // (A key past every other's at the end of the file: the run's next row, counted on,
        // when it went in at the run's next line pointer.)
        if appended {
            let on = self.runs.last().is_some_and(|r| r.1 == tid.0) && self.run_next == Some(tid);
            self.run_next = Some((tid.0, tid.1 + 1));
            if !on {
                // (As many as `moved` keeps at most: past them the rows come as stored.)
                if self.runs.len() >= moved_max() {
                    self.unplace();
                    return;
                }
                self.runs.push((key.to_vec(), tid.0, tid.1));
            }
            return;
        }
        self.order = EstOrder::Placed;
        if self.moved.len() >= moved_max() {
            self.unplace();
            return;
        }
        let h = key_hash(key);
        self.moved.insert(h, tid);
        self.log.moved.push((h, tid));
    }

    /// Page `page` was left with `items` line pointers and `room` free bytes (`left`).
    fn note_left(&mut self, page: u32, items: u16, room: usize) {
        let p = page as usize;
        if p >= LEFT_MAX {
            return;
        }
        if self.left.len() <= p {
            self.left.resize(p + 1, (u16::MAX, 0));
        }
        self.left[p] = (items, room.min(u16::MAX as usize) as u16);
        self.log.left.push(page);
    }

    /// Page `page`'s line pointers and free bytes as the page being filled left it, when known
    /// (`left`; the page being filled's and the tail's as they are now).
    fn page_left(&self, page: u32) -> Option<(u16, u16)> {
        if self.pages > 0 && page == self.fill {
            return Some((self.items, self.room.min(u16::MAX as usize) as u16));
        }
        if let Some(t) = self.tail.as_ref().filter(|t| t.page == page) {
            return Some((t.items, t.room.min(u16::MAX as usize) as u16));
        }
        self.left.get(page as usize).copied().filter(|l| l.0 != u16::MAX)
    }

    /// A version whose place isn't known: the rows come as stored from now on.
    fn unplace(&mut self) {
        self.order = EstOrder::Unplaced;
        self.runs = Vec::new();
        self.run_next = None;
        self.moved = HashedMap::default();
        self.log = estkeep::Log { reset: true, ..Default::default() };
    }

    /// Reused offsets interleave with the original rows. Counting just
    /// the surviving rows would move each one past a hole up a slot.
    fn rank_in_run(&self, key: &[u8], i: usize, last: &mut Option<Tid>, rowid: bool) -> Tid {
        let (_, page, off) = &self.runs[i];
        let tid = if rowid && let Some(tid) = self.offset_in_run(key, i) {
            tid
        } else {
            match *last {
                Some((p, o)) if p == *page && o >= *off => (p, o + 1),
                _ => (*page, *off),
            }
        };
        *last = Some(tid);
        tid
    }

    /// The place of a row without a stored TID. For a table without
    /// row ids, count offsets from the previous row of the same run.
    fn rank(&self, key: &[u8], last: &mut Option<Tid>, rowid: bool) -> Option<Tid> {
        if let Some(t) = self.moved.get(&key_hash(key)) {
            return Some(*t);
        }
        let i = self.runs.partition_point(|r| r.0.as_slice() <= key).checked_sub(1)?;
        Some(self.rank_in_run(key, i, last, rowid))
    }

    /// `rank` for rows that come one after another in storage order (`estimated_ranks`):
    /// `run` is the run the row before was found in (any number past them: none yet), and
    /// the row's own is looked for from there on, its key being at or after that row's. A
    /// key before that run's (rows not in key order) is searched for as `rank` does.
    fn rank_on(&self, key: &[u8], last: &mut Option<Tid>, run: &mut usize, rowid: bool) -> Option<Tid> {
        if !self.moved.is_empty()
            && let Some(t) = self.moved.get(&key_hash(key))
        {
            return Some(*t);
        }
        let mut i = *run;
        if self.runs.get(i).is_none_or(|r| r.0.as_slice() > key) {
            i = self.runs.partition_point(|r| r.0.as_slice() <= key).checked_sub(1)?;
        } else {
            while self.runs.get(i + 1).is_some_and(|r| r.0.as_slice() <= key) {
                i += 1;
            }
        }
        *run = i;
        Some(self.rank_in_run(key, i, last, rowid))
    }

    fn offset_in_run(&self, key: &[u8], i: usize) -> Option<Tid> {
        use crate::storage::keys::rowid_of as rowid;
        let (first, page, off) = &self.runs[i];
        let o = i64::from(*off).checked_add(rowid(key)?.checked_sub(rowid(first)?)?)?;
        (1..=relsize::MAX_HEAP_TUPLES as i64).contains(&o).then_some((*page, o as u16))
    }

    /// The TID of row `key` of a table keyed by row ids (its key the table's prefix and an
    /// int8): a version put out of key order has its own (`moved`); a row of a run is at the
    /// run's first line pointer plus the row ids between them, as the ids were given in the
    /// order the rows went in (one sequence a table, no cache) and PostgreSQL never moves a
    /// line pointer (deleted rows' stay used or unused in place). None: not placed.
    fn rowid_tid(&self, key: &[u8]) -> Option<Tid> {
        if self.order == EstOrder::Unplaced {
            return None;
        }
        if let Some(t) = self.moved.get(&key_hash(key)) {
            return Some(*t);
        }
        let i = self.runs.partition_point(|r| r.0.as_slice() <= key).checked_sub(1)?;
        self.offset_in_run(key, i)
    }

    /// `rowid_tid` of a row the caller found not in `moved`, its run looked for at `hint` and
    /// the one after first (the previous row's: a bulk DELETE's rows come in key order), then
    /// searched; `hint` is left at the row's run.
    fn run_tid(&self, key: &[u8], hint: &mut usize) -> Option<Tid> {
        if self.order == EstOrder::Unplaced {
            return None;
        }
        let holds = |i: usize| {
            self.runs.get(i).is_some_and(|r| r.0.as_slice() <= key) && self.runs.get(i + 1).is_none_or(|n| key < n.0.as_slice())
        };
        let i = match (holds(*hint), holds(*hint + 1)) {
            (true, _) => *hint,
            (_, true) => *hint + 1,
            _ => self.runs.partition_point(|r| r.0.as_slice() <= key).checked_sub(1)?,
        };
        *hint = i;
        self.offset_in_run(key, i)
    }
}

/// A batch can share one answer unless VACUUM left a partial map.
pub(super) fn estimated_visibility(t: u32, db: &Database) -> Option<bool> {
    if !db.relfiles.maybe_vm(t) {
        return Some(false);
    }
    match db.relfiles.of(t).read().estimated.get(&t).and_then(|e| e.vm.as_deref()) {
        None => Some(false),
        Some([]) => Some(true),
        Some(_) => None,
    }
}

pub fn estimated_all_visible(t: u32, db: &Database) -> bool {
    estimated_visibility(t, db) == Some(true)
}

pub(super) fn estimated_entry_visible(t: u32, key: &[u8], ctx: &ExecCtx) -> bool {
    entry_visible(t, key, &mut 0, &ctx.sess.db, || ctx.snapshot().map(|s| s.ts()))
}

fn entry_visible(t: u32, key: &[u8], run: &mut usize, db: &Database, ts: impl FnOnce() -> Option<u64>) -> bool {
    let files = &db.relfiles;
    if !files.maybe_vm(t) {
        return false;
    }
    let pending = {
        let rf = files.of(t).read();
        let Some(e) = rf.estimated.get(&t) else { return false };
        let Some(pages) = &e.vm else { return false };
        let Some(&first) = pages.first() else { return true };
        // A prefix loaded before the heap crossed the model limit can
        // precede every affected page. Its TIDs are in the rows only.
        if e.order == EstOrder::InOrder && e.runs.first().is_some_and(|(k, page, _)| key < k.as_slice() && *page < first) {
            return true;
        }
        if let Some(page) = e.scan_page(key, run, files) {
            return pages.binary_search(&page).is_err();
        }
        pages.clone()
    };
    // A partial map and no placement in the estimate. Read the stored
    // header at the scan snapshot, without holding either model lock.
    let Some(ts) = ts() else { return false };
    let Ok(Some((_, Some(row)))) = db.store.get_version_raw(key, ts) else { return false };
    super::scan::stored_tid(&row).is_some_and(|(page, _)| pending.binary_search(&page).is_err())
}

/// The ctid of row `key` of table `table` too big to model, keyed by row ids, when its
/// estimate places it (`EstHeap::rowid_tid`).
pub fn estimated_ctid(table: u32, key: &[u8], db: &Database) -> Option<Tid> {
    if !db.relfiles.maybe_untracked(table) {
        return None;
    }
    db.relfiles.of(table).read().estimated.get(&table)?.rowid_tid(key)
}

/// A statement waits here, as it locks or opens table `t`, while somebody has the table's models in hand, so that it hears a cancel
/// and its timeouts (`go_on`'s error): whoever asks for the models later has no way to give up (`Models::wait_built`).
#[inline]
pub fn in_nobodys_hand(t: u32, db: &Database, go_on: impl Fn() -> Result<()>) -> Result<()> {
    if db.relfiles.saved.has(t) { db.relfiles.waits(db, t, go_on) } else { Ok(()) }
}

/// `in_nobodys_hand` for a statement that has the table's lock.
#[inline]
pub fn opens(t: u32, ctx: &ExecCtx) -> Result<()> {
    in_nobodys_hand(t, &ctx.sess.db, || ctx.check_now())
}

/// Whether table `t` is too big to model (its sizes are estimates).
pub fn is_estimated(t: u32, db: &Database) -> bool {
    db.relfiles.maybe_untracked(t) && db.relfiles.of(t).read().untracked.contains(&t)
}

/// Whether table `t` is modelled and within the model's size (a bulk load can leave a
/// bigger table modelled until something checks it).
pub fn within_model(t: u32, db: &Database) -> bool {
    let rf = db.models(t).read();
    !rf.untracked.contains(&t) && rf.heaps.get(&t).is_some_and(|h| h.versions() <= max_versions())
}

/// VACUUM, ANALYZE or CREATE INDEX measured an untracked table's live rows at `live` pages
/// packed afresh: the space beyond them is free for new row versions. Its estimated pages
/// (the file doesn't shrink), None when it is modelled.
pub fn measured_live(t: u32, live: u32, db: &Database) -> Option<u32> {
    let mut rf = db.models(t).write();
    let e = rf.estimated.get_mut(&t)?;
    e.pages = e.pages.max(live);
    e.reusable = (e.pages - live) as usize * (heapsim::BLCKSZ - heapsim::PAGE_HEADER);
    // (Its new pages are in the free space map now.)
    e.skip_fsm = false;
    estkeep::touched(db, t, e);
    Some(e.pages)
}

struct Bulk {
    mode: InsertMode,
    /// The statement's rows past its first `DEFER_AFTER`, modelled when it ends (None: as
    /// they go in).
    defer: Option<Defer>,
}

/// How many rows a bulk statement models as they go in before it defers the rest.
const DEFER_AFTER: usize = 10_000;

/// A big statement's rows past its first `DEFER_AFTER`, waiting to be modelled as they went
/// in (COPY's multi-insert batches, or single inserts), when it ends. Nothing reads the
/// model of the table meanwhile (the statement runs no BEFORE ROW trigger, nothing volatile
/// and nothing reading the table: `Deferral`). A statement taking the table past the
/// model's size stops modelling it once it does (as `check_size` would), without putting
/// in, and stamping the TIDs of, the rows a model of that size drops anyway.
#[derive(Default)]
struct Defer {
    /// COPY's multi-inserts (else single inserts).
    multi: bool,
    /// Rows modelled as they went in.
    modelled: usize,
    /// In order: a multi-insert batch each, or (single inserts) one of every row.
    batches: Vec<Vec<Pending>>,
    rows: usize,
    xid: u64,
    cid: u32,
}

impl Defer {
    /// Whether the statement's next rows wait.
    fn deferring(&self) -> bool {
        self.modelled >= defer_after()
    }
}

#[derive(Default)]
struct Batch {
    rows: Vec<Pending>,
    bytes: usize,
    /// A row of it failed its unique or exclusion check (`CopyLoad::clashed`): the rows
    /// after it wait without index entries.
    clashed: bool,
    /// Rows of a table past the model's size waiting to go into its estimates together
    /// (`Past`).
    past: Past,
}

/// A COPY's rows past the model (`untracked_write`'s inserts, nothing out of line), up to
/// `PAST_ROWS` of them, then placed in the table's estimates under one lock, in their order
/// (`place_past`): each its key's end in `keys`, its tuple's length and its btree entries.
#[derive(Default)]
struct Past {
    keys: Vec<u8>,
    rows: Vec<(u32, u32, EstEntries)>,
    /// The table's heap fillfactor, and whether it is keyed by row ids (each row's key past
    /// every other's), from the first row.
    fillfactor: usize,
    rowid: bool,
}

/// Rows `Past` holds before they are placed.
const PAST_ROWS: usize = 256;

/// The rows `past` holds placed in table `table`'s estimates (transaction `txn`'s load) as
/// `untracked_write` places an insert's: the heap's (`add_in`, `placed`), then the btrees'.
fn place_past(db: &Database, table: u32, txn: u64, past: &mut Past) {
    if past.rows.is_empty() {
        return;
    }
    let mut rf = db.models(table).write();
    let RelFiles { estimated, bulk, est_btrees, .. } = &mut *rf;
    if let Some(e) = estimated.get_mut(&table) {
        let mut at = 0;
        for &(end, len, _) in &past.rows {
            let key = &past.keys[at..end as usize];
            at = end as usize;
            e.insert(db, (bulk, (table, txn)), key, len as usize, past.fillfactor, past.rowid);
        }
        estkeep::touched(db, table, e);
    }
    for (_, _, entries) in past.rows.drain(..) {
        for (ix, key, size, dup) in entries {
            if let Some(b) = est_btrees.get_mut(&ix) {
                b.insert(key, size, dup);
            }
        }
    }
    past.keys.clear();
}

/// A COPY's multi-insert buffer: by database instance, table and transaction.
type BatchKey = (u64, u32, u64);

thread_local! {
    /// The multi-insert buffers of the COPYs running on this thread (`CopyLoad`): a row
    /// waits in its load's without the shard's lock, the xid horizon or a catalog lookup,
    /// and the batch goes in at once (`CopyLoad::flush`).
    static BATCHES: std::cell::RefCell<Vec<(BatchKey, Batch)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `f` on the multi-insert buffer under `key`, if this thread has one.
fn with_batch<R>(key: BatchKey, f: impl FnOnce(&mut Batch) -> R) -> Option<R> {
    BATCHES.with(|b| b.borrow_mut().iter_mut().find(|(k, _)| *k == key).map(|(_, b)| f(b)))
}

// Keep the single primary key of a typical inserted row inline, even in a COPY batch.
type InsertEntries = smallvec::SmallVec<[(u32, Key); 1]>;

/// A buffered row: its heap tuple's length, its out-of-line values and its btree entries.
struct Pending {
    key: Vec<u8>,
    len: usize,
    exts: Vec<NewExt>,
    entries: InsertEntries,
    /// Its GiST indexes' entries (`gist_entries`).
    gist: Vec<(u32, Option<crate::catalog::gistsim::Key>)>,
}

/// A value a row's tuple stores out of line: its column, the bytes saved in TOAST chunks
/// and a fingerprint of the value (an UPDATE that keeps it keeps the chunks).
#[derive(Clone, Debug)]
pub struct NewExt {
    col: usize,
    bytes: usize,
    sig: u64,
}

/// A saved out-of-line value: its chunk_id and chunk count.
#[derive(Clone, Debug)]
struct Ext {
    col: usize,
    id: u64,
    bytes: usize,
    sig: u64,
}

impl Ext {
    fn chunks(&self) -> u32 {
        self.bytes.div_ceil(TOAST_CHUNK) as u32
    }
}

/// A table's TOAST values, by the row they belong to.
#[derive(Default)]
struct Toast {
    next_id: u64,
    ids: FastMap<u32, ToastSource>,
    rows: FastMap<Vec<u8>, Vec<Ext>>,
}

/// TOAST_TUPLE_THRESHOLD and TOAST_TUPLE_TARGET.
pub(crate) const TOAST_THRESHOLD: usize = 2032;
/// TOAST_TUPLE_TARGET_MAIN.
const TOAST_TARGET_MAIN: usize = 8160;
/// TOAST_MAX_CHUNK_SIZE.
const TOAST_CHUNK: usize = 1996;
/// An on-disk TOAST pointer (a 1-byte header and varatt_external).
const TOAST_POINTER: usize = 18;

/// A storage parameter's value.
fn option(opts: &[String], name: &str) -> Option<String> {
    opts.iter().find_map(|o| {
        let (k, v) = o.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().trim_matches('\'').to_string())
    })
}

/// A table's fillfactor (percent). (Read per row a load or an UPDATE past the model writes:
/// the last options read on this thread and their answer are kept, compared by their text,
/// so an ALTER TABLE ... SET or RESET is read at once.)
pub fn heap_fillfactor(t: &Table) -> usize {
    if t.options.is_empty() {
        return 100;
    }
    thread_local! {
        static LAST: std::cell::RefCell<(Vec<String>, usize)> = const { std::cell::RefCell::new((Vec::new(), 100)) };
    }
    if let Some(ff) = LAST.with(|l| {
        let l = l.borrow();
        (l.0 == t.options).then_some(l.1)
    }) {
        return ff;
    }
    let ff = fillfactor_of(&t.options);
    LAST.with(|l| *l.borrow_mut() = (t.options.clone(), ff));
    ff
}

/// `heap_fillfactor` of table options `options`.
fn fillfactor_of(options: &[String]) -> usize {
    // (Another option is passed over by its first bytes, not split and trimmed.)
    options
        .iter()
        .find_map(|o| {
            if !o.trim_start().as_bytes().get(..10).is_some_and(|k| k.eq_ignore_ascii_case(b"fillfactor")) {
                return None;
            }
            let (k, v) = o.split_once('=')?;
            k.trim().eq_ignore_ascii_case("fillfactor").then(|| v.trim().trim_matches('\''))
        })
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
}

/// A table's toast_tuple_target, when set.
pub fn toast_tuple_target(t: &Table) -> Option<usize> {
    option(&t.options, "toast_tuple_target").and_then(|v| v.parse().ok())
}

/// How a btree index behaves (None: another access method, exactly when its method isn't
/// "btree": per-row paths test that without parsing the options).
pub(crate) fn btree_opts(bix: &BoundIndex) -> Option<BtreeOpts> {
    let ix = &bix.index;
    if ix.method != "btree" {
        return None;
    }
    let dedup_on = option(&ix.options, "deduplicate_items").is_none_or(|v| {
        !matches!(
            v.to_ascii_lowercase().as_str(),
            "off" | "false" | "0" | "no" | "of"
        )
    });
    Some(BtreeOpts {
        nkey: bix.keys.len(),
        unique: ix.unique,
        nulls_not_distinct: ix.nulls_not_distinct,
        dedup: dedup_on
            && ix.include.is_empty()
            && bix.keys.iter().all(|k| relsize::equal_image(&k.ty()))
            // (btvarstrequalimage: not under a nondeterministic collation.)
            && bix.colls.iter().flatten().all(|k| k.coll.deterministic),
        fillfactor: option(&ix.options, "fillfactor")
            .and_then(|v| v.parse().ok())
            .unwrap_or(90),
    })
}

/// A TOAST table's index: (chunk_id, chunk_seq), unique.
fn toast_index_opts() -> BtreeOpts {
    BtreeOpts {
        nkey: 2,
        unique: true,
        nulls_not_distinct: false,
        dedup: true,
        fillfactor: 90,
    }
}

fn toast_key(id: u64, seq: u32) -> Vec<u8> {
    let mut k = id.to_be_bytes().to_vec();
    k.extend_from_slice(&seq.to_be_bytes());
    k
}

fn toast_index_key(id: u64, seq: u32) -> Key {
    Key::new(&[id.to_be_bytes().to_vec(), seq.to_be_bytes().to_vec()], &[16, 16])
}

/// A TOAST chunk tuple's t_len: (chunk_id oid, chunk_seq int4, chunk_data bytea).
fn chunk_len(bytes: usize, seq: u32) -> usize {
    let size = (bytes - seq as usize * TOAST_CHUNK).min(TOAST_CHUNK);
    32 + if size <= 126 { 1 + size } else { 4 + size }
}

/// The compression method each stored value was compressed with, by table, column and the
/// value's signature: a compressed datum is copied as it is (into another table, a new
/// version), so it keeps the method it got then, whatever the column's is now. Each value's
/// entries are per stored row (`RowId`): rows of the same content stored apart keep their
/// own methods.
/// (By database too, `Database::instance`: table oids, transaction ids and row keys repeat
/// across the engines and stores of a process.)
#[allow(clippy::type_complexity)]
static METHODS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<(u64, u32, usize, u64), Vec<(RowId, char)>>>,
> = std::sync::LazyLock::new(Default::default);

/// The database of the statement running on this thread (`METHODS`'s key).
fn methods_db() -> u64 {
    crate::session::current::with_current(|ctx| ctx.sess.db.instance).unwrap_or(0)
}

/// Which stored row a value is in: the version's xmin and, when known, the row's key.
type RowId = (u64, Option<Arc<[u8]>>);

/// A keyed read identifies the exact row version. Even the same bytes
/// written by the same transaction can be plain in one row and compressed
/// in another. Only reads without a key need the fallback by xmin.
fn method_of(e: &[(RowId, char)], at: Option<&RowId>) -> Option<char> {
    if let Some(id @ (_, Some(_))) = at {
        return e.iter().rev().find(|(row, _)| row == id).map(|(_, c)| *c);
    }
    let by_xmin = at.and_then(|(x, _)| e.iter().rev().find(|((m, _), _)| m == x));
    by_xmin.or(e.last()).map(|(_, c)| *c)
}

/// Record `method` for the row `at` (`replace`: over one recorded for it before).
fn record_method(e: &mut Vec<(RowId, char)>, at: RowId, method: char, replace: bool) {
    if let Some(i) = e.iter().position(|(r, _)| *r == at) {
        if replace {
            e[i].1 = method;
        }
        return;
    }
    e.push((at, method));
}

/// A large value read from a table, by its allocation (alive while the reference is).
enum ReadRef {
    Str(std::sync::Weak<str>),
    Bytes(std::sync::Weak<[u8]>),
}

/// Values shorter than this are never compressed; longer ones aren't tracked.
const READ_MIN: usize = 32;
const READ_MAX: usize = 1 << 20;
const READ_CAP: usize = 256;

thread_local! {
    /// Large values recently read from tables, with the table and column: one stored again
    /// unchanged (the same allocation) is that column's datum, copied.
    static READ: std::cell::RefCell<std::collections::VecDeque<(ReadRef, u32, usize, RowId)>> =
        Default::default();
}

/// Tables (by database instance) that may hold compressed or out-of-line datums: only
/// values read from them are worth remembering (`note_read`). Bumped generation on a new one.
static TRACKED: std::sync::LazyLock<std::sync::Mutex<HashSet<(u64, u32)>>> =
    std::sync::LazyLock::new(Default::default);
static TRACKED_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// The last answer of `tracked`: (generation, database, table, tracked).
    static TRACKED_LAST: std::cell::Cell<(u64, u64, u32, bool)> =
        const { std::cell::Cell::new((0, 0, 0, false)) };
}

/// Table `t` of database `db` may store values compressed or out of line from now on.
pub(crate) fn mark_tracked(db: u64, t: u32) {
    if let Ok(mut s) = TRACKED.lock()
        && s.insert((db, t))
    {
        TRACKED_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Tables (by database instance) whose model a session is laying out (`ensure`).
static BUILDING: (std::sync::Mutex<Vec<(u64, u32)>>, std::sync::Condvar) =
    (std::sync::Mutex::new(Vec::new()), std::sync::Condvar::new());

thread_local! {
    /// This thread is laying out a model: a model it needs meanwhile (an index expression's
    /// query) is built without waiting, so it never waits for itself.
    static BUILDING_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A claimed model build, released (waking the sessions waiting for it) when dropped.
struct BuildClaim((u64, u32));

impl Drop for BuildClaim {
    fn drop(&mut self) {
        BUILDING_HERE.with(|b| b.set(false));
        let mut s = BUILDING.0.lock().unwrap_or_else(|e| e.into_inner());
        s.retain(|k| *k != self.0);
        BUILDING.1.notify_all();
    }
}

/// Wait while another session lays out table `t`'s model, then claim its build. None (build
/// unclaimed) inside another build on this thread, or after waiting 10 s: two sessions'
/// builds that each wait for the other's (index expressions querying each other's
/// tables) go on. The statement's cancel and timeouts end the wait.
fn claim_build(db: u64, t: u32, ctx: &ExecCtx) -> Result<Option<BuildClaim>> {
    if BUILDING_HERE.with(|b| b.get()) {
        return Ok(None);
    }
    let key = (db, t);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut s = BUILDING.0.lock().unwrap_or_else(|e| e.into_inner());
    while s.contains(&key) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            BUILD_WAITS_EXPIRED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Ok(None);
        }
        ctx.check_now()?;
        s = BUILDING.1.wait_timeout(s, left.min(super::search::WAIT)).unwrap_or_else(|e| e.into_inner()).0;
    }
    s.push(key);
    BUILDING_HERE.with(|b| b.set(true));
    Ok(Some(BuildClaim(key)))
}

/// Another session laying out table `t`'s model, until what this returns is dropped.
#[doc(hidden)]
pub fn building_for_test(db: u64, t: u32) -> impl Drop {
    BUILDING.0.lock().unwrap_or_else(|e| e.into_inner()).push((db, t));
    BuildClaim((db, t))
}

/// Waits for another session's build that gave up after 10 s (and built a copy of their own).
static BUILD_WAITS_EXPIRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many waits for another session's model build gave up so far (tests/memory_load.rs).
pub fn build_waits_expired() -> u64 {
    BUILD_WAITS_EXPIRED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether values read from table `t` (of the running statement's database) may be
/// compressed or out-of-line datums.
/// (Inline, its common answer, no table tracked, one load: `projected_row` asks it for
/// every row a sequential scan makes, and its inlining there followed `scan.rs`'s size.)
#[inline(always)]
pub(crate) fn tracked(t: u32) -> bool {
    let generation = TRACKED_GEN.load(std::sync::atomic::Ordering::Acquire);
    if generation == 0 {
        return false;
    }
    tracked_in(t, generation)
}

/// `tracked` once a table is.
#[inline(never)]
fn tracked_in(t: u32, generation: u64) -> bool {
    let db = methods_db();
    TRACKED_LAST.with(|c| {
        let (g, d, tt, b) = c.get();
        if g == generation && d == db && tt == t {
            return b;
        }
        let b = TRACKED.lock().is_ok_and(|s| s.contains(&(db, t)));
        c.set((generation, db, t, b));
        b
    })
}

/// Whether reads of table `t` must be made on the statement's own thread, for `note_read`
/// (a thread's record): it may hold compressed or out-of-line datums (`tracked`) and has a
/// column whose values `note_read` remembers (text, json, bytea and their kin). A table of
/// numbers, dates and extension types (pgvector's) has none, so its scans may run in parallel.
pub fn reads_tracked(t: &crate::catalog::Table) -> bool {
    use crate::types::DataType as T;
    tracked(t.oid)
        && t.columns.iter().any(|c| {
            !matches!(
                c.ty,
                T::Bool | T::Int2 | T::Int4 | T::Int8 | T::Float4 | T::Float8 | T::Numeric(_) | T::Date
                    | T::Time(_) | T::Timetz(_) | T::Timestamp(_) | T::Timestamptz(_) | T::Interval(_) | T::Uuid | T::Oid
            ) && !matches!(&c.ty, T::Base(b) if b.ext != 0)
        })
}

/// A stored row of table `t`, the version `xmin` wrote (under `key`, when known), was read.
pub fn note_read(t: u32, xmin: u64, key: Option<&[u8]>, row: &[Value]) {
    // (Nothing in a table that never stored a datum compressed or out of line is.)
    if !tracked(t) {
        return;
    }
    // (The key is copied once, for the first value tracked.)
    let mut shared: Option<Option<Arc<[u8]>>> = None;
    for (i, v) in row.iter().enumerate() {
        let r = match v {
            Value::Text(s) | Value::Json(s) if (READ_MIN..READ_MAX).contains(&s.len()) => {
                ReadRef::Str(Arc::downgrade(s))
            }
            Value::Bytea(b) if (READ_MIN..READ_MAX).contains(&b.len()) => {
                ReadRef::Bytes(Arc::downgrade(b))
            }
            _ => continue,
        };
        let key = shared.get_or_insert_with(|| key.map(Arc::from)).clone();
        READ.with(|q| {
            let mut q = q.borrow_mut();
            if q.len() >= READ_CAP {
                q.pop_front();
            }
            q.push_back((r, t, i, (xmin, key)));
        });
    }
}

/// Whether `v` can be a datum `note_read` noted: only values of `READ_MIN..READ_MAX` bytes
/// are.
fn may_be_read(v: &Value) -> bool {
    let len = match v {
        Value::Text(s) | Value::Json(s) => s.len(),
        Value::Bytea(b) => b.len(),
        _ => return false,
    };
    (READ_MIN..READ_MAX).contains(&len)
}

/// The table, column and row version `v` was read from, when it is a stored datum carried
/// along unchanged.
fn read_from(v: &Value) -> Option<(u32, usize, RowId)> {
    if !may_be_read(v) {
        return None;
    }
    READ.with(|q| {
        q.borrow().iter().rev().find_map(|(r, t, i, x)| {
            let same = match (r, v) {
                (ReadRef::Str(w), Value::Text(s) | Value::Json(s)) => {
                    std::ptr::addr_eq(w.as_ptr(), Arc::as_ptr(s))
                }
                (ReadRef::Bytes(w), Value::Bytea(b)) => std::ptr::addr_eq(w.as_ptr(), Arc::as_ptr(b)),
                _ => false,
            };
            same.then(|| (*t, *i, x.clone()))
        })
    })
}

/// The method `v` is compressed with when it is a datum copied from a table storing it
/// compressed.
fn compressed_with(v: &Value) -> Option<char> {
    let (t, i, x) = read_from(v)?;
    method_of(METHODS.lock().ok()?.get(&(methods_db(), t, i, value_sig(v)))?, Some(&x))
}

/// The method a datum read from a relation is stored compressed with.
pub fn read_compression(v: &Value) -> Option<char> {
    compressed_with(v)
}

/// The method `v`, stored in table `t`'s column `col`, was compressed with.
fn stored_with(t: u32, col: usize, v: &Value) -> Option<char> {
    method_of(METHODS.lock().ok()?.get(&(methods_db(), t, col, value_sig(v)))?, None)
}

/// A row about to be stored in `t`: the values it compresses get their method remembered.
pub fn note_compression(t: &Table, row: &[Value], key: Option<&[u8]>, ctx: &ExecCtx) {
    write_len(t, row, key, ctx);
}

/// Size the tuple and record compression only when a datum could already
/// be compressed or the tuple is large enough for TOAST to compress it.
fn write_len(t: &Table, row: &[Value], key: Option<&[u8]>, ctx: &ExecCtx) -> usize {
    let (len, may_copy) = row_size(&t.columns, row, &|v, ty| crate::types::text::format_value(v, ty, ctx.fmt()));
    if may_copy || len > TOAST_THRESHOLD {
        note_compression_len(t, row, key, ctx, len);
    }
    len
}

fn note_compression_len(t: &Table, row: &[Value], key: Option<&[u8]>, ctx: &ExecCtx, len: usize) {
    let n = row.len().min(t.columns.len());
    // A compressed datum copied here stays compressed, as it was. (Only a value `read_from`
    // can name is looked up: a row of numbers and short strings makes no call.)
    let copied: Vec<(usize, u64, char)> = row[..n]
        .iter()
        .enumerate()
        .filter(|(_, v)| may_be_read(v))
        .filter_map(|(i, v)| compressed_with(v).map(|m| (i, value_sig(v), m)))
        .collect();
    // (The transaction's id only for a value recorded: a row of plain values, the usual one,
    // records none.)
    let at = || -> RowId { (ctx.txn.borrow_mut().cur_xid(), key.map(Arc::from)) };
    let db = ctx.sess.db.instance;
    if !copied.is_empty() {
        mark_tracked(db, t.oid);
    }
    if !copied.is_empty()
        && let Ok(mut m) = METHODS.lock()
    {
        // (The latest copy wins over a value of the same content stored before.)
        for (i, sig, method) in copied {
            record_method(m.entry((db, t.oid, i, sig)).or_default(), at(), method, true);
        }
    }
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    if len <= TOAST_THRESHOLD {
        return;
    }
    let types: Vec<DataType> = t.columns[..n].iter().map(|c| c.ty.clone()).collect();
    let row: Vec<Value> = t.columns[..n]
        .iter()
        .zip(row)
        .map(|(c, v)| if c.virtual_gen || c.dropped { Value::Null } else { v.clone() })
        .collect();
    // (Compressed or moved out of line.)
    mark_tracked(db, t.oid);
    let lz4 = ctx
        .sess
        .settings
        .borrow()
        .get_raw("default_toast_compression")
        .is_some_and(|v| v == "lz4");
    let (_, _, st, zipped) = toast_layout_full(t, &types, &row, &HashSet::new(), &text, lz4);
    let Ok(mut m) = METHODS.lock() else { return };
    for i in 0..n {
        if matches!(st[i], St::Compressed(_)) || (st[i] == St::External && zipped[i]) {
            let method = match t.columns[i].compression {
                Some(c) => c,
                None if lz4 => 'l',
                None => 'p',
            };
            record_method(m.entry((db, t.oid, i, value_sig(&row[i]))).or_default(), at(), method, false);
        }
    }
}

fn value_sig(v: &Value) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut b = Vec::new();
    encode_value(&mut b, v, false);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// A value's bytes as a varlena stores them (None: a binary form not modelled).
fn raw_bytes(v: &Value, ty: &DataType) -> Option<Vec<u8>> {
    match v {
        Value::Text(s) => {
            let mut b = s.as_bytes().to_vec();
            if let DataType::Bpchar(m) = ty
                && *m > 4
            {
                let want = (*m - 4) as usize;
                b.resize(b.len() + want.saturating_sub(s.chars().count()), b' ');
            }
            Some(b)
        }
        Value::Json(s) if !matches!(ty, DataType::Jsonb) => Some(s.as_bytes().to_vec()),
        Value::Json(s) => Some(crate::catalog::jsonbin::jsonb_bytes(s)),
        Value::Jsonb(j) => Some(crate::catalog::jsonbin::jsonb_bytes(&j.to_string())),
        Value::Bytea(b) => Some(b.to_vec()),
        Value::Array(a) => array_bytes(a, ty),
        _ => None,
    }
}

/// An array's bytes after its varlena header (construct_md_array's layout): ndim, data
/// offset, element type, dimensions, lower bounds, null bitmap, then the elements aligned
/// (positions counted from the varlena's start).
fn array_bytes(a: &crate::types::array::ArrayValue, ty: &DataType) -> Option<Vec<u8>> {
    let elem = ty.elem().cloned().unwrap_or_else(|| a.elem.clone());
    let (len, al) = crate::catalog::relsize::type_layout(&elem);
    let ndim = a.dims.len();
    let has_null = a.items.iter().any(Value::is_null);
    let bitmap = if has_null { a.items.len().div_ceil(8) } else { 0 };
    let overhead = (16 + 8 * ndim + bitmap).div_ceil(8) * 8;
    let mut out = Vec::new();
    out.extend_from_slice(&(ndim as i32).to_le_bytes());
    out.extend_from_slice(&(if has_null { overhead as i32 } else { 0 }).to_le_bytes());
    out.extend_from_slice(&elem.oid().to_le_bytes());
    for (n, _) in &a.dims {
        out.extend_from_slice(&(*n as i32).to_le_bytes());
    }
    for (_, lb) in &a.dims {
        out.extend_from_slice(&lb.to_le_bytes());
    }
    if has_null {
        let mut bits = vec![0u8; bitmap];
        for (i, x) in a.items.iter().enumerate() {
            if !x.is_null() {
                bits[i / 8] |= 1 << (i % 8);
            }
        }
        out.extend(bits);
    }
    out.resize(overhead - 4, 0);
    for x in a.items.iter().filter(|x| !x.is_null()) {
        // (Alignment counts the varlena header's 4 bytes.)
        let pos = out.len() + 4;
        out.resize(pos.div_ceil(al) * al - 4, 0);
        let fixed: Option<Vec<u8>> = match x {
            Value::Bool(b) => Some(vec![*b as u8]),
            Value::Int2(v) => Some(v.to_le_bytes().to_vec()),
            Value::Int4(v) | Value::Date(v) => Some(v.to_le_bytes().to_vec()),
            Value::Int8(v) | Value::Time(v) | Value::Timestamp(v) | Value::Timestamptz(v) => {
                Some(v.to_le_bytes().to_vec())
            }
            Value::Float4(v) => Some(v.to_bits().to_le_bytes().to_vec()),
            Value::Float8(v) => Some(v.to_bits().to_le_bytes().to_vec()),
            Value::Oid(v) => Some(v.to_le_bytes().to_vec()),
            _ => None,
        };
        match fixed {
            Some(b) if len > 0 && b.len() == len as usize => out.extend(b),
            Some(_) => return None,
            None if len > 0 => return None,
            None => {
                // A varlena element keeps its 4-byte header.
                let b = raw_bytes(x, &elem)?;
                out.extend_from_slice(&(((b.len() + 4) as u32) << 2).to_le_bytes());
                out.extend(b);
            }
        }
        // (Padded after it, the last one too: construct_md_array.)
        let pos = out.len() + 4;
        out.resize(pos.div_ceil(al) * al - 4, 0);
    }
    Some(out)
}

/// Heap tuple length and whether any input could carry a compression
/// method. The header is MAXALIGNed, so every datum has the same padding
/// relative to the data start. Add the header once we know about NULLs.
fn row_size(
    columns: &[crate::catalog::Column],
    row: &[Value],
    text: &dyn Fn(&Value, &DataType) -> String,
) -> (usize, bool) {
    let mut off = 0;
    let mut has_null = false;
    let mut may_copy = false;
    for (c, v) in columns.iter().zip(row) {
        may_copy |= may_be_read(v);
        if c.virtual_gen || c.dropped || v.is_null() {
            has_null = true;
            continue;
        }
        // (The common kinds sized here, as `datum_bytes` sizes them: a fixed-size type's typlen
        // and typalign from one match, aligned by a mask; an ASCII text value's bytes are its
        // payload. No call and no division a value.)
        let (len, al) = match (&c.ty, v) {
            (DataType::Bool, _) => (1, 1),
            (DataType::Int2, _) => (2, 2),
            (DataType::Int4 | DataType::Float4 | DataType::Date | DataType::Oid, _) => (4, 4),
            (DataType::Int8 | DataType::Float8 | DataType::Timestamp(_) | DataType::Timestamptz(_), _) => (8, 8),
            (DataType::Text | DataType::Varchar(_), Value::Text(s)) if s.is_ascii() => {
                let add = match s.len() {
                    p if p < 127 => p + 1,
                    p => ((off + 3) & !3) + p + 4 - off,
                };
                debug_assert_eq!(add, relsize::datum_bytes(off, v, &c.ty, text));
                off += add;
                continue;
            }
            _ => {
                off += relsize::datum_bytes(off, v, &c.ty, text);
                continue;
            }
        };
        let next = ((off + al - 1) & !(al - 1)) + len;
        debug_assert_eq!(next - off, relsize::datum_bytes(off, v, &c.ty, text));
        off = next;
    }
    (relsize::tuple_header(columns.len().min(row.len()), has_null) + off, may_copy)
}

/// Compare the single pass with sizing from the stored values and a
/// separate check for copied compression, including non-stored columns.
#[test]
fn row_size_matches_heap_tuple() {
    use crate::catalog::Column;
    use crate::types::{DataType as T, Value as V};
    let text = |_: &V, _: &T| unreachable!();
    let types = [T::Bool, T::Int8, T::Text, T::Int2, T::Date, T::Bytea, T::Float8, T::Int4, T::Varchar(-1), T::Json];
    let mut cols: Vec<_> = types.iter().map(|ty| Column::new("", ty.clone())).collect();
    let values = [V::Bool(true), V::Int8(8), V::text("x".repeat(126)), V::Int2(2), V::Date(0),
                  V::bytea(vec![1; READ_MIN]), V::Float8(1.0), V::Int4(4), V::text("x".repeat(127)),
                  V::Json(format!("\"{}\"", "a".repeat(READ_MIN)).into())];
    let check = |cols: &[Column], row: &[V]| {
        let n = cols.len().min(row.len());
        let stored: Vec<_> = cols.iter().zip(row).map(|(c, v)| {
            if c.virtual_gen || c.dropped { V::Null } else { v.clone() }
        }).collect();
        let expected = relsize::heap_tuple_len(&types[..n], &stored, &text);
        assert_eq!(row_size(cols, row, &text), (expected, row[..n].iter().any(may_be_read)));
    };
    for mask in 0..1 << values.len() {
        let row: Vec<_> = values.iter().enumerate().map(|(i, v)| {
            if mask & (1 << i) == 0 { v.clone() } else { V::Null }
        }).collect();
        check(&cols, &row);
    }
    cols[2].dropped = true;
    cols[5].virtual_gen = true;
    for n in 0..=values.len() {
        check(&cols, &values[..n]);
        check(&cols[..n], &values);
    }
}

/// A heap tuple's length (t_len) for `row`, with the values heap_toast_insert_or_update
/// would store out of line (`pinned`: columns keeping an out-of-line value as they are).
pub fn layout(
    t: &Table,
    row: &[Value],
    ctx: &ExecCtx,
    pinned: &HashSet<usize>,
) -> (usize, Vec<NewExt>) {
    let (len, _) = row_size(&t.columns, row, &|v, ty| crate::types::text::format_value(v, ty, ctx.fmt()));
    layout_len(t, row, ctx, pinned, len)
}

/// Without pinned TOAST values, a small tuple is already in its final layout.
fn unpinned_layout(t: &Table, row: &[Value], ctx: &ExecCtx, len: usize) -> (usize, Vec<NewExt>) {
    if len <= TOAST_THRESHOLD {
        return (len, Vec::new());
    }
    layout_len(t, row, ctx, &HashSet::new(), len)
}

/// `layout`, given the row's tuple length before TOAST.
fn layout_len(
    t: &Table,
    row: &[Value],
    ctx: &ExecCtx,
    pinned: &HashSet<usize>,
    len: usize,
) -> (usize, Vec<NewExt>) {
    let n = row.len().min(t.columns.len());
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    if len <= TOAST_THRESHOLD && pinned.is_empty() {
        return (len, Vec::new());
    }
    let types: Vec<DataType> = t.columns[..n].iter().map(|c| c.ty.clone()).collect();
    // Virtual generated and dropped columns are stored as nulls.
    let nulled: Vec<Value>;
    let row: &[Value] = if t.columns[..n]
        .iter()
        .zip(row)
        .any(|(c, v)| (c.virtual_gen || c.dropped) && !v.is_null())
    {
        nulled = t.columns[..n]
            .iter()
            .zip(row)
            .map(|(c, v)| {
                if c.virtual_gen || c.dropped {
                    Value::Null
                } else {
                    v.clone()
                }
            })
            .collect();
        &nulled
    } else {
        &row[..n]
    };
    let lz4 = ctx
        .sess
        .settings
        .borrow()
        .get_raw("default_toast_compression")
        .is_some_and(|v| v == "lz4");
    toast_layout(t, &types, row, pinned, &text, lz4)
}

#[derive(Clone, Copy, PartialEq)]
enum St {
    Inline,
    /// Compressed inline: its varlena size.
    Compressed(usize),
    External,
}

/// heap_toast_insert_or_update: compress and move values out of line until the tuple fits.
fn toast_layout(
    t: &Table,
    types: &[DataType],
    row: &[Value],
    pinned: &HashSet<usize>,
    text: &dyn Fn(&Value, &DataType) -> String,
    default_lz4: bool,
) -> (usize, Vec<NewExt>) {
    let (len, exts, _, _) = toast_layout_full(t, types, row, pinned, text, default_lz4);
    (len, exts)
}

/// toast_layout, with each column's outcome and whether an out-of-line one was compressed.
fn toast_layout_full(
    t: &Table,
    types: &[DataType],
    row: &[Value],
    pinned: &HashSet<usize>,
    text: &dyn Fn(&Value, &DataType) -> String,
    default_lz4: bool,
) -> (usize, Vec<NewExt>, Vec<St>, Vec<bool>) {
    let n = row.len();
    let has_null = row.iter().any(Value::is_null);
    let hoff = heapsim::maxalign(23 + if has_null { n.div_ceil(8) } else { 0 });
    let storage: Vec<char> = t.columns[..n]
        .iter()
        .map(|c| {
            c.storage
                .unwrap_or_else(|| crate::catalog::system::typstorage(&c.ty))
        })
        .collect();
    let has_toast = t.toast != 0;
    let mut st = vec![St::Inline; n];
    let mut ignore = vec![false; n];
    let mut incompressible = vec![false; n];
    // tai_size: the in-memory varlena's size.
    let mut size = vec![0usize; n];
    for i in 0..n {
        if row[i].is_null() || relsize::typlen(&types[i]) != -1 || storage[i] == 'p' {
            ignore[i] = true;
            continue;
        }
        if pinned.contains(&i) {
            st[i] = St::External;
            ignore[i] = true;
            continue;
        }
        let db = relsize::datum_bytes(0, &row[i], &types[i], text);
        size[i] = if db <= 127 { db - 1 } else { db - 4 } + 4;
    }
    let data = |st: &[St]| {
        let mut off = 0;
        for i in 0..n {
            if row[i].is_null() {
                continue;
            }
            match st[i] {
                St::Inline => off += relsize::datum_bytes(off, &row[i], &types[i], text),
                St::Compressed(sz) => {
                    let al = relsize::type_layout(&types[i]).1;
                    off = off.div_ceil(al) * al + sz;
                }
                St::External => off += TOAST_POINTER,
            }
        }
        off
    };
    let biggest = |st: &[St], ignore: &[bool], incompressible: &[bool], size: &[usize], compress: bool, main: bool| {
        let mut best = None;
        let mut bsize = heapsim::maxalign(TOAST_POINTER);
        for i in 0..n {
            if ignore[i] || (compress && incompressible[i]) || st[i] == St::External {
                continue;
            }
            if compress && matches!(st[i], St::Compressed(_)) {
                continue;
            }
            if main != (storage[i] == 'm') || (!main && storage[i] != 'x' && storage[i] != 'e') {
                continue;
            }
            if size[i] > bsize {
                best = Some(i);
                bsize = size[i];
            }
        }
        best
    };
    let try_compress = |i: usize, st: &mut [St], incompressible: &mut [bool], size: &mut [usize]| {
        let valsize = size[i] - 4;
        // The method the value was compressed with, else the column's, else
        // default_toast_compression's.
        let lz4 = match compressed_with(&row[i]).or(t.columns[i].compression) {
            Some(c) => c == 'l',
            None => default_lz4,
        };
        let compress = |b: Vec<u8>| {
            if lz4 {
                crate::catalog::lz4::compressed_len(&b).filter(|&c| c <= b.len())
            } else {
                crate::catalog::pglz::compressed_len(&b)
            }
        };
        match raw_bytes(&row[i], &types[i]).and_then(compress) {
            Some(c) if c + 8 + 2 < valsize => {
                st[i] = St::Compressed(c + 8);
                size[i] = c + 8;
            }
            _ => incompressible[i] = true,
        }
    };
    let mut exts = Vec::new();
    let mut zipped = vec![false; n];
    let mut externalize = |i: usize, st: &mut [St], ignore: &mut [bool], size: &[usize]| {
        ignore[i] = true;
        zipped[i] = matches!(st[i], St::Compressed(_));
        let bytes = match st[i] {
            St::Compressed(sz) => sz - 4,
            _ => size[i] - 4,
        };
        exts.push(NewExt {
            col: i,
            bytes,
            sig: value_sig(&row[i]),
        });
        st[i] = St::External;
    };
    let target = option(&t.options, "toast_tuple_target")
        .and_then(|v| v.parse().ok())
        .unwrap_or(TOAST_THRESHOLD);
    let mut max = target.saturating_sub(hoff);
    while data(&st) > max {
        let Some(i) = biggest(&st, &ignore, &incompressible, &size, true, false) else {
            break;
        };
        if storage[i] == 'x' {
            try_compress(i, &mut st, &mut incompressible, &mut size);
        } else {
            incompressible[i] = true;
        }
        if size[i] > max && has_toast {
            externalize(i, &mut st, &mut ignore, &size);
        }
    }
    while has_toast && data(&st) > max {
        let Some(i) = biggest(&st, &ignore, &incompressible, &size, false, false) else {
            break;
        };
        externalize(i, &mut st, &mut ignore, &size);
    }
    while data(&st) > max {
        let Some(i) = biggest(&st, &ignore, &incompressible, &size, true, true) else {
            break;
        };
        try_compress(i, &mut st, &mut incompressible, &mut size);
    }
    max = TOAST_TARGET_MAIN - hoff;
    while has_toast && data(&st) > max {
        let Some(i) = biggest(&st, &ignore, &incompressible, &size, false, true) else {
            break;
        };
        externalize(i, &mut st, &mut ignore, &size);
    }
    let len = hoff + data(&st);
    (len, exts, st, zipped)
}

/// The columns of `row` PostgreSQL stores out of line in `t` (None: none, the tuple fits):
/// what an UPDATE leaving them unchanged doesn't log again (logical decoding's unchanged
/// TOAST datums).
pub fn external_columns(t: &Table, row: &[Value], ctx: &ExecCtx) -> Option<Vec<bool>> {
    let n = row.len().min(t.columns.len());
    if t.toast == 0 {
        return None;
    }
    let types: Vec<DataType> = t.columns[..n].iter().map(|c| c.ty.clone()).collect();
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    let row: Vec<Value> = t.columns[..n]
        .iter()
        .zip(row)
        .map(|(c, v)| if c.virtual_gen || c.dropped { Value::Null } else { v.clone() })
        .collect();
    if relsize::heap_tuple_len(&types, &row, &text) <= TOAST_THRESHOLD {
        return None;
    }
    let lz4 = ctx
        .sess
        .settings
        .borrow()
        .get_raw("default_toast_compression")
        .is_some_and(|v| v == "lz4");
    let (_, _, st, _) = toast_layout_full(t, &types, &row, &HashSet::new(), &text, lz4);
    Some(st.iter().map(|s| *s == St::External).collect())
}

/// A row of `t` heap_insert TOASTs, as logical decoding holds it (ReorderBufferChangeSize):
/// the tuple's length as stored and each out-of-line value's size (its TOAST_MAX_CHUNK_SIZE
/// chunks are changes of their own). `pinned`: columns already out of line (an UPDATE's
/// unchanged ones). None without a TOAST table.
pub fn decoded_toast(
    t: &Table,
    types: &[DataType],
    row: &[Value],
    pinned: &HashSet<usize>,
    text: &dyn Fn(&Value, &DataType) -> String,
) -> Option<(usize, Vec<usize>)> {
    if t.toast == 0 || row.len() > t.columns.len() {
        return None;
    }
    let (len, exts, _, _) = toast_layout_full(t, types, row, pinned, text, false);
    Some((len, exts.iter().map(|e| e.bytes).collect()))
}

/// The t_len of a TOAST table's chunk tuple of `bytes` (chunk_id, chunk_seq, chunk_data).
pub fn toast_chunk_tuple_len(bytes: usize) -> usize {
    // (A 23-byte header aligned, oid, int4, then the bytea: a 1-byte header when short.)
    32 + if bytes < 127 { bytes + 1 } else { bytes + 4 }
}

/// TOAST_MAX_CHUNK_SIZE.
pub const TOAST_CHUNK_BYTES: usize = TOAST_CHUNK;

/// How a column's value of `row` is stored in `t` (pg_column_size / pg_column_compression):
/// None when it is stored as it is, else its stored size (a compressed varlena's, or an
/// out-of-line value's extsize) and its compression method when compressed.
pub fn stored_datum(
    t: &Table,
    row: &[Value],
    col: usize,
    ctx: &ExecCtx,
) -> Option<(usize, Option<char>)> {
    let n = row.len().min(t.columns.len());
    if col >= n {
        return None;
    }
    let types: Vec<DataType> = t.columns[..n].iter().map(|c| c.ty.clone()).collect();
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    let row: Vec<Value> = t.columns[..n]
        .iter()
        .zip(row)
        .map(|(c, v)| if c.virtual_gen || c.dropped { Value::Null } else { v.clone() })
        .collect();
    // A copied compressed datum keeps its header even if the destination
    // tuple never needed TOAST. For a short row require the actual read,
    // since matching by content alone would compress fresh values too.
    let inline = |method: char| {
        let raw = raw_bytes(&row[col], &types[col])?;
        let len = if method == 'l' {
            crate::catalog::lz4::compressed_len(&raw)?
        } else {
            crate::catalog::pglz::compressed_len(&raw)?
        };
        Some((len + 8, Some(method)))
    };
    if relsize::heap_tuple_len(&types, &row, &text) <= TOAST_THRESHOLD {
        return inline(compressed_with(&row[col])?);
    }
    let lz4 = ctx
        .sess
        .settings
        .borrow()
        .get_raw("default_toast_compression")
        .is_some_and(|v| v == "lz4");
    let (_, exts, st, zipped) = toast_layout_full(t, &types, &row, &HashSet::new(), &text, lz4);
    // (The row version it was read from knows best.)
    let known = compressed_with(&row[col]).or_else(|| stored_with(t.oid, col, &row[col]));
    let method = || match known.or(t.columns[col].compression) {
        Some(c) => c,
        None if lz4 => 'l',
        None => 'p',
    };
    match st[col] {
        St::Inline if t.columns[col].storage != Some('p') => inline(known?),
        St::Inline => None,
        St::Compressed(sz) => Some((sz, Some(method()))),
        St::External => {
            let e = exts.iter().find(|e| e.col == col)?;
            Some((e.bytes, zipped[col].then(method)))
        }
    }
}

/// toast_save_datum: a value's chunks go into the TOAST table and its index.
fn save_toast(
    heaps: &mut FastMap<u32, Heap>,
    btrees: &mut FastMap<u32, Btree>,
    toast: &mut Toast,
    v: &Vis,
    toast_oid: u32,
    exts: Vec<NewExt>,
    xid: u64,
    use_fsm: bool,
) -> Vec<Ext> {
    let mut out = Vec::with_capacity(exts.len());
    for e in exts {
        toast.next_id += 1;
        let x = Ext {
            col: e.col,
            id: toast.next_id,
            bytes: e.bytes,
            sig: e.sig,
        };
        for seq in 0..x.chunks() {
            let heap = heaps.entry(toast_oid).or_insert_with(|| Heap::new(100));
            let mut mode = InsertMode {
                use_fsm,
                bistate: None,
                frozen: false,
                // (A TOAST table's: the default, its options have none.)
                fillfactor: 100,
            };
            let tid = heap.insert(&toast_key(x.id, seq), chunk_len(x.bytes, seq), xid, 0, &mut mode);
            btrees
                .entry(toast_oid + 1)
                .or_insert_with(|| Btree::build(toast_index_opts(), Vec::new()));
            let heap = heaps.get_mut(&toast_oid).expect("the TOAST table's heap");
            index_insert(
                btrees,
                heap,
                v,
                [(toast_oid + 1, toast_index_key(x.id, seq), false)],
                tid,
                None,
                // (A TOAST table's fillfactor is the default: its options have none.)
                100,
            );
        }
        out.push(x);
    }
    out
}

/// toast_delete_datum: a value's chunks are deleted.
fn delete_toast(heaps: &mut FastMap<u32, Heap>, toast_oid: u32, exts: &[Ext], xid: u64, v: &Vis) {
    let Some(heap) = heaps.get_mut(&toast_oid) else {
        return;
    };
    for e in exts {
        for seq in 0..e.chunks() {
            heap.delete(&toast_key(e.id, seq), xid, v);
        }
    }
}

/// A TOAST table written afresh (a rewrite): chunks in row order, its index built.
fn rebuild_toast(rf: &mut RelFiles, t: &Table, rows: Vec<(Vec<u8>, Vec<NewExt>)>) {
    if t.toast == 0 {
        return;
    }
    let mut toast = Toast::default();
    let mut chunks = Vec::new();
    for (k, exts) in rows {
        let mut saved = Vec::with_capacity(exts.len());
        for e in exts {
            toast.next_id += 1;
            let x = Ext {
                col: e.col,
                id: toast.next_id,
                bytes: e.bytes,
                sig: e.sig,
            };
            for seq in 0..x.chunks() {
                chunks.push((toast_key(x.id, seq), chunk_len(x.bytes, seq), x.id, seq));
            }
            saved.push(x);
        }
        if !saved.is_empty() {
            toast.rows.insert(k, saved);
        }
    }
    let ids: Vec<(u64, u32)> = chunks.iter().map(|c| (c.2, c.3)).collect();
    let (h, tids) = heapsim::rewritten(100, chunks.into_iter().map(|c| (c.0, c.1)).collect());
    let ents = ids
        .into_iter()
        .zip(tids)
        .map(|((id, seq), tid)| (toast_index_key(id, seq), tid))
        .collect();
    rf.heaps.insert(t.toast, h);
    rf.btrees
        .insert(t.toast + 1, Btree::build(toast_index_opts(), ents));
    rf.toast.insert(t.oid, toast);
}

/// REINDEX of table `t`'s TOAST index (reindex_relation's, or naming it): its model laid out
/// afresh from the chunks of the TOAST table an index build takes (`Heap::build_scan`, every
/// version the TOAST heap holds but a DEAD one: a deleted value's chunks until then, which
/// `Toast::rows` no longer names), as a btree's is (`index_built`). Values are kept under
/// their ids (`storage::toast`), so the model is all there is to build. Not modelled: nothing.
pub fn toast_index_rebuilt(t: &Table, ctx: &ExecCtx) {
    if t.toast == 0 {
        return;
    }
    let db = &ctx.sess.db;
    let v = vis_of(db.xids(), t, ctx);
    let mut rf = db.models(t.oid).write();
    let RelFiles { heaps, btrees, .. } = &mut *rf;
    let Some(heap) = heaps.get(&t.toast) else { return };
    if !btrees.contains_key(&(t.toast + 1)) {
        return;
    }
    // (A chunk's key is its value's id and its sequence number, `toast_key`.)
    let ents = heap
        .build_scan(&v)
        .into_iter()
        .filter_map(|(tid, k)| {
            let id = u64::from_be_bytes(k.get(..8)?.try_into().ok()?);
            let seq = u32::from_be_bytes(k.get(8..12)?.try_into().ok()?);
            Some((toast_index_key(id, seq), tid))
        })
        .collect();
    btrees.insert(t.toast + 1, Btree::build(toast_index_opts(), ents));
}

thread_local! {
    static KEY_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The btree entry of `row` for index `bix`, given its key values: encoded in a buffer
/// kept per thread, so the key's is the only allocation.
fn index_key(
    t: &Table,
    bix: &BoundIndex,
    vals: &[Value],
    row: &[Value],
    ctx: &ExecCtx,
) -> Key {
    let ty = |n: usize| bix.keys.get(n).map(|k| k.ty());
    let general = || index_key_of(t, &bix.index, &ty, &bix.colls, vals, row, ctx.fmt());
    // A single non-null integer or date always takes 16 bytes (8-byte
    // IndexTupleData plus one MAXALIGNed datum), in either direction.
    if bix.index.include.is_empty() && bix.colls.is_empty()
        && let [Expr::Col(_, DataType::Int2 | DataType::Int4 | DataType::Int8 | DataType::Date)] = bix.keys.as_slice()
    {
        let v = match vals {
            [Value::Int2(v)] => *v as i64,
            [Value::Int4(v) | Value::Date(v)] => *v as i64,
            [Value::Int8(v)] => *v,
            _ => return general(),
        };
        let desc = bix.index.columns.first().is_some_and(|c| c.desc);
        let key = KEY_BUF.with(|b| {
            let Ok(mut buf) = b.try_borrow_mut() else { return general() };
            Key::build_in(&mut buf, 1, |_, out| {
                crate::storage::keys::encode_index_int(out, v, desc);
                16
            })
        });
        debug_assert_eq!(key.as_bytes(), general().as_bytes());
        return key;
    }
    general()
}

/// `index_key` from the index's parts: its key columns' types (`key_ty`), collations, and
/// the session's formatting (a parallel build's workers, which have no `ExecCtx`).
pub fn index_key_of(
    t: &Table,
    index: &crate::catalog::Index,
    key_ty: &dyn Fn(usize) -> Option<DataType>,
    colls: &[Option<crate::storage::keys::KeyColl>],
    vals: &[Value],
    row: &[Value],
    fmt: &crate::types::text::FormatCtx,
) -> Key {
    let nkey = vals.len();
    let natts = nkey + index.include.len();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    let mut size = relsize::IndexTupleSize::default();
    let null = Value::Null;
    let mut att = |n: usize, out: &mut Vec<u8>| {
        // (name_ops keeps a name key as a cstring: opckeytype.)
        let (v, ty) = match n.checked_sub(nkey) {
            None => (&vals[n], match key_ty(n) {
                Some(DataType::Name) => DataType::Cstring,
                Some(t) => t,
                None => DataType::Text,
            }),
            Some(i) => {
                let c = index.include[i];
                (row.get(c).unwrap_or(&null), t.columns.get(c).map_or(DataType::Text, |c| c.ty.clone()))
            }
        };
        let desc = index.columns.get(n).is_some_and(|c| c.desc);
        let nulls_first = index.columns.get(n).is_some_and(|c| c.nulls_first);
        crate::storage::keys::encode_index_value(out, v, desc, nulls_first, colls.get(n).and_then(Option::as_ref));
        size.push(v, &ty, &text);
        size.size()
    };
    KEY_BUF.with(|b| match b.try_borrow_mut() {
        Ok(mut buf) => Key::build_in(&mut buf, natts, &mut att),
        Err(_) => Key::build_in(&mut Vec::new(), natts, &mut att),
    })
}

/// The heap model's write count (`Heap::writes`) of table `t`, when it is modelled: where
/// an index build's pass over the rows begins (`btree_from_build`).
pub fn heap_writes(t: u32, db: &Database) -> Option<u64> {
    if is_estimated(t, db) {
        return None;
    }
    db.models(t).read().heaps.get(&t).map(Heap::writes)
}

/// Resolve an index build's TIDs only against the heap the build started on.
pub(crate) fn with_build_heap<R>(t: &Table, writes: u64, db: &Database, f: impl FnOnce(&Heap) -> Option<R>) -> Option<R> {
    let rf = db.models(t.oid).read();
    f(rf.heaps.get(&t.oid).filter(|h| h.writes() == writes)?)
}

/// Btree `bix`'s model from an index build's own pass over the rows (each row's
/// `btree_key` with its row key), the heap's write count when the pass began: what `ensure`
/// would lay out reading the rows again (entries at the rows' TIDs, `Btree::build`), for
/// `index_built` to keep. None when the heap was written since, or has a row the pass didn't.
pub fn btree_from_build(t: &Table, bix: &BoundIndex, keys: Vec<(Key, Vec<u8>)>, writes: u64, db: &Database) -> Option<(Btree, u64)> {
    let opts = btree_opts(bix)?;
    let tids: Vec<Tid> = with_build_heap(t, writes, db, |h| keys.iter().map(|(_, row)| h.tid_of(row)).collect())?;
    let entries = keys.into_iter().zip(tids).map(|((k, _), tid)| (k, tid)).collect();
    Some((Btree::build(opts, entries), writes))
}

/// `row`'s key in btree index `bix` as the model holds it (`index_key`), for measuring an
/// index the model doesn't hold (`btree_build_blocks`).
pub fn btree_key(t: &Table, bix: &BoundIndex, vals: Vec<Value>, row: &[Value], ctx: &ExecCtx) -> Key {
    index_key(t, bix, &vals, row, ctx)
}

/// The pages a sorted build (CREATE INDEX, REINDEX) of btree index `bix` over these keys
/// (each with its row's key) gives, in the rows' order (their TIDs only order equal keys):
/// `Btree::build`'s layout, with the index's fillfactor and deduplication, as the model has
/// it for the indexes it holds. None for an index that isn't a btree. On a modelled heap
/// the build is the index's model from then on (entries at their rows' TIDs, as `ensure`
/// would build it): the rows aren't read again for it.
pub fn btree_build_blocks(t: &Table, bix: &BoundIndex, keys: Vec<(Key, Vec<u8>)>, db: &Database) -> Option<u32> {
    let opts = btree_opts(bix)?;
    let oid = bix.index.oid;
    let mut rf = db.models(t.oid).write();
    // (The rows' TIDs first, then the keys moved: no copy of a key per row.)
    let tids: Option<Vec<Tid>> = rf.heaps.get(&t.oid).and_then(|h| keys.iter().map(|(_, row)| h.tid_of(row)).collect());
    if let Some(tids) = tids {
        let entries = keys.into_iter().zip(tids).map(|((k, _), tid)| (k, tid)).collect();
        let tree = Btree::build(opts, entries);
        let n = tree.nblocks();
        rf.btrees.insert(oid, tree);
        return Some(n);
    }
    drop(rf);
    let entries = keys
        .into_iter()
        .enumerate()
        .map(|(i, (k, _))| (k, ((i / 291) as u32, (i % 291) as u16 + 1)))
        .collect();
    Some(Btree::build(opts, entries).nblocks())
}

/// `row`'s entries in the table's btree indexes.
fn entries(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<InsertEntries> {
    entries_with(t, indexes, row, None, ctx)
}

/// `entries`, from the row's index values when they are known (one per index; an index
/// past their end got no entry: an insertion failed before it reached it).
fn entries_with(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    known: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
) -> Result<InsertEntries> {
    let mut out = InsertEntries::new();
    for (i, bix) in indexes.iter().enumerate() {
        if bix.index.method != "btree" {
            continue;
        }
        // An INSERT already formed these values for its constraint checks.
        // A short prefix on error contains only the entries made before the clash.
        let computed;
        let vals = match known {
            Some(k) => k.get(i).and_then(Option::as_deref),
            None => {
                computed = index_values(bix, row, ctx)?;
                computed.as_deref()
            }
        };
        if let Some(vals) = vals {
            out.push((bix.index.oid, index_key(t, bix, vals, row, ctx)));
        }
    }
    Ok(out)
}

thread_local! {
    /// Tables this thread found modelled (by database instance and table), with a watch on
    /// the heap's model and each btree's: `ensure`'s fast path, no shard lock while they are
    /// alive (a model dropped, replaced or detached retires its watch).
    static MODELLED: std::cell::RefCell<FastMap<(u64, u32), (heapsim::SizeWatch, Vec<(u32, heapsim::SizeWatch)>)>> =
        Default::default();
}

/// Whether this thread saw table `t`'s heap and its btree `indexes` modelled, and those
/// models are still there.
fn known_modelled(db: &Database, t: u32, indexes: &[BoundIndex]) -> bool {
    MODELLED.with(|m| {
        m.borrow().get(&(db.instance, t)).is_some_and(|(heap, btrees)| {
            let there = heap.alive()
                && indexes
                    .iter()
                    .filter(|b| b.index.method == "btree")
                    .all(|b| btrees.iter().any(|(o, w)| *o == b.index.oid && w.alive()));
            if there {
                heap.touch();
            }
            there
        })
    })
}

thread_local! {
    /// Heaps' read sides (`heapsim::ReadSide`) as this thread last took them, with the btrees
    /// of each it found modelled (a watch on each), by database instance and table: index and
    /// bitmap scans start without the shard's lock while they are current. Every
    /// transaction's scans of a table its writers keep busy waited behind them for the lock.
    static READ_SIDES: std::cell::RefCell<FastMap<(u64, u32), (heapsim::ReadSide, Vec<(u32, heapsim::SizeWatch)>)>> =
        Default::default();
}

/// `f` of table `table`'s heap read side and the btrees this thread found modelled, without
/// the shard's lock when this thread kept a current one (else taken under the read lock,
/// with `wait`: or not while a writer holds it). None when the heap isn't modelled (or the
/// lock wasn't taken).
fn with_read_side<R>(
    db: &Database,
    table: u32,
    wait: bool,
    f: impl FnOnce(&heapsim::ReadSide, &[(u32, heapsim::SizeWatch)]) -> R,
) -> Option<R> {
    let key = (db.instance, table);
    READ_SIDES.with(|m| {
        let mut m = m.borrow_mut();
        if !m.get(&key).is_some_and(|(r, _)| r.current()) {
            let shard = db.models(table);
            let rf = if wait { shard.read() } else { shard.try_read()? };
            let r = rf.heaps.get(&table)?.read_side();
            drop(rf);
            if m.len() >= 4096 {
                m.retain(|_, (r, _)| r.current());
            }
            m.insert(key, (r, Vec::new()));
        }
        let (r, btrees) = m.get(&key)?;
        Some(f(r, btrees))
    })
}

/// Btree `index` of table `table` was found modelled (`Kills::new`): kept with the table's
/// read side, when this thread has a current one.
fn note_btree_read(db: &Database, table: u32, index: u32, watch: heapsim::SizeWatch) {
    READ_SIDES.with(|m| {
        if let Some((r, btrees)) = m.borrow_mut().get_mut(&(db.instance, table))
            && r.current()
        {
            btrees.retain(|(o, w)| *o != index && w.alive());
            btrees.push((index, watch));
        }
    })
}

/// The entries index `bix` stores (`scan::stores_entries`): the values its expressions had when each row was
/// written, by the row's data key.
struct StoredEntries(HashMap<Vec<u8>, Vec<u8>>);

impl StoredEntries {
    /// None: an index of columns, whose rows say it themselves.
    fn of(t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> Result<Option<StoredEntries>> {
        if crate::session::maintain::columns_only(bix) || !super::scan::stores_entries(bix) {
            return Ok(None);
        }
        let start = index_prefix(t.oid, bix.index.id);
        let entries = ctx.txn.borrow().scan(&start, &prefix_end(&start));
        let mut out = HashMap::new();
        for e in entries {
            let (k, dkey) = e?;
            // (The table's and the index's numbers, the columns, then the data key's own part.)
            let end = k.len().saturating_sub(dkey.len().saturating_sub(8));
            out.insert(dkey.to_vec(), k.get(8..end).unwrap_or_default().to_vec());
        }
        Ok(Some(StoredEntries(out)))
    }

    /// The columns' values of the row at `dkey`, where they can be read back (inner None).
    fn values(&self, bix: &BoundIndex, dkey: &[u8]) -> Option<Option<Vec<Value>>> {
        let b = self.0.get(dkey)?;
        let mut pos = 0;
        let vals = bix.index.columns.iter().enumerate().map(|(i, c)| {
            let ty = bix.keys.get(i)?.ty();
            crate::storage::keys::decode_index_key(b, &mut pos, &ty, c.desc, bix.colls.get(i).and_then(Option::as_ref))
        });
        let vals: Option<Vec<Value>> = vals.collect();
        Some(vals.filter(|_| pos == b.len()))
    }

    /// The btree entry of row `row` at `dkey` (None: the index leaves it out). Its size is its own, or its stored
    /// key's where a value can't be read back (a numeric).
    fn key(&self, t: &Table, bix: &BoundIndex, dkey: &[u8], row: &[Value], ctx: &ExecCtx) -> Option<Key> {
        if let Some(vals) = self.values(bix, dkey)? {
            return Some(index_key(t, bix, &vals, row, ctx));
        }
        let b = self.0.get(dkey)?;
        let natts = bix.index.columns.len() + bix.index.include.len();
        Some(Key::build_in(&mut Vec::new(), natts, |i, out| {
            if i == 0 {
                out.extend_from_slice(b);
            }
            8 + b.len().next_multiple_of(8)
        }))
    }
}

/// Make sure the table's heap and btree indexes are modelled, laying out those that
/// aren't from the rows there now. False when the table is too big to model.
fn ensure(t: &Table, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<bool> {
    if known_modelled(&ctx.sess.db, t.oid, indexes) {
        return Ok(true);
    }
    let modelled = lay_out(t, indexes, ctx)?;
    // (Each row of a table too large for it asks again.)
    if modelled {
        packed::make_room(Some((ctx.sess.db.instance, t.oid)));
    }
    Ok(modelled)
}

fn lay_out(t: &Table, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<bool> {
    let db = &ctx.sess.db;
    // (First used since its database last closed cleanly, or since it was packed: those models, without reading the rows. An
    // index made since is added to them below.)
    packed::ready(t.oid, ctx)?;
    let wanted = || -> Option<(bool, Vec<&BoundIndex>)> {
        let rf = db.models(t.oid).read();
        if rf.untracked.contains(&t.oid) {
            return None;
        }
        let missing: Vec<&BoundIndex> = indexes
            .iter()
            .filter(|b| b.index.method == "btree" && !rf.btrees.contains_key(&b.index.oid))
            .collect();
        let heap = rf.heaps.get(&t.oid);
        if let Some(h) = heap
            && missing.is_empty()
        {
            let btrees = indexes
                .iter()
                .filter_map(|b| Some((b.index.oid, rf.btrees.get(&b.index.oid)?.sizes.watch())))
                .collect();
            let heap = h.sizes.watch();
            heap.touch();
            MODELLED.with(|m| {
                let mut m = m.borrow_mut();
                if m.len() >= 4096 {
                    m.retain(|_, (h, _)| h.alive());
                }
                m.insert((db.instance, t.oid), (heap, btrees));
            });
        }
        Some((heap.is_none(), missing))
    };
    let Some((heap_missing, missing)) = wanted() else { return Ok(false) };
    if !heap_missing && missing.is_empty() {
        return Ok(true);
    }
    // One session builds a table's model while the others needing it wait for it: each
    // building its own (all but one thrown away) took 100-400 MB per session at once when
    // many sessions planned over a table whose database had just opened (BENCH.md "Memory
    // under load").
    let _claim = claim_build(db.instance, t.oid, ctx)?;
    let Some((heap_missing, missing)) = wanted() else { return Ok(false) };
    if !heap_missing && missing.is_empty() {
        return Ok(true);
    }
    // A table first touched since its database opened that its last VACUUM or ANALYZE found
    // too big to model: its size is the pages they counted, without reading it again (the
    // planner reads only pg_class and pg_statistic, as Postgres's does).
    let cold = heap_missing && !db.models(t.oid).read().dropped.contains(&t.oid);
    // One whose estimate its records keep (`estkeep`): as it was before the restart or the
    // crash, its versions' places and its btrees' leaves too.
    if cold && let Some((mut est, btrees, saved)) = estkeep::restore(t, ctx) {
        estlocks::loaded(db, t.oid, &mut est);
        est.prune_pages = db.relfiles.pages.read().pending(t.oid).count();
        let mut rf = db.models(t.oid).write();
        db.relfiles.note_untracked(t.oid);
        rf.untracked.insert(t.oid);
        forget(&mut rf, t);
        rf.est_btrees.extend(btrees);
        rf.estimated.insert(t.oid, est);
        rf.est_saved.insert(t.oid, saved);
        return Ok(false);
    }
    let known_big = if cold {
        ctx.catalog()
            .relstats
            .get(&t.oid)
            .filter(|s| s.tuples > max_versions() as f64 && s.pages > 0)
            .map(|s| s.pages as u32)
    } else {
        None
    };
    if let Some(pages) = known_big {
        set_estimated(db, t, Some(EstHeap { pages, ..Default::default() }));
        return Ok(false);
    }
    // One never measured that was too big to model when its database last had it open, under
    // a build that kept its heap pages alone (`stored_estimate`).
    if cold
        && ctx.catalog().relstats.get(&t.oid).is_none_or(|s| s.tuples < 0.0)
        && let Some(pages) = stored_estimate(t, ctx)
    {
        set_estimated(db, t, Some(EstHeap { pages, ..Default::default() }));
        return Ok(false);
    }
    let _room = heap_missing.then(|| packed::room_for(db, t.oid, || ctx.check_now().map(|()| true))).transpose()?;
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    // Each row decoded as it is read, its layout and index keys taken, then dropped: the
    // model of a big table doesn't hold its rows, decoded or not. An index entry names its
    // row by its place in the scan; with the heap missing, rows then go back in the order
    // of the heap TIDs they were written with (those without one after them, in storage
    // order), so a heap laid out afresh keeps their order.
    let mut read: Vec<(Option<Tid>, Vec<u8>, usize)> = Vec::new();
    let mut keys = Vec::new();
    let mut exts: Vec<(usize, Vec<u8>, Vec<NewExt>)> = Vec::new();
    let mut built: Vec<(u32, BtreeOpts, Vec<(Key, usize)>)> = missing
        .iter()
        .map(|bix| (bix.index.oid, btree_opts(bix).unwrap_or_else(default_opts), Vec::new()))
        .collect();
    // (A model is made for whichever statement needs it first, and the functions of an index's expressions are the
    // owner's: its entries say what they gave.)
    let stored: Vec<Option<StoredEntries>> = missing.iter().map(|bix| StoredEntries::of(t, bix, ctx)).collect::<Result<_>>()?;
    {
        // (The scan holds no borrow of the transaction: `layout` may take one.)
        let mut it = ctx.txn.borrow().scan(&start, &end);
        let (mut tuple, mut stored_bytes) = (0usize, 0usize);
        let mut lens_read = Vec::new();
        let mut i = 0;
        for r in it.by_ref() {
            let (k, v) = r?;
            let r = decode_table_row(t, &v)?;
            for ((bix, (_, _, ents)), stored) in missing.iter().zip(&mut built).zip(&stored) {
                match stored {
                    None => {
                        if let Some(vals) = index_values(bix, &r, ctx)? {
                            ents.push((index_key(t, bix, &vals, &r, ctx), i));
                        }
                    }
                    Some(e) => ents.extend(e.key(t, bix, &k, &r, ctx).map(|key| (key, i))),
                }
            }
            // (Measured only for a missing heap: one modelled already has its rows' sizes.)
            let (len, e) = if heap_missing { layout(t, &r, ctx, &HashSet::new()) } else { (v.len(), Vec::new()) };
            tuple += len;
            stored_bytes += v.len();
            lens_read.push(len as u32);
            if heap_missing {
                if !e.is_empty() {
                    exts.push((i, k.clone(), e));
                }
                read.push((super::scan::stored_tid(&v), k, len));
            } else {
                keys.push(k);
            }
            i += 1;
            if i > max_versions() {
                break;
            }
        }
        if i > max_versions() {
            // The rows read so far are laid out as stored; the rest by their stored length,
            // scaled as the first rows' tuples are to theirs: no decoding, nothing held.
            let mut e = EstHeap::default();
            let ff = heap_fillfactor(t);
            for len in lens_read {
                e.add(len as usize, ff);
            }
            let scale = tuple as f64 / stored_bytes.max(1) as f64;
            for r in it {
                let (_, v) = r?;
                e.add((v.len() as f64 * scale).round() as usize, ff);
            }
            untrack(db, t, Some(e));
            return Ok(false);
        }
    }
    let mut stored: Vec<Option<Tid>> = Vec::new();
    let mut lens = Vec::with_capacity(read.len());
    if heap_missing {
        let mut order: Vec<usize> = (0..read.len()).collect();
        order.sort_by(|&a, &b| match (read[a].0, read[b].0) {
            (Some(x), Some(y)) => x.cmp(&y).then(a.cmp(&b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.cmp(&b),
        });
        let mut at = vec![0; read.len()];
        for (pos, &i) in order.iter().enumerate() {
            at[i] = pos;
        }
        for (_, _, ents) in &mut built {
            ents.iter_mut().for_each(|e| e.1 = at[e.1]);
        }
        exts.sort_by_key(|e| at[e.0]);
        let mut read: Vec<Option<(Option<Tid>, Vec<u8>, usize)>> = read.into_iter().map(Some).collect();
        for i in order {
            let (tid, k, len) = read[i].take().expect("row");
            stored.push(tid);
            lens.push((k, len));
        }
    }
    let exts: Vec<(Vec<u8>, Vec<NewExt>)> = exts.into_iter().map(|(_, k, e)| (k, e)).collect();
    let mut rows: Vec<(Vec<u8>, usize, Option<Tid>)> =
        lens.into_iter().zip(stored).map(|((k, len), tid)| (k, len, tid)).collect();
    // Prepared transactions' writes (a restart recovers them before any model exists): each
    // write's xid, key, and the version it made (its length and stored TID; None: a delete).
    let mut pending = Vec::new();
    if heap_missing {
        for (xid, writes) in db.twophase().writes_in(db.oid, &start, &end)? {
            for (k, v) in writes {
                let new = match v {
                    Some(b) => {
                        let len = layout(t, &decode_table_row(t, &b)?, ctx, &HashSet::new()).0;
                        Some((len, super::scan::stored_tid(&b)))
                    }
                    None => None,
                };
                pending.push((xid, k, new));
            }
        }
    }
    // The xmax kept for its versions (`multixact::XMAX_PREFIX`: a lock's, outliving its
    // transaction), each for the version at a TID.
    let xmaxes = if heap_missing { kept_xmaxes(db, t.oid)? } else { Vec::new() };
    if !heap_missing {
        crate::engine::hold_at(|| format!("index models {}", t.name));
    }
    let mut rf = db.models(t.oid).write();
    // (The heap there was, for which only indexes were missing, dropped while the rows were read:
    // another session's TRUNCATE, rewrite or rollback. Laid out again, from the start.)
    if !heap_missing && !rf.heaps.contains_key(&t.oid) {
        drop(rf);
        return lay_out(t, indexes, ctx);
    }
    let rf = &mut *rf;
    if heap_missing && exts.iter().any(|(_, e)| !e.is_empty()) {
        mark_tracked(db.instance, t.oid);
    }
    // Each row's TID in the heap laid out here (None: modelled already, by keys).
    let mut placed: Option<Vec<Tid>> = None;
    if heap_missing && !rf.heaps.contains_key(&t.oid) {
        // (Every row where its stored TID says: rows never move when a database reopens, nor
        // when a rolled-back TRUNCATE or rewrite gives the table its old storage back.)
        let (mut h, mut moved, mut tids) = heapsim::restored(heap_fillfactor(t), std::mem::take(&mut rows));
        // (A row a prepared transaction rewrote: its entries point at the version it made, as
        // its key does.)
        let mut remap = HashMap::new();
        for (xid, k, new) in pending {
            let old = h.tid_of(&k);
            moved |= h.restore_pending(xid, k.clone(), new);
            if let (Some(o), Some(n)) = (old, h.tid_of(&k))
                && o != n
            {
                remap.insert(o, n);
            }
        }
        if !remap.is_empty() {
            tids.iter_mut().for_each(|t| *t = remap.get(t).copied().unwrap_or(*t));
        }
        placed = Some(tids);
        h.unstamped = moved;
        // (The first model of the table since the database was opened: the pages
        // its last VACUUM left all-visible stay so, as Postgres's visibility map keeps them.)
        if !rf.dropped.contains(&t.oid)
            && let Some(st) = ctx.catalog().relstats.get(&t.oid)
        {
            h.seed_all_visible(st.allvisible.max(0) as u32);
        }
        // (After the shape: its versions as they were, then their kept xmax.)
        apply_xmaxes(&mut h, xmaxes);
        rf.heaps.insert(t.oid, h);
        packed::LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        rebuild_toast(rf, t, exts);
    }
    let heap = &rf.heaps[&t.oid];
    for (oid, opts, ents) in built {
        if rf.btrees.contains_key(&oid) {
            continue;
        }
        let ents: Vec<(Key, Tid)> = ents
            .into_iter()
            .filter_map(|(key, i)| {
                let tid = match &placed {
                    Some(tids) => Some(tids[i]),
                    None => heap.tid_of(keys.get(i).unwrap_or_else(|| &rows[i].0)),
                };
                tid.map(|tid| (key, tid))
            })
            .collect();
        rf.btrees.insert(oid, Btree::build(opts, ents));
    }
    kept::laid_out(rf, t.oid, false);
    Ok(true)
}

fn default_opts() -> BtreeOpts {
    BtreeOpts {
        nkey: 1,
        unique: false,
        nulls_not_distinct: false,
        dedup: false,
        fillfactor: 90,
    }
}

/// Forget a table's files (`keep_untracked`: unless it is too big to model).
fn forget(rf: &mut RelFiles, t: &Table) {
    kept::forget(rf, t.oid);
    rf.dropped.insert(t.oid);
    rf.heaps.remove(&t.oid);
    for i in t.indexes.iter().chain(&t.pkey_index) {
        rf.btrees.remove(i);
        rf.gist_logs.remove(i);
    }
    if t.toast != 0 {
        rf.heaps.remove(&t.toast);
        rf.btrees.remove(&(t.toast + 1));
    }
    rf.toast.remove(&t.oid);
}

/// Stop modelling a table that grew too big; its size is estimated from here on (from its
/// heap model's, or `est`). The estimate is kept for the database's next open
/// (`stored_estimate`).
fn untrack(db: &Database, t: &Table, est: Option<EstHeap>) {
    set_estimated(db, t, est);
}

/// Returns the estimate's pages.
fn set_estimated(db: &Database, t: &Table, est: Option<EstHeap>) -> u32 {
    let mut rf = db.models(t.oid).write();
    let mut est = est
        .or_else(|| rf.heaps.get(&t.oid).map(EstHeap::from_heap))
        .unwrap_or_default();
    estlocks::loaded(db, t.oid, &mut est);
    db.relfiles.note_untracked(t.oid);
    rf.untracked.insert(t.oid);
    // (Its btrees' shapes go on as estimates: `btest`.)
    for i in t.indexes.iter().chain(&t.pkey_index) {
        if let Some(b) = rf.btrees.get(i) {
            let e = btest::BtEst::from_model(b.leaf_summaries(), b.opts.dedup, b.nblocks());
            rf.est_btrees.insert(*i, e);
        }
    }
    forget(&mut rf, t);
    db.relfiles.pages.write().forget(t.oid);
    let pages = est.pages;
    rf.estimated.insert(t.oid, EstHeap { limit: max_limit(), ..est });
    full_next(db, &mut rf, t.oid);
    pages
}

/// Table `oid`'s estimate was made afresh: its next record is a full one (`estkeep`).
fn full_next(db: &Database, rf: &mut RelFiles, oid: u32) {
    rf.est_saved.entry(oid).or_default().full_next(true);
    if let Some(e) = rf.estimated.get_mut(&oid) {
        estkeep::touched(db, oid, e);
    }
}

/// Where a table too big to model has its estimate kept for the next open of its database,
/// with the relfilenode it is of (`estkeep`): its first use then needn't read it whole to
/// know it is big (`ensure`). (Before, its heap pages alone: `stored_estimate`.)
const EST_PREFIX: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x22];

fn est_key(oid: u32) -> Vec<u8> {
    let mut k = EST_PREFIX.to_vec();
    k.extend_from_slice(&oid.to_be_bytes());
    k
}

/// The estimated heap pages a build before `estkeep` kept for table `t`, when they are of its
/// current relfilenode and it is still too big to model. One kept under a higher limit than
/// today's stays estimated; one kept under a lower limit is modelled now. Legacy records
/// without a limit were written with the old 400,000-row limit.
fn stored_estimate(t: &Table, ctx: &ExecCtx) -> Option<u32> {
    let store = &ctx.sess.db.store;
    let v = store.get(&est_key(t.oid), store.visible_ts()).ok()??;
    let node = ctx.catalog().relfilenode(t.oid)?;
    let limit = match v.len() {
        8 => 400_000,
        12 => u32::from_le_bytes(v[8..12].try_into().ok()?) as usize,
        _ => return None,
    };
    (u32::from_le_bytes(v[4..8].try_into().ok()?) == node && max_versions() <= limit)
        .then(|| u32::from_le_bytes(v[..4].try_into().expect("4 bytes")))
}

/// Keep the estimates of the database's tables too big to model for its next open (it is
/// closing): their records folded into full ones (`estkeep`).
pub fn persist_estimates(db: &Database) {
    estkeep::persist(db);
}

/// The pruning horizon for `table` (GlobalVisTestFor): a temporary table's (or its TOAST
/// table's) is its session's own transaction, everything else's the running transactions'
/// and held snapshots'.
fn vis_for<'a>(xids: &'a Xids, table: u32, ctx: &'a ExecCtx) -> Vis<'a> {
    let v = if temp_rel(table, ctx) {
        Vis::temp(xids, ctx.txn.borrow().xid_if_assigned())
    } else {
        Vis::new(xids)
    };
    v.with_multis(&ctx.sess.db.multis)
}

/// Whether relation `table` is a temporary table (or a temporary table's TOAST table).
fn temp_rel(table: u32, ctx: &ExecCtx) -> bool {
    ctx.with_catalog(|cat| {
        let rel = cat.tables.get(&table).or_else(|| cat.toast_owner(table).map(|(o, _)| o));
        rel.is_some_and(|t| cat.schema_name(t.schema).starts_with("pg_temp"))
    })
}

/// `vis_for` of a table at hand: a temporary one's versions are its session's alone.
/// `heap_fillfactor` of table `table` as the statement sees it (its catalog: an ALTER TABLE
/// ... SET (fillfactor) of its own transaction, others' once committed).
fn fillfactor_in(table: u32, ctx: &ExecCtx) -> usize {
    ctx.with_catalog(|cat| cat.table(table).map(|t| heap_fillfactor(t))).unwrap_or(100)
}

fn vis_of<'a>(xids: &'a Xids, t: &Table, ctx: &'a ExecCtx) -> Vis<'a> {
    let v = if t.temporary {
        Vis::temp(xids, ctx.txn.borrow().xid_if_assigned())
    } else {
        Vis::new(xids)
    };
    v.with_multis(&ctx.sess.db.multis)
}

/// Add a btree entry for a new heap tuple at `tid`. Returns the dead tuples the unique
/// checks' heap fetches reclaimed (pgstat_update_heap_dead_tuples).
fn index_insert(
    btrees: &mut FastMap<u32, Btree>,
    heap: &mut Heap,
    v: &Vis,
    entries: impl IntoIterator<Item = (u32, Key, bool)>,
    tid: Tid,
    pinned: Option<u32>,
    ff: usize,
) -> u64 {
    // (_bt_check_unique fetches each live entry with the new entry's key from the heap,
    // table_index_fetch_tuple_check: heapam_index_fetch_tuple prunes the entry's page first
    // (heap_page_prune_opt), then heap_hot_search_buffer finds whether any version of its HOT
    // chain is visible; the entry goes when none is. The prune can't take a page the
    // statement's own scan has pinned, `pinned`: an UPDATE's row's page, whose second pin
    // fails ConditionalLockBufferForCleanup. A row updated again then finds the page its old
    // versions are on pruned, its freed line pointers and space reused: what puts the next
    // moved row there.)
    let heap = std::cell::RefCell::new(heap);
    let reclaimed = std::cell::Cell::new(0u64);
    let dead = |t: Tid| {
        let mut h = heap.borrow_mut();
        if Some(t.0) != pinned {
            reclaimed.set(reclaimed.get() + h.prune_opt(t.0, v, ff));
        }
        h.chain_dead(t, v)
    };
    for (oid, key, unchanged) in entries {
        if let Some(bt) = btrees.get_mut(&oid) {
            bt.insert(
                key,
                tid,
                &InsertHint {
                    unchanged,
                    dead: &dead,
                },
            );
        }
    }
    reclaimed.get()
}

/// toast_save_datum / toast_delete_datum open the table's TOAST relation with
/// RowExclusiveLock, held until the transaction ends (pg_locks shows it; REINDEX
/// CONCURRENTLY of the TOAST table waits for it, a DROP holds it off).
fn lock_toast(t: &Table, ctx: &ExecCtx) -> Result<()> {
    if t.toast == 0 {
        return Ok(());
    }
    let name = t.toast_relname(false);
    ctx.txn.borrow_mut().lock_relation(
        t.toast,
        crate::txn::locks::LockMode::RowExclusive,
        crate::txn::locks::WaitPolicy::Block,
        &|| name.clone(),
    )?;
    Ok(())
}

/// A value that may be stored out of line (a varlena: not a fixed-width scalar or NULL).
fn may_toast(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(_) | Value::Int2(_) | Value::Int4(_) | Value::Int8(_) | Value::Float4(_) | Value::Float8(_) | Value::Oid(_))
}

/// What `inserted_stored_modelled` did with a row.
pub enum StoredPlace {
    /// Placed in the model: its TID (None: as `inserted_with` leaves a row whose table's heap
    /// went just then, stored without one).
    Modelled(Option<Tid>),
    /// The table is past the model's size: nothing placed, for the caller to place the row
    /// in the estimate (`inserted_stored_past`).
    Estimated,
}

/// `inserted_with` of a row going in as stored (an INSERT … SELECT's, `StoredInsert`) into
/// table `t` without indexes, whose tuple length `len` (`stored_tuple_len`) is at most
/// `TOAST_THRESHOLD`: placed as `inserted_with` places such a row, with no value out of line
/// and no index or GiST entry. (`note_compression_len` records nothing for it: its values come
/// from a table that never stored one compressed or out of line, `Node::each_stored`, so none
/// was read from a compressed datum, and the tuple is too short to compress.)
pub fn inserted_stored_modelled(t: &Table, key: &[u8], len: usize, ctx: &ExecCtx) -> Result<StoredPlace> {
    debug_assert!(len <= TOAST_THRESHOLD);
    if !ensure(t, &[], ctx)? {
        return Ok(StoredPlace::Estimated);
    }
    let txn = ctx.txn.borrow().id;
    let db = &ctx.sess.db;
    // (A COPY's multi-insert buffer on this thread for the table: the row waits in it.)
    if with_batch((db.instance, t.oid, txn), |b| {
        b.rows.push(Pending { key: key.to_vec(), len, exts: Vec::new(), entries: InsertEntries::new(), gist: Vec::new() });
    })
    .is_some()
    {
        return Ok(StoredPlace::Modelled(None));
    }
    let xid = ctx.txn.borrow_mut().cur_xid();
    let cid = ctx.txn.borrow_mut().output_cid();
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let big;
    let tid = {
        let mut rf = db.models(t.oid).write();
        let RelFiles { heaps, btrees, bulk, .. } = &mut *rf;
        if !heaps.contains_key(&t.oid) {
            return Ok(StoredPlace::Modelled(None));
        }
        let b = bulk.get_mut(&(t.oid, txn));
        // (As `inserted_with`: the rows of a load deferring its model wait for its end.)
        if let Some(Bulk { defer: Some(d), mode, .. }) = b
            && d.deferring()
        {
            if d.batches.is_empty() {
                d.batches.push(Vec::new());
            }
            d.batches[0].push(Pending {
                key: key.to_vec(),
                len,
                exts: Vec::new(),
                entries: InsertEntries::new(),
                gist: Vec::new(),
            });
            d.rows += 1;
            (d.xid, d.cid) = (xid, cid);
            let Some(heap) = heaps.get_mut(&t.oid) else {
                return Ok(StoredPlace::Modelled(None));
            };
            if heap.versions() + d.rows <= max_versions() {
                return Ok(StoredPlace::Modelled(None));
            }
            let (est, entries) = past_model(heap, btrees, d, mode);
            drop(rf);
            untrack(db, t, Some(est));
            est_inserted(db, t.oid, entries);
            return Ok(StoredPlace::Modelled(None));
        }
        let mut single = InsertMode::single().with_fillfactor(heap_fillfactor(t));
        let mode = match b {
            Some(b) => {
                if let Some(d) = &mut b.defer {
                    d.modelled += 1;
                }
                &mut b.mode
            }
            None => &mut single,
        };
        let Some(heap) = heaps.get_mut(&t.oid) else {
            return Ok(StoredPlace::Modelled(None));
        };
        let tid = heap.insert(key, len, xid, cid, mode);
        heap.settle_left(&v);
        big = heap.versions() > max_versions();
        tid
    };
    if big {
        untrack(db, t, None);
    }
    Ok(StoredPlace::Modelled(Some(tid)))
}

/// `inserted_stored_modelled` of a run of rows (`rows`: each one's key and tuple length, at
/// most `TOAST_THRESHOLD`) under one lock, in their order: how many went in, their TIDs
/// pushed to `tids` (None for a row the table's heap went before, as `inserted_with` leaves
/// it). Fewer than `rows` when the table went past the model's size with the last of them
/// (or was already past it: 0): the rest go in its estimate (`inserted_stored_past`). None:
/// the rows go one by one (`inserted_stored_modelled`: a COPY's multi-insert buffer, a load
/// deferring its model).
pub fn inserted_stored_run(t: &Table, rows: &[(&[u8], usize)], ctx: &ExecCtx, tids: &mut Vec<Option<Tid>>) -> Result<Option<usize>> {
    if !ensure(t, &[], ctx)? {
        return Ok(Some(0));
    }
    let txn = ctx.txn.borrow().id;
    let db = &ctx.sess.db;
    if with_batch((db.instance, t.oid, txn), |_| ()).is_some() {
        return Ok(None);
    }
    let xid = ctx.txn.borrow_mut().cur_xid();
    let cid = ctx.txn.borrow_mut().output_cid();
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let (n, big) = {
        let mut rf = db.models(t.oid).write();
        let RelFiles { heaps, bulk, .. } = &mut *rf;
        let b = bulk.get_mut(&(t.oid, txn));
        if b.as_ref().is_some_and(|b| b.defer.is_some()) {
            return Ok(None);
        }
        let Some(heap) = heaps.get_mut(&t.oid) else {
            // (One row as `inserted_stored_modelled` leaves it; the next run asks again.)
            tids.push(None);
            return Ok(Some(1));
        };
        let mut single = InsertMode::single().with_fillfactor(heap_fillfactor(t));
        let mode = match b {
            Some(b) => &mut b.mode,
            None => &mut single,
        };
        let before = tids.len();
        let big = heap.insert_run(rows, xid, cid, mode, &v, max_versions(), |tid| tids.push(Some(tid)));
        (tids.len() - before, big)
    };
    if big {
        untrack(db, t, None);
    }
    Ok(Some(n))
}

/// Place stored INSERT or COPY rows under one lock, with their keys
/// available even for a single row reusing an earlier page. False when
/// the table is modelled (nothing done).
pub fn inserted_stored_past(t: &Table, rows: &[(&[u8], usize)], ctx: &ExecCtx) -> bool {
    let txn = ctx.txn.borrow().id;
    let fillfactor = heap_fillfactor(t);
    let mut rf = ctx.sess.db.models(t.oid).write();
    if !rf.untracked.contains(&t.oid) {
        return false;
    }
    let RelFiles { estimated, bulk, .. } = &mut *rf;
    let Some(e) = estimated.get_mut(&t.oid) else {
        return true;
    };
    for &(key, len) in rows {
        debug_assert!(len <= TOAST_THRESHOLD);
        e.insert(&ctx.sess.db, (bulk, (t.oid, txn)), key, len, fillfactor, t.has_rowid());
    }
    estkeep::touched(&ctx.sess.db, t.oid, e);
    true
}

/// `untracked_write` of an insert. A multi-insert COPY's row (its batch open, `CopyLoad`)
/// into a table with indexes, with nothing out of line, waits in the batch's `Past` with the
/// rows before it, and they go into the estimates together, in their order, as each would
/// have (`place_past`); any other row goes in at once, after those waiting. (A table without
/// indexes takes its rows as stored, `inserted_stored_past`, which goes in at once: none of its
/// rows waits.)
fn untracked_insert(
    t: &Table,
    indexes: &[BoundIndex],
    key: &[u8],
    row: &[Value],
    vals: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
    tuple: usize,
) -> Result<Option<Tid>> {
    let txn = ctx.txn.borrow().id;
    let db = &ctx.sess.db;
    let bkey = (db.instance, t.oid, txn);
    if !indexes.is_empty() && with_batch(bkey, |_| ()).is_some() {
        let (len, exts) = unpinned_layout(t, row, ctx, tuple);
        if exts.is_empty() {
            let entries = est_entries(t, indexes, row, None, vals, ctx)?;
            let full = with_batch(bkey, |b| {
                let p = &mut b.past;
                if p.rows.is_empty() {
                    p.fillfactor = heap_fillfactor(t);
                    p.rowid = t.has_rowid();
                }
                p.keys.extend_from_slice(key);
                p.rows.push((p.keys.len() as u32, len as u32, entries));
                PAST_WAITING.with(|c| c.set(c.get() + 1));
                p.rows.len() >= PAST_ROWS
            });
            if full == Some(true) {
                place_batch_past(db, bkey);
            }
            return Ok(None);
        }
        place_batch_past(db, bkey);
    }
    Ok(untracked_write(t, indexes, key, row, None, vals, ctx, tuple)?.tid)
}

thread_local! {
    /// Rows waiting in this thread's batches' `Past`s: none, the usual case, and a write to
    /// an estimate needn't look for them.
    static PAST_WAITING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The rows waiting in the batch under `key` placed (`place_past`), before anything else goes
/// into the table's estimates.
#[inline]
fn place_batch_past(db: &Database, key: BatchKey) {
    if PAST_WAITING.try_with(|c| c.get()).unwrap_or(0) > 0 {
        place_batch_past_now(db, key);
    }
}

#[cold]
fn place_batch_past_now(db: &Database, key: BatchKey) {
    // (Taken out of the batch while the shard's lock is held; its room put back.)
    let Some(mut past) = BATCHES.try_with(|b| b.borrow_mut().iter_mut().find(|(k, _)| *k == key).map(|(_, b)| std::mem::take(&mut b.past))).ok().flatten() else {
        return;
    };
    let _ = PAST_WAITING.try_with(|c| c.set(c.get().saturating_sub(past.rows.len())));
    place_past(db, key.1, key.2, &mut past);
    let _ = BATCHES.try_with(|b| {
        if let Some((_, b)) = b.borrow_mut().iter_mut().find(|(k, _)| *k == key) {
            b.past = past;
        }
    });
}

fn untracked_write(
    t: &Table,
    indexes: &[BoundIndex],
    key: &[u8],
    row: &[Value],
    old: Option<(&[u8], &[Value])>,
    vals: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
    len: usize,
) -> Result<Updated> {
    let (len, exts) = unpinned_layout(t, row, ctx, len);
    let (old_key, old) = (old.map(|o| o.0), old.map(|o| o.1));
    let changed = |c: usize| old.is_none_or(|o| !same(o.get(c), row.get(c)));
    if t.toast != 0
        && (exts.iter().any(|e| changed(e.col)) || old.is_some_and(|o| toast_gone(t, o, Some(row), ctx)))
    {
        lock_toast(t, ctx)?;
    }
    // The new version's btree entries, where their leaves are summarized (`btest`): every
    // index of an insert, of an update all but where it is a heap-only tuple (on its old
    // version's page, or in space a VACUUM freed, with no indexed column changed).
    let entries = est_entries(t, indexes, row, old, vals, ctx)?;
    let txn = ctx.txn.borrow().id;
    // (An update: its old version's row, the TID that version is stored with as the scan
    // that found it read it (`scanned_for_change`), the updater, and whether it keeps every
    // index's columns: `estpages`.)
    let upd = match (old_key, old) {
        (Some(k), Some(o)) => {
            let xid = ctx.txn.borrow_mut().cur_xid();
            let hot_ok = k == key && indexes.iter().filter(|b| b.index.method != "brin").all(|bix| columns_unchanged(bix, o, row));
            Some((k, key_hash(k), scanned_tid(t.oid, k), xid, hot_ok))
        }
        _ => None,
    };
    let db = &ctx.sess.db;
    let mut rf = db.models(t.oid).write();
    let RelFiles { estimated, bulk, est_btrees, .. } = &mut *rf;
    let mut reused = false;
    let mut stats = Updated::default();
    let mut reclaimed = 0;
    if let Some(e) = estimated.get_mut(&t.oid) {
        let ff = heap_fillfactor(t);
        match upd {
            Some((k, h, stored, xid, hot_ok)) => {
                let tid;
                let mut rec = db.relfiles.pages.write();
                // Only a known offset can be reused. The row cache
                // alone says which page to try, never which slot to free.
                let at = e.moved.get(&h).copied().or(stored.flatten()).or_else(|| e.rowid_tid(k));
                match at.or_else(|| rec.row(h).map(|r| (r.0, 0))) {
                    Some((page, off)) => {
                        // A direct update without a scan (such as an
                        // ON CONFLICT action) reaches the page here.
                        if stored.is_none() {
                            reclaimed = rec.prune_on(e, t.oid, page, heapsim::prune_minfree(ff), db.xids());
                        }
                        match rec.update_on(e, t.oid, (page, off), h, len, xid, hot_ok) {
                            Some(at) => {
                                tid = Some(at);
                                e.in_place = true;
                                stats.hot = hot_ok;
                            }
                            None => {
                                tid = match rec.fsm_page(e, t.oid, len, ff, Some(page)) {
                                    Some(at) => Some(at),
                                    None => e.add_in(len, ff, Some((bulk, (t.oid, txn))), Put::Moved),
                                };
                                e.in_place = false;
                                stats.newpage = true;
                            }
                        }
                    }
                    None => tid = e.add_in(len, ff, Some((bulk, (t.oid, txn))), Put::Update(k)),
                }
                rec.row_moved(if k == key { h } else { key_hash(key) }, tid, stats.hot);
                drop(rec);
                reused = tid.is_none() || e.in_place;
                e.placed(key, tid, false);
            }
            None => e.insert(db, (bulk, (t.oid, txn)), key, len, ff, t.has_rowid()),
        }
        estkeep::touched(db, t.oid, e);
    }
    let hot = reused && old.is_some() && entries.iter().all(|e| e.3);
    if !hot {
        for (ix, key, size, dup) in entries {
            if let Some(b) = est_btrees.get_mut(&ix) {
                b.insert(key, size, dup);
            }
        }
    }
    drop(rf);
    // (pgstat_update_heap_dead_tuples: what the update's prune reclaimed.)
    super::pgstat::count_reclaimed(ctx, t.oid, reclaimed);
    Ok(stats)
}

thread_local! {
    /// The last row a scan handed to an UPDATE or DELETE of a table that may be past the
    /// model (`scanned_for_change`): (its table, key, the TID its stored version has), for `untracked_write` (the
    /// old version's page without reading it again).
    static SCANNED: std::cell::RefCell<(u32, Vec<u8>, Option<Tid>)> = const { std::cell::RefCell::new((0, Vec::new(), None)) };
}

/// A scan hands row `key` of table `t` (stored with `tid`) to an UPDATE or DELETE.
#[inline]
pub fn scanned_for_change(t: u32, key: &[u8], tid: Option<Tid>, db: &Database) {
    if db.relfiles.maybe_untracked(t) {
        let _ = SCANNED.try_with(|s| {
            let s = &mut *s.borrow_mut();
            s.0 = t;
            s.1.clear();
            s.1.extend_from_slice(key);
            s.2 = tid;
        });
    }
}

/// The TID row `key` of table `t` is stored with, when the last row scanned for a change
/// was it (`scanned_for_change`): Some(None) when it has none.
fn scanned_tid(t: u32, key: &[u8]) -> Option<Option<Tid>> {
    SCANNED.try_with(|s| {
        let s = s.borrow();
        (s.0 == t && s.1 == key).then_some(s.2)
    }).ok().flatten()
}

/// The btree entries a version of `row` of a table too big to model gets in those of
/// `indexes` whose leaves are summarized: (index, key's prefix, tuple size, whether the
/// key is the old version's, `old`), as an index build measures them (`btree_pages_est`).
/// `vals`: the row's index values, when known (one per index).
fn est_entries(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    old: Option<&[Value]>,
    vals: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
) -> Result<EstEntries> {
    let mut out = EstEntries::new();
    if !indexes.iter().any(|b| b.index.method == "btree") {
        return Ok(out);
    }
    let have: smallvec::SmallVec<[bool; 8]> = {
        let rf = ctx.sess.db.models(t.oid).read();
        if rf.est_btrees.is_empty() {
            return Ok(out);
        }
        indexes.iter().map(|b| rf.est_btrees.contains_key(&b.index.oid)).collect()
    };
    let fmt = ctx.fmt();
    let text = |v: &Value, ty: &DataType| crate::types::text::format_value(v, ty, fmt);
    let null = Value::Null;
    let mut sort: smallvec::SmallVec<[u8; 64]> = smallvec::SmallVec::new();
    // (One buffer for the values' encodings, the thread's: not an allocation a row.)
    let mut enc = EST_ENC.take();
    for (i, bix) in indexes.iter().enumerate() {
        if !have[i] || bix.index.method != "btree" {
            continue;
        }
        sort.clear();
        let mut size = relsize::IndexTupleSize::default();
        let mut dup = old.is_some();
        // (An index of plain columns, the usual one: its key and size from the row's values,
        // nothing evaluated or copied.)
        let plain = bix.predicate.is_none() && bix.keys.iter().all(|k| matches!(k, Expr::Col(..)));
        if plain {
            for k in &bix.keys {
                let Expr::Col(c, _) = k else { unreachable!() };
                let v = row.get(*c).unwrap_or(&null);
                enc.clear();
                encode_value(&mut enc, v, false);
                sort.extend_from_slice(&enc);
                size.push(v, &t.columns[*c].ty, &text);
                dup = dup && old.is_some_and(|o| same(o.get(*c), Some(v)));
            }
        } else {
            let v = match vals {
                Some(k) => k.get(i).cloned().flatten(),
                None => index_values(bix, row, ctx)?,
            };
            let Some(v) = v else { continue };
            for (x, k) in v.iter().zip(&bix.keys) {
                enc.clear();
                encode_value(&mut enc, x, false);
                sort.extend_from_slice(&enc);
                size.push(x, &k.ty(), &text);
            }
            dup = old.is_some_and(|o| columns_unchanged(bix, o, row));
        }
        for &c in &bix.index.include {
            let v = row.get(c).unwrap_or(&null);
            size.push(v, &t.columns[c].ty, &text);
            dup = dup && old.is_some_and(|o| same(o.get(c), Some(v)));
        }
        out.push((bix.index.oid, btest::key_prefix(&sort), size.size(), dup));
    }
    enc.clear();
    EST_ENC.set(enc);
    Ok(out)
}

thread_local! {
    /// `est_entries`' buffer for a value's encoding.
    static EST_ENC: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// A version's btree entries for the estimates (`est_entries`): (index, key's prefix,
/// tuple size, the key the old version's).
type EstEntries = smallvec::SmallVec<[(u32, u128, usize, bool); 4]>;

/// An index build measured btree `index` of a table too big to model: its leaves as the
/// build laid them out (`btest`), what its writes then grow.
pub fn btree_estimated(table: u32, index: u32, est: btest::BtEst, db: &Database) {
    let mut rf = db.models(table).write();
    if rf.untracked.contains(&table) {
        rf.est_btrees.insert(index, est);
        if let Some(e) = rf.estimated.get_mut(&table) {
            estkeep::touched(db, table, e);
        }
    }
}

/// Btree `index`'s blocks as its summarized leaves have them (a table too big to model).
fn est_btree_blocks(rf: &RelFiles, index: u32) -> Option<u32> {
    rf.est_btrees.get(&index).map(btest::BtEst::blocks)
}

/// VACUUM of a table too big to model found `live` rows: the dead entries go from its
/// btrees' summarized leaves (all of a non-partial index's entries but the live rows'; a
/// partial index's at the share the others lose). (index, blocks, entries left).
pub fn est_btrees_vacuumed(t: &Table, partial: &[u32], live: f64, db: &Database) -> Vec<(u32, u32, f64)> {
    let cat_partial = |oid: u32| partial.contains(&oid);
    let mut rf = db.models(t.oid).write();
    let mut out = Vec::new();
    let mut keep: Option<f64> = None;
    let ixs: Vec<u32> = t.indexes.iter().chain(&t.pkey_index).copied().collect();
    for &i in ixs.iter().filter(|i| !cat_partial(**i)) {
        if let Some(b) = rf.est_btrees.get_mut(&i) {
            let before = b.entries();
            keep = Some(keep.unwrap_or(1.0).min(if before > 0.0 { (live / before).min(1.0) } else { 1.0 }));
            // (No dead entry: btvacuumcleanup skips the index, its stats stay.)
            if before > live + 0.5 {
                let blocks = b.vacuum(live);
                out.push((i, blocks, b.entries().round()));
            }
        }
    }
    for &i in ixs.iter().filter(|i| cat_partial(**i)) {
        if let Some(b) = rf.est_btrees.get_mut(&i)
            && let Some(k) = keep.filter(|k| *k < 1.0)
        {
            let left = b.entries() * k;
            let blocks = b.vacuum(left);
            out.push((i, blocks, b.entries().round()));
        }
    }
    if !out.is_empty()
        && let Some(e) = rf.estimated.get_mut(&t.oid)
    {
        estkeep::touched(db, t.oid, e);
    }
    out
}

/// Whether a version of a table too big to model has out-of-line values that go
/// (toast_delete_datum): deleted (`new` None), or replaced by an update's new values.
fn toast_gone(t: &Table, old: &[Value], new: Option<&[Value]>, ctx: &ExecCtx) -> bool {
    // (Only a column of a varlena type goes out of line, `toast_layout_full`: an update that
    // leaves each of those as it was replaces none of the old version's out-of-line values,
    // which isn't laid out again to find them.)
    if let Some(n) = new
        && !t.columns.iter().enumerate().any(|(i, c)| relsize::typlen(&c.ty) == -1 && !same(n.get(i), old.get(i)))
    {
        return false;
    }
    old.iter().any(may_toast)
        && layout(t, old, ctx, &HashSet::new())
            .1
            .iter()
            .any(|e| new.is_none_or(|n| !same(n.get(e.col), old.get(e.col))))
}

/// A row is about to be inserted (heap_insert and its index entries).
/// The entries a new heap tuple with these values gets in those of `indexes` whose
/// history is kept (`gistlog`; `vals`: as `inserted_with`'s).
fn gist_entries(
    table: u32,
    indexes: &[BoundIndex],
    row: &[Value],
    vals: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
) -> Result<Vec<(u32, Option<crate::catalog::gistsim::Key>)>> {
    // (Only GiST indexes have logs: no shard lock for a table without one.)
    if !indexes.iter().any(|b| b.index.method == "gist") {
        return Ok(Vec::new());
    }
    let logged: Vec<usize> = {
        let rf = ctx.sess.db.models(table).read();
        if rf.gist_logs.is_empty() {
            return Ok(Vec::new());
        }
        (0..indexes.len()).filter(|&i| rf.gist_logs.contains_key(&indexes[i].index.oid)).collect()
    };
    let mut out = Vec::new();
    for i in logged {
        let bix = &indexes[i];
        let v = match vals.and_then(|v| v.get(i)) {
            Some(v) => v.clone(),
            None => index_values(bix, row, ctx)?,
        };
        // (A row a partial index leaves out has no entry.)
        if let Some(v) = v
            && let Some(k) = gist_entry_key(bix, v.first())?
        {
            out.push((bix.index.oid, k));
        }
    }
    Ok(out)
}

/// `entries` (`gist_entries`) went into their indexes for the heap tuple at `tid`.
fn gist_log(logs: &mut FastMap<u32, Arc<gistlog::GistLog>>, entries: &[(u32, Option<crate::catalog::gistsim::Key>)], tid: Tid) {
    for (ix, k) in entries {
        if let Some(l) = logs.get_mut(ix)
            && !Arc::make_mut(l).insert(tid, *k)
        {
            logs.remove(ix);
        }
    }
}

pub fn inserted(
    t: &Table,
    indexes: &[BoundIndex],
    key: &[u8],
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<Option<Tid>> {
    inserted_with(t, indexes, key, row, None, ctx)
}

/// `inserted`, given the row's index values already computed (`vals`, one per index of
/// `indexes`: an index expression runs once per row, as FormIndexDatum does).
pub fn inserted_with(
    t: &Table,
    indexes: &[BoundIndex],
    key: &[u8],
    row: &[Value],
    vals: Option<&[Option<Vec<Value>>]>,
    ctx: &ExecCtx,
) -> Result<Option<Tid>> {
    // (The tuple's length, once for all three uses.)
    let tuple = write_len(t, row, Some(key), ctx);
    if !ensure(t, indexes, ctx)? {
        // (Its TID as the estimate places it, stored with the row: its ctid and its place
        // in heap order.)
        return untracked_insert(t, indexes, key, row, vals, ctx, tuple);
    }
    let (len, exts) = unpinned_layout(t, row, ctx, tuple);
    if !exts.is_empty() {
        lock_toast(t, ctx)?;
    }
    let entries = entries_with(t, indexes, row, vals, ctx)?;
    let gist = gist_entries(t.oid, indexes, row, vals, ctx)?;
    let txn = ctx.txn.borrow().id;
    let db = &ctx.sess.db;
    // COPY's multi-insert buffer: the row waits for its batch.
    let mut parts = Some((exts, entries, gist));
    if with_batch((db.instance, t.oid, txn), |b| {
        let (exts, mut entries, mut gist) = parts.take().expect("parts");
        // (After a clash in the buffer, the flush's error stops before their entries.)
        if b.clashed {
            entries.clear();
            gist.clear();
        }
        b.rows.push(Pending { key: key.to_vec(), len, exts, entries, gist });
    })
    .is_some()
    {
        return Ok(None);
    }
    let (exts, entries, gist) = parts.expect("parts");
    let xid = ctx.txn.borrow_mut().cur_xid();
    let cid = ctx.txn.borrow_mut().output_cid();
    let xids = db.xids();
    // (The horizon before the shard's lock: it only gets older while the lock is waited for.)
    let v = vis_of(xids, t, ctx);
    let big;
    let tid = {
        let mut rf = db.models(t.oid).write();
        let RelFiles {
            heaps,
            btrees,
            bulk,
            toast,
            gist_logs,
            ..
        } = &mut *rf;
        if !heaps.contains_key(&t.oid) {
            return Ok(None);
        }
        let b = bulk.get_mut(&(t.oid, txn));
        // A big INSERT … SELECT past its first rows: they wait for the statement's end.
        if let Some(Bulk { defer: Some(d), mode, .. }) = b
            && d.deferring()
        {
            if d.batches.is_empty() {
                d.batches.push(Vec::new());
            }
            d.batches[0].push(Pending {
                key: key.to_vec(),
                len,
                exts,
                entries,
                gist,
            });
            d.rows += 1;
            (d.xid, d.cid) = (xid, cid);
            let Some(heap) = heaps.get_mut(&t.oid) else {
                return Ok(None);
            };
            if heap.versions() + d.rows <= max_versions() {
                return Ok(None);
            }
            let (est, entries) = past_model(heap, btrees, d, mode);
            drop(rf);
            untrack(db, t, Some(est));
            est_inserted(db, t.oid, entries);
            return Ok(None);
        }
        let mut single = InsertMode::single().with_fillfactor(heap_fillfactor(t));
        let mode = match b {
            Some(b) => {
                if let Some(d) = &mut b.defer {
                    d.modelled += 1;
                }
                &mut b.mode
            }
            None => &mut single,
        };
        if !exts.is_empty() {
            let tt = toast.entry(t.oid).or_default();
            let saved = save_toast(heaps, btrees, tt, &v, t.toast, exts, xid, mode.use_fsm);
            tt.rows.insert(key.to_vec(), saved);
        }
        let Some(heap) = heaps.get_mut(&t.oid) else {
            return Ok(None);
        };
        let tid = heap.insert(key, len, xid, cid, mode);
        heap.settle_left(&v);
        let entries = entries.into_iter().map(|(o, k)| (o, k, false));
        let reclaimed = index_insert(btrees, heap, &v, entries, tid, None, heap_fillfactor(t));
        super::pgstat::count_reclaimed(ctx, t.oid, reclaimed);
        gist_log(gist_logs, &gist, tid);
        // (`check_size`, without taking the lock again.)
        big = heap.versions() > max_versions();
        tid
    };
    if big {
        untrack(db, t, None);
    }
    Ok(Some(tid))
}

/// The columns an index's entries depend on, each passed to `f` (one may come more than once).
pub(crate) fn each_index_column(bix: &BoundIndex, f: &mut dyn FnMut(usize)) {
    for &i in bix.cols() {
        f(i);
    }
}

/// Whether every column index `bix`'s entries depend on (`each_index_column`) is the same in
/// `old` and `new`.
fn columns_unchanged(bix: &BoundIndex, old: &[Value], new: &[Value]) -> bool {
    // (`same` reads nothing else: the first column that differs answers.)
    bix.cols().iter().all(|&i| same(old.get(i), new.get(i)))
}

/// Whether two values are the same datum, as heap_update's HOT test and the TOAST reuse ask it
/// (datumIsEqual: their stored images, so numeric `1.0` and `1.0000`, or float `0` and `-0`,
/// differ though they compare equal).
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    // (The common kinds compared as they are: their images are equal exactly when they are.)
    let null = &Value::Null;
    match (a.unwrap_or(null), b.unwrap_or(null)) {
        (Value::Null, Value::Null) => return true,
        (Value::Bool(x), Value::Bool(y)) => return x == y,
        (Value::Int2(x), Value::Int2(y)) => return x == y,
        (Value::Int4(x), Value::Int4(y)) => return x == y,
        (Value::Int8(x), Value::Int8(y)) => return x == y,
        (Value::Oid(x), Value::Oid(y)) => return x == y,
        (Value::Date(x), Value::Date(y)) => return x == y,
        (Value::Timestamp(x), Value::Timestamp(y)) | (Value::Timestamptz(x), Value::Timestamptz(y)) => return x == y,
        (Value::Text(x), Value::Text(y)) => return x == y,
        _ => {}
    }
    // (The stored row's encoding, not the index key's: a key compares values.)
    let enc = |v: Option<&Value>| {
        let mut out = Vec::new();
        crate::storage::row::encode_value(&mut out, v.unwrap_or(&Value::Null));
        out
    };
    enc(a) == enc(b)
}

fn same_vals(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(Some(x), Some(y)))
}

/// A row is about to get a new version (heap_update: a HOT update when no indexed column
/// changed and the new version fits on the old one's page; otherwise new index entries).
/// What `updated` did: the new version's TID (None: not modelled), and whether the update was
/// a HOT one and one that put the new version on another page (pgstat_count_heap_update).
#[derive(Clone, Copy, Default)]
pub struct Updated {
    pub tid: Option<Tid>,
    pub hot: bool,
    pub newpage: bool,
}

pub fn updated(
    t: &Table,
    indexes: &[BoundIndex],
    old_key: &[u8],
    old: &[Value],
    new_key: &[u8],
    new: &[Value],
    ctx: &ExecCtx,
) -> Result<Updated> {
    // (The new version's length, once for all three uses.)
    let tuple = write_len(t, new, Some(new_key), ctx);
    if !ensure(t, indexes, ctx)? {
        let r = untracked_write(t, indexes, new_key, new, Some((old_key, old)), None, ctx, tuple)?;
        estlocks::replaced(t, old_key, Some(new_key), ctx)?;
        return Ok(r);
    }
    let db = &ctx.sess.db;
    // Out-of-line values the new version keeps as they are (none without a TOAST relation).
    // A new version with no value of its own out of line is laid out as if the old one had
    // none either (the usual case), which its write checks under the shard's write lock:
    // no read lock before it. Otherwise they are looked up first.
    let old_toast = || -> Vec<Ext> {
        (db.models(t.oid).read().toast.get(&t.oid))
            .and_then(|tt| tt.rows.get(old_key).cloned())
            .unwrap_or_default()
    };
    let mut known: Option<Vec<Ext>> = (t.toast == 0).then(Vec::new);
    let xids = db.xids();
    // (The old version's TID, whether it had an xmax, the one the new version carries, and
    // the old version's xmin.)
    let mut kept: Option<(Tid, bool, crate::txn::multixact::Xmax, u64)> = None;
    // (Whether the UPDATE changes a key column, as its executor found: `note_update_keys`.)
    let noted = UPDATE_KEYS.with(|k| k.take());
    let (tid, hot, v, big) = loop {
        let assumed = known.is_none();
        let old_exts: Vec<Ext> = known.take().unwrap_or_default();
        let pinned: HashSet<usize> = old_exts
            .iter()
            .filter(|e| new.get(e.col).is_some_and(|v| value_sig(v) == e.sig))
            .map(|e| e.col)
            .collect();
        let (len, exts) = layout_len(t, new, ctx, &pinned, tuple);
        if assumed && !exts.is_empty() {
            known = Some(old_toast());
            continue;
        }
        // New values saved out of line, or old ones deleted (toast_save_datum /
        // toast_delete_datum): the TOAST relation is opened.
        if !exts.is_empty() || old_exts.iter().any(|e| !pinned.contains(&e.col)) {
            lock_toast(t, ctx)?;
        }
        // (A summarizing index, BRIN, doesn't keep an update from being HOT.)
        let hot_ok = old_key == new_key
            && indexes
                .iter()
                .filter(|b| b.index.method != "brin")
                .all(|bix| columns_unchanged(bix, old, new));
        let xid = ctx.txn.borrow_mut().cur_xid();
        // (The horizon before the shard's lock: other sessions' readers wait while it is held.)
        let v = vis_of(xids, t, ctx);
        let big;
        let (tid, hot) = {
            let mut rf = db.models(t.oid).write();
            let RelFiles {
                heaps,
                btrees,
                toast,
                ..
            } = &mut *rf;
            if !heaps.contains_key(&t.oid) {
                return Ok(Updated::default());
            }
            if assumed
                && let Some(o) = toast.get(&t.oid).and_then(|tt| tt.rows.get(old_key)).filter(|o| !o.is_empty())
            {
                // (The old version has values out of line after all: laid out again with them.)
                known = Some(o.clone());
                continue;
            }
            if !old_exts.is_empty() || !exts.is_empty() {
                let tt = toast.entry(t.oid).or_default();
                let mut keep: Vec<Ext> = Vec::new();
                let mut gone: Vec<Ext> = Vec::new();
                for e in old_exts {
                    if pinned.contains(&e.col) {
                        keep.push(e);
                    } else {
                        gone.push(e);
                    }
                }
                keep.extend(save_toast(heaps, btrees, tt, &v, t.toast, exts, xid, true));
                delete_toast(heaps, t.toast, &gone, xid, &v);
                if old_key != new_key {
                    tt.rows.remove(old_key);
                }
                if keep.is_empty() {
                    tt.rows.remove(new_key);
                } else {
                    tt.rows.insert(new_key.to_vec(), keep);
                }
            }
            let Some(heap) = heaps.get_mut(&t.oid) else {
                return Ok(Updated::default());
            };
            let cid = ctx.txn.borrow_mut().output_cid();
            // (The old version's command id as HeapTupleHeaderAdjustCmax sets it and its
            // xmax, within the update's lookup; an update changing a key column holds the
            // row FOR UPDATE.)
            let key_changed = || match noted {
                Some(k) => k,
                None => old_key != new_key || ctx.with_catalog(|cat| super::scan::any_key_column(t, cat, |i| old.get(i) != new.get(i))),
            };
            let mut replace = |at: Tid, o: &heapsim::Tup| {
                let mode = if key_changed() { RowLockMode::Update } else { RowLockMode::NoKeyUpdate };
                let r = replaced(o, xid, mode, &v, ctx);
                kept = Some((at, o.xmax != 0, r.carried, o.xmin));
                r
            };
            let r = heap.update_cid(old_key, new_key, len, (xid, cid), hot_ok, &v, heap_fillfactor(t), &mut replace);
            heap.settle_left(&v);
            big = heap.versions() > max_versions();
            r
        };
        break (tid, hot, v, big);
    };
    // The kept xmax records (`multixact::XMAX_PREFIX`): the old version's goes, the new one's
    // lockers stay.
    if let Some((at, had, carried, old_xmin)) = kept
        && (had || carried.raw != 0)
    {
        use crate::txn::multixact as mx;
        let mut txn = ctx.txn.borrow_mut();
        if had {
            txn.put_state(mx::xmax_key(t.oid, old_key, at), None)?;
            // (And one kept while the table was too big to model.)
            txn.put_state(mx::est_xmax_key(t.oid, old_key, old_xmin), None)?;
        }
        if carried.raw != 0 {
            txn.put_state(mx::xmax_key(t.oid, new_key, tid), Some(mx::encode_xmax(carried)))?;
        }
    }
    if !hot {
        let mut ents = Vec::new();
        for bix in indexes {
            if bix.index.method != "btree" {
                continue;
            }
            let Some(nv) = index_values(bix, new, ctx)? else {
                continue;
            };
            // (Columns unchanged: values unchanged, without computing the old ones.)
            let unchanged = columns_unchanged(bix, old, new)
                || index_values(bix, old, ctx)?.is_some_and(|ov| same_vals(&ov, &nv));
            ents.push((bix.index.oid, index_key(t, bix, &nv, new, ctx), unchanged));
        }
        let gist = gist_entries(t.oid, indexes, new, None, ctx)?;
        let mut rf = db.models(t.oid).write();
        let RelFiles { heaps, btrees, gist_logs, .. } = &mut *rf;
        if let Some(heap) = heaps.get_mut(&t.oid) {
            // (The scan's pin on the updated row's page: its prune can't run there.)
            let reclaimed = index_insert(btrees, heap, &v, ents, tid, kept.map(|k| k.0.0), heap_fillfactor(t));
            super::pgstat::count_reclaimed(ctx, t.oid, reclaimed);
        }
        gist_log(gist_logs, &gist, tid);
    }
    if big {
        untrack(db, t, None);
    }
    // (pgstat_count_heap_update's newpage: the new version on another page than the old.)
    let newpage = kept.is_some_and(|k| k.0.0 != tid.0);
    Ok(Updated { tid: Some(tid), hot, newpage })
}


thread_local! {
    /// Whether the row the next `updated` replaces had a key column changed, as the UPDATE's
    /// executor found when it chose the row's lock (None: not known, `updated` finds out).
    static UPDATE_KEYS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The UPDATE about to replace a row changes a key column (`keys`): its lock is FOR UPDATE,
/// and the old version's xmax gets HEAP_KEYS_UPDATED.
pub fn note_update_keys(keys: bool) {
    UPDATE_KEYS.with(|k| k.set(Some(keys)));
}

/// The xmax kept for table `oid`'s versions (`multixact::XMAX_PREFIX`: a lock's, outliving
/// its transaction): (row key, TID, xmax, the version's xmin when kept past the model) each.
pub(super) fn kept_xmaxes(db: &Database, oid: u32) -> Result<Vec<(Vec<u8>, Tid, crate::txn::multixact::Xmax, u64)>> {
    use crate::txn::multixact as mx;
    let (a, b) = mx::xmax_range(oid);
    let mut out = Vec::new();
    for r in db.store.scan(&a, &b, db.store.visible_ts()) {
        let (k, v) = r?;
        if let (Some((row, at)), Some(x)) = (mx::split_xmax_key(&k), mx::decode_xmax(&v)) {
            let (row, xmin) = if at == mx::EST_AT {
                match mx::split_est_row(row) {
                    Some(r) => r,
                    None => continue,
                }
            } else {
                (row, 0)
            };
            out.push((row.to_vec(), at, x, xmin));
        }
    }
    Ok(out)
}

/// A heap laid out afresh gets its versions' kept xmax back (a record of a version since
/// replaced names a TID that isn't its row's any more: left alone). One kept while the table
/// was too big to model (`EST_AT`) names the row's version of the xmin it keeps.
pub(super) fn apply_xmaxes(h: &mut Heap, xmaxes: Vec<(Vec<u8>, Tid, crate::txn::multixact::Xmax, u64)>) {
    for (row, at, x, xmin) in xmaxes {
        if at == crate::txn::multixact::EST_AT {
            if let Some(tid) = h.tid_of(&row)
                && h.tuple(tid).is_some_and(|t| t.xmin == xmin)
            {
                h.set_xmax_at(tid, x);
            }
        } else if h.tid_of(&row) == Some(at) {
            h.set_xmax_at(at, x);
        }
    }
}

/// The raw command id (cmin / cmax) and raw xmax of the tuple at `tid` of `table`, when
/// modelled.
pub fn raw_cid(table: u32, tid: Tid, db: &Database) -> Option<(u32, u64)> {
    let rf = db.models(table).read();
    rf.heaps.get(&table)?.tuple(tid).map(|t| (t.cid, t.xmax))
}

/// The raw xmax and its bits of the tuple at `tid` of `table`, when modelled.
pub fn tuple_xmax(table: u32, tid: Tid, db: &Database) -> Option<crate::txn::multixact::Xmax> {
    let rf = db.models(table).read();
    rf.heaps.get(&table)?.tuple(tid).map(|t| t.xmax_of())
}

/// The MultiXact rules' view of the running transaction (`multixact::Env`): transaction
/// states as the model reads them, its own ids, the cluster's multis through its cache.
struct MxEnv<'a, 'v> {
    v: &'a Vis<'v>,
    txn: &'a mut crate::txn::Txn,
}

impl crate::txn::multixact::Env for MxEnv<'_, '_> {
    fn state(&mut self, xid: u64) -> crate::txn::multixact::XState {
        self.v.xid_state(xid)
    }
    fn is_current(&mut self, xid: u64) -> bool {
        self.txn.is_current_xid(xid)
    }
    fn members(&mut self, multi: u32) -> Arc<[crate::txn::multixact::Member]> {
        let v = self.v;
        self.txn.multi_members(multi, || v.multi_members(multi))
    }
    fn create(&mut self, members: &[crate::txn::multixact::Member]) -> u32 {
        use crate::txn::multixact as mx;
        let db = self.txn.db.clone();
        let mark = self.v.xids().next();
        let mut record = None;
        let id = self.txn.multi_for(members, || {
            let mut m = db.multis.lock();
            let id = m.create_marked(members, mark);
            record = Some(mx::encode_multi(mark, m.next_offset, members));
            id
        });
        // (Kept with the transaction's writes: what a version's kept xmax names.)
        if let Some(r) = record {
            let _ = self.txn.put_state(mx::multi_key(id), Some(r));
        }
        id
    }
}

/// What `xid`'s update (or delete) in `mode` leaves on version `o`: its command id
/// (HeapTupleHeaderAdjustCmax), its xmax (compute_new_xmax_infomask) and the new version's
/// (the old one's lockers still running).
fn replaced(o: &heapsim::Tup, xid: u64, mode: RowLockMode, v: &Vis, ctx: &ExecCtx) -> heapsim::Replace {
    use crate::txn::multixact as mx;
    let Ok(mut txn) = ctx.txn.try_borrow_mut() else {
        return heapsim::Replace::plain(o, xid, mode == RowLockMode::Update);
    };
    let here = txn.is_current_xid(o.xmin);
    let cmax = txn.adjust_cmax(o.cid, here);
    let old = o.xmax_of();
    if old.raw == 0 {
        let mut r = heapsim::Replace::plain(o, xid, mode == RowLockMode::Update);
        r.cmax = cmax;
        return r;
    }
    let mut env = MxEnv { v, txn: &mut txn };
    let carried = mx::carried_xmax(old, &mut env);
    let xmax = mx::new_xmax(old, xid, mode, true, &mut env);
    heapsim::Replace { cmax, xmax, carried }
}

/// heap_lock_tuple's mark on the locked version: row `key` of `t`, just locked in `mode` by
/// the running transaction, gets the xmax PostgreSQL's would (the locker alone, or a
/// MultiXactId with the lockers and updater still of interest); a KEY SHARE lock past a
/// running update that left the key alone marks the versions after it too
/// (heap_lock_updated_tuple). Nothing when the table isn't modelled.
pub fn row_locked(t: &Table, key: &[u8], mode: RowLockMode, ctx: &ExecCtx) -> Result<()> {
    use crate::txn::multixact as mx;
    if !ensure(t, &[], ctx)? {
        return estlocks::row_locked(t, key, mode, ctx);
    }
    let db = &ctx.sess.db;
    let xid = ctx.txn.borrow_mut().cur_xid();
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let mut rf = db.models(t.oid).write();
    let Some(heap) = rf.heaps.get_mut(&t.oid) else { return Ok(()) };
    let mine = |x: u64| ctx.txn.try_borrow().is_ok_and(|txn| txn.is_current_xid(x));
    // (The update the last version marked had: the next version must be its.)
    let mut prior = 0u64;
    let mut lock_step = |i: usize, tup: &heapsim::Tup, txn: &mut crate::txn::Txn| -> (Option<mx::Xmax>, bool) {
        let mut env = MxEnv { v: &v, txn };
        let old = tup.xmax_of();
        let updater = mx::updater(old, |m| Some(mx::Env::members(&mut env, m)));
        if i == 0 {
            if mx::already_locked(old, mode, &mut env) {
                return (None, false);
            }
            let follow = mode == RowLockMode::KeyShare
                && updater != 0
                && old.bits & mx::KEYS_UPDATED == 0
                && mx::Env::state(&mut env, updater) == mx::XState::Running;
            prior = updater;
            return (Some(mx::new_xmax(old, xid, mode, false, &mut env)), follow);
        }
        // heap_lock_updated_tuple_rec: a version the update made, not aborted.
        if tup.xmin != prior || mx::Env::state(&mut env, tup.xmin) == mx::XState::Aborted {
            return (None, false);
        }
        let members: Vec<mx::Member> = if old.raw == 0 {
            Vec::new()
        } else if old.is_multi() {
            mx::Env::members(&mut env, old.raw as u32).to_vec()
        } else {
            vec![mx::Member { xid: old.raw, status: old.single_status() }]
        };
        // (test_lockmode_for_conflict: ours already, or a committed update of the key.)
        let mut ours = false;
        for m in &members {
            if mx::Env::is_current(&mut env, m.xid) {
                ours = true;
            } else if m.status.is_update()
                && mx::Env::state(&mut env, m.xid) == mx::XState::Committed
                && m.status.mode().conflicts_with(mode)
            {
                return (None, false);
            }
        }
        let set = (!ours).then(|| mx::new_xmax(old, xid, mode, false, &mut env));
        prior = updater;
        (set, updater != 0)
    };
    let mut lock = |i: usize, at: Tid, tup: &heapsim::Tup| -> (Option<mx::Xmax>, bool) {
        let Ok(mut txn) = ctx.txn.try_borrow_mut() else { return (None, false) };
        let (set, go_on) = lock_step(i, tup, &mut txn);
        // (Kept: what the version's xmax is after a restart or a crash.)
        if let Some(x) = set
            && txn.put_state(mx::xmax_key(t.oid, key, at), Some(mx::encode_xmax(x))).is_err()
        {
            return (None, false);
        }
        (set, go_on)
    };
    heap.lock_tuple(key, &v, &mine, &mut lock);
    Ok(())
}

/// A heap tuple's length (t_len) for `row`, its values that go out of line taken out (`layout`).
pub fn row_tuple_len(t: &Table, row: &[Value], ctx: &ExecCtx) -> usize {
    layout(t, row, ctx, &HashSet::new()).0
}

/// heap_delete of rows of table `t`, too big to model (each key, its tuple's length, the TID
/// it is stored with when known): each version stays on its page dead until a prune
/// (`estpages`), as the pages updates changed keep theirs. A
/// row's page as an update finds it (`untracked_write`); a row placed nowhere is left out.
fn est_deleted<'a>(t: &Table, rows: impl Iterator<Item = (&'a [u8], usize, Option<Tid>)>, ctx: &ExecCtx) {
    let xid = ctx.txn.borrow_mut().cur_xid();
    let db = &ctx.sess.db;
    let mut rf = db.models(t.oid).write();
    let Some(e) = rf.estimated.get_mut(&t.oid) else { return };
    e.vm = None;
    let mut rec = db.relfiles.pages.write();
    // (The run and the record's page slot the previous row was in: the next is likely there.)
    let (mut run, mut slot) = (0, 0);
    for (key, len, stored) in rows {
        let h = key_hash(key);
        let at = e.moved.get(&h).copied().or(stored).or_else(|| e.run_tid(key, &mut run));
        if let Some(at) = at.or_else(|| rec.row(h).map(|r| (r.0, 0))) {
            rec.deleted_on(e, t.oid, at, len, xid, &mut slot);
        }
        // (The row is gone: an entry for its key is no row's now.)
        rec.row_moved(h, None, false);
    }
}

/// A row is about to be deleted (heap_delete, and its out-of-line values).
pub fn deleted(t: &Table, indexes: &[BoundIndex], key: &[u8], old: &[Value], ctx: &ExecCtx) -> Result<()> {
    if !ensure(t, indexes, ctx)? {
        if t.toast != 0 && toast_gone(t, old, None, ctx) {
            lock_toast(t, ctx)?;
        }
        let len = layout(t, old, ctx, &HashSet::new()).0;
        est_deleted(t, std::iter::once((key, len, scanned_tid(t.oid, key).flatten())), ctx);
        return estlocks::replaced(t, key, None, ctx);
    }
    let db = &ctx.sess.db;
    // toast_delete: a row with out-of-line values opens the TOAST relation.
    let external = t.toast != 0
        && (db.models(t.oid).read().toast.get(&t.oid))
            .and_then(|tt| tt.rows.get(key))
            .is_some_and(|e| !e.is_empty());
    if external {
        lock_toast(t, ctx)?;
    }
    let xid = ctx.txn.borrow_mut().cur_xid();
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let mut rf = db.models(t.oid).write();
    let RelFiles { heaps, toast, .. } = &mut *rf;
    if let Some(heap) = heaps.get_mut(&t.oid) {
        // (The deleting command's cmax (HeapTupleHeaderAdjustCmax) and the version's xmax,
        // within the delete's lookup.)
        let mut had = None;
        let mut replace = |at: Tid, o: &heapsim::Tup| {
            if o.xmax != 0 {
                had = Some((at, o.xmin));
            }
            replaced(o, xid, RowLockMode::Update, &v, ctx)
        };
        heap.delete_cid(key, xid, &v, &mut replace);
        // (Its kept xmax record goes, and one kept while the table was too big to model.)
        if let Some((at, xmin)) = had {
            let mut txn = ctx.txn.borrow_mut();
            txn.put_state(crate::txn::multixact::xmax_key(t.oid, key, at), None)?;
            txn.put_state(crate::txn::multixact::est_xmax_key(t.oid, key, xmin), None)?;
        }
    }
    if let Some(exts) = toast.get(&t.oid).and_then(|tt| tt.rows.get(key)) {
        delete_toast(heaps, t.toast, exts, xid, &v);
    }
    Ok(())
}

/// `deleted` of a bulk DELETE's rows `keys` (each locked), in their order, with the model's
/// lock taken once: the table's model checked once, its rows' tuples deleted under one write
/// lock (their kept xmax records after it). Past the model, `gone(i)` says whether row `i`'s
/// values went out of line in its tuple (`toast_gone`), asked of each row until one has, as
/// the TOAST relation is locked then; `sized(i)` gives row `i`'s tuple length and the TID it is
/// stored with, when known, for the pages it leaves dead tuples on (`est_deleted`).
pub fn deleted_rows(
    t: &Table,
    indexes: &[BoundIndex],
    keys: &[&[u8]],
    gone: &mut dyn FnMut(usize) -> Result<bool>,
    sized: &mut dyn FnMut(usize) -> Result<(usize, Option<Tid>)>,
    ctx: &ExecCtx,
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    if !ensure(t, indexes, ctx)? {
        if t.toast != 0 {
            for i in 0..keys.len() {
                if gone(i)? {
                    lock_toast(t, ctx)?;
                    break;
                }
            }
        }
        let mut rows = Vec::with_capacity(keys.len());
        for (i, k) in keys.iter().enumerate() {
            let (len, tid) = sized(i)?;
            rows.push((*k, len, tid));
        }
        est_deleted(t, rows.into_iter(), ctx);
        for key in keys {
            estlocks::replaced(t, key, None, ctx)?;
        }
        return Ok(());
    }
    let db = &ctx.sess.db;
    // toast_delete: a row with out-of-line values opens the TOAST relation.
    let external = t.toast != 0
        && (db.models(t.oid).read().toast.get(&t.oid))
            .is_some_and(|tt| keys.iter().any(|k| tt.rows.get(*k).is_some_and(|e| !e.is_empty())));
    if external {
        lock_toast(t, ctx)?;
    }
    let xid = ctx.txn.borrow_mut().cur_xid();
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let mut kept: Vec<(usize, Tid, u64)> = Vec::new();
    {
        let mut rf = db.models(t.oid).write();
        let RelFiles { heaps, toast, .. } = &mut *rf;
        for (i, key) in keys.iter().enumerate() {
            if let Some(heap) = heaps.get_mut(&t.oid) {
                let mut had = None;
                let mut replace = |at: Tid, o: &heapsim::Tup| {
                    if o.xmax != 0 {
                        had = Some((at, o.xmin));
                    }
                    replaced(o, xid, RowLockMode::Update, &v, ctx)
                };
                heap.delete_cid(key, xid, &v, &mut replace);
                if let Some((at, xmin)) = had {
                    kept.push((i, at, xmin));
                }
            }
            if let Some(exts) = toast.get(&t.oid).and_then(|tt| tt.rows.get(*key)) {
                delete_toast(heaps, t.toast, exts, xid, &v);
            }
        }
    }
    // (Their kept xmax records go, and those kept while the table was too big to model.)
    let mut txn = ctx.txn.borrow_mut();
    for (i, at, xmin) in kept {
        txn.put_state(crate::txn::multixact::xmax_key(t.oid, keys[i], at), None)?;
        txn.put_state(crate::txn::multixact::est_xmax_key(t.oid, keys[i], xmin), None)?;
    }
    Ok(())
}

/// Whether a deleted row's values `old` went out of line in its tuple (heap_toast_delete
/// has values to delete: `deleted` locks the TOAST relation).
pub fn toast_gone_old(t: &Table, old: &[Value], ctx: &ExecCtx) -> bool {
    // (`toast_gone` without a new row; not a call of it, which UPDATE's and COPY's sizing
    // take inline.)
    old.iter().any(may_toast) && !layout(t, old, ctx, &HashSet::new()).1.is_empty()
}

/// Where the heap model has row `key`'s latest version, one another transaction is writing
/// included (a wait for that transaction names it). None when the table isn't modelled.
pub fn modelled_tid(table: u32, key: &[u8], ctx: &ExecCtx) -> Option<Tid> {
    ctx.sess.db.models(table).read().heaps.get(&table)?.tid_of(key)
}

thread_local! {
    /// Scans that pruned their table's pages before they read it (`EstPrune::all_now`), for tests.
    pub static PRUNED_FIRST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A scan of an estimated heap checks each page once per visit, before
/// the filter or the command using its rows can change the free space.
pub(super) struct EstPrune {
    last: Option<u32>,
    minfree: usize,
    run: usize,
    index: Option<Arc<EstIndexPages>>,
}

/// Workers mark the pending heap pages reached by their entries before
/// applying filters or partial aggregates. The leader prunes each one
/// once, so workers sharing a page never compete for the cleanup lock.
pub(super) struct EstIndexPages {
    db: Arc<Database>,
    table: u32,
    minfree: usize,
    completed: std::sync::atomic::AtomicBool,
    visited: FastMap<u32, std::sync::atomic::AtomicBool>,
}

impl Drop for EstIndexPages {
    fn drop(&mut self) {
        // A stopped scan (LIMIT, park or error) has no executor context
        // for statistics. The last owner still knows exactly which pages
        // the workers reached. Never infer a full scan on this path.
        if !*self.completed.get_mut() {
            for (&page, seen) in &mut self.visited {
                if *seen.get_mut() {
                    prune_estimated(&self.db, self.table, page, self.minfree);
                }
            }
        }
    }
}

impl EstIndexPages {
    pub(super) fn mark(&self, rows: &crate::storage::batch::RowBatch, first: usize, headers: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let files = &self.db.relfiles;
        let mut shard = None;
        let mut run = 0;
        let mut last = None;
        for i in first..rows.len() {
            let tid = if headers { super::scan::stored_tid(rows.get(i).1) } else { None };
            let page = tid.map(|t| t.0).or_else(|| {
                let rf = shard.get_or_insert_with(|| files.of(self.table).read());
                rf.estimated.get(&self.table)?.scan_page(rows.key(i), &mut run, files)
            });
            if page != last && let Some(p) = page && let Some(seen) = self.visited.get(&p) {
                seen.store(true, Relaxed);
            }
            last = page;
        }
    }
}

impl EstHeap {
    fn scan_page(&self, key: &[u8], run: &mut usize, files: &Models) -> Option<u32> {
        let h = key_hash(key);
        self.moved.get(&h).copied().or_else(|| self.run_tid(key, run)).map(|t| t.0)
            .or_else(|| files.pages.read().row(h).map(|r| r.0))
    }
}

impl EstPrune {
    pub(super) fn start(t: &Table, ctx: &ExecCtx) -> Option<Self> {
        let files = &ctx.sess.db.relfiles;
        if !files.maybe_untracked(t.oid) || files.of(t.oid).read().estimated.get(&t.oid)?.prune_pages == 0 {
            return None;
        }
        Some(Self { last: None, minfree: heapsim::prune_minfree(heap_fillfactor(t)), run: 0, index: None })
    }

    pub(super) fn read(&mut self, table: u32, key: &[u8], tid: Option<Tid>, ctx: &ExecCtx) {
        let db = &ctx.sess.db;
        let shard = db.models(table);
        let page = match tid {
            Some((b, _)) => b,
            None => {
                let rf = shard.read();
                let Some(e) = rf.estimated.get(&table) else { return };
                if e.prune_pages == 0 {
                    return;
                }
                let Some(b) = e.scan_page(key, &mut self.run, &db.relfiles) else { return };
                b
            }
        };
        self.visit(table, page, ctx);
    }

    /// Bound the workers' shared set by the retained page record, even
    /// for a scan of a much larger index. Later writers are too recent
    /// for the scan's snapshot to permit pruning.
    pub(super) fn index_pages(&mut self, table: u32, ctx: &ExecCtx) -> Option<Arc<EstIndexPages>> {
        let db = ctx.sess.db.clone();
        let visited: FastMap<_, _> = db.relfiles.pages.read().pending(table).map(|p| (p, false.into())).collect();
        if visited.is_empty() {
            return None;
        }
        let pages = Arc::new(EstIndexPages { db, table, minfree: self.minfree, completed: false.into(), visited });
        self.index = Some(pages.clone());
        Some(pages)
    }

    /// Workers can filter or aggregate every row before the leader
    /// sees it. Only a full sequential scan visits every pending page.
    pub(super) fn complete(mut self, table: u32, full: bool, ctx: &ExecCtx) {
        if let Some(index) = self.index.take() {
            for (&page, seen) in &index.visited {
                if seen.load(std::sync::atomic::Ordering::Relaxed) {
                    self.visit(table, page, ctx);
                }
            }
            index.completed.store(true, std::sync::atomic::Ordering::Relaxed);
        } else if full {
            let pages: Vec<_> = ctx.sess.db.relfiles.pages.read().pending(table).collect();
            for page in pages {
                self.visit(table, page, ctx);
            }
        }
    }

    /// Every pending page visited now, by a scan that will read the whole table while nothing
    /// looks at its pages: what `read` would do on the way, without asking for each row's page.
    pub(super) fn all_now(mut self, table: u32, ctx: &ExecCtx) -> Result<()> {
        let pages: Vec<_> = ctx.sess.db.relfiles.pages.read().pending(table).collect();
        for page in pages {
            ctx.check()?;
            self.visit(table, page, ctx);
        }
        PRUNED_FIRST.set(PRUNED_FIRST.get() + 1);
        Ok(())
    }

    pub(super) fn visit(&mut self, table: u32, page: u32, ctx: &ExecCtx) {
        if self.last.replace(page) == Some(page) {
            return;
        }
        let reclaimed = prune_estimated(&ctx.sess.db, table, page, self.minfree);
        super::pgstat::count_reclaimed(ctx, table, reclaimed);
    }
}

fn prune_estimated(db: &Database, table: u32, page: u32, minfree: usize) -> u64 {
    let shard = db.models(table);
    {
        // Another reader may have finished pruning since start().
        let Some(rf) = shard.try_read() else { return 0 };
        let Some(e) = rf.estimated.get(&table) else { return 0 };
        if e.prune_pages == 0 || !db.relfiles.pages.read().pending_at(e, table, page, minfree) {
            return 0;
        }
    }
    let Some(mut rf) = shard.try_write() else { return 0 };
    let Some(e) = rf.estimated.get_mut(&table) else { return 0 };
    let before = e.page_left(page);
    let reclaimed = db.relfiles.pages.write().prune_on(e, table, page, minfree, db.xids());
    if e.page_left(page) != before {
        estkeep::touched(db, table, e);
    }
    reclaimed
}

/// A sequential scan of the table starts: every page it reads may be pruned.
pub fn scanned(table: u32, ctx: &ExecCtx) {
    scanned_pages(table, 0, None, ctx);
}

/// A sequential scan reads pages `from..to` (heapgetpage): each may be pruned as it is
/// read. None for `to`: up to the end.
pub fn scanned_pages(table: u32, from: u32, to: Option<u32>, ctx: &ExecCtx) {
    let db = &ctx.sess.db;
    let xids = db.xids();
    let ff = fillfactor_in(table, ctx);
    // (Under the read lock first: pages with nothing to prune change nothing that shows, and
    // concurrent scans and writers of the table don't wait behind each other for them.)
    {
        let rf = db.models(table).read();
        let Some(heap) = rf.heaps.get(&table) else { return };
        let v = vis_for(xids, table, ctx);
        let end = to.unwrap_or(heap.nblocks()).min(heap.nblocks());
        if !(from..end).any(|b| heap.prune_wanted(b, &v, ff)) {
            return;
        }
    }
    // (Not while someone holds the lock: heap_page_prune_opt's conditional cleanup lock.)
    let Some(mut rf) = db.models(table).try_write() else { return };
    let mut reclaimed = 0;
    if let Some(heap) = rf.heaps.get_mut(&table) {
        let v = vis_for(xids, table, ctx);
        let end = to.unwrap_or(heap.nblocks()).min(heap.nblocks());
        for b in from..end {
            reclaimed += heap.prune_opt(b, &v, ff);
        }
    }
    drop(rf);
    super::pgstat::count_reclaimed(ctx, table, reclaimed);
}

/// Whether index scans fetching rows of `table` can't change the models
/// (`fetched`'s pruning, `index_scanned`'s LP_DEAD marks): neither is modelled, or every
/// page the scan can reach is all-visible. A batched heap lookup can also
/// skip a tail of empty pages. Keep the stricter check for other scans.
pub fn fetches_change_nothing(table: u32, db: &Database, allow_empty_tail: bool) -> bool {
    let rf = db.models(table).read();
    rf.heaps.get(&table).is_none_or(|h| h.all_visible_pages() >= h.nblocks() || (allow_empty_tail && h.lookup_pages_visible()))
}

/// Can an ordered bitmap scan take its chunks in physical heap order?
pub(super) fn bitmap_in_heap_order(table: u32, db: &Database) -> bool {
    db.models(table).read().heaps.get(&table).is_some_and(|h| h.bitmap_in_heap_order())
}

/// Restore a forward btree scan's order within one equal key. On an
/// all-visible heap the current TID identifies the visible version. As in
/// `row_roots`, HOT updates keep the index entry at its chain's root.
/// Leave the scan to the executor if the model changed or lacks a row.
pub(super) fn order_lookup(db: &Database, table: u32, keys: &[u8], spans: &mut [(u32, u32)]) -> bool {
    let rf = db.models(table).read();
    let Some(h) = rf.heaps.get(&table) else { return false };
    if !h.lookup_pages_visible() {
        return false;
    }
    let mut placed = true;
    spans.sort_by_cached_key(|&(a, b)| {
        let tid = h.tid_of(&keys[a as usize..b as usize]);
        placed &= tid.is_some();
        tid.map(|t| h.hot_root(t))
    });
    placed
}

/// What an index or bitmap heap scan needs to note its fetches (`Fetcher::fetched`),
/// taken once per scan: whether the relation is a temporary one (its pruning horizon), and
/// a watch on every page being all-visible, when they are (nothing to prune then: no lock,
/// no lookup).
pub struct Fetcher {
    table: u32,
    db: Arc<Database>,
    /// A temporary relation's: its transaction's id (`vis_for`).
    temp: Option<Option<u64>>,
    visible: Option<heapsim::VisWatch>,
    /// The heap's prune hints, and whether rows' stored TIDs are the model's.
    hints: (Arc<heapsim::PruneHints>, bool),
    last: Option<u32>,
    /// Dead tuples its prunes reclaimed, not counted yet (`take_reclaimed`).
    reclaimed: u64,
    /// The table's fillfactor as the scan's statement sees it (its prunes' free-space test).
    ff: usize,
}

impl Fetcher {
    /// None when the table's heap isn't modelled.
    pub fn new(table: u32, ctx: &ExecCtx) -> Option<Fetcher> {
        let db = ctx.sess.db.clone();
        let (visible, hints) = with_read_side(&db, table, true, |r, _| (r.watch(), r.prune_hints()))?;
        let temp = temp_rel(table, ctx).then(|| ctx.txn.borrow().xid_if_assigned());
        let ff = fillfactor_in(table, ctx);
        Some(Fetcher { table, db, temp, visible, hints, last: None, reclaimed: 0, ff })
    }

    fn vis(&self) -> Vis<'_> {
        match self.temp {
            Some(own) => Vis::temp(self.db.xids(), own),
            None => Vis::new(self.db.xids()).with_multis(&self.db.multis),
        }
    }

    /// Whether a kept plan's scan may keep this fetcher for its next execution: every page
    /// is still all-visible (it notes nothing then; a page that stops being so is seen at its
    /// next fetch, as within one execution), and it holds nothing of this transaction (a
    /// temporary table's horizon is its transaction's). The table's database and id table
    /// are the same for as long as the plan is.
    pub fn keeps(&self) -> bool {
        self.temp.is_none() && self.visible.as_ref().is_some_and(heapsim::VisWatch::holds)
    }

    /// Whether every page is all-visible, as last found (no lock: `VisWatch::holds`).
    pub fn all_visible(&self) -> bool {
        self.visible.as_ref().is_some_and(heapsim::VisWatch::holds)
    }

    /// The scan starts over (a nested loop's rescan): the next fetch reaches its page anew.
    pub fn restart(&mut self) {
        self.last = None;
    }

    /// The dead tuples its fetches' prunes reclaimed since the last call
    /// (pgstat_update_heap_dead_tuples, `pgstat::count_reclaimed`).
    pub fn take_reclaimed(&mut self) -> u64 {
        std::mem::take(&mut self.reclaimed)
    }

    /// The row under `key` was fetched (heap_page_prune_opt on reaching another page).
    pub fn fetched(&mut self, key: &[u8]) {
        self.last = self.fetch(key);
    }

    /// `fetched`, with the TID the row was stored with (`scan::stored_tid`): its page is
    /// known without a lookup, and its prune hint says without the model's lock whether
    /// reaching it can prune it.
    pub fn fetched_at(&mut self, key: &[u8], tid: Option<Tid>) {
        if self.visible.as_ref().is_some_and(heapsim::VisWatch::holds) {
            return;
        }
        let Some((blk, _)) = tid.filter(|_| self.hints.1) else {
            return self.fetched(key);
        };
        if self.last == Some(blk) {
            return;
        }
        let horizon = match self.temp {
            Some(own) => self.db.xids().temp_horizon(own),
            None => self.db.xids().horizon(),
        };
        match self.hints.0.may_prune(blk, horizon, self.ff) {
            Some(false) => self.last = Some(blk),
            Some(true) => {
                // (Skipped while the models' lock is held: `fetched`.)
                let v = self.vis();
                if let Some(mut rf) = self.db.models(self.table).try_write()
                    && let Some(heap) = rf.heaps.get_mut(&self.table)
                {
                    self.reclaimed += heap.prune_opt(blk, &v, self.ff);
                }
                self.last = Some(blk);
            }
            None => {
                // (The hints were replaced: the heap's new ones, then this row again.)
                let hints = self.db.models(self.table).read().heaps.get(&self.table).map(heapsim::Heap::prune_hints);
                match hints {
                    Some(h) if h.0.may_prune(blk, horizon, self.ff).is_some() => {
                        self.hints = h;
                        self.fetched_at(key, tid);
                    }
                    _ => self.fetched(key),
                }
            }
        }
    }

    /// An index-only scan's entries whose rows are `keys` (data keys, in the entries' order),
    /// taken as PostgreSQL's index-only scan takes each: an entry on a page the visibility map
    /// marks all-visible is read from the index alone; one on a page that isn't is a heap
    /// fetch, its page reached as `fetched` reaches it (pruned as heap_page_prune_opt prunes
    /// it). The page is that of the version the scan's snapshot sees (`seen`: what an entry it
    /// returns points into), its bit read as the entries are taken (nothing between them
    /// writes: the model's lock is held for them). Returns the fetches. (A heap no longer
    /// modelled: every entry a fetch, as the row-at-a-time scan counts them.)
    pub fn index_only(&mut self, keys: &[&[u8]], seen: &dyn Fn(u64) -> bool) -> u64 {
        if self.visible.as_ref().is_some_and(heapsim::VisWatch::holds) {
            return 0;
        }
        self.visible = None;
        let (mut last, mut reclaimed, mut n) = (self.last, 0, 0);
        {
            let v = self.vis();
            // (Waited for: a worker's prunes aren't left to another's reads of the model, as
            // `fetch` leaves them, which would leave pages unpruned the serial scan prunes.)
            let mut rf = self.db.models(self.table).write();
            let Some(heap) = rf.heaps.get_mut(&self.table) else {
                return keys.len() as u64;
            };
            if heap.all_visible_pages() >= heap.nblocks() {
                return 0;
            }
            for k in keys {
                // (Where the snapshot's version is on another page than the newest, the link
                // back to it is kept only while the newest's transaction may still abort
                // (`far_prev`); past that, the newest's page, which its update made not
                // all-visible too.)
                let Some((blk, _)) = heap.locate_seen(k, &v, seen).or_else(|| heap.locate(k, &v)) else { continue };
                if heap.page_all_visible(blk) {
                    continue;
                }
                n += 1;
                if last != Some(blk) && heap.prune_wanted(blk, &v, self.ff) {
                    reclaimed += heap.prune_opt(blk, &v, self.ff);
                }
                last = Some(blk);
            }
        }
        (self.last, self.reclaimed) = (last, self.reclaimed + reclaimed);
        n
    }

    /// `fetched` for rows handed out together, in row order (nothing between them writes).
    pub fn fetched_run<'k>(&mut self, keys: impl Iterator<Item = &'k [u8]>) {
        for k in keys {
            self.fetched(k);
        }
    }

    fn fetch(&mut self, key: &[u8]) -> Option<u32> {
        if self.visible.as_ref().is_some_and(heapsim::VisWatch::holds) {
            return self.last;
        }
        self.visible = None;
        let v = self.vis();
        {
            let rf = self.db.models(self.table).read();
            let heap = rf.heaps.get(&self.table)?;
            if heap.all_visible_pages() >= heap.nblocks() {
                return None;
            }
            let blk = heap.locate(key, &v).map(|t| t.0);
            if blk.is_none_or(|b| self.last == Some(b) || !heap.prune_wanted(b, &v, self.ff)) {
                return blk;
            }
        }
        // (Skipped while the models' lock is held: `fetched`.)
        let Some(mut rf) = self.db.models(self.table).try_write() else {
            return self.db.models(self.table).read().heaps.get(&self.table)?.locate(key, &v).map(|t| t.0);
        };
        let heap = rf.heaps.get_mut(&self.table)?;
        let blk = heap.locate(key, &v)?.0;
        if self.last != Some(blk) {
            self.reclaimed += heap.prune_opt(blk, &v, self.ff);
        }
        Some(blk)
    }
}

/// A modelled heap's index-only scan read in parallel (`scan::start_parallel_index`): each
/// chunk's entries taken as PostgreSQL's index-only scan takes them (`Fetcher::index_only`),
/// the chunk's fetches and the dead tuples their prunes reclaimed added up in `counts` for the
/// scan's statistics, which counts them at its end.
pub struct IosVis {
    heap: IosHeap,
    counts: Arc<IosCounts>,
}

enum IosHeap {
    Model(Fetcher, Arc<(crate::types::snapshot::Snapshot, Option<u64>)>),
    Estimated(u32, Arc<Database>, u64),
}

/// What a scan's `IosVis`es fetched and reclaimed.
#[derive(Debug, Default)]
pub struct IosCounts {
    pub fetched: std::sync::atomic::AtomicU64,
    pub reclaimed: std::sync::atomic::AtomicU64,
}

impl IosVis {
    /// None when the table's heap isn't modelled. `snap`: `IosVis::snapshot`.
    pub fn new(table: u32, counts: Arc<IosCounts>, snap: Arc<(crate::types::snapshot::Snapshot, Option<u64>)>, ctx: &ExecCtx) -> Option<IosVis> {
        Some(IosVis { heap: IosHeap::Model(Fetcher::new(table, ctx)?, snap), counts })
    }

    pub(super) fn estimated(table: u32, counts: Arc<IosCounts>, ts: u64, ctx: &ExecCtx) -> Self {
        Self { heap: IosHeap::Estimated(table, ctx.sess.db.clone(), ts), counts }
    }

    /// The model's snapshot of the scan's transaction, taken as it begins (the transactions
    /// that committed before it are those whose rows its entries are).
    pub fn snapshot(ctx: &ExecCtx) -> Arc<(crate::types::snapshot::Snapshot, Option<u64>)> {
        let own = ctx.txn.borrow().xid_if_assigned();
        Arc::new((ctx.sess.db.xids().snapshot(own), own))
    }

    /// Whether every page of the heap is all-visible as the model watches it (`Fetcher::
    /// all_visible`): `entries` then counts no fetch and reads no key.
    pub fn all_visible(&self) -> bool {
        matches!(&self.heap, IosHeap::Model(f, _) if f.all_visible())
    }

    /// The entries whose rows are `keys` taken (`Fetcher::index_only`).
    pub fn entries(&mut self, keys: &[&[u8]]) {
        use std::sync::atomic::Ordering::Relaxed;
        let (n, r) = match &mut self.heap {
            IosHeap::Model(f, snapshot) => {
                let (snap, own) = &**snapshot;
                let n = f.index_only(keys, &|x| snap.visible(x) || Some(x) == *own);
                (n, f.take_reclaimed())
            }
            IosHeap::Estimated(table, db, ts) => {
                let mut run = 0;
                let n = keys.iter().filter(|key| !entry_visible(*table, key, &mut run, db, || Some(*ts))).count();
                (n as u64, 0)
            }
        };
        if n > 0 {
            self.counts.fetched.fetch_add(n, Relaxed);
        }
        if r > 0 {
            self.counts.reclaimed.fetch_add(r, Relaxed);
        }
    }
}

/// Logical apply found the row stored under `key` through its replica identity index `bix`
/// (RelationFindReplTupleByIndex): that index scan's upkeep, as an executor's point lookup
/// has it. The dead entries passed before the row's are marked (_bt_killitems at
/// index_endscan; the primary key's, whose entries the data key names) and the row's page
/// is pruned (heap_page_prune_opt at the heap fetch). Without it a subscriber's updated
/// pages were never pruned: every update past a page's free space went to another page,
/// non-HOT, with new index entries PostgreSQL's subscriber doesn't make.
pub fn identity_fetched(t: &Table, bix: &BoundIndex, key: &[u8], ctx: &ExecCtx) {
    if bix.index.id == 0 && bix.index.method == "btree" {
        identity_kills(t, bix.index.oid, key, ctx);
    }
    fetched(t.oid, key, None, ctx);
}

/// RelationFindReplTupleByIndex's scan of the primary key's entries of row `key` (a data
/// key): the entries it passes before the row's live one (in index order: by heap TID)
/// whose tuples are dead to everyone are marked LP_DEAD; it stops at the live one.
fn identity_kills(t: &Table, index: u32, key: &[u8], ctx: &ExecCtx) {
    let db = &ctx.sess.db;
    let Some(k) = key.strip_prefix(&index_prefix(t.oid, 0)[..]) else { return };
    let hi = prefix_end(k);
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let dead = |rf: &RelFiles, first: bool| -> Option<Vec<(u32, usize)>> {
        let (heap, bt) = (rf.heaps.get(&t.oid)?, rf.btrees.get(&index)?);
        if heap.visibility_watch().is_some() {
            return None;
        }
        let all_dead = |tid: Tid| heap.chain_dead(tid, &v);
        Some(match heap.locate(key, &v) {
            Some(live) => bt.dead_before(Some(k), Some(&hi[..]), &all_dead, heap.hot_root(live), first),
            // (No live row: the scan reads the whole run.)
            None => bt.dead_before(Some(k), Some(&hi[..]), &all_dead, (u32::MAX, u16::MAX), first),
        })
    };
    // (First under the read lock: usually nothing is dead.)
    if dead(&db.models(t.oid).read(), true).is_none_or(|m| m.is_empty()) {
        return;
    }
    // (While someone holds the lock, nothing is marked, as _bt_killitems marks only what it can.)
    let Some(mut rf) = db.models(t.oid).try_write() else { return };
    if let Some(marks) = dead(&rf, false)
        && let Some(bt) = rf.btrees.get_mut(&index)
    {
        bt.set_dead(&marks);
    }
}

/// An index or bitmap heap fetch: prune when reaching a different heap page.
/// All-visible heaps need no lookup. None means no block was visited. (A scan fetching many
/// rows holds a `Fetcher`.)
pub fn fetched(table: u32, key: &[u8], last: Option<u32>, ctx: &ExecCtx) -> Option<u32> {
    let db = &ctx.sess.db;
    let ff = fillfactor_in(table, ctx);
    {
        let rf = db.models(table).read();
        let heap = rf.heaps.get(&table)?;
        if heap.all_visible_pages() >= heap.nblocks() {
            return None;
        }
    }
    let xids = db.xids();
    let v = vis_for(xids, table, ctx);
    {
        let rf = db.models(table).read();
        let heap = rf.heaps.get(&table)?;
        let blk = heap.locate(key, &v).map(|t| t.0);
        if blk.is_none_or(|b| last == Some(b) || !heap.prune_wanted(b, &v, ff)) {
            return blk;
        }
    }
    // A page that needs pruning is located again under the write lock: another
    // backend may have changed its tuple after the read lock was released. (Not when
    // someone holds the lock: heap_page_prune_opt skips a page it can't lock for cleanup.)
    let Some(mut rf) = db.models(table).try_write() else {
        return db.models(table).read().heaps.get(&table)?.locate(key, &v).map(|t| t.0);
    };
    let heap = rf.heaps.get_mut(&table)?;
    let blk = heap.locate(key, &v)?.0;
    if last != Some(blk) {
        let reclaimed = heap.prune_opt(blk, &v, ff);
        drop(rf);
        super::pgstat::count_reclaimed(ctx, table, reclaimed);
    }
    Some(blk)
}

/// An index scan of btree `index` over storage key ranges `ranges` (each key starting
/// with `prefix`, the index's): the entries it passes whose heap tuples are all dead get
/// LP_DEAD, for a later insertion's simple deletion to reclaim. With `entries`, the
/// entries the scan returns (those not LP_DEAD before it), in index order: each heap TID
/// and whether its page isn't all-visible (an index-only scan's heap fetch); None when
/// the index isn't modelled.
pub fn index_scanned(
    table: u32,
    index: u32,
    prefix: &[u8],
    ranges: &[(Vec<u8>, Vec<u8>)],
    entries: bool,
    ctx: &ExecCtx,
) -> Option<Vec<(Tid, bool)>> {
    let xids = ctx.sess.db.xids();
    let v = vis_for(xids, table, ctx);
    let ranges: Vec<_> = ranges.iter().map(|(lo, hi)| (lo.strip_prefix(prefix), hi.strip_prefix(prefix))).collect();
    mark_passed(&ctx.sess.db, table, index, &v, &ranges, entries, entries)
}

/// `index_scanned`'s marks over model key ranges (None: unbounded).
fn mark_passed(
    db: &Database,
    table: u32,
    index: u32,
    v: &Vis,
    ranges: &[(Option<&[u8]>, Option<&[u8]>)],
    entries: bool,
    wait: bool,
) -> Option<Vec<(Tid, bool)>> {
    // (Each entry's page not all-visible, where `wait`: a scan's marks count them only.)
    // First under the read lock: an index whose entries have nothing to kill (the usual
    // case) changes nothing, and concurrent scans of it don't serialize. (A scan's marks
    // alone, entries not wanted, are left while a writer holds the lock or waits for it, as
    // _bt_killitems leaves them on a leaf page changed since the scan read it: under many
    // writers each scan's mark waited behind the table's writes, and a writer preempted
    // holding the lock stopped every scan of the table.)
    {
        // (`wait`: the entries wanted whatever the writers do; else, a scan's marks with the
        // entries they walk (`Kills`, for idx_tup_read), left as marks alone are.)
        let rf = if wait { Some(db.models(table).read()) } else { db.models(table).try_read() }?;
        let (Some(heap), Some(bt)) = (rf.heaps.get(&table), rf.btrees.get(&index)) else {
            return None;
        };
        let all_dead = |t: Tid| heap.chain_dead(t, v);
        let mut seen = entries.then(Vec::new);
        let mut kill = false;
        for (lo, hi) in ranges {
            if bt.kill_needed(*lo, *hi, &all_dead, seen.as_mut()) {
                kill = true;
                break;
            }
        }
        if !kill {
            return seen.map(|s| s.into_iter().map(|t| (t, wait && !heap.page_all_visible(t.0))).collect());
        }
    }
    // (While someone holds the lock, nothing is marked: _bt_killitems marks only what it
    // can. The entries returned are still each range's.)
    let Some(mut rf) = db.models(table).try_write() else {
        if !wait {
            return None;
        }
        let rf = db.models(table).read();
        let (Some(heap), Some(bt)) = (rf.heaps.get(&table), rf.btrees.get(&index)) else {
            return None;
        };
        let mut seen = Vec::new();
        for (lo, hi) in ranges {
            bt.kill_needed(*lo, *hi, &|_| false, Some(&mut seen));
        }
        return Some(seen.into_iter().map(|t| (t, !heap.page_all_visible(t.0))).collect());
    };
    let rf = &mut *rf;
    let (Some(heap), Some(bt)) = (rf.heaps.get(&table), rf.btrees.get_mut(&index)) else {
        return None;
    };
    let all_dead = |t: Tid| heap.chain_dead(t, v);
    let mut seen = entries.then(Vec::new);
    for (lo, hi) in ranges {
        bt.kill(*lo, *hi, &all_dead, seen.as_mut());
    }
    seen.map(|s| s.into_iter().map(|t| (t, wait && !heap.page_all_visible(t.0))).collect())
}

/// `index_scanned` as the scan goes: kill_prior_tuple marks only the entries an index scan
/// passes, so one a LIMIT stops leaves the rest of its ranges alone. The scan reports the
/// key columns of each row it returns (`passed`) and when it has returned them all
/// (`done`); the entries passed are marked a batch at a time, a range's rest once a row
/// past it comes out, and those up to the last row's (its equal keys too) when the scan is
/// dropped before its end.
pub struct Kills {
    db: Arc<Database>,
    table: u32,
    index: u32,
    prefix: Vec<u8>,
    /// A temporary table's: the transaction's xid (`vis_for`).
    temp: Option<Option<u64>>,
    rev: bool,
    /// The ranges not passed yet (model keys; None: unbounded), in scan order, and where
    /// marking resumes in the first: from its start going forward, its end going backward.
    ranges: std::collections::VecDeque<(Option<Vec<u8>>, Option<Vec<u8>>)>,
    from: Option<Vec<u8>>,
    /// The key columns of the last row returned in the first range, and keys returned
    /// since the last marking.
    at: Option<Vec<u8>>,
    /// (u32s: `every` stops at 1024. With `pending` one word, the marker is the size it was
    /// before `pending`: `ScanNode` holds it inline.)
    since: u32,
    every: u32,
    /// The scan's command (the id its writes carry, `TxnState::current_cid`) and its transaction's
    /// xid once it has one (`passed` asks while it hasn't: an UPDATE's comes with its first
    /// write): their new versions' entries it walks aren't counted read (`Heap::own_new_version`).
    cid: u32,
    own: Option<u64>,
    /// Every heap page all-visible when the scan began, if it was found so: no entry can
    /// be dead while that holds, so there is nothing to mark.
    visible: Option<crate::catalog::heapsim::VisWatch>,
    /// The scan's first range to mark, not marked yet: the next one, when it continues it,
    /// is marked with it in one walk (a point lookup's entries before its row and its
    /// row's own run: one walk, not two), as _bt_killitems marks a page's when the scan
    /// leaves it.
    queued: Option<(Option<Vec<u8>>, Option<Vec<u8>>)>,
    queued_once: bool,
    /// The entries its marks walked (those not LP_DEAD already: what _bt_readpage returns,
    /// idx_tup_read) less the rows the scan reported (`passed`, `rows_read`) and the entries
    /// past those rows it has counted (`take_read`).
    pending: i64,
}

impl Kills {
    /// A scan of storage key `ranges` (in the order it reads them). None: the index isn't
    /// modelled.
    pub fn new(table: u32, index: u32, prefix: &[u8], ranges: &[(Vec<u8>, Vec<u8>)], rev: bool, ctx: &ExecCtx) -> Option<Kills> {
        // (Without waiting behind the shard's writers: an index found modelled or not
        // decided yet gets its marks, and marking an index that isn't modelled does nothing.)
        if is_estimated(table, &ctx.sess.db) {
            return None;
        }
        let db = &ctx.sess.db;
        // (A btree this thread found modelled, of a heap whose read side it keeps: no lock.)
        let known = with_read_side(db, table, false, |r, btrees| {
            btrees.iter().any(|(o, w)| *o == index && w.alive()).then(|| r.watch())
        });
        let visible = match known.flatten() {
            Some(visible) => visible,
            None => match db.models(table).try_read() {
                Some(rf) => {
                    let bt = rf.btrees.get(&index)?;
                    note_btree_read(db, table, index, bt.sizes.watch());
                    rf.heaps.get(&table).and_then(Heap::visibility_watch)
                }
                None => None,
            },
        };
        let temp = ctx
            .with_catalog(|cat| cat.tables.get(&table).is_some_and(|t| cat.schema_name(t.schema).starts_with("pg_temp")))
            .then(|| ctx.txn.borrow().xid_if_assigned());
        let strip = |k: &[u8]| k.strip_prefix(prefix).map(<[u8]>::to_vec);
        let ranges = ranges.iter().map(|(lo, hi)| (strip(lo), strip(hi))).collect();
        let mut k = Kills { db: ctx.sess.db.clone(), table, index, prefix: prefix.to_vec(), temp, rev, ranges, from: None, at: None, since: 0, every: 1, cid: ctx.txn.borrow().current_cid(), own: ctx.txn.borrow().xid_if_assigned(), visible, queued: None, queued_once: false, pending: 0 };
        k.from = k.start();
        Some(k)
    }

    /// `new` for the scan's next run (a rescan): `last`, the marker of its run before, is
    /// done (its marks made as when it is dropped) and starts over when every page is
    /// still all-visible, as it found them (nothing to mark: no reference to the watch, the
    /// database or the catalog taken again, counts every session's scans write).
    pub fn again(
        last: Option<Kills>,
        table: u32,
        index: u32,
        prefix: &[u8],
        ranges: &[(Vec<u8>, Vec<u8>)],
        rev: bool,
        ctx: &ExecCtx,
    ) -> Option<Kills> {
        match last {
            Some(mut k)
                if k.table == table
                    && k.index == index
                    && k.prefix == prefix
                    && k.visible.as_ref().is_some_and(heapsim::VisWatch::holds) =>
            {
                // (What its drop would mark: nothing, every page all-visible.)
                k.at = None;
                k.queued = None;
                let strip = |x: &[u8]| x.strip_prefix(prefix).map(<[u8]>::to_vec);
                k.ranges.clear();
                k.ranges.extend(ranges.iter().map(|(lo, hi)| (strip(lo), strip(hi))));
                k.rev = rev;
                k.since = 0;
                k.every = 1;
                k.queued_once = false;
                k.pending = 0;
                k.cid = ctx.txn.borrow().current_cid();
                k.own = ctx.txn.borrow().xid_if_assigned();
                if k.temp.is_some() {
                    k.temp = Some(ctx.txn.borrow().xid_if_assigned());
                }
                k.from = k.start();
                Some(k)
            }
            last => {
                drop(last);
                Kills::new(table, index, prefix, ranges, rev, ctx)
            }
        }
    }

    /// Where the first range starts, in scan order.
    fn start(&self) -> Option<Vec<u8>> {
        let r = self.ranges.front()?;
        if self.rev { r.1.clone() } else { r.0.clone() }
    }

    /// The rest of the first range, from where marking stopped.
    fn rest(&mut self) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        let (lo, hi) = self.ranges.pop_front().unwrap_or_default();
        let from = self.from.take();
        self.from = self.start();
        self.at = None;
        if self.rev { (lo, from) } else { (from, hi) }
    }

    /// A row whose entry's key columns are `key` (a storage key, the index's prefix first)
    /// comes out: the entries before it were passed.
    pub fn passed(&mut self, key: &[u8]) {
        self.passed_own(key, || None);
    }

    /// `passed`, from a scan whose transaction may write (an UPDATE's or DELETE's): `own`, its
    /// xid, asked only while none is known (`Kills::own`).
    pub fn passed_own(&mut self, key: &[u8], own: impl FnOnce() -> Option<u64>) {
        self.pending -= 1;
        if self.visible.as_ref().is_some_and(crate::catalog::heapsim::VisWatch::holds) {
            return;
        }
        if self.own.is_none() {
            self.own = own();
        }
        let Some(k) = key.strip_prefix(&self.prefix[..]).map(<[u8]>::to_vec) else { return };
        // Ranges the scan has gone past.
        while let Some((lo, hi)) = self.ranges.front() {
            let past = if self.rev { lo.as_ref().is_some_and(|lo| k < *lo) } else { hi.as_ref().is_some_and(|hi| k >= *hi) };
            if !past {
                break;
            }
            let r = self.rest();
            self.queue(r);
        }
        if self.at.as_deref() != Some(&k[..]) {
            self.since += 1;
        }
        if self.since >= self.every {
            self.since = 0;
            self.every = (self.every * 2).min(1024);
            // (Strictly before the key going forward, after it going backward: a long run
            // of equal keys is walked once, after it.)
            let next = if self.rev { prefix_end(&k) } else { k.clone() };
            let r = if self.rev { (Some(next.clone()), self.from.take()) } else { (self.from.take(), Some(next.clone())) };
            self.queue(r);
            self.from = Some(next);
        }
        self.at = Some(k);
    }

    /// The scan returned its last row: every range was read to its end.
    pub fn done(&mut self) {
        while !self.ranges.is_empty() {
            let r = self.rest();
            self.queue(r);
        }
        self.flush();
    }

    /// A skip scan read up to entry `at` (a storage key) and goes on at `to`, the entries in
    /// between unread: the ones read are marked now, and marking resumes at `to`. Without
    /// it, the next row's marking would walk every entry the scan sought past.
    pub fn sought(&mut self, at: &[u8], to: &[u8]) {
        let (Some(a), Some(t)) = (at.strip_prefix(&self.prefix[..]), to.strip_prefix(&self.prefix[..])) else { return };
        let r = if self.rev { (Some(a.to_vec()), self.from.take()) } else { (self.from.take(), Some(a.to_vec())) };
        self.queue(r);
        self.from = Some(t.to_vec());
    }

    /// Mark `r` with the range queued when it continues it, else mark the queued one and
    /// queue `r`.
    fn queue(&mut self, r: (Option<Vec<u8>>, Option<Vec<u8>>)) {
        // (Only the scan's first range waits, for its second: later ones are marked as
        // they come, so a long scan's marks keep up with it.)
        match self.queued.take() {
            None if !self.queued_once => {
                self.queued_once = true;
                self.queued = Some(r);
            }
            None => self.mark(r),
            Some(q) if q.1.is_some() && q.1 == r.0 => self.mark((q.0, r.1)),
            Some(q) if r.1.is_some() && r.1 == q.0 => self.mark((r.0, q.1)),
            Some(q) => {
                self.mark(q);
                self.mark(r);
            }
        }
    }

    fn flush(&mut self) {
        if let Some(q) = self.queued.take() {
            self.mark(q);
        }
    }

    /// `n` rows the scan returned without `passed` (a parallel scan's chunks').
    pub fn rows_read(&mut self, n: u64) {
        self.pending -= n as i64;
    }

    /// The index tuples its marks walked past the rows the scan returned, not taken yet:
    /// those of row versions the snapshot doesn't see (dead ones not marked LP_DEAD yet,
    /// new ones), which PostgreSQL's index scan reads and counts in idx_tup_read too. (The
    /// rows whose entries no mark has walked yet count against them: never more than were.)
    pub fn take_read(&mut self) -> u64 {
        let n = self.pending.max(0);
        self.pending -= n;
        n as u64
    }

    /// Nothing left to mark: dropping it now or later does nothing (a scan that ended,
    /// `done`, or passed nothing).
    pub fn idle(&self) -> bool {
        self.at.is_none() && self.queued.is_none()
    }

    fn mark(&mut self, (lo, hi): (Option<Vec<u8>>, Option<Vec<u8>>)) {
        if let (Some(l), Some(h)) = (&lo, &hi)
            && l >= h
        {
            return;
        }
        if self.visible.as_ref().is_some_and(crate::catalog::heapsim::VisWatch::holds) {
            return;
        }
        let xids = self.db.xids();
        let v = match self.temp {
            Some(xid) => Vis::temp(xids, xid),
            None => Vis::new(xids).with_multis(&self.db.multis),
        };
        let walked = mark_passed(&self.db, self.table, self.index, &v, &[(lo.as_deref(), hi.as_deref())], true, false);
        let Some(walked) = walked else { return };
        // (Not the scan's own command's new versions: entries its writes added behind it.)
        let own = match (self.own, self.db.models(self.table).try_read()) {
            (Some(xid), Some(rf)) => rf.heaps.get(&self.table).map_or(0, |h| walked.iter().filter(|(t, _)| h.own_new_version(*t, xid, self.cid)).count()),
            _ => 0,
        };
        self.pending += (walked.len() - own) as i64;
    }
}

impl Drop for Kills {
    /// Stopped before its end: the entries up to the last row's were passed.
    fn drop(&mut self) {
        if let Some(at) = self.at.take() {
            let from = self.from.take();
            let r = if self.rev { (Some(at), from) } else { (from, Some(prefix_end(&at))) };
            self.queue(r);
        }
        self.flush();
    }
}

/// Forget the models of table `rel`'s indexes, not its heap's: for tests.
#[doc(hidden)]
pub fn forget_index_models(rel: u32, db: &Database) {
    let cat = db.catalog();
    let mut rf = db.models(rel).write();
    for i in cat.tables.get(&rel).into_iter().flat_map(|t| t.indexes.iter().chain(&t.pkey_index)) {
        rf.btrees.remove(i);
    }
}

/// What gave relation `rel` new storage (TRUNCATE, a rewrite) rolled back: its old files
/// are in use again, laid out afresh from its rows (in their heap order) when next needed.
pub fn storage_rolled_back(rel: u32, db: &Database) {
    let cat = db.catalog();
    let owner = cat.toast_owner(rel).map_or(rel, |(t, _)| t.oid);
    let mut rf = db.models(owner).write();
    match cat.tables.get(&rel) {
        Some(t) => forget(&mut rf, t),
        None => {
            rf.dropped.insert(rel);
            rf.heaps.remove(&rel);
        }
    }
}

/// An AFTER ROW trigger of `table` runs with the row (data key `key`) in a tuple slot, and
/// an UPDATE's with the old version too (`old_too`): each keeps its page pinned, so a scan
/// of the table the trigger makes can't prune those pages. Returns the pages pinned, for
/// `trigger_unpin`.
pub fn trigger_pin(table: u32, key: &[u8], old_too: bool, ctx: &ExecCtx) -> Vec<u32> {
    if key.is_empty() {
        return Vec::new();
    }
    let db = &ctx.sess.db;
    let xids = db.xids();
    let mut rf = db.models(table).write();
    let Some(heap) = rf.heaps.get_mut(&table) else {
        return Vec::new();
    };
    let Some((tid, prev)) = heap.locate_with_prev(key, &Vis::new(xids).with_multis(&ctx.sess.db.multis)) else {
        return Vec::new();
    };
    let mut pins = vec![tid.0];
    if old_too && let Some(p) = prev {
        pins.push(p.0);
    }
    for b in &pins {
        heap.pin(*b, true);
    }
    pins
}

/// The trigger is done with its rows: their pages' pins go.
pub fn trigger_unpin(table: u32, pins: &[u32], ctx: &ExecCtx) {
    if pins.is_empty() {
        return;
    }
    let mut rf = ctx.sess.db.models(table).write();
    if let Some(heap) = rf.heaps.get_mut(&table) {
        for b in pins {
            heap.pin(*b, false);
        }
    }
}

/// A stored value's identity beyond the model. The pointer survives an
/// update of a different column. A rewrite creates a new pointer. A value
/// PostgreSQL would externalize can also be inline here (two medium values).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ToastSource {
    Pointer(crate::storage::toast::ValueId),
    Inline(u64, usize, u64),
}

/// Only for a query requesting chunk ids or the chunks themselves. The
/// PostgreSQL layout decides what went out of line, independently of where
/// the LSM stores the bytes. Both SQL interfaces use the same ids.
fn estimated_exts(t: &Table, key: &[u8], row: &[Value], ctx: &ExecCtx) -> Result<Vec<Ext>> {
    let (_, exts) = layout(t, row, ctx, &HashSet::new());
    if exts.is_empty() {
        return Ok(Vec::new());
    }
    let Some(raw) = ctx.txn.borrow().get_raw(key)? else { return Ok(Vec::new()) };
    let pointers = crate::storage::toast::pointers(&raw)?;
    let node = ctx.catalog().relfilenode(t.oid).unwrap_or(t.oid);
    let mut rf = ctx.sess.db.models(t.oid).write();
    let ids = &mut rf.toast.entry(t.oid).or_default().ids;
    let mut out = Vec::with_capacity(exts.len());
    for e in exts {
        let (source, hash) = match pointers.iter().find(|(i, _)| *i == e.col) {
            Some((_, p)) => {
                // A pointer's sequence number is unique within its writing
                // process. After a restart a different xid can use it again.
                let bits = (u128::from(p.xid) << 64) | u128::from(p.seq);
                (ToastSource::Pointer(*p), key_hash(&bits.to_le_bytes()))
            }
            None => {
                let h = key_hash(key) ^ u64::from(node);
                (ToastSource::Inline(h, e.col, e.sig), h ^ e.sig ^ e.col as u64)
            }
        };
        // PostgreSQL exposes only 32 bits. Resolve collisions in this
        // table's namespace, keeping an unchanged value's id.
        let mut id = hash as u32;
        let step = (hash >> 32) as u32 | 1;
        while id == 0 || ids.get(&id).is_some_and(|p| *p != source) {
            id = id.wrapping_add(step);
        }
        ids.insert(id, source);
        out.push(Ext { id: u64::from(id), col: e.col, bytes: e.bytes, sig: e.sig });
    }
    Ok(out)
}

/// pg_column_toast_chunk_id: the chunk_id of the out-of-line copy, when
/// the datum came from a table that stores it in its TOAST table.
pub fn toast_chunk_id(v: &Value, ctx: &ExecCtx) -> Result<Option<u32>> {
    let Some((oid, col, (xmin, Some(key)))) = read_from(v) else { return Ok(None) };
    {
        let rf = ctx.sess.db.models(oid).read();
        if !rf.untracked.contains(&oid) {
            let ext = rf.toast.get(&oid)
                .and_then(|tt| tt.rows.get(&key[..]))
                .and_then(|es| es.iter().find(|e| e.col == col));
            return Ok(ext.map(|e| e.id as u32));
        }
    }
    let cat = ctx.catalog();
    let Some(t) = cat.table(oid) else { return Ok(None) };
    let Some(bytes) = ctx.txn.borrow().get(&key)? else { return Ok(None) };
    if super::scan::row_xmin(&bytes)? != xmin {
        return Ok(None);
    }
    let row = decode_table_row(t, &bytes)?;
    let exts = estimated_exts(t, &key, &row, ctx)?;
    Ok(exts.iter().find(|e| e.col == col).map(|e| e.id as u32))
}

/// The rows of table `t`'s TOAST table (chunk_id, chunk_seq, chunk_data), in chunk order:
/// each out-of-line value of its rows cut into TOAST_MAX_CHUNK_SIZE pieces.
pub fn toast_chunks(t: &Table, ctx: &ExecCtx) -> Result<Vec<(u32, i32, Vec<u8>)>> {
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    let mut out = Vec::new();
    let mut append = |row: &[Value], exts: Vec<Ext>| {
        for e in exts {
            let ty = t.columns.get(e.col).map_or(DataType::Text, |c| c.ty.clone());
            let mut data = row.get(e.col).and_then(|v| raw_bytes(v, &ty)).unwrap_or_default();
            data.resize(e.bytes, 0);
            for (seq, chunk) in data.chunks(TOAST_CHUNK).enumerate() {
                out.push((e.id as u32, seq as i32, chunk.to_vec()));
            }
        }
    };
    if ensure(t, &indexes, ctx)? {
        let rows: Vec<_> = {
            let rf = ctx.sess.db.models(t.oid).read();
            rf.toast.get(&t.oid).map_or_else(Vec::new, |tt| {
                tt.rows.iter().map(|(k, e)| (k.clone(), e.clone())).collect()
            })
        };
        for (key, exts) in rows {
            if let Some(bytes) = ctx.txn.borrow().get(&key)? {
                append(&decode_table_row(t, &bytes)?, exts);
            }
        }
    } else {
        let start = index_prefix(t.oid, 0);
        let scan = ctx.txn.borrow().scan(&start, &prefix_end(&start));
        for r in scan {
            ctx.check()?;
            let (key, bytes) = r?;
            let row = decode_table_row(t, &bytes)?;
            append(&row, estimated_exts(t, &key, &row, ctx)?);
        }
    }
    out.sort_by_key(|c| (c.0, c.1));
    Ok(out)
}

/// The table's size in pages as modelled (None: not modelled).
pub fn modelled_blocks(table: u32, ctx: &ExecCtx) -> Option<u32> {
    let rf = ctx.sess.db.relfiles.of(table).read();
    // (A kept table planned from its record's sizes: those, until it is laid out.)
    rf.heaps.get(&table).map(Heap::nblocks).or_else(|| kept::sizes_read(&rf, table).map(|s| s.heap))
}

/// The table was emptied (TRUNCATE): new, empty files.
pub fn truncated(t: &Table, db: &Database) {
    let mut rf = db.relfiles.of(t.oid).write();
    rf.untracked.remove(&t.oid);
    if rf.estimated.remove(&t.oid).is_some() {
        estkeep::gone(db, &mut rf, t.oid);
        db.relfiles.pages.write().forget(t.oid);
    }
    for i in t.indexes.iter().chain(&t.pkey_index) {
        rf.est_btrees.remove(i);
    }
    forget(&mut rf, t);
    rf.heaps.insert(t.oid, Heap::new(heap_fillfactor(t)));
}

/// TRUNCATE builds the table's indexes anew over the empty heap: a hash index starts with
/// the buckets estimate_rel_size's guess for the new, empty files gives.
pub fn indexes_emptied(t: &Table, ctx: &ExecCtx) {
    let est = crate::sql::costs::empty_rel_tuples(t, ctx);
    let cat = ctx.catalog();
    let mut rf = ctx.sess.db.models(t.oid).write();
    for ix in &t.indexes {
        rf.hash_est.insert(*ix, est);
        if cat.index(*ix).is_none_or(|i| models_build(&i.method)) {
            rf.gin_built.insert(*ix, vec![HashSet::new()]);
        }
        rf.gist_logs.remove(ix);
        rf.brin.insert(*ix, BrinRanges::default());
    }
}

/// The bytes a text takes in an index tuple of its own: index_form_tuple compresses one over
/// TOAST_INDEX_TARGET.
fn text_datum(b: &[u8]) -> usize {
    match b.len() {
        n @ 0..=126 => 1 + n,
        // (With its header more than 510.)
        n @ 127..=506 => 4 + n,
        n => crate::catalog::pglz::compressed_len(b).map_or(4 + n, |c| 8 + c),
    }
}

/// A GIN index's entries for one value (ginExtractEntries) under its operator class: None
/// for one this model doesn't know.
pub(crate) fn gin_keys(v: &Value, ty: &DataType, opclass: u32) -> Option<Vec<crate::catalog::ginsim::GinKey>> {
    use crate::catalog::ginsim::GinKey;
    let text_key = |b: Vec<u8>| {
        let datum = text_datum(&b);
        GinKey::new(b, datum)
    };
    let null = GinKey::null;
    if v.is_null() {
        // GIN_CAT_NULL_ITEM.
        return Some(vec![null(3)]);
    }
    let mut keys: Vec<GinKey> = match (v, opclass) {
        (Value::TsVector(tv), _) => tv
            .lexemes
            .iter()
            .map(|l| text_key(l.word.as_bytes().to_vec()))
            .collect(),
        (Value::Jsonb(j), 0 | 10090) => {
            fn scalar(j: &crate::types::json::Jsonb, key: bool) -> Option<(u8, String)> {
                use crate::types::json::Jsonb as J;
                Some(match j {
                    J::Null => (0x02, String::new()),
                    J::Bool(b) => (0x03, if *b { "t" } else { "f" }.into()),
                    J::Number(n) => (0x04, n.normalize().to_string()),
                    J::String(s) => (if key { 0x01 } else { 0x05 }, s.clone()),
                    _ => return None,
                })
            }
            fn walk(j: &crate::types::json::Jsonb, out: &mut Vec<(u8, String)>) {
                use crate::types::json::Jsonb as J;
                match j {
                    J::Object(pairs) => {
                        for (k, v) in pairs {
                            out.push((0x01, k.clone()));
                            match v {
                                J::Object(_) | J::Array(_) => walk(v, out),
                                v => out.extend(scalar(v, false)),
                            }
                        }
                    }
                    J::Array(items) => {
                        for v in items {
                            match v {
                                J::Object(_) | J::Array(_) => walk(v, out),
                                // (String array elements are taken as keys.)
                                v => out.extend(scalar(v, matches!(v, J::String(_)))),
                            }
                        }
                    }
                    v => out.extend(scalar(v, false)),
                }
            }
            let mut raw = Vec::new();
            walk(j, &mut raw);
            raw.into_iter()
                .map(|(flag, s)| {
                    let mut b = vec![flag];
                    if s.len() > 125 {
                        // JGINFLAG_HASHED with the hash in hex.
                        b[0] |= 0x10;
                        let h = crate::catalog::hashidx::hash_bytes(s.as_bytes());
                        b.extend_from_slice(format!("{h:08x}").as_bytes());
                    } else {
                        b.extend_from_slice(s.as_bytes());
                    }
                    text_key(b)
                })
                .collect()
        }
        (Value::Jsonb(j), 10091) => {
            // gin_extract_jsonb_path: per scalar, its path's keys and its value folded into a
            // 32-bit hash (JsonbHashScalarValue), keyed as an int4. (A number's hash here
            // isn't hash_numeric's: the keys' count and sizes are, their order among
            // themselves may differ.)
            use crate::catalog::hashidx::hash_bytes;
            use crate::types::json::Jsonb as J;
            fn fold(h: u32, j: &J) -> u32 {
                let tmp = match j {
                    J::Null => 0x01,
                    J::Bool(b) => if *b { 0x02 } else { 0x04 },
                    J::String(s) => hash_bytes(s.as_bytes()),
                    J::Number(n) => hash_bytes(n.normalize().to_string().as_bytes()),
                    _ => 0,
                };
                h.rotate_left(1) ^ tmp
            }
            fn walk(j: &J, h: u32, out: &mut Vec<u32>) {
                match j {
                    J::Object(pairs) => {
                        for (k, v) in pairs {
                            let kh = h.rotate_left(1) ^ hash_bytes(k.as_bytes());
                            match v {
                                J::Object(_) | J::Array(_) => walk(v, kh, out),
                                v => out.push(fold(kh, v)),
                            }
                        }
                    }
                    J::Array(items) => {
                        for v in items {
                            match v {
                                J::Object(_) | J::Array(_) => walk(v, h, out),
                                v => out.push(fold(h, v)),
                            }
                        }
                    }
                    v => out.push(fold(h, v)),
                }
            }
            let mut hashes = Vec::new();
            walk(j, 0, &mut hashes);
            hashes
                .into_iter()
                .map(|h| GinKey::new(((h as i32 as u32) ^ (1 << 31)).to_be_bytes().to_vec(), 4))
                .collect()
        }
        (Value::Array(a), 0 | 10064) => {
            let mut out = Vec::new();
            let mut has_null = false;
            for e in &a.items {
                if e.is_null() {
                    has_null = true;
                    continue;
                }
                let datum = match e {
                    Value::Int2(_) => 2,
                    Value::Int4(_) | Value::Oid(_) | Value::Date(_) | Value::Float4(_) => 4,
                    Value::Int8(_) | Value::Float8(_) | Value::Timestamp(_) | Value::Timestamptz(_) => 8,
                    Value::Bool(_) | Value::Char(_) => 1,
                    Value::Text(s) => text_datum(s.as_bytes()),
                    _ => return None,
                };
                let mut sort = Vec::new();
                encode_value(&mut sort, e, false);
                out.push(GinKey::new(sort, datum));
            }
            if has_null {
                // GIN_CAT_NULL_KEY.
                out.push(null(1));
            }
            out
        }
        _ => return None,
    };
    let _ = ty;
    keys.sort();
    keys.dedup();
    if keys.is_empty() {
        // GIN_CAT_EMPTY_ITEM.
        keys.push(null(2));
    }
    Some(keys)
}

/// Whether `gin_keys` knows every value of type `ty` under operator class `opclass`.
pub(crate) fn gin_keys_known(ty: &DataType, opclass: u32) -> bool {
    match ty {
        DataType::TsVector => true,
        DataType::Jsonb => matches!(opclass, 0 | 10090 | 10091),
        DataType::Array(e) => {
            matches!(opclass, 0 | 10064)
                && matches!(
                    **e,
                    DataType::Int2
                        | DataType::Int4
                        | DataType::Oid
                        | DataType::Date
                        | DataType::Float4
                        | DataType::Int8
                        | DataType::Float8
                        | DataType::Timestamp(_)
                        | DataType::Timestamptz(_)
                        | DataType::Bool
                        | DataType::Char
                        | DataType::Text
                )
        }
        _ => false,
    }
}

/// A GIN index's pages: its build over the rows there when it was made, the rows written
/// since in its pending list (None: an operator class or index shape not modelled).
fn gin_index_pages(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<u64>> {
    Ok(gin_sizes(t, bix, indexes, ctx)?.map(|s| s.0))
}

/// A GIN index's metapage statistics as its model has them (ginGetStats; None: not
/// modelled, as a table too big to model).
pub fn gin_stats(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Option<crate::catalog::ginsim::GinStats> {
    if bix.index.method != "gin" || is_estimated(t.oid, &ctx.sess.db) {
        return None;
    }
    gin_sizes(t, bix, indexes, ctx).ok().flatten().and_then(|s| s.1)
}

/// A GIN index's pages and metapage statistics, from its model (kept for every session,
/// `amkeep`; that of a transaction's own catalog, for it: `model_pages`).
fn gin_sizes(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<GinSizes>> {
    if let Some(n) = amkeep::gin_sizes(t, bix, indexes, ctx)? {
        return Ok(n);
    }
    model_pages(t.oid, bix.index.oid, super::derive::form(t, &bix.index, ctx), ctx, || Ok(gin_made(t, bix, indexes, ctx)?.sizes()))
}

/// A GIN index's pages and its metapage's statistics (None: only the pages are known, about).
type GinSizes = (u64, Option<crate::catalog::ginsim::GinStats>);

/// What `gin_model_of` makes of a GIN index's rows.
enum GinMade {
    Model(crate::catalog::ginsim::GinIndex),
    /// Its model would be over its limit: the pages it has if the rows that aren't in it are like those that are.
    About(u64),
    /// An index the model doesn't cover.
    Not,
}

impl GinMade {
    fn sizes(&self) -> Option<GinSizes> {
        match self {
            GinMade::Model(g) => Some((g.nblocks(), Some(g.stats()))),
            GinMade::About(pages) => Some((*pages, None)),
            GinMade::Not => None,
        }
    }
}

/// The GIN index as its pages hold it now (None: not modelled).
fn gin_model(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<crate::catalog::ginsim::GinIndex>> {
    Ok(match gin_made(t, bix, indexes, ctx)? {
        GinMade::Model(g) => Some(g),
        _ => None,
    })
}

fn gin_made(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<GinMade> {
    if bix.keys.len() != 1 || !ensure(t, indexes, ctx)? {
        return Ok(GinMade::Not);
    }
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let raw = ctx.txn.borrow().scan(&start, &end);
    gin_model_of(t, bix, raw, ctx)
}

/// The next of `raw`'s rows into `batch`: a thousand, or a MB of them. False: no more.
fn next_batch(raw: &mut impl Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>>, batch: &mut Vec<(Vec<u8>, bytes::Bytes)>) -> Result<bool> {
    batch.clear();
    let mut bytes = 0;
    while batch.len() < 1024 && bytes < 1 << 20 {
        let Some(r) = raw.next() else { break };
        let r = r?;
        bytes += r.0.len() + r.1.len();
        batch.push(r);
    }
    Ok(!batch.is_empty())
}

/// `gin_made` of the rows `raw` (data key, stored row), read a batch at a time: a model takes no more memory than
/// one may (`ginsim::model_bytes`).
fn gin_model_of(
    t: &Arc<Table>,
    bix: &BoundIndex,
    mut raw: impl Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>>,
    ctx: &ExecCtx,
) -> Result<GinMade> {
    use crate::catalog::ginsim::{GinIndex, GinKey, model_bytes, tid_code};
    let fastupdate = amkeep::fastupdate(bix);
    let opclass = bix.index.columns.first().map_or(0, |c| c.opclass);
    let ty = bix.keys[0].ty();
    // The rows the build read, then those each VACUUM since found (its pending list
    // cleanup moved them into the tree).
    let history = ctx
        .sess
        .db
        .relfiles
        .of(t.oid).read()
        .gin_built
        .get(&bix.index.oid)
        .cloned()
        .unwrap_or_default();
    let stage = |k: &Vec<u8>| history.iter().position(|s| s.contains(k)).unwrap_or(history.len());
    let mut entries: std::collections::BTreeMap<GinKey, Vec<u64>> = Default::default();
    let mut later: Vec<Vec<(u64, Vec<GinKey>)>> = vec![Vec::new(); history.len().max(1)];
    let (mut held, most) = (0, model_bytes());
    // (Rows read, and how many of them the keys held are of, where that is all that may be held.)
    let (mut read, mut part) = (0u64, None);
    let mut batch = Vec::new();
    while next_batch(&mut raw, &mut batch)? {
        if part.is_some() {
            ctx.check_now()?;
            read += batch.len() as u64;
            continue;
        }
        let tids: Vec<Option<(u32, u16)>> = {
            let xids = ctx.sess.db.xids();
            let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
            let rf = ctx.sess.db.models(t.oid).read();
            let Some(heap) = rf.heaps.get(&t.oid) else {
                return Ok(GinMade::Not);
            };
            batch.iter().map(|(k, _)| heap.locate(k, &v)).collect()
        };
        let take = |i: usize, vals: Vec<Value>| {
            let keys = gin_keys(vals.first()?, &ty, opclass)?;
            let Some(tid) = tids[i] else { return Some(()) };
            let code = tid_code(tid.0, tid.1);
            match stage(&batch[i].0) {
                // (No record of the build: every row counts as built.)
                0 => {
                    for key in keys {
                        held += 12;
                        match entries.entry(key) {
                            std::collections::btree_map::Entry::Occupied(mut e) => e.get_mut().push(code),
                            std::collections::btree_map::Entry::Vacant(e) => {
                                held += e.key().held() + 40;
                                // (Most keys of an index this big have one row.)
                                e.insert(vec![code]);
                            }
                        }
                    }
                }
                n => {
                    held += keys.iter().map(GinKey::held).sum::<usize>() + 32;
                    later[n - 1].push((code, keys));
                }
            }
            if held > most {
                part = Some(read + i as u64 + 1);
            }
            part.is_none().then_some(())
        };
        if super::derive::values_of(t, bix, &batch, ctx, take)?.is_none() && part.is_none() {
            return Ok(GinMade::Not);
        }
        read += batch.len() as u64;
    }
    drop(batch);
    if part.is_some() {
        // (All in the tree: a pending list is a small part of such an index.)
        for (code, keys) in std::mem::take(&mut later).into_iter().flatten() {
            for key in keys {
                entries.entry(key).or_default().push(code);
            }
        }
    }
    // The build: keys in order, each with its rows in the heap's.
    let mut g = GinIndex::new();
    for (i, (key, mut tids)) in entries.into_iter().enumerate() {
        if i.is_multiple_of(256) {
            ctx.check_now()?;
        }
        tids.sort_unstable();
        g.insert(key, tids);
    }
    if let Some(part) = part {
        g.settle();
        return Ok(GinMade::About((g.nblocks() as f64 * read as f64 / part as f64) as u64));
    }
    g.record_stats();
    // Rows written after it, in the heap's order: through the pending list (cleaned up by the
    // VACUUMs that saw them), or straight into the tree.
    let n = later.len();
    for (i, mut batch) in later.into_iter().enumerate() {
        batch.sort_by_key(|r| r.0);
        for (code, keys) in batch {
            ctx.check_now()?;
            if fastupdate {
                g.insert_pending(keys, code);
            } else {
                for key in keys {
                    g.insert(key, vec![code]);
                }
            }
        }
        if i + 1 < n && !history.is_empty() {
            g.cleanup(&|| ctx.check_now())?;
            g.record_stats();
        }
    }
    g.settle();
    Ok(GinMade::Model(g))
}

/// SSI page ids a GIN index's scan for these query values locks (the metapage 0, and each
/// key's posting tree or else its entry leaf page), or an insertion of a row with these
/// indexed values checks (the metapage with fast update on, else the same per key).
/// None: not modelled.
pub fn gin_ssi_pages(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    vals: &[Value],
    insert: bool,
    ctx: &ExecCtx,
) -> Result<Option<(Vec<u32>, u64)>> {
    let opclass = bix.index.columns.first().map_or(0, |c| c.opclass);
    // (jsonb_path_ops' keys have PostgreSQL's count and sizes, so its pages, but not its
    // order among themselves, which SSI's page locks would show.)
    if opclass == 10091 {
        return Ok(None);
    }
    let ty = bix.keys.first().map(|k| k.ty());
    let Some(ty) = ty else { return Ok(None) };
    // (The metapage alone: no need of the model but that there is one.)
    if insert && amkeep::fastupdate(bix) {
        return Ok(gin_sizes(t, bix, indexes, ctx)?.and_then(|s| s.1).map(|_| (vec![0], 0)));
    }
    let Some(g) = gin_model(t, bix, indexes, ctx)? else {
        return Ok(None);
    };
    let mut out = Vec::new();
    if !insert {
        out.push(0);
    }
    for v in vals.iter().filter(|v| !v.is_null()) {
        let Some(keys) = gin_keys(v, &ty, opclass) else {
            return Ok(None);
        };
        // (startScanEntry / ginEntryInsert: a key in a posting tree locks / checks its
        // root alone, any other its entry leaf page.)
        for k in keys {
            let (leaf, tree) = g.key_pages(&k);
            out.push(tree.unwrap_or(leaf));
        }
    }
    out.sort_unstable();
    out.dedup();
    // (With a pending list every scan and every insertion meet at the metapage.)
    Ok(Some((out, if amkeep::fastupdate(bix) { 0 } else { g.nblocks() })))
}

/// gin_clean_pending_list: the pending list pages of GIN index `index` on `t` the cleanup
/// frees (its rows go into the tree).
pub fn gin_clean_pending(t: &Arc<Table>, index: u32, ctx: &ExecCtx) -> Result<i64> {
    let indexes = super::derive::sized_indexes(t, ctx)?;
    let Some(bix) = indexes.iter().find(|b| b.index.oid == index) else {
        return Ok(0);
    };
    let pages = gin_model(t, bix, &indexes, ctx)?.map_or(0, |g| g.pending_pages());
    gin_cleaned(t, Some(index), ctx)?;
    Ok(pages as i64)
}

/// A GiST point_ops or range_ops index's pages (ranges of int4, int8, date and
/// timestamps): the sorted build over the live rows it read, then gistdoinsert of those
/// written since, in heap order. (Postgres breaks ties between equally good subtrees
/// randomly; the model keeps the first.)
fn gist_index_pages(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<u64>> {
    Ok(gist_model_shared(t, bix, indexes, ctx)?.as_ref().as_ref().map(|(g, _)| g.nblocks()))
}

/// A GiST index's model and its entries' rows' data keys (`gist_model`; empty for an
/// entry of a dead tuple).
pub type GistModel = Arc<Option<(crate::catalog::gistsim::Gist, amkeep::EntryRows)>>;
pub use amkeep::{GIST_KEYS, GistView};

/// `gist_model`, kept for every session (`amkeep`); for this transaction alone when it can't be
/// shared, or when the table is big enough for the model to hold more memory than rebuilding it
/// costs (about 100 bytes a row: past a million rows it isn't kept).
fn gist_model_shared(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<GistModel> {
    if !gist_can_be_modelled(t, bix, indexes, ctx)? {
        return Ok(Arc::new(None));
    }
    if let Some(m) = amkeep::gist(t, bix, indexes, ctx)? {
        return Ok(m);
    }
    Ok(amkeep::gist_model(gist_model(t, bix, indexes, ctx)?))
}

thread_local! {
    /// GIN models' page counts and statistics, by index, with what they were computed from.
    static MODEL_PAGES: std::cell::RefCell<HashMap<u32, ((u64, u64, u64, u64, usize, u64), Option<GinSizes>)>> = Default::default();
}

/// A GIN index's modelled pages and statistics (`pages`, which reads every row of its table):
/// computed again only when something it depends on may have changed: the snapshot, the
/// catalog, the index's build history. (Not cached for a transaction with writes of its
/// own, which a savepoint rollback may undo.) The planner asks for them on every plan.
fn model_pages(table: u32, index: u32, form: u64, ctx: &ExecCtx, pages: impl FnOnce() -> Result<Option<GinSizes>>) -> Result<Option<GinSizes>> {
    let (writes, id) = {
        let txn = ctx.txn.borrow();
        (txn.journal_pos() > 0 || txn.has_writes(), txn.id)
    };
    if writes {
        return pages();
    }
    // (A VACUUM or an aborted insert changes a GiST index's pages without a commit:
    // `GistLog::version`.)
    let history = {
        let rf = ctx.sess.db.models(table).read();
        rf.gin_built.get(&index).map_or(0, |h| h.len()) + (rf.gist_logs.get(&index).map_or(0, |l| l.version()) << 32)
    };
    // (The rows it reads are the snapshot's: `txn.scan`.)
    let snap = ctx.snapshot().map_or_else(|| ctx.txn.borrow().snapshot_ts(), |s| s.ts());
    let key = (ctx.sess.db.instance, snap, ctx.catalog().version, id, history, form);
    if let Some(n) = MODEL_PAGES.with(|m| m.borrow().get(&index).filter(|(k, _)| *k == key).map(|(_, n)| *n)) {
        return Ok(n);
    }
    let n = pages()?;
    MODEL_PAGES.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 1024 {
            m.clear();
        }
        m.insert(index, (key, n));
    });
    Ok(n)
}

/// The version of the history of GiST index `index` on `table` (None: it has none).
pub fn gist_log_version(table: u32, index: u32, ctx: &ExecCtx) -> Option<usize> {
    ctx.sess.db.models(table).read().gist_logs.get(&index).map(|l| l.version())
}

/// kill_prior_tuple in a GiST index scan (gistkillitems): of entries `entries` (ascending,
/// by number in the model of history `version`) the scan returned from a page it has left,
/// those whose heap tuples are dead to every transaction are marked LP_DEAD, while the
/// history is still that version (gistkillitems marks a page only while its LSN is
/// unchanged). The history's version after (None: it changed, nothing marked).
pub fn gist_kill(table: u32, index: u32, version: usize, entries: &[u32], ctx: &ExecCtx) -> Option<usize> {
    let xids = ctx.sess.db.xids();
    let v = vis_for(xids, table, ctx);
    let mut rf = ctx.sess.db.models(table).write();
    let RelFiles { heaps, gist_logs, .. } = &mut *rf;
    let (heap, log) = (heaps.get(&table)?, gist_logs.get_mut(&index)?);
    if log.version() != version {
        return None;
    }
    let dead: Vec<u32> = log.tids(entries).into_iter().filter(|(_, t)| heap.chain_dead(*t, &v)).map(|(e, _)| e).collect();
    if !dead.is_empty() {
        Arc::make_mut(log).kill(dead);
    }
    Some(log.version())
}

/// A modelled point_ops or range_ops GiST index's model, for a scan to search as it goes
/// (None: the index isn't modelled).
pub fn gist_model_of(t: &Arc<Table>, index: u32, ctx: &ExecCtx) -> Result<Option<GistView>> {
    let indexes = super::derive::sized_indexes(t, ctx)?;
    let Some(bix) = indexes.iter().find(|b| b.index.oid == index) else {
        return Ok(None);
    };
    if !gist_can_be_modelled(t, bix, &indexes, ctx)? {
        return Ok(None);
    }
    let view = match amkeep::gist_view(t, bix, &indexes, ctx)? {
        Some(v) => v,
        None => GistView::of(amkeep::gist_model(gist_model(t, bix, &indexes, ctx)?)),
    };
    Ok(view.model.is_some().then_some(view))
}

/// The pages of GiST index `bix` a row with these index values changes as it goes in
/// (`Gist::pages_for`), and how many the index has (None: not modelled).
pub fn gist_insert_pages(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    vals: &[Value],
    ctx: &ExecCtx,
) -> Result<Option<(Vec<u32>, u64)>> {
    let Some(key) = gist_entry_key(bix, vals.first())? else {
        return Ok(None);
    };
    let model = gist_model_shared(t, bix, indexes, ctx)?;
    let Some((g, _)) = model.as_ref() else {
        return Ok(None);
    };
    Ok(Some((g.pages_for(key), g.nblocks())))
}

/// A GiST point_ops / range_ops entry's key for an indexed value (outer None: an index the
/// model doesn't cover).
fn gist_entry_key(
    bix: &BoundIndex,
    v: Option<&Value>,
) -> Result<Option<Option<crate::catalog::gistsim::Key>>> {
    use crate::catalog::gistsim::{GBox, Key, RKey};
    use crate::types::geo::Geo;
    if bix.keys.len() != 1 {
        return Ok(None);
    }
    let range = match bix.keys[0].ty() {
        DataType::Point => None,
        DataType::Range(rt) => match rt.oid {
            3904 | 3912 => Some((4u8, 1.0)),
            3926 => Some((8, 1.0)),
            3908 | 3910 => Some((8, 1e6)),
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    let int = |v: &Option<Value>| -> Option<Option<i64>> {
        match v {
            None => Some(None),
            Some(Value::Int4(i)) | Some(Value::Date(i)) => Some(Some(*i as i64)),
            Some(Value::Int8(i)) | Some(Value::Timestamp(i)) | Some(Value::Timestamptz(i)) => Some(Some(*i)),
            Some(_) => None,
        }
    };
    Ok(Some(match v {
        Some(Value::Geo(g)) if range.is_none() => match &**g {
            Geo::Point(p) => Some(Key::Box(GBox::point(p.x, p.y))),
            _ => return Ok(None),
        },
        Some(Value::Range(r)) if let Some((width, scale)) = range => {
            let (Some(lower), Some(upper)) = (int(&r.lower), int(&r.upper)) else {
                return Ok(None);
            };
            Some(Key::Range(RKey {
                empty: r.empty,
                lower,
                lower_inc: r.lower_inc,
                upper,
                upper_inc: r.upper_inc,
                contain_empty: false,
                width,
                scale,
            }))
        }
        Some(Value::Null) | None => None,
        Some(_) => return Ok(None),
    }))
}

/// The GiST index as its pages hold it now, with the data key of each row its leaf
/// tuples point to (by row number).
fn gist_model(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<(crate::catalog::gistsim::Gist, Vec<Vec<u8>>)>> {
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let raw = |ctx: &ExecCtx| ctx.txn.borrow().scan(&start, &end);
    Ok(gist_model_from(t, bix, indexes, raw, ctx)?.0)
}

/// What a GiST model was made of: which history of the index, how many of its operations, and
/// the tuple each entry names (its HOT chain's root).
#[derive(Default)]
struct Follows {
    history: u64,
    ops: usize,
    tids: Vec<Tid>,
    /// Each entry's key's `amkeep::sum`.
    sums: Vec<u64>,
    /// The heap has every row's version still: the tuples named are theirs.
    exact: bool,
}

/// Whether GiST index `bix` has a page model at all, by what it indexes: one column, a point
/// (Some(None)), or a range with its subtype's size and subtype_diff divisor.
fn gist_modelled(bix: &BoundIndex) -> Option<Option<(u8, f64)>> {
    let [key] = &bix.keys[..] else { return None };
    match key.ty() {
        DataType::Point => Some(None),
        DataType::Range(rt) => match rt.oid {
            3904 | 3912 => Some(Some((4, 1.0))),
            3926 => Some(Some((8, 1.0))),
            3908 | 3910 => Some(Some((8, 1e6))),
            _ => None,
        },
        _ => None,
    }
}

/// Whether there can be a model of GiST index `bix` for this reader, told without reading a row (every
/// plan asks): what it indexes has one, its values can be computed, and the table is modelled.
fn gist_can_be_modelled(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<bool> {
    Ok(gist_modelled(bix).is_some() && (crate::session::maintain::columns_only(bix) || super::derive::keys_of(t, bix, ctx).is_some()) && ensure(t, indexes, ctx)?)
}

/// `gist_model` of the rows `raw` gives (data key, stored row), asked for when it can be made.
fn gist_model_from<I: Iterator<Item = Result<(Vec<u8>, bytes::Bytes)>>>(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    raw: impl FnOnce(&ExecCtx) -> I,
    ctx: &ExecCtx,
) -> Result<(Option<(crate::catalog::gistsim::Gist, Vec<Vec<u8>>)>, Follows)> {
    use crate::catalog::gistsim::{GBox, Key, RKey, sorted_build_rows};
    use crate::types::geo::Geo;
    let Some(range) = gist_modelled(bix) else { return Ok((None, Follows::default())) };
    if !ensure(t, indexes, ctx)? {
        return Ok((None, Follows::default()));
    }
    let int = |v: &Option<Value>| -> Option<Option<i64>> {
        match v {
            None => Some(None),
            Some(Value::Int4(i)) | Some(Value::Date(i)) => Some(Some(*i as i64)),
            Some(Value::Int8(i)) | Some(Value::Timestamp(i)) | Some(Value::Timestamptz(i)) => Some(Some(*i)),
            Some(_) => None,
        }
    };
    let of = |_, vals: Vec<Value>| -> Option<Option<Key>> {
        Some(match vals.first() {
            Some(Value::Geo(g)) if range.is_none() => match &**g {
                Geo::Point(p) => Some(Key::Box(GBox::point(p.x, p.y))),
                _ => return None,
            },
            Some(Value::Range(r)) if let Some((width, scale)) = range => {
                let (Some(lower), Some(upper)) = (int(&r.lower), int(&r.upper)) else {
                    return None;
                };
                Some(Key::Range(RKey {
                    empty: r.empty,
                    lower,
                    lower_inc: r.lower_inc,
                    upper,
                    upper_inc: r.upper_inc,
                    contain_empty: false,
                    width,
                    scale,
                }))
            }
            Some(Value::Null) | None => None,
            Some(_) => return None,
        })
    };
    // (Each row's data key, its writer, and its entry's key where it has one: the rows themselves,
    // whatever their size, aren't held.)
    let mut read: Vec<(Vec<u8>, Option<amkeep::Writer>, Option<Key>)> = Vec::new();
    let (mut raw, mut batch) = (raw(ctx), Vec::new());
    while next_batch(&mut raw, &mut batch)? {
        let Some(made) = super::derive::values_of(t, bix, &batch, ctx, of)? else {
            // (A value without a key: none, and that is kept too.)
            let history = ctx.sess.db.models(t.oid).read().gist_logs.get(&bix.index.oid).map_or(0, |l| l.number());
            return Ok((None, Follows { history, exact: true, ..Default::default() }));
        };
        for ((k, val), key) in batch.drain(..).zip(made) {
            if let Some(key) = key {
                let writer = amkeep::Writer::of(&val);
                read.push((k, writer, key));
            }
        }
    }
    // (TID, data key, key, the TID index entries name: its HOT chain's root.)
    let mut rows: Vec<((u32, u16), Vec<u8>, Option<Key>, Tid)> = Vec::new();
    let mut exact = true;
    {
        let xids = ctx.sess.db.xids();
        let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
        let rf = ctx.sess.db.models(t.oid).read();
        let Some(heap) = rf.heaps.get(&t.oid) else {
            return Ok((None, Follows::default()));
        };
        for (k, writer, key) in read {
            // (The version these rows have, not one that was written since they were read: that
            // one's entry has another key. Pruned already: the row's place is the new one's.)
            let at = writer.and_then(|w| w.at(heap, &k, &v));
            exact &= at.is_some();
            // (Not there at all, deleted and pruned since: the reader's snapshot sees the row, so
            // it has its entry, after all the others.)
            let (tid, root) = match at.or_else(|| heap.locate(&k, &v)) {
                Some(tid) => (tid, heap.hot_root(tid)),
                None => ((u32::MAX, 0), (u32::MAX, 0)),
            };
            rows.push((tid, k, key, root));
        }
    }
    // (In the order of the TIDs index entries name, as the build reads its rows.)
    rows.sort_by_key(|r| r.3);
    // The index as its history built it, while that accounts for every row.
    let log = ctx.sess.db.models(t.oid).read().gist_logs.get(&bix.index.oid).cloned();
    let roots: Vec<(Tid, Vec<u8>, Option<Key>)> = rows.iter().map(|r| (r.3, r.1.clone(), r.2)).collect();
    if exact
        && let Some(log) = log
        && let Some(m) = log.replay(&roots)
    {
        return Ok((Some(m), Follows { history: log.number(), ops: log.since(0).len(), tids: log.entries(), sums: log.keys().map(|k| amkeep::sum(&k)).collect(), exact }));
    }
    // The rows the build read (all of them when it wasn't seen), then the rest.
    let built = ctx.sess.db.models(t.oid).read().gin_built.get(&bix.index.oid).and_then(|h| h.first().cloned());
    let (first, later): (Vec<_>, Vec<_>) =
        rows.into_iter().partition(|r| built.as_ref().is_none_or(|b| b.contains(&r.1)));
    // (Its history starts again from here: with the entries, of the one there was, that name a
    // version of a row newer than these, a transaction's still open or committed since. Forgotten,
    // each would have the model made and the history started again at its commit, while others open.)
    let mut follows = Follows { history: 0, ops: 0, tids: first.iter().chain(&later).map(|r| r.3).collect(), sums: first.iter().chain(&later).map(|r| amkeep::sum(&r.2)).collect(), exact };
    let mut open = Vec::new();
    if exact && roots.len() <= gistlog::MAX_ENTRIES {
        let v = Vis::new(ctx.sess.db.xids()).with_multis(&ctx.sess.db.multis);
        let mut rf = ctx.sess.db.models(t.oid).write();
        let RelFiles { heaps, gist_logs, .. } = &mut *rf;
        if let Some((heap, old)) = heaps.get(&t.oid).zip(gist_logs.get(&bix.index.oid)) {
            let known: HashSet<Tid> = follows.tids.iter().copied().collect();
            let newest = |tid: Tid| heap.key_at(tid).and_then(|k| heap.locate(k, &v)).is_some_and(|n| heap.hot_root(n) == tid);
            open = old.last_entries(|tid| !known.contains(&tid) && newest(tid));
        }
        follows.tids.extend(open.iter().map(|o| o.0));
        follows.sums.extend(open.iter().map(|o| amkeep::sum(&o.1)));
        let build: Vec<(Tid, Option<Key>)> = first.iter().map(|r| (r.3, r.2)).collect();
        let log = gistlog::GistLog::new(build, later.iter().map(|r| (r.3, r.2)).chain(open.iter().copied()).collect());
        (follows.history, follows.ops) = (log.number(), later.len() + open.len());
        gist_logs.insert(bix.index.oid, Arc::new(log));
    }
    let mut keys: Vec<Vec<u8>> = Vec::new();
    let mut g = sorted_build_rows(
        first
            .into_iter()
            .map(|r| {
                keys.push(r.1);
                (r.2, (keys.len() - 1) as u32)
            })
            .collect(),
    );
    for r in later {
        keys.push(r.1);
        g.insert_row(r.2, (keys.len() - 1) as u32);
    }
    for (_, key) in open {
        keys.push(Vec::new());
        g.insert_row(key, (keys.len() - 1) as u32);
    }
    Ok((Some((g, keys)), follows))
}

/// VACUUM cleans GIN indexes' pending lists up: the rows there now are in their trees.
pub fn gin_vacuumed(t: &Table, ctx: &ExecCtx) -> Result<()> {
    gin_cleaned(t, None, ctx)
}

/// The pending lists of `t`'s GIN indexes (or just `only`) were cleaned up.
fn gin_cleaned(t: &Table, only: Option<u32>, ctx: &ExecCtx) -> Result<()> {
    // (A table too big to model keeps no record of them: `index_built`.)
    if is_estimated(t.oid, &ctx.sess.db) {
        return Ok(());
    }
    let has = {
        let rf = ctx.sess.db.models(t.oid).read();
        t.indexes
            .iter()
            .any(|ix| only.is_none_or(|o| o == *ix) && rf.gin_built.contains_key(ix))
    };
    let unrecorded: Vec<u32> = {
        let rf = ctx.sess.db.models(t.oid).read();
        t.indexes.iter().copied().filter(|ix| only.is_none_or(|o| o == *ix) && !rf.gin_built.contains_key(ix)).collect()
    };
    unrecorded.into_iter().for_each(|ix| amkeep::gin_list_emptied(t.oid, ix, &ctx.sess.db));
    if !has {
        return Ok(());
    }
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let keys: HashSet<Vec<u8>> = ctx
        .txn
        .borrow()
        .scan(&start, &end)
        .map(|r| r.map(|(k, _)| k))
        .collect::<Result<_>>()?;
    let mut rf = ctx.sess.db.models(t.oid).write();
    for ix in t.indexes.iter().filter(|ix| only.is_none_or(|o| o == **ix)) {
        if let Some(h) = rf.gin_built.get_mut(ix) {
            let new: HashSet<Vec<u8>> = keys
                .iter()
                .filter(|k| !h.iter().any(|s| s.contains(*k)))
                .cloned()
                .collect();
            if !new.is_empty() {
                h.push(new);
            }
        }
    }
    Ok(())
}

/// The relation's files are gone (DROP).
pub fn dropped(oids: &[u32], db: &Database) {
    // (In every shard: an index or TOAST relation is in its table's, which the catalog may
    // no longer name.)
    for (i, shard) in db.relfiles.all().enumerate() {
        let mut rf = shard.write();
        for o in oids {
            if rf.estimated.contains_key(o) {
                db.relfiles.pages.write().forget(*o);
            }
            forget_dropped(&mut rf, o);
        }
        if !rf.est_gone.is_empty() {
            estkeep::note_shard(db, i);
        }
    }
    for o in oids {
        // (A dropped table's search structures: `exec::search`.)
        db.watch.forget(*o);
    }
}

fn forget_dropped(rf: &mut RelFiles, o: &u32) {
    kept::forget(rf, *o);
    rf.heaps.remove(o);
    rf.btrees.remove(o);
    rf.untracked.remove(o);
    if rf.estimated.remove(o).is_some() {
        rf.est_gone.push(*o);
    }
    rf.est_btrees.remove(o);
    rf.toast.remove(o);
    // (An index of a table whose models are packed.)
    rf.packed.values_mut().for_each(|p| p.drop_index(*o));
    rf.clean.clear();
    rf.hash_est.remove(o);
    rf.gin_built.remove(o);
    rf.gist_logs.remove(o);
    rf.brin.remove(o);
}

/// The table's relcache entry was rebuilt in every session (a committed change of it:
/// `catalog::relcache_changes`): each session's cached insertion target is forgotten, as
/// PostgreSQL's backends drop their SMgrRelation's smgr_targblock when they take the
/// invalidation.
pub fn invalidated(table: u32, db: &Database) {
    if db.relfiles.forget_target(table, None) {
        return;
    }
    let mut rf = db.models(table).write();
    if let Some(h) = rf.heaps.get_mut(&table) {
        h.forget_target(None);
    } else if let Some(e) = rf.estimated.get_mut(&table) {
        e.fsm_target = None;
    }
}

/// The table's relcache entry was rebuilt in this session alone (its own change, at its
/// command's end; or its transaction's end, an abort's): this session's insertion target is
/// forgotten; the others keep theirs until the change commits.
pub fn forget_own_target(table: u32, db: &Database) {
    if db.relfiles.forget_target(table, Some(heapsim::session_key())) {
        return;
    }
    let mut rf = db.models(table).write();
    if let Some(h) = rf.heaps.get_mut(&table) {
        h.forget_target(Some(heapsim::session_key()));
    } else if let Some(e) = rf.estimated.get_mut(&table)
        && e.fsm_target.is_some_and(|(owner, _)| owner == heapsim::session_key())
    {
        e.fsm_target = None;
    }
}

/// A new heap written in one go (CREATE TABLE AS, a refresh, a table rewrite): rows go in
/// through a bulk insert that skips the free space map (`frozen`: REFRESH MATERIALIZED
/// VIEW's all-visible pages). The indexes are rebuilt afterwards. Returns the rows' heap
/// TIDs (the estimate's when the table is too big to model). (`Loading` fed every row at
/// once: the same decisions as a load streamed into it.)
pub fn loaded(
    t: &Table,
    rows: &[(Vec<u8>, Vec<Value>)],
    frozen: bool,
    ctx: &ExecCtx,
) -> Vec<Tid> {
    let mut load = Loading::start(t, frozen, rows.is_sorted_by(|a, b| a.0 < b.0));
    let mut tids = Vec::with_capacity(rows.len());
    for (k, r) in rows {
        load.add_row(k, r, ctx, &mut tids);
    }
    tids.extend(load.finish(ctx));
    tids
}

/// Placement for ALTER when the row count already decides that the heap
/// will be estimated. The same tuple length also gives the live pages that
/// `measure_rows_from` packs for its index statistics. A dropped or virtual
/// column may be sized differently by that pass.
pub(crate) fn loaded_rewrite(t: &Table, rows: &[(Vec<u8>, Vec<Value>)], ctx: &ExecCtx) -> (Vec<Tid>, Option<i32>) {
    if rows.len() <= max_versions() || (t.indexes.is_empty() && t.pkey_index.is_none()) || t.columns.iter().any(|c| c.dropped || c.virtual_gen) {
        return (loaded(t, rows, false, ctx), None);
    }
    let mut load = Loading::start(t, false, rows.is_sorted_by(|a, b| a.0 < b.0));
    load.begin_estimate(ctx);
    let mut tids = Vec::with_capacity(rows.len());
    let mut packer = relsize::HeapPacker::default();
    for (key, row) in rows {
        let raw = write_len(t, row, Some(key), ctx);
        let len = unpinned_layout(t, row, ctx, raw).0;
        packer.push(relsize::heap_tuple_of_len(len));
        tids.push(load.place(key, len));
    }
    load.finish(ctx);
    (tids, Some(packer.pages()))
}

/// A new heap's rows taken as they come (`loaded`'s, streamed: CREATE TABLE AS writing each
/// row as its query returns it). Its rows are kept (key, length, values going out of line)
/// until their number passes `max_versions`: then the estimate places them all, and each row
/// after as it comes; a load that ends first is modelled. Exactly `loaded`'s decisions, which
/// are taken this way. Nothing is installed in the relation's files until `finish` (a load that
/// fails partway leaves them as they were; the new relation is invisible to others meanwhile).
/// (Agent 351's review.)
pub struct Loading<'t> {
    t: &'t Table,
    frozen: bool,
    in_order: bool,
    fillfactor: usize,
    /// The rows not placed yet: (key, tuple length, values going out of line).
    /// Keep a hidden row-id key inline (8 bytes of prefix and 9 of integer).
    buf: Vec<(smallvec::SmallVec<[u8; 17]>, usize, Vec<NewExt>)>,
    /// Past `max_versions`: the estimate placing the rows, the bulk insert it models.
    est: Option<(EstHeap, FastMap<(u32, u64), Bulk>, u64)>,
    /// The last key added (`in_order`'s check).
    #[cfg(debug_assertions)]
    last: Option<Vec<u8>>,
}

impl<'t> Loading<'t> {
    /// `in_order`: every key added is above the one before (fresh row ids: CREATE TABLE AS, a
    /// materialized view's storage). Decided once, as `loaded`'s check over all the rows: the
    /// estimate records a page's first key under it (`EstOrder::InOrder`).
    pub fn start(t: &'t Table, frozen: bool, in_order: bool) -> Loading<'t> {
        Loading {
            t,
            frozen,
            in_order,
            fillfactor: heap_fillfactor(t),
            buf: Vec::new(),
            est: None,
            #[cfg(debug_assertions)]
            last: None,
        }
    }

    /// A row of values under `key`: its compression noted, its layout taken. The TIDs placed
    /// now are appended to `tids`, all waiting rows before this one.
    pub fn add_row(&mut self, key: &[u8], row: &[Value], ctx: &ExecCtx, tids: &mut Vec<Tid>) {
        let (len, exts) = self.measure(key, row, ctx);
        self.add(key, len, exts, ctx, tids)
    }

    /// Take a decoded row's layout as it arrives, even if the caller is
    /// buffering the rows itself while waiting for the model decision.
    pub(crate) fn measure(&self, key: &[u8], row: &[Value], ctx: &ExecCtx) -> (usize, Vec<NewExt>) {
        let raw = write_len(self.t, row, Some(key), ctx);
        unpinned_layout(self.t, row, ctx, raw)
    }

    fn add(&mut self, key: &[u8], len: usize, exts: Vec<NewExt>, ctx: &ExecCtx, tids: &mut Vec<Tid>) {
        #[cfg(debug_assertions)]
        {
            if self.in_order {
                debug_assert!(self.last.as_deref().is_none_or(|l| l < key), "a load said in order isn't");
            }
            self.last = Some(key.to_vec());
        }
        if self.est.is_none() {
            if self.buf.len() < max_versions() {
                self.buf.push((smallvec::SmallVec::from_slice(key), len, exts));
                return;
            }
            self.begin_estimate(ctx);
            tids.reserve(self.buf.len() + 1);
            for (k, len, _) in std::mem::take(&mut self.buf) {
                tids.push(self.place(&k, len));
            }
        }
        tids.push(self.place(key, len));
    }

    pub(crate) fn place(&mut self, key: &[u8], len: usize) -> Tid {
        let (est, bulk, txn) = self.est.as_mut().expect("loading into an estimate");
        est.writes += 1;
        // A fresh load has only one writer, no free space to reuse and
        // no updates. Only a page change needs add_in's bulk state and key.
        let need = heapsim::maxalign(len) + heapsim::ITEM_ID;
        let reserve = heapsim::BLCKSZ * (100 - self.fillfactor.min(100)) / 100;
        if need + reserve <= est.room && (est.items as usize) < relsize::MAX_HEAP_TUPLES {
            est.room -= need;
            est.items += 1;
            return (est.fill, est.items);
        }
        est.add_in(len, self.fillfactor, Some((bulk, (self.t.oid, *txn))), Put::Row(Some(key)))
            .expect("a fresh heap places every row")
    }

    pub(crate) fn begin_estimate(&mut self, ctx: &ExecCtx) {
        // Too big to model: each row's TID as the estimate places it, for the caller to
        // store with it (as a modelled heap's), so its ctid and heap order are PostgreSQL's
        // whatever the table's key. Rows in key order are as stored.
        // (A bulk insert skipping the free space map, as the modelled heap's: its
        // extensions' pages past the last row stay new.)
        let ff = self.fillfactor;
        let est = EstHeap {
            order: if self.in_order { EstOrder::InOrder } else { EstOrder::Placed },
            ..EstHeap::default()
        };
        // (Its last page stays the transaction's target: its own writes go on there.)
        let txn = ctx.txn.borrow().id;
        let mut bulk: FastMap<(u32, u64), Bulk> = FastMap::default();
        bulk.insert((self.t.oid, txn), Bulk { mode: InsertMode::bulk().with_fillfactor(ff), defer: None });
        self.est = Some((est, bulk, txn));
    }

    /// The load's end: an estimated heap's estimate installed; else the rows modelled, their
    /// TIDs returned.
    pub fn finish(self, ctx: &ExecCtx) -> Vec<Tid> {
        let t = self.t;
        if let Some((mut est, _, _)) = self.est {
            est.skip_fsm = true;
            untrack(&ctx.sess.db, t, Some(est));
            return Vec::new();
        }
        Self::model(t, self.frozen, self.buf.into_iter(), ctx)
    }

    /// The small case, also used when CREATE TABLE AS holds the batch
    /// itself. Make each waiting row's key only when the heap needs it.
    pub(crate) fn model(
        t: &Table,
        frozen: bool,
        rows: impl ExactSizeIterator<Item = (smallvec::SmallVec<[u8; 17]>, usize, Vec<NewExt>)>,
        ctx: &ExecCtx,
    ) -> Vec<Tid> {
        debug_assert!(rows.len() <= max_versions());
        let xid = if rows.len() == 0 {
            0
        } else {
            ctx.txn.borrow_mut().cur_xid()
        };
        let xids = ctx.sess.db.xids();
        let mut rf = ctx.sess.db.models(t.oid).write();
        rf.untracked.remove(&t.oid);
        if rf.estimated.remove(&t.oid).is_some() {
            estkeep::gone(&ctx.sess.db, &mut rf, t.oid);
            ctx.sess.db.relfiles.pages.write().forget(t.oid);
        }
        forget(&mut rf, t);
        let RelFiles {
            heaps,
            btrees,
            toast,
            ..
        } = &mut *rf;
        let mut h = Heap::new(heap_fillfactor(t));
        let mut mode = InsertMode::bulk().with_fillfactor(heap_fillfactor(t));
        mode.frozen = frozen;
        let tt = toast.entry(t.oid).or_default();
        let mut tids = Vec::with_capacity(rows.len());
        for (k, len, exts) in rows {
            if !exts.is_empty() {
                let saved = save_toast(heaps, btrees, tt, &Vis::new(xids).with_multis(&ctx.sess.db.multis), t.toast, exts, xid, false);
                tt.rows.insert(k.to_vec(), saved);
            }
            tids.push(h.insert(&k, len, xid, 0, &mut mode));
        }
        heaps.insert(t.oid, h);
        tids
    }
}

/// Rows (by data key) in the order of their heap TIDs where the table's heap is modelled
/// now (those it doesn't place after them, as they were), as a sequential scan reads them.
pub fn in_heap_order<T>(t: &Table, rows: &mut Vec<(Vec<u8>, T)>, ctx: &ExecCtx) {
    let xids = ctx.sess.db.xids();
    let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let txn = ctx.txn.borrow();
    let mine = |x: u64| txn.is_current_xid(x);
    let locs: Vec<Option<Tid>> = {
        let rf = ctx.sess.db.models(t.oid).read();
        let Some(h) = rf.heaps.get(&t.oid) else {
            return;
        };
        rows.iter().map(|(k, _)| h.locate_for(k, &v, &mine)).collect()
    };
    let mut tagged: Vec<(Option<Tid>, usize)> = locs.into_iter().zip(0..).collect();
    tagged.sort_by(|a, b| match (a.0, b.0) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    let mut slots: Vec<Option<(Vec<u8>, T)>> = rows.drain(..).map(Some).collect();
    rows.extend(tagged.into_iter().filter_map(|(_, i)| slots[i].take()));
}

/// Present once a database's stored TIDs were checked (`duplicate_tids`): not a format
/// change (older builds ignore the key).
const TIDS_CHECKED: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0x25];

/// Whether the database's stored TIDs were checked (kept in memory after the first look).
pub fn tids_checked(db: &Database) -> Result<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    if db.relfiles.tids_checked.load(Relaxed) {
        return Ok(true);
    }
    let checked = db.store.get(TIDS_CHECKED, db.store.visible_ts())?.is_some();
    db.relfiles.tids_checked.fetch_or(checked, Relaxed);
    Ok(checked)
}

pub fn set_tids_checked(db: &Database) -> Result<()> {
    db.store.commit(vec![(TIDS_CHECKED.to_vec(), Some(bytes::Bytes::new()))], |_| Ok(()))?;
    db.relfiles.tids_checked.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

#[doc(hidden)]
pub fn forget_tids_checked(db: &Database) -> Result<()> {
    db.store.commit(vec![(TIDS_CHECKED.to_vec(), None)], |_| Ok(()))?;
    db.relfiles.tids_checked.store(false, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// Rows of table `oid` whose stored TID can't be theirs: a TID an earlier row (in TID, then
/// storage order) holds already, none, or one past a heap's limits. Builds before 9a6faba8
/// laid a reopened table's heap out afresh and gave new versions TIDs that live rows still
/// held. Returns each such row's key with a TID of its own past the table's last block, the
/// rows packed onto pages by their stored length (as `heapsim::restored` would append
/// them, near enough). Reads keys and row headers only.
pub fn duplicate_tids(db: &Database, oid: u32) -> Result<Vec<(Vec<u8>, Tid)>> {
    use heapsim::{BLCKSZ, ITEM_ID, MAX_HEAP_TUPLES, PAGE_HEADER, maxalign};
    let start = index_prefix(oid, 0);
    let end = prefix_end(&start);
    let ts = db.store.visible_ts();
    // (Each row's stored TID, block << 16 | offset (u64::MAX: none), and its place in storage
    // order: the first holder keeps a TID.)
    let mut tids: Vec<(u64, u32)> = Vec::new();
    for (i, r) in db.store.scan(&start, &end, ts).enumerate() {
        let (_, v) = r?;
        let tid = super::scan::stored_tid(&v).filter(|t| t.1 != 0 && (t.1 as usize) <= MAX_HEAP_TUPLES);
        tids.push((tid.map_or(u64::MAX, |t| (t.0 as u64) << 16 | t.1 as u64), i as u32));
    }
    tids.sort_unstable();
    let mut bad: Vec<u32> = Vec::new();
    let mut last_block = None;
    for (n, &(t, i)) in tids.iter().enumerate() {
        if t != u64::MAX && (n == 0 || tids[n - 1].0 != t) {
            last_block = Some((t >> 16) as u32);
        } else {
            bad.push(i);
        }
    }
    drop(tids);
    if bad.is_empty() {
        return Ok(Vec::new());
    }
    bad.sort_unstable();
    let mut out = Vec::with_capacity(bad.len());
    let (mut blk, mut off, mut used) = (last_block.map_or(0, |b| b + 1), 0u16, 0usize);
    let mut want = bad.iter().peekable();
    for (i, r) in db.store.scan(&start, &end, ts).enumerate() {
        let Some(&&j) = want.peek() else { break };
        if i as u32 != j {
            continue;
        }
        want.next();
        let (k, v) = r?;
        let need = maxalign(v.len()) + ITEM_ID;
        if off as usize >= MAX_HEAP_TUPLES || (off > 0 && used + need > BLCKSZ - PAGE_HEADER) {
            (blk, off, used) = (blk + 1, 0, 0);
        }
        off += 1;
        used += need;
        out.push((k, (blk, off)));
    }
    Ok(out)
}

/// Record the heap TIDs a new heap gave the rows stored under `keys` in the rows
/// themselves (a heap laid out afresh puts them back there).
pub fn stamp_tids(keys: &[Vec<u8>], tids: &[Tid], ctx: &ExecCtx) -> Result<()> {
    for (k, tid) in keys.iter().zip(tids) {
        let cur = ctx.txn.borrow().get_raw(k)?;
        if let Some(bytes) = cur
            && super::scan::stored_tid(&bytes) != Some(*tid)
        {
            let b = super::scan::with_tid(&bytes, *tid)?;
            ctx.txn.borrow_mut().restamp(k, b)?;
        }
    }
    Ok(())
}

/// A heap rewritten by VACUUM FULL or CLUSTER: live rows copied in order (physical order,
/// or the clustering index's when `order` gives the keys), pages filled to the fillfactor.
/// The indexes are rebuilt afterwards.
pub fn rewritten(t: &Table, order: Option<&[Vec<u8>]>, ctx: &ExecCtx) -> Result<usize> {
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    if !ensure(t, &indexes, ctx)? {
        // Too big to model: the live rows packed afresh (`rewritten_estimated`).
        let (est, stamped) = rewritten_estimated(t, order, ctx)?;
        install_rewritten_estimate(t, est, ctx);
        return Ok(stamped);
    }
    let db = &ctx.sess.db;
    let xids = db.xids();
    let mut rf = db.models(t.oid).write();
    let Some(heap) = rf.heaps.get_mut(&t.oid) else {
        return Ok(0);
    };
    let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let mut live = heap.live_rows(&v);
    if let Some(order) = order {
        let pos: HashMap<&[u8], usize> = order
            .iter()
            .enumerate()
            .map(|(i, k)| (k.as_slice(), i))
            .collect();
        live.sort_by_key(|(k, _)| pos.get(k.as_slice()).copied().unwrap_or(usize::MAX));
    }
    let old_toast = rf.toast.remove(&t.oid).unwrap_or_default();
    let exts: Vec<(Vec<u8>, Vec<NewExt>)> = live
        .iter()
        .map(|(k, _)| {
            let e = old_toast.rows.get(k).map_or_else(Vec::new, |v| {
                v.iter()
                    .map(|x| NewExt {
                        col: x.col,
                        bytes: x.bytes,
                        sig: x.sig,
                    })
                    .collect()
            });
            (k.clone(), e)
        })
        .collect();
    let keys: Vec<Vec<u8>> = live.iter().map(|(k, _)| k.clone()).collect();
    let (h, tids) = heapsim::rewritten(heap_fillfactor(t), live);
    forget(&mut rf, t);
    rf.heaps.insert(t.oid, h);
    rebuild_toast(&mut rf, t, exts);
    drop(rf);
    // The rows' stored TIDs follow them to their new places.
    let mut stamped = 0;
    for (k, tid) in keys.into_iter().zip(tids) {
        let cur = ctx.txn.borrow().get_raw(&k)?;
        if let Some(bytes) = cur
            && super::scan::stored_tid(&bytes) != Some(tid)
        {
            let b = super::scan::with_tid(&bytes, tid)?;
            ctx.txn.borrow_mut().put(k, b)?;
            stamped += 1;
        }
    }
    Ok(stamped)
}

/// `rewritten`'s estimate of a table too big to model put in place.
fn install_rewritten_estimate(t: &Table, mut est: EstHeap, ctx: &ExecCtx) {
    est.limit = max_limit();
    estlocks::loaded(&ctx.sess.db, t.oid, &mut est);
    let mut rf = ctx.sess.db.models(t.oid).write();
    rf.estimated.insert(t.oid, est);
    ctx.sess.db.relfiles.pages.write().forget(t.oid);
    full_next(&ctx.sess.db, &mut rf, t.oid);
}

/// VACUUM FULL in storage order. The measurement scan already has the
/// original row, its key and its tuple length. Only the TID changes.
/// Keep the old TOAST pointers even when measuring the detoasted values.
pub(crate) struct Repack {
    est: EstHeap,
    ff: usize,
    limit: u64,
    run: Option<crate::txn::spill::FreshRun>,
}

impl Repack {
    pub(crate) fn start(t: &Table, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<Box<Self>>> {
        // No index expression may read a half-written heap. Require at
        // least one index so the measure cannot skip an unchanged heap.
        let plain = !indexes.is_empty() && indexes.iter().all(|b| {
            b.index.method == "btree" && b.predicate.is_none()
                && b.keys.iter().all(|k| matches!(k, Expr::Col(i, _) if *i < t.columns.len()))
        });
        if !plain || !ctx.txn.borrow().can_restamp_heap(t.oid) || ensure(t, indexes, ctx)?
            || !matches!(estimated_order(t, ctx), Some((EstOrder::InOrder, _)))
        {
            return Ok(None);
        }
        Ok(Some(Box::new(Self {
            est: EstHeap { order: EstOrder::InOrder, ..EstHeap::default() },
            ff: heap_fillfactor(t),
            limit: ctx.sess.db.store.txn_spill_bytes().max(1) as u64,
            run: None,
        })))
    }

    pub(crate) fn row(&mut self, k: &[u8], raw: &[u8], len: usize, ctx: &ExecCtx) -> Result<()> {
        self.est.writes += 1;
        let tid = self.est.add_in(len, self.ff, None, Put::Row(Some(k)))
            .ok_or_else(|| crate::error::internal("a rewritten heap places every row"))?;
        if super::scan::stored_tid(raw) != Some(tid) {
            if let Some(full) = self.run.take_if(|r| r.heap_full(self.limit)) {
                ctx.txn.borrow_mut().finish_heap_run(full)?;
            }
            if self.run.is_none() {
                self.run = Some(ctx.txn.borrow_mut().new_heap_run()?);
            }
            self.run.as_mut().expect("a heap run").push_row(k, &super::scan::with_tid(raw, tid)?)?;
        }
        Ok(())
    }

    pub(crate) fn finish(self, t: &Table, ctx: &ExecCtx) -> Result<()> {
        if let Some(run) = self.run {
            ctx.txn.borrow_mut().finish_heap_run(run)?;
        }
        install_rewritten_estimate(t, self.est, ctx);
        Ok(())
    }
}

/// A CLUSTER copy past the modelling limit. The row count already decides that
/// `loaded` would install an in-order estimate and `rewritten_given` would replace
/// it. Build the final estimate directly, packing the live tuples for the index
/// builds from the same lengths.
pub fn clustered_estimate(t: &Table, rows: &[(Vec<u8>, Vec<Value>)], ctx: &ExecCtx) -> Result<Option<(Vec<Tid>, i32)>> {
    if rows.len() <= max_versions() || t.columns.iter().any(|c| c.dropped || c.virtual_gen) {
        return Ok(None);
    }
    debug_assert!(rows.is_sorted_by(|a, b| a.0 < b.0));
    let mut layout = ClusterLayout::new(t);
    let mut tids = Vec::with_capacity(rows.len());
    for (k, r) in rows {
        ctx.check()?;
        tids.push(layout.place(k, clustered_len(t, k, r, ctx))?);
    }
    Ok(Some((tids, layout.finish(t, ctx))))
}

/// The tuple length CLUSTER's copy `r` takes under key `k`.
pub(crate) fn clustered_len(t: &Table, k: &[u8], r: &[Value], ctx: &ExecCtx) -> usize {
    let raw = write_len(t, r, Some(k), ctx);
    unpinned_layout(t, r, ctx, raw).0
}

/// The physical heap respects fillfactor. The live-page count for
/// measuring indexes packs the same tuples without that reserve.
pub(crate) struct ClusterLayout {
    est: EstHeap,
    ff: usize,
    packer: relsize::HeapPacker,
}

impl ClusterLayout {
    pub(crate) fn new(t: &Table) -> Self {
        Self {
            est: EstHeap { order: EstOrder::InOrder, ..EstHeap::default() },
            ff: heap_fillfactor(t),
            packer: relsize::HeapPacker::default(),
        }
    }

    pub(crate) fn place(&mut self, k: &[u8], len: usize) -> Result<Tid> {
        self.packer.push(relsize::heap_tuple_of_len(len));
        self.est.writes += 1;
        self.est.add_in(len, self.ff, None, Put::Row(Some(k)))
            .ok_or_else(|| crate::error::internal("a rewritten heap places every row"))
    }

    pub(crate) fn finish(self, t: &Table, ctx: &ExecCtx) -> i32 {
        untrack(&ctx.sess.db, t, Some(self.est));
        self.packer.pages()
    }
}

/// `rewritten` (no `order`: storage order) of a heap whose rows aren't stored yet, `rows` in
/// storage order, just placed by `loaded` (CLUSTER's copy, each row then stored once): the
/// TIDs `rewritten` would stamp the stored rows with, the model or estimate laid out as it
/// lays it out. None where that reads the stored rows another way (an estimate not in storage
/// order, a heap not modelled): the caller stores them and calls `rewritten`.
pub fn rewritten_given(t: &Table, rows: &[(Vec<u8>, Vec<Value>)], ctx: &ExecCtx) -> Result<Option<Vec<Tid>>> {
    debug_assert!(rows.is_sorted_by(|a, b| a.0 < b.0), "rows in storage order");
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    if !ensure(t, &indexes, ctx)? {
        // (`rewritten_estimated` of an estimate in storage order: every row placed, in turn.)
        let db = &ctx.sess.db;
        let was = db.models(t.oid).read().estimated.get(&t.oid).map(|e| e.order);
        if was != Some(EstOrder::InOrder) {
            return Ok(None);
        }
        let ff = heap_fillfactor(t);
        let mut est = EstHeap { order: EstOrder::InOrder, ..EstHeap::default() };
        let mut tids = Vec::with_capacity(rows.len());
        for (k, r) in rows {
            let len = layout(t, r, ctx, &HashSet::new()).0;
            est.writes += 1;
            match est.add_in(len, ff, None, Put::Row(Some(k))) {
                Some(tid) => tids.push(tid),
                None => return Err(crate::error::internal("a rewritten heap places every row")),
            }
        }
        install_rewritten_estimate(t, est, ctx);
        return Ok(Some(tids));
    }
    let db = &ctx.sess.db;
    let xids = db.xids();
    let mut rf = db.models(t.oid).write();
    let Some(heap) = rf.heaps.get_mut(&t.oid) else {
        return Ok(None);
    };
    let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let live = heap.live_rows(&v);
    let old_toast = rf.toast.remove(&t.oid).unwrap_or_default();
    let exts: Vec<(Vec<u8>, Vec<NewExt>)> = live
        .iter()
        .map(|(k, _)| {
            let e = old_toast.rows.get(k).map_or_else(Vec::new, |v| {
                v.iter()
                    .map(|x| NewExt {
                        col: x.col,
                        bytes: x.bytes,
                        sig: x.sig,
                    })
                    .collect()
            });
            (k.clone(), e)
        })
        .collect();
    let keys: Vec<Vec<u8>> = live.iter().map(|(k, _)| k.clone()).collect();
    let (h, placed) = heapsim::rewritten(heap_fillfactor(t), live);
    forget(&mut rf, t);
    rf.heaps.insert(t.oid, h);
    rebuild_toast(&mut rf, t, exts);
    drop(rf);
    // (Each row's place; one the model doesn't hold keeps `loaded`'s: the caller's.)
    let at: HashMap<Vec<u8>, Tid> = keys.into_iter().zip(placed).collect();
    let loaded_at = |k: &[u8]| at.get(k).copied();
    if rows.iter().any(|(k, _)| loaded_at(k).is_none()) {
        return Err(crate::error::internal("a rewritten heap's row the model doesn't hold"));
    }
    Ok(Some(rows.iter().map(|(k, _)| at[k]).collect()))
}

/// `rewritten` of a table too big to model: its live rows packed afresh in the order they
/// are copied (measured a row at a time), each stored with its new TID as a modelled heap's
/// rows are, when that order is known: the clustering index's, or the heap's where the
/// estimate places every row (as stored, `EstOrder::InOrder`, or `Placed`: the rows out of
/// storage order taken apart and merged in by their places). Else the rows keep the TIDs
/// they had, not their places now.
fn rewritten_estimated(t: &Table, order: Option<&[Vec<u8>]>, ctx: &ExecCtx) -> Result<(EstHeap, usize)> {
    use super::heaporder::{displaced, is_set};
    let db = &ctx.sess.db;
    let ff = heap_fillfactor(t);
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let was = db.models(t.oid).read().estimated.get(&t.oid).map(|e| e.order);
    // The heap order's ranks of the rows in storage order, when it isn't storage order.
    let mut ranks: Option<Vec<u64>> = None;
    if order.is_none() && was == Some(EstOrder::Placed) {
        let mut v = Vec::new();
        let mut last = None;
        for r in ctx.txn.borrow().scan(&start, &end) {
            let (k, b) = r?;
            match estimated_rank(t, &k, &b, &mut last, db) {
                Some(x) => v.push(x),
                None => {
                    v.clear();
                    break;
                }
            }
        }
        ranks = (!v.is_empty()).then_some(v);
    }
    let placed = order.is_some() || was == Some(EstOrder::InOrder) || ranks.is_some();
    // (Which rows are out of storage order, by position in it.)
    let bits = ranks.as_deref().map(|r| displaced(r).0);
    let out_of_order = bits.as_ref().is_some_and(|b| b.iter().any(|w| *w != 0));
    let mut est = EstHeap {
        order: match order {
            Some(o) if !o.is_sorted() => EstOrder::Placed,
            _ if out_of_order => EstOrder::Placed,
            _ if placed => EstOrder::InOrder,
            _ => EstOrder::Unplaced,
        },
        ..EstHeap::default()
    };
    let add = |k: &[u8], v: &[u8], est: &mut EstHeap| -> Result<Option<Tid>> {
        let len = layout(t, &decode_table_row(t, v)?, ctx, &HashSet::new()).0;
        est.writes += 1;
        Ok(est.add_in(len, ff, None, Put::Row(Some(k))))
    };
    let stamped = std::cell::Cell::new(0usize);
    let stamp = |k: &[u8], tid: Tid| -> Result<()> {
        let cur = ctx.txn.borrow().get_raw(k)?;
        if let Some(bytes) = cur
            && super::scan::stored_tid(&bytes) != Some(tid)
        {
            let b = super::scan::with_tid(&bytes, tid)?;
            ctx.txn.borrow_mut().put(k.to_vec(), b)?;
            stamped.set(stamped.get() + 1);
        }
        Ok(())
    };
    if let Some(keys) = order {
        for k in keys {
            let Some(v) = ctx.txn.borrow().get(k)? else { continue };
            if let Some(tid) = add(k, &v, &mut est)? {
                stamp(k, tid)?;
            }
        }
        return Ok((est, stamped.get()));
    }
    // The rows out of storage order (outside the longest run of rising places), by place:
    // each copied before the first row of the run placed after it.
    let mut late: Vec<(u64, Vec<u8>)> = Vec::new();
    if let (Some(r), Some(bits)) = (&ranks, &bits) {
        for (i, x) in ctx.txn.borrow().scan(&start, &end).enumerate() {
            if is_set(bits, i) {
                late.push((r[i], x?.0));
            }
        }
        late.sort_unstable();
    }
    let mut late = late.into_iter().peekable();
    // (In batches: the scan is let go before the batch's rows are stored again.)
    const BATCH: usize = 4096;
    let mut from = start;
    let mut i = 0;
    loop {
        let mut batch: Vec<(Vec<u8>, Tid)> = Vec::new();
        let mut next = None;
        for r in ctx.txn.borrow().scan(&from, &end) {
            let (k, v) = r?;
            let n = i;
            i += 1;
            if let (Some(r), Some(bits)) = (&ranks, &bits) {
                if is_set(bits, n) {
                    continue;
                }
                while let Some((_, lk)) = late.next_if(|(x, _)| *x < r[n]) {
                    if let Some(lv) = ctx.txn.borrow().get(&lk)?
                        && let Some(tid) = add(&lk, &lv, &mut est)?
                    {
                        batch.push((lk, tid));
                    }
                }
            }
            let tid = add(&k, &v, &mut est)?;
            if let Some(tid) = tid.filter(|_| placed) {
                batch.push((k.clone(), tid));
                if batch.len() >= BATCH {
                    next = Some(k);
                    break;
                }
            }
        }
        if next.is_none() {
            for (_, lk) in late.by_ref() {
                if let Some(lv) = ctx.txn.borrow().get(&lk)?
                    && let Some(tid) = add(&lk, &lv, &mut est)?
                {
                    batch.push((lk, tid));
                }
            }
        }
        for (k, tid) in &batch {
            stamp(k, *tid)?;
        }
        match next {
            Some(mut k) => {
                k.push(0);
                from = k;
            }
            None => return Ok((est, stamped.get())),
        }
    }
}

/// A table's models, taken out while its rows are re-keyed in place.
#[derive(Default)]
pub struct Detached {
    heap: Option<Heap>,
    btrees: Vec<(u32, Btree)>,
    toast: Option<Toast>,
}

/// Only a modelled heap uses the old-to-new key map in `reattach`.
pub(crate) fn needs_rekey(t: &Table, db: &Database) -> bool {
    db.models(t.oid).read().heaps.contains_key(&t.oid)
}

/// Locks outlive rollback. A modelled heap records a lock by key and
/// TID without xmin, so the replacement may not
/// be modelled. Check both the estimate and the committed records,
/// including those from before the heap outgrew its model. A cold
/// table may have no estimate yet. The transaction checks pending locks.
pub(crate) fn can_reuse_rowids(oid: u32, rows: usize, db: &Database) -> bool {
    if rows <= max_versions()
        || db.models(oid).read().estimated.get(&oid).is_some_and(|e| !e.locks.is_empty())
    {
        return false;
    }
    let (a, b) = crate::txn::multixact::xmax_range(oid);
    db.store.scan(&a, &b, db.store.visible_ts()).next().is_none()
}

/// Move the old models only after the new rows have passed validation.
/// The old layout must survive errors because only the deletion markers roll back; an abort
/// after that lays it out again (`TxnState::mark_rekeyed`).
pub(crate) fn rekey_rewrite(old: &Table, new: &Table, keys: Option<&[(Vec<u8>, Vec<u8>)]>, ctx: &ExecCtx) {
    let db = &ctx.sess.db;
    ctx.txn.borrow_mut().mark_rekeyed(old.oid);
    let saved = keys.map(|_| detach(old, db)).unwrap_or_default();
    truncated(old, db);
    indexes_emptied(old, ctx);
    reattach(new, saved, keys.unwrap_or_default(), db);
}

/// Take a table's models out (its rows are about to be stored under new keys).
pub fn detach(t: &Table, db: &Database) -> Detached {
    let mut rf = db.models(t.oid).write();
    rf.dropped.insert(t.oid);
    let heap = rf.heaps.remove(&t.oid);
    // (Its sizes aren't the model's until it is back: kept plans check again.)
    if let Some(h) = &heap {
        h.sizes.bump();
    }
    let btrees = t
        .indexes
        .iter()
        .chain(&t.pkey_index)
        .filter_map(|i| rf.btrees.remove(i).map(|b| (*i, b)))
        .collect();
    let toast = rf.toast.remove(&t.oid);
    Detached {
        heap,
        btrees,
        toast,
    }
}

/// The models `detach` took from table `rel` put back as they were: what took its rows' place was undone.
pub fn put_back(rel: u32, d: Detached, db: &Database) {
    let Some(heap) = d.heap else { return };
    heap.sizes.bump();
    let mut rf = db.relfiles.of(rel).write();
    rf.heaps.insert(rel, heap);
    rf.btrees.extend(d.btrees);
    if let Some(t) = d.toast {
        rf.toast.insert(rel, t);
    }
}

/// Put a table's models back, its rows now stored under new keys (old key, new key).
/// Indexes it no longer has are dropped.
pub fn reattach(t: &Table, d: Detached, rekey: &[(Vec<u8>, Vec<u8>)], db: &Database) {
    let mut rf = db.models(t.oid).write();
    let Some(mut heap) = d.heap else {
        // Not modelled: laid out from its rows when next needed.
        rf.heaps.remove(&t.oid);
        return;
    };
    heap.rekey(rekey);
    rf.heaps.insert(t.oid, heap);
    let keep: HashSet<u32> = t.indexes.iter().chain(&t.pkey_index).copied().collect();
    for (i, b) in d.btrees {
        if keep.contains(&i) {
            rf.btrees.insert(i, b);
        }
    }
    if let Some(mut tt) = d.toast {
        let mut rows = FastMap::with_capacity_and_hasher(tt.rows.len(), Default::default());
        for (old, new) in rekey {
            if let Some(e) = tt.rows.remove(old) {
                rows.insert(new.clone(), e);
            }
        }
        tt.rows = rows;
        rf.toast.insert(t.oid, tt);
    }
}

/// A table's rows moved to new keys, unchanged otherwise (`roll_pk_clustered` switched):
/// its GIN indexes' record of the rows their builds read follows them.
pub fn gin_rekeyed(t: &Table, rekey: &[(Vec<u8>, Vec<u8>)], db: &Database) {
    let renamed: HashMap<&[u8], &Vec<u8>> =
        rekey.iter().map(|(o, n)| (o.as_slice(), n)).collect();
    let mut rf = db.models(t.oid).write();
    for ix in t.indexes.iter().chain(&t.pkey_index) {
        if let Some(sets) = rf.gin_built.get_mut(ix) {
            for set in sets.iter_mut() {
                *set = set
                    .iter()
                    .map(|k| renamed.get(k.as_slice()).map_or_else(|| k.clone(), |n| (*n).clone()))
                    .collect();
            }
        }
    }
}

/// Whether an index of this access method has its build modelled apart from the rows
/// inserted later (GIN's pending list, GiST's sorted build): its model keeps the rows its
/// build read (`RelFiles::gin_built`). The others keep no set of the table's keys, which a
/// big table's would make big.
pub fn models_build(method: &str) -> bool {
    matches!(method, "gin" | "gist")
}

/// CREATE INDEX (or a rebuild): the index is built afresh from the table's rows.
/// An index made with its (empty) table: every row is inserted into it later.
/// (`build`: `models_build`.)
pub fn index_created(table: u32, index: u32, build: bool, ctx: &ExecCtx) {
    let mut rf = ctx.sess.db.models(table).write();
    rf.gist_logs.remove(&index);
    if build {
        rf.gin_built.insert(index, vec![HashSet::new()]);
    } else {
        rf.gin_built.remove(&index);
    }
    rf.brin.insert(index, BrinRanges::default());
}

pub fn index_built(t: &Table, index: u32, build: bool, prebuilt: Option<(Btree, u64)>, ctx: &ExecCtx) -> Result<()> {
    // A hash index's buckets come from estimate_rel_size's tuples at build time (kept
    // for any index: the new one may not be in the catalog yet).
    let est = crate::sql::costs::rel_size(t, ctx).tuples;
    // A GIN or GiST index's build reads the rows there now. (Only a modelled table's models
    // ask which: a table too big to model is laid out afresh, `forget`, before it is
    // modelled again.)
    if build && !is_estimated(t.oid, &ctx.sess.db) {
        let start = index_prefix(t.oid, 0);
        let end = prefix_end(&start);
        let keys: HashSet<Vec<u8>> = ctx
            .txn
            .borrow()
            .scan(&start, &end)
            .map(|r| r.map(|(k, _)| k))
            .collect::<Result<_>>()?;
        let mut rf = ctx.sess.db.models(t.oid).write();
        rf.gin_built.insert(index, vec![keys]);
        rf.gist_logs.remove(&index);
    } else {
        let mut rf = ctx.sess.db.models(t.oid).write();
        rf.gin_built.remove(&index);
        if build {
            rf.gist_logs.remove(&index);
        }
    }
    {
        let mut rf = ctx.sess.db.models(t.oid).write();
        rf.btrees.remove(&index);
        // (The build's own pass laid the btree out: kept while the heap is as it saw it.)
        if let Some((tree, writes)) = prebuilt
            && rf.heaps.get(&t.oid).is_some_and(|h| h.writes() == writes)
        {
            rf.btrees.insert(index, tree);
        }
        rf.hash_est.insert(index, est);
    }
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    ensure(t, &indexes, ctx)?;
    // A BRIN build summarizes every range of the heap's pages (the first even when empty).
    let blocks = heap_blocks(t, ctx)?.unwrap_or(0);
    ctx.sess.db.models(t.oid).write().brin.insert(
        index,
        BrinRanges {
            built_blocks: blocks,
            ..Default::default()
        },
    );
    Ok(())
}

/// brinGetStats' revmapNumPages: the block number of the revmap's last page less one (the
/// revmap starts at block 1, and grows a page per REVMAP_PAGE_MAXITEMS ranges as ranges are
/// summarized). None: no record of the index's ranges.
pub fn brin_revmap_pages(table: u32, ix: &crate::catalog::Index, db: &Database) -> Option<u32> {
    let ppr = brin_pages_per_range(ix);
    let rf = db.models(table).read();
    let st = rf.brin.get(&ix.oid)?;
    let built = st.built_blocks.max(1).div_ceil(ppr);
    let last = st.added.last().copied().unwrap_or(0).max(built - 1);
    Some(last / 1360)
}

/// A BRIN index's pages_per_range.
pub fn brin_pages_per_range(ix: &crate::catalog::Index) -> u32 {
    option(&ix.options, "pages_per_range")
        .and_then(|v| v.parse().ok())
        .filter(|n: &u32| *n > 0)
        .unwrap_or(128)
}

/// brinsummarize: summarize the unsummarized ranges of BRIN index `ix` on `t` (just the one
/// holding block `only`, when given); a last range the heap doesn't fill only with
/// `partial`. The ranges summarized.
pub fn brin_summarize(
    t: &Table,
    ix: &crate::catalog::Index,
    only: Option<u32>,
    partial: bool,
    ctx: &ExecCtx,
) -> Result<i64> {
    let ppr = brin_pages_per_range(ix);
    let blocks = heap_blocks(t, ctx)?.unwrap_or(0);
    let mut rf = ctx.sess.db.models(t.oid).write();
    let st = rf.brin.entry(ix.oid).or_insert_with(|| BrinRanges {
        built_blocks: blocks,
        ..Default::default()
    });
    let mut n = 0;
    for r in 0..blocks.div_ceil(ppr) {
        if only.is_some_and(|b| b / ppr != r) || st.summarized(r, ppr) {
            continue;
        }
        if !partial && (r as u64 + 1) * ppr as u64 > blocks as u64 {
            continue;
        }
        st.removed.remove(&r);
        st.added.insert(r);
        n += 1;
    }
    Ok(n)
}

/// brin_desummarize_range: the range holding heap block `block` loses its summary.
pub fn brin_desummarize(t: &Table, ix: &crate::catalog::Index, block: u32, ctx: &ExecCtx) -> Result<()> {
    let ppr = brin_pages_per_range(ix);
    let blocks = heap_blocks(t, ctx)?.unwrap_or(0);
    let mut rf = ctx.sess.db.models(t.oid).write();
    let st = rf.brin.entry(ix.oid).or_insert_with(|| BrinRanges {
        built_blocks: blocks,
        ..Default::default()
    });
    let r = block / ppr;
    st.added.remove(&r);
    st.removed.insert(r);
    Ok(())
}

/// VACUUM summarizes BRIN indexes' unsummarized ranges the heap fills
/// (brinvacuumcleanup).
pub fn brin_vacuumed(t: &Table, ctx: &ExecCtx) -> Result<()> {
    let cat = ctx.catalog();
    for oid in &t.indexes {
        if let Some(ix) = cat.indexes.get(oid).filter(|ix| ix.method == "brin") {
            brin_summarize(t, ix, None, false, ctx)?;
        }
    }
    Ok(())
}

thread_local! {
    /// The running VACUUM's TRUNCATE option (None: not given).
    static VACUUM_TRUNCATE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// VACUUM's TRUNCATE option, for the tables it vacuums next.
pub fn set_vacuum_truncate(v: Option<bool>) {
    VACUUM_TRUNCATE.with(|c| c.set(v));
}

thread_local! {
    /// The running VACUUM's page skipping (`set_vacuum_skip`).
    static VACUUM_SKIP: std::cell::Cell<(heapsim::Skip, bool)> = const { std::cell::Cell::new((heapsim::Skip::AllVisible, false)) };
}

/// VACUUM's FREEZE (aggressive: only all-frozen pages are skipped) and
/// DISABLE_PAGE_SKIPPING options, for the tables it vacuums next.
pub fn set_vacuum_skip(freeze: bool, disable_page_skipping: bool) {
    let s = if disable_page_skipping {
        heapsim::Skip::None
    } else if freeze {
        heapsim::Skip::AllFrozen
    } else {
        heapsim::Skip::AllVisible
    };
    VACUUM_SKIP.with(|c| c.set((s, freeze)));
}

/// `set_vacuum_skip` for a relation an aggressive VACUUM processes (one its table ages made
/// aggressive: only all-frozen pages are skipped, nothing frozen as FREEZE would).
pub fn set_vacuum_skip_aggressive(freeze: bool, disable_page_skipping: bool, aggressive: bool) {
    set_vacuum_skip(freeze, disable_page_skipping);
    if aggressive && !disable_page_skipping {
        VACUUM_SKIP.with(|c| c.set((heapsim::Skip::AllFrozen, freeze)));
    }
}

/// vac_estimate_reltuples: a VACUUM that read `scanned` of `total` pages and found
/// `tuples` live tuples on them, given pg_class's relpages and reltuples before it.
fn estimate_reltuples(old: Option<&crate::catalog::RelStats>, total: u32, scanned: u32, tuples: f64) -> f64 {
    let (old_pages, old_tuples) = old.map_or((0, -1.0), |s| (s.pages.max(0) as u32, s.tuples));
    if scanned >= total {
        return tuples;
    }
    if old_pages == total && (scanned as f64) < total as f64 * 0.02 {
        return old_tuples;
    }
    if scanned <= 1 {
        return old_tuples;
    }
    if old_tuples < 0.0 || old_pages == 0 {
        return (tuples / scanned as f64 * total as f64 + 0.5).floor();
    }
    let density = old_tuples / old_pages as f64;
    (density * (total - scanned) as f64 + tuples + 0.5).floor()
}

/// The dead tuples the last VACUUM of `table` had to keep, still visible to someone
/// (pgstat_report_vacuum's dead tuples; 0 when the heap isn't modelled).
pub fn take_vacuum_kept(table: u32, db: &Database) -> i64 {
    db.relfiles.of(table).write().vacuum_kept.remove(&table).unwrap_or(0)
}

/// What VACUUM found and left.
pub struct Vacuumed {
    pub pages: i32,
    pub tuples: f64,
    pub allvisible: i32,
    /// Indexes it cleaned up: (oid, pages, tuples).
    pub indexes: Vec<(u32, i32, f64)>,
    /// What heap_vacuum_rel reports of the table, and of its TOAST table.
    pub report: VacuumReport,
    pub toast: Option<VacuumReport>,
}

/// heap_vacuum_rel's report of one heap (VACUUM VERBOSE's).
#[derive(Default)]
pub struct VacuumReport {
    /// (Its `dead` taken out.)
    pub heap: heapsim::VacuumResult,
    /// new_rel_tuples: the live tuples' estimate and the dead ones it kept.
    pub remain: f64,
    /// The indexes it bulk-deleted from or cleaned up (those with an
    /// IndexBulkDeleteResult), in oid order: (oid, pages, newly deleted, deleted, free).
    pub indexes: Vec<(u32, u32, u32, u32, u32)>,
}

thread_local! {
    /// The running VACUUM's INDEX_CLEANUP option (None: auto).
    static VACUUM_INDEX_CLEANUP: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// VACUUM's INDEX_CLEANUP option, for the tables it vacuums next.
pub fn set_vacuum_index_cleanup(v: Option<bool>) {
    VACUUM_INDEX_CLEANUP.with(|c| c.set(v));
}

/// What ginvacuumcleanup reports of `t`'s GIN indexes, from their models before VACUUM
/// cleans their pending lists up: (index, the list pages shiftList deletes, the free pages
/// after: those and the ones free before).
fn gin_cleanup_pages(t: &Table, ctx: &ExecCtx) -> Result<Vec<(u32, u32, u32)>> {
    if !t.indexes.iter().any(|ix| ctx.sess.db.models(t.oid).read().gin_built.contains_key(ix)) {
        return Ok(Vec::new());
    }
    let ta = Arc::new(t.clone());
    let indexes = super::derive::sized_indexes(&ta, ctx)?;
    let mut out = Vec::new();
    for bix in indexes.iter().filter(|b| b.index.method == "gin") {
        if let Some(g) = gin_model(&ta, bix, &indexes, ctx)? {
            out.push((bix.index.oid, g.pending_pages(), g.free_pages() + g.pending_pages()));
        }
    }
    Ok(out)
}

/// vacuum_get_cutoffs: OldestXmin (the horizon `v` gives), FreezeLimit, OldestMxact and
/// MultiXactCutoff, the freeze ages 0 for VACUUM FREEZE.
fn freeze_cutoffs(v: &Vis, freeze: bool, ctx: &ExecCtx) -> crate::txn::multixact::Cutoffs {
    use crate::txn::multixact::FIRST_MULTI;
    let s = ctx.sess.settings.borrow();
    let age = |n: &str, max: &str| if freeze { 0 } else { s.int(n).min(s.int(max) / 2).max(0) as u64 };
    let (xage, mage) = (age("vacuum_freeze_min_age", "autovacuum_freeze_max_age"), age("vacuum_multixact_freeze_min_age", "autovacuum_multixact_freeze_max_age"));
    let oldest_xmin = v.horizon;
    let xids = v.xids();
    let running = xids.oldest_running();
    let oldest_mxact = ctx.sess.db.multis.lock().oldest_needed((running < xids.next()).then_some(running));
    let multi_cutoff = match oldest_mxact.wrapping_sub(mage as u32) {
        c if c < FIRST_MULTI => FIRST_MULTI,
        c => c,
    };
    crate::txn::multixact::Cutoffs {
        oldest_xmin,
        freeze_limit: oldest_xmin.saturating_sub(xage).max(crate::txn::xids::FIRST_NORMAL_XID),
        oldest_mxact,
        multi_cutoff,
    }
}

/// The command option overrides the heap's (or TOAST heap's) storage
/// parameter, which in turn overrides the session setting.
fn vacuum_truncate(t: &Table, ctx: &ExecCtx, name: &str) -> bool {
    VACUUM_TRUNCATE.with(|c| c.get()).unwrap_or_else(|| match option(&t.options, name) {
        Some(v) => crate::types::text::parse_bool(&v).unwrap_or(true),
        None => ctx.sess.settings.borrow().bool("vacuum_truncate"),
    })
}

fn vacuum_cleanup(t: &Table, name: &str) -> Option<bool> {
    VACUUM_INDEX_CLEANUP.with(|c| c.get()).or_else(|| option(&t.options, name).and_then(|v| crate::types::text::parse_bool(&v).ok()))
}

/// An estimate cannot identify a partially empty tail. When no rows
/// remain, every page can go unless dead index entries still need it.
pub(crate) fn may_truncate_empty(t: &Table, ctx: &ExecCtx) -> bool {
    is_estimated(t.oid, &ctx.sess.db)
        && vacuum_truncate(t, ctx, "vacuum_truncate")
        && ((t.indexes.is_empty() && t.pkey_index.is_none()) || vacuum_cleanup(t, "vacuum_index_cleanup") != Some(false))
}

/// Under AccessExclusive, recheck that the empty scan is still current.
/// Without per-version xids in the estimate, keep the pages if an older
/// snapshot could still need them. Index files keep their own sizes.
pub(crate) fn truncate_empty(t: &Table, ctx: &ExecCtx) -> Option<VacuumReport> {
    let db = &ctx.sess.db;
    let xids = db.xids();
    let next = xids.next();
    let own = ctx.txn.borrow().xid_if_assigned();
    let start = index_prefix(t.oid, 0);
    let required = own.filter(|x| *x + 1 == next).unwrap_or(next);
    if xids.horizon() < required
        || db.store.changed_since(&start, &prefix_end(&start), ctx.txn.borrow().snapshot_ts())
    {
        return None;
    }
    let mut rf = db.models(t.oid).write();
    let e = rf.estimated.get_mut(&t.oid)?;
    let mut report = VacuumReport::default();
    report.heap.rel_pages = e.pages;
    report.heap.scanned = e.pages;
    *e = EstHeap { limit: max_limit(), order: EstOrder::InOrder, vm: Some(Arc::default()), ..Default::default() };
    db.relfiles.pages.write().forget(t.oid);
    full_next(db, &mut rf, t.oid);
    Some(report)
}

/// Lazy VACUUM of a table (and of its TOAST table).
pub fn vacuum(t: &Table, ctx: &ExecCtx) -> Result<Option<Vacuumed>> {
    let gin = gin_cleanup_pages(t, ctx)?;
    gin_vacuumed(t, ctx)?;
    brin_vacuumed(t, ctx)?;
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    if !ensure(t, &indexes, ctx)? {
        let (skip, freeze) = VACUUM_SKIP.with(|c| c.get());
        estlocks::vacuumed(t, freeze, skip != heapsim::Skip::AllVisible, ctx)?;
        // (The dead versions it removes from the pages updates changed.)
        let horizon = ctx.sess.db.xids().horizon();
        if let Some(e) = ctx.sess.db.models(t.oid).write().estimated.get_mut(&t.oid) {
            let pending = ctx.sess.db.relfiles.pages.write().vacuumed(t.oid, horizon, ctx.sess.db.xids());
            e.prune_pages = pending.len();
            e.vm = Some(pending.into());
            ctx.sess.db.relfiles.note_vm(t.oid);
            e.search_fsm = true;
            e.fsm_target = None;
        }
        return Ok(None);
    }
    let db = &ctx.sess.db;
    let xids = db.xids();
    let mut rf = db.models(t.oid).write();
    let RelFiles { heaps, btrees, vacuum_kept, gist_logs, .. } = &mut *rf;
    let Some(heap) = heaps.get_mut(&t.oid) else {
        return Ok(None);
    };
    let v = vis_for(xids, t.oid, ctx);
    let (skip, freeze) = VACUUM_SKIP.with(|c| c.get());
    let main_cleanup = vacuum_cleanup(t, "vacuum_index_cleanup");
    let cut = freeze_cutoffs(&v, freeze, ctx);
    let mut frz = |x: crate::txn::multixact::Xmax| match ctx.txn.try_borrow_mut() {
        Ok(mut txn) => crate::txn::multixact::freeze_xmax(x, &cut, &mut MxEnv { v: &v, txn: &mut txn }),
        Err(_) => crate::txn::multixact::Frozen { xmax: x, required: false },
    };
    let mut res = heap.vacuum_frz(&v, indexes.len(), main_cleanup, vacuum_truncate(t, ctx, "vacuum_truncate"), skip, freeze, &mut frz);
    // (The versions whose xmax freezing changed: their kept records follow.)
    for &(at, x) in &res.xmax_changed {
        if let Some(k) = heap.key_at(at) {
            let rec = (x.raw != 0).then(|| crate::txn::multixact::encode_xmax(x));
            ctx.txn.borrow_mut().put_state(crate::txn::multixact::xmax_key(t.oid, k, at), rec)?;
        }
    }
    // NewRelminMxid: OldestMxact, held back by the multis left in an xmax.
    res.min_multi = Some(match res.min_multi {
        Some(m) if crate::txn::multixact::precedes(m, cut.oldest_mxact) => m,
        _ => cut.oldest_mxact,
    });
    let cat = ctx.catalog();
    let live = estimate_reltuples(cat.relstats.get(&t.oid), res.rel_pages, res.scanned, res.live);
    vacuum_kept.insert(t.oid, res.recently_dead as i64);
    for bix in &indexes {
        if let Some(l) = gist_logs.get_mut(&bix.index.oid) {
            Arc::make_mut(l).vacuum(&res.dead);
        }
    }
    let mut out = Vacuumed {
        pages: res.pages as i32,
        tuples: live,
        allvisible: res.all_visible as i32,
        indexes: Vec::new(),
        report: VacuumReport::default(),
        toast: None,
    };
    let line = |oid: u32, s: crate::catalog::btsim::BtVacuumed| (oid, s.pages, s.newly_deleted, s.deleted, s.free);
    // (A deleted btree page's safexid: ReadNextFullTransactionId when it went.)
    let next_xid = xids.next();
    let removable = |x: u64| v.removable(x);
    if main_cleanup == Some(false) {
        // (INDEX_CLEANUP off: neither bulk delete nor cleanup.)
    } else if res.dead.is_empty() {
        // btvacuumcleanup's scan, for an index with deleted pages waiting.
        for bix in &indexes {
            if let Some(bt) = btrees.get_mut(&bix.index.oid)
                && bt.needs_cleanup()
            {
                let s = bt.vacuum_scan(None, &removable, next_xid);
                out.report.indexes.push(line(bix.index.oid, s));
            }
        }
    } else {
        let dead = crate::catalog::btsim::DeadTids::new(&res.dead);
        for bix in &indexes {
            if let Some(bt) = btrees.get_mut(&bix.index.oid) {
                let s = bt.vacuum_scan(Some(&dead), &removable, next_xid);
                out.report.indexes.push(line(bix.index.oid, s));
                // (btbulkdelete's count of what is left; clamped to the heap's surviving
                // tuples when VACUUM read every page: btvacuumcleanup.)
                let mut tuples = bt.tuples as f64;
                if res.scanned >= res.rel_pages {
                    tuples = tuples.min(live.max(0.0) + res.recently_dead as f64);
                }
                out.indexes
                    .push((bix.index.oid, bt.nblocks() as i32, tuples));
            }
        }
    }
    let bulk_deleted = !res.dead.is_empty();
    res.dead = Vec::new();
    let remain = live.max(0.0) + res.recently_dead as f64;
    out.report.heap = res;
    out.report.remain = remain;
    if t.toast != 0
        && let Some(th) = heaps.get_mut(&t.toast)
    {
        let toast_cleanup = vacuum_cleanup(t, "toast.vacuum_index_cleanup");
        let mut r = th.vacuum_with(&v, 1, toast_cleanup, vacuum_truncate(t, ctx, "toast.vacuum_truncate"), skip, freeze);
        // (No row of a TOAST table is locked: its NewRelminMxid is OldestMxact.)
        r.min_multi = Some(cut.oldest_mxact);
        let mut report = VacuumReport::default();
        if let Some(bt) = btrees.get_mut(&(t.toast + 1))
            && toast_cleanup != Some(false)
        {
            if !r.dead.is_empty() {
                let dead = crate::catalog::btsim::DeadTids::new(&r.dead);
                report.indexes.push(line(t.toast + 1, bt.vacuum_scan(Some(&dead), &removable, next_xid)));
            } else if bt.needs_cleanup() {
                report.indexes.push(line(t.toast + 1, bt.vacuum_scan(None, &removable, next_xid)));
            }
        }
        r.dead = Vec::new();
        let toast_live = estimate_reltuples(cat.relstats.get(&t.toast), r.rel_pages, r.scanned, r.live);
        report.remain = toast_live.max(0.0) + r.recently_dead as f64;
        report.heap = r;
        out.toast = Some(report);
    }
    drop(rf);
    // gistvacuumcleanup: the GiST indexes' pages (their models replay this VACUUM).
    let ta = Arc::new(t.clone());
    for bix in indexes.iter().filter(|b| b.index.method == "gist") {
        if let Some(n) = gist_index_pages(&ta, bix, &indexes, ctx)? {
            out.indexes.push((bix.index.oid, n as i32, live));
        }
    }
    // The other access methods' reports: GiST, SP-GiST, GIN and BRIN clean up (and report)
    // every time, hash only after a bulk delete. GIN's deleted pages are its pending list's
    // (posting tree pages its bulk delete empties aren't modelled); the others' aren't.
    if main_cleanup != Some(false) {
        for bix in &indexes {
            let reports = match bix.index.method.as_str() {
                "gist" | "spgist" | "gin" | "brin" => true,
                "hash" => bulk_deleted && !out.report.heap.bypassed,
                _ => false,
            };
            if reports {
                let pages = match out.indexes.iter().find(|i| i.0 == bix.index.oid) {
                    Some(i) => i.1.max(0) as u32,
                    None => fork_blocks(bix.index.oid, Fork::Main, ctx)?.unwrap_or(0) as u32,
                };
                let (deleted, free) =
                    gin.iter().find(|g| g.0 == bix.index.oid).map_or((0, 0), |g| (g.1, g.2));
                out.report.indexes.push((bix.index.oid, pages, 0, deleted, free));
            }
        }
    }
    out.report.indexes.sort_by_key(|i| i.0);
    Ok(Some(out))
}

/// The table's size in pages and its all-visible pages, as ANALYZE (or CREATE INDEX)
/// counts them, with its btree indexes' sizes.
pub fn measured(t: &Table, ctx: &ExecCtx) -> Result<Option<(i32, i32, HashMap<u32, i32>)>> {
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    if !ensure(t, &indexes, ctx)? {
        return Ok(None);
    }
    let rf = ctx.sess.db.models(t.oid).read();
    let Some(heap) = rf.heaps.get(&t.oid) else {
        return Ok(None);
    };
    let ix = indexes
        .iter()
        .filter_map(|b| {
            rf.btrees
                .get(&b.index.oid)
                .map(|bt| (b.index.oid, bt.nblocks() as i32))
        })
        .collect();
    Ok(Some((
        heap.nblocks() as i32,
        heap.all_visible_pages() as i32,
        ix,
    )))
}

/// A btree index's root level, if modelled.
pub fn btree_height(table: u32, index: u32, db: &Database) -> Option<u32> {
    db.models(table).read().btrees.get(&index).map(Btree::height)
}

/// A btree index's root level for the planner (_bt_getrootheight): the model's, else, for an
/// index too big to model, the levels a sorted build stacks over its `pages` (inner pages
/// 70% full of downlinks to keys `key_width` bytes wide: TPC-H's lineitem_pkey has 2).
pub fn btree_level(table: u32, index: u32, pages: f64, key_width: u32, db: &Database) -> u32 {
    {
        let rf = db.relfiles.of(table).read();
        if let Some(bt) = rf.btrees.get(&index) {
            return bt.height();
        }
        // (A kept table not laid out yet: its record's, as its pages were read: `main_blocks_known`.)
        if let Some(b) = kept::sizes_read(&rf, table).and_then(|s| s.btrees.iter().find(|b| b.0 == index)) {
            return b.2;
        }
    }
    let downlink = (8 + key_width as usize).div_ceil(8) * 8 + heapsim::ITEM_ID;
    let fanout = ((heapsim::BLCKSZ - 24 - 16) * 70 / 100 / downlink).max(2) as f64;
    // (The metapage isn't in the tree.)
    let mut level = (pages - 1.0).max(1.0);
    let mut h = 0;
    while level > 1.0 {
        level = (level / fanout).ceil();
        h += 1;
    }
    h
}

/// The leaf pages of btree `index` an index scan over these entry ranges (with the
/// index's key prefix) reads; None when the index isn't modelled.
pub fn btree_leaf_pages(
    table: u32,
    index: u32,
    prefix: &[u8],
    ranges: &[(Vec<u8>, Vec<u8>)],
    db: &Database,
) -> Option<Vec<u32>> {
    let rf = db.models(table).read();
    let bt = rf.btrees.get(&index)?;
    let mut out: Vec<u32> = Vec::new();
    for (lo, hi) in ranges {
        for p in bt.leaf_pages(lo.strip_prefix(prefix), hi.strip_prefix(prefix)) {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    Some(out)
}

/// `f` over the size model of btree `index` of `table` (a skip scan's "Index Searches",
/// `skipcount`), under the models' read lock. None when the index isn't modelled.
pub fn with_btree<R>(table: u32, index: u32, db: &Database, f: impl FnOnce(&crate::catalog::btsim::Btree) -> R) -> Option<R> {
    let rf = db.models(table).read();
    rf.btrees.get(&index).map(f)
}

/// The index pages a row's new entries go to: (index, leaf page; None when the index
/// isn't modelled as pages, a non-btree one; and how many pages a GiST or GIN index has, which
/// is known by its pages alone: `Ssi::write`).
pub fn entry_pages(
    t: &Table,
    indexes: &[BoundIndex],
    row: &[Value],
    ctx: &ExecCtx,
) -> Result<Vec<crate::txn::ssi::IndexPage>> {
    let mut out: Vec<crate::txn::ssi::IndexPage> = Vec::new();
    let modelled = ensure(t, indexes, ctx)?;
    let es = entries(t, indexes, row, ctx)?;
    let table = Arc::new(t.clone());
    for bix in indexes {
        if bix.index.id == 0 {
            continue;
        }
        let page = match bix.index.method.as_str() {
            "gin" if modelled => {
                // (A row's keys: one page each.)
                let pages = match index_values(bix, row, ctx)? {
                    Some(v) => gin_ssi_pages(&table, bix, indexes, &v, true, ctx)?,
                    None => None,
                };
                match pages {
                    Some((ps, size)) if !ps.is_empty() => {
                        out.extend(ps.into_iter().map(|p| (bix.index.oid, Some(p), size)));
                        continue;
                    }
                    _ => None,
                }
            }
            "gist" if modelled => match index_values(bix, row, ctx)? {
                Some(v) => {
                    if let Some((ps, size)) = gist_insert_pages(&table, bix, indexes, &v, ctx)? {
                        out.extend(ps.into_iter().map(|p| (bix.index.oid, Some(p), size)));
                        continue;
                    }
                    None
                }
                None => None,
            },
            "hash" if modelled => match index_values(bix, row, ctx)? {
                Some(v) if v.len() == 1 && !v[0].is_null() => {
                    hash_bucket(&table, bix, indexes, &v[0], ctx)?
                }
                _ => None,
            },
            _ => {
                let rf = ctx.sess.db.models(t.oid).read();
                es.iter()
                    .find(|(ix, _)| *ix == bix.index.oid)
                    .filter(|_| modelled)
                    .and_then(|(ix, k)| rf.btrees.get(ix).and_then(|bt| bt.leaf_for(k).or(Some(0))))
            }
        };
        out.push((bix.index.oid, page, 0));
    }
    Ok(out)
}

/// A btree index's size in pages, if modelled.
/// Where modelled btree `index` has the entries for heap TIDs `want` (`Btree::places`).
pub fn btree_places(
    table: u32,
    index: u32,
    want: &std::collections::HashSet<Tid>,
    db: &Database,
) -> Option<std::collections::HashMap<Tid, (u32, u32)>> {
    Some(db.models(table).read().btrees.get(&index)?.places(want))
}

/// Modelled btree `index`'s index tuples with key attributes `key` (`Btree::postings`).
pub fn btree_postings(table: u32, index: u32, key: &[u8], db: &Database) -> Option<Vec<Vec<Tid>>> {
    Some(db.models(table).read().btrees.get(&index)?.postings(key))
}

/// About the bytes the database's size models hold (heaps and btrees; for the memory
/// budget). Walks every model's pages: call it now and then, not per statement.
pub fn model_bytes(db: &Database) -> usize {
    db.relfiles
        .all()
        .map(|s| {
            let rf = s.read();
            rf.heaps.values().map(Heap::bytes).sum::<usize>()
                + rf.btrees.values().map(Btree::bytes).sum::<usize>()
                + rf.estimated.values().map(|e| e.moved.capacity() * 20 + e.runs.len() * 40).sum::<usize>()
        })
        .sum()
}

pub fn btree_blocks(table: u32, index: u32, db: &Database) -> Option<u32> {
    let rf = db.relfiles.of(table).read();
    rf.btrees.get(&index).map(Btree::nblocks).or_else(|| {
        kept::sizes_read(&rf, table).and_then(|s| s.btrees.iter().find(|b| b.0 == index).map(|b| b.1))
    })
}

/// Where each row (by data key) is in the table's heap, and whether the visibility map
/// marks its page all-visible (None: the heap isn't modelled).
pub fn row_locations(
    t: &Table,
    keys: &[Vec<u8>],
    ctx: &ExecCtx,
) -> Option<Vec<Option<(Tid, bool)>>> {
    heap_blocks(t, ctx).ok().flatten()?;
    let xids = ctx.sess.db.xids();
    let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let txn = ctx.txn.borrow();
    let mine = |x: u64| txn.is_current_xid(x);
    let rf = ctx.sess.db.models(t.oid).read();
    let h = rf.heaps.get(&t.oid)?;
    // (A version whose insert aborted leads back to the one it replaced.)
    Some(
        keys.iter()
            .map(|k| h.locate_for(k, &v, &mine).map(|tid| (tid, h.page_all_visible(tid.0))))
            .collect(),
    )
}

/// What get_actual_variable_endpoint's index scan does in the models (`end_probe`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EndProbe {
    /// Index tuples read (idx_tup_read): those not LP_DEAD from the end up to where it stops.
    pub read: u64,
    /// It stopped at a tuple visible to SnapshotNonVacuumable (anything not dead to everyone).
    pub found: bool,
    /// That tuple's page isn't all-visible: a heap fetch (idx_tup_fetch).
    pub fetched: bool,
    /// More than VISITED_PAGES_LIMIT heap pages held only dead tuples: it gave up, and the
    /// planner keeps the histogram's end.
    pub gave_up: bool,
}

/// get_actual_variable_endpoint's walk of btree `index` of table `t` over model keys
/// [lo, hi) (None: unbounded), from the end with `rev`, in the heap's and the btree's
/// models: each index tuple not LP_DEAD is read; a page all-visible ends it with no heap
/// fetch; else the tuple's HOT chain is fetched, and ends it unless dead to everyone. The
/// dead ones' heap pages are counted, and past VISITED_PAGES_LIMIT (100) it gives up. As
/// any index scan, it marks LP_DEAD the entries whose every TID it found dead
/// (kill_prior_tuple, `_bt_killitems`): each is noted as the next TID is read, so not the
/// last one read when it gives up (not with `mark` false: a planner re-deriving a plan's
/// estimates, PostgreSQL's having probed once). None: not modelled.
pub fn end_probe(t: &Table, index: u32, lo: Option<&[u8]>, hi: Option<&[u8]>, rev: bool, mark: bool, ctx: &ExecCtx) -> Option<EndProbe> {
    const VISITED_PAGES_LIMIT: u32 = 100;
    if is_estimated(t.oid, &ctx.sess.db) {
        return None;
    }
    heap_blocks(t, ctx).ok().flatten()?;
    let db = &ctx.sess.db;
    let xids = db.xids();
    let v = vis_of(xids, t, ctx);
    let walk = |heap: &Heap, bt: &Btree| -> (EndProbe, Vec<(u32, usize)>) {
        let mut p = EndProbe::default();
        let mut marks: Vec<(u32, usize)> = Vec::new();
        let (mut visited, mut last) = (0u32, None);
        bt.end_walk(lo, hi, rev, &mut |blk, i, tid, entry_last| {
            p.read += 1;
            let dead = !heap.page_all_visible(tid.0) && heap.chain_dead(tid, &v);
            if !dead {
                p.found = true;
                p.fetched = !heap.page_all_visible(tid.0);
                return true;
            }
            if last != Some(tid.0) {
                visited += 1;
                last = Some(tid.0);
            }
            if visited > VISITED_PAGES_LIMIT {
                p.gave_up = true;
                return true;
            }
            // (Every TID of the entry read so far was dead: a live one ended the walk.)
            if entry_last {
                marks.push((blk, i));
            }
            false
        });
        (p, marks)
    };
    let (p, marks) = {
        let rf = db.models(t.oid).read();
        walk(rf.heaps.get(&t.oid)?, rf.btrees.get(&index)?)
    };
    // (Marked again under the write lock: the entries may have moved meanwhile; the counts
    // are the first walk's. While someone holds it, nothing is marked, as _bt_killitems
    // marks only what it can.)
    if mark
        && !marks.is_empty()
        && let Some(mut rf) = db.models(t.oid).try_write()
    {
        let rf = &mut *rf;
        if let (Some(heap), Some(bt)) = (rf.heaps.get(&t.oid), rf.btrees.get(&index)) {
            let (_, marks) = walk(heap, bt);
            if let Some(bt) = rf.btrees.get_mut(&index) {
                bt.set_dead(&marks);
            }
        }
    }
    Some(p)
}

/// The heap TIDs of stored rows (data key, bytes) as a scan reads them: the TID each
/// version was written at (what its ctid shows), else (a row stored before its heap was
/// laid out afresh) where the model has it. None when the table's heap isn't modelled.
pub fn row_tids(t: &Table, rows: &[(Vec<u8>, bytes::Bytes)], ctx: &ExecCtx) -> Option<Vec<Option<Tid>>> {
    row_tids_of(t, rows.iter().map(|(k, b)| (&k[..], &b[..])), ctx)
}

/// `row_tids` of rows held otherwise.
pub(super) fn row_tids_of<'a>(t: &Table, rows: impl Iterator<Item = (&'a [u8], &'a [u8])> + Clone, ctx: &ExecCtx) -> Option<Vec<Option<Tid>>> {
    heap_blocks(t, ctx).ok().flatten()?;
    let mut out: Vec<Option<Tid>> = rows
        .clone()
        .map(|(_, b)| super::scan::stored_tid(b))
        .collect();
    let rf = ctx.sess.db.models(t.oid).read();
    let h = rf.heaps.get(&t.oid)?;
    if h.unstamped || out.iter().any(Option::is_none) {
        let xids = ctx.sess.db.xids();
        let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
        for (o, (k, _)) in out.iter_mut().zip(rows) {
            if o.is_none() || h.unstamped {
                *o = h.locate(k, &v);
            }
        }
    }
    Some(out)
}

/// The rows of the table's modelled heap that inserts alone put out of key order (a COPY's
/// rows in an earlier page's free space; `Heap::inserted_in_heap_order`): those outside the
/// longest run whose keys rise in heap order, each with its place in heap order and the key
/// of the run row after it there (None: after them all). None: the model can't name them
/// (rows updated or deleted, or not modelled), or they are more than `most`.
pub fn displaced_inserts(t: &Table, most: usize, ctx: &ExecCtx) -> Option<Arc<heapsim::Displaced>> {
    use super::heaporder::{displaced_within, is_set};
    heap_blocks(t, ctx).ok().flatten()?;
    let rf = ctx.sess.db.models(t.oid).read();
    let h = rf.heaps.get(&t.oid)?;
    // (The answer for the heap as it is, from the scan before: `Heap::displaced_kept`.)
    if let Some(kept) = h.displaced_kept(most) {
        return kept;
    }
    fn collect<K: Ord + Copy>(keys: &[K], most: usize, key: impl Fn(K) -> Vec<u8>) -> Option<Arc<heapsim::Displaced>> {
        let (bits, _) = displaced_within(keys, most)?;
        let mut out = Vec::new();
        // (Walked backward: the run row after each.)
        let mut next = None;
        for (i, &k) in keys.iter().enumerate().rev() {
            if is_set(&bits, i) {
                out.push((key(k), i as u64, next.map(&key)));
            } else {
                next = Some(k);
            }
        }
        out.reverse();
        Some(Arc::new(out))
    }
    let out = h.inserted_for_scan().map(|keys| match keys {
        heapsim::Inserted::Ascending(rows, map) => collect(&rows, most, |r| map.copy_key(r).expect("checked row")),
        heapsim::Inserted::Other(keys) => collect(&keys, most, <[u8]>::to_vec),
    });
    match out {
        Some(None) => {
            h.keep_displaced_over(most);
            None
        }
        out => {
            let out = out.flatten();
            h.keep_displaced(out.clone());
            out
        }
    }
}

/// The rows' locations as a bitmap heap scan reads them: their HOT chains' roots (what
/// the indexes point to).
pub fn row_roots(t: &Table, keys: &[Vec<u8>], ctx: &ExecCtx) -> Option<Vec<Option<Tid>>> {
    heap_blocks(t, ctx).ok().flatten()?;
    let xids = ctx.sess.db.xids();
    let v = Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let txn = ctx.txn.borrow();
    let mine = |x: u64| txn.is_current_xid(x);
    let rf = ctx.sess.db.models(t.oid).read();
    let h = rf.heaps.get(&t.oid)?;
    Some(keys.iter().map(|k| h.locate_for(k, &v, &mine).map(|tid| h.hot_root(tid))).collect())
}

/// The rows whose latest versions the heap model has at `tids` (ascending, each once; a
/// TID scan's): (TID, key), in that order (`Heap::keys_at`). None: the heap isn't modelled,
/// or is laid out afresh (`unstamped`: its places aren't the TIDs rows show).
pub fn tid_row_keys(t: &Table, tids: &[Tid], ctx: &ExecCtx) -> Option<Vec<(Tid, Vec<u8>)>> {
    heap_blocks(t, ctx).ok().flatten()?;
    let rf = ctx.sess.db.models(t.oid).read();
    let h = rf.heaps.get(&t.oid).filter(|h| !h.unstamped)?;
    Some(h.keys_at(tids))
}

/// Whether the table's heap is modelled page by page (`row_tids` places its rows),
/// deciding it on first use.
/// `heap_modelled` for a path that only decides by it (a parallel scan's, a lookup worker's,
/// which go serial for a modelled heap) without waiting for a kept table's layout: one
/// planned from its record's sizes (all-visible, nothing prunable: reads change nothing in
/// its models) counts as modelled before it is laid out. The first statement after a
/// restart waited for its table's layout here (a lifted 1M-row table: 0.2 s).
pub fn heap_modelled_or_kept(t: &Table, ctx: &ExecCtx) -> bool {
    kept::sizes_read(&ctx.sess.db.relfiles.of(t.oid).read(), t.oid).is_some() || heap_modelled(t, ctx)
}

pub fn heap_modelled(t: &Table, ctx: &ExecCtx) -> bool {
    matches!(heap_blocks(t, ctx), Ok(Some(_))) && ctx.sess.db.models(t.oid).read().heaps.contains_key(&t.oid)
}

/// Whether the table's modelled heap was laid out afresh (`Heap::unstamped`): its rows'
/// places are the model's, not the TIDs they were stored with.
pub fn heap_unstamped(t: &Table, ctx: &ExecCtx) -> bool {
    ctx.sess.db.models(t.oid).read().heaps.get(&t.oid).is_none_or(|h| h.unstamped)
}

/// Whether the table's modelled heap has its rows in key order (`Heap::in_key_order`): a
/// scan in storage order reads them in heap order.
pub fn heap_in_key_order(t: &Table, ctx: &ExecCtx) -> bool {
    ctx.sess.db.models(t.oid).read().heaps.get(&t.oid).is_some_and(Heap::in_key_order)
}

/// Whether a sequential scan of the table's modelled heap may read it in parallel chunks:
/// its rows are stored in heap order (`Heap::in_key_order`) and no page has a prunable xid,
/// so pruning each page as the scan reaches it would prune nothing (a page this statement
/// makes prunable isn't prunable before it ends, nor one a transaction that ends meanwhile
/// does, which this scan's snapshot may still see). A scan that doesn't read its rows'
/// TIDs (`tids_read` false: no system columns) needs only the keys in heap order: a heap
/// laid out afresh at a restart (`unstamped`, its TIDs the model's, not the stored ones)
/// still reads in storage order.
pub fn heap_scan_splits(t: &Table, tids_read: bool, ctx: &ExecCtx) -> bool {
    ctx.sess.db.models(t.oid).read().heaps.get(&t.oid).is_some_and(|h| {
        (if tids_read { h.in_key_order() } else { h.keys_in_heap_order() }) && !h.any_prunable()
    })
}

/// Can an ordered group scan take bitmap rows in physical tuple order?
pub(super) fn bitmap_groups_in_heap_order(t: &Table, ctx: &ExecCtx) -> bool {
    ctx.sess.db.models(t.oid).read().heaps.get(&t.oid).is_some_and(Heap::bitmap_groups_in_heap_order)
}

/// Whether no page of the table's modelled heap has a prunable xid: a scan reaching its
/// pages prunes nothing (`heap_scan_splits`).
pub fn heap_unprunable(t: &Table, ctx: &ExecCtx) -> bool {
    ctx.sess.db.models(t.oid).read().heaps.get(&t.oid).is_some_and(|h| !h.any_prunable())
}

/// VACUUM skips unused bulk extension pages and pages that still
/// have versions an older snapshot might need.
pub fn estimated_not_visible(t: u32, db: &Database) -> u32 {
    db.relfiles.of(t).read().estimated.get(&t).map_or(0, |e| {
        e.fresh.saturating_add(e.vm.as_ref().map_or(0, |pages| pages.len() as u32))
    })
}

/// The heap-order rank of a row of table `t` (too big to model) as a scan in heap order reads
/// it (`EstHeap::rank`; `last`: its state across the scan's rows): its stored TID, else the
/// estimate's. None: it can't be placed.
pub fn estimated_rank(t: &Table, key: &[u8], bytes: &[u8], last: &mut Option<Tid>, db: &Database) -> Option<u64> {
    if let Some(tid) = super::scan::stored_tid(bytes) {
        *last = None;
        return Some(super::heaporder::tid_rank(tid));
    }
    let rf = db.relfiles.of(t.oid).read();
    rf.estimated.get(&t.oid).and_then(|e| e.rank(key, last, t.has_rowid())).map(super::heaporder::tid_rank)
}

/// The rows `estimated_ranks` ranks under one hold of the files' lock: a commit that wrote
/// an estimated table takes that lock for writing inside the commit lock (`estkeep::take`),
/// and waits out a hold with every other commit behind it. 256 rows are about 25 µs.
const RANKS_HOLD: usize = 256;

/// `estimated_rank` of each of `batch`'s rows (read already: in storage order), appended to
/// `out`: the table's estimate found and its lock taken once for `RANKS_HOLD` rows, and each
/// row's run looked for from the row before's (`EstHeap::rank_on`; from the start again
/// after each hold, the estimate being another's to change between two). `estimated_rank` a
/// row cost a pass over 100,000 rows 615 instructions each. False at the first row that
/// can't be placed, nothing appended for it or after it.
///
/// (Nothing under the lock reads but the batch's own bytes: a second read of the same
/// files' lock from inside the hold would wait for ever behind a writer waiting on the
/// first.)
pub fn estimated_ranks(t: &Table, batch: &crate::storage::batch::RowBatch, last: &mut Option<Tid>, db: &Database, out: &mut Vec<u64>) -> bool {
    let mut at = 0;
    while at < batch.len() {
        let rf = db.relfiles.of(t.oid).read();
        let est = rf.estimated.get(&t.oid);
        let mut run = usize::MAX;
        let end = (at + RANKS_HOLD).min(batch.len());
        for i in at..end {
            let (key, bytes) = batch.get(i);
            if let Some(tid) = super::scan::stored_tid(bytes) {
                *last = None;
                out.push(super::heaporder::tid_rank(tid));
                continue;
            }
            let Some(tid) = est.and_then(|e| e.rank_on(key, last, &mut run, t.has_rowid())) else {
                return false;
            };
            out.push(super::heaporder::tid_rank(tid));
        }
        at = end;
    }
    true
}

/// Whether the rows of table `t`, too big to model, are stored in its heap order
/// (`EstOrder`), with the versions placed so far (`estimated_order_found`'s check); None: it
/// is modelled.
pub fn estimated_order(t: &Table, ctx: &ExecCtx) -> Option<(EstOrder, u64)> {
    if !is_estimated(t.oid, &ctx.sess.db) {
        return None;
    }
    ctx.sess.db.relfiles.of(t.oid).read().estimated.get(&t.oid).map(|e| (e.order, e.writes))
}

/// The pages of table `t`'s heap by its estimate (too big to model; None: it isn't).
pub fn estimated_pages(t: &Table, ctx: &ExecCtx) -> Option<u32> {
    if !is_estimated(t.oid, &ctx.sess.db) {
        return None;
    }
    ctx.sess.db.relfiles.of(t.oid).read().estimated.get(&t.oid).map(|e| e.pages)
}

/// A scan in heap order of table `t` (too big to model), begun after `writes` versions were
/// placed, found its rows in it as stored (`EstOrder::InOrder`), or one without its TID
/// (`EstOrder::Unplaced`): kept unless a version was placed since.
pub fn estimated_order_found(t: &Table, order: EstOrder, writes: u64, db: &Database) {
    if let Some(e) = db.relfiles.of(t.oid).write().estimated.get_mut(&t.oid)
        && e.order == EstOrder::Placed
        && e.writes == writes
    {
        e.order = order;
        estkeep::touched(db, t.oid, e);
    }
}

/// Whether `t`'s heap and every btree index of it are modelled already: what `ensure` finds
/// without binding the indexes (which every estimate of a scan of the table would; the other
/// access methods have no model to make).
fn modelled(rf: &RelFiles, cat: &Catalog, t: &Table) -> bool {
    let index_done = |oid: &u32| {
        cat.indexes.get(oid).is_none_or(|i| i.method != "btree") || rf.btrees.contains_key(oid)
    };
    !rf.untracked.contains(&t.oid)
        && rf.heaps.contains_key(&t.oid)
        && t.indexes.iter().all(index_done)
        && t.pkey_index.as_ref().is_none_or(index_done)
}

/// `heap_blocks` for the planner (estimate_rel_size's RelationGetNumberOfBlocks): a kept
/// table's pages as its record has them while its models aren't laid out yet (`kept::sizes`),
/// so planning doesn't wait for the layout. (Readers that need the model itself, its rows'
/// places or pruning, still lay it out or wait for it: `heap_blocks`.)
pub fn planned_heap_blocks(t: &Table, ctx: &ExecCtx) -> Result<Option<u32>> {
    if let Some(n) = main_blocks_known(t.oid, &ctx.catalog(), &ctx.sess.db) {
        return Ok(Some(n as u32));
    }
    heap_blocks(t, ctx)
}

/// The table's current size in pages (None: not modelled).
pub fn heap_blocks(t: &Table, ctx: &ExecCtx) -> Result<Option<u32>> {
    if let Some(n) = heap_blocks_known(t, &ctx.catalog(), &ctx.sess.db) {
        return Ok(n);
    }
    heap_blocks_ensured(t, ctx)
}

/// An index build needs the heap's pages before it evaluates the index's expressions.
/// Ensure only the heap here: modelling a missing index would evaluate those expressions
/// before the build's scan and its progress report.
pub fn heap_blocks_for_build(t: &Table, ctx: &ExecCtx) -> Result<Option<u32>> {
    let modelled = ensure(t, &[], ctx)?;
    let rf = ctx.sess.db.models(t.oid).read();
    Ok(if modelled {
        rf.heaps.get(&t.oid).map(Heap::nblocks)
    } else {
        rf.estimated.get(&t.oid).map(|e| e.pages)
    })
}

/// `heap_blocks` when it answers without binding the table's indexes: a table too big to
/// model has its estimate, a modelled one its heap.
pub fn heap_blocks_known(t: &Table, cat: &Catalog, db: &Database) -> Option<Option<u32>> {
    let rf = db.relfiles.of(t.oid).read();
    if rf.untracked.contains(&t.oid) {
        Some(rf.estimated.get(&t.oid).map(|e| e.pages))
    } else if modelled(&rf, cat, t) {
        rf.heaps.get(&t.oid).map(|h| Some(h.nblocks()))
    } else {
        None
    }
}

fn heap_blocks_ensured(t: &Table, ctx: &ExecCtx) -> Result<Option<u32>> {
    let indexes = super::derive::sized_indexes(&Arc::new(t.clone()), ctx)?;
    if !ensure(t, &indexes, ctx)? {
        return Ok(ctx.sess.db.models(t.oid).read().estimated.get(&t.oid).map(|e| e.pages));
    }
    Ok(ctx
        .sess
        .db
        .relfiles
        .of(t.oid).read()
        .heaps
        .get(&t.oid)
        .map(Heap::nblocks))
}

// ── COPY ──

/// A COPY FROM into `t` in progress (or an INSERT … SELECT: `deferred_inserts`): rows go in
/// through a bulk insert state, buffered into multi-inserts when `multi`, those past the
/// statement's first `DEFER_AFTER` modelled when it ends (`Defer`). Dropping it before
/// `finish` (the command failed) models the rows waiting, as they went in, and discards the
/// multi-insert buffer.
pub struct CopyLoad {
    db: Arc<Database>,
    key: (u32, u64),
    toast: u32,
    /// The rows are held until their batch is placed (`Txn::hold_rows`): stored once, with
    /// their TIDs, as each batch goes in; none wait for the statement's end.
    held: std::cell::Cell<bool>,
    /// Storing held rows failed: the load's error.
    failed: std::cell::RefCell<Option<crate::error::Error>>,
    /// The statement fails as its buffer is flushed (`flush_failed`): its rows are modelled,
    /// not stored or stamped.
    failing: std::cell::Cell<bool>,
    /// A held load's btree entries past its first `DEFER_AFTER` rows', per index in their
    /// order (`Waiting`): the heap's model places each batch's rows as they are stored, the
    /// btrees' take the entries when the statement ends (`place_waiting`), as `Defer`'s rows
    /// wait, or the estimates do when the table goes past the model's size (`model`), after
    /// the shapes the first rows gave the models. Nothing reads a held load's indexes before
    /// it ends; each btree gets its entries in the same order.
    waiting: std::cell::RefCell<Vec<Waiting>>,
    /// Rows of a held load whose entries went into the models as they were placed.
    entered: std::cell::Cell<usize>,
    /// The table's fillfactor as the load's statement sees it.
    ff: usize,
}

/// One btree's entries waiting (`CopyLoad::waiting`): each its row's TID (6 bytes) and its
/// key's encoding (`Key::as_bytes`, which says its own length), end to end.
struct Waiting {
    index: u32,
    bytes: Vec<u8>,
}

impl Waiting {
    fn push(&mut self, tid: Tid, key: &Key) {
        self.bytes.extend_from_slice(&tid.0.to_le_bytes());
        self.bytes.extend_from_slice(&tid.1.to_le_bytes());
        self.bytes.extend_from_slice(key.as_bytes());
    }

    fn each(&self) -> impl Iterator<Item = (Tid, &crate::catalog::btsim::KeyBytes)> {
        let mut b = self.bytes.as_slice();
        std::iter::from_fn(move || {
            let (t, rest) = b.split_at_checked(6)?;
            let (key, rest) = crate::catalog::btsim::KeyBytes::first_of(rest)?;
            b = rest;
            Some(((u32::from_le_bytes([t[0], t[1], t[2], t[3]]), u16::from_le_bytes([t[4], t[5]])), key))
        })
    }
}

impl CopyLoad {
    /// `held`: the caller holds the rows in the transaction (`Txn::hold_rows`) and nothing
    /// reads them before the load ends.
    pub fn start(t: &Table, multi: bool, freeze: bool, held: bool, ctx: &ExecCtx) -> CopyLoad {
        let txn = ctx.txn.borrow();
        // A table new in this transaction isn't worth looking up free space in.
        let use_fsm = !txn.storage_new_in_txn(t.oid);
        let mode = InsertMode {
            use_fsm,
            frozen: freeze,
            ..InsertMode::bulk()
        };
        // (Not for a table past the model's size: its rows get no TIDs.)
        let held = held && multi && !ctx.sess.db.models(t.oid).read().untracked.contains(&t.oid);
        let defer = (multi && !held).then(|| Defer {
            multi: true,
            ..Default::default()
        });
        let load = Self::register(t, mode, multi.then(Batch::default), defer, txn.id, ctx);
        load.held.set(held);
        load
    }

    /// An INSERT … SELECT nothing can read the table's model during (`InsertNode`): single
    /// inserts, each placed as it goes in, so its row is stored once with its TID. (Those
    /// past its first `DEFER_AFTER` rows used to wait for its end, for a load that might
    /// take the table past the model's size; that has no size now, and stamping their TIDs
    /// afterwards read and wrote every row again.)
    pub fn deferred_inserts(t: &Table, ctx: &ExecCtx) -> CopyLoad {
        let id = ctx.txn.borrow().id;
        Self::register(t, InsertMode::single(), None, None, id, ctx)
    }

    fn register(
        t: &Table,
        mode: InsertMode,
        batch: Option<Batch>,
        defer: Option<Defer>,
        txn: u64,
        ctx: &ExecCtx,
    ) -> CopyLoad {
        let key = (t.oid, txn);
        let db = ctx.sess.db.clone();
        // (The load's statement's fillfactor: its rows' pages keep it free.)
        let ff = heap_fillfactor(t);
        let mode = mode.with_fillfactor(ff);
        db.models(t.oid).write().bulk.insert(key, Bulk { mode, defer });
        if let Some(batch) = batch {
            let bkey = (db.instance, t.oid, txn);
            BATCHES.with(|b| {
                let mut b = b.borrow_mut();
                b.retain(|(k, _)| *k != bkey);
                b.push((bkey, batch));
            });
        }
        CopyLoad {
            db,
            key,
            toast: t.toast,
            held: Default::default(),
            failed: Default::default(),
            failing: Default::default(),
            waiting: Default::default(),
            entered: Default::default(),
            ff,
        }
    }

    /// Whether the rows stored from now on are left alone until `finish`: past the model's
    /// size, or waiting to be modelled then (their TIDs stamped only then, if at all).
    /// The rows are held until their batch is placed (`start`'s `held`).
    pub fn held(&self) -> bool {
        self.held.get()
    }

    /// The table went past the model's size: its rows get no TIDs, and aren't held.
    fn stop_holding(&self, ctx: &ExecCtx) {
        if self.held.replace(false)
            && let Err(e) = ctx.txn.borrow_mut().end_hold()
        {
            *self.failed.borrow_mut() = Some(e);
        }
    }

    pub fn rows_wait(&self) -> bool {
        if self.held.get() {
            return true;
        }
        let rf = self.db.models(self.key.0).read();
        rf.untracked.contains(&self.key.0)
            || rf.bulk.get(&self.key).and_then(|b| b.defer.as_ref()).is_some_and(|d| d.deferring())
    }

    /// A line was read and its row stored (or skipped): the buffer is flushed once full
    /// (true: it was).
    pub fn row_done(&self, line_len: usize, ctx: &ExecCtx) -> Result<bool> {
        let full = with_batch(self.batch_key(), |b| {
            if b.rows.is_empty() {
                return false;
            }
            b.bytes += line_len;
            b.rows.len() >= COPY_TUPLES || b.bytes >= COPY_BYTES
        })
        .unwrap_or(false);
        if full {
            self.flush(ctx);
        }
        self.failed.take().map_or(Ok(full), Err)
    }

    /// A row of the buffer failed its unique or exclusion check (its heap tuple waits with
    /// the index entries made before the clash): the rows after it wait without entries, as
    /// the flush's error stops ExecInsertIndexTuples at the clashing row.
    pub fn clashed(&self) {
        with_batch(self.batch_key(), |b| b.clashed = true);
    }

    /// The buffer's flush fails the statement (a unique or exclusion violation in it): its
    /// rows went into the heap before their index entries (CopyMultiInsertBufferFlush's
    /// heap_multi_insert), so they stay as dead tuples, placed as the flush places them.
    pub fn flush_failed(&self, ctx: &ExecCtx) {
        self.failing.set(true);
        self.flush(ctx);
    }

    fn batch_key(&self) -> BatchKey {
        (self.db.instance, self.key.0, self.key.1)
    }

    fn flush(&self, ctx: &ExecCtx) {
        // (Rows past the model waiting go in first: they went in before this batch's.)
        place_batch_past(&self.db, self.batch_key());
        let Some(rows) = with_batch(self.batch_key(), |b| {
            b.bytes = 0;
            b.clashed = false;
            std::mem::take(&mut b.rows)
        }) else {
            return;
        };
        let xid = ctx.txn.borrow_mut().cur_xid();
        let cid = ctx.txn.borrow_mut().output_cid();
        let mut rf = self.db.models(self.key.0).write();
        let RelFiles { heaps, bulk, btrees, .. } = &mut *rf;
        let Some(b) = bulk.get_mut(&self.key) else {
            return;
        };
        let Some(heap) = heaps.get_mut(&self.key.0) else {
            drop(rf);
            self.stop_holding(ctx);
            return;
        };
        if rows.is_empty() {
            return;
        }
        let Bulk { mode, defer, .. } = b;
        if let Some(d) = defer.as_mut() {
            if d.deferring() {
                d.rows += rows.len();
                (d.xid, d.cid) = (xid, cid);
                d.batches.push(rows);
                if heap.versions() + d.rows > max_versions() {
                    let (est, entries) = past_model(heap, btrees, d, mode);
                    drop(rf);
                    if let Some(t) = ctx.catalog().tables.get(&self.key.0) {
                        untrack(&self.db, t, Some(est));
                        est_inserted(&self.db, t.oid, entries);
                    }
                }
                return;
            }
            d.modelled += rows.len();
        }
        drop(rf);
        self.model(vec![rows], true, xid, cid, (!self.failing.get()).then_some(ctx));
    }

    /// Put rows in the model as they went in: each batch a multi-insert (`multi`; its tuples
    /// toasted first, then they all go in), else each row a single insert. With `ctx` the
    /// rows (stored already) get the TIDs their tuples went to, as single inserts' rows do
    /// (their ctid; scans read them in that order), and a load past the model's size stops
    /// being modelled (as single inserts do, `check_size`; not at the next restart: its
    /// scans go parallel from now on).
    fn model(&self, batches: Vec<Vec<Pending>>, multi: bool, xid: u64, cid: u32, ctx: Option<&ExecCtx>) {
        let xids = self.db.xids();
        let table = self.key.0;
        for mut rows in batches {
            let v = Vis::new(xids).with_multis(&self.db.multis);
            let mut rf = self.db.models(self.key.0).write();
            let RelFiles { heaps, btrees, bulk, toast, gist_logs, .. } = &mut *rf;
            let mut single = InsertMode::single().with_fillfactor(self.ff);
            let mode = bulk.get_mut(&self.key).map_or(&mut single, |b| &mut b.mode);
            let mut tids = Vec::with_capacity(rows.len());
            if multi {
                for p in &mut rows {
                    if !p.exts.is_empty() {
                        let tt = toast.entry(table).or_default();
                        let exts = std::mem::take(&mut p.exts);
                        let saved = save_toast(heaps, btrees, tt, &v, self.toast, exts, xid, mode.use_fsm);
                        tt.rows.insert(p.key.clone(), saved);
                    }
                }
                let Some(heap) = heaps.get_mut(&table) else {
                    return;
                };
                let keyed: Vec<(&[u8], usize)> = rows.iter().map(|p| (&p.key[..], p.len)).collect();
                tids = heap.multi_insert(&keyed, xid, cid, mode);
            }
            let mut keys = Vec::with_capacity(rows.len());
            // (A held load's entries wait; anything else places those waiting first.)
            let wait = ctx.is_some() && self.held.get() && !self.failing.get() && self.entered.get() >= defer_after();
            if !wait && let Some(heap) = heaps.get(&table) {
                self.place_waiting(btrees, heap, &v);
            }
            if !wait {
                self.entered.set(self.entered.get() + rows.len());
            }
            for (i, p) in rows.into_iter().enumerate() {
                if !multi {
                    if !p.exts.is_empty() {
                        let tt = toast.entry(table).or_default();
                        let saved = save_toast(heaps, btrees, tt, &v, self.toast, p.exts, xid, mode.use_fsm);
                        tt.rows.insert(p.key.clone(), saved);
                    }
                    let Some(heap) = heaps.get_mut(&table) else {
                        return;
                    };
                    tids.push(heap.insert(&p.key, p.len, xid, cid, mode));
                }
                let Some(heap) = heaps.get_mut(&table) else {
                    return;
                };
                if wait {
                    let mut w = self.waiting.borrow_mut();
                    for (ix, k) in &p.entries {
                        let at = match w.iter().position(|x| x.index == *ix) {
                            Some(at) => at,
                            None => {
                                w.push(Waiting { index: *ix, bytes: Vec::new() });
                                w.len() - 1
                            }
                        };
                        w[at].push(tids[i], k);
                    }
                } else {
                    let entries = p.entries.into_iter().map(|(o, k)| (o, k, false));
                    let reclaimed = index_insert(btrees, heap, &v, entries, tids[i], None, self.ff);
                    if let Some(ctx) = ctx {
                        super::pgstat::count_reclaimed(ctx, table, reclaimed);
                    }
                }
                gist_log(gist_logs, &p.gist, tids[i]);
                keys.push(p.key);
            }
            let big = heaps.get(&table).is_some_and(|h| h.versions() > max_versions());
            // (Past the model's size: the entries waiting go to the btrees' estimates, after
            // the shapes the models have now.)
            let waited = if big {
                let w = std::mem::take(&mut *self.waiting.borrow_mut());
                est_entries_of(btrees, w.iter().flat_map(|w| w.each().map(|(_, k)| (w.index, k))))
            } else {
                Vec::new()
            };
            drop(rf);
            let Some(ctx) = ctx else { continue };
            if self.held.get() {
                // (Stored once, now, with them: `Txn::hold_rows`.)
                if let Err(e) = ctx.txn.borrow_mut().store_held_rows(&keys, &tids) {
                    *self.failed.borrow_mut() = Some(e);
                    return;
                }
            } else {
                let _ = stamp_tids(&keys, &tids, ctx);
            }
            if big && let Some(t) = ctx.catalog().tables.get(&table) {
                untrack(&self.db, t, None);
                est_inserted(&self.db, t.oid, waited);
                self.stop_holding(ctx);
                return;
            }
        }
    }

    /// The btree entries waiting (`waiting`) go into the models, in their order.
    fn place_waiting(&self, btrees: &mut FastMap<u32, Btree>, heap: &Heap, v: &Vis) {
        let dead = |t: Tid| heap.chain_dead(t, v);
        for w in std::mem::take(&mut *self.waiting.borrow_mut()) {
            let Some(bt) = btrees.get_mut(&w.index) else { continue };
            for (tid, key) in w.each() {
                bt.insert(key.to_key(), tid, &InsertHint { unchanged: false, dead: &dead });
            }
        }
    }

    /// The statement's end (or its failure): the entries waiting go into the btrees' models
    /// (a table no longer modelled has taken them in its estimates already, `model`).
    fn finish_waiting(&self) {
        if self.waiting.borrow().is_empty() {
            return;
        }
        let v = Vis::new(self.db.xids()).with_multis(&self.db.multis);
        let mut rf = self.db.models(self.key.0).write();
        let RelFiles { heaps, btrees, .. } = &mut *rf;
        match heaps.get(&self.key.0) {
            Some(heap) => self.place_waiting(btrees, heap, &v),
            None => self.waiting.borrow_mut().clear(),
        }
    }

    /// The rows waiting, taken: (batches, multi, xid, cid).
    fn take_deferred(&self) -> Option<(Vec<Vec<Pending>>, bool, u64, u32)> {
        let mut rf = self.db.models(self.key.0).write();
        let d = rf.bulk.get_mut(&self.key)?.defer.as_mut()?;
        if d.batches.is_empty() {
            return None;
        }
        d.rows = 0;
        Some((std::mem::take(&mut d.batches), d.multi, d.xid, d.cid))
    }

    /// The statement is done: the buffer goes in, then the rows waiting.
    pub fn finish(&self, ctx: &ExecCtx) -> Result<()> {
        self.flush(ctx);
        if let Some((batches, multi, xid, cid)) = self.take_deferred() {
            self.model(batches, multi, xid, cid, Some(ctx));
        }
        self.finish_waiting();
        self.failed.take().map_or(Ok(()), Err)
    }
}

/// A statement's rows waiting took the table past the model's size: the estimate of its
/// heap (`untrack`) as they leave it, placed as they went in (a multi-insert's pages ahead
/// of its rows, the free space single inserts fill first), then let go. Only the heap's
/// pages are placed: the table's model (its TIDs, indexes, TOAST) is dropped next.
/// Also the rows' btree entries, in their order: (index, key's prefix, tuple size, whether
/// a non-unique index holds the key already), for the btrees' estimates (`est_inserted`).
fn past_model(heap: &mut Heap, btrees: &FastMap<u32, Btree>, d: &mut Defer, mode: &mut InsertMode) -> (EstHeap, Vec<(u32, u128, usize, bool)>) {
    // (The rows' keys aren't kept by the model: it goes.)
    let batches = std::mem::take(&mut d.batches);
    let entries = est_entries_of(btrees, batches.iter().flatten().flat_map(|p| p.entries.iter().map(|(ix, k)| (*ix, &**k))));
    let mut placed: Vec<(Vec<u8>, Tid)> = Vec::new();
    for rows in batches {
        let tids = if d.multi {
            let lens: Vec<usize> = rows.iter().map(|p| p.len).collect();
            heap.multi_place(&lens, d.xid, mode)
        } else {
            rows.iter().map(|p| heap.insert_unkeyed(p.len, d.xid, mode)).collect()
        };
        placed.extend(rows.into_iter().map(|p| p.key).zip(tids));
    }
    d.rows = 0;
    // (Their places, as later writes' are kept: a scan in heap order ranks them.)
    let mut est = EstHeap::from_heap(heap);
    for (key, tid) in &placed {
        let appended = est.runs.last().is_none_or(|r| r.0.as_slice() < key.as_slice());
        est.placed(key, Some(*tid), appended);
    }
    est.writes = 0;
    (est, entries)
}

/// Btree entries of a table's rows that its models won't take (it goes past the model's
/// size), for the estimates (`est_inserted`): (index, key's prefix, tuple size, whether a
/// non-unique index holds the key already: the model's keys and those before it here, by
/// their prefixes as the estimate has them). An entry under a key the index holds adds a
/// heap TID to it, where the estimate's guess from its leaf's counts (`BtEst::insert`) would
/// take a load's first repeats of its keys for new ones.
fn est_entries_of<'a>(
    btrees: &FastMap<u32, Btree>,
    entries: impl Iterator<Item = (u32, &'a crate::catalog::btsim::KeyBytes)>,
) -> Vec<(u32, u128, usize, bool)> {
    let mut out = Vec::new();
    let mut keys: FastMap<u32, FastSet<u128>> = FastMap::default();
    for (ix, k) in entries {
        if let Some(b) = btrees.get(&ix) {
            let (sort, size) = k.sort_and_size(b.opts.nkey);
            let prefix = btest::key_prefix(sort);
            let dup = !b.opts.unique && !keys.entry(ix).or_insert_with(|| model_keys(b)).insert(prefix);
            out.push((ix, prefix, size, dup));
        }
    }
    out
}

/// The key prefixes (`btest::key_prefix` of their key attributes) of a modelled btree's
/// entries.
fn model_keys(b: &Btree) -> FastSet<u128> {
    let mut out = FastSet::default();
    for blk in b.leaf_pages(None, None) {
        if let Some(v) = b.leaf_view(blk) {
            out.extend((0..v.len()).map(|i| btest::key_prefix(v.key(i))));
        }
    }
    out
}

/// Entries the btrees' models didn't take before table `t` went past the model's size (a
/// load's rows waiting for its end, `past_model`) go in their estimates.
fn est_inserted(db: &Database, t: u32, entries: Vec<(u32, u128, usize, bool)>) {
    let mut rf = db.models(t).write();
    // (An index the model had no entry in yet takes its tuples' size from them.)
    let empty: Vec<u32> = rf.est_btrees.iter().filter(|(_, b)| b.is_empty()).map(|(&i, _)| i).collect();
    for ix in empty {
        let (sum, n) = entries.iter().filter(|e| e.0 == ix).fold((0, 0), |a, e| (a.0 + e.2, a.1 + 1));
        if let Some(b) = rf.est_btrees.get_mut(&ix).filter(|_| n > 0) {
            b.sized_by(sum as f64 / n as f64);
        }
    }
    for (ix, key, size, dup) in entries {
        if let Some(b) = rf.est_btrees.get_mut(&ix) {
            b.insert(key, size, dup);
        }
    }
    if let Some(e) = rf.estimated.get_mut(&t) {
        estkeep::touched(db, t, e);
    }
}

impl Drop for CopyLoad {
    fn drop(&mut self) {
        // (A failed command's rows waiting go in as they went in: dead tuples.)
        place_batch_past(&self.db, self.batch_key());
        if let Some((batches, multi, xid, cid)) = self.take_deferred() {
            self.model(batches, multi, xid, cid, None);
        }
        // (A failed load's rows that went in keep their entries, as PostgreSQL's do.)
        self.finish_waiting();
        let mut rf = self.db.models(self.key.0).write();
        rf.bulk.remove(&self.key);
        if let Some(e) = rf.estimated.get_mut(&self.key.0)
            && e.fill_owner == Some(self.key.1)
        {
            e.fill_owner = None;
        }
        drop(rf);
        let bkey = self.batch_key();
        let _ = BATCHES.try_with(|b| b.borrow_mut().retain(|(k, _)| *k != bkey));
    }
}

// ── sizes ──

/// A relation fork.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fork {
    Main,
    Fsm,
    Vm,
    Init,
}

impl Fork {
    pub const ALL: [Fork; 4] = [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init];

    pub fn parse(s: &str) -> Result<Fork> {
        Ok(match s {
            "main" => Fork::Main,
            "fsm" => Fork::Fsm,
            "vm" => Fork::Vm,
            "init" => Fork::Init,
            _ => {
                return Err(Error::new(code::INVALID_PARAMETER_VALUE, "invalid fork name")
                    .hint("Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\"."));
            }
        })
    }
}

/// What a relation oid names, as far as its files go.
enum Rel {
    /// A table (or a materialized view's storage) with storage.
    Heap(Arc<Table>),
    /// An index of a table.
    Index(Arc<Table>, u32),
    /// A TOAST table of a table, or (`true`) its index.
    Toast(Arc<Table>, bool),
    /// A relation with a single page (a sequence), unlogged or not.
    OnePage(bool),
    /// No storage (a view, a partitioned table or index, a composite type).
    None,
}

fn rel_of(cat: &Catalog, oid: u32) -> Option<Rel> {
    if let Some(t) = cat.tables.get(&oid) {
        return Some(if t.partkey.is_some() {
            Rel::None
        } else {
            Rel::Heap(t.clone())
        });
    }
    if let Some(v) = cat.views.get(&oid) {
        return Some(match &v.storage {
            Some(st) if v.materialized => Rel::Heap(st.clone()),
            _ => Rel::None,
        });
    }
    if let Some(ix) = cat.indexes.get(&oid) {
        let owner = cat.tables.get(&ix.table).cloned().or_else(|| {
            cat.views
                .get(&ix.table)
                .and_then(|v| v.storage.clone())
        });
        return Some(match owner {
            Some(t) if t.partkey.is_none() => Rel::Index(t, oid),
            _ => Rel::None,
        });
    }
    if let Some((t, is_index)) = cat.toast_owner(oid) {
        return Some(Rel::Toast(t.clone(), is_index));
    }
    if let Some(s) = cat.sequences.get(&oid) {
        // (An unlogged one has an init fork of a page too; temporary ones are 't'.)
        let unlogged = !cat.schema_name(s.schema).starts_with("pg_temp")
            && s.unlogged.unwrap_or_else(|| {
                s.owned_by
                    .and_then(|(t, _)| cat.tables.get(&t))
                    .is_some_and(|t| t.unlogged)
            });
        return Some(Rel::OnePage(unlogged));
    }
    None
}

/// A heap's blocks in each fork, when not modelled: an estimate from its rows.
fn estimated_heap(t: &Table, ctx: &ExecCtx) -> Result<u32> {
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let raw = ctx.txn.borrow().scan(&start, &end);
    let mut lens = Vec::new();
    for r in raw {
        ctx.check()?;
        let r = decode_table_row(t, &r?.1)?;
        let len = layout(t, &r, ctx, &HashSet::new()).0;
        lens.push(heapsim::maxalign(len) + heapsim::ITEM_ID);
    }
    Ok(relsize::heap_pages(lens.into_iter()).max(0) as u32)
}

/// Blocks in one fork of a relation (None: no such relation).
pub fn fork_blocks(oid: u32, fork: Fork, ctx: &ExecCtx) -> Result<Option<u64>> {
    // A table's or a valid btree index's main fork, the table too big to model or modelled
    // with all its indexes: what binding its indexes would find (`fork_blocks_bound`; the
    // planner asks for every relation and index it costs).
    if fork == Fork::Main
        && let Some(n) = main_blocks_known(oid, &ctx.catalog(), &ctx.sess.db)
    {
        return Ok(Some(n));
    }
    fork_blocks_bound(oid, fork, ctx)
}

/// A watch on the planner-visible sizes of `rel` (table `t` itself, or one of its btree
/// indexes): `SizeWatch::holds` stays true, without a lock, until the main, fsm or vm
/// pages (a heap) or the pages or height (a btree) the model answers could differ, and
/// turns false for good once the model is dropped or replaced. None when the relation's
/// sizes don't come from a model (an estimate, or not laid out yet): compare the values.
pub fn size_watch(t: &Table, rel: u32, cat: &Catalog, db: &Database) -> Option<heapsim::SizeWatch> {
    let rf = db.relfiles.of(t.oid).read();
    if !modelled(&rf, cat, t) {
        return None;
    }
    if rel == t.oid {
        rf.heaps.get(&rel).map(|h| h.sizes.watch())
    } else {
        rf.btrees.get(&rel).map(|b| b.sizes.watch())
    }
}

/// `fork_blocks` of a main fork when it answers without binding indexes (see above).
pub fn main_blocks_known(oid: u32, cat: &Catalog, db: &Database) -> Option<u64> {
    match rel_of(cat, oid)? {
        Rel::Heap(t) => {
            let rf = db.relfiles.of(t.oid).read();
            if rf.untracked.contains(&t.oid) {
                rf.estimated.get(&t.oid).map(|e| e.pages as u64)
            } else if modelled(&rf, cat, &t) {
                rf.heaps.get(&t.oid).map(|h| h.nblocks() as u64)
            } else {
                drop(rf);
                kept::sizes(db, cat, &t).map(|s| s.heap as u64)
            }
        }
        Rel::Index(t, _) => {
            let ix = cat.indexes.get(&oid)?;
            if ix.method != "btree" || !ix.valid || !(t.indexes.contains(&oid) || t.pkey_index == Some(oid)) {
                return None;
            }
            let rf = db.relfiles.of(t.oid).read();
            if rf.untracked.contains(&t.oid) {
                est_btree_blocks(&rf, oid)
                    .map(u64::from)
                    .or_else(|| Some(cat.relstats.get(&oid).map_or(1, |s| s.pages.max(1) as u64)))
            } else if modelled(&rf, cat, &t) {
                rf.btrees.get(&oid).map(|b| b.nblocks() as u64)
            } else {
                drop(rf);
                let s = kept::sizes(db, cat, &t)?;
                s.btrees.iter().find(|b| b.0 == oid).map(|b| b.1 as u64)
            }
        }
        _ => None,
    }
}

/// pg_toast_2609 and pg_toast_2396: pg_description's and pg_shdescription's TOAST tables.
const PG_DESCRIPTION_TOAST: u32 = 2834;
const PG_SHDESCRIPTION_TOAST: u32 = 2846;

/// The pages the comments of pg_description (or of pg_shdescription: `shared`) take in its
/// TOAST table: a row over TOAST_TUPLE_THRESHOLD has its description compressed, and moved
/// out of line in TOAST_MAX_CHUNK_SIZE chunks when it still doesn't fit (about four chunks to
/// a page).
fn description_toast_pages(cat: &crate::catalog::Catalog, shared: bool, ctx: &ExecCtx) -> u32 {
    // (The row's other columns and header, with the text's.)
    const ROW: usize = 24 + 16 + 4;
    const THRESHOLD: usize = 2032;
    let dbs: Vec<u32> = ctx.sess.cluster.databases().iter().map(|d| d.0).collect();
    let mut chunks = 0;
    for (oid, _, text) in cat.comments_in_order() {
        if text.len() + ROW <= THRESHOLD || cat.shared_class_of(oid, &dbs).is_some() != shared {
            continue;
        }
        let stored = match crate::catalog::pglz::compressed_len(text.as_bytes()) {
            Some(c) if c + ROW <= THRESHOLD => continue,
            Some(c) => c,
            None => text.len(),
        };
        chunks += stored.div_ceil(TOAST_CHUNK);
    }
    chunks.div_ceil(4) as u32
}

fn fork_blocks_bound(oid: u32, fork: Fork, ctx: &ExecCtx) -> Result<Option<u64>> {
    let cat = ctx.catalog();
    let Some(rel) = rel_of(&cat, oid) else {
        // A system relation: its size in a fresh database.
        if let Some((main, fsm, vm)) = crate::catalog::sys_sizes::sys_size(oid) {
            // (pg_description's and pg_shdescription's TOAST tables hold the comments too
            // long for their rows: test_decoding's rewrite test checks they have pages.)
            let main = match oid {
                PG_DESCRIPTION_TOAST | PG_SHDESCRIPTION_TOAST if fork == Fork::Main => {
                    main.max(description_toast_pages(&cat, oid == PG_SHDESCRIPTION_TOAST, ctx))
                }
                _ => main,
            };
            return Ok(Some(match fork {
                Fork::Main => main,
                Fork::Fsm => fsm,
                Fork::Vm => vm,
                Fork::Init => 0,
            } as u64));
        }
        // Otherwise a table or index has a page, a view none.
        let Some(r) = crate::catalog::sys_rels::SYS_RELS.iter().find(|r| r.2 == oid) else {
            return Ok(None);
        };
        return Ok(Some((fork == Fork::Main && matches!(r.5, 'r' | 'i' | 't')) as u64));
    };
    // (The sizes of a table nobody has used since a clean restart: those it was kept with. A look at every relation's size, as
    // monitoring takes, doesn't lay every table out.)
    if let Rel::Heap(t) | Rel::Index(t, _) | Rel::Toast(t, _) = &rel
        && !matches!(&rel, Rel::Index(_, ix) if cat.indexes.get(ix).is_some_and(|i| i.method != "btree"))
        && let Some(p) = kept::pages_of(t.oid, oid, ctx)?
    {
        match fork {
            Fork::Main => return Ok(Some(p[0] as u64)),
            Fork::Fsm => return Ok(Some(p[1] as u64)),
            Fork::Vm => return Ok(Some(p[2] as u64)),
            Fork::Init => {}
        }
    }
    Ok(Some(match rel {
        Rel::None => 0,
        Rel::OnePage(unlogged) => match fork {
            Fork::Main => 1,
            Fork::Init if unlogged => 1,
            _ => 0,
        },
        Rel::Heap(t) => {
            if fork == Fork::Init {
                return Ok(Some(0));
            }
            let indexes = super::derive::sized_indexes(&t, ctx)?;
            if !ensure(&t, &indexes, ctx)? {
                let est = ctx.sess.db.models(t.oid).read().estimated.get(&t.oid).map(|e| e.pages);
                return Ok(Some(match fork {
                    Fork::Main => match est {
                        Some(p) => p as u64,
                        None => estimated_heap(&t, ctx)? as u64,
                    },
                    _ => 0,
                }));
            }
            let rf = ctx.sess.db.models(t.oid).read();
            let h = rf.heaps.get(&t.oid);
            h.map_or(0, |h| match fork {
                Fork::Main => h.nblocks(),
                Fork::Fsm => h.fsm_blocks(),
                Fork::Vm => h.vm_blocks(),
                Fork::Init => 0,
            }) as u64
        }
        Rel::Index(t, ix) => {
            let indexes = super::derive::sized_indexes(&t, ctx)?;
            let Some(bix) = indexes.iter().find(|b| b.index.oid == ix) else {
                return Ok(Some(0));
            };
            let unlogged = t.unlogged;
            if bix.index.method == "hash"
                && fork == Fork::Main
                && let Some(n) = hash_index_pages(&t, bix, &indexes, ctx)?
            {
                return Ok(Some(n));
            }
            if bix.index.method == "gin"
                && fork == Fork::Main
                && let Some(n) = gin_index_pages(&t, bix, &indexes, ctx)?
            {
                return Ok(Some(n));
            }
            if bix.index.method == "gist"
                && fork == Fork::Main
                && let Some(n) = gist_index_pages(&t, bix, &indexes, ctx)?
            {
                return Ok(Some(n));
            }
            // An index of a native access method: its own size.
            if let Some(r) = crate::ext::index_am::routine_by_name(&ctx.catalog(), &bix.index.method) {
                let am = crate::ext::index_am::AmIndex::of(&ctx.catalog(), &t, &bix.index, &bix.keys, ctx);
                return Ok(Some(match fork {
                    Fork::Main => r.am.blocks(&am, ctx)?,
                    Fork::Init if unlogged => 1,
                    _ => 0,
                }));
            }
            if bix.index.method != "btree" {
                // A BRIN, GIN or hash index of a table too big to model: as its build measured
                // it (`am_measure`, `BigIndex`), as a btree's is.
                // (So is a GIN index whose model would be over its limit.)
                let known = |b: &BoundIndex| b.keys.len() == 1 && gin_keys_known(&b.keys[0].ty(), b.index.columns.first().map_or(0, |c| c.opclass));
                if matches!(bix.index.method.as_str(), "brin" | "gin" | "hash")
                    && fork == Fork::Main
                    && (is_estimated(t.oid, &ctx.sess.db) || bix.index.method == "gin" && known(bix))
                    && let Some(s) = ctx.catalog().relstats.get(&ix).filter(|s| s.pages > 0)
                {
                    return Ok(Some(s.pages as u64));
                }
                // One whose expressions can't be computed for a reader (`derive`): as last measured, else a page
                // for the entries that fit one.
                if fork == Fork::Main && matches!(bix.index.method.as_str(), "gin" | "gist" | "hash") && !crate::session::maintain::columns_only(bix) {
                    if let Some(s) = ctx.catalog().relstats.get(&ix).filter(|s| s.pages > 0) {
                        return Ok(Some(s.pages as u64));
                    }
                    let start = index_prefix(t.oid, 0);
                    let rows = ctx.txn.borrow().scan(&start, &prefix_end(&start)).count() as u64;
                    let base = match bix.index.method.as_str() {
                        "hash" => 10,
                        "gin" => 2,
                        _ => 1,
                    };
                    return Ok(Some(base + rows * 32 / 8150));
                }
                // Other access methods aren't modelled: the size they have empty.
                let empty = match bix.index.method.as_str() {
                    "hash" => 10,
                    "gin" => 2,
                    "brin" | "spgist" => 3,
                    _ => 1,
                };
                return Ok(Some(match fork {
                    Fork::Main => empty,
                    Fork::Init if unlogged => 1,
                    _ => 0,
                }));
            }
            match fork {
                Fork::Init => return Ok(Some(unlogged as u64)),
                Fork::Vm => return Ok(Some(0)),
                Fork::Fsm | Fork::Main => {}
            }
            if !ensure(&t, &indexes, ctx)? {
                if fork == Fork::Fsm {
                    return Ok(Some(0));
                }
                // A table too big to model: its leaves' summary as its writes grew it
                // (`btest`), else its index as last measured (CREATE INDEX, VACUUM,
                // ANALYZE: `btree_build_blocks`).
                if let Some(n) = est_btree_blocks(&ctx.sess.db.models(t.oid).read(), ix) {
                    return Ok(Some(n as u64));
                }
                let pages = ctx.catalog().relstats.get(&ix).map_or(1, |s| s.pages.max(1) as u64);
                return Ok(Some(pages));
            }
            let rf = ctx.sess.db.models(t.oid).read();
            match fork {
                // (VACUUM records the deleted pages it finds recyclable: `Btree::vacuum_scan`.)
                Fork::Fsm => rf.btrees.get(&ix).map_or(0, |b| b.fsm_blocks()) as u64,
                _ => rf.btrees.get(&ix).map_or(1, |b| b.nblocks()) as u64,
            }
        }
        // (No model says anything of an init fork.)
        Rel::Toast(t, is_index) if fork == Fork::Init => (is_index && t.unlogged) as u64,
        Rel::Toast(t, is_index) => {
            let rf = ctx.sess.db.models(t.oid).read();
            if is_index {
                match fork {
                    Fork::Main => rf.btrees.get(&(t.toast + 1)).map_or(1, |b| b.nblocks()) as u64,
                    _ => 0,
                }
            } else {
                rf.heaps.get(&t.toast).map_or(0, |h| match fork {
                    Fork::Main => h.nblocks(),
                    Fork::Fsm => h.fsm_blocks(),
                    Fork::Vm => h.vm_blocks(),
                    Fork::Init => 0,
                }) as u64
            }
        }
    }))
}

/// The visibility map of table (or TOAST table, materialized view) `oid`, per block of its
/// main fork: (all-visible, all-frozen, the page's PD_ALL_VISIBLE), from the heap model;
/// None for a relation without one.
pub fn visibility(oid: u32, ctx: &ExecCtx) -> Result<Option<Vec<(bool, bool, bool)>>> {
    let main = fork_blocks(oid, Fork::Main, ctx)?.unwrap_or(0) as u32;
    let cat = ctx.catalog();
    let (owner, heap) = match rel_of(&cat, oid) {
        Some(Rel::Heap(t)) => (t.oid, t.oid),
        Some(Rel::Toast(t, false)) => (t.oid, t.toast),
        _ => return Ok(None),
    };
    opens(owner, ctx)?;
    let rf = ctx.sess.db.models(owner).read();
    Ok(Some(
        (0..main)
            .map(|b| match rf.heaps.get(&heap) {
                Some(h) => (h.page_all_visible(b), h.page_all_frozen(b), h.page_all_visible(b)),
                None => (false, false, false),
            })
            .collect(),
    ))
}

/// pgstattuple's heap counts of table (TOAST table, materialized view) `oid` from the heap
/// model: (live tuples, bytes, dead tuples, bytes, free bytes); None without a model (a
/// table too big for it).
pub fn heap_tuple_stats(oid: u32, ctx: &ExecCtx) -> Result<Option<(u64, u64, u64, u64, u64)>> {
    fork_blocks(oid, Fork::Main, ctx)?;
    let cat = ctx.catalog();
    let (owner, heap) = match rel_of(&cat, oid) {
        Some(Rel::Heap(t)) => (t.oid, t.oid),
        Some(Rel::Toast(t, false)) => (t.oid, t.toast),
        _ => return Ok(None),
    };
    opens(owner, ctx)?;
    let xids = ctx.sess.db.xids();
    let v = heapsim::Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let rf = ctx.sess.db.models(owner).read();
    Ok(match rf.heaps.get(&heap) {
        Some(h) => Some(h.tuple_stats(&v)),
        None if rf.untracked.contains(&heap) => None,
        None => Some((0, 0, 0, 0, 0)),
    })
}

/// ANALYZE's dead rows of table `oid` in its heap model (acquire_sample_rows' deadrows, the
/// whole table as a full sample reads it): dead and recently dead tuples and the line pointers
/// a prune left dead. None without a model.
pub fn analyze_dead_rows(oid: u32, ctx: &ExecCtx) -> Result<Option<u64>> {
    let Some(s) = heap_tuple_stats(oid, ctx)? else { return Ok(None) };
    let rf = ctx.sess.db.models(oid).read();
    Ok(Some(s.2 + rf.heaps.get(&oid).map_or(0, |h| h.dead_items())))
}

/// Whether an index built on table `t` now finds a broken HOT chain in its heap model
/// (`Heap::broken_hot_chain`; false without a model).
pub fn broken_hot_chain(t: &Table, ctx: &ExecCtx) -> Result<bool> {
    fork_blocks(t.oid, Fork::Main, ctx)?;
    let xids = ctx.sess.db.xids();
    let v = heapsim::Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let txn = ctx.txn.borrow();
    let rf = ctx.sess.db.models(t.oid).read();
    Ok(rf.heaps.get(&t.oid).is_some_and(|h| h.broken_hot_chain(&v, &|x| txn.is_current_xid(x))))
}

/// The dead and recently dead tuples of table `t`'s heap model (what a rewrite leaves out
/// and must keep); None without a model.
pub fn dead_counts(t: &Table, ctx: &ExecCtx) -> Result<Option<(u64, u64)>> {
    fork_blocks(t.oid, Fork::Main, ctx)?;
    let xids = ctx.sess.db.xids();
    let v = heapsim::Vis::new(xids).with_multis(&ctx.sess.db.multis);
    let rf = ctx.sess.db.models(t.oid).read();
    Ok(rf.heaps.get(&t.oid).map(|h| h.dead_counts(&v)))
}

/// pgstatindex's counts of btree `ix` (the model's), its pages; None when not modelled.
pub fn btree_page_stats(ix: u32, ctx: &ExecCtx) -> Result<Option<(crate::catalog::btsim::BtPageStats, u32, u32)>> {
    let blocks = fork_blocks(ix, Fork::Main, ctx)?.unwrap_or(0) as u32;
    let owner = match rel_of(&ctx.catalog(), ix) {
        Some(Rel::Index(t, _) | Rel::Toast(t, _)) => t.oid,
        _ => return Ok(None),
    };
    opens(owner, ctx)?;
    let rf = ctx.sess.db.models(owner).read();
    Ok(rf.btrees.get(&ix).map(|b| (b.page_stats(), b.height(), blocks)))
}

/// pg_truncate_visibility_map of table `oid`.
pub fn truncate_vm(oid: u32, ctx: &ExecCtx) -> Result<()> {
    fork_blocks(oid, Fork::Main, ctx)?;
    let cat = ctx.catalog();
    let (owner, heap) = match rel_of(&cat, oid) {
        Some(Rel::Heap(t)) => (t.oid, t.oid),
        Some(Rel::Toast(t, false)) => (t.oid, t.toast),
        _ => return Ok(()),
    };
    if let Some(h) = ctx.sess.db.models(owner).write().heaps.get_mut(&heap) {
        h.truncate_vm();
    }
    Ok(())
}

/// GetRecordedFreeSpace of block `blk` of relation `oid` (pg_freespacemap), from the size
/// model: a heap's simulated FSM; a BRIN index's regular pages (its build records the free
/// space of the page it fills); nothing for the other access methods, whose FSM records
/// only recyclable deleted pages, which the model doesn't make.
pub fn recorded_free_space(oid: u32, blk: u64, ctx: &ExecCtx) -> Result<i64> {
    // (Brings the relation's model up to date.)
    let main = fork_blocks(oid, Fork::Main, ctx)?.unwrap_or(0);
    let cat = ctx.catalog();
    let heap = |owner: u32, h: u32| -> i64 {
        let mut rf = ctx.sess.db.models(owner).write();
        rf.heaps.get_mut(&h).map_or(0, |h| h.recorded_free(blk.min(u32::MAX as u64) as u32)) as i64
    };
    Ok(match rel_of(&cat, oid) {
        Some(Rel::Heap(t)) => heap(t.oid, t.oid),
        Some(Rel::Toast(t, false)) => heap(t.oid, t.toast),
        Some(Rel::Index(_, ix)) => {
            let brin = cat.indexes.get(&ix).is_some_and(|i| i.method == "brin");
            // (Past the metapage and the revmap: the regular pages, nearly empty.)
            if brin && blk >= 2 && blk < main { 8160 } else { 0 }
        }
        _ => 0,
    })
}

/// The bucket of hash index `bix` value `v` goes to (a page id for SSI: the bucket's
/// primary page), the index as its rows left it; None when not modelled.
pub fn hash_bucket(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    v: &Value,
    ctx: &ExecCtx,
) -> Result<Option<u32>> {
    let Some((est, ff, codes)) = hash_codes(t, bix, indexes, ctx)? else {
        return Ok(None);
    };
    let code = hash_code(v, &bix.keys[0].ty());
    Ok(Some(crate::catalog::hashidx::bucket_of_code(est, ff, codes.into_iter(), code) + 1))
}

fn hash_code(v: &Value, ty: &crate::types::DataType) -> u32 {
    crate::catalog::hashidx::hash_value(v, ty).unwrap_or_else(|| {
        let mut b = Vec::new();
        encode_value(&mut b, v, false);
        crate::catalog::hashidx::hash_bytes(&b)
    })
}

/// A hash index's pages: its live rows' hash codes inserted in heap order into the
/// buckets it was built with.
fn hash_index_pages(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<u64>> {
    let Some((est, ff, codes)) = hash_codes(t, bix, indexes, ctx)? else {
        return Ok(None);
    };
    Ok(Some(crate::catalog::hashidx::index_pages(est, ff, codes.into_iter())))
}

/// A hash index's build estimate, fillfactor and its live rows' codes in heap order.
#[allow(clippy::type_complexity)]
fn hash_codes(
    t: &Arc<Table>,
    bix: &BoundIndex,
    indexes: &[BoundIndex],
    ctx: &ExecCtx,
) -> Result<Option<(f64, usize, Vec<u32>)>> {
    if bix.keys.len() != 1 || !ensure(t, indexes, ctx)? {
        return Ok(None);
    }
    let start = index_prefix(t.oid, 0);
    let end = prefix_end(&start);
    let mut raw = ctx.txn.borrow().scan(&start, &end);
    let ty = bix.keys[0].ty();
    let mut codes: Vec<(Option<Tid>, u32)> = Vec::new();
    let mut keys = Vec::new();
    let stored = StoredEntries::of(t, bix, ctx)?;
    let mut batch = Vec::new();
    while next_batch(&mut raw, &mut batch)? {
        let read_back = stored.as_ref().and_then(|s| {
            batch.iter().map(|(k, _)| s.values(bix, k).map_or(Some(None), |vals| vals.map(Some))).collect::<Option<Vec<_>>>()
        });
        let code = |vals: Vec<Value>| vals.first().filter(|v| !v.is_null()).map(|v| hash_code(v, &ty));
        let made = match read_back {
            Some(v) => v.into_iter().map(|vals| vals.map(code)).collect(),
            None => match super::derive::values_of(t, bix, &batch, ctx, |_, vals| Some(code(vals)))? {
                Some(v) => v,
                None => return Ok(None),
            },
        };
        for ((k, _), c) in batch.drain(..).zip(made) {
            if let Some(Some(c)) = c {
                codes.push((None, c));
                keys.push(k);
            }
        }
    }
    let est = {
        let rf = ctx.sess.db.models(t.oid).read();
        if let Some(h) = rf.heaps.get(&t.oid) {
            for (c, k) in codes.iter_mut().zip(&keys) {
                c.0 = h.tid_of(k);
            }
        }
        rf.hash_est.get(&bix.index.oid).copied().unwrap_or(f64::NAN)
    };
    // (Inserted in heap order.)
    codes.sort_by_key(|c| c.0.map_or((u32::MAX, u16::MAX), |t| (t.0, t.1)));
    let est = if est.is_nan() {
        crate::sql::costs::rel_size(t, ctx).tuples
    } else {
        est
    };
    let ff = option(&bix.index.options, "fillfactor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(75);
    Ok(Some((est, ff, codes.into_iter().map(|c| c.1).collect())))
}

/// A modelled table's hash or GIN index's pages as its model has them (what CREATE INDEX,
/// VACUUM and ANALYZE measure: relpages as pg_relation_size has them), a BRIN index's three;
/// None for other methods, or a table too big to model (`BigIndex`).
pub fn modelled_index_pages(t: &Arc<Table>, bix: &BoundIndex, indexes: &[BoundIndex], ctx: &ExecCtx) -> Result<Option<u64>> {
    if is_estimated(t.oid, &ctx.sess.db) {
        return Ok(None);
    }
    match bix.index.method.as_str() {
        "hash" => hash_index_pages(t, bix, indexes, ctx),
        "gin" => gin_index_pages(t, bix, indexes, ctx),
        "brin" => Ok(Some(3)),
        _ => Ok(None),
    }
}

/// A hash index of a table too big to model, measured from a pass over the rows (a build's,
/// VACUUM's, ANALYZE's: `measure_rows_with`): its pages as `_hash_init` and the build lay them
/// out from the rows' hash codes in storage order, as a modelled table's model does
/// (`hash_codes`). (BRIN's and GIN's are `am_measure`'s.)
pub struct BigIndex {
    ty: DataType,
    codes: Vec<u32>,
}

impl BigIndex {
    /// None: not an index measured this way (not a hash index of one key column).
    pub fn new(bix: &BoundIndex) -> Option<BigIndex> {
        (bix.index.method == "hash" && bix.keys.len() == 1).then(|| BigIndex { ty: bix.keys[0].ty(), codes: Vec::new() })
    }

    /// The next row's index values (the rows in storage order).
    pub fn add(&mut self, vals: &[Value]) {
        if let Some(v) = vals.first().filter(|v| !v.is_null()) {
            self.codes.push(hash_code(v, &self.ty));
        }
    }

    /// Its pages, the heap's rows all read.
    pub fn pages(self, t: &Table, bix: &BoundIndex, ctx: &ExecCtx) -> u64 {
        // (_hash_init sizes the buckets from the build's estimate of the heap.)
        let est = crate::sql::costs::rel_size(t, ctx).tuples;
        let ff = option(&bix.index.options, "fillfactor").and_then(|v| v.parse().ok()).unwrap_or(75);
        crate::catalog::hashidx::index_pages(est, ff, self.codes.into_iter())
    }
}

/// All forks of a relation, in bytes (None: no such relation).
fn rel_bytes(oid: u32, ctx: &ExecCtx) -> Result<Option<i64>> {
    let mut total = 0;
    for f in Fork::ALL {
        match fork_blocks(oid, f, ctx)? {
            Some(b) => total += b,
            None => return Ok(None),
        }
    }
    Ok(Some((total * heapsim::BLCKSZ as u64) as i64))
}

/// pg_relation_size.
pub fn relation_size(oid: u32, fork: Fork, ctx: &ExecCtx) -> Result<Option<i64>> {
    Ok(fork_blocks(oid, fork, ctx)?.map(|b| (b * heapsim::BLCKSZ as u64) as i64))
}

/// pg_table_size: every fork, with the TOAST table and its index.
pub fn table_size(oid: u32, ctx: &ExecCtx) -> Result<Option<i64>> {
    let Some(mut n) = rel_bytes(oid, ctx)? else {
        return Ok(None);
    };
    let cat = ctx.catalog();
    if let Some(Rel::Heap(t)) = rel_of(&cat, oid)
        && t.toast != 0
    {
        n += rel_bytes(t.toast, ctx)?.unwrap_or(0);
        n += rel_bytes(t.toast + 1, ctx)?.unwrap_or(0);
    }
    Ok(Some(n))
}

/// pg_indexes_size.
pub fn indexes_size(oid: u32, ctx: &ExecCtx) -> Result<Option<i64>> {
    let cat = ctx.catalog();
    let Some(rel) = rel_of(&cat, oid) else {
        return Ok(rel_bytes(oid, ctx)?.map(|_| 0));
    };
    let t = match rel {
        Rel::Heap(t) => Some(t),
        _ => cat.tables.get(&oid).cloned(),
    };
    let mut n = 0;
    if let Some(t) = t {
        for i in t.indexes.iter().chain(&t.pkey_index) {
            n += rel_bytes(*i, ctx)?.unwrap_or(0);
        }
    }
    Ok(Some(n))
}

/// pg_total_relation_size.
pub fn total_size(oid: u32, ctx: &ExecCtx) -> Result<Option<i64>> {
    let Some(t) = table_size(oid, ctx)? else {
        return Ok(None);
    };
    Ok(Some(t + indexes_size(oid, ctx)?.unwrap_or(0)))
}

#[cfg(test)]
mod rank_tests {
    use super::*;

    /// `EstHeap::rank_on` places a row where `rank` does: rows in key order with the cursor
    /// carried from one to the next (runs crossed one at a time and many at once, a moved
    /// row among them), any key from any cursor (before the cursor's run, past the last,
    /// none yet), and no place for a key before the first run.
    #[test]
    fn rank_on_places_rows_as_rank() {
        let key = |i: u32| i.to_be_bytes().to_vec();
        let mut e = EstHeap { runs: (1..40u32).map(|p| (key(p * 10), p, 1 + (p % 3) as u16)).collect(), ..Default::default() };
        e.moved.insert(key_hash(&key(57)), (900, 3));
        e.moved.insert(key_hash(&key(203)), (901, 1));
        let (mut by_rank, mut by_run, mut run) = (None, None, usize::MAX);
        for i in (10..400u32).filter(|i| i % 97 != 0 && !(300..340).contains(i)) {
            assert_eq!(e.rank_on(&key(i), &mut by_run, &mut run, false), e.rank(&key(i), &mut by_rank, false), "row {i}");
            assert_eq!(by_run, by_rank, "after row {i}");
        }
        for (i, from) in [(395u32, 0usize), (13, 38), (120, 12), (121, 10), (15, usize::MAX), (399, 39), (399, 500), (57, 3)] {
            for last in [None, Some(((from as u32).wrapping_add(1), 2u16)), Some((1, 60))] {
                let (mut a, mut b, mut run) = (last, last, from);
                assert_eq!(e.rank_on(&key(i), &mut b, &mut run, false), e.rank(&key(i), &mut a, false), "row {i} from run {from}, last {last:?}");
                assert_eq!(b, a, "row {i} from run {from}, last {last:?}");
            }
        }
        for from in [usize::MAX, 0, 5] {
            assert_eq!(e.rank_on(&key(3), &mut None, &mut { from }, false), None, "before the first run, from {from}");
            assert_eq!(e.rank(&key(3), &mut None, false), None);
        }
    }
}
