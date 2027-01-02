//! Databases and transactions: snapshots over the MVCC store, buffered writes, row locks,
//! savepoints, sequences, and transactional catalog changes.

mod aborted;
pub(crate) mod catmerge;
mod bulklocks;
mod wkey;
use wkey::{WK, WKey};
pub mod limits;
pub mod locks;
pub mod multixact;
pub mod procs;
pub mod sharedlocks;
mod sink;
pub(crate) mod spill;
pub mod ssi;
pub mod toast;
pub mod twophase;
pub mod unchanged;
pub mod watch;
pub mod xids;

use crate::catalog::{Catalog, Sequence, persist};
use crate::error::{Error, Result, code};
use crate::storage::{SnapshotPin, Store};
use crate::{bail, err};
use bytes::Bytes;
use locks::{LockManager, LockMode, RowLockMode, WaitPolicy, Waits};
use parking_lot::{Mutex, RwLock};
use sink::Sink;
use spill::{Ent, LATEST, Runs};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Reserved keyspace (table oid 0): the catalog's header record (its objects' records are
/// under `persist::RECORD_PREFIX`).
pub const CATALOG_KEY: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 1];
/// The WAL writer's delay for a commit of MultiXact state alone (wal_writer_delay's default).
const STATE_ONLY_DELAY_MS: u64 = 200;
const SEQ_PREFIX: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 2];

/// Write buffers spilled to disk so far (`txn::spill`), for tests.
pub static TXN_SPILLS: AtomicUsize = AtomicUsize::new(0);

/// Runs written from bulk loads' sinks (`Txn::open_sink`), for tests.
pub static SINK_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Runs of a statement's deferred deletes (`Txn::defer_entry_delete`), for tests.
pub static DELETE_RUNS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

impl Isolation {
    pub fn name(&self) -> &'static str {
        match self {
            Isolation::ReadUncommitted => "read uncommitted",
            Isolation::ReadCommitted => "read committed",
            Isolation::RepeatableRead => "repeatable read",
            Isolation::Serializable => "serializable",
        }
    }

    pub fn parse(s: &str) -> Option<Isolation> {
        Some(match s.to_ascii_lowercase().as_str() {
            "read uncommitted" => Isolation::ReadUncommitted,
            "read committed" => Isolation::ReadCommitted,
            "repeatable read" => Isolation::RepeatableRead,
            "serializable" => Isolation::Serializable,
            _ => return None,
        })
    }

    /// Whether one snapshot covers the whole transaction.
    pub fn txn_snapshot(&self) -> bool {
        matches!(self, Isolation::RepeatableRead | Isolation::Serializable)
    }
}

/// In-memory sequence state: values are handed out from a range already made durable.
/// The CACHE of a table's hidden row id sequence (`rowid_sequence`): values are logged
/// ahead this many at a time.
pub const ROWID_CACHE: i64 = 1024;

/// A sequence's tuple, and how far its values are logged.
#[derive(Clone)]
pub struct SeqState {
    /// Last value returned (or the start, if not called yet).
    last: i64,
    is_called: bool,
    /// Values up to here are logged; beyond it we must log a new chunk first.
    logged_to: i64,
    /// The sequence tuple's log_cnt as Postgres keeps it (values logged ahead, 32 a time).
    log_cnt: i64,
    /// The store timestamp of the record that logged `logged_to` (0: none yet).
    logged_ts: u64,
    /// Which file this is the state of (`new_file_id`): values a session cached of another
    /// are not its. The catalog's file number can't tell: a transaction's own catalog has it
    /// only once the statement ends, and another's not while it is pinned.
    file: u64,
}

/// The new files a transaction gave sequences (ALTER SEQUENCE, TRUNCATE ... RESTART IDENTITY:
/// `new_seq_file`). Its own nextval and setval use them, others read the committed file (and
/// wait for the lock to draw). The commit writes them with the rest, so a rollback or a crash
/// before it leaves the committed file as it was.
#[derive(Default)]
struct SeqFiles {
    files: crate::exec::fasthash::HashMap<u32, SeqState>,
    /// What `files` held before each new file, for a rollback to a savepoint.
    undo: Vec<(u32, Option<SeqState>)>,
    /// Prepared: the sequences whose new files' records are among the transaction's writes.
    prepared: Vec<u32>,
}

/// Which catalog a statement looks things up in (`TxnState::catalog_seen`).
#[derive(Clone, Copy, PartialEq)]
pub enum CatalogSeen {
    /// The committed one the statement keeps, another once a lock it took let a change in.
    Statement(*const Catalog),
    /// The committed one as it moves on, by its generation.
    Committed(u64),
    /// The transaction's own, by its version: a new one with each DDL statement, and once a lock
    /// or a statement's start let others' changes in.
    Own(u64),
}

fn new_file_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl SeqState {
    /// Its next value. `log` puts a record of the values up to its argument in the WAL and
    /// returns its timestamp (0: nothing to wait for).
    fn advance(&mut self, seq: &Sequence, log: &mut dyn FnMut(i64) -> Result<u64>) -> Result<i64> {
        let next = if self.is_called {
            self.last.checked_add(seq.increment).unwrap_or(i64::MAX)
        } else {
            self.last
        };
        let wraps = next > seq.max
            || next < seq.min
            || (self.is_called && self.last.checked_add(seq.increment).is_none());
        let next = if wraps {
            if !seq.cycle {
                let which = if seq.increment > 0 {
                    "maximum"
                } else {
                    "minimum"
                };
                let limit = if seq.increment > 0 { seq.max } else { seq.min };
                bail!(
                    SEQUENCE_GENERATOR_LIMIT_EXCEEDED,
                    "nextval: reached {which} value of sequence \"{}\" ({limit})",
                    seq.name
                );
            }
            if seq.increment > 0 { seq.min } else { seq.max }
        } else {
            next
        };
        // Log ahead in chunks so most calls don't write. The first value after a restart or
        // setval(…, false) always does: their record names it as the next one still. So does
        // the first after a wrap, on the other side of what is logged.
        let past_logged = !self.is_called
            || wraps
            || if seq.increment > 0 {
                next > self.logged_to
            } else {
                next < self.logged_to
            };
        if past_logged {
            let chunk = seq.increment.saturating_mul(32.max(seq.cache));
            let mut to = next.saturating_add(chunk - seq.increment);
            to = to.clamp(seq.min, seq.max);
            self.logged_ts = log(to)?;
            self.logged_to = to;
        }
        // nextval_internal: a fresh sequence, or one whose logged values ran out, logs
        // SEQ_LOG_VALS (32) ahead. An unlogged one's page has no LSN: it always does.
        let fetch = seq.cache.max(1);
        self.log_cnt = if self.log_cnt < fetch || !self.is_called || seq.unlogged == Some(true) {
            32
        } else {
            self.log_cnt - fetch
        };
        self.last = next;
        self.is_called = true;
        Ok(next)
    }

    /// Up to `n` values at once (CACHE n; fewer where it reaches its limit).
    fn advance_batch(&mut self, seq: &Sequence, n: i64, log: &mut dyn FnMut(i64) -> Result<u64>) -> Result<Vec<i64>> {
        let (log_before, called_before) = (self.log_cnt, self.is_called);
        let mut out = vec![self.advance(seq, log)?];
        while (out.len() as i64) < n {
            match self.advance(seq, log) {
                Ok(v) => out.push(v),
                Err(_) => break,
            }
        }
        self.log_cnt = if log_before < n || !called_before || seq.unlogged == Some(true) { 32 } else { log_before - n };
        Ok(out)
    }

    /// setval's state, in the same file. The caller logs it.
    fn set(&self, seq: &Sequence, value: i64, is_called: bool) -> Result<SeqState> {
        if value < seq.min || value > seq.max {
            bail!(
                NUMERIC_VALUE_OUT_OF_RANGE,
                "setval: value {value} is out of bounds for sequence \"{}\" ({}..{})",
                seq.name,
                seq.min,
                seq.max
            );
        }
        Ok(SeqState { last: value, is_called, logged_to: value, log_cnt: 0, logged_ts: 0, file: self.file })
    }

    /// The record that makes it current: its exact position, nothing logged ahead.
    fn record(&self, oid: u32) -> (Vec<u8>, Option<Bytes>) {
        (Database::seq_key(oid), Some(Database::seq_value(self.last, self.is_called)))
    }
}

/// What is known of a proc array slot's temporary schema in a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TempSchema {
    /// A session has it, or is emptying it: nobody else touches it.
    Held,
    /// Nobody has it, and it was empty when the catalog had this version.
    EmptyAt(u64),
}

/// (Aligned: the `Arc`'s counts, which sessions write as they take and drop references,
/// are on a line of their own, not on the one with its first fields.)
#[repr(align(128))]
pub struct Database {
    pub name: String,
    pub oid: u32,
    /// Unique among the databases this process opened (oids aren't: every engine, every
    /// store opened apart hands them out from the same start). What per-database state kept
    /// outside the database is keyed by.
    pub instance: u64,
    pub store: Arc<Store>,
    /// Held while the database is brought up to this build's formats, before its first session
    /// (`Engine::upgrade_names`, `upgrade_index_keys`): logins of this database wait for it, no other's.
    pub upgrading: Mutex<()>,
    /// `ddl::ri_oids::checked`.
    pub ri_oids_checked: AtomicBool,
    catalog: crate::published::Published<Catalog>,
    pub locks: LockManager,
    /// Its serializable transactions' predicate locks and rw-conflicts.
    pub ssi: ssi::Ssi,
    /// Rows an UPDATE moved to another partition, by data key, with the commit time of the
    /// move (the deletion that left the old partition): what a transaction waiting for one
    /// learns (Postgres's moved-partitions ctid).
    pub moved: Mutex<HashMap<Vec<u8>, u64>>,
    /// Writes to tables structures are derived from, logged as they commit (`watch`).
    pub watch: watch::Watch,
    /// Indexes whose entries older snapshots can't read (`IndexSince`).
    pub index_since: IndexSince,
    /// Big tables' measures, for VACUUM to skip those nothing changed since (`unchanged`).
    pub unchanged: unchanged::Unchanged,
    /// Its MultiXactIds (`multixact`): PostgreSQL's are the cluster's; a database's own here,
    /// kept with the rows whose xmax names them.
    pub multis: Mutex<multixact::MultiXacts>,
    /// (The fast hasher: a load's row ids are each a lookup here.)
    seqs: Mutex<crate::exec::fasthash::HashMap<u32, SeqState>>,
    /// (On a cache line of its own: every transaction takes an id, and what the statements
    /// read of the database sits next to it.)
    next_txn: crate::counter::Padded<AtomicU64>,
    /// Open sessions; the engine closes a database once it reaches 0 and stays idle.
    pub sessions: AtomicUsize,
    /// Ended sessions still dropping their temporary objects; a new session's login waits
    /// for them, so its first statements don't race their catalog change.
    pub temp_cleanups: AtomicUsize,
    /// How many sessions of other databases hold this one while they wait here for a lock on a shared object
    /// (`sharedlocks`): they have no use for what is stored in it.
    pub waited_from: Mutex<usize>,
    /// Others have been let in (`Engine::open_db`). A failed sync before is a failed opening's, whose caller tries again.
    pub published: Arc<AtomicBool>,
    /// The temporary schemas (pg_temp_N) by proc array slot N. One that isn't here isn't known to be empty: none is as
    /// the database opens (`Session::own_schema_is_empty`).
    pub temp_slots: Mutex<std::collections::HashMap<i32, TempSchema>>,
    /// When it was last used (`touch`), in `active_clock`'s microseconds.
    last_active: AtomicU64,
    /// LISTEN / NOTIFY between this database's sessions.
    pub notify: crate::notify::Hub,
    /// Where lo_create(0) looks for a free large object oid next (Postgres's oid counter
    /// isn't transactional either).
    lo_oid: Mutex<u32>,
    /// The catalog version the last commit other than a shared-catalog update left.
    last_local: AtomicU64,
    /// Transaction ids: the engine's, shared by every database (`set_xids`, once, as the
    /// database opens), else this database's own (`xids_local`). Read by every statement
    /// as a plain reference: a reference count of its own was a line every session wrote.
    xids: std::sync::OnceLock<Arc<xids::Xids>>,
    xids_local: Arc<xids::Xids>,
    /// Prepared transactions (the engine's registry, shared by every database).
    twophase: RwLock<Arc<twophase::TwoPhase>>,
    /// The modelled on-disk layout of tables and indexes (`exec::sizing`), locked per
    /// shard of tables.
    pub relfiles: crate::exec::sizing::Models,
    /// The cumulative statistics (`exec::pgstat`).
    pub pgstat: Mutex<crate::exec::pgstat::Shared>,
    /// `pgstat`'s `pruned_at`, readable without its lock (written with it, under it).
    pub pgstat_pruned_at: AtomicU64,
    /// System catalogs' rows generated for its sessions' statements, for the next ones that
    /// read them under the same catalog, roles, path and settings (`catalog::system::rows`).
    pub sys_rows: crate::catalog::system::SharedRows,
    /// When DETACH PARTITION ... CONCURRENTLY's first transaction committed, by partition
    /// (a marked partition missing here was marked before this process opened the
    /// database: every snapshot sees it). `u64::MAX` while that commit is under way.
    pub detach_marks: Mutex<HashMap<u32, u64>>,
    /// SP-GiST quad_point_ops indexes' root leaf pages as PostgreSQL has them, by index and
    /// its filenode (`exec::dml::SpgistRoot`): what rollback doesn't undo.
    pub spgist_roots: Mutex<HashMap<(u32, u32), crate::exec::dml::SpgistRoot>>,
    /// Catalog views leaving out partitions pending detach (`Catalog::detach_view`) made for
    /// the current catalog: (its version, what they leave out, routing_full, the view).
    detach_views: Mutex<Vec<DetachViewEntry>>,
    /// The catalog of the last commit appended to the WAL and not published yet, with its
    /// commit timestamp (`Store::commit_grouped`): what the next DDL commit checks against
    /// and merges onto (`latest_catalog`), published once that commit is durable.
    pending: Mutex<Option<(u64, Arc<Catalog>)>>,
    /// The commit timestamp of the catalog published last (an earlier commit's, published
    /// after it, doesn't replace it).
    published_ts: AtomicU64,
    /// The change stream's state (`repl::log`).
    pub log: crate::repl::log::DbLog,
    /// The cluster's replication state (WAL positions, slots), when it has one.
    repl: RwLock<Option<Arc<crate::repl::Repl>>>,
}

/// How many views of catalogs with a pending detach are kept (`Database::detach_views`).
const DETACH_VIEWS: usize = 16;

type DetachViewEntry = (u64, Vec<(u32, u32)>, bool, Arc<Catalog>);

/// Its indexes' caches (`index_am::evict_database`) go with it: they hold its store, and an
/// hnsw index's graph or an ivfflat index's lists every entry, which a database the engine
/// closed (idle, dropped, renamed) kept in memory until an index was loaded again.
impl Drop for Database {
    fn drop(&mut self) {
        crate::ext::index_am::evict_database(self.instance);
    }
}

impl Database {
    /// TruncateMultiXact of this database's multis (`MultiXacts::truncate`): the records of
    /// the multis that went are deleted, but the last one made (it gives the next id when the
    /// database opens), and the oldest one left is kept (`multixact::oldest_key`).
    pub fn truncate_multis(&self, own: u32, others: Option<u64>) {
        let mut m = self.multis.lock();
        let Some(gone) = m.truncate(own, others) else {
            return;
        };
        let last = m.next.wrapping_sub(1);
        let mut w: Vec<(Vec<u8>, Option<Bytes>)> =
            vec![(multixact::oldest_key(), Some(Bytes::copy_from_slice(&m.oldest.to_be_bytes())))];
        w.extend(gone.filter(|&x| x != last).map(|x| (multixact::multi_key(x), None)));
        drop(m);
        let _ = self.store.commit_async(w, |_, _| Ok(()), STATE_ONLY_DELAY_MS);
    }

    pub fn open(name: &str, oid: u32, store: Arc<Store>, owner: &str) -> Result<Arc<Database>> {
        let ts = store.visible_ts();
        let catalog = match store.get(CATALOG_KEY, ts)? {
            Some(b) => {
                // (Records of the maps read on demand are read at the latest commit: a
                // group or bucket is read before a commit changes it, `pmap::GroupData`.)
                let read: crate::catalog::pmap::Reader = {
                    let store = store.clone();
                    Arc::new(move |from: &[u8], to: &[u8]| {
                        let ts = store.visible_ts();
                        store.scan(from, to, ts).collect::<Result<Vec<_>>>()
                    })
                };
                let stored = persist::load(&b, read)?;
                let mut c = stored.clone();
                if c.catalog_format < 4 {
                    // Stored in an older format (a single value before format 1; before
                    // format 4 without its indexes): every record rewritten, in one commit,
                    // after the upgrades of objects stored before their oids.
                    c.reindex();
                    c.catalog_format = persist::RECORDS_FORMAT;
                    store.commit(persist::writes_new(&c)?, |_| Ok(()))?;
                } else {
                    // Format 4 had no relation directory records: made from every relation
                    // entry once, and stored with the header in the commit below (one WAL
                    // record: a crash leaves format 4 whole or format 5 whole).
                    if c.catalog_format == 4 {
                        crate::catalog::reldir::fill(&mut c);
                        c.catalog_format = persist::RECORDS_FORMAT;
                    }
                    // What `open_upgrades` brought up to date is stored now: later commits
                    // write only what they change.
                    c.open_upgrades();
                    let mut w = persist::changed(&stored, &c)?;
                    // (A header stored before the tables index counted temporary tables:
                    // counted once, and the header stored with the count.)
                    if c.tables.ix().rows.temporary < 0 {
                        let n = c.tables.values().filter(|t| t.temporary).count() as i64;
                        c.tables.parts_mut().1.rows.temporary = n;
                        if w.is_empty() {
                            w = persist::header_writes(&c)?;
                        }
                    }
                    if !w.is_empty() {
                        store.commit(w, |_| Ok(()))?;
                    }
                }
                c
            }
            None => {
                let c = Catalog::bootstrap(owner);
                store.commit(persist::writes_new(&c)?, |_| Ok(()))?;
                c
            }
        };
        let (from, to) = crate::catalog::stored_ix::relation_name_range();
        for k in store.legacy_prefixes(&[twophase::record_range(), (&from, &to)])? {
            if let Some(gid) = k.strip_prefix(twophase::PREFIX).and_then(|b| std::str::from_utf8(b).ok()) {
                tracing::warn!(database = ?name, ?gid, "legacy prefix key: verify prepared transaction outcome before finishing it");
            } else if let Some((oid, relation)) = crate::catalog::stored_ix::relation_name_key(&k) {
                tracing::warn!(database = ?name, schema = ?catalog.schema_name(oid), ?relation, "legacy prefix key: verify relation against backup");
            }
        }
        // Its own oid counter until it joins a cluster's (`set_oids`): like Postgres's, it
        // never goes back, so oids a failed statement took aren't handed out again.
        let mut catalog = catalog;
        catalog.oids = Some(Arc::new(crate::catalog::shared::OidGen::new(
            catalog.next_oid,
            |_| true,
        )));
        catalog.freeze();
        let version = catalog.version;
        // (Counted by the tables map's index, `RelRows::temporary`: a scan of every table
        // parsed them all at the open, 0.6 s and 470 MB at 100,000 tables, which catalog
        // format 4 reads on demand.)
        debug_assert!(
            catalog.tables.len() > 2_000
                || (catalog.tables.ix().rows.temporary > 0) == catalog.tables.values().any(|t| t.temporary)
        );
        // Its MultiXactIds: the last one made, and its members and the others' read as asked.
        let multis = {
            let ts = store.visible_ts();
            let last = match store.scan_rev(multixact::MULTI_PREFIX, &multixact::MULTI_END, ts).next() {
                Some(r) => {
                    let (k, v) = r?;
                    k.get(8..12)
                        .and_then(|b| Some((u32::from_be_bytes(b.try_into().ok()?), multixact::decode_multi(&v)?.1)))
                }
                None => None,
            };
            let oldest = store
                .get(&multixact::oldest_key(), ts)?
                .and_then(|v| Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?)));
            let s = store.clone();
            multixact::MultiXacts::restored(
                last,
                oldest,
                Box::new(move |m| {
                    let v = s.get(&multixact::multi_key(m), s.visible_ts()).ok()??;
                    let (mark, _, members) = multixact::decode_multi(&v)?;
                    Some((mark, members))
                }),
            )
        };
        static INSTANCES: AtomicU64 = AtomicU64::new(1);
        Ok(Arc::new(Database {
            name: name.to_string(),
            oid,
            instance: INSTANCES.fetch_add(1, Ordering::Relaxed),
            store,
            upgrading: Mutex::new(()),
            ri_oids_checked: AtomicBool::new(false),
            catalog: crate::published::Published::new(Arc::new(catalog)),
            locks: LockManager::default(),
            ssi: Default::default(),
            moved: Mutex::new(HashMap::new()),
            watch: Default::default(),
            index_since: Default::default(),
            unchanged: Default::default(),
            multis: Mutex::new(multis),
            seqs: Mutex::new(Default::default()),
            next_txn: crate::counter::Padded(AtomicU64::new(1)),
            sessions: AtomicUsize::new(0),
            temp_cleanups: AtomicUsize::new(0),
            waited_from: Mutex::new(0),
            published: Default::default(),
            temp_slots: Default::default(),
            last_active: AtomicU64::new(active_clock()),
            notify: Default::default(),
            lo_oid: Mutex::new(0),
            last_local: AtomicU64::new(version),
            xids: std::sync::OnceLock::new(),
            xids_local: Arc::new(xids::Xids::local()),
            twophase: RwLock::new(Arc::new(twophase::TwoPhase::local())),
            relfiles: Default::default(),
            pgstat: Mutex::new(Default::default()),
            pgstat_pruned_at: AtomicU64::new(0),
            sys_rows: Default::default(),
            detach_marks: Mutex::new(HashMap::new()),
            spgist_roots: Mutex::new(HashMap::new()),
            detach_views: Mutex::new(Vec::new()),
            pending: Mutex::new(None),
            published_ts: AtomicU64::new(0),
            log: Default::default(),
            repl: RwLock::new(None),
        }))
    }

    /// As in MinimumActiveBackends this is a hint. Backends may come
    /// and go while the WAL leader counts them, one database at a time.
    pub(crate) fn enough_siblings(dbs: &[Arc<Database>], me: u64, mut minimum: u32) -> bool {
        for db in dbs {
            if minimum == 0 {
                break;
            }
            minimum -= db.locks.commit_siblings(me, minimum);
        }
        minimum == 0
    }

    /// Take part in the cluster's WAL positions and slots (`repl`).
    pub fn set_repl(&self, r: Arc<crate::repl::Repl>) {
        *self.repl.write() = Some(r);
    }

    pub fn repl(&self) -> Option<Arc<crate::repl::Repl>> {
        self.repl.read().clone()
    }

    /// `base` without the partitions pending detach whose marks a snapshot taken at
    /// `snapshot_ts` sees. `routing_full`: insert routing keeps them all (a snapshot
    /// transaction's).
    fn detach_view(&self, base: Arc<Catalog>, snapshot_ts: u64, routing_full: bool) -> Arc<Catalog> {
        let omitted: Vec<(u32, u32)> = {
            let marks = self.detach_marks.lock();
            base.detach_pending()
                .into_iter()
                .filter(|(_, p)| marks.get(p).is_none_or(|ts| *ts <= snapshot_ts))
                .collect()
        };
        if omitted.is_empty() {
            return base;
        }
        let mut views = self.detach_views.lock();
        if let Some(v) = views.iter().find(|v| v.0 == base.version && v.1 == omitted && v.2 == routing_full) {
            return v.3.clone();
        }
        // (The last few: sessions whose statements began before and after others' DDL read views of different catalogs.)
        if views.len() == DETACH_VIEWS {
            views.remove(0);
        }
        let mut c = base.detach_view(omitted.clone(), routing_full);
        c.freeze();
        let c = Arc::new(c);
        views.push((base.version, omitted, routing_full, c.clone()));
        c
    }

    /// The detach of partition `oid` isn't pending any more, or not marked after all.
    pub fn unmark_detach(&self, oid: u32) {
        self.detach_marks.lock().remove(&oid);
        self.detach_views.lock().clear();
    }

    /// Allocate oids from the cluster's counter.
    pub fn set_oids(&self, g: Arc<crate::catalog::shared::OidGen>) {
        let mut w = self.catalog.write();
        let mut c = (**w).clone();
        c.oids = Some(g);
        c.freeze();
        *w = Arc::new(c);
    }

    /// The database's locale (its pg_database row's), which its catalogs carry from now on.
    pub fn set_locale(&self, l: Arc<crate::types::collation::DbDefault>) {
        let mut w = self.catalog.write();
        let mut c = (**w).clone();
        c.db_locale = Some(l);
        c.freeze();
        *w = Arc::new(c);
    }

    pub fn catalog(&self) -> Arc<Catalog> {
        self.catalog.load()
    }

    /// `f` of `catalog()`, without a reference of its own.
    pub fn with_catalog<R>(&self, f: impl FnOnce(&Arc<Catalog>) -> R) -> R {
        self.catalog.with(f)
    }

    /// Moves on whenever `catalog()` is replaced: equal generations, the same catalog.
    pub fn catalog_generation(&self) -> u64 {
        self.catalog.generation()
    }

    /// The catalog a commit's DDL is checked against and merged onto (under the store's
    /// commit lock): the last one appended to the WAL, published or not.
    pub(crate) fn latest_catalog(&self) -> Arc<Catalog> {
        let pending = self.pending.lock().as_ref().map(|(_, c)| c.clone());
        pending.unwrap_or_else(|| self.catalog())
    }

    /// Whether another transaction committed a write of `k` after `since`, which one whose snapshot is from
    /// then conflicts with. An index's entry doesn't count: whether its row changed, the row's own key
    /// tells. (An index made or rebuilt since writes the entries of rows as they were; a unique value's
    /// entry may have gone from a row that gave it up.) Nor MultiXact state: two lockers' records of one
    /// version don't conflict.
    fn overtaken(&self, store: &Store, k: &[u8], since: u64) -> Result<bool> {
        Ok(store.latest_version_ts(k)?.is_some_and(|ts| ts > since) && !multixact::is_state_key(k) && !self.index_entry(k))
    }

    #[cold]
    fn index_entry(&self, k: &[u8]) -> bool {
        let (Some(t), Some(i)) = (k.first_chunk::<4>(), k.get(4..8).and_then(|i| i.first_chunk::<4>())) else {
            return false;
        };
        let (table, id) = (u32::from_be_bytes(*t), u32::from_be_bytes(*i));
        let cat = self.latest_catalog();
        id != 0 && cat.index_table(table).is_some_and(|t| t.indexes.iter().chain(&t.pkey_index).any(|o| cat.indexes.get(o).is_some_and(|x| x.id == id)))
    }

    /// Catalog `c` of the commit at `ts` published, unless a later commit's is already.
    fn publish_catalog(&self, ts: u64, c: Arc<Catalog>) {
        {
            let mut w = self.catalog.write();
            if self.published_ts.load(Ordering::Acquire) <= ts {
                self.published_ts.store(ts, Ordering::Release);
                *w = c;
            }
        }
        let mut p = self.pending.lock();
        if p.as_ref().is_some_and(|(t, _)| *t <= ts) {
            *p = None;
        }
    }

    /// Hand out transaction ids from the cluster's counter.
    /// (Once, before the database is shared.)
    pub fn set_xids(&self, x: Arc<xids::Xids>) {
        let set = self.xids.set(x);
        debug_assert!(set.is_ok(), "a database's transaction ids are set once");
    }

    pub fn xids(&self) -> &Arc<xids::Xids> {
        self.xids.get().unwrap_or(&self.xids_local)
    }

    /// `f` of `xids()`.
    pub fn with_xids<R>(&self, f: impl FnOnce(&Arc<xids::Xids>) -> R) -> R {
        f(self.xids())
    }

    /// Take part in the cluster's prepared transactions.
    pub fn set_twophase(&self, t: Arc<twophase::TwoPhase>) {
        *self.twophase.write() = t;
    }

    pub fn twophase(&self) -> Arc<twophase::TwoPhase> {
        self.twophase.read().clone()
    }

    /// The prepared transactions whose state records this database's store holds, made again
    /// (`twophase::recover`) and registered; how many. Run when the database opens, after it
    /// joined the cluster's transaction ids and registry.
    /// `reset`: the unlogged relations reset as this open began (after a crash); prepared
    /// transactions' writes to them are dropped, from their state records too.
    pub fn recover_prepared(self: &Arc<Self>, reset: &[u32]) -> Result<usize> {
        let records = twophase::verified_records(self)?;
        let tp = self.twophase();
        let mut n = 0;
        let reset: std::collections::HashSet<u32> = reset.iter().copied().collect();
        // (A key's first 4 bytes are its relation's oid, as `index_prefix` writes it.)
        let dropped = |k: &[u8]| k.get(..4).is_some_and(|o| reset.contains(&u32::from_be_bytes(o.try_into().expect("4 bytes"))));
        // (Which ids are its own is known of every one before anything else is read: one that can't be is an error of the
        // server's start.)
        let mut ids = Vec::new();
        let next = self.xids().next();
        for (info, v) in &records {
            ids.push((info.clone(), twophase::sub_ids(info, v, next)?));
        }
        // (Those a ROLLBACK PREPARED is about, before one that can't be read ends the open: with their record in the change
        // stream, if they were in it.)
        for (info, v) in records.iter().filter(|r| tp.discarding(&r.0.gid)) {
            let mut txn = twophase::recover(self, info, &twophase::emptied(v)?)?;
            crate::repl::log::recovered(self, &mut txn, &info.gid, true)?;
            #[cfg(test)]
            if *twophase::FAIL_DISCARD.lock() == self.name {
                twophase::FAIL_DISCARD.lock().clear();
                self.store.fail_next_wal_sync();
            }
            crate::repl::log::rollback_prepared(self, &txn, info.removals().collect())?;
            txn.rollback();
            tp.remove(&info.gid);
            ids.retain(|x| x.0.gid != info.gid);
            tracing::warn!(database = %self.name, gid = %info.gid, xid = info.xid, "rolled back a prepared transaction without reading it");
        }
        for (info, mut v) in records {
            if !ids.iter().any(|x| x.0.gid == info.gid) {
                continue;
            }
            n += 1;
            let left = if reset.is_empty() { Ok(None) } else { twophase::without_writes(&v, dropped) };
            if let Ok(Some(f)) = &left {
                v = Bytes::copy_from_slice(f);
                self.store.commit(vec![(twophase::record_key(&info.gid), Some(v.clone()))], |_| Ok(()))?;
            }
            let mut txn = match left.and_then(|_| twophase::recover(self, &info, &v)) {
                Ok(txn) => txn,
                Err(e) => {
                    let e = Error::new(code::DATA_CORRUPTED, format!("prepared transaction \"{}\" of database \"{}\" can't be read: {}", info.gid, self.name, e.message))
                        .detail("The database stays closed, and its prepared transactions stay, until the server starts with a build that can read them.")
                        .hint(format!("Start the server with a build that can read it, the one that prepared it, to finish it there. Or give up what it did: ROLLBACK PREPARED '{}' by a superuser connected to another database.", info.gid.replace('\'', "''")));
                    tp.shut(self.oid, ids, &e, self.xids());
                    return Err(e);
                }
            };
            crate::repl::log::recovered(self, &mut txn, &info.gid, false)?;
            tp.recovered(info, txn);
        }
        tp.opened(self);
        Ok(n)
    }

    /// A large object oid to try: at least `floor`, past every one handed out before.
    pub fn next_lo_oid(&self, floor: u32) -> u32 {
        let mut n = self.lo_oid.lock();
        let o = (*n).max(floor);
        *n = o.wrapping_add(1);
        o
    }

    /// Used now: what `idle_for` measures from. (Written only when a millisecond passed
    /// since the last write, not at every statement of every session.)
    pub fn touch(&self) {
        let now = active_clock();
        if now.saturating_sub(self.last_active.load(Ordering::Relaxed)) >= 1000 {
            self.last_active.store(now, Ordering::Relaxed);
        }
    }

    /// How long since the database was last used (`touch`).
    pub fn idle_for(&self) -> Duration {
        Duration::from_micros(active_clock().saturating_sub(self.last_active.load(Ordering::Relaxed)))
    }

    pub fn begin(
        self: &Arc<Self>,
        isolation: Isolation,
        read_only: bool,
        cancel: Arc<AtomicBool>,
    ) -> Txn {
        self.begin_in(isolation, read_only, cancel, None, None)
    }

    /// `begin` for a session whose snapshot pins and xmins go in slots of its own
    /// (`Store::pin_slot`, `Xids::xmin_slot`).
    pub fn begin_in(
        self: &Arc<Self>,
        isolation: Isolation,
        read_only: bool,
        cancel: Arc<AtomicBool>,
        pin_slot: Option<Arc<crate::storage::PinSlot>>,
        xmin_slot: Option<Arc<xids::XminSlot>>,
    ) -> Txn {
        let id = self.next_txn.fetch_add(1, Ordering::Relaxed);
        let pin = match &pin_slot {
            Some(s) => self.store.pin_visible_in(s),
            None => self.store.pin_visible(),
        };
        let ts = pin.ts;
        let room = LockRoom::take();
        Txn::boxed(TxnState {
            id,
            xid: 0,
            mx: None,
            pin_slot,
            xmin_slot,
            db: self.clone(),
            isolation,
            read_only,
            snapshot_ts: ts,
            start_ts: ts,
            snapshot_fixed: false,
            first_snapshot: false,
            stmt_snapshot: false,
            _pin: Some(pin),
            xmin: None,
            writes: BTreeMap::new(),
            journal: Vec::new(),
            derived: HashMap::new(),
            journal_base: 0,
            runs: None,
            buf_bytes: 0,
            compact_rows: 0,
            rollbacks: 0,
            cid: 0,
            write_cid: 0,
            pg_cid: 0,
            pg_cid_used: false,
            combos: Vec::new(),
            sub_committed: Vec::new(),
            subxid_cache: Vec::new(),
            subxid_overflowed: false,
            catalog: None,
            catalog_base: None,
            catalog_base_cat: None,
            own_versions: None,
            undone: Default::default(),
            relcache: Vec::new(),
            read_catalog: None,
            locked_at: 0,
            locks_held: room.held,
            table_used: false,
            lock_journal: room.journal,
            shared_holds: Vec::new(),
            needs_roles: Vec::new(),
            fast_slot: std::sync::OnceLock::new(),
            row_locks: room.rows,
            unique_keys_taken: 0,
            xact_locks: room.xacts,
            spec_token: 0,
            savepoints: Vec::new(),
            cancel,
            limits: Default::default(),
            deadline: None,
            lock_peer: None,
            vxid: procs::Vxid::default(),
            backend_proc: None,
            wrote: false,
            seq_last: HashMap::new(),
            deferred: Vec::new(),
            deferred_triggers: Vec::new(),
            constraint_modes: HashMap::new(),
            all_deferred: None,
            notifies: Vec::new(),
            lo_descs: Vec::new(),
            publish: false,
            async_commit: None,
            seq_logged: Default::default(),
            commit_delay: Default::default(),
            new_storage: HashMap::new(),
            rekeyed: Vec::new(),
            layouts: Vec::new(),
            est_undo: Vec::new(),
            si_locks: Vec::new(),
            sxact: false,
            deferrable: false,
            moved_out: Vec::new(),
            seq_new: Default::default(),
            seq_drops: Vec::new(),
            pgstat: Default::default(),
            exported: false,
            prepared: false,
            log: None,
            copy_batch: None,
            entry_deletes: Vec::new(),
            entry_deletes_keys: Vec::new(),
            entry_deletes_owned: Vec::new(),
            entry_deletes_bytes: 0,
            entry_deletes_direct: None,
            entry_deletes_plain: false,
            patched: None,
            rewrite: None,
            rdels: Vec::new(),
            gen_fresh: true,
            sink: None,
            stale_segs: Vec::new(),
            loads: Vec::new(),
            held: None,
            loading: None,
            ddl_reads: None,
            refresh_from: LockMode::Share,
        })
    }

    fn seq_key(oid: u32) -> Vec<u8> {
        let mut k = SEQ_PREFIX.to_vec();
        k.extend_from_slice(&oid.to_be_bytes());
        k
    }

    fn load_seq(&self, seq: &Sequence) -> Result<SeqState> {
        // (The newest record: one logged ahead may not be visible yet.)
        Ok(match self.store.get_version(&Self::seq_key(seq.oid), LATEST)? {
            Some((logged_ts, Some(b))) if b.len() >= 9 => {
                let v = i64::from_le_bytes(b[0..8].try_into().unwrap());
                let called = b[8] != 0;
                // Everything up to v may have been handed out before a crash.
                SeqState {
                    last: v,
                    is_called: called,
                    logged_to: v,
                    log_cnt: 0,
                    logged_ts,
                    file: new_file_id(),
                }
            }
            _ => SeqState {
                last: seq.start,
                is_called: false,
                logged_to: seq.start - seq.increment,
                log_cnt: 0,
                logged_ts: 0,
                file: new_file_id(),
            },
        })
    }

    fn seq_value(value: i64, called: bool) -> Bytes {
        let mut b = value.to_le_bytes().to_vec();
        b.push(called as u8);
        Bytes::from(b)
    }

    fn log_seq(&self, oid: u32, value: i64, called: bool) -> Result<u64> {
        self.store.commit(vec![(Self::seq_key(oid), Some(Self::seq_value(value, called)))], |_| Ok(()))
    }

    /// nextval(): not transactional, like Postgres.
    pub fn nextval(&self, seq: &Sequence) -> Result<i64> {
        self.nextval_in(seq, None)
    }

    /// `nextval` for a transaction that flushes the value's record when it commits
    /// (`TxnState::seq_logged`), so no session waits for a sync under the sequences' lock.
    /// A commit using a value comes after its record in the WAL and is never durable
    /// without it. A value an aborted transaction drew may come again after a crash.
    pub(crate) fn nextval_logged(&self, seq: &Sequence, logged: &std::cell::Cell<u64>) -> Result<i64> {
        self.nextval_in(seq, Some(logged))
    }

    /// The transaction drew a value under the sequence record at `ts`: its commit flushes a
    /// record not durable yet, also another session's. (PostgreSQL's flushes only its own,
    /// so a value `SELECT nextval()` returned under another's can come again after a crash.)
    pub(crate) fn seq_drawn(&self, ts: u64, logged: &std::cell::Cell<u64>) {
        if ts > logged.get() && ts > self.store.durable_ts() {
            logged.set(ts);
        }
    }

    fn nextval_in(&self, seq: &Sequence, logged: Option<&std::cell::Cell<u64>>) -> Result<i64> {
        self.with_seq(seq, logged, |st, log| st.advance(seq, log))
    }

    /// `f` with the state of `seq`'s committed file, under the sequences' lock.
    fn with_seq<T>(
        &self,
        seq: &Sequence,
        logged: Option<&std::cell::Cell<u64>>,
        f: impl FnOnce(&mut SeqState, &mut dyn FnMut(i64) -> Result<u64>) -> Result<T>,
    ) -> Result<T> {
        self.store.check_fence()?;
        let mut seqs = self.seqs.lock();
        if let std::collections::hash_map::Entry::Vacant(e) = seqs.entry(seq.oid) {
            e.insert(self.load_seq(seq)?);
        }
        let st = seqs.get_mut(&seq.oid).unwrap();
        let r = f(st, &mut |to| match logged {
            Some(_) => self.store.log_unwaited(Self::seq_key(seq.oid), Self::seq_value(to, true)),
            None => self.log_seq(seq.oid, to, true),
        })?;
        if let Some(l) = logged {
            self.seq_drawn(st.logged_ts, l);
        }
        Ok(r)
    }

    /// `nextval(seq())` of a sequence counting up by one (a table's hidden row ids): while
    /// the next value is among those already logged ahead, taken without building the
    /// sequence's definition or writing anything (as `nextval` would take it).
    pub fn nextval_by_one(&self, oid: u32, seq: impl FnOnce() -> Sequence) -> Result<i64> {
        {
            let mut seqs = self.seqs.lock();
            if let Some(st) = seqs.get_mut(&oid)
                && st.is_called
                && st.last < st.logged_to
            {
                st.last += 1;
                st.log_cnt = if st.log_cnt < ROWID_CACHE {
                    32
                } else {
                    st.log_cnt - ROWID_CACHE
                };
                return Ok(st.last);
            }
        }
        let mut seq = seq();
        debug_assert!(seq.increment == 1 && seq.cache == ROWID_CACHE && seq.max == i64::MAX);
        // Each chunk logged is a store commit: a big table's ids are logged further ahead, a
        // 16th of those handed out so far (at most 65,536), so a 1M-row load commits ~40
        // times instead of ~1,000. (Ids are hidden; a crash only skips the rest of a chunk.)
        let last = self.seqs.lock().get(&oid).map_or(0, |s| s.last);
        seq.cache = (last / 16).clamp(ROWID_CACHE, 1 << 16);
        self.nextval(&seq)
    }

    /// `nextval_by_one` taken `n` times, the values pushed to `out`: those logged ahead
    /// already under one lock.
    pub fn nextval_by_one_n(&self, oid: u32, n: usize, seq: impl Fn() -> Sequence, out: &mut Vec<i64>) -> Result<()> {
        let end = out.len() + n;
        while out.len() < end {
            {
                let mut seqs = self.seqs.lock();
                if let Some(st) = seqs.get_mut(&oid)
                    && st.is_called
                {
                    while out.len() < end && st.last < st.logged_to {
                        st.last += 1;
                        st.log_cnt = if st.log_cnt < ROWID_CACHE { 32 } else { st.log_cnt - ROWID_CACHE };
                        out.push(st.last);
                    }
                }
            }
            if out.len() < end {
                out.push(self.nextval_by_one(oid, &seq)?);
            }
        }
        Ok(())
    }

    /// nextval() of a sequence with CACHE n: up to n values taken at once (fewer where
    /// it reaches its limit), the session handing out the rest.
    pub(crate) fn nextval_batch(&self, seq: &Sequence, n: i64, logged: &std::cell::Cell<u64>) -> Result<(u64, Vec<i64>)> {
        self.with_seq(seq, Some(logged), |st, log| Ok((st.file, st.advance_batch(seq, n, log)?)))
    }

    pub fn setval(&self, seq: &Sequence, value: i64, is_called: bool) -> Result<()> {
        let mut seqs = self.seqs.lock();
        if let std::collections::hash_map::Entry::Vacant(e) = seqs.entry(seq.oid) {
            e.insert(self.load_seq(seq)?);
        }
        let st = seqs.get_mut(&seq.oid).unwrap();
        let mut set = st.set(seq, value, is_called)?;
        set.logged_ts = self.log_seq(seq.oid, value, is_called)?;
        *st = set;
        Ok(())
    }

    /// (last_value, is_called) for `SELECT * FROM seq`.
    pub fn seq_state(&self, seq: &Sequence) -> Result<(i64, bool)> {
        let mut seqs = self.seqs.lock();
        if let std::collections::hash_map::Entry::Vacant(e) = seqs.entry(seq.oid) {
            e.insert(self.load_seq(seq)?);
        }
        let st = &seqs[&seq.oid];
        Ok((st.last, st.is_called))
    }

    /// Its committed file's state now.
    fn seq_committed(&self, seq: &Sequence) -> Result<SeqState> {
        let mut seqs = self.seqs.lock();
        if let std::collections::hash_map::Entry::Vacant(e) = seqs.entry(seq.oid) {
            e.insert(self.load_seq(seq)?);
        }
        Ok(seqs[&seq.oid].clone())
    }

    /// A clean shutdown (`Engine::shutdown`, closing an idle database): the sequences'
    /// positions as they are, not as far as values were logged ahead, as Postgres's
    /// shutdown checkpoint writes their pages (only a crash skips values).
    pub fn persist_sequences(&self) -> Result<()> {
        let cat = self.catalog();
        let mut seqs = self.seqs.lock();
        for (oid, st) in seqs.iter_mut() {
            if st.logged_to != st.last && cat.sequences.contains_key(oid) {
                // (Not over a newer record: a commit's new file, which it is about to put
                // here, `finish_xid`.)
                let superseded = std::cell::Cell::new(false);
                let ts = self.store.commit_with(
                    vec![(Self::seq_key(*oid), Some(Self::seq_value(st.last, st.is_called)))],
                    |s, writes| {
                        if s.latest_version_ts(&Self::seq_key(*oid))?.unwrap_or(0) != st.logged_ts {
                            superseded.set(true);
                            writes.clear();
                        }
                        Ok(())
                    },
                    |_| {},
                )?;
                // (A session still running draws from here: its next value logs again.)
                if !superseded.get() {
                    (st.logged_to, st.logged_ts) = (st.last, ts);
                }
            }
        }
        Ok(())
    }

    /// Forget sequence state (CREATE, DROP).
    pub fn reset_seq(&self, oid: u32) -> Result<()> {
        let mut seqs = self.seqs.lock();
        seqs.remove(&oid);
        if self.store.get(&Self::seq_key(oid), LATEST)?.is_some() {
            self.store.commit(vec![(Self::seq_key(oid), None)], |_| Ok(()))?;
        }
        Ok(())
    }

    /// ResetUnloggedRelations, when the database first opens after a crash. Every unlogged
    /// table loses its rows and index entries, and unlogged sequences start over, which is
    /// what copying their init forks does. Runs before any session can see the database.
    /// Returns the relations reset.
    pub fn reset_unlogged(&self) -> Result<Vec<u32>> {
        let cat = self.catalog();
        let tables: Vec<u32> = cat.tables.values().filter(|t| t.unlogged && !t.temporary).map(|t| t.oid).collect();
        let seqs: Vec<u32> = (cat.sequences.values())
            .filter(|s| {
                let owner = || s.owned_by.and_then(|(t, _)| cat.tables.get(&t)).is_some_and(|t| t.unlogged);
                s.unlogged.unwrap_or_else(owner)
            })
            .map(|s| s.oid)
            .collect();
        for &oid in &tables {
            let start = crate::storage::keys::index_prefix(oid, 0);
            // (Rows, index entries and out-of-line values: `storage::toast`.)
            let end = crate::storage::keys::prefix_end(&crate::storage::toast::prefix(oid));
            loop {
                let ts = self.store.visible_ts();
                let batch: Vec<(Vec<u8>, Option<Bytes>)> = (self.store.scan_raw(&start, &end, ts))
                    .take(10_000)
                    .map(|e| e.map(|(k, _)| (k, None)))
                    .collect::<Result<_>>()?;
                if batch.is_empty() {
                    break;
                }
                self.store.commit(batch, |_| Ok(()))?;
            }
        }
        for &oid in &seqs {
            self.reset_seq(oid)?;
        }
        Ok(tables.into_iter().chain(seqs).collect())
    }
}

/// `TxnState::utility_snapshot`.
pub struct UtilitySnapshot {
    txn: u64,
    ts: u64,
    _pin: SnapshotPin,
}

struct Savepoint {
    name: String,
    journal_len: usize,
    /// The transaction's own catalog, and the one it was made from then.
    catalog: Option<(Arc<Catalog>, Arc<Catalog>)>,
    /// Heavyweight locks taken before it (`Txn::lock_journal`).
    lock_journal_len: usize,
    /// The subtransaction's lock id (its row locks' holder, its transaction lock).
    lock_id: u64,
    /// Lock ids of subtransactions released into this one.
    lock_ids: Vec<u64>,
    deferred: DeferredMark<DeferredFk>,
    deferred_triggers: DeferredMark<DeferredTrigger>,
    notifies_len: usize,
    modes: (HashMap<u32, bool>, Option<bool>),
    /// The subtransaction's own transaction id, given when it first writes (0: none yet).
    xid: u64,
    /// Ids of subtransactions released into this one (they end as it does).
    committed: Vec<u64>,
    seq_undo_len: usize,
    est_undo_len: usize,
    seq_drops_len: usize,
    /// The change stream's next record number when it was made (`repl::log::rolled_back_to`).
    log_seq: u32,
}

/// A savepoint's view of a deferred event queue: its length then, and, once SET CONSTRAINTS
/// has fired (removed) an event queued before the savepoint, a copy of the queue as it was,
/// so ROLLBACK TO can put the fired events back (AfterTriggerEndSubXact un-marks the events
/// fired since the subtransaction began). Until then the queue's first `len` events are the
/// savepoint's, and rolling back only truncates.
struct DeferredMark<T> {
    len: usize,
    saved: Option<Arc<[T]>>,
}

impl<T: Clone> DeferredMark<T> {
    fn new(queue: &[T]) -> Self {
        Self { len: queue.len(), saved: None }
    }

    /// ROLLBACK TO: the queue as it was at the savepoint.
    fn restore(&mut self, queue: &mut Vec<T>) {
        match self.saved.take() {
            Some(saved) => {
                queue.clear();
                queue.extend_from_slice(&saved[..self.len]);
            }
            None => queue.truncate(self.len),
        }
    }

    /// Remove the `due` events from `queue`, first saving it for the open savepoints
    /// (`marks`, newest first) whose events are among them, when `undoable`.
    fn take_due<'a>(
        queue: &mut Vec<T>,
        marks: impl Iterator<Item = &'a mut Self>,
        due: impl Fn(&T) -> bool,
        undoable: bool,
    ) -> Vec<T>
    where
        T: 'a,
    {
        // A mark not yet saved still has its events at the head of the queue, and an older
        // one's are a prefix of a newer one's: one copy, as long as the newest one's, serves
        // every mark with a due event in its prefix (a released savepoint's parent among
        // them). Events queued after a mark aren't its.
        let mut marks = marks.filter(|m| m.saved.is_none()).peekable();
        if undoable && let Some(newest) = marks.peek() {
            debug_assert!(newest.len <= queue.len(), "a live savepoint must retain its queue prefix");
            if let Some(first) = queue[..newest.len].iter().position(&due) {
                let saved = Arc::<[T]>::from(&queue[..newest.len]);
                for mark in marks.take_while(|m| m.len > first) {
                    mark.saved = Some(saved.clone());
                }
            }
        }
        let (now, keep) = std::mem::take(queue).into_iter().partition(due);
        *queue = keep;
        now
    }
}

/// Which trigger an event waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedTrigger {
    /// One made by CREATE CONSTRAINT TRIGGER, by its oid.
    Made(u32),
    /// A foreign key's (`DeferredTrigger::constraint`), by the function it runs. Its oid is made up from the constraint's and
    /// changes as DETACH and ATTACH PARTITION do what the key acts for: a check that waited was then not found, and
    /// COMMIT let the row through.
    Key(u32),
}

/// A deferred constraint trigger event, fired at COMMIT or SET CONSTRAINTS ... IMMEDIATE.
#[derive(Clone, Debug)]
pub struct DeferredTrigger {
    pub trigger: QueuedTrigger,
    /// The table it fires on, and the constraint SET CONSTRAINTS names it by (a constraint
    /// trigger's own oid, or a foreign key's).
    pub table: u32,
    pub constraint: u32,
    /// The new row's data key (empty: unknown), to skip rows gone since.
    pub key: Vec<u8>,
    pub event: u16,
    pub old: Option<Vec<crate::types::Value>>,
    pub new: Option<Vec<crate::types::Value>>,
    /// The role that queued it (the function runs as it).
    pub role: u32,
    /// The columns the UPDATE that queued it assigned (tg_updatedcols).
    pub set_cols: Vec<usize>,
}

/// A foreign-key check postponed to COMMIT (or SET CONSTRAINTS ... IMMEDIATE).
#[derive(Clone, Debug)]
pub struct DeferredFk {
    pub constraint: u32,
    /// The referencing table.
    pub table: u32,
    /// Child side: the new row's key must have a parent. Parent side: the old key must be unreferenced.
    pub parent_side: bool,
    pub values: Vec<crate::types::Value>,
    /// A deferrable unique or exclusion constraint's recheck of the row stored under this
    /// data key (the other fields then only name the constraint and table).
    pub recheck: Option<Vec<u8>>,
    /// The command that must recheck this row at statement end. None while deferred.
    pub stmt_cid: Option<u32>,
    /// The role that queued it, which the recheck runs as.
    pub role: u32,
}

/// A heavyweight lock key as a transaction keeps it: inline up to 24 bytes (a relation's,
/// a transaction's and most unique keys' locks), so taking one allocates nothing.
pub type LockKey = smallvec::SmallVec<[u8; 24]>;

/// Rows held back in the order they came (`TxnState::hold_rows`), their keys and values back to back in `data`.
#[derive(Default)]
struct HeldRows {
    data: Vec<u8>,
    /// Each row's offset, and its key's and value's lengths.
    rows: Vec<(usize, usize, usize)>,
    /// Those before this one have gone in.
    from: usize,
}

impl HeldRows {
    /// A row whose value is `head` then `rest`.
    fn push(&mut self, key: &[u8], head: &[u8], rest: &[u8]) {
        self.rows.push((self.data.len(), key.len(), head.len() + rest.len()));
        self.data.extend_from_slice(key);
        self.data.extend_from_slice(head);
        self.data.extend_from_slice(rest);
    }

    fn first(&self) -> Option<(&[u8], &[u8])> {
        let &(at, k, v) = self.rows.get(self.from)?;
        Some(self.data[at..at + k + v].split_at(k))
    }

    /// The first row has gone in. (After the last one the room is there for the next rows, unless one was very wide.)
    fn pop(&mut self) {
        self.from += 1;
        if self.from >= self.rows.len() {
            self.from = 0;
            self.rows.clear();
            self.data.clear();
            self.data.shrink_to(1 << 20);
        }
    }
}

/// A heavyweight lock a transaction holds: its key and mode.
pub type HeldLock = (LockKey, LockMode);

/// A `HeldLock` looked up by a borrowed key (hashes as the tuple does).
#[derive(Hash)]
struct HeldKey<'a>(&'a [u8], LockMode);

impl hashbrown::Equivalent<HeldLock> for HeldKey<'_> {
    fn equivalent(&self, k: &HeldLock) -> bool {
        self.0 == k.0.as_slice() && self.1 == k.1
    }
}

/// A transaction's MultiXact bookkeeping (`multixact`), made when it first needs any.
#[derive(Default)]
struct TxnMx {
    /// The multis it made or read, least recently used first (its MultiXact cache,
    /// mXactCache: a member set made again reuses its multi).
    cache: Vec<(u32, Arc<[multixact::Member]>)>,
    /// Its MultiXact state records (`put_state`), in the order written: committed with its
    /// writes, else on their own when it rolls back or prepares (no savepoint's rollback
    /// takes one back).
    state: Vec<(Vec<u8>, Option<Bytes>)>,
}

/// A transaction: its state (`TxnState`) behind a box, so the session and the commit move a
/// pointer, not the state's ~1.5 kB (copied three or four times a transaction before:
/// `ensure_txn`, `finish_txn`, the commit's calls); the box is kept by the thread when the
/// transaction ends and taken by its next one (`SPARE_TXN`).
pub struct Txn(std::mem::ManuallyDrop<Box<TxnState>>);

thread_local! {
    /// An ended transaction's box, its state dropped: the next one begun on the thread goes in it.
    static SPARE_TXN: std::cell::Cell<Option<Box<std::mem::MaybeUninit<TxnState>>>> = const { std::cell::Cell::new(None) };
}

impl Txn {
    fn boxed(state: TxnState) -> Txn {
        let spare = SPARE_TXN.try_with(|s| s.take()).ok().flatten();
        let mut b = spare.unwrap_or_else(Box::new_uninit);
        b.write(state);
        // SAFETY: written just now.
        Txn(std::mem::ManuallyDrop::new(unsafe { b.assume_init() }))
    }

    /// Commit (`TxnState::commit_in`); the transaction ends.
    pub fn commit(mut self) -> Result<u64> {
        self.commit_in()
    }

    /// Roll back (`TxnState::rollback_in`); the transaction ends.
    pub fn rollback(mut self) {
        self.rollback_in()
    }
}

impl std::ops::Deref for Txn {
    type Target = TxnState;
    fn deref(&self) -> &TxnState {
        &self.0
    }
}

impl std::ops::DerefMut for Txn {
    fn deref_mut(&mut self) -> &mut TxnState {
        &mut self.0
    }
}

/// `Txn::watch_exclusion`.
pub struct WatchedEntries {
    db: Arc<Database>,
    con: u32,
    /// How many entries had been made then.
    pub seen: u64,
}

impl Drop for WatchedEntries {
    fn drop(&mut self) {
        self.db.locks.unwatch_excl(self.con, self.seen);
    }
}

#[derive(Default)]
struct StorageChanges {
    /// Each enclosing replacement still needs cleanup on an outer abort.
    depths: smallvec::SmallVec<[usize; 1]>,
    /// rd_newRelfilelocatorSubid names the last depth until that change
    /// aborts. PostgreSQL then clears it even if an older depth survives.
    newest_valid: bool,
}

pub struct TxnState {
    /// Lock owner id (every transaction has one).
    pub id: u64,
    /// The Postgres transaction id, once it has one (0: none yet).
    xid: u64,
    /// Its MultiXact bookkeeping, once it has any (`TxnMx`).
    mx: Option<Box<TxnMx>>,
    /// Its session's slot for snapshot pins (`Database::begin_in`), if it has one.
    pin_slot: Option<Arc<crate::storage::PinSlot>>,
    /// Its session's slot for snapshot xmins, if it has one.
    xmin_slot: Option<Arc<xids::XminSlot>>,
    pub db: Arc<Database>,
    pub isolation: Isolation,
    pub read_only: bool,
    /// Snapshot of the current statement (READ COMMITTED) or of the transaction.
    snapshot_ts: u64,
    pub start_ts: u64,
    /// A transaction snapshot (REPEATABLE READ / SERIALIZABLE) was taken.
    snapshot_fixed: bool,
    /// A statement of the transaction took a snapshot (FirstSnapshotSet): its isolation,
    /// read-write mode and deferrability are fixed from then on.
    pub first_snapshot: bool,
    /// The running statement has a snapshot (Postgres's ActiveSnapshotSet): queries then
    /// leave out partitions whose pending detach it sees.
    stmt_snapshot: bool,
    _pin: Option<SnapshotPin>,
    /// The xmin of the snapshot held (the statement's in READ COMMITTED, the
    /// transaction's), as pruning and VACUUM see it held back.
    xmin: Option<xids::SnapshotXmin>,
    /// Buffered writes: each key's latest (`Ent`), since the last spill.
    writes: BTreeMap<WKey, Ent>,
    /// Undo log: (key, what the buffer held before), for savepoints and snapshots, since
    /// the last spill. A write's place in it (`journal_base` on) is its journal position.
    journal: Vec<(Vec<u8>, Option<Ent>)>,
    /// The journal position of `journal[0]`: writes before it were spilled to `runs`.
    journal_base: usize,
    /// Structures over this transaction's own writes (`exec::search`), by index: dropped by
    /// a savepoint rollback or a spill, past which the journal positions they read to mean
    /// nothing.
    pub derived: HashMap<u32, Box<dyn std::any::Any + Send>>,
    /// The writes spilled so far (`spill`), every version (None: none yet).
    runs: Option<Box<Runs>>,
    /// About how many bytes `writes` and `journal` hold.
    buf_bytes: usize,
    /// Rows locked one by one into the compact set so far.
    compact_rows: usize,
    /// ROLLBACK TO SAVEPOINTs so far: the journal was cut back (`Snap`).
    rollbacks: u64,
    /// The command counter (CommandCounterIncrement): the last command id handed out.
    cid: u32,
    /// The command id this transaction's writes are stamped with now (the running
    /// statement's).
    write_cid: u32,
    /// Postgres's command counter as tuples' cmin / cmax show it (currentCommandId): it
    /// moves on only past a command that used it (currentCommandIdUsed), where `cid`
    /// moves on for every statement.
    pg_cid: u32,
    pg_cid_used: bool,
    /// The combo command ids handed out (combocid.c): (cmin, cmax) by combo id.
    combos: Vec<(u32, u32)>,
    /// Ids of subtransactions released into the top level (committed with it).
    sub_committed: Vec<u64>,
    /// PGPROC caches the first 64 assigned subxids; overflow survives subtransaction abort.
    subxid_cache: Vec<u64>,
    subxid_overflowed: bool,
    catalog: Option<Arc<Catalog>>,
    /// Catalog version this transaction's DDL started from.
    catalog_base: Option<u64>,
    /// That catalog (what a commit after other DDL merges from: `catmerge`).
    catalog_base_cat: Option<Arc<Catalog>>,
    /// The versions its own catalogs have had: above the first, up to the second.
    own_versions: Option<(u64, u64)>,
    /// Those of the session's that were taken back.
    pub undone: Arc<crate::sql::binder::perms::Undone>,
    /// The tables whose relcache entry this transaction's DDL invalidated
    /// (`catalog::relcache_changes`): each session's insertion target for them is forgotten
    /// when it commits, this session's at once and when it ends either way.
    relcache: Vec<u32>,
    /// The catalog the running statement reads (`catalog`, while it has none of its own): the
    /// database's as it began, then as it is whenever the statement takes a new lock.
    read_catalog: Option<Arc<Catalog>>,
    /// The version of the catalog as the transaction was last granted a lock (or waited): what was
    /// read of a relation from one before that may be from before its lock (`Perms::over`).
    locked_at: u64,
    /// Heavyweight locks held, by key and mode, with the subtransaction depth that took them.
    locks_held: hashbrown::HashMap<HeldLock, usize>,
    /// Something went to the lock manager's main table (a lock off the fast path, a row lock,
    /// a key holder, its transaction id's lock): its end releases there. Without it, a
    /// transaction holding only fast-path locks ends without the main table's mutex.
    table_used: bool,
    /// The order they were taken in (released by ROLLBACK TO in reverse).
    lock_journal: Vec<HeldLock>,
    /// Those on shared objects that the other databases' lock managers hold for it.
    pub shared_holds: Vec<sharedlocks::SharedHold>,
    /// Of a prepared transaction found at a start: the roles that what it made refers to. (One prepared by
    /// a build without locks on them may find one gone.)
    pub needs_roles: Vec<u32>,
    /// Its backend's fast-path slot for weak relation locks (`locks::FastSlot`), once looked up.
    fast_slot: std::sync::OnceLock<Option<Arc<locks::FastSlot>>>,
    /// Rows locked (or written) here, with the depth that locked them.
    row_locks: Vec<(Vec<u8>, usize)>,
    /// Unique key locks taken the usual way (past `bulklocks::compact_after()`, plain ones go
    /// compact).
    unique_keys_taken: usize,
    /// Lock ids of the (sub)transactions here holding their transaction lock.
    xact_locks: Vec<u64>,
    /// The last speculative insertion token handed out (`begin_speculative`).
    spec_token: u32,
    savepoints: Vec<Savepoint>,
    pub cancel: Arc<AtomicBool>,
    /// lock_timeout, deadlock_timeout and transaction_timeout, which its session's settings keep (`Settings::start_limits`).
    pub limits: Arc<limits::Limits>,
    /// When the running statement times out (statement_timeout).
    pub deadline: Option<Instant>,
    /// The session's own lock owner (session-level advisory locks), whose locks don't
    /// conflict with this transaction's.
    pub lock_peer: Option<u64>,
    /// The virtual transaction id its backend gave it (`procs::Proc::begin`; a prepared
    /// transaction keeps it, as MarkAsPreparingGuts clones it).
    pub vxid: procs::Vxid,
    pub backend_proc: Option<Arc<procs::Proc>>,
    wrote: bool,
    /// currval() per sequence within this session's transaction.
    pub seq_last: HashMap<u32, i64>,
    /// Pending deferred constraint checks.
    pub deferred: Vec<DeferredFk>,
    /// Pending deferred constraint trigger events.
    pub deferred_triggers: Vec<DeferredTrigger>,
    /// SET CONSTRAINTS name ... per constraint oid (true = DEFERRED).
    pub constraint_modes: HashMap<u32, bool>,
    /// SET CONSTRAINTS ALL ...
    pub all_deferred: Option<bool>,
    /// NOTIFY (channel, payload)s, sent when the transaction commits.
    pub notifies: Vec<(String, String)>,
    /// Open large-object descriptors (lo_open), by descriptor number.
    pub lo_descs: Vec<Option<crate::largeobj::Desc>>,
    /// It only brings the cluster-wide catalogs up to date (another database changed them).
    pub publish: bool,
    /// Commit without waiting for the WAL fsync (`synchronous_commit = off`), the WAL
    /// writer's delay in ms (wal_writer_delay): `Store::commit_async`. None: synchronous.
    pub async_commit: Option<u64>,
    /// The newest sequence record not durable when it drew a value under it
    /// (`Database::seq_drawn`; 0: none). A synchronous commit flushes it even if the
    /// transaction wrote nothing, as the XID nextval_internal assigns makes
    /// RecordTransactionCommit do.
    pub(crate) seq_logged: std::cell::Cell<u64>,
    pub(crate) commit_delay: crate::storage::CommitDelay,
    /// Storage replacements (TRUNCATE, rewrite) by relation.
    new_storage: HashMap<u32, StorageChanges>,
    /// Relations whose rows an ALTER stored under new keys, their files the old ones (nothing
    /// PostgreSQL rewrites), and the nesting depth it ran at. Their models follow the new keys at
    /// once: an abort lays them out again from the rows, back under their old keys.
    rekeyed: Vec<(u32, usize)>,
    /// The models of a table whose rewrite is under way, row by row, and the nesting depth: an abort before its end puts them back
    /// (`sizing::detach`), as a rewrite that holds its rows has moved nothing until the last of them is made.
    layouts: Vec<(u32, usize, crate::exec::sizing::Detached)>,
    pub(crate) est_undo: Vec<crate::exec::sizing::estkeep::Replaced>,
    /// Heavyweight relation locks pg_locks shows this transaction holding (relation oid,
    /// mode name), for the operations that record theirs (statistics import).

    /// SSI predicate (SIRead) locks a serializable transaction's reads took, as pg_locks
    /// shows them: (relation, page, tuple); page and tuple None for a relation lock.
    pub si_locks: Vec<(u32, Option<u32>, Option<u16>)>,
    /// SSI tracks it (`ssi::Ssi::register`, when its snapshot is taken).
    sxact: bool,
    /// SERIALIZABLE READ ONLY DEFERRABLE: its snapshot waits to be safe.
    pub deferrable: bool,
    /// Rows it moved out of their partition (`Database::moved` once it commits).
    pub moved_out: Vec<Vec<u8>>,
    /// Sequences given a new file here. (None in most transactions: every one with a serial
    /// column's INSERT asks, and makes and drops the field.)
    seq_new: RefCell<Option<Box<SeqFiles>>>,
    /// Sequences dropped here, a table's hidden row ids' too: their state goes once the
    /// transaction commits (a rollback keeps it: a table whose DROP rolled back must not
    /// hand out its row ids again).
    pub seq_drops: Vec<u32>,
    /// The transactional statistics counts (`exec::pgstat`).
    pub pgstat: crate::exec::pgstat::XactStats,
    /// It exported snapshots (pg_export_snapshot), which go when it ends.
    exported: bool,
    /// A prepared transaction (PREPARE TRANSACTION): its commit checks ran when it prepared.
    prepared: bool,
    /// Its change stream log, while it logs its changes (`repl::log`): decided when it gets
    /// its transaction id.
    pub(crate) log: Option<Box<crate::repl::log::TxnLog>>,
    /// A COPY's multi-insert in progress: its command and batch (`repl::log::multi_insert`;
    /// set before the transaction has an id, so not in `log`).
    pub(crate) copy_batch: Option<(u32, u32)>,
    /// Index entries the running statement deleted, going in together at its end
    /// (`defer_entry_delete`): where each ends in `entry_deletes_keys`, which holds them
    /// one after the other, and those handed over as they were made; about how many bytes
    /// they hold.
    entry_deletes: Vec<(u32, u32)>,
    entry_deletes_keys: Vec<u8>,
    entry_deletes_owned: Vec<Vec<u8>>,
    entry_deletes_bytes: usize,
    /// How the statement's earlier batch of them went in (true: as a run).
    entry_deletes_direct: Option<bool>,
    /// The statement's runs of them get no filters (`plain_entry_deletes`).
    entry_deletes_plain: bool,
    /// A concurrent index build's changes of entries (`patch_entry`), and its commit leaves
    /// those out whose entry another commit wrote after this snapshot.
    patched: Option<(u64, std::collections::HashSet<Vec<u8>>)>,
    /// A table's rows as a bulk DELETE's scan wrote them again (`storage::rewrite`): given to
    /// the store with the commit, when the transaction's writes in the table are then that
    /// statement's deletions alone (`rewrite_runs`); dropped with it otherwise.
    rewrite: Option<crate::storage::rewrite::Prepared>,
    /// Key ranges it deleted whole (`delete_range`), each at its marker write's journal
    /// place: older versions in the range, its own and the store's, are gone from there on.
    rdels: Vec<crate::storage::rdel::RangeDel>,
    /// Every write since the last spill was fresh (`put_fresh`): the buffer's next run can
    /// be linked into the store at commit (`spill::Runs::take_linkable`).
    gen_fresh: bool,
    /// A bulk load's sink for its fresh writes, while open (`open_sink`).
    sink: Option<Box<Sink>>,
    /// The tables' and indexes' key prefixes (`seg_of`) the buffer holds writes of that
    /// aren't fresh, since the last spill: the buffer's writes in the others are linked at
    /// commit as a run of their own (`link_fresh_buffer`).
    stale_segs: Vec<[u8; 8]>,
    /// Loads into tables this transaction emptied, measured as they went in (`note_load`):
    /// kept at commit for VACUUM (`unchanged`); any other write to the table drops its own.
    loads: Vec<(u32, Box<unchanged::Load>)>,
    /// The load running (`start_load`): its table, the table's column types and virtual
    /// columns (as a measure sizes stored rows), and its measure so far.
    loading: Option<Box<Loading>>,
    /// A COPY's rows held until its multi-insert batch is placed in the heap's model
    /// (`hold_rows`): its table and the rows' keys and stored bytes, without their TIDs.
    held: Option<(u32, HeldRows)>,
    /// What DDL that read the newest committed rows left for the rest of the transaction,
    /// and the snapshot a DDL statement doing that set aside (`DdlReads`). (One box: a
    /// transaction's drop tests one pointer.)
    ddl_reads: Option<Box<DdlReads>>,
    /// The weakest lock mode whose grant makes the statement's snapshot newer
    /// (`lock_relation`): SHARE, or ACCESS SHARE while `begin_latest_reads` runs. (One
    /// compare of every lock a statement takes, its usual ones weaker than SHARE.)
    refresh_from: LockMode,
}

/// DDL reads a table as PostgreSQL's index builds (SnapshotAny: every tuple not dead to all,
/// `heapam_index_build_range_scan`) and rewrites (GetLatestSnapshot: `ATRewriteTable`,
/// `heapam_relation_copy_data`) do, whatever the isolation level: the newest committed rows
/// and the transaction's own, not its snapshot's. What that leaves a REPEATABLE READ or
/// SERIALIZABLE transaction:
#[derive(Default)]
struct DdlReads {
    /// Tables it rewrote from their newest rows under a lock no writer shares (`adopt_latest`):
    /// key range, the time read, the savepoint depth. Their rows as it sees them are its
    /// own writes from then on, so the commit's write-write check of keys there starts at
    /// that time, not at the transaction's snapshot (the writes it carried over aren't
    /// conflicts).
    adopted: Vec<(Vec<u8>, Vec<u8>, u64, usize)>,
    /// Indexes built from rows its snapshot doesn't see (or without rows it does): index oid,
    /// the time read, the savepoint depth. Its snapshot doesn't use them (as an index whose
    /// pg_index.indcheckxmin is set isn't, by a snapshot older than the index's row).
    stale: Vec<(u32, u64, usize)>,
    /// Indexes it gave new entry ranges (a new index, or new ids): older snapshots read no
    /// entries there, so once it commits they don't use them (`IndexSince`). Oid, depth.
    fresh: Vec<(u32, usize)>,
    /// Pins of the `adopted` times, which its later statements read those tables at.
    pins: Vec<SnapshotPin>,
    /// A DDL statement reading the newest committed rows (`begin_latest_reads`): the
    /// snapshot it set aside, given back at its end.
    latest: Option<(u64, Option<SnapshotPin>)>,
    /// Tables CLUSTER rewrote while the snapshot missed changes to them (`RewriteView`).
    views: Vec<RewriteView>,
}

impl DdlReads {
    /// Nothing left for the rest of the transaction, and no statement reading the newest rows.
    fn is_empty(&self) -> bool {
        self.adopted.is_empty()
            && self.stale.is_empty()
            && self.fresh.is_empty()
            && self.pins.is_empty()
            && self.latest.is_none()
            && self.views.is_empty()
    }
}

/// CLUSTER in a REPEATABLE READ or SERIALIZABLE transaction whose snapshot misses changes to
/// the table: PostgreSQL's copy (`heapam_relation_copy_for_cluster`) keeps every tuple not dead
/// to all with its xmin and xmax, so afterwards the transaction still sees its snapshot's rows
/// (in the new order), and its UPDATE, DELETE or row lock of one changed since fails with
/// 40001, while the commit leaves the newest rows. roll's copy is the transaction's own writes:
/// it writes its snapshot's rows, and the rows committed after its snapshot under the new
/// keys they take in that order go in at the commit (`session::rewrite_view`), with their
/// index entries; the rows its snapshot sees that are gone or changed since go out then.
pub struct RewriteView {
    pub table: u32,
    /// The new keys of the rows only the snapshot sees: true, changed since (an update);
    /// false, deleted since.
    pub gone: HashMap<Vec<u8>, bool>,
    /// The rows committed after the snapshot, held out of the write buffer until the commit.
    pub puts: Arc<[RewritePut]>,
    /// The savepoint depth it was made at, and the one it was put in at (it stays here
    /// while a savepoint rollback could undo that).
    depth: usize,
    applied: Option<usize>,
}

/// A row of `RewriteView::puts`: its new key, its values, and what is stored for it (the row
/// and its out-of-line values).
pub struct RewritePut {
    pub key: Vec<u8>,
    pub row: Vec<crate::types::Value>,
    pub kvs: Vec<(Vec<u8>, Bytes)>,
}

/// Indexes whose entries were all made by a commit (a new index, or an index with new
/// entry ids), with that commit's time: a snapshot older than it reads none of them, so
/// the planner doesn't use the index for it (PostgreSQL's old snapshots read a new index
/// as its heap's tuples have their own visibility; roll's entries are versions of their
/// own). Kept while a snapshot older than the time may exist.
#[derive(Default)]
pub struct IndexSince {
    /// The newest time here: a snapshot at or after it uses every index.
    max: AtomicU64,
    map: Mutex<HashMap<u32, u64>>,
    /// The newest pg_index xmin of an index whose indcheckxmin is set (`Index::check_xmin`;
    /// 0: none, or every snapshot's xmin is past it): snapshots whose xmin isn't past it
    /// plan without that index.
    check_xmin: AtomicU64,
    /// Whether some snapshot may still leave an index out (a time here not yet behind the
    /// oldest snapshot, or a `check_xmin`): false, every snapshot reads every index, and
    /// `every_index_at` is this one load (set and cleared under `map`'s lock).
    pending: AtomicBool,
}

impl IndexSince {
    /// Whether a snapshot at `ts` reads index `oid`'s entries.
    pub fn usable(&self, oid: u32, ts: u64) -> bool {
        !self.pending.load(Ordering::Acquire)
            || self.max.load(Ordering::Acquire) <= ts
            || self.map.lock().get(&oid).is_none_or(|&t| t <= ts)
    }

    /// Whether some snapshot may still leave an index out (`pending`). `hint`: a horizon the
    /// store found, no newer than its oldest snapshot now; once every time here is behind it
    /// and no indcheckxmin is pending, the flag goes back to false.
    fn pending(&self, hint: u64) -> bool {
        let settled = || self.max.load(Ordering::Acquire) <= hint && self.check_xmin.load(Ordering::Acquire) == 0;
        if !self.pending.load(Ordering::Acquire) {
            return false;
        }
        if !settled() {
            return true;
        }
        let _m = self.map.lock();
        if !settled() {
            return true;
        }
        self.pending.store(false, Ordering::Release);
        false
    }

    /// An index's indcheckxmin was set with pg_index xmin `x` (`Index::check_xmin`).
    pub fn note_check_xmin(&self, x: u64) {
        if x != 0 {
            let _m = self.map.lock();
            self.check_xmin.fetch_max(x, Ordering::AcqRel);
            self.pending.store(true, Ordering::Release);
        }
    }

    /// `oids` committed at `ts` (under the commit lock, before the catalog naming them is
    /// published); what no snapshot needs any more (`horizon`: the oldest one) goes.
    fn committed(&self, oids: &[u32], ts: u64, horizon: u64) {
        let mut m = self.map.lock();
        m.retain(|_, t| *t > horizon);
        for &o in oids {
            m.insert(o, ts);
        }
        self.max.fetch_max(ts, Ordering::AcqRel);
        self.pending.store(true, Ordering::Release);
    }
}

struct Loading {
    table: u32,
    types: Vec<crate::types::DataType>,
    virt: Vec<bool>,
    load: unchanged::Load,
}

/// A key's table and index ids (its first 8 bytes, zero-padded): what a run's linkable
/// segments are cut by (`spill::Runs::segs`).
fn seg_of(key: &[u8]) -> [u8; 8] {
    let mut s = [0u8; 8];
    let n = key.len().min(8);
    s[..n].copy_from_slice(&key[..n]);
    s
}

/// What `TxnState::lock_unique_key_as` did with a unique key's lock.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Taken {
    /// Not taken (another holds or wants it: `SkipLocked`).
    No,
    /// Taken now: this transaction held no lock of the key before.
    New,
    /// This transaction held it already.
    Held,
}

/// The table (or other relation) a data key is of: its first 4 bytes.
fn key_table(key: &[u8]) -> u32 {
    key.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

impl TxnState {
    /// Whether this transaction's reads take SIRead predicate locks: a serializable one SSI
    /// tracks (not a read-only one on a safe snapshot: `ssi::Ssi::register`).
    pub fn takes_predicate_locks(&self) -> bool {
        self.sxact && self.db.ssi.needed_for_read(self.id)
    }

    /// Whether SSI tracks this transaction (its writes are checked for conflicts).
    pub fn serializable_tracked(&self) -> bool {
        self.sxact
    }

    /// PredicateLockRelation / PredicateLockTID: record an SIRead lock on a relation, or on
    /// one tuple of it, coarsening as Postgres does: a covered lock isn't taken, more than
    /// max_pred_locks_per_page (2) tuple locks on a page become a page lock, more than
    /// MaxPredicateChildLocks (max_pred_locks_per_relation -2: 64 / 2 - 1) page or tuple locks a
    /// relation lock.
    pub fn predicate_lock(&mut self, rel: u32, tid: Option<(u32, u16)>) {
        let locks = &mut self.si_locks;
        if locks.iter().any(|l| l.0 == rel && l.1.is_none()) {
            return;
        }
        let Some((page, tuple)) = tid else {
            locks.retain(|l| l.0 != rel);
            locks.push((rel, None, None));
            self.db.ssi.set_locks(self.id, &self.si_locks);
            return;
        };
        if locks
            .iter()
            .any(|l| *l == (rel, Some(page), None) || *l == (rel, Some(page), Some(tuple)))
        {
            return;
        }
        locks.push((rel, Some(page), Some(tuple)));
        if locks
            .iter()
            .filter(|l| l.0 == rel && l.1 == Some(page) && l.2.is_some())
            .count()
            > 2
        {
            locks.retain(|l| !(l.0 == rel && l.1 == Some(page)));
            locks.push((rel, Some(page), None));
        }
        Self::coarsen_relation(locks, rel);
        self.db.ssi.set_locks(self.id, &self.si_locks);
    }

    /// PredicateLockPage: an SIRead lock on page `page` of `rel` (an index page a scan
    /// read), covering its tuple locks.
    pub fn predicate_lock_page(&mut self, rel: u32, page: u32) {
        let locks = &mut self.si_locks;
        if locks.iter().any(|l| l.0 == rel && (l.1.is_none() || *l == (rel, Some(page), None))) {
            return;
        }
        locks.retain(|l| !(l.0 == rel && l.1 == Some(page)));
        locks.push((rel, Some(page), None));
        Self::coarsen_relation(locks, rel);
        self.db.ssi.set_locks(self.id, &self.si_locks);
    }

    fn coarsen_relation(locks: &mut Vec<(u32, Option<u32>, Option<u16>)>, rel: u32) {
        if locks.iter().filter(|l| l.0 == rel).count() > 31 {
            locks.retain(|l| l.0 != rel);
            locks.push((rel, None, None));
        }
    }

    /// CheckForSerializableConflictIn for a write of row `key` of `rel` (None: a new row,
    /// checked at the relation; Some((page, tuple)): the version it replaces) and of the
    /// index pages its entries go to (index, page: None when not modelled).
    pub fn ssi_write(
        &mut self,
        rel: u32,
        key: &[u8],
        old: Option<(u32, u16)>,
        index_pages: &[ssi::IndexPage],
    ) -> Result<()> {
        self.ssi_write_version(rel, key, old, index_pages, None)
    }

    /// `ssi_write`, for a row (of a table without modelled tuple ids) whose replaced
    /// version committed at `version`.
    pub fn ssi_write_version(
        &mut self,
        rel: u32,
        key: &[u8],
        old: Option<(u32, u16)>,
        index_pages: &[ssi::IndexPage],
        version: Option<u64>,
    ) -> Result<()> {
        if !self.sxact {
            return Ok(());
        }
        let mut targets = Vec::new();
        if let Some((p, t)) = old {
            targets.push((rel, Some(p), Some(t)));
            targets.push((rel, Some(p), None));
        }
        targets.push((rel, None, None));
        let mut sizes = Vec::new();
        for (ix, page, size) in index_pages {
            if let Some(p) = page {
                targets.push((*ix, Some(*p), None));
            }
            targets.push((*ix, None, None));
            if *size != 0 {
                sizes.push((*ix, *size));
            }
        }
        self.db.ssi.write(self.id, Some((rel, key)), &targets, &sizes, version)?;
        // (Its own tuple lock on a row it now changes isn't needed any more.)
        if let Some((p, t)) = old
            && self.savepoints.is_empty()
            && let Some(i) = self.si_locks.iter().position(|l| *l == (rel, Some(p), Some(t)))
        {
            self.si_locks.remove(i);
            self.db.ssi.set_locks(self.id, &self.si_locks);
        }
        Ok(())
    }

    /// Queue a NOTIFY; an identical one already queued is not repeated.
    pub fn notify(&mut self, channel: &str, payload: &str) {
        if !self
            .notifies
            .iter()
            .any(|(c, p)| c == channel && p == payload)
        {
            self.notifies
                .push((channel.to_string(), payload.to_string()));
        }
    }
}

impl TxnState {
    /// The visible timestamp, pinned (in its session's slot when it has one).
    fn pin_visible(&self) -> SnapshotPin {
        match &self.pin_slot {
            Some(s) => self.db.store.pin_visible_in(s),
            None => self.db.store.pin_visible(),
        }
    }

    /// Another pin of `ts`, which a pin of its own holds.
    fn pin_at(&self, ts: u64) -> SnapshotPin {
        match &self.pin_slot {
            Some(s) => self.db.store.pin_in(s, ts),
            None => self.db.store.pin(ts),
        }
    }

    pub fn snapshot_ts(&self) -> u64 {
        self.snapshot_ts
    }

    /// Start a statement: READ COMMITTED takes a fresh snapshot.
    pub fn begin_statement(&mut self, needs_snapshot: bool) -> Result<()> {
        Ends::with(self);
        crate::lastnet::begins();
        // (What an earlier statement deferred is the next one's to see.)
        self.flush_entry_deletes()?;
        self.close_sink()?;
        // (A load the statement didn't finish: a failed COPY.)
        self.loading = None;
        self.held = None;
        if self.catalog.is_some() {
            self.follow()?;
        } else {
            // (Unchanged since the last statement, as it mostly is: no new references to it,
            // counts every session's statements write.)
            let rc = &self.read_catalog;
            if let Some(now) = self.db.with_catalog(|now| (!rc.as_ref().is_some_and(|rc| Arc::ptr_eq(rc, now))).then(|| now.clone())) {
                self.read_catalog = Some(now);
            }
        }
        self.stmt_snapshot = needs_snapshot;
        self.first_snapshot |= needs_snapshot;
        // A transaction snapshot is taken by the first statement that needs one.
        if self.isolation.txn_snapshot() {
            if needs_snapshot && !self.snapshot_fixed {
                self.snapshot_fixed = true;
                self.take_snapshot();
                if self.isolation == Isolation::Serializable {
                    self.register_serializable(None)?;
                }
            }
        } else {
            if self.db.store.visible_ts() != self.snapshot_ts {
                let pin = self.pin_visible();
                self.snapshot_ts = pin.ts;
                self._pin = Some(pin);
            }
            // The statement's snapshot holds back pruning while it runs (and, here, until
            // the next statement or the transaction's end).
            let old = self.xmin.take();
            self.xmin = match needs_snapshot {
                true => Some(self.db.with_xids(|x| x.renew_snapshot(old, Some(self.id), self.xmin_slot.as_ref()))),
                false => None,
            };
            if needs_snapshot {
                self.hold_own_xact_lock();
            }
        }
        Ok(())
    }

    /// READ COMMITTED: a commit became visible after the statement's snapshot was taken, so
    /// `begin_statement` would take another.
    pub fn snapshot_behind(&self) -> bool {
        !self.isolation.txn_snapshot() && self.db.store.visible_ts() != self.snapshot_ts
    }

    /// READ COMMITTED: a transaction id ended after the statement's snapshot xmin was found
    /// (an abort too), so `begin_statement` would register another.
    pub fn xmin_stale(&self) -> bool {
        !self.isolation.txn_snapshot() && self.stmt_snapshot && self.xmin.as_ref().is_some_and(|x| x.stale())
    }

    /// READ COMMITTED: a fresh snapshot for the rest of the statement, as the queries SPI
    /// runs for a utility command take (RI_PartitionRemove_Check after waiting for its
    /// lock on the referencing table sees what the transaction it waited for committed).
    pub fn refresh_read_committed_snapshot(&mut self) {
        if !self.isolation.txn_snapshot() && self.db.store.visible_ts() != self.snapshot_ts {
            let pin = self.pin_visible();
            self.snapshot_ts = pin.ts;
            self._pin = Some(pin);
        }
    }

    /// A DDL statement (index builds, rewrites, their validations, ANALYZE) reads the newest
    /// committed rows from here to `end_latest_reads`, in every isolation level, and again
    /// after each lock of SHARE or stronger it is granted (`lock_relation`): what
    /// PostgreSQL's builds (SnapshotAny) and rewrites and checks (GetLatestSnapshot) read,
    /// not the transaction's snapshot (a REPEATABLE READ one's left rows committed after it
    /// out of the index, and lost them in a rewrite). False: one is running already.
    pub fn begin_latest_reads(&mut self) -> bool {
        let d = self.ddl_reads.get_or_insert_with(Default::default);
        if d.latest.is_some() {
            return false;
        }
        d.latest = Some((self.snapshot_ts, self._pin.take()));
        self.refresh_from = LockMode::AccessShare;
        let pin = self.pin_visible();
        self.snapshot_ts = pin.ts;
        self._pin = Some(pin);
        true
    }

    /// The snapshot `begin_latest_reads` set aside is the transaction's (the statement's)
    /// again.
    pub fn end_latest_reads(&mut self) {
        let Some(d) = &mut self.ddl_reads else { return };
        let Some((ts, pin)) = d.latest.take() else { return };
        if d.is_empty() {
            self.ddl_reads = None;
        }
        self.snapshot_ts = ts;
        self._pin = pin;
        self.refresh_from = LockMode::Share;
    }

    /// Whether `begin_latest_reads` is running.
    fn latest_reads(&self) -> bool {
        self.ddl_reads.as_ref().is_some_and(|d| d.latest.is_some())
    }

    /// The statement's snapshot, for the contexts a utility statement goes on in (READ COMMITTED: the
    /// others have one for the transaction).
    pub fn utility_snapshot(&self) -> Option<UtilitySnapshot> {
        (!self.isolation.txn_snapshot()).then(|| UtilitySnapshot { txn: self.id, ts: self.snapshot_ts, _pin: self.pin_at(self.snapshot_ts) })
    }

    /// Read as of `s`, a snapshot of this transaction's.
    pub fn read_as_of(&mut self, s: &UtilitySnapshot) {
        if s.txn == self.id && s.ts != self.snapshot_ts {
            self.snapshot_ts = s.ts;
            self._pin = Some(self.pin_at(s.ts));
        }
    }

    /// The statement's snapshot, pinned, for `restore_snapshot` (None: it has none).
    pub fn keep_snapshot(&self) -> Option<(u64, SnapshotPin)> {
        self._pin.as_ref().map(|_| (self.snapshot_ts, self.pin_at(self.snapshot_ts)))
    }

    /// The snapshot `keep_snapshot` kept is the statement's again (REFRESH MATERIALIZED VIEW
    /// reads the one taken before its lock's wait, as PostgreSQL's refresh_matview_datafill
    /// reads the active snapshot; `lock_relation` took a newer one).
    pub fn restore_snapshot(&mut self, kept: Option<(u64, SnapshotPin)>) {
        if let Some((ts, pin)) = kept
            && ts != self.snapshot_ts
        {
            self.snapshot_ts = ts;
            self._pin = Some(pin);
        }
    }

    /// A lock of `mode` (`refresh_from` or stronger) was granted: a SHARE or stronger one
    /// refreshes a READ COMMITTED statement's snapshot, any one a `begin_latest_reads`
    /// statement's (what committed while it waited). (Out of line: `lock_relation`, which
    /// every statement's locks take, stays small enough to be inlined into them; it was not
    /// with this inside, +0.3% instructions a point select.)
    #[cold]
    #[inline(never)]
    fn refresh_after_lock(&mut self, mode: LockMode) {
        if mode >= LockMode::Share {
            self.refresh_read_committed_snapshot();
        }
        if self.latest_reads() && self.db.store.visible_ts() != self.snapshot_ts {
            let pin = self.pin_visible();
            self.snapshot_ts = pin.ts;
            self._pin = Some(pin);
        }
    }

    /// The snapshot the transaction's statements read at, outside `begin_latest_reads`.
    pub fn statement_snapshot_ts(&self) -> u64 {
        self.ddl_reads.as_ref().and_then(|d| d.latest.as_ref()).map_or(self.snapshot_ts, |l| l.0)
    }

    /// The table range [start, end) is rewritten from its newest rows (read in
    /// `begin_latest_reads`, under a lock no writer shares, held to the end): in a REPEATABLE
    /// READ or SERIALIZABLE transaction whose snapshot misses changes there, the rows it
    /// sees there from now on are the rewrite's (its own writes, after its range deletion),
    /// and the commit checks its writes there against what committed after now, not after
    /// its snapshot: the rewrite carries the newer rows over, they don't conflict with it
    /// (PostgreSQL's rewrite in such a transaction neither fails nor sees the old rows
    /// afterwards). Its own writes there from before are checked now. True: it does miss
    /// changes there (the caller hides the rows only its snapshot sees).
    pub fn adopt_latest(&mut self, start: &[u8], end: &[u8]) -> Result<bool> {
        if !self.isolation.txn_snapshot() || self.prepared {
            return Ok(false);
        }
        let ts = self.snapshot_ts;
        if let Some(d) = &self.ddl_reads
            && d.adopted.iter().any(|(s, e, _, _)| s.as_slice() <= start && e.as_slice() >= end)
        {
            return Ok(true);
        }
        if !self.latest_reads() || !self.db.store.changed_since(start, end, self.start_ts) {
            return Ok(false);
        }
        // (What it wrote there before the lock: changed since its snapshot by another
        // transaction, it was written from an older version.)
        for (k, _) in self.writes_in(start, end)? {
            if !crate::storage::rdel::is_marker(&k)
                && !multixact::is_state_key(&k)
                && self.db.overtaken(&self.db.store, &k, self.start_ts)?
            {
                return Err(Error::new(code::SERIALIZATION_FAILURE, "could not serialize access due to concurrent update"));
            }
        }
        let depth = self.savepoints.len();
        let pin = self.pin_at(ts);
        let d = self.ddl_reads.get_or_insert_with(Default::default);
        d.adopted.push((start.to_vec(), end.to_vec(), ts, depth));
        d.pins.push(pin);
        Ok(true)
    }

    /// The time after which a commit to `key` conflicts with this transaction's write of it
    /// (REPEATABLE READ / SERIALIZABLE): its snapshot's, or a rewrite's (`adopt_latest`).
    pub(crate) fn conflict_since(&self, key: &[u8]) -> u64 {
        self.ddl_reads
            .as_ref()
            .and_then(|d| d.adopted.iter().find(|(s, e, _, _)| s.as_slice() <= key && key < e.as_slice()))
            .map_or(self.start_ts, |a| a.2.max(self.start_ts))
    }

    /// Whether [start, end) was rewritten from its newest rows (`adopt_latest`).
    pub fn adopted(&self, start: &[u8], end: &[u8]) -> bool {
        self.ddl_reads
            .as_ref()
            .is_some_and(|d| d.adopted.iter().any(|(s, e, _, _)| s.as_slice() <= start && e.as_slice() >= end))
    }

    /// Whether the rows in [start, end) as the transaction's statements see them differ from
    /// the newest ones (read in `begin_latest_reads`; both with its own writes).
    pub fn snapshot_misses(&self, start: &[u8], end: &[u8]) -> Result<bool> {
        let (old, new) = (self.statement_snapshot_ts(), self.snapshot_ts);
        if old == new || self.adopted(start, end) || !self.db.store.changed_since(start, end, old) {
            return Ok(false);
        }
        let mut a = self.scan_at(start, end, old);
        let mut b = self.scan_at(start, end, new);
        loop {
            match (a.next().transpose()?, b.next().transpose()?) {
                (None, None) => return Ok(false),
                (x, y) if x != y => return Ok(true),
                _ => {}
            }
        }
    }

    /// CLUSTER of `table` left the rows its snapshot sees as its own (`RewriteView`): `gone`,
    /// the new keys of those changed or deleted since; `puts`, the newer rows' writes, which
    /// go in at the commit.
    pub fn add_rewrite_view(&mut self, table: u32, gone: HashMap<Vec<u8>, bool>, puts: Vec<RewritePut>) {
        let depth = self.savepoints.len();
        let d = self.ddl_reads.get_or_insert_with(Default::default);
        d.views.retain(|v| v.table != table || v.applied.is_some());
        d.views.push(RewriteView { table, gone, puts: puts.into(), depth, applied: None });
    }

    /// Whether a `RewriteView` waits for the commit.
    pub fn has_rewrite_views(&self) -> bool {
        self.ddl_reads.as_ref().is_some_and(|d| d.views.iter().any(|v| v.applied.is_none()))
    }

    /// `table`'s waiting `RewriteView`.
    pub fn rewrite_view(&self, table: u32) -> Option<&RewriteView> {
        self.ddl_reads.as_ref()?.views.iter().find(|v| v.table == table && v.applied.is_none())
    }

    /// Whether row `key` is one only a waiting `RewriteView`'s snapshot sees: Some(true)
    /// changed since, Some(false) deleted since.
    pub fn rewrite_gone(&self, key: &[u8]) -> Option<bool> {
        let d = self.ddl_reads.as_ref()?;
        d.views.iter().filter(|v| v.applied.is_none()).find_map(|v| v.gone.get(key).copied())
    }

    /// The waiting `RewriteView`s (of `table`; None: every one), now put in (the caller
    /// writes them): a savepoint rollback past here makes them wait again.
    pub fn take_rewrite_views(&mut self, table: Option<u32>) -> Vec<(u32, Vec<Vec<u8>>, Arc<[RewritePut]>)> {
        let depth = self.savepoints.len();
        let Some(d) = &mut self.ddl_reads else { return Vec::new() };
        d.views
            .iter_mut()
            .filter(|v| v.applied.is_none() && table.is_none_or(|t| t == v.table))
            .map(|v| {
                v.applied = Some(depth);
                (v.table, v.gone.keys().cloned().collect(), v.puts.clone())
            })
            .collect()
    }

    /// An index was built (its entries written) in `begin_latest_reads`: `fresh`, all its
    /// entries are new (older snapshots read none); `stale`, its table's rows as the
    /// transaction's statements see them aren't those it was built from (`snapshot_misses`).
    pub fn note_index_built(&mut self, oid: u32, fresh: bool, stale: bool) {
        if !fresh && !stale {
            return;
        }
        let (ts, depth) = (self.snapshot_ts, self.savepoints.len());
        let d = self.ddl_reads.get_or_insert_with(Default::default);
        if fresh {
            d.fresh.push((oid, depth));
        }
        if stale {
            d.stale.push((oid, ts, depth));
        }
    }

    /// Whether a snapshot at `ts` of this transaction reads index `oid` (the planner leaves
    /// out one it doesn't: `IndexSince`, `DdlReads::stale`).
    pub fn index_usable(&self, oid: u32, ts: u64) -> bool {
        if let Some(d) = &self.ddl_reads
            && d.stale.iter().any(|&(o, t, _)| o == oid && ts < t)
        {
            return false;
        }
        self.db.index_since.usable(oid, ts)
    }

    /// Whether the snapshot its next statement reads at uses every index (`index_usable`):
    /// plans made otherwise leave some out, and plans made by snapshots that use them aren't
    /// its to run, so the plans kept across statements and sessions (`session::litplan`)
    /// are neither kept nor reused then. (The usual case is one branch, inlined: no DDL of
    /// its own that read the newest rows, and no index some snapshot leaves out.)
    #[inline]
    pub fn reads_every_index(&self) -> bool {
        (self.ddl_reads.is_none() && !self.db.index_since.pending.load(Ordering::Acquire)) || self.reads_every_index_slow()
    }

    /// `reads_every_index` when some snapshot may leave an index out: the snapshot's time.
    #[cold]
    #[inline(never)]
    fn reads_every_index_slow(&self) -> bool {
        let ts = match self.isolation.txn_snapshot() && self.snapshot_fixed {
            true => self.statement_snapshot_ts(),
            false => self.db.store.visible_ts(),
        };
        self.every_index_at(ts)
    }

    /// Whether a snapshot at `ts` of this transaction uses every index (`index_usable`), and
    /// every snapshot uses every index whose indcheckxmin is set.
    pub fn every_index_at(&self, ts: u64) -> bool {
        let since = &self.db.index_since;
        // (No index of its own built from rows its snapshot doesn't see, and no index some
        // snapshot leaves out: the usual case, one load.)
        if !self.ddl_reads.as_ref().is_none_or(|d| d.stale.is_empty()) {
            return false;
        }
        if !since.pending.load(Ordering::Acquire) || !since.pending(self.db.store.horizon_hint()) {
            return true;
        }
        since.max.load(Ordering::Acquire) <= ts
            && match since.check_xmin.load(Ordering::Acquire) {
                0 => true,
                // (Once every snapshot's xmin is past it, no snapshot leaves such an index out.)
                x => {
                    let past = x < self.db.xids().horizon();
                    if past {
                        let _ = since.check_xmin.compare_exchange(x, 0, Ordering::AcqRel, Ordering::Relaxed);
                    }
                    past
                }
            }
    }

    /// Its own (virtual) transaction lock, which others waiting for it wait on: held by a
    /// transaction from its first lock or snapshot on.
    fn hold_own_xact_lock(&mut self) {
        if !self.xact_locks.contains(&self.id) {
            match self.fast() {
                Some(slot) if self.xid == 0 => self.db.locks.hold_xact_fast(slot, self.id),
                _ => {
                    self.table_used = true;
                    self.db.locks.hold_xact_lock(self.id, self.id, self.lock_proc(), self.xid);
                }
            }
            self.xact_locks.push(self.id);
        }
    }

    /// (Pinned atomically with the timestamp it reads: `Store::pin_visible`.)
    fn take_snapshot(&mut self) {
        self.xmin = Some(self.db.with_xids(|x| x.register_snapshot_in(self.xmin_slot.as_ref(), Some(self.id))));
        self.hold_own_xact_lock();
        if self.db.store.visible_ts() != self.snapshot_ts && !self.wrote {
            let pin = self.pin_visible();
            self.snapshot_ts = pin.ts;
            self.start_ts = pin.ts;
            self._pin = Some(pin);
        }
    }

    /// GetSerializableTransactionSnapshot: SSI tracks it from its snapshot on, which is taken as
    /// it is registered (`ssi::Ssi::register`), or is the exported one named `imported`, of that
    /// timestamp, taken over then (`import_held`: until its transaction ends, what that snapshot
    /// doesn't see is still tracked). A DEFERRABLE read-only one waits for a safe snapshot first:
    /// GetSafeSnapshot.
    fn register_serializable(&mut self, imported: Option<(&str, u64)>) -> Result<()> {
        let pid = locks::proc_of(self.id, self.lock_peer) as u32 as i32;
        loop {
            crate::engine::hold_at(|| format!("serializable snapshot {pid}"));
            let (mut pin, mut xmin) = (None, None);
            self.sxact = self.db.ssi.register(self.id, pid, self.read_only, imported.is_some(), || {
                pin = Some(match imported {
                    Some((id, ts)) => {
                        let held = self.import_held(id, ts)?;
                        xmin = Some(held.0);
                        held.1
                    }
                    None => self.pin_visible(),
                });
                Ok(pin.as_ref().map_or(0, |p| p.ts))
            })?;
            if xmin.is_some() {
                self.xmin = xmin;
            }
            if let Some(p) = pin {
                self.snapshot_ts = p.ts;
                // (What it wrote before its snapshot is checked from its beginning.)
                if !self.wrote {
                    self.start_ts = p.ts;
                }
                self._pin = Some(p);
            }
            if !(self.sxact && self.read_only && self.deferrable) {
                return Ok(());
            }
            crate::exec::flush_live_notices();
            let safe = match self.db.ssi.wait_safe(self.id, &self.waits(WaitPolicy::Block)) {
                Ok(s) => s,
                Err(e) => {
                    // No snapshot was set: the next statement that needs one waits again
                    // (Parse binding a query twice must not lose the error).
                    self.sxact = false;
                    self.snapshot_fixed = false;
                    return Err(e);
                }
            };
            self.sxact = false;
            if safe {
                return Ok(());
            }
            self.take_snapshot();
        }
    }

    /// The catalog that says whom a session may act as: the latest, with what this transaction changed.
    /// (A statement goes on with the one it began with until its next lock, and `set_config` in it asks
    /// who may now.)
    pub fn rights_catalog(&self) -> Arc<Catalog> {
        let now = self.db.catalog();
        match (&self.catalog, self.catalog_base, &self.catalog_base_cat) {
            (Some(own), Some(at), Some(base)) if at != now.version => match catmerge::advance(base, own, &now) {
                Ok(mut c) => {
                    c.bump();
                    Arc::new(c)
                }
                // (Both changed the same: what is committed. This transaction can't commit.)
                Err(_) => now,
            },
            (Some(own), ..) => own.clone(),
            _ => now,
        }
    }

    /// The catalog the next statement begins with (`begin_statement`): the transaction's own,
    /// or the one published now.
    pub fn next_catalog(&self) -> Arc<Catalog> {
        match &self.catalog {
            Some(c) => c.clone(),
            None => self.db.catalog(),
        }
    }

    pub fn catalog(&self) -> Arc<Catalog> {
        // The catalog as the statement began (or as it was when the statement last took a lock,
        // AcceptInvalidationMessages): every read of one statement sees one version, however
        // other sessions' DDL commits meanwhile (a scan of pg_class and one of pg_attribute read
        // different versions). The transaction's own once it changed it, which moves on alike.
        let base = self.catalog.as_ref().or(self.read_catalog.as_ref()).cloned().unwrap_or_else(|| self.db.catalog());
        if !self.stmt_snapshot || !base.has_detach_pending() {
            return base;
        }
        self.db.detach_view(base, self.snapshot_ts, self.isolation.txn_snapshot())
    }

    /// `f` of `catalog()`, without taking a reference to it (a count every session's
    /// statements share) unless a detach-pending view has to be made. (`f` may run under
    /// the database's catalog lock: it must not publish a catalog.)
    pub fn with_catalog<R>(&self, f: impl FnOnce(&Arc<Catalog>) -> R) -> R {
        match self.catalog.as_ref().or(self.read_catalog.as_ref()) {
            Some(c) if !self.stmt_snapshot || !c.has_detach_pending() => f(c),
            None => {
                let mut f = Some(f);
                if let Some(r) = self.db.with_catalog(|c| (!self.stmt_snapshot || !c.has_detach_pending()).then(|| (f.take().unwrap())(c))) {
                    return r;
                }
                (f.take().unwrap())(&self.catalog())
            }
            _ => f(&self.catalog()),
        }
    }

    /// What a statement bound now over the catalog of `version` is bound over.
    #[inline]
    pub fn bound(&self, version: u64) -> crate::sql::binder::perms::Bound {
        crate::sql::binder::perms::Bound { version, own: self.catalog.is_some() }
    }

    /// `catalog().version`.
    pub fn catalog_version(&self) -> u64 {
        self.with_catalog(|c| c.version)
    }

    /// The catalog as a fresh snapshot sees it: what a REPEATABLE READ foreign key check
    /// against a partitioned table plans with (ri_PerformCheck's latest snapshot, under
    /// which a partition whose detach is pending is left out).
    pub fn catalog_latest(&self) -> Arc<Catalog> {
        let base = self.catalog.clone().unwrap_or_else(|| self.db.catalog());
        if !base.has_detach_pending() {
            return base;
        }
        self.db.detach_view(base, u64::MAX - 1, false)
    }

    pub fn has_writes(&self) -> bool {
        self.wrote
    }

    /// Replace the catalog (DDL) by `c`, made from `from` (the catalog the command started
    /// from): a first change records it as the base a commit merges from when other DDL committed
    /// meanwhile (which may have happened while the command ran). What the transaction's own
    /// catalog took in since `from` (`follow`) stays in it: `changed_catalog` is then a merge of
    /// that and `c`. It's written at commit.
    pub fn set_catalog_from(&mut self, c: Catalog, from: &Arc<Catalog>) -> Result<()> {
        let mut c = self.onto_own(c, from)?;
        // The tables this change invalidates the relcache entries of: this session forgets its
        // insertion targets for them now (its command's end), every session at commit.
        let prev = self.catalog.clone().or_else(|| self.catalog_base_cat.clone());
        if let Some(prev) = &prev {
            for t in crate::catalog::relcache_changes(prev, &c) {
                crate::exec::sizing::forget_own_target(t, &self.db);
                if !self.relcache.contains(&t) {
                    self.relcache.push(t);
                }
            }
        }
        c.bump_from(prev.as_deref().unwrap_or(from));
        // (A stand-in: the commit writes the records of what changed, `catalog_writes`.)
        self.buffer(CATALOG_KEY.to_vec(), Some(Bytes::new()));
        c.freeze();
        self.own_catalog(c);
        Ok(())
    }

    /// `c`, made from `from`, as a change of the transaction's catalog as it is now.
    fn onto_own(&mut self, mut c: Catalog, from: &Arc<Catalog>) -> Result<Catalog> {
        if self.read_only {
            bail!(
                READ_ONLY_SQL_TRANSACTION,
                "cannot execute DDL in a read-only transaction"
            );
        }
        let from = from.with_detached();
        c.unview();
        match &self.catalog {
            Some(own) if own.version != from.version => return catmerge::merge(&from, &c, own),
            None if self.catalog_base.is_none() => {
                self.catalog_base = Some(from.version);
                self.catalog_base_cat = Some(from);
            }
            _ => {}
        }
        Ok(c)
    }

    /// The transaction's own catalog takes in what others committed since it last did
    /// (AcceptInvalidationMessages): at each statement's start and each lock, as `read_catalog`
    /// moves on in a transaction that has none of its own. If theirs and its own changes can't
    /// go together, both catalogs stay as they were and it is an error, now and at every later
    /// statement and lock: going on without theirs would write to a table that had the name.
    // (Only with a catalog of its own: kept out of what every statement and lock runs.)
    #[cold]
    #[inline(never)]
    fn follow(&mut self) -> Result<()> {
        let (Some(own), Some(at), Some(base)) = (&self.catalog, self.catalog_base, &self.catalog_base_cat) else {
            return Ok(());
        };
        let Some(cur) = self.db.with_catalog(|now| (now.version != at).then(|| now.clone())) else {
            return Ok(());
        };
        let mut next = catmerge::advance(base, own, &cur)?;
        next.bump_from(own);
        next.freeze();
        self.own_catalog(next);
        self.catalog_base = Some(cur.version);
        self.catalog_base_cat = Some(cur);
        Ok(())
    }

    /// Its catalog is `c` now, of a version of its own.
    fn own_catalog(&mut self, c: Catalog) {
        let above = self.catalog_base.unwrap_or(c.version).min(c.version - 1);
        self.own_versions.get_or_insert((above, c.version)).1 = c.version;
        self.catalog = Some(Arc::new(c));
    }

    /// The versions of its own above `to` (None: all) are taken back.
    pub(super) fn undo_own_versions(&mut self, to: Option<u64>) {
        let Some((above, last)) = self.own_versions else { return };
        let above = to.unwrap_or(above);
        if above < last {
            self.undone.add(above, last);
        }
        if to.is_none() {
            self.own_versions = None;
        }
    }

    /// Replace the catalog by in-place updates (plain VACUUM's statistics), which give the
    /// transaction no id.
    pub fn set_catalog_inplace(&mut self, c: Catalog, from: &Arc<Catalog>) -> Result<()> {
        let mut c = self.onto_own(c, from)?;
        c.bump_from(self.catalog.as_deref().unwrap_or(from));
        self.record(CATALOG_KEY.to_vec(), Some(Bytes::new()), false);
        self.wrote = true;
        c.freeze();
        self.own_catalog(c);
        Ok(())
    }

    /// The catalog this transaction's DDL started from (None: it made none).
    pub fn catalog_base(&self) -> Option<Arc<Catalog>> {
        self.catalog_base_cat.clone()
    }

    /// Which catalog `catalog` is: equal before a lookup and after a lock, what was looked up
    /// is current. Reads no catalog but its own.
    #[inline]
    pub fn catalog_seen(&self) -> CatalogSeen {
        match (&self.catalog, &self.read_catalog) {
            (Some(c), _) => CatalogSeen::Own(c.version),
            (None, Some(c)) => CatalogSeen::Statement(Arc::as_ptr(c)),
            (None, None) => CatalogSeen::Committed(self.db.catalog_generation()),
        }
    }

    /// The catalog this transaction's DDL produced (None: it has none).
    pub fn changed_catalog(&self) -> Option<Arc<Catalog>> {
        self.catalog.clone()
    }

    /// Swap the changed catalog for `c` (same version) just before committing. With `rebase`,
    /// it moves onto the database's current catalog if only shared-catalog updates were
    /// committed since this transaction's DDL began (`c` must carry those already).
    pub fn replace_catalog(&mut self, mut c: Catalog, rebase: bool) -> Result<()> {
        // (The catalog first: a commit says it is a local one before any catalog has its changes,
        // so one that got into `cur_cat` is seen. Read after, a table committed between the two was
        // in the base and not in `c`: dropped by this commit.)
        let cur_cat = self.db.catalog();
        if rebase
            && let Some(base) = self.catalog_base
            && self.db.last_local.load(Ordering::Acquire) <= base
        {
            let cur = cur_cat.version;
            self.catalog_base = Some(cur);
            self.catalog_base_cat = Some(cur_cat);
            // (A new version, unique as `bump` makes them: `cur + 1` may be one another
            // transaction's catalog already has, which caches keyed by the version take for
            // this one.)
            c.version = cur;
            c.bump();
        }
        // (With others' changes of roles, which a plan may rest on.)
        c.plan_epoch = c.version;
        c.unview();
        let (cid, ts) = match self.writes.get(WK::of(CATALOG_KEY)) {
            Some(e) => (e.cid, e.ts),
            None => (
                self.runs_get(CATALOG_KEY, LATEST)?.and_then(|e| e.1),
                self.position() as u64,
            ),
        };
        self.writes.insert(
            WKey(CATALOG_KEY.to_vec()),
            Ent {
                v: Some(Bytes::new()),
                cid,
                ts,
            },
        );
        c.freeze();
        self.own_catalog(c);
        Ok(())
    }

    fn buffer(&mut self, key: Vec<u8>, value: Option<Bytes>) {
        self.record(key, value, false);
        self.wrote = true;
        self.cur_xid();
    }

    /// Entry `key` of an index being built concurrently gets value `value` (None: goes), as
    /// the table's rows are at this transaction's snapshot (`Ddl::validate_index`). The
    /// table's writers maintain the index meanwhile and don't wait for this. So the commit
    /// leaves the change out where one of them has written the entry since: what that did is
    /// newer. One that commits later writes over it.
    pub fn patch_entry(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) {
        let at = self.snapshot_ts;
        let p = self.patched.get_or_insert_with(|| (at, Default::default()));
        debug_assert_eq!(p.0, at, "all of a commit's changes as of one snapshot");
        p.1.insert(key.clone());
        // (Not spilled, however much it is: the commit has to look at each.)
        self.buffer(key, value.map(Bytes::from));
    }

    /// The journal position the next write takes.
    fn position(&self) -> usize {
        self.journal_base + self.journal.len()
    }

    /// Put a write in the buffer, stamped with the current command id, and journal it.
    /// `fresh`: a key no version of which exists anywhere (`put_fresh`); any other write
    /// keeps the runs around its key from being linked at commit.
    fn record(&mut self, key: Vec<u8>, value: Option<Bytes>, fresh: bool) {
        if !self.loads.is_empty() {
            self.drop_load_of(&key);
        }
        if !fresh {
            if self.gen_fresh {
                tracing::debug!(key = ?key, "a write that isn't fresh: the buffer's next run won't be linked");
            }
            self.gen_fresh = false;
            if let Some(r) = &mut self.runs {
                r.invalidate(&key);
            }
            let seg = seg_of(&key);
            if self.stale_segs.last() != Some(&seg) && !self.stale_segs.contains(&seg) {
                self.stale_segs.push(seg);
            }
        }
        self.buf_bytes += 2 * key.len() + value.as_ref().map_or(0, |v| v.len()) + 120;
        let ent = Ent {
            v: value,
            cid: Some(self.write_cid),
            ts: self.position() as u64 + 1,
        };
        let prev = self.writes.insert(WKey(key.clone()), ent);
        if let Some(p) = &prev {
            self.buf_bytes += p.v.as_ref().map_or(0, |v| v.len());
        }
        self.journal.push((key, prev));
    }

    /// Spill the buffer to a run once it holds more than `txn_spill_bytes`
    /// (`txn::spill`): every version it has, each with its journal place, so snapshots and
    /// savepoints read what they read before.
    fn maybe_spill(&mut self) -> Result<()> {
        if self.buf_bytes < self.db.store.txn_spill_bytes() {
            return Ok(());
        }
        self.spill()
    }

    fn spill(&mut self) -> Result<()> {
        self.derived.clear();
        TXN_SPILLS.fetch_add(1, Ordering::Relaxed);
        let mut older: Vec<(Vec<u8>, Ent)> = self
            .journal
            .iter()
            .filter_map(|(k, prev)| prev.clone().map(|e| (k.clone(), e)))
            .collect();
        older.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(b.1.ts.cmp(&a.1.ts)));
        let no_older = older.is_empty();
        let dir = self.db.store.spill_dir().join(self.id.to_string());
        let runs = Self::runs_in(&mut self.runs, dir, &self.rdels, self.db.store.compress());
        // Each key's newest version (the buffer's) before its older ones (the journal's).
        let mut cur = self.writes.iter().rev().peekable();
        let mut old = older.into_iter().peekable();
        let mut versions = std::iter::from_fn(|| {
            let take_cur = match (cur.peek(), old.peek()) {
                (None, None) => return None,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some((ck, _)), Some((ok, _))) => ck.0.as_slice() <= ok.as_slice(),
            };
            if take_cur {
                cur.next().map(|(k, e)| (k.0.clone(), e.clone()))
            } else {
                old.next()
            }
        });
        runs.write(&mut versions, self.gen_fresh && no_older)?;
        self.gen_fresh = true;
        self.stale_segs.clear();
        self.journal_base = self.position();
        // (Its room kept: the buffer fills again as it did.)
        self.journal.clear();
        self.writes = BTreeMap::new();
        self.buf_bytes = 0;
        Ok(())
    }

    /// The spilled version of `key` at journal mark `mark`: (value, command id).
    fn runs_get(&self, key: &[u8], mark: u64) -> Result<Option<(Option<Bytes>, Option<u32>)>> {
        match &self.runs {
            Some(r) => r.get(key, mark),
            None => Ok(None),
        }
    }

    /// The runs, made now if there are none yet.
    fn runs_in<'a>(
        runs: &'a mut Option<Box<Runs>>,
        dir: std::path::PathBuf,
        rdels: &[crate::storage::rdel::RangeDel],
        compress: bool,
    ) -> &'a mut Runs {
        runs.get_or_insert_with(|| {
            let mut r = Box::new(Runs::new(dir, compress));
            r.set_rdels(rdels);
            r
        })
    }

    /// `runs_get`, a key in a range this transaction deleted as of `mark` reading as its
    /// delete (it writes no older version there).
    fn runs_get_cov(&self, key: &[u8], mark: u64) -> Result<Option<(Option<Bytes>, Option<u32>)>> {
        match self.runs_get(key, mark)? {
            Some(w) => Ok(Some(w)),
            None => Ok(self.own_covers(key, mark).then_some((None, None))),
        }
    }

    /// Whether `key` lies in a range this transaction deleted as of journal mark `mark`.
    fn own_covers(&self, key: &[u8], mark: u64) -> bool {
        self.rdels.iter().any(|r| r.ts <= mark && r.contains(key))
    }

    /// The ranges in [start, end) this transaction deleted as of `mark`: what its reads of
    /// the store leave out (`Scan::excluding`).
    fn own_excluded(&self, start: &[u8], end: &[u8], mark: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.rdels
            .iter()
            .filter(|r| r.ts <= mark && r.overlaps(start, end))
            .map(|r| (r.start.clone(), r.end.clone()))
            .collect()
    }

    /// ALTER of an unindexed column with unchanged row keys. Unlike a
    /// put_fresh, these keys have older versions. The relation lock excludes
    /// writers, the transaction has no earlier writes to supersede, and a
    /// range deletion hides all older versions of the heap, including the
    /// out-of-line values. Keep the entries between those two ranges.
    pub(crate) fn begin_heap_replacement(&mut self, oid: u32) -> Result<Option<spill::FreshRun>> {
        use crate::storage::keys::index_prefix;
        if !self.can_restamp_heap(oid) {
            return Ok(None);
        }
        // An event trigger reads again at the statement's original snapshot.
        // Entries committed during a lock wait would be invisible there.
        if self.snapshot_ts != self.statement_snapshot_ts() {
            return Ok(None);
        }
        // commit_in writes pending xmax records after range deletions.
        // Don't reuse a key that could receive an old version's lock.
        if self.mx.as_ref().is_some_and(|mx| !mx.state.is_empty()) {
            return Ok(None);
        }
        // The first write assigns the XID and decides whether to capture
        // logical changes. A captured rewrite needs rewrite_insert per row.
        self.cur_xid();
        if self.log.is_some() {
            return Ok(None);
        }
        // Use the ordinary TRUNCATE marker so a later TRUNCATE supersedes
        // this deletion. Recovery keeps only the latest marker per start.
        // Leave legacy whole-table markers to TRUNCATE, which can add a
        // separate heap marker starting at the prefix plus a zero byte.
        let start = index_prefix(oid, 0);
        let end = index_prefix(oid, 1);
        if self.get_raw(&crate::storage::rdel::marker_key(&start))?.is_some_and(|prev| prev.as_ref() > end.as_slice()) {
            return Ok(None);
        }
        self.delete_range(start, end)?;
        self.delete_range(crate::storage::toast::prefix(oid), crate::exec::toast::table_end(oid))?;
        self.new_heap_run().map(Some)
    }

    /// The replacement heap, once for each row in key order. Subsequent
    /// writes invalidate its link to the commit as for any other run.
    pub(crate) fn finish_heap_replacement(&mut self, run: spill::FreshRun) -> Result<()> {
        self.runs.as_mut().expect("began a replacement").add_fresh_run(run)
    }

    /// Delete every key in [start, end) (TRUNCATE, DROP TABLE): one marker write that the
    /// store applies to the whole range at commit (`storage::rdel`) instead of a delete per
    /// key. Its own buffered writes in the range go (journaled, for savepoints and
    /// snapshots); its spilled ones and the store's are hidden from the marker's place on.
    pub fn delete_range(&mut self, start: Vec<u8>, end: Vec<u8>) -> Result<()> {
        if self.read_only && !self.temp_key(&start) {
            bail!(
                READ_ONLY_SQL_TRANSACTION,
                "cannot execute this statement in a read-only transaction"
            );
        }
        if !self.loads.is_empty() {
            self.drop_load_of(&start);
        }
        let gone: Vec<Vec<u8>> = self
            .writes
            .range::<WK, _>(wk_range(start.as_slice(), end.as_slice()))
            .map(|(k, _)| k.0.clone())
            .collect();
        for k in gone {
            let prev = self.writes.remove(WK::of(&k));
            self.buf_bytes += k.len() + 120;
            self.journal.push((k, prev));
        }
        let marker = crate::storage::rdel::marker_key(&start);
        let ts = self.position() as u64 + 1;
        self.buffer(marker, Some(Bytes::from(end.clone())));
        if let Some(r) = &mut self.runs {
            // (What it hides of a run would come back if the run were linked as it is.)
            r.invalidate_range(&start, &end);
        }
        self.rdels.push(crate::storage::rdel::RangeDel { start, end, ts });
        if let Some(r) = &mut self.runs {
            r.set_rdels(&self.rdels);
        }
        self.maybe_spill()
    }

    /// This transaction's latest write of `key`: (value, command id); None: it wrote none.
    fn buf_get(&self, key: &[u8]) -> Result<Option<(Option<Bytes>, Option<u32>)>> {
        match self.writes.get(WK::of(key)) {
            Some(e) => Ok(Some((e.v.clone(), e.cid))),
            None => self.runs_get_cov(key, LATEST),
        }
    }

    /// CommandCounterIncrement: a new command id (see `set_write_cid`).
    pub fn next_cid(&mut self) -> u32 {
        self.cid += 1;
        if self.pg_cid_used {
            self.pg_cid += 1;
            self.pg_cid_used = false;
        }
        self.cid
    }

    /// GetCurrentCommandId(true): the command id (as Postgres numbers them) the running
    /// command marks the tuples it writes or locks with, which the next command then
    /// moves past.
    /// The current command's id, without marking it used.
    pub fn current_cid(&self) -> u32 {
        self.pg_cid
    }

    pub fn output_cid(&mut self) -> u32 {
        self.pg_cid_used = true;
        self.pg_cid
    }

    /// HeapTupleHeaderAdjustCmax: the raw command id a tuple this transaction deletes now
    /// keeps, given the one it had (`cmin`) and whether this transaction inserted it: a
    /// combo command id standing for both, or else just the deleting command's.
    pub fn adjust_cmax(&mut self, cmin: u32, inserted_here: bool) -> u32 {
        let cmax = self.output_cid();
        if !inserted_here {
            return cmax;
        }
        match self.combos.iter().position(|&c| c == (cmin, cmax)) {
            Some(i) => i as u32,
            None => {
                self.combos.push((cmin, cmax));
                self.combos.len() as u32 - 1
            }
        }
    }

    /// The running statement's write id, restored when a nested command returns.
    pub(crate) fn write_cid(&self) -> u32 {
        self.write_cid
    }

    /// Stamp this transaction's writes from now on with command id `cid`; returns the one
    /// they were stamped with.
    pub fn set_write_cid(&mut self, cid: u32) -> u32 {
        std::mem::replace(&mut self.write_cid, cid)
    }

    /// The command id of this transaction's latest write of `key` (None: it hasn't written
    /// it), as a tuple's cmin / cmax tells which command made it.
    pub fn written_by(&self, key: &[u8]) -> Option<u32> {
        match self.buf_get(key) {
            Ok(w) => w.and_then(|w| w.1),
            Err(e) => {
                tracing::warn!(error = %e, "reading a transaction's spilled writes failed");
                None
            }
        }
    }

    /// This transaction's id, given it now if it has none (as writing or
    /// pg_current_xact_id() does).
    pub fn xid(&mut self) -> u64 {
        if self.xid == 0 {
            self.xid = self.db.xids().assign();
            // (After the id is running: a slot being made either sees this transaction
            // running, and waits for it, or this transaction sees the slot.)
            if self.db.log.capture.load(Ordering::SeqCst) {
                self.log = Some(Box::default());
            }
            // Its transaction lock, held until it ends (what waiting for it waits on).
            self.table_used = true;
            self.db.locks.hold_xact_lock(self.id, self.id, self.lock_proc(), self.xid);
            if self.sxact {
                self.db.ssi.set_xid(self.id, self.xid);
            }
            if !self.xact_locks.contains(&self.id) {
                self.xact_locks.push(self.id);
            }
        }
        self.xid
    }

    /// The id of the running (sub)transaction, which what it writes is stamped with
    /// (GetCurrentTransactionId): a subtransaction gets one of its own when it first
    /// writes, its parents (and the top level) theirs first.
    pub fn cur_xid(&mut self) -> u64 {
        let top = self.xid();
        // (Every level has its id already: the usual case, every write of a statement,
        // without touching the shared id registry.)
        if self.savepoints.iter().all(|sp| sp.xid != 0) {
            return self.savepoints.last().map_or(top, |sp| sp.xid);
        }
        let xids = self.db.xids();
        let mut cur = top;
        for sp in &mut self.savepoints {
            if sp.xid == 0 {
                sp.xid = xids.assign_sub();
                if self.subxid_cache.len() < 64 {
                    self.subxid_cache.push(sp.xid);
                } else {
                    self.subxid_overflowed = true;
                }
            }
            cur = sp.xid;
        }
        self.report_subxacts();
        cur
    }

    /// TransactionIdIsCurrentTransactionId: `x` is this transaction's id or one of its
    /// subtransactions' (open, or released into it).
    pub fn is_current_xid(&self, x: u64) -> bool {
        x != 0
            && (x == self.xid
                || self.sub_committed.contains(&x)
                || self
                    .savepoints
                    .iter()
                    .any(|sp| sp.xid == x || sp.committed.contains(&x)))
    }

    /// MultiXactIdCreateFromMembers for this transaction: the multi of `members` (sorted) it
    /// has in its cache, else the one `create` makes, cached.
    pub fn multi_for(&mut self, members: &[multixact::Member], create: impl FnOnce() -> u32) -> u32 {
        let cache = &mut self.mx.get_or_insert_with(Default::default).cache;
        if let Some(i) = cache.iter().rposition(|(_, m)| **m == *members) {
            let e = cache.remove(i);
            let id = e.0;
            cache.push(e);
            return id;
        }
        let id = create();
        self.cache_multi(id, members.into());
        id
    }

    /// GetMultiXactIdMembers for this transaction: from its cache, else as `fetch` reads
    /// them, cached.
    pub fn multi_members(&mut self, multi: u32, fetch: impl FnOnce() -> Option<Arc<[multixact::Member]>>) -> Arc<[multixact::Member]> {
        let cache = &mut self.mx.get_or_insert_with(Default::default).cache;
        if let Some(i) = cache.iter().rposition(|(id, _)| *id == multi) {
            let e = cache.remove(i);
            let m = e.1.clone();
            cache.push(e);
            return m;
        }
        match fetch() {
            Some(m) => {
                self.cache_multi(multi, m.clone());
                m
            }
            None => Arc::from([]),
        }
    }

    fn cache_multi(&mut self, multi: u32, members: Arc<[multixact::Member]>) {
        // (MAX_CACHE_ENTRIES.)
        let cache = &mut self.mx.get_or_insert_with(Default::default).cache;
        if cache.len() >= 256 {
            cache.remove(0);
        }
        cache.push((multi, members));
    }

    /// Give sequence `seq` a new file (RelationSetNewRelfilenumber): its state goes on in it
    /// from where it is, or from `restart`, its log_cnt too if `log_cnt` says so. The caller
    /// holds its lock: the commit puts this copy of the state in the place of the committed
    /// one, so a value others drew or set meanwhile would come again.
    pub(crate) fn new_seq_file(&mut self, seq: &Sequence, restart: Option<i64>, log_cnt: bool) -> Result<()> {
        if !self.holds_seq_lock(seq.oid, LockMode::ShareRowExclusive) {
            return Err(crate::error::internal(format!("sequence \"{}\" gets a new file without its lock", seq.name)));
        }
        let before = self.own_seq(seq.oid, |st| st.clone());
        let mut st = match &before {
            Some(st) => st.clone(),
            None => self.db.seq_committed(seq)?,
        };
        if !log_cnt {
            st.log_cnt = 0;
        }
        if let Some(value) = restart {
            (st.last, st.is_called) = (value, false);
        }
        st.file = new_file_id();
        let new = self.seq_new.get_mut().get_or_insert_default();
        new.undo.push((seq.oid, before));
        new.files.insert(seq.oid, st);
        Ok(())
    }

    /// `f` of the new file it gave sequence `oid`, if any.
    #[inline]
    fn own_seq<R>(&self, oid: u32, f: impl FnOnce(&mut SeqState) -> R) -> Option<R> {
        self.seq_new.borrow_mut().as_mut()?.files.get_mut(&oid).map(f)
    }

    /// Whether it holds sequence `oid`'s lock in `least` or a stronger mode.
    fn holds_seq_lock(&self, oid: u32, least: LockMode) -> bool {
        use LockMode::*;
        let key = locks::relation_key_bytes(self.db.oid, oid);
        [RowExclusive, ShareRowExclusive, Exclusive, AccessExclusive].iter().any(|&m| m >= least && self.holds_lock_mode(&key, m))
    }

    /// The file `nextval` would draw from (`SeqState::file`).
    pub(crate) fn seq_file(&self, seq: &Sequence) -> Result<u64> {
        if let Some(file) = self.own_seq(seq.oid, |st| st.file) {
            return Ok(file);
        }
        self.db.with_seq(seq, None, |st, _| Ok(st.file))
    }

    /// The records of its sequences' new files, but of those it dropped.
    fn seq_records(&self) -> Vec<(Vec<u8>, Option<Bytes>)> {
        let new = self.seq_new.borrow();
        let Some(new) = new.as_ref() else { return Vec::new() };
        new.files.iter().filter(|(oid, _)| !self.seq_drops.contains(oid)).map(|(&oid, st)| st.record(oid)).collect()
    }

    /// nextval(): of the file it gave the sequence, or the committed one.
    pub(crate) fn nextval(&self, seq: &Sequence) -> Result<i64> {
        debug_assert!(self.holds_seq_lock(seq.oid, LockMode::RowExclusive));
        if let Some(own) = self.own_seq(seq.oid, |st| st.advance(seq, &mut |_| Ok(0))) {
            return own;
        }
        self.db.nextval_logged(seq, &self.seq_logged)
    }

    /// `nextval` for CACHE n (`Database::nextval_batch`).
    /// The file they are of, too.
    pub(crate) fn nextval_batch(&self, seq: &Sequence, n: i64) -> Result<(u64, Vec<i64>)> {
        debug_assert!(self.holds_seq_lock(seq.oid, LockMode::RowExclusive));
        if let Some(own) = self.own_seq(seq.oid, |st| Ok((st.file, st.advance_batch(seq, n, &mut |_| Ok(0))?))) {
            return own;
        }
        self.db.nextval_batch(seq, n, &self.seq_logged)
    }

    pub(crate) fn setval(&self, seq: &Sequence, value: i64, is_called: bool) -> Result<()> {
        debug_assert!(self.holds_seq_lock(seq.oid, LockMode::RowExclusive));
        if let Some(own) = self.own_seq(seq.oid, |st| Ok(*st = st.set(seq, value, is_called)?)) {
            return own;
        }
        self.db.setval(seq, value, is_called)
    }

    /// (last_value, is_called, log_cnt) of the file it sees.
    pub(crate) fn seq_state(&self, seq: &Sequence) -> Result<(i64, bool, i64)> {
        let own = self.own_seq(seq.oid, |st| st.clone());
        let st = own.map_or_else(|| self.db.seq_committed(seq), Ok)?;
        Ok((st.last, st.is_called, st.log_cnt))
    }

    /// The transaction id, if it has been given one.
    pub fn xid_if_assigned(&self) -> Option<u64> {
        (self.xid != 0).then_some(self.xid)
    }

    /// The xmin of the snapshot it holds (pg_stat_activity's backend_xmin): a READ
    /// COMMITTED statement's while it runs, a transaction snapshot's from its first
    /// statement on.
    pub fn snapshot_xmin(&self) -> Option<u64> {
        if !self.isolation.txn_snapshot() && !self.stmt_snapshot {
            return None;
        }
        self.xmin.as_ref().map(|x| x.xmin())
    }

    /// Record how the transaction ended (its subtransactions' ids end with it).
    fn finish_xid(&mut self, committed: bool) {
        match committed {
            true => self.own_versions = None,
            false => self.undo_own_versions(None),
        }
        self.subxid_cache.clear();
        self.subxid_overflowed = false;
        self.report_subxacts();
        let new_seqs = self.seq_new.get_mut().take();
        if !self.est_undo.is_empty() {
            crate::exec::sizing::estkeep::finish(&self.db, &mut self.est_undo, 0, committed);
        }
        let renewed = std::mem::take(&mut self.new_storage);
        let rekeyed = std::mem::take(&mut self.rekeyed);
        let layouts = std::mem::take(&mut self.layouts);
        let dropped = std::mem::take(&mut self.seq_drops);
        if committed {
            if let Some(new) = new_seqs.filter(|n| !n.files.is_empty()) {
                // (Their lock is still held, so the newest record is this commit's. An
                // asynchronous one's may not be durable yet: whoever draws a value under it
                // waits, `seq_drawn`.)
                let mut seqs = self.db.seqs.lock();
                for (oid, st) in new.files {
                    match self.db.store.latest_version_ts(&Database::seq_key(oid)) {
                        Ok(Some(logged_ts)) => drop(seqs.insert(oid, SeqState { logged_to: st.last, logged_ts, ..st })),
                        // (Read again from the store with its next use.)
                        _ => drop(seqs.remove(&oid)),
                    }
                }
            }
            for oid in dropped {
                let _ = self.db.reset_seq(oid);
            }
        }
        if !committed {
            // The relations' old files are in use again.
            for rel in renewed.into_keys().chain(rekeyed.into_iter().map(|(rel, _)| rel)) {
                crate::exec::sizing::storage_rolled_back(rel, &self.db);
            }
            layouts.into_iter().rev().for_each(|(rel, _, old)| crate::exec::sizing::put_back(rel, old, &self.db));
        }
        // (A transaction without ids, as a read's is, leaves the id table alone.)
        if self.xid == 0 && self.sub_committed.is_empty() && self.savepoints.iter().all(|sp| sp.xid == 0 && sp.committed.is_empty()) {
            return;
        }
        let xids = self.db.xids();
        let subs: Vec<u64> = std::mem::take(&mut self.sub_committed)
            .into_iter()
            .chain(
                self.savepoints
                    .iter_mut()
                    .flat_map(|sp| std::mem::take(&mut sp.committed).into_iter().chain([sp.xid])),
            )
            .filter(|&x| x != 0)
            .collect();
        for sp in &mut self.savepoints {
            sp.xid = 0;
        }
        for x in subs {
            xids.finish(x, committed);
        }
        if self.xid != 0 {
            xids.finish(self.xid, committed);
            self.xid = 0;
        }
    }

    /// A temporary table's key: a read-only transaction may still write it
    /// (ExecCheckXactReadOnly skips temporary relations).
    fn temp_key(&self, key: &[u8]) -> bool {
        let Some(b) = key.get(..4) else {
            return false;
        };
        let oid = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let cat = self.catalog();
        cat.tables
            .get(&oid)
            .is_some_and(|t| cat.schema_name(t.schema).starts_with("pg_temp"))
    }

    /// A MultiXact state record (`multixact::MULTI_PREFIX`, `XMAX_PREFIX`; None: deleted),
    /// committed with the transaction's other writes, in a read-only transaction too; no
    /// other transaction's write of it conflicts.
    pub fn put_state(&mut self, key: Vec<u8>, value: Option<Vec<u8>>) -> Result<()> {
        // (Not in the write buffer: a lock's xmax outlives a rollback, as PostgreSQL's WAL
        // record of it does.)
        self.mx.get_or_insert_with(Default::default).state.push((key, value.map(Bytes::from)));
        Ok(())
    }

    /// The MultiXact state records alone, in a commit of their own that doesn't wait for an
    /// fsync (a rollback's, a PREPARE's): the last of each key.
    pub(crate) fn flush_state(&mut self) {
        let Some(mx) = self.mx.as_mut().filter(|m| !m.state.is_empty()) else {
            return;
        };
        let last: BTreeMap<Vec<u8>, Option<Bytes>> = std::mem::take(&mut mx.state).into_iter().collect();
        let _ = self.db.store.commit_async(last.into_iter().collect(), |_, _| Ok(()), STATE_ONLY_DELAY_MS);
    }

    /// A change stream record (`repl::log`), in a read-only transaction too.
    pub fn put_log(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        self.record(key, Some(Bytes::from(value)), false);
        self.wrote = true;
        self.maybe_spill()
    }

    /// The subtransaction ids a commit now commits along (its released savepoints').
    pub fn committed_subxids(&self) -> Vec<u64> {
        self.sub_committed
            .iter()
            .copied()
            .chain(self.savepoints.iter().flat_map(|sp| sp.committed.iter().copied().chain([sp.xid])))
            .filter(|&x| x != 0)
            .collect()
    }

    fn report_subxacts(&self) {
        if let Some(p) = &self.backend_proc {
            p.set_subxacts(self.subxact_status());
        }
    }

    /// PGPROC's cached subtransaction count and sticky overflow flag.
    pub fn subxact_status(&self) -> (usize, bool) {
        (self.subxid_cache.len(), self.subxid_overflowed)
    }

    /// `put` of a key no version of which exists anywhere, in the store or among this
    /// transaction's writes: a new row's (a row id never handed out before) and its index
    /// entries (which end with it). A run of such writes alone is linked into the store at
    /// commit instead of being written again (`spill::Runs::take_linkable`).
    pub fn put_fresh(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        // A nested EXCEPTION block can start after its caller opened a
        // sink. Journal these writes so ROLLBACK TO can undo them, keeping
        // them out of the outer load's held rows and measurement as well.
        if !self.savepoints.is_empty() && self.sink.is_some() {
            self.loading = None;
            return self.put(key, value);
        }
        if self.read_only && !self.temp_key(&key) {
            bail!(
                READ_ONLY_SQL_TRANSACTION,
                "cannot execute this statement in a read-only transaction"
            );
        }
        if let Some((t, rows)) = &mut self.held
            && key_table(&key) == *t
            && crate::storage::toast::is_row_key(&key)
        {
            rows.push(&key, &[], &value);
            return Ok(());
        }
        if let Some(l) = &mut self.loading
            && key_table(&key) == l.table
        {
            if crate::storage::toast::is_row_key(&key) {
                let stored = crate::exec::scan::row_data(&value).ok().and_then(|d| crate::storage::row::stored_tuple_len(d, &l.types, &l.virt));
                l.load.row(stored, crate::exec::scan::row_xmin(&value).unwrap_or(0));
            } else {
                // (An out-of-line value: the TOAST table's xmins aren't kept.)
                l.load.row_out_of_line();
            }
        }
        if let Some(s) = &mut self.sink {
            if !self.loads.is_empty() {
                let t = key_table(&key);
                self.loads.retain(|l| l.0 != t);
            }
            s.push(&key, &value);
            self.wrote = true;
            if s.data.len() + 12 * s.ents.len() >= self.db.store.txn_spill_bytes() {
                return self.flush_sink(false);
            }
            return Ok(());
        }
        self.record(key, Some(Bytes::from(value)), true);
        self.wrote = true;
        self.cur_xid();
        self.maybe_spill()
    }

    /// `put_fresh` of a value that is `head` then `rest`: into an open sink as it is (no
    /// key or value made for it), unless the load holds or needs to measure its rows.
    pub fn put_fresh_parts(&mut self, key: &[u8], head: &[u8], rest: &[u8]) -> Result<()> {
        self.put_fresh_parts_measured(key, head, rest, None)
    }

    /// A staged heap row already has its tuple length and xmin. Use them
    /// for the load's VACUUM statistics instead of assembling the row and
    /// parsing its header and values again. Outside the sink, `put_fresh`
    /// still owns all measurement, including for rows held or rolled back.
    pub(crate) fn put_fresh_parts_measured(
        &mut self, key: &[u8], head: &[u8], rest: &[u8], measured: Option<(usize, u64)>,
    ) -> Result<()> {
        if !self.read_only
            && self.savepoints.is_empty()
            && let Some((t, rows)) = &mut self.held
            && key_table(key) == *t
            && crate::storage::toast::is_row_key(key)
        {
            rows.push(key, head, rest);
            return Ok(());
        }
        if !self.read_only
            && self.savepoints.is_empty()
            && self.held.is_none()
            && (self.loading.is_none() || measured.is_some())
            && let Some(s) = &mut self.sink
        {
            if let (Some(l), Some((len, xmin))) = (&mut self.loading, measured)
                && key_table(key) == l.table
            {
                debug_assert!(crate::storage::toast::is_row_key(key));
                debug_assert_eq!(crate::exec::scan::row_xmin(head).ok(), Some(xmin));
                debug_assert_eq!(crate::storage::row::stored_tuple_len(rest, &l.types, &l.virt), Some(len));
                l.load.row(Some(len), xmin);
            }
            if !self.loads.is_empty() {
                let t = key_table(key);
                self.loads.retain(|l| l.0 != t);
            }
            s.push_parts(key, head, rest);
            self.wrote = true;
            if s.data.len() + 12 * s.ents.len() >= self.db.store.txn_spill_bytes() {
                return self.flush_sink(false);
            }
            return Ok(());
        }
        let mut v = Vec::with_capacity(head.len() + rest.len());
        v.extend_from_slice(head);
        v.extend_from_slice(rest);
        self.put_fresh(key.to_vec(), v)
    }

    /// A bulk load (COPY FROM) whose rows and entries nothing reads before it ends opens a
    /// sink: its fresh writes (`put_fresh`) are kept as bytes and go to disk as sorted runs,
    /// linked at commit, instead of through the write buffer and its journal (a map insert
    /// and an undo record per key). Not with a savepoint open (nothing may roll back to
    /// within the load), in a read-only or SSI-tracked transaction. Returns whether it
    /// opened. Until `close_sink` nothing reads the sink's writes: the caller sees to that.
    pub fn open_sink(&mut self) -> bool {
        if self.read_only || !self.savepoints.is_empty() || self.serializable_tracked() {
            return false;
        }
        self.cur_xid();
        // (Its room a megabyte, then the buffer's size at once: grown by doubling, its bytes
        // passed the buffer's size by up to half again while being copied.)
        self.sink = Some(Box::new(Sink::new(self.db.store.txn_spill_bytes())));
        true
    }

    /// Whether the sink's writes may go to runs (else, when it fills, into the buffer): nothing
    /// will rewrite them in place, as TID stamping does (`Txn::restamp`).
    pub fn sink_runs_ok(&mut self) {
        if let Some(s) = &mut self.sink {
            s.runs_ok = true;
        }
    }

    pub fn sink_open(&self) -> bool {
        self.sink.is_some()
    }

    /// The new heap of a plain CREATE TABLE AS. Its rows arrive in
    /// ascending row-id order, unseen by the query that supplies them.
    /// Require its own open sink, with no collection or sizing in it.
    pub(crate) fn load_heap_run(&mut self) -> Result<Option<spill::FreshRun>> {
        if self.sink.is_none() || self.held.is_some() || self.loading.is_some() {
            return Ok(None);
        }
        self.new_heap_run().map(|r| Some(r.dense_heap()))
    }

    /// VACUUM FULL can link the changed rows directly. The table lock
    /// excludes writers, each key occurs once, and there is no earlier
    /// write to supersede or snapshot conflict check to bypass.
    pub(crate) fn can_restamp_heap(&self, oid: u32) -> bool {
        !self.read_only && !self.isolation.txn_snapshot() && !self.serializable_tracked()
            && self.savepoints.is_empty() && !self.wrote && self.writes.is_empty() && self.runs.is_none()
            && self.sink.is_none() && self.held.is_none() && self.loading.is_none()
            && self.holds_lock_mode(&locks::relation_key_bytes(self.db.oid, oid), LockMode::AccessExclusive)
    }

    pub(crate) fn new_heap_run(&mut self) -> Result<spill::FreshRun> {
        self.cur_xid();
        let ts = self.position() as u64 + 1;
        self.journal.push((Vec::new(), None));
        self.derived.clear();
        let dir = self.db.store.spill_dir().join(self.id.to_string());
        let runs = Self::runs_in(&mut self.runs, dir, &self.rdels, self.db.store.compress());
        runs.fresh_run(self.write_cid, ts, false)
    }

    /// The new heap, once for each row in key order. Subsequent
    /// writes invalidate its link to the commit as for any other run.
    pub(crate) fn finish_heap_run(&mut self, run: spill::FreshRun) -> Result<()> {
        self.wrote = true;
        self.runs.as_mut().expect("began a heap run").add_fresh_run(run)
    }

    /// The load is done (or something is about to read its writes): what the sink holds goes
    /// in, as a run when that may and it is big enough, else into the buffer.
    pub fn close_sink(&mut self) -> Result<()> {
        if self.sink.is_none() {
            return Ok(());
        }
        self.flush_sink(true)
    }

    /// Whether `table` is empty but for what this transaction writes into it from here on: it
    /// emptied it (a range deletion over the whole table, TRUNCATE's) and wrote nothing into
    /// it since. No savepoint open (the load could be rolled back alone).
    pub fn table_emptied(&self, table: u32) -> Result<bool> {
        let start = crate::storage::keys::index_prefix(table, 0);
        let end = crate::storage::keys::prefix_end(&crate::storage::keys::index_prefix(table, u32::MAX));
        let rows_end = crate::storage::keys::prefix_end(&start);
        if !self.savepoints.is_empty() || !self.rdels.iter().any(|r| r.contains(&start) && r.end.as_slice() >= rows_end.as_slice()) {
            return Ok(false);
        }
        let wrote = self.writes.range::<WK, _>(wk_range(start.as_slice(), end.as_slice())).next().is_some();
        Ok(!wrote && self.runs.as_ref().is_none_or(|r| r.scan(&start, &end, LATEST).next().is_none()))
    }

    /// A load into `table`, which it found emptied (`table_emptied`), measured as its rows
    /// went in: what VACUUM finds in it, as of this transaction's commit, unless anything else
    /// writes into it first (`drop_load_of`).
    pub fn note_load(&mut self, table: u32, load: unchanged::Load) {
        self.loads.retain(|l| l.0 != table);
        if self.savepoints.is_empty() {
            self.loads.push((table, Box::new(load)));
        }
    }

    /// A COPY's new rows of `table` are held (`put_fresh`) until their multi-insert batch
    /// has its TIDs (`store_held_rows`): each row is stored once, with its TID, instead of
    /// stored and then stamped (`sizing::stamp_tids`). Nothing reads them meanwhile (COPY's
    /// multi-insert rule, no unique or exclusion check: the caller sees to it).
    pub fn hold_rows(&mut self, table: u32) {
        self.held = Some((table, HeldRows::default()));
    }

    /// The held rows stored under `keys` (in the order they were held) go in with `tids`.
    /// Rows held under other keys (none, when the batch is the one held) stay held.
    pub fn store_held_rows(&mut self, keys: &[Vec<u8>], tids: &[(u32, u16)]) -> Result<()> {
        let Some((t, mut rows)) = self.held.take() else {
            return Ok(());
        };
        let mut r = Ok(());
        let mut head = Vec::with_capacity(31);
        for (k, tid) in keys.iter().zip(tids) {
            if let Some((hk, bytes)) = rows.first()
                && hk == k.as_slice()
            {
                r = self.put_held(hk, bytes, *tid, &mut head);
                rows.pop();
                if r.is_err() {
                    break;
                }
            }
        }
        self.held = Some((t, rows));
        r
    }

    /// A row held as `bytes` goes in under `key` with its TID (`exec::scan::with_tid`'s bytes, in two parts).
    fn put_held(&mut self, key: &[u8], bytes: &[u8], tid: (u32, u16), head: &mut Vec<u8>) -> Result<()> {
        let (xmin, rest) = crate::exec::scan::tid_header(bytes, tid, head)?;
        let measured = self.loading.as_ref().filter(|l| key_table(key) == l.table).and_then(|l| {
            crate::storage::row::stored_tuple_len(rest, &l.types, &l.virt).map(|len| (len, xmin))
        });
        self.put_fresh_parts_measured(key, head, rest, measured)
    }

    /// Rows are held no longer: those still held go in as they are (without TIDs).
    pub fn end_hold(&mut self) -> Result<()> {
        let Some((_, mut rows)) = self.held.take() else {
            return Ok(());
        };
        while let Some((k, v)) = rows.first() {
            self.put_fresh(k.to_vec(), v.to_vec())?;
            rows.pop();
        }
        Ok(())
    }

    /// A load into `table` begins (COPY into a table it found emptied, `table_emptied`): its
    /// rows are measured as they go in (`put_fresh`) until `finish_load`.
    pub fn start_load(&mut self, table: u32, types: Vec<crate::types::DataType>, virt: Vec<bool>) {
        let load = unchanged::Load::new(unchanged::layout_of(&types, &virt));
        self.loading = Some(Box::new(Loading { table, types, virt, load }));
    }

    /// The load is done: what it measured is kept to the commit (`note_load`).
    pub fn finish_load(&mut self) {
        if let Some(l) = self.loading.take()
            && l.load.sized()
        {
            self.note_load(l.table, l.load);
        }
    }

    fn drop_load_of(&mut self, key: &[u8]) {
        let t = key_table(key);
        self.loads.retain(|l| l.0 != t);
    }

    /// At the commit of a transaction that spilled: the buffer's writes in tables and indexes
    /// it wrote only fresh keys of since the last spill (`stale_segs`) go to linkable runs of
    /// their own, so the runs of a load into a table with indexes link (the buffer's last
    /// entries are in every run's index range) and these aren't merged into the commit's
    /// file either. (Journal places mean nothing past the commit.)
    fn link_fresh_buffer(&mut self, runs: &mut Runs) -> Result<()> {
        let stale = &self.stale_segs;
        let fresh = |k: &[u8]| k != CATALOG_KEY && !stale.contains(&seg_of(k));
        if !self.writes.keys().any(|k| fresh(k)) {
            return Ok(());
        }
        let mut linkable = Vec::new();
        let mut rest = Vec::new();
        for (k, e) in std::mem::take(&mut self.writes).into_iter().rev() {
            if fresh(&k) && e.v.is_some() {
                linkable.push((k.0, e));
            } else {
                rest.push((k, e));
            }
        }
        self.writes = rest.into_iter().collect();
        runs.write_fresh_buffer(linkable)
    }

    /// The sink's writes go in (`open_sink`): sorted, as linkable runs of the spilled writes
    /// (`sink::Sink::flush_runs`: one a table or index), stamped with a journal place of their
    /// own (a placeholder in the journal: no snapshot taken before sees them, every one after
    /// does), or into the buffer. `last`: the sink closes.
    fn flush_sink(&mut self, last: bool) -> Result<()> {
        let Some(mut s) = self.sink.take() else {
            return Ok(());
        };
        // (Below a megabyte, or a quarter of the buffer's size, a run isn't worth a file of
        // the store's; once the load has written runs, its last entries go to runs too.)
        if s.runs_ok && (s.data.len() >= (self.db.store.txn_spill_bytes() / 4).min(1 << 20) || last && s.close_writes_runs()) {
            let ts = self.position() as u64 + 1;
            self.journal.push((Vec::new(), None));
            self.derived.clear();
            let dir = self.db.store.spill_dir().join(self.id.to_string());
            let runs = Self::runs_in(&mut self.runs, dir.clone(), &self.rdels, self.db.store.compress());
            let written = s.flush_runs(runs, &dir, self.write_cid, ts, last)?;
            SINK_RUNS.fetch_add(written, Ordering::Relaxed);
        } else {
            let data = std::mem::take(&mut s.data);
            for e in std::mem::take(&mut s.ents) {
                let k = (e.0 + e.1) as usize;
                let v = Bytes::copy_from_slice(&data[k..k + e.2 as usize]);
                self.record(data[e.0 as usize..k].to_vec(), Some(v), true);
                self.maybe_spill()?;
            }
            if !last {
                self.sink = Some(s);
            }
            return Ok(());
        }
        if !last {
            self.sink = Some(s);
        }
        Ok(())
    }

    pub fn put(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        if self.read_only && !self.temp_key(&key) {
            bail!(
                READ_ONLY_SQL_TRANSACTION,
                "cannot execute this statement in a read-only transaction"
            );
        }
        self.buffer(key, Some(Bytes::from(value)));
        self.maybe_spill()
    }

    /// Replace the bytes of a row this transaction wrote with the same row stored with its
    /// heap TID (`sizing::stamp_tids`, once its batch is modelled): in place while the
    /// current command's version is the newest, in the write buffer (no reader can tell the
    /// two apart, so there is nothing to journal), else a `put`.
    pub fn restamp(&mut self, key: &[u8], value: Vec<u8>) -> Result<()> {
        if let Some(e) = self.writes.get_mut(WK::of(key))
            && e.cid == Some(self.write_cid)
            && let Some(old) = &e.v
        {
            self.buf_bytes = (self.buf_bytes + value.len()).saturating_sub(old.len());
            e.v = Some(Bytes::from(value));
            return Ok(());
        }
        self.put(key.to_vec(), value)
    }

    /// `put` of an entry of an index this statement is building, which nothing can need to
    /// see past: no snapshot taken before could read an index that didn't exist, and with no
    /// savepoint open nothing can roll back to before it (a rollback of the whole
    /// transaction drops the buffer). So, unless a savepoint is open or the key was written
    /// already, it goes in without an undo record (an index build's entries otherwise doubled
    /// in memory by the journal).
    pub fn put_new_index_entry(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        if self.read_only
            || !self.savepoints.is_empty()
            || self.writes.contains_key(WK::of(key.as_slice()))
            || self.runs_get(&key, LATEST)?.is_some()
        {
            return self.put(key, value);
        }
        self.buf_bytes += key.len() + value.len() + 80;
        let ent = Ent {
            v: Some(Bytes::from(value)),
            cid: Some(self.write_cid),
            ts: self.position() as u64,
        };
        self.writes.insert(WKey(key), ent);
        self.wrote = true;
        self.cur_xid();
        self.maybe_spill()
    }

    /// Whether a new index's entries in [start, end) can go to disk sorted, as a run of the
    /// transaction's spilled writes (`txn::spill`), without passing through the write buffer:
    /// nothing written there, no savepoint open.
    pub fn index_runs_direct(&self, start: &[u8], end: &[u8]) -> Result<bool> {
        if self.read_only || !self.savepoints.is_empty() {
            return Ok(false);
        }
        if self.writes.range::<WK, _>(wk_range(start, end)).next().is_some() {
            return Ok(false);
        }
        Ok(match &self.runs {
            Some(r) => r.scan(start, end, LATEST).next().transpose()?.is_none(),
            None => true,
        })
    }

    /// A parallel index build's entries (`index_runs_direct` said they may), each key with
    /// its tail's length, in key order, as one linkable run: alone in its range, it goes to
    /// the store's bottom level as it is at commit (`Store::alone_at_bottom`), no compaction
    /// merging it again. An entry's value is its row's data key: `table` (the table's
    /// 8-byte prefix) and the key's last `tail` bytes (`index_entry_key`). `fill` gives the
    /// entries to the function it is called with, one at a time (they may come from files).
    pub fn put_index_run(&mut self, table: &[u8], fill: &mut dyn FnMut(&mut dyn FnMut(&[u8], usize) -> Result<()>) -> Result<()>) -> Result<()> {
        let (cid, ts) = (self.write_cid, self.position() as u64);
        let dir = self.db.store.spill_dir().join(self.id.to_string());
        let r = Self::runs_in(&mut self.runs, dir, &self.rdels, self.db.store.compress());
        let mut run = r.fresh_run(cid, ts, true)?;
        fill(&mut |k, tail| run.push_index(k, table, tail))?;
        r.add_fresh_run(run)?;
        self.wrote = true;
        self.cur_xid();
        Ok(())
    }

    /// `delete` of an index entry, or of a row and its out-of-line values, by a statement
    /// nothing in which can read the table through this transaction's writes before it ends
    /// (`exec::dml` decides: a DELETE without BEFORE ROW triggers, RETURNING or anything
    /// volatile, whose own snapshot doesn't see its writes): it waits in a list and goes in
    /// with the statement's others (`flush_entry_deletes`), sorted, as a run of the spilled
    /// writes when the transaction has written nothing else in those tables and indexes,
    /// instead of a buffer write and its undo record each. (Postgres's DELETE leaves index
    /// entries alone; the engine's go with their rows.)
    pub fn defer_entry_delete(&mut self, key: Vec<u8>) -> Result<()> {
        if self.read_only || !self.savepoints.is_empty() {
            return self.delete(key);
        }
        self.entry_deletes_bytes += key.len() + 32;
        self.entry_deletes_owned.push(key);
        self.entry_deletes_due()
    }

    /// `defer_entry_delete` of the key `put` appends to the buffer it is given (the
    /// statement's keys' own: no allocation a key).
    pub fn defer_entry_delete_with(&mut self, put: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        if self.read_only || !self.savepoints.is_empty() {
            let mut key = Vec::new();
            put(&mut key);
            return self.delete(key);
        }
        let start = self.entry_deletes_keys.len();
        put(&mut self.entry_deletes_keys);
        let end = self.entry_deletes_keys.len();
        self.entry_deletes_bytes += end - start + 32;
        self.entry_deletes.push((start as u32, end as u32));
        self.entry_deletes_due()
    }

    /// The deferred deletes go in as a run once they hold half the write buffer's bytes (at
    /// most 32 MB).
    fn entry_deletes_due(&mut self) -> Result<()> {
        if self.entry_deletes_bytes >= self.entry_deletes_run_bytes() {
            self.put_entry_deletes()?;
        }
        Ok(())
    }

    /// A rewrite of the rows in [start, end) (a table's) by a statement scanning all of them
    /// at `snap` and deleting some (`storage::rewrite`), when its files can take the table's
    /// place: the statement's deletions go in as runs of their own (no savepoint open,
    /// nothing of the transaction's in the range: `put_entry_deletes_of`'s test), the
    /// snapshot is the one its row locks are checked against, and the store's files allow it
    /// (`Store::rewrite_rows`; `per_row`: the deletions a deleted row makes). One a
    /// transaction.
    pub fn start_rewrite(&self, start: &[u8], end: &[u8], snap: u64, per_row: u64) -> Result<Option<crate::storage::rewrite::Rewrite>> {
        if self.read_only
            || self.prepared
            || !self.savepoints.is_empty()
            || self.rewrite.is_some()
            || self.sink.is_some()
            || !self.rdels.is_empty()
            || self.ddl_reads.is_some()
            || snap != self.snapshot_ts
            || self.writes.range::<WK, _>(wk_range(start, end)).next().is_some()
            || self.runs.as_ref().is_some_and(|r| r.scan(start, end, LATEST).next().is_some())
        {
            return Ok(None);
        }
        self.db.store.rewrite_rows(start, end, snap, per_row)
    }

    /// The statement's rewrite is done (`start_rewrite`): kept for the commit.
    pub fn keep_rewrite(&mut self, p: crate::storage::rewrite::Prepared) {
        self.rewrite = Some(p);
    }

    /// The linked runs (by their place in `linked`) that hold rewrite `p`'s deletions and
    /// nothing else, when the commit's writes in its range are those deletions alone: nothing
    /// in the buffer (`writes`) or in the runs merged into the commit (`runs`, the linked ones
    /// taken out), and the linked runs with keys in the range hold deletions alone (a later
    /// statement's write to the table, which the files know nothing of, drops the rewrite: its
    /// deferred deletes in `put_entry_deletes_of`). A run of deletions that holds other
    /// tables' or indexes' too (many runs merged, `spill::LINKED_MERGE_FAN`) isn't one of
    /// them: it stays where the commit puts it, its deletions of the table's rows deleting
    /// nothing the new file holds, until a compaction drops it.
    fn rewrite_runs(
        p: &crate::storage::rewrite::Prepared,
        writes: &BTreeMap<WKey, Ent>,
        runs: &Runs,
        linked: &[Arc<crate::storage::sst::SstReader>],
    ) -> Option<Vec<usize>> {
        let (start, end) = p.range();
        if writes.range::<WK, _>(wk_range(start, end)).next().is_some() || runs.scan(start, end, LATEST).next().is_some() {
            crate::storage::rewrite::note("rewrite dropped at commit: other writes of the transaction in the table".into());
            return None;
        }
        let mut at = Vec::new();
        let (mut deletes, mut others) = (0, false);
        for (i, f) in linked.iter().enumerate() {
            let (first, last) = (crate::storage::sst::user_key(&f.meta.first_key), crate::storage::sst::user_key(&f.meta.last_key));
            if last < start || first >= end {
                continue;
            }
            if f.meta.deletes != f.meta.entries {
                crate::storage::rewrite::note("rewrite dropped at commit: a run of the table's with values".into());
                return None;
            }
            match first < start || last >= end {
                true => others = true,
                false => {
                    at.push(i);
                    deletes += f.meta.entries;
                }
            }
        }
        // (The runs of its rows alone hold as many deletions as it deleted rows, or fewer
        // where a merged run holds some.)
        let its = if others { deletes <= p.deleted() } else { deletes == p.deleted() };
        if !its {
            crate::storage::rewrite::note(format!("rewrite dropped at commit: its deletions aren't the runs' ({deletes} there, {} deleted)", p.deleted()));
        }
        its.then_some(at)
    }

    /// The statement's deferred index entry deletes go in (`defer_entry_delete`): it ends,
    /// or something is about to read what it wrote (its AFTER triggers).
    pub fn flush_entry_deletes(&mut self) -> Result<()> {
        let r = self.put_entry_deletes();
        self.entry_deletes_direct = None;
        self.entry_deletes_plain = false;
        r
    }

    /// Whether the running statement's deferred deletes go in as runs without filters: its
    /// deletions make a compaction due at its commit (`storage::rewrite::Rewrite::sure`),
    /// which merges the runs away, so their filters would be made for nothing.
    pub fn plain_entry_deletes(&mut self, plain: bool) {
        self.entry_deletes_plain = plain;
    }

    fn put_entry_deletes(&mut self) -> Result<()> {
        // (Every statement's start asks: mostly none.)
        if self.entry_deletes.is_empty() && self.entry_deletes_owned.is_empty() {
            self.entry_deletes_bytes = 0;
            return Ok(());
        }
        let keys = std::mem::take(&mut self.entry_deletes);
        let buf = std::mem::take(&mut self.entry_deletes_keys);
        let mut owned = std::mem::take(&mut self.entry_deletes_owned);
        let r = self.put_entry_deletes_of(&mut owned, &keys, &buf);
        // (Their room kept for the statement's next ones.)
        (self.entry_deletes, self.entry_deletes_keys, self.entry_deletes_owned) = (keys, buf, owned);
        self.entry_deletes.clear();
        self.entry_deletes_keys.clear();
        self.entry_deletes_owned.clear();
        r
    }

    fn put_entry_deletes_of(&mut self, owned: &mut Vec<Vec<u8>>, keys: &[(u32, u32)], buf: &[u8]) -> Result<()> {
        let bytes = std::mem::take(&mut self.entry_deletes_bytes);
        if keys.is_empty() && owned.is_empty() {
            return Ok(());
        }
        // (A few go into the buffer: below a megabyte, or a 64th of the buffer's size, a run
        // isn't worth a file, as the sink's aren't.)
        if bytes < (self.db.store.txn_spill_bytes() / 64).min(1 << 20) && self.entry_deletes_direct.is_none() {
            for k in owned.drain(..) {
                self.delete(k)?;
            }
            for k in keys.iter() {
                self.delete(buf[k.0 as usize..k.1 as usize].to_vec())?;
            }
            return Ok(());
        }
        let mut keys: Vec<&[u8]> = owned.iter().map(Vec::as_slice).chain(keys.iter().map(|r| &buf[r.0 as usize..r.1 as usize])).collect();
        sort_by_key_after(&mut keys, 0, |k| k);
        self.put_deletes_sorted(keys)
    }

    /// The bytes of deferred deletes (`defer_entry_delete`'s count) that go in as a run.
    pub fn entry_deletes_run_bytes(&self) -> usize {
        (self.db.store.txn_spill_bytes() / 2).min(32 << 20)
    }

    /// Deletes a statement deferred itself (a bulk DELETE's, `exec::dml::BulkDels`), `keys`
    /// sorted (each 8-byte prefix's together: a table's rows, then each index's entries),
    /// `bytes` as `defer_entry_delete` counts them: what `put_entry_deletes` makes of the
    /// deferred deletes, without their copy into its list and its sort.
    pub fn put_sorted_deletes(&mut self, keys: Vec<&[u8]>, bytes: usize) -> Result<()> {
        debug_assert!(keys.is_sorted());
        if keys.is_empty() {
            return Ok(());
        }
        if self.read_only || !self.savepoints.is_empty() || (bytes < (self.db.store.txn_spill_bytes() / 64).min(1 << 20) && self.entry_deletes_direct.is_none()) {
            for k in keys {
                self.delete(k.to_vec())?;
            }
            return Ok(());
        }
        self.put_deletes_sorted(keys)
    }

    /// `put_entry_deletes_of` of its keys sorted.
    fn put_deletes_sorted(&mut self, keys: Vec<&[u8]>) -> Result<()> {
        // (A table's rewrite an earlier statement left, `keep_rewrite`: more of the table's
        // rows go now, which its files hold. Given up.)
        if let Some(p) = &self.rewrite {
            let (start, end) = p.range();
            let at = keys.partition_point(|k| *k < start);
            if keys.get(at).is_some_and(|k| *k < end) {
                self.rewrite = None;
            }
        }
        let direct = match self.entry_deletes_direct {
            Some(d) => d,
            // (Each index's entries start with its table's and its own id: 8 bytes.)
            None => {
                self.savepoints.is_empty() && !keys.chunk_by(|a, b| a.get(..8) == b.get(..8)).any(|g| {
                    let start = &g[0][..g[0].len().min(8)];
                    let end = crate::storage::keys::prefix_end(start);
                    self.writes
                        .range::<WK, _>(wk_range(start, end.as_slice()))
                        .next()
                        .is_some()
                        || self.runs.as_ref().is_some_and(|r| r.scan(start, &end, LATEST).next().is_some())
                })
            }
        };
        self.entry_deletes_direct = Some(direct);
        if !direct {
            for k in keys {
                self.delete(k.to_vec())?;
            }
            return Ok(());
        }
        // (A journal place of their own, as the sink's runs have: no snapshot taken before
        // sees them, a cursor declared just before the statement included, and every one
        // after does.)
        let (cid, ts) = (self.write_cid, self.position() as u64 + 1);
        self.journal.push((Vec::new(), None));
        self.derived.clear();
        let dir = self.db.store.spill_dir().join(self.id.to_string());
        let runs = Self::runs_in(&mut self.runs, dir, &self.rdels, self.db.store.compress());
        runs.write_deletes(&mut keys.into_iter(), cid, ts, self.entry_deletes_plain)?;
        DELETE_RUNS.fetch_add(1, Ordering::Relaxed);
        self.wrote = true;
        self.cur_xid();
        Ok(())
    }

    pub fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        if self.read_only && !self.temp_key(&key) {
            bail!(
                READ_ONLY_SQL_TRANSACTION,
                "cannot execute this statement in a read-only transaction"
            );
        }
        self.buffer(key, None);
        self.maybe_spill()
    }

    /// Our own write `v` of `key` (as snapshot `st` sees our writes; None: as they are now)
    /// with a row's out-of-line values put back, read over the store at `ts`.
    fn resolve_own(&self, key: &[u8], v: Option<Bytes>, st: Option<&SnapState>, ts: u64) -> Result<Option<Bytes>> {
        let v = match v {
            Some(v) if crate::storage::toast::has_external(&v) && crate::storage::toast::is_row_key(key) => v,
            other => return Ok(other),
        };
        let view = self.db.store.view();
        let fetch = &mut |k: &[u8]| {
            let own = match st {
                Some(st) => self.snap_get(k, st)?,
                None => self.buf_get(k)?.map(|e| e.0),
            };
            match own {
                Some(Some(b)) => Ok(b),
                _ => crate::storage::toast::read_value(&view, k, ts),
            }
        };
        Ok(Some(Bytes::from(crate::storage::toast::splice(key, &v, None, fetch)?)))
    }

    /// Our own row `v` at `key`, as it is now, with its out-of-line values put back.
    pub fn whole_own(&self, key: &[u8], v: Bytes) -> Result<Option<Bytes>> {
        self.resolve_own(key, Some(v), None, u64::MAX >> 1)
    }

    /// Read through this transaction's own writes.
    pub fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        if let Some((v, _)) = self.buf_get(key)? {
            return self.resolve_own(key, v, None, self.snapshot_ts);
        }
        self.db.store.get(key, self.snapshot_ts)
    }

    /// `get`'s value as it is stored (a row's out-of-line values' pointers), for a writer
    /// that changes the row's bytes and stores them again.
    pub fn get_raw(&self, key: &[u8]) -> Result<Option<Bytes>> {
        if let Some((v, _)) = self.buf_get(key)? {
            return Ok(v);
        }
        Ok(self.db.store.get_version_raw(key, self.snapshot_ts)?.and_then(|(_, v)| v))
    }

    /// Newest committed version (ignoring our snapshot), for locking reads after a wait.
    pub fn get_latest(&self, key: &[u8]) -> Result<Option<(u64, Option<Bytes>)>> {
        if let Some((v, _)) = self.buf_get(key)? {
            return Ok(Some((u64::MAX, self.resolve_own(key, v, None, u64::MAX >> 1)?)));
        }
        self.db.store.get_version(key, u64::MAX >> 1)
    }

    /// `get_latest`'s value as it is stored (a row's out-of-line values' pointers): the
    /// version a writer holding the row's lock replaces.
    pub fn get_latest_raw(&self, key: &[u8]) -> Result<Option<Bytes>> {
        if let Some((v, _)) = self.buf_get(key)? {
            return Ok(v);
        }
        Ok(self.db.store.get_version_raw(key, u64::MAX >> 1)?.and_then(|(_, v)| v))
    }

    /// Read through this transaction's own writes over the data committed as of `ts`.
    pub fn get_at(&self, key: &[u8], ts: u64) -> Result<Option<Bytes>> {
        if let Some((v, _)) = self.buf_get(key)? {
            return self.resolve_own(key, v, None, ts);
        }
        self.db.store.get(key, ts)
    }

    /// Scan [start, end) merging our buffered writes over the snapshot.
    pub fn scan(&self, start: &[u8], end: &[u8]) -> TxnScan {
        self.scan_at(start, end, self.snapshot_ts)
    }

    /// Scan [start, end) over the newest committed data plus our writes (uniqueness checks).
    pub fn scan_latest(&self, start: &[u8], end: &[u8]) -> TxnScan {
        self.scan_at(start, end, self.db.store.visible_ts())
    }

    /// `scan_latest`'s first entry in [start, end) (key, value as stored), read without a
    /// merging scan: the store's first visible key (`Store::first_with`) against our
    /// buffered writes. None: not answered here (spilled writes or a range deletion of ours
    /// in the range, our delete of the store's first key, or deleted keys to step over):
    /// scan the range.
    pub fn first_latest(&self, start: &[u8], end: &[u8]) -> Result<Option<Option<(Vec<u8>, Bytes)>>> {
        if self.runs.is_some() || self.rdels.iter().any(|r| r.overlaps(start, end)) {
            return Ok(None);
        }
        let store = &self.db.store;
        let ts = store.visible_ts();
        let mut r = store.point_reader(ts, true);
        let below = match store.first_with(&mut r, start, end, false)? {
            crate::storage::point::First::Row(k, v) => Some((k, v)),
            crate::storage::point::First::None => None,
            crate::storage::point::First::Unknown => return Ok(None),
        };
        let range = (Bound::Included(start), Bound::Excluded(end));
        let mine = self.writes.range::<WK, _>(wk_bounds(range)).rev().find_map(|(k, e)| Some((k, e.v.clone()?)));
        let first = match (mine, below) {
            // (Our write of a key replaces the store's version.)
            (Some((k, v)), Some((bk, _))) if k.0.as_slice() <= bk.as_slice() => Some((k.0.clone(), v)),
            (_, Some((bk, bv))) => {
                // (The store's first key under a delete of ours: its next one would count.)
                if self.writes.get(WK::of(bk.as_slice())).is_some_and(|e| e.v.is_none()) {
                    return Ok(None);
                }
                Some((bk, bv))
            }
            (Some((k, v)), None) => Some((k.0.clone(), v)),
            (None, None) => None,
        };
        // (Debug builds: the merging scan at the same snapshot finds the same.)
        #[cfg(debug_assertions)]
        {
            let scanned = self.scan_at(start, end, ts).next().transpose()?;
            assert_eq!(first, scanned, "first entry in {start:?}..{end:?}");
        }
        Ok(Some(first))
    }

    /// Scan [start, end) merging our buffered writes over the data committed as of `ts`.
    pub fn scan_at(&self, start: &[u8], end: &[u8], ts: u64) -> TxnScan {
        self.scan_overlay(start, end, ts, None)
    }

    /// The journal position the next write takes.
    pub fn journal_pos(&self) -> usize {
        self.journal_base + self.journal.len()
    }

    /// Each write at journal position `from` or later to a key in [start, end): the key,
    /// its value now and the one the write replaced (both this transaction's; None:
    /// deleted, or none). None: the journal before `from` was spilled, or some of it was and a value
    /// replaced may be among what went (for one who only asks for the values now, `latest`, it goes on).
    #[allow(clippy::type_complexity)]
    pub fn written_since(&self, start: &[u8], end: &[u8], from: usize, latest: bool) -> Option<Vec<(Vec<u8>, Option<Bytes>, Option<Bytes>)>> {
        if from < self.journal_base || !latest && self.runs.is_some() {
            return None;
        }
        // (A range it deleted since lists the writes of ours it took, `delete_range`; the
        // committed rows it hid aren't writes of ours.)
        let at = (from - self.journal_base).min(self.journal.len());
        Some(
            self.journal[at..]
                .iter()
                .filter(|(k, _)| k.as_slice() >= start && k.as_slice() < end)
                .map(|(k, prev)| (k.clone(), self.writes.get(WK::of(k)).and_then(|e| e.v.clone()), prev.as_ref().and_then(|p| p.v.clone())))
                .collect(),
        )
    }

    /// Our writes in [start, end), as they are now (the spilled ones too).
    pub fn writes_in(&self, start: &[u8], end: &[u8]) -> Result<BTreeMap<Vec<u8>, Option<Bytes>>> {
        let mut out = BTreeMap::new();
        if let Some(r) = &self.runs {
            for e in r.scan(start, end, LATEST) {
                let (k, v) = e?;
                out.insert(k, v);
            }
        }
        out.extend(self.mem_in(start, end));
        Ok(out)
    }

    /// Whether `writes_in` has any, found without gathering them: a table this transaction has
    /// rewritten or loaded is all in it.
    pub fn wrote_in(&self, start: &[u8], end: &[u8]) -> Result<bool> {
        if self.writes.range::<WK, _>(wk_range(start, end)).next().is_some() {
            return Ok(true);
        }
        match &self.runs {
            Some(r) => Ok(r.scan(start, end, LATEST).next().transpose()?.is_some()),
            None => Ok(false),
        }
    }

    /// The buffer's writes in [start, end) (none of the spilled ones).
    fn mem_in<'a>(
        &'a self,
        start: &[u8],
        end: &[u8],
    ) -> impl Iterator<Item = (Vec<u8>, Option<Bytes>)> + 'a {
        self.writes
            .range::<WK, _>(wk_range(start, end))
            .rev()
            .map(|(k, e)| (k.0.clone(), e.v.clone()))
    }

    /// Where a reader of [start, end) in key order (`desc`: from its end back) may cut the
    /// range so that its first part holds `n` of the buffer's writes: None when the range
    /// holds no more than `n`. Forward, the part is [start, cut) and the rest [cut, end);
    /// backward, the part is [cut, end) and the rest [start, cut).
    ///
    /// A scan of a range copies the buffer's writes in it when it is made (`mem_in`), however
    /// few rows are read: the first or the last entry of an index the transaction has put N
    /// entries in cost N copies, and a transaction reading it after every insert N * N (max(id)
    /// then INSERT, 8,000 times: 5.7 s). A scan of a range is the scan of a part of it followed
    /// by the scan of the rest, wherever the cut: the scan node (`ScanNode::seek`) reads a
    /// range it has written much in by such parts, each the next of them only when it is
    /// reached. A walk of `n` + 1 of the buffer's keys; nothing is copied.
    pub fn own_cut(&self, start: &[u8], end: &[u8], n: usize, desc: bool) -> Option<Vec<u8>> {
        // (The buffer's keys descend: its range read backwards is in key order.)
        let range = self.writes.range::<WK, _>(wk_range(start, end));
        if desc {
            let mut it = range.map(|(k, _)| &k.0);
            let at = it.nth(n.checked_sub(1)?)?;
            it.next()?;
            Some(at.clone())
        } else {
            // (The next write's key: the part holds `n` writes, and the cut is a key of the
            // range, which means the same to the buffer and to the store. Not the `n`-th
            // write's key and a zero byte: the store's keys carry their version after the
            // key (`storage::mvcc_key`), so such a bound sorts before every stored version
            // of that key; the store's side of the rest then gave the key's row, whose
            // delete was in the first part (a count of 0 came out 2; agent 352).)
            let mut it = range.rev().map(|(k, _)| &k.0);
            it.nth(n.checked_sub(1)?)?;
            Some(it.next()?.clone())
        }
    }

    /// The buffer's writes of the first part of [start, end), in key order (`desc`: its last
    /// part, backwards), `n` of them at most, and with more than `n` in the range the cut
    /// (`own_cut`'s): one walk of the range, which the scan made of them walked anyway. A
    /// range of no more than `n` writes costs what it cost.
    #[allow(clippy::type_complexity)]
    fn own_part(&self, start: &[u8], end: &[u8], n: usize, desc: bool) -> (Vec<(Vec<u8>, Option<Bytes>)>, Option<Vec<u8>>) {
        let range = self.writes.range::<WK, _>(wk_range(start, end)).map(|(k, e)| (k.0.clone(), e.v.clone()));
        let more = n.saturating_add(1);
        // (The buffer's keys descend: its range read backwards is in key order.)
        let mut own: Vec<_> = if desc { range.take(more).collect() } else { range.rev().take(more).collect() };
        if own.len() <= n {
            return (own, None);
        }
        // (Forward the write past the part is the cut, and not the part's; backward the cut
        // is the part's first key.)
        let past = own.pop().expect("more than n").0;
        let cut = if desc { own.last().expect("n writes").0.clone() } else { past };
        (own, Some(cut))
    }

    /// Debug builds: the scans of the two parts `own_cut` makes of [start, end) give, one
    /// after the other, what the scan of the whole range gives (the keys and the values as
    /// stored), as the snapshot `s` sees it. Ranges of many writes are left out: the check
    /// copies them whole, which is what the parts are there to avoid.
    #[cfg(debug_assertions)]
    pub fn check_cut(&self, start: &[u8], end: &[u8], cut: &[u8], s: &Snap, desc: bool) {
        if self.writes.range::<WK, _>(wk_range(start, end)).take(2001).count() > 2000 {
            return;
        }
        let all = |a: &[u8], b: &[u8]| -> Option<Vec<(Vec<u8>, Bytes)>> {
            match desc {
                true => self.scan_rev(a, b, Some(s)).collect::<Result<Vec<_>>>().ok(),
                false => self.scan_snap(a, b, s).raw().collect::<Result<Vec<_>>>().ok(),
            }
        };
        let (first, second) = if desc { ((cut, end), (start, cut)) } else { ((start, cut), (cut, end)) };
        let (Some(whole), Some(mut parts), Some(rest)) = (all(start, end), all(first.0, first.1), all(second.0, second.1)) else { return };
        parts.extend(rest);
        assert!(whole == parts, "a range read in two parts at {cut:?} ({start:?}..{end:?}, desc {desc}): {} rows whole, {} in parts", whole.len(), parts.len());
    }

    /// What lies under the buffer in [start, end): the spilled writes as of journal mark
    /// `mark`, over the store at `ts` (rows as stored: `TxnScan` puts their out-of-line
    /// values back).
    fn lower(&self, start: &[u8], end: &[u8], ts: u64, mark: u64) -> Lower {
        let gone = self.own_excluded(start, end, mark);
        let store = self.db.store.scan_raw(start, left_end(start, end, &gone), ts).excluding(&gone);
        match &self.runs {
            Some(r) => Lower::Runs(Box::new(Overlay::new(r.scan(start, end, mark), store, false))),
            None => Lower::Store(Box::new(store)),
        }
    }

    /// `lower` in descending key order.
    fn lower_rev(&self, start: &[u8], end: &[u8], ts: u64, mark: u64) -> RevLower {
        let gone = self.own_excluded(start, end, mark);
        let store = self.db.store.scan_rev_raw(start, left_end(start, end, &gone), ts).excluding(&gone);
        match &self.runs {
            Some(r) => RevLower::Runs(Box::new(Overlay::new(r.scan_rev(start, end, mark), store, true))),
            None => RevLower::Store(store),
        }
    }

    /// Where a reader at `ts` of the rows in [start, end) gets their out-of-line values
    /// (`toast::Source`): our writes as `own` says (our spilled ones as of `mark`) over the
    /// store's. None when no table row can be in the range.
    fn toast_source(&self, start: &[u8], end: &[u8], ts: u64, mark: u64, own: OwnVals<'_>) -> Option<Arc<toast::Source>> {
        use crate::storage::toast as t;
        if !t::may_hold_rows(start, end) {
            return None;
        }
        let own: Vec<(Vec<u8>, Option<Bytes>)> = if self.writes.is_empty() && !matches!(own, OwnVals::Map(_)) {
            Vec::new()
        } else {
            // (A range of one table's rows: its values' range; else every table's values.)
            let range = t::value_range(start, end);
            let (lo, hi) = range.clone().unwrap_or_else(|| (Vec::new(), vec![0xFF; 9]));
            let keep = |k: &[u8]| range.is_some() || t::is_value_key(k);
            match own {
                OwnVals::Runs => Vec::new(),
                OwnVals::Now => self.mem_in(&lo, &hi).filter(|(k, _)| keep(k)).collect(),
                OwnVals::Snap(st) => self.snap_own(&lo, &hi, st).into_iter().filter(|(k, _)| keep(k)).collect(),
                OwnVals::Map(m) => m
                    .range::<[u8], _>((Bound::Included(&lo[..]), Bound::Excluded(&hi[..])))
                    .filter(|(k, _)| keep(k))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            }
        };
        let runs = self.runs.as_ref().and_then(|r| r.view()).map(|v| (v, mark));
        Some(Arc::new(toast::Source { own, runs, store: self.db.store.clone(), view: Default::default(), ts }))
    }

    /// Scan [start, end) at `ts`, merging `own` (all of our writes, captured earlier by
    /// `writes_in`; None: our current writes) over it.
    pub fn scan_overlay(
        &self,
        start: &[u8],
        end: &[u8],
        ts: u64,
        own: Option<&BTreeMap<Vec<u8>, Option<Bytes>>>,
    ) -> TxnScan {
        match own {
            Some(own) => {
                let range = (Bound::Included(start), Bound::Excluded(end));
                let src = self.toast_source(start, end, ts, LATEST, OwnVals::Map(own));
                let own: Vec<_> = own
                    .range::<[u8], _>(range)
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let store = self.db.store.scan_raw(start, end, ts).excluding(&self.own_excluded(start, end, LATEST));
                TxnScan::new(own, Lower::Store(Box::new(store)), src)
            }
            None => TxnScan::new(
                self.mem_in(start, end).collect(),
                self.lower(start, end, ts, LATEST),
                self.toast_source(start, end, ts, LATEST, OwnVals::Now),
            ),
        }
    }

    /// The transaction's view as it is now (a PL/pgSQL cursor's OPEN), for reading later as
    /// it was: the data snapshot, and how far its own writes had got.
    pub fn snap(&self) -> Snap {
        self.snap_for(self.cid)
    }

    /// A snapshot taken now for command `cid` (a statement's: it sees what earlier commands
    /// wrote, and none of what it and later ones write).
    pub fn snap_for(&self, cid: u32) -> Snap {
        Snap {
            cid,
            st: RefCell::new(self.snap_state()),
        }
    }

    fn snap_state(&self) -> SnapState {
        SnapState {
            txn: self.id,
            ts: self.snapshot_ts,
            _pin: Some(self.pin_at(self.snapshot_ts)),
            mark: self.position(),
            seen: self.position(),
            base: self.journal_base,
            rollbacks: self.rollbacks,
            prev: BTreeMap::new(),
        }
    }

    /// Bring `s` up to date with the writes made since it was taken.
    pub fn catch_up(&self, s: &Snap) {
        let mut s = s.st.borrow_mut();
        if s.txn != self.id {
            // Another transaction (a COMMIT in a procedure): nothing of ours to see past.
            *s = self.snap_state();
            return;
        }
        let pos = self.position();
        if s.rollbacks != self.rollbacks || pos < s.seen {
            // Writes were undone: redo the record from the snapshot's mark.
            s.prev.clear();
            s.mark = s.mark.min(pos);
            s.seen = s.mark;
            s.rollbacks = self.rollbacks;
        }
        if s.base != self.journal_base {
            // The buffer was spilled: what it held at the mark is in the runs now.
            s.prev.clear();
            s.base = self.journal_base;
            s.seen = s.mark.max(self.journal_base);
        }
        // (A mark before the buffer's first write reads the runs as of the mark instead.)
        if s.mark < self.journal_base || s.seen >= pos {
            return;
        }
        let from = s.seen - self.journal_base;
        for (k, prev) in &self.journal[from..] {
            s.prev
                .entry(k.clone())
                .or_insert_with(|| prev.as_ref().map(|e| e.v.clone()));
        }
        s.seen = pos;
    }

    /// Our write of `key` as the snapshot `st` sees it: Some(value; None: deleted), None:
    /// not written then.
    fn snap_get(&self, key: &[u8], st: &SnapState) -> Result<Option<Option<Bytes>>> {
        if st.mark < self.journal_base {
            return Ok(self.runs_get_cov(key, st.mark as u64)?.map(|e| e.0));
        }
        match st.prev.get(key) {
            Some(Some(v)) => Ok(Some(v.clone())),
            // (Nothing in the buffer then: a spilled write, or none. The runs as of the mark:
            // a run written since, a statement's deferred entry deletes, isn't seen.)
            Some(None) => Ok(self.runs_get_cov(key, st.mark as u64)?.map(|e| e.0)),
            None => match self.writes.get(WK::of(key)) {
                Some(e) => Ok(Some(e.v.clone())),
                None => Ok(self.runs_get_cov(key, st.mark as u64)?.map(|e| e.0)),
            },
        }
    }

    /// The buffer's writes in [start, end) as the snapshot `st` sees them (one whose mark
    /// is in the buffer's journal).
    fn snap_own(&self, start: &[u8], end: &[u8], st: &SnapState) -> BTreeMap<Vec<u8>, Option<Bytes>> {
        let mut own: BTreeMap<_, _> = self.mem_in(start, end).collect();
        for (k, prev) in st
            .prev
            .range::<[u8], _>((Bound::Included(start), Bound::Excluded(end)))
        {
            match prev {
                Some(v) => own.insert(k.clone(), v.clone()),
                None => own.remove(k),
            };
        }
        own
    }

    /// Scan [start, end) as of the snapshot `s`.
    pub fn scan_snap(&self, start: &[u8], end: &[u8], s: &Snap) -> TxnScan {
        self.scan_snap_part(start, end, s, usize::MAX).0
    }

    /// `scan_snap` of the first part of [start, end) alone when the buffer holds more than
    /// `n` writes in the range: the scan of [start, cut), and the cut (`own_cut`: the rest is
    /// [cut, end), for the caller to scan when the part has been read).
    pub fn scan_snap_part(&self, start: &[u8], end: &[u8], s: &Snap, n: usize) -> (TxnScan, Option<Vec<u8>>) {
        self.catch_up(s);
        let st = s.st.borrow();
        if st.mark < self.journal_base {
            // Taken before the last spill: none of the buffer, the runs as they were.
            let src = self.toast_source(start, end, st.ts, st.mark as u64, OwnVals::Runs);
            return (TxnScan::new(Vec::new(), self.lower(start, end, st.ts, st.mark as u64), src), None);
        }
        // (The runs as of the mark, as `snap_get` reads them.)
        let mark = st.mark as u64;
        if st.prev.is_empty() {
            let (own, cut) = self.own_part(start, end, n, false);
            let end = cut.as_deref().unwrap_or(end);
            let src = self.toast_source(start, end, st.ts, mark, OwnVals::Now);
            return (TxnScan::new(own, self.lower(start, end, st.ts, mark), src), cut);
        }
        // (The snapshot's own record of the writes since: the cut by a walk of its own.)
        let cut = if n == usize::MAX { None } else { self.own_cut(start, end, n, false) };
        let end = cut.as_deref().unwrap_or(end);
        let own = self.snap_own(start, end, &st);
        let src = self.toast_source(start, end, st.ts, mark, OwnVals::Snap(&st));
        (TxnScan::new(own.into_iter().collect(), self.lower(start, end, st.ts, mark), src), cut)
    }

    /// `scan_snap` of a range none of our writes can be in, read from a kept hot range
    /// (`Store::scan_raw_kept`): only the rows whose stored value `keep` takes. None: scan
    /// instead (writes or range deletions of ours may be in the range, spilled writes, or no
    /// hot range holds it; `keep` not called).
    pub fn scan_snap_kept(&self, start: &[u8], end: &[u8], s: &Snap, keep: &mut dyn FnMut(&[u8]) -> bool) -> Option<TxnScan> {
        self.catch_up(s);
        let st = s.st.borrow();
        let mark = st.mark as u64;
        if st.mark < self.journal_base
            || !st.prev.is_empty()
            || self.runs.is_some()
            || self.mem_in(start, end).next().is_some()
            || !self.own_excluded(start, end, mark).is_empty()
        {
            return None;
        }
        let store = self.db.store.scan_raw_kept(start, end, st.ts, keep)?;
        let src = self.toast_source(start, end, st.ts, mark, OwnVals::Now);
        Some(TxnScan::new(Vec::new(), Lower::Store(Box::new(store)), src))
    }

    /// `scan_snap`'s first entry of [start, end) as of the snapshot `s`, read by a point probe
    /// of the store (`Store::first_with`: each source positioned at `start`, no merging
    /// scan): Some(None) when there is none. None: scan instead (writes or range deletions
    /// of ours may be in the range, spilled writes, or the probe gave up). Values as stored:
    /// for ranges no table row is in (an index's entries).
    pub fn first_snap(&self, start: &[u8], end: &[u8], s: &Snap) -> Result<Option<Option<(Vec<u8>, Bytes)>>> {
        use crate::storage::point::First;
        self.catch_up(s);
        let st = s.st.borrow();
        let range = (Bound::Included(start), Bound::Excluded(end));
        if st.mark < self.journal_base
            || self.runs.is_some()
            || self.writes.range::<WK, _>(wk_bounds(range)).next().is_some()
            || st.prev.range::<[u8], _>(range).next().is_some()
            || self.rdels.iter().any(|r| r.ts <= st.mark as u64 && r.overlaps(start, end))
        {
            return Ok(None);
        }
        let store = &self.db.store;
        let mut r = store.point_reader(st.ts, false);
        Ok(match store.first_noted(&mut r, start, end)? {
            First::Row(k, v) => Some(Some((k, v))),
            First::None => Some(None),
            First::Unknown => None,
        })
    }

    /// `scan_snap`'s first entry of [start, end) as of the snapshot `s`, or (`last`) its
    /// last, from a kept hot range (`Store::end_kept`: one row read, the range not copied).
    /// None: scan instead (as `first_snap`, or no kept range holds it). Values as stored: for
    /// an index's entries.
    pub fn end_snap(&self, start: &[u8], end: &[u8], s: &Snap, last: bool) -> Option<Option<(Vec<u8>, Bytes)>> {
        self.catch_up(s);
        let st = s.st.borrow();
        let range = (Bound::Included(start), Bound::Excluded(end));
        if st.mark < self.journal_base
            || self.runs.is_some()
            || self.writes.range::<WK, _>(wk_bounds(range)).next().is_some()
            || st.prev.range::<[u8], _>(range).next().is_some()
            || self.rdels.iter().any(|r| r.ts <= st.mark as u64 && r.overlaps(start, end))
        {
            return None;
        }
        let row = self.db.store.end_kept(start, end, st.ts, last)?;
        Some(row.map(|(k, v)| (k.to_vec(), v)))
    }

    /// `end_snap` for `scan`'s view (the transaction's own, with all its writes): None also
    /// when a write of ours is in the range.
    pub fn end_now(&self, start: &[u8], end: &[u8], last: bool) -> Option<Option<(Vec<u8>, Bytes)>> {
        let range = (Bound::Included(start), Bound::Excluded(end));
        if self.runs.is_some()
            || self.writes.range::<WK, _>(wk_bounds(range)).next().is_some()
            || !self.own_excluded(start, end, LATEST).is_empty()
        {
            return None;
        }
        let row = self.db.store.end_kept(start, end, self.snapshot_ts, last)?;
        Some(row.map(|(k, v)| (k.to_vec(), v)))
    }

    /// `it` (a forward `scan_snap` at snapshot `s`) over [start, end) instead, its store
    /// sources keeping their places (`storage::Scan::reseek`): the next of ascending lookups
    /// reads on in the blocks the last one read. False: not such a scan (spilled writes, range
    /// deletions of ours, another snapshot): make a new one. `it` keeps reading rows as stored
    /// if it did.
    pub fn reseek_snap(&self, it: &mut TxnScan, start: &[u8], end: &[u8], s: &Snap) -> bool {
        self.reseek_snap_part(it, start, end, s, usize::MAX).is_some()
    }

    /// `reseek_snap` over the first part of [start, end) alone when the buffer holds more
    /// than `n` writes in the range (`scan_snap_part`): Some(the cut, if it was cut); None:
    /// not such a scan.
    pub fn reseek_snap_part(&self, it: &mut TxnScan, start: &[u8], end: &[u8], s: &Snap, n: usize) -> Option<Option<Vec<u8>>> {
        self.catch_up(s);
        let st = s.st.borrow();
        if st.mark < self.journal_base || !st.prev.is_empty() || self.runs.is_some() {
            return None;
        }
        let mark = st.mark as u64;
        if !self.own_excluded(start, end, mark).is_empty() {
            return None;
        }
        let Lower::Store(store) = &mut it.inner.lower else {
            return None;
        };
        let (own, cut) = self.own_part(start, end, n, false);
        let end = cut.as_deref().unwrap_or(end);
        if !store.reseek(start, end, st.ts) {
            return None;
        }
        let o = &mut it.inner;
        o.upper = own.into_iter().map(Ok as BufFn);
        o.upper_head = None;
        o.upper_done = false;
        o.lower_head = None;
        o.lower_done = false;
        // (Without writes of ours the values' source is the store's, whatever the range: the
        // one it had stays.)
        let keep = self.writes.is_empty() && it.src.is_some() == crate::storage::toast::may_hold_rows(start, end);
        if !keep {
            it.src = self.toast_source(start, end, st.ts, mark, OwnVals::Now);
            it.reader = None;
        }
        Some(cut)
    }

    /// Scan [start, end) in descending key order, as of the snapshot `s` (None: the
    /// transaction's current one, with all its writes).
    pub fn scan_rev(&self, start: &[u8], end: &[u8], s: Option<&Snap>) -> TxnRevScan {
        self.scan_rev_part(start, end, s, usize::MAX).0
    }

    /// `scan_rev` of the last part of [start, end) alone when the buffer holds more than `n`
    /// writes in the range, for a scan as of a snapshot: the scan of [cut, end), and the cut
    /// (`own_cut`: the rest is [start, cut)). The transaction's current view (no snapshot) is
    /// never cut: its rest, read later, would see later writes.
    pub fn scan_rev_part(&self, start: &[u8], end: &[u8], s: Option<&Snap>, n: usize) -> (TxnRevScan, Option<Vec<u8>>) {
        let (ts, own, mark, src, cut) = match s {
            Some(s) => {
                self.catch_up(s);
                let st = s.st.borrow();
                if st.mark < self.journal_base {
                    let src = self.toast_source(start, end, st.ts, st.mark as u64, OwnVals::Runs);
                    (st.ts, BTreeMap::new(), st.mark as u64, src, None)
                } else if st.prev.is_empty() {
                    let (own, cut) = self.own_part(start, end, n, true);
                    let start = cut.as_deref().unwrap_or(start);
                    let src = self.toast_source(start, end, st.ts, st.mark as u64, OwnVals::Snap(&st));
                    (st.ts, own.into_iter().collect(), st.mark as u64, src, cut)
                } else {
                    let cut = if n == usize::MAX { None } else { self.own_cut(start, end, n, true) };
                    let start = cut.as_deref().unwrap_or(start);
                    let src = self.toast_source(start, end, st.ts, st.mark as u64, OwnVals::Snap(&st));
                    (st.ts, self.snap_own(start, end, &st), st.mark as u64, src, cut)
                }
            }
            None => {
                let src = self.toast_source(start, end, self.snapshot_ts, LATEST, OwnVals::Now);
                (self.snapshot_ts, self.mem_in(start, end).collect(), LATEST, src, None)
            }
        };
        let from = cut.as_deref().unwrap_or(start);
        let scan = TxnRevScan {
            inner: Overlay::new(own.into_iter().rev().map(Ok as BufFn), self.lower_rev(from, end, ts, mark), true),
            src,
        };
        (scan, cut)
    }

    /// The store and the time snapshot `s` reads it at, when this transaction has written
    /// nothing (its snapshot reads are then the store's at that time): what readers on other
    /// threads (a parallel scan's workers) read through, as `get_snap` and `scan_snap` would.
    pub fn store_reader(&self, s: &Snap) -> Option<(Arc<Store>, u64)> {
        if self.wrote || self.runs.is_some() || !self.writes.is_empty() {
            return None;
        }
        self.catch_up(s);
        let st = s.st.borrow();
        (st.prev.is_empty() && st.mark >= self.journal_base).then(|| (self.db.store.clone(), st.ts))
    }

    /// Whether the store writes column blocks (storage format 5: `Store::colblocks`).
    pub fn colblocks(&self) -> bool {
        self.db.store.colblocks()
    }

    /// Read `key` as of the snapshot `s`.
    pub fn get_snap(&self, key: &[u8], s: &Snap) -> Result<Option<Bytes>> {
        self.catch_up(s);
        let st = s.st.borrow();
        match self.snap_get(key, &st)? {
            Some(v) => self.resolve_own(key, v, Some(&st), st.ts),
            None => self.db.store.get(key, st.ts),
        }
    }

    /// `get_snap` of each of `keys` (any order), the store's reads made together
    /// (`Store::get_versions`).
    pub fn get_many_snap(&self, keys: &[Vec<u8>], s: &Snap) -> Result<Vec<Option<Bytes>>> {
        self.get_many_snap_with(keys, s, true)
    }

    /// `get_many_snap` with rows as they are stored (their out-of-line values' pointers: a
    /// reader decoding some columns reads their values itself, from the source of a scan at
    /// `s`, `TxnScan::source`).
    pub fn get_many_snap_raw(&self, keys: &[Vec<u8>], s: &Snap) -> Result<Vec<Option<Bytes>>> {
        self.get_many_snap_with(keys, s, false)
    }

    /// `get_many_snap` (`resolve`) or `get_many_snap_raw` of one key, without their vectors
    /// (a unique key's row fetch).
    pub fn get_one_snap(&self, key: &[u8], s: &Snap, resolve: bool) -> Result<Option<Bytes>> {
        self.catch_up(s);
        let st = s.st.borrow();
        match self.snap_get(key, &st)? {
            Some(v) if resolve => self.resolve_own(key, v, Some(&st), st.ts),
            Some(v) => Ok(v),
            None => {
                let store = &self.db.store;
                let mut r = store.point_reader(st.ts, false);
                Ok(store.get_with(&mut r, key, resolve)?.and_then(|(_, v)| v))
            }
        }
    }

    /// `get_one_snap` (values put back) of a store writing column blocks: a column block's
    /// row handed back as its block and row (`point::Found::Col`, `Store::get_found_with`), not
    /// made; the transaction's own writes and rows of row blocks as their bytes.
    pub fn get_one_found_snap(&self, key: &[u8], s: &Snap) -> Result<Option<crate::storage::point::Found>> {
        use crate::storage::point::Found;
        self.catch_up(s);
        let st = s.st.borrow();
        match self.snap_get(key, &st)? {
            Some(v) => Ok(self.resolve_own(key, v, Some(&st), st.ts)?.map(Found::Bytes)),
            None => {
                let store = &self.db.store;
                let mut r = store.point_reader(st.ts, false);
                store.get_found_with(&mut r, key)
            }
        }
    }

    fn get_many_snap_with(&self, keys: &[Vec<u8>], s: &Snap, resolve: bool) -> Result<Vec<Option<Bytes>>> {
        self.catch_up(s);
        let st = s.st.borrow();
        let mut out: Vec<Option<Bytes>> = vec![None; keys.len()];
        // The keys the store answers: (key, its place in `keys`).
        let mut reads: Vec<(&[u8], usize)> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            match self.snap_get(key, &st)? {
                Some(v) if resolve => out[i] = self.resolve_own(key, v, Some(&st), st.ts)?,
                Some(v) => out[i] = v,
                None => reads.push((key, i)),
            }
        }
        if reads.is_empty() {
            return Ok(out);
        }
        reads.sort_unstable();
        let mut uniq: Vec<&[u8]> = reads.iter().map(|r| r.0).collect();
        uniq.dedup();
        let got = match resolve {
            true => self.db.store.get_versions(&uniq, st.ts)?,
            false => self.db.store.get_versions_raw(&uniq, st.ts)?,
        };
        let mut u = 0;
        for (key, i) in reads {
            while uniq[u] != key {
                u += 1;
            }
            out[i] = got[u].as_ref().and_then(|(_, v)| v.clone());
        }
        Ok(out)
    }

    /// `get_many_snap` (`resolve`) or `get_many_snap_raw` of strictly ascending `keys`, each
    /// row in its key's place: from the store by its sorted multi-get (`Store::get_sorted`)
    /// when none of the keys is one of this transaction's writes; else as
    /// `get_many_snap_with` reads them.
    pub fn get_sorted_snap(&self, keys: &[Vec<u8>], s: &Snap, resolve: bool) -> Result<Vec<Option<Bytes>>> {
        debug_assert!(keys.windows(2).all(|w| w[0] < w[1]), "keys strictly ascending");
        self.catch_up(s);
        let own = {
            let st = s.st.borrow();
            keys.iter().map(|k| self.snap_get(k, &st)).find_map(|r| r.transpose()).transpose()?.is_some()
        };
        if own {
            return self.get_many_snap_with(keys, s, resolve);
        }
        let ts = s.st.borrow().ts;
        self.db.store.get_sorted(keys, ts, resolve)
    }

    /// `get_sorted_snap`, rows of column blocks (storage format 5) made of the columns `cols`
    /// marks alone, the others NULL; this transaction's own rows as they are.
    pub fn get_sorted_snap_cols(&self, keys: &[Vec<u8>], s: &Snap, cols: &[bool]) -> Result<Vec<Option<Bytes>>> {
        debug_assert!(keys.windows(2).all(|w| w[0] < w[1]), "keys strictly ascending");
        self.catch_up(s);
        let own = {
            let st = s.st.borrow();
            keys.iter().map(|k| self.snap_get(k, &st)).find_map(|r| r.transpose()).transpose()?.is_some()
        };
        if own {
            return self.get_many_snap_with(keys, s, true);
        }
        let ts = s.st.borrow().ts;
        self.db.store.get_sorted_cols(keys, ts, true, cols)
    }

    /// Whether this transaction holds heavyweight lock `key` (in any mode).
    pub fn holds_lock(&self, key: &[u8]) -> bool {
        self.locks_held.keys().any(|(k, _)| k.as_slice() == key)
    }

    /// Whether this transaction holds heavyweight lock `key` in `mode`.
    pub fn holds_lock_mode(&self, key: &[u8], mode: LockMode) -> bool {
        self.locks_held.contains_key(&HeldKey(key, mode))
    }

    /// How many subtransactions it is in.
    fn depth(&self) -> usize {
        self.savepoints.len()
    }

    /// Whether another backend holds a lock on relation `rel` that a change of its rows, or of
    /// their locks, is made under (ROW SHARE up; a reader's doesn't count).
    pub(crate) fn others_change(&self, rel: u32) -> bool {
        !self.db.locks.conflicting_owners(&locks::relation_key(self.db.oid, rel), LockMode::Exclusive, self.lock_proc()).is_empty()
    }

    /// The backend this transaction's locks belong to.
    pub fn lock_proc(&self) -> u64 {
        locks::proc_of(self.id, self.lock_peer)
    }

    /// The waits a lock request of this transaction allows.
    pub fn waits(&self, policy: WaitPolicy) -> Waits<'_> {
        Waits {
            policy,
            cancel: &self.cancel,
            lock_timeout: self.limits.lock_timeout(),
            deadline: self.deadline,
            txn_deadline: self.limits.deadline(),
            deadlock_timeout: self.limits.deadlock_timeout(),
        }
    }

    /// Take heavyweight lock `key` in `mode` until the transaction ends (or the
    /// subtransaction taking it aborts). Ok(false) only for SKIP LOCKED.
    pub fn lock(
        &mut self,
        key: &[u8],
        mode: LockMode,
        policy: WaitPolicy,
        what: &dyn Fn() -> String,
    ) -> Result<bool> {
        // (Held already: what most statements of a transaction find, without a copy of the key.)
        if self.locks_held.contains_key(&HeldKey(key, mode)) {
            return Ok(true);
        }
        let fast = self.fast().is_some_and(|s| self.db.locks.acquire_fast(s, key, self.id, mode));
        let got = fast
            || self.db.locks.acquire(
                key,
                self.id,
                self.lock_proc(),
                mode,
                &self.waits(policy),
                what,
            )?;
        if got {
            self.table_used |= !fast;
            // (A transaction takes a few: room for them at once, not grown one by one.)
            if self.lock_journal.capacity() == 0 {
                self.lock_journal.reserve(8);
                self.locks_held.reserve(8);
            }
            // (Two copies of the key, not a SmallVec clone: its clone goes byte by byte.)
            self.lock_journal.push((LockKey::from_slice(key), mode));
            self.locks_held.insert((LockKey::from_slice(key), mode), self.savepoints.len());
            // A new lock may have waited for DDL that then committed: the statement reads the
            // catalog as it is now (LockRelationOid's AcceptInvalidationMessages).
            let accepted = self.accept_catalog();
            // Its own lock (the virtual transaction id's), which waiting for it waits on.
            self.hold_own_xact_lock();
            accepted?;
        }
        Ok(got)
    }

    /// WaitForLockers: wait until every transaction holding relation `rel`'s lock in a mode
    /// conflicting with `mode` has ended (the CONCURRENTLY commands' phases).
    pub fn wait_for_lockers(&mut self, rel: u32, mode: LockMode) -> Result<()> {
        let key = locks::relation_key(self.db.oid, rel);
        let proc = self.lock_proc();
        for owner in self.db.locks.conflicting_owners(&key, mode, proc) {
            let k = locks::xact_key(owner);
            self.db.locks.acquire(&k, self.id, proc, LockMode::Share, &self.waits(WaitPolicy::Block), &String::new)?;
            self.db.locks.release(&k, self.id, LockMode::Share);
        }
        self.accept_catalog()
    }

    /// WaitForOlderSnapshots: wait for every other transaction holding a snapshot as old as
    /// one taken now (a concurrent index build's last phase), each until it ends, unless it
    /// let go of every such snapshot meanwhile. While it waits, this transaction holds no
    /// snapshot others would wait for (Postgres's waiting backend has xmin 0).
    pub fn wait_for_older_snapshots(&mut self) -> Result<()> {
        let xids = self.db.xids().clone();
        let limit = xids.current_xmin();
        let had = self.xmin.take().is_some();
        let mut r = Ok(());
        for owner in xids.older_snapshot_owners(limit, self.id) {
            if !xids.holds_snapshot_older(owner, limit) {
                continue;
            }
            r = self.wait_for_lock(&locks::xact_key(owner));
            if r.is_err() {
                break;
            }
        }
        if had {
            self.xmin = Some(xids.register_snapshot_in(self.xmin_slot.as_ref(), Some(self.id)));
        }
        r
    }

    /// Where the heavyweight locks taken so far end (`release_locks_since`).
    pub fn lock_mark(&self) -> usize {
        self.lock_journal.len()
    }

    /// Release the heavyweight locks taken since `mark` (a utility statement's own
    /// transaction for each relation it processes, as VACUUM / ANALYZE commit after each).
    pub fn release_locks_since(&mut self, mark: usize) {
        while self.lock_journal.len() > mark {
            let k = self.lock_journal.pop().unwrap();
            self.locks_held.remove(&k);
            self.release_key(&k.0, k.1);
        }
    }

    /// The heavyweight locks taken since `mark`, out of the order ROLLBACK TO releases in
    /// (still held): a parallel worker part's, released with `release_held` when it ends.
    pub fn take_locks_since(&mut self, mark: usize) -> Vec<HeldLock> {
        if self.lock_journal.len() <= mark {
            return Vec::new();
        }
        self.lock_journal.split_off(mark)
    }

    /// Release locks `take_locks_since` took out (one the transaction asked for again
    /// meanwhile, finding it held, goes too).
    pub fn release_held(&mut self, held: Vec<HeldLock>) {
        for k in held {
            if self.locks_held.remove(&k).is_some() {
                self.release_key(&k.0, k.1);
            }
        }
    }

    /// Lock the row of object `oid` in system catalog `class` in `mode` until the
    /// transaction ends (heap_lock_tuple, or heap_update / heap_delete of the row when
    /// `modifies`: others' in-place updates of it then wait for us).
    pub fn lock_catalog_row(&mut self, class: u32, oid: u32, mode: RowLockMode, modifies: bool) -> Result<()> {
        let key = locks::catalog_row_key(class, oid);
        let name = catalog_name(class);
        self.lock_row(class, &key, mode, WaitPolicy::Block, &|| name.to_string(), &|| None)?;
        if modifies {
            self.row_modified(&key);
        }
        Ok(())
    }

    /// heap_inplace_lock of the row of object `oid` in system catalog `class` (an in-place
    /// update: VACUUM's and index builds' statistics, datfrozenxid): its tuple lock, held
    /// while waiting for another transaction updating the row or locking it more strongly
    /// than FOR KEY SHARE, which is waited for over and over until none is left.
    pub fn inplace_lock_catalog_row(&mut self, class: u32, oid: u32) -> Result<()> {
        let key = locks::catalog_row_key(class, oid);
        let tuple = locks::tuple_key(self.db.oid, class, &key);
        let proc = self.lock_proc();
        loop {
            let name = catalog_name(class);
            self.db.locks.acquire(
                &tuple,
                self.id,
                proc,
                LockMode::Exclusive,
                &self.waits(WaitPolicy::Block),
                &|| format!("row in relation \"{name}\""),
            )?;
            let Some(&holder) = self.db.locks.row_conflicts(&key, self.id, RowLockMode::NoKeyUpdate).first() else {
                self.db.locks.release(&tuple, self.id, LockMode::Exclusive);
                return self.accept_catalog();
            };
            let r = self.wait_for_xact(holder);
            self.db.locks.release(&tuple, self.id, LockMode::Exclusive);
            r?;
        }
    }

    /// Release one heavyweight lock this transaction took (`lock`) before it ends.
    pub fn unlock(&mut self, key: &[u8], mode: LockMode) {
        if self.locks_held.remove(&HeldKey(key, mode)).is_none() {
            return;
        }
        if let Some(i) = self.lock_journal.iter().rposition(|j| j.0.as_slice() == key && j.1 == mode) {
            self.lock_journal.remove(i);
        }
        self.release_key(key, mode);
    }

    /// The backend's fast-path slot (`locks::FastSlot`).
    /// Its backend's fast-path slot, as `fast` would find it (`lock_peer`'s), found by the
    /// session before.
    pub fn use_fast_slot(&self, slot: Option<Arc<locks::FastSlot>>) {
        let _ = self.fast_slot.set(slot);
    }

    fn fast(&self) -> Option<&Arc<locks::FastSlot>> {
        self.fast_slot.get_or_init(|| self.db.locks.fast_slot(self.lock_proc())).as_ref()
    }

    /// Release one hold of heavyweight lock `key` in `mode`: on the fast path or not.
    fn release_key(&self, key: &[u8], mode: LockMode) {
        if !self.fast().is_some_and(|s| self.db.locks.release_fast(s, key, self.id, mode)) {
            self.db.locks.release(key, self.id, mode);
        }
    }

    /// Take unique key lock `key` (Exclusive, with `policy`) for this (sub)transaction's
    /// index entry for `row` (`lock`, then `hold_unique_key`). Past a few thousand of them
    /// the next plain ones (no speculative token, no row whose index expressions others
    /// evaluate) go into the transaction's compact set while nobody else holds or wants them
    /// (`bulklocks`): released with the (sub)transaction, not listed here.
    pub fn lock_unique_key(
        &mut self,
        key: &[u8],
        token: Option<u32>,
        row: Option<Arc<Vec<crate::types::Value>>>,
        policy: WaitPolicy,
        what: &dyn Fn() -> String,
        row_key: Option<&[u8]>,
    ) -> Result<bool> {
        Ok(self.lock_unique_key_as(key, token, row, policy, what, row_key, false)? != Taken::No)
    }

    /// `lock_unique_key`, saying, when `report`, whether this transaction held the key
    /// already (in its current subtransaction's compact set or the main table: a multi-insert
    /// COPY's `FreshUnique`, which holds no key of its own before it starts, reads its keys
    /// from that). Without `report`, a key taken is `Taken::New` either way.
    #[allow(clippy::too_many_arguments)]
    pub fn lock_unique_key_as(
        &mut self,
        key: &[u8],
        token: Option<u32>,
        row: Option<Arc<Vec<crate::types::Value>>>,
        policy: WaitPolicy,
        what: &dyn Fn() -> String,
        row_key: Option<&[u8]>,
        report: bool,
    ) -> Result<Taken> {
        let compact = token.is_none() && row.is_none() && self.unique_keys_taken >= bulklocks::compact_after();
        let mut held = (compact || report) && self.locks_held.contains_key(&HeldKey(key, LockMode::Exclusive));
        if compact && !held {
            let holder = self.holder();
            let xid = self.cur_xid();
            let proc = self.lock_proc();
            self.table_used = true;
            // (The transaction's own lock is in the main table once it has its id: `cur_xid`.)
            let xact_held = holder == self.id && self.xid != 0 && self.xact_locks.contains(&self.id);
            let hold = |may_grow| self.db.locks.hold_compact_unique_key(key, self.id, proc, holder, xid, row_key, xact_held, may_grow);
            let took = match hold(false) {
                Ok(t) => t,
                Err(n) => {
                    crate::lastnet::ask(n)?;
                    hold(true).unwrap_or(None)
                }
            };
            match took {
                Some(true) => {
                    // (As `lock` and `hold_unique_key` do: the transaction's own lock, which
                    // waiting for it waits on, and its subtransaction's.)
                    if !self.xact_locks.contains(&self.id) {
                        self.db.locks.hold_xact_lock(self.id, self.id, proc, self.xid);
                        self.xact_locks.push(self.id);
                    }
                    if !self.xact_locks.contains(&holder) {
                        self.xact_locks.push(holder);
                    }
                    return Ok(Taken::New);
                }
                // (Its compact set's: taken again the usual way, as before.)
                Some(false) => held = true,
                None => {}
            }
        }
        let got = self.lock(key, LockMode::Exclusive, policy, what)?;
        if got {
            self.unique_keys_taken += 1;
            self.hold_unique_key(key, token, row, row_key);
        }
        Ok(match (got, held) {
            (false, _) => Taken::No,
            (true, true) => Taken::Held,
            (true, false) => Taken::New,
        })
    }

    /// Unique key locks taken (`lock_unique_key`) so far, not counting the compact ones.
    pub fn unique_keys_taken(&self) -> usize {
        self.unique_keys_taken
    }

    /// PREPARE TRANSACTION: the compact locks move into the lock manager's main tables
    /// (`LockManager::expand_compact`) and into this transaction's lists, so they are
    /// recorded, moved and restored as any.
    pub fn expand_compact_locks(&mut self) {
        let (keys, rows) = self.db.locks.expand_compact(self.id);
        for k in keys {
            let k = (LockKey::from_vec(k), LockMode::Exclusive);
            if !self.locks_held.contains_key(&k) {
                self.lock_journal.push(k.clone());
                self.locks_held.insert(k, 0);
            }
        }
        self.row_locks.extend(rows.into_iter().map(|r| (r, 0)));
    }

    /// Unique key lock `key` (just taken) now stands for this (sub)transaction's index
    /// entry for `row`: others' checks of the key wait for the running (sub)transaction,
    /// or for speculative insertion `token` while it is unfinished.
    pub fn hold_unique_key(
        &mut self,
        key: &[u8],
        token: Option<u32>,
        row: Option<Arc<Vec<crate::types::Value>>>,
        row_key: Option<&[u8]>,
    ) {
        let holder = self.holder();
        let xid = self.cur_xid();
        if holder != self.id {
            self.db.locks.hold_xact_lock(holder, self.id, self.lock_proc(), xid);
            if !self.xact_locks.contains(&holder) {
                self.xact_locks.push(holder);
            }
        }
        let kh = locks::KeyHolder { holder, xid, token, row, stored: None, row_key: row_key.map(<[u8]>::to_vec) };
        self.table_used = true;
        self.db.locks.set_key_holder(key, self.id, kh);
    }

    /// A speculative insertion is over: unique key lock `key` stands for this (sub)transaction's index entry from now on, as
    /// `hold_unique_key` has it. Past the first few thousand it goes into the compact set, unless others need the row (`row`) or the
    /// key was taken before this subtransaction.
    pub fn settle_unique_key(&mut self, key: &[u8], row: Option<Arc<Vec<crate::types::Value>>>, row_key: Option<&[u8]>) -> Result<()> {
        let held = HeldKey(key, LockMode::Exclusive);
        if row.is_none() && self.unique_keys_taken >= bulklocks::compact_after() && self.locks_held.get(&held) == Some(&self.savepoints.len()) {
            let (holder, xid, proc) = (self.holder(), self.cur_xid(), self.lock_proc());
            let settle = |may_grow| self.db.locks.settle_compact_unique_key(key, self.id, proc, holder, xid, row_key, may_grow);
            let moved = match settle(false) {
                Ok(m) => m,
                Err(n) => {
                    crate::lastnet::ask(n)?;
                    settle(true).unwrap_or(false)
                }
            };
            if moved {
                self.table_used = true;
                // (As `lock_unique_key_as` has it for a key that went in at once.)
                if !self.xact_locks.contains(&self.id) {
                    self.db.locks.hold_xact_lock(self.id, self.id, proc, self.xid);
                    self.xact_locks.push(self.id);
                }
                if !self.xact_locks.contains(&holder) {
                    self.xact_locks.push(holder);
                }
                self.locks_held.remove(&held);
                if let Some(i) = self.lock_journal.iter().rposition(|j| j.0.as_slice() == key && j.1 == LockMode::Exclusive) {
                    self.lock_journal.remove(i);
                }
                return Ok(());
            }
        }
        self.hold_unique_key(key, None, row, row_key);
        Ok(())
    }

    /// Row `row_key` (values `row`) enters exclusion constraint `con`: others' checks see
    /// the entry and wait for the running (sub)transaction (a dirty snapshot's in-progress
    /// index tuple), until it ends. (Its lock goes with the subtransaction if that aborts.)
    /// `token`: a speculative insertion's, until `settle_exclusion_entry`.
    pub fn hold_exclusion_entry(
        &mut self,
        con: u32,
        row_key: &[u8],
        row: Arc<Vec<crate::types::Value>>,
        token: Option<u32>,
    ) -> Result<()> {
        let (key, kh) = self.exclusion_entry(con, row_key, row, token)?;
        self.db.locks.add_excl_entry(con, &key, row_key, self.id, kh);
        Ok(())
    }

    /// `hold_exclusion_entry`, unless other transactions made entries since there were `seen`: those, and how many there
    /// are now (`LockManager::add_excl_entry_after`).
    #[allow(clippy::type_complexity)]
    pub fn hold_exclusion_entry_after(
        &mut self,
        con: u32,
        row_key: &[u8],
        row: Arc<Vec<crate::types::Value>>,
        seen: u64,
    ) -> Result<Option<(u64, Vec<(Vec<u8>, locks::KeyHolder)>)>> {
        let (key, kh) = self.exclusion_entry(con, row_key, row, None)?;
        Ok(self.db.locks.add_excl_entry_after(con, &key, row_key, self.id, kh, seen))
    }

    /// The lock that stands for row `row_key`'s entry in `con`, taken, and what others wait for by it.
    fn exclusion_entry(&mut self, con: u32, row_key: &[u8], row: Arc<Vec<crate::types::Value>>, token: Option<u32>) -> Result<(Vec<u8>, locks::KeyHolder)> {
        let key = locks::excl_entry_key(con, row_key);
        self.lock(&key, LockMode::Exclusive, WaitPolicy::Block, &String::new)?;
        let holder = self.holder();
        let xid = self.cur_xid();
        if holder != self.id {
            self.db.locks.hold_xact_lock(holder, self.id, self.lock_proc(), xid);
            if !self.xact_locks.contains(&holder) {
                self.xact_locks.push(holder);
            }
        }
        self.table_used = true;
        Ok((key, locks::KeyHolder { holder, xid, token, row: Some(row), stored: None, row_key: Some(row_key.to_vec()) }))
    }

    /// `exclusion_entries`; while the guard lives, those made after them stay known to `hold_exclusion_entry_after` when they
    /// end. (Not to be held while waiting: what others enter meanwhile would pile up.)
    pub fn watch_exclusion(&self, con: u32) -> (WatchedEntries, Vec<(Vec<u8>, locks::KeyHolder)>) {
        let (seen, entries) = self.db.locks.watch_excl(con, self.id);
        (WatchedEntries { db: self.db.clone(), con, seen }, entries)
    }

    /// The speculative insertion that put row `row_key`'s entry into exclusion constraint
    /// `con` is complete.
    pub fn settle_exclusion_entry(&self, con: u32, row_key: &[u8]) {
        self.db.locks.settle_excl_entry(con, &locks::excl_entry_key(con, row_key));
    }

    /// The entries of exclusion constraint `con` other transactions are writing: (row key,
    /// writer).
    pub fn exclusion_entries(&self, con: u32) -> Vec<(Vec<u8>, locks::KeyHolder)> {
        self.db.locks.excl_entries(con, self.id).1
    }

    /// Wait for the writer of an in-progress index entry: its speculative insertion to
    /// finish (SpeculativeInsertionWait) or its (sub)transaction to end (XactLockTableWait,
    /// whose failure carries `xact_ctx`'s CONTEXT line).
    pub fn wait_for_key_holder(&mut self, kh: &locks::KeyHolder, xact_ctx: Option<String>) -> Result<()> {
        match kh.token {
            Some(token) => self.wait_for_lock(&locks::spectoken_key(kh.xid, token)),
            None => self.wait_for_lock(&locks::xact_key(kh.holder)).map_err(|e| e.inner_context(xact_ctx)),
        }
    }

    /// Wait for (sub)transaction `holder` (by its lock id) to end (XactLockTableWait).
    pub fn wait_for_xact(&mut self, holder: u64) -> Result<()> {
        self.wait_for_lock(&locks::xact_key(holder))
    }

    fn wait_for_lock(&mut self, k: &[u8]) -> Result<()> {
        let proc = self.lock_proc();
        self.db
            .locks
            .acquire(k, self.id, proc, LockMode::Share, &self.waits(WaitPolicy::Block), &String::new)?;
        self.db.locks.release(k, self.id, LockMode::Share);
        // (What the transaction waited for may have committed DDL.)
        self.accept_catalog()
    }

    /// The running statement reads the database's catalog as it is now, after a lock or a
    /// wait (AcceptInvalidationMessages): `catalog`'s `read_catalog`, or its own (`follow`).
    pub fn accept_catalog(&mut self) -> Result<()> {
        if self.catalog.is_some() {
            self.follow()?;
            self.locked_at = self.catalog_version();
            return Ok(());
        }
        if let Some(rc) = &self.read_catalog {
            // (Unchanged, as it mostly is: no new reference to it.)
            match self.db.with_catalog(|now| (!Arc::ptr_eq(rc, now)).then(|| now.clone())) {
                Some(now) => {
                    self.locked_at = now.version;
                    self.read_catalog = Some(now);
                }
                None => self.locked_at = rc.version,
            }
        }
        Ok(())
    }

    /// The version of the catalog as the transaction was last granted a lock.
    #[inline]
    pub fn locked_at(&self) -> u64 {
        self.locked_at
    }

    /// Begin a speculative insertion (SpeculativeInsertionLockAcquire): its token, whose lock
    /// is held until `end_speculative`.
    pub fn begin_speculative(&mut self) -> Result<u32> {
        self.spec_token = self.spec_token.wrapping_add(1).max(1);
        let token = self.spec_token;
        let xid = self.cur_xid(); // (the (sub)transaction's, as entries record it)
        self.lock(&locks::spectoken_key(xid, token), LockMode::Exclusive, WaitPolicy::Block, &String::new)?;
        Ok(token)
    }

    /// SpeculativeInsertionLockRelease.
    pub fn end_speculative(&mut self, token: u32) {
        let xid = self.cur_xid();
        self.unlock(&locks::spectoken_key(xid, token), LockMode::Exclusive);
    }

    /// Row `key` (locked by this transaction) is being updated or deleted by it.
    pub fn row_modified(&mut self, key: &[u8]) {
        let holder = self.holder();
        self.table_used = true;
        self.db.locks.mark_row_modified(key, self.id, holder);
    }

    /// `row_modified` of each of `keys`, in one trip to the lock manager.
    pub fn rows_modified<'k>(&mut self, keys: impl IntoIterator<Item = &'k [u8]>) {
        let holder = self.holder();
        self.table_used = true;
        self.db.locks.mark_rows_modified(keys, self.id, holder);
    }

    /// `rows_modified`, each key with its place in the compact set when `lock_rows_compact`
    /// locked it (`LockManager::mark_rows_modified_compact`).
    pub(crate) fn rows_modified_compact<'k>(&mut self, keys: impl IntoIterator<Item = (&'k [u8], Option<bulklocks::Placed>)>) {
        let holder = self.holder();
        self.table_used = true;
        self.db.locks.mark_rows_modified_compact(keys, self.id, holder);
    }

    /// A bulk statement is about to lock `rows` more: room for what its compact set would take at once (`lastnet::ask`).
    pub(crate) fn room_for_row_locks(&self, rows: usize) -> Result<()> {
        match self.row_locks.len() < bulklocks::compact_after() {
            true => Ok(()),
            false => crate::lastnet::ask(self.db.locks.compact_rows_grow_by(self.id, rows)),
        }
    }

    /// `lock_row` of a bulk statement's next rows `keys` of a table, in their order, in one
    /// trip to the lock manager where nothing can conflict: past the transaction's first row
    /// locks, those its compact set takes at once (`LockManager::lock_rows_compact`). Returns
    /// how many it locked (their places pushed to `placed`): the row after them is for
    /// `lock_row`, which may wait.
    pub(crate) fn lock_rows_compact<'k>(&mut self, keys: impl IntoIterator<Item = &'k [u8]>, mode: RowLockMode, placed: &mut Vec<bulklocks::Placed>) -> usize {
        if self.row_locks.len() < bulklocks::compact_after() {
            return 0;
        }
        let holder = self.holder();
        self.table_used = true;
        let n = self.db.locks.lock_rows_compact(keys, holder, self.id, self.lock_proc(), mode, placed);
        if n > 0 && !self.xact_locks.contains(&holder) {
            self.xact_locks.push(holder);
        }
        n
    }

    /// The (sub)transaction (lock id) of another backend updating or deleting row `key`.
    pub fn row_modifier(&self, key: &[u8]) -> Option<u64> {
        self.db.locks.row_modifier(key, self.lock_proc())
    }

    /// The in-progress entry another backend holds unique key lock `key` for.
    pub fn unique_key_holder(&self, key: &[u8]) -> Option<locks::KeyHolder> {
        self.db.locks.key_holder(key, self.lock_proc())
    }

    /// Lock relation `rel` in `mode` (LockRelationOid) until the transaction ends.
    pub fn lock_relation(&mut self, rel: u32, mode: LockMode, policy: WaitPolicy, name: &dyn Fn() -> String) -> Result<bool> {
        let key = locks::relation_key_bytes(self.db.oid, rel);
        let what = || format!("relation \"{}\"", name());
        // (A statement with no snapshot of its own (LOCK, ALTER TABLE, ...) that waits for
        // the lock holds the catalog snapshot its name's lookup took, as 18.6's backend does
        // (MyProc->xmin while LockRelationOid sleeps): a concurrent index build's
        // WaitForOlderSnapshots waits for it, a deadlock where the build's session holds the
        // lock waited for. Only once it is found taken; a plain VACUUM's isn't waited for
        // (`Xids::set_safe_ic`).)
        let got = if self.xmin.is_none() && matches!(policy, WaitPolicy::Block) {
            match self.lock(&key, mode, WaitPolicy::SkipLocked, &what)? {
                true => true,
                false => {
                    // (Not when the transaction holds a lock on it already: it resolved the name
                    // earlier, and 18.6's lookup then hits the backend's cache, takes no catalog
                    // snapshot, and the build doesn't wait for it: `BEGIN; SELECT ... FROM t; LOCK
                    // t` waits behind the build where `BEGIN; LOCK t` deadlocks.)
                    let _catalog = (!self.holds_lock(&key))
                        .then(|| self.db.with_xids(|x| x.register_snapshot_in(self.xmin_slot.as_ref(), Some(self.id))));
                    // (The virtual transaction id's lock, which that wait sleeps on: 18.6's
                    // backend has it from its transaction's start.)
                    self.hold_own_xact_lock();
                    self.lock(&key, mode, policy, &what)?
                }
            }
        } else {
            self.lock(&key, mode, policy, &what)?
        };
        // A lock writers' RowExclusiveLock conflicts with (SHARE and up: CREATE INDEX, ALTER
        // TABLE, CLUSTER, ...) waited for the transactions writing the table to end. What they
        // committed meanwhile is the command's to read, as PostgreSQL's index build (SnapshotAny)
        // and table rewrite (GetLatestSnapshot) read it, not the statement's older snapshot:
        // an index built from that missed their rows, a rewrite dropped them.
        // (A DDL statement reads what committed while it waited for any lock: ANALYZE's and
        // VACUUM's SHARE UPDATE EXCLUSIVE too, `begin_latest_reads`.)
        if got {
            crate::exec::sizing::in_nobodys_hand(rel, &self.db, || {
                self.check_cancel()?;
                crate::exec::timed_out(self.deadline)
            })?;
        }
        if got && mode >= self.refresh_from {
            self.refresh_after_lock(mode);
        }
        Ok(got)
    }

    /// Whether it holds relations `rels` locked, in those modes or stronger ones.
    pub fn holds_relations(&self, rels: &[(u32, LockMode)]) -> bool {
        rels.iter().all(|(rel, mode)| {
            let key = locks::relation_key_bytes(self.db.oid, *rel);
            self.holds_lock_mode(&key, *mode) || LockMode::ALL.iter().any(|m| m > mode && self.holds_lock_mode(&key, *m))
        })
    }

    /// The lock id of the running (sub)transaction (whose transaction lock its row locks
    /// are waited for through).
    fn holder(&self) -> u64 {
        self.savepoints.last().map_or(self.id, |sp| sp.lock_id)
    }

    /// Lock row `key` of relation `rel` in `mode` (heap_lock_tuple's wait for conflicting
    /// lockers); `what` names the relation, `xact_ctx` is the CONTEXT line of a failed wait
    /// for a holder's transaction. Ok(false) only for SKIP LOCKED.
    pub fn lock_row(
        &mut self,
        rel: u32,
        key: &[u8],
        mode: RowLockMode,
        policy: WaitPolicy,
        what: &dyn Fn() -> String,
        xact_ctx: &dyn Fn() -> Option<String>,
    ) -> Result<bool> {
        let holder = self.holder();
        let xid = self.cur_xid();
        let db = self.db.oid;
        let tuple = || locks::tuple_key(db, rel, key);
        // Past a few thousand row locks the next ones may go compact (`bulklocks`): released
        // with the (sub)transaction, not listed here.
        let mut compacted = false;
        let compact = (self.row_locks.len() >= bulklocks::compact_after()).then_some(&mut compacted);
        self.table_used = true;
        let got = self.db.locks.lock_row(
            key,
            &tuple,
            holder,
            self.id,
            self.lock_proc(),
            xid,
            mode,
            &self.waits(policy),
            what,
            compact,
            xact_ctx,
        )?;
        if got {
            if !self.xact_locks.contains(&holder) {
                self.xact_locks.push(holder);
            }
            if !compacted {
                self.row_locks.push((key.to_vec(), self.savepoints.len()));
            } else {
                // (From time to time: one at a time each would ask.)
                const ROWS: usize = 4096;
                self.compact_rows += 1;
                if self.compact_rows.is_multiple_of(ROWS) {
                    self.room_for_row_locks(ROWS + 1)?;
                }
            }
        }
        // (A row lock may have waited for a transaction that committed DDL: a catalog row's
        // updater.)
        self.accept_catalog()?;
        Ok(got)
    }

    /// The strongest row lock this transaction holds on `key`.
    pub fn row_lock_held(&self, key: &[u8]) -> Option<RowLockMode> {
        self.db.locks.row_held(key, self.id)
    }

    /// Whether `key`'s latest change (committed at `ts`) moved it to another partition.
    pub fn moved_at(&self, key: &[u8], ts: u64) -> bool {
        self.db.moved.lock().get(key) == Some(&ts)
    }

    /// Whether `key` changed after our snapshot (a concurrent committed write).
    pub fn changed_since_snapshot(&self, key: &[u8]) -> Result<bool> {
        // (Nothing committed since the snapshot: no row can have changed.)
        if self.db.store.last_assigned_ts() <= self.snapshot_ts {
            return Ok(false);
        }
        // (Our own row: changed since only when a CLUSTER's copy kept it for our snapshot,
        // `RewriteView`.)
        if self.buf_get(key)?.is_some() {
            return Ok(self.ddl_reads.is_some() && self.rewrite_gone(key).is_some());
        }
        self.db.store.changed_after(key, self.snapshot_ts)
    }

    /// Whether its own DDL changed the catalog it sees.
    pub fn has_own_catalog(&self) -> bool {
        self.catalog.is_some()
    }

    /// The open savepoints (subtransactions).
    pub fn savepoint_depth(&self) -> usize {
        self.savepoints.len()
    }

    /// Whether a savepoint (subtransaction) is open.
    pub fn in_savepoint(&self) -> bool {
        !self.savepoints.is_empty()
    }

    pub fn savepoint(&mut self, name: &str) {
        self.savepoints.push(Savepoint {
            name: name.to_string(),
            journal_len: self.position(),
            catalog: self.catalog.clone().zip(self.catalog_base_cat.clone()),
            lock_journal_len: self.lock_journal.len(),
            lock_id: self.db.next_txn.fetch_add(1, Ordering::Relaxed),
            lock_ids: Vec::new(),
            deferred: DeferredMark::new(&self.deferred),
            deferred_triggers: DeferredMark::new(&self.deferred_triggers),
            notifies_len: self.notifies.len(),
            modes: (self.constraint_modes.clone(), self.all_deferred),
            xid: 0,
            committed: Vec::new(),
            seq_undo_len: self.seq_new.get_mut().as_ref().map_or(0, |n| n.undo.len()),
            est_undo_len: self.est_undo.len(),
            seq_drops_len: self.seq_drops.len(),
            log_seq: self.log.as_ref().map_or(0, |l| l.seq),
        });
    }

    /// The savepoint `name`, else RollbackToSavepoint's or ReleaseSavepoint's error
    /// (`at`: the routine and its line).
    fn find_savepoint(&self, name: &str, at: (&'static str, u32)) -> Result<usize> {
        self.savepoints.iter().rposition(|s| s.name == name).ok_or_else(|| {
            err!(INVALID_SAVEPOINT_SPECIFICATION, "savepoint \"{name}\" does not exist").routine_at(at.0, at.1)
        })
    }

    /// ROLLBACK TO SAVEPOINT: undo writes after it; the savepoint stays.
    pub fn rollback_to(&mut self, name: &str) -> Result<()> {
        // (The subtransaction's abort rebuilds this session's relcache entries its DDL changed;
        // the transaction's own stay listed, as PostgreSQL keeps a subtransaction's from before
        // the savepoint.)
        for &t in &self.relcache {
            crate::exec::sizing::forget_own_target(t, &self.db);
        }
        self.derived.clear();
        // (A rewrite starts with no savepoint open: one from before it isn't here.)
        self.rewrite = None;
        // (What a load measured may be rolled back.)
        self.loads.clear();
        let i = self.find_savepoint(name, ("RollbackToSavepoint", 4593))?;
        // The change records written since stay, as the aborted subtransactions' (read
        // before the writes are undone, written again after).
        let aborted_log = match &self.log {
            Some(_) => {
                let xids: Vec<u64> = self.savepoints[i..]
                    .iter()
                    .rev()
                    .flat_map(|sp| sp.committed.iter().copied().chain([sp.xid]))
                    .filter(|&x| x != 0)
                    .collect();
                Some(crate::repl::log::rolled_back_to(self, self.savepoints[i].log_seq, xids)?)
            }
            None => None,
        };
        let target = self.savepoints[i].journal_len;
        if target < self.journal_base {
            // Back past a spill: the runs lose what was written after the savepoint (first,
            // so an error leaves everything as it was), the buffer all of it.
            if let Some(r) = &mut self.runs {
                r.truncate(target as u64)?;
            }
            self.writes = BTreeMap::new();
            self.journal = Vec::new();
            self.journal_base = target;
            self.buf_bytes = 0;
        }
        let sp = &mut self.savepoints[i];
        let catalog = sp.catalog.clone();
        let journal_len = sp.lock_journal_len;
        sp.deferred.restore(&mut self.deferred);
        sp.deferred_triggers.restore(&mut self.deferred_triggers);
        self.notifies.truncate(sp.notifies_len);
        (self.constraint_modes, self.all_deferred) = sp.modes.clone();
        self.seq_drops.truncate(sp.seq_drops_len);
        let seq_undo_len = sp.seq_undo_len;
        if let Some(new) = self.seq_new.get_mut() {
            while new.undo.len() > seq_undo_len {
                let (oid, before) = new.undo.pop().unwrap();
                match before {
                    Some(st) => new.files.insert(oid, st),
                    None => new.files.remove(&oid),
                };
            }
        }
        self.rollbacks += 1;
        while self.position() > target {
            let (k, prev) = self.journal.pop().unwrap();
            self.buf_bytes = self.buf_bytes.saturating_sub(2 * k.len() + 120);
            match prev {
                Some(e) => {
                    self.writes.insert(WKey(k), e);
                }
                None => {
                    self.writes.remove(WK::of(&k));
                }
            }
        }
        if self.rdels.iter().any(|r| r.ts > target as u64) {
            self.rdels.retain(|r| r.ts <= target as u64);
            if let Some(r) = &mut self.runs {
                r.set_rdels(&self.rdels);
            }
        }
        // (With the catalog it was made from, which moved on since.)
        self.catalog_base = catalog.as_ref().map(|c| c.1.version);
        (self.catalog, self.catalog_base_cat) = catalog.unzip();
        self.undo_own_versions(self.catalog.as_ref().map(|c| c.version));
        // (Its versions are older ones again.)
        self.locked_at = self.locked_at.min(self.catalog_version());
        // Locks taken after the savepoint are released, as Postgres does for subtransactions:
        // what DDL read under them goes too (`DdlReads`).
        // The subtransaction and those under it abort; the savepoint starts a new one. (The ids
        // first: `end_aborted_ids`.)
        let aborted: Vec<u64> = self.savepoints[i..]
            .iter_mut()
            .flat_map(|sp| std::mem::take(&mut sp.committed).into_iter().chain([sp.xid]))
            .filter(|&x| x != 0)
            .collect();
        if !aborted.is_empty() {
            self.db.xids().finish_all(aborted.iter().copied(), false);
        }
        self.rollback_rewrites(i + 1, self.savepoints[i].est_undo_len);
        self.release_locks_above(i, journal_len);
        if let Some(d) = &mut self.ddl_reads {
            d.adopted.retain(|a| a.3 <= i);
            d.stale.retain(|a| a.2 <= i);
            d.fresh.retain(|a| a.1 <= i);
            d.views.retain(|v| v.depth <= i);
            for v in &mut d.views {
                if v.applied.is_some_and(|a| a > i) {
                    v.applied = None;
                }
            }
        }
        // The aborted subtransactions' statistics counts (levels i+2 and deeper).
        for nest in (i + 2..=self.savepoints.len() + 1).rev() {
            self.pgstat.end_subxact(nest, false);
        }
        self.subxid_cache.retain(|x| !aborted.contains(x));
        self.report_subxacts();
        self.savepoints[i].xid = 0;
        self.savepoints[i].lock_id = self.db.next_txn.fetch_add(1, Ordering::Relaxed);
        self.savepoints[i].lock_ids.clear();
        self.savepoints.truncate(i + 1);
        // Large-object descriptors opened in the rolled back subtransaction close.
        for d in &mut self.lo_descs {
            if d.as_ref().is_some_and(|d| d.subid > i) {
                *d = None;
            }
        }
        if let Some(kept) = aborted_log {
            crate::repl::log::keep_aborted(self, kept)?;
        }
        // What others changed meanwhile isn't undone with it: an exception handler's statements
        // go on with it. (An error is the next statement's.)
        let _ = self.accept_catalog();
        Ok(())
    }

    pub fn release_savepoint(&mut self, name: &str) -> Result<()> {
        let i = self.find_savepoint(name, ("ReleaseSavepoint", 4482))?;
        for nest in (i + 2..=self.savepoints.len() + 1).rev() {
            self.pgstat.end_subxact(nest, true);
        }
        // The released subtransactions' ids become their parent's to end with.
        let ended: Vec<u64> = self.savepoints[i..]
            .iter_mut()
            .flat_map(|sp| std::mem::take(&mut sp.committed).into_iter().chain([sp.xid]))
            .filter(|&x| x != 0)
            .collect();
        match i.checked_sub(1) {
            Some(p) => self.savepoints[p].committed.extend(ended),
            None => self.sub_committed.extend(ended),
        }
        // Their locks become the parent's: a later abort of it releases them.
        let ids: Vec<u64> = self.savepoints[i..]
            .iter()
            .flat_map(|sp| sp.lock_ids.iter().copied().chain([sp.lock_id]))
            .collect();
        if let Some(p) = i.checked_sub(1) {
            self.savepoints[p].lock_ids.extend(ids);
        }
        for d in self.locks_held.values_mut() {
            *d = (*d).min(i);
        }
        self.shared_holds.iter_mut().for_each(|h| h.depth = h.depth.min(i));
        for (_, d) in &mut self.row_locks {
            *d = (*d).min(i);
        }
        self.savepoints.truncate(i);
        for d in self.lo_descs.iter_mut().flatten() {
            d.subid = d.subid.min(i);
        }
        for changes in self.new_storage.values_mut() {
            let depths = &mut changes.depths;
            if depths.last().is_some_and(|&d| d > i) {
                depths.retain(|d| *d < i);
                depths.push(i);
            }
        }
        self.rekeyed.iter_mut().for_each(|r| r.1 = r.1.min(i));
        self.layouts.iter_mut().for_each(|r| r.1 = r.1.min(i));
        if let Some(d) = &mut self.ddl_reads {
            d.adopted.iter_mut().for_each(|a| a.3 = a.3.min(i));
            d.stale.iter_mut().for_each(|a| a.2 = a.2.min(i));
            d.fresh.iter_mut().for_each(|a| a.1 = a.1.min(i));
            for v in &mut d.views {
                v.depth = v.depth.min(i);
                v.applied = v.applied.map(|a| a.min(i));
            }
        }
        Ok(())
    }

    /// Relation `rel` got new storage (a new relfilenode) in the current subtransaction.
    pub fn mark_new_storage(&mut self, rel: u32) {
        let depth = self.savepoints.len();
        let changes = self.new_storage.entry(rel).or_default();
        if changes.depths.last() != Some(&depth) {
            changes.depths.push(depth);
        }
        changes.newest_valid = true;
    }

    /// Table `rel`'s rows are stored anew (a rewrite, CLUSTER, VACUUM FULL): who has read some of
    /// it, or entries of its indexes, has read all of it from now on.
    pub fn ssi_rewritten(&self, rel: u32) {
        let cat = self.catalog();
        let indexes = cat.tables.get(&rel).into_iter().flat_map(|t| t.indexes.iter().chain(&t.pkey_index));
        self.db.ssi.whole_table(rel, &indexes.copied().chain([rel]).collect::<Vec<_>>());
    }

    /// CheckTableForSerializableConflictIn: table `rel` is emptied or dropped.
    pub fn ssi_write_table(&self, rel: u32) -> Result<()> {
        if self.sxact { self.db.ssi.write_table(self.id, rel) } else { Ok(()) }
    }

    /// Relation `rel`'s rows are stored under new keys in the current subtransaction, and its
    /// models follow (`rekeyed`).
    pub fn mark_rekeyed(&mut self, rel: u32) {
        self.ssi_rewritten(rel);
        self.rekeyed.push((rel, self.savepoints.len()));
    }

    /// Table `rel`'s models are `old` again if this transaction or its current subtransaction aborts before `rewritten`.
    pub fn rewriting(&mut self, rel: u32, old: crate::exec::sizing::Detached) {
        self.layouts.push((rel, self.savepoints.len(), old));
    }

    /// The ALTER's rows and indexes are all there.
    pub fn rewritten(&mut self) {
        self.layouts.clear();
    }

    /// Whether `rel` was created, or given new storage, in the current subtransaction
    /// (rd_createSubid / rd_newRelfilelocatorSubid), so TRUNCATE can empty it in place.
    pub fn storage_new_here(&self, rel: u32) -> bool {
        if self.new_storage.get(&rel).is_some_and(|s| s.newest_valid && s.depths.last() == Some(&self.savepoints.len())) {
            return true;
        }
        let has = |c: &Catalog| c.tables.contains_key(&rel) || c.views.contains_key(&rel);
        // (One another session made since the savepoint is in the committed catalog alone.)
        let before = self.savepoints.last().and_then(|sp| sp.catalog.as_ref());
        !before.is_some_and(|c| has(&c.0)) && !has(&self.db.catalog())
    }

    /// Whether `rel` was created, or given new storage, anywhere in this transaction
    /// (rd_createSubid or rd_firstRelfilelocatorSubid is set).
    pub fn storage_new_in_txn(&self, rel: u32) -> bool {
        if self.new_storage.contains_key(&rel) {
            return true;
        }
        let base = self.db.catalog();
        !base.tables.contains_key(&rel) && !base.views.contains_key(&rel)
    }

    /// Nesting depth of the current subtransaction (0: none).
    pub fn subtxn_depth(&self) -> usize {
        self.savepoints.len()
    }

    /// The newest committed version's timestamp of `key` (ignoring our own writes).
    pub fn latest_commit_ts(&self, key: &[u8]) -> Result<Option<u64>> {
        self.db.store.latest_version_ts(key)
    }

    /// Remove the `due` deferred constraint checks to run them. `undoable`: a ROLLBACK TO an
    /// open savepoint may follow and must find them pending again (SET CONSTRAINTS); not at
    /// COMMIT or PREPARE, where an error ends the transaction.
    pub(crate) fn take_deferred_checks(&mut self, due: impl Fn(&DeferredFk) -> bool, undoable: bool) -> Vec<DeferredFk> {
        let marks = self.savepoints.iter_mut().rev().map(|sp| &mut sp.deferred);
        DeferredMark::take_due(&mut self.deferred, marks, due, undoable)
    }

    /// `take_deferred_checks`, for the deferred constraint trigger events.
    pub(crate) fn take_deferred_triggers(&mut self, due: impl Fn(&DeferredTrigger) -> bool, undoable: bool) -> Vec<DeferredTrigger> {
        let marks = self.savepoints.iter_mut().rev().map(|sp| &mut sp.deferred_triggers);
        DeferredMark::take_due(&mut self.deferred_triggers, marks, due, undoable)
    }

    /// Is a constraint with this (DEFERRABLE, INITIALLY DEFERRED) currently deferred?
    pub fn is_deferred(&self, constraint: u32, deferral: (bool, bool)) -> bool {
        deferral.0
            && self
                .constraint_modes
                .get(&constraint)
                .copied()
                .or(self.all_deferred)
                .unwrap_or(deferral.1)
    }

    pub(crate) fn commit_in(&mut self) -> Result<u64> {
        // (A statement's deferred index entry deletes go in at its end at the latest.)
        self.flush_entry_deletes()?;
        // (Its MultiXact state records go in with its writes.)
        if let Some(state) = self.mx.as_mut().map(|m| std::mem::take(&mut m.state)) {
            for (k, v) in state {
                self.record(k, v, false);
            }
        }
        self.close_sink()?;
        if self.sxact
            && !self.prepared
            && let Err(e) = self.db.ssi.pre_commit(self.id)
        {
            self.ssi_finish(false, 0);
            return Err(e);
        }
        crate::storage::refuse_at("start")?;
        // (The undo log is done with: freed before the commit copies anything.)
        drop(std::mem::take(&mut self.journal));
        // A transaction that wrote nothing (a read-only one): what the path below does with
        // no writes, no catalog and no id, without its closures' references to the database.
        if self.writes.is_empty()
            && self.runs.is_none()
            && self.catalog.is_none()
            && self.xid == 0
            && !self.sxact
            && !self.prepared
            && self.loads.is_empty()
            && self.moved_out.is_empty()
            && self.seq_logged.get() == 0
        {
            let ts = self.db.store.visible_ts();
            self.finish_xid(true);
            self.release_locks();
            self.ssi_finish(true, ts);
            return Ok(ts);
        }
        let mut writes: Vec<(Vec<u8>, Option<Bytes>)> = Vec::new();
        let mut new_catalog = false;
        // A transaction that spilled streams its writes into the commit (`Store::
        // commit_sorted`: the buffer's over the runs'); `writes` then gets the catalog's only.
        let mut spilled: Option<(usize, SpilledWrites)> = None;
        // Runs of fresh writes alone go into the store as they are, as files of the commit
        // (`Store::commit_sorted`), instead of being merged into it.
        let mut linked = Vec::new();
        let mut linked_tables: Vec<u32> = Vec::new();
        // (A statement's rewrite of its table, `storage::rewrite`, with the linked runs that
        // hold its deletions; dropped here when the commit holds anything else of the table.)
        let mut rewrite = None;
        let prepared = self.rewrite.take();
        match self.runs.take() {
            None => {
                writes.reserve(self.writes.len());
                for (k, e) in std::mem::take(&mut self.writes).into_iter().rev() {
                    if k.0.as_slice() == CATALOG_KEY {
                        new_catalog = true;
                    } else {
                        writes.push((k.0, e.v));
                    }
                }
            }
            Some(mut runs) => {
                new_catalog = self.writes.contains_key(WK::of(CATALOG_KEY))
                    || match runs.get(CATALOG_KEY, LATEST) {
                        Ok(w) => w.is_some(),
                        Err(e) => {
                            self.refused();
                            return Err(e);
                        }
                    };
                if let Err(e) = crate::storage::refuse_at("runs").and_then(|()| self.link_fresh_buffer(&mut runs)) {
                    self.refused();
                    return Err(e);
                }
                let writes = &self.writes;
                (linked, linked_tables) = runs.take_linkable(|a, b| {
                    writes.range::<WK, _>((Bound::Included(WK::of(b)), Bound::Included(WK::of(a)))).next().is_some()
                });
                rewrite = prepared.and_then(|p| Self::rewrite_runs(&p, &self.writes, &runs, &linked).map(|at| (p, at)));
                let keys = self.writes.len() + runs.entries();
                spilled = Some((keys, spilled_writes(std::mem::take(&mut self.writes), runs)));
            }
        }
        if let Some(c) = self.catalog.as_deref().filter(|_| new_catalog) {
            crate::exec::sizing::kept::catalog_changes(&self.db, c);
        }
        let catalog = RefCell::new(self.catalog.take());
        let base = self.catalog_base;
        let base_cat = self.catalog_base_cat.take();
        let start = self.start_ts;
        // (Tables it rewrote from their newest rows: their keys' check starts then,
        // `adopt_latest`; and the indexes older snapshots can't use, `IndexSince`.)
        let ddl_reads = self.ddl_reads.take();
        let adopted: Vec<(Vec<u8>, Vec<u8>, u64)> = ddl_reads
            .as_ref()
            .map(|d| d.adopted.iter().map(|(s, e, t, _)| (s.clone(), e.clone(), *t)).collect())
            .unwrap_or_default();
        let since = |k: &[u8]| -> u64 {
            adopted
                .iter()
                .find(|(s, e, _)| s.as_slice() <= k && k < e.as_slice())
                .map_or(start, |&(_, _, t)| t.max(start))
        };
        let fresh: Vec<u32> = ddl_reads.as_ref().map(|d| d.fresh.iter().map(|&(o, _)| o).collect()).unwrap_or_default();
        let horizon = if fresh.is_empty() { 0 } else { self.db.store.gc_horizon() };
        // (A prepared transaction checked its writes when it prepared; its row locks kept
        // them since.)
        let strict = self.isolation.txn_snapshot() && !self.prepared;
        let keys: Vec<Vec<u8>> = if strict {
            // (Range deletion markers aren't data: the store retires them on its own.)
            writes
                .iter()
                .filter(|(k, _)| !crate::storage::rdel::is_marker(k))
                .map(|(k, _)| k.clone())
                .collect()
        } else {
            Vec::new()
        };
        // (After `keys`: a sequence's record conflicts with no snapshot.)
        writes.extend(self.seq_records());
        let pending = catalog.borrow().clone();
        if new_catalog && let Some(c) = &pending {
            // The records of what changed since the catalog the DDL started from (the one
            // published now, unless other DDL committed since: `check` then writes the
            // merged catalog's over the current one instead).
            match crate::storage::refuse_at("catalog").and_then(|()| self.catalog_writes(c)) {
                Ok(w) => writes.extend(w),
                Err(e) => {
                    self.refused();
                    return Err(e);
                }
            }
        }
        // (The database by reference: a clone's count is written by every session.)
        let db = &self.db;
        // The change stream's commit record (`repl::log`): a placeholder until `check`
        // seals it under the commit lock.
        let xid = self.xid;
        // (A transaction that logged no change and changed no catalog decodes to nothing,
        // as one PostgreSQL's reorder buffer never heard of: no commit record.)
        let log = if xid != 0 { self.log.take().filter(|l| l.seq > 0 || new_catalog) } else { None };
        let repl = if log.is_some() { self.db.repl() } else { None };
        let sealed = std::cell::Cell::new(None);
        // (Decoders read a commit once it is visible: one they decode waits for its fsync, as
        // PostgreSQL's walsenders send only flushed WAL.)
        let decoded = repl.is_some();
        let placeholder = if repl.is_some() { crate::repl::log::placeholder_key() } else { Vec::new() };
        if repl.is_some() {
            writes.push((placeholder.clone(), None));
        }
        let patched = self.patched.take();
        let est_undo = &self.est_undo;
        let told = std::cell::Cell::new(false);
        let publish = self.publish;
        let sxact = self.sxact.then_some(self.id);
        let check = |store: &Store, writes: &mut Vec<(Vec<u8>, Option<Bytes>)>| -> Result<()> {
            crate::storage::refuse_at("check")?;
            // Other DDL committed since this transaction's began: its catalog changes are
            // carried onto the current catalog (the commit lock is held, so it stays current).
            if let Some(base) = base
                && db.latest_catalog().version != base
            {
                let cur = db.latest_catalog();
                let (Some(b), Some(mine)) = (base_cat.as_deref(), catalog.borrow().clone()) else {
                    return Err(Error::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent schema change",
                    ));
                };
                let mut merged = catmerge::merge(b, &mine, &cur)?;
                merged.version = cur.version;
                merged.bump_from(&cur);
                merged.freeze();
                if new_catalog {
                    writes.retain(|w| !persist::is_catalog_key(&w.0));
                    writes.extend(persist::writes(&cur, &merged)?);
                }
                *catalog.borrow_mut() = Some(Arc::new(merged));
            }
            // (Before the next commit, which holds this one's changes whatever it is, can publish them:
            // `replace_catalog`. As it was published itself, a shared-catalog update after it could
            // be first, and passed for the only change there had been.)
            if !publish && let Some(c) = catalog.borrow().as_deref() {
                db.last_local.fetch_max(c.version, Ordering::AcqRel);
            }
            if let Some((since, entries)) = &patched {
                let mut newer = std::collections::HashSet::new();
                for k in entries {
                    if store.changed_after(k, *since)? {
                        newer.insert(k);
                    }
                }
                writes.retain(|w| !newer.contains(&w.0));
            }
            if strict {
                for k in &keys {
                    if db.overtaken(store, k, since(k))? {
                        return Err(Error::new(
                            code::SERIALIZATION_FAILURE,
                            "could not serialize access due to concurrent update",
                        ));
                    }
                }
            }
            if let (Some(l), Some(r)) = (&log, &repl) {
                let (rec, lsn) = crate::repl::log::seal(&db.log, &r.wal, crate::repl::log::commit_marker(xid, l), l.bytes);
                sealed.set(Some(lsn));
                match writes.iter_mut().rev().find(|w| w.0 == placeholder) {
                    Some(w) => *w = rec,
                    None => writes.push(rec),
                }
            }
            // (Under the commit lock, before the writes are visible: `watch`. Range
            // deletions and linked runs change rows the writes don't list.)
            told.set(true);
            db.watch.committing(writes, store.assigned_ts() + 1);
            for (k, _) in writes.iter().filter(|w| crate::storage::rdel::is_marker(&w.0)) {
                db.watch.committing_table(TxnState::marker_table(k));
            }
            for &t in &linked_tables {
                db.watch.committing_table(t);
            }
            // (Estimates of tables too big to model that changed: durable with it, in commit
            // order, `sizing::estkeep`.)
            if !est_undo.is_empty() && let Some(cat) = catalog.borrow().as_deref() {
                crate::exec::sizing::estkeep::take_rewrites(db, cat, est_undo, writes);
            }
            crate::exec::sizing::estkeep::take(db, catalog.borrow().as_deref(), writes);
            if let Some(id) = sxact {
                db.ssi.committing(id, store.assigned_ts() + 1);
            }
            crate::storage::refuse_at("checked")
        };
        let db2 = &self.db;
        // A new catalog is published under the commit lock, with the data (`check` may have
        // merged it onto the current one).
        let index_since = &self.db.index_since;
        let publish_catalog = |ts| {
            if !fresh.is_empty() {
                index_since.committed(&fresh, ts, horizon);
            }
            if let Some(c) = catalog.borrow_mut().take() {
                if !publish {
                    crate::engine::hold_at(|| format!("publish a catalog of {}", db2.name));
                }
                db2.publish_catalog(ts, c);
            }
        };
        let result = if let Some((keys, mut stream)) = spilled {
            // (A snapshot transaction's conflict check, key by key as they are written.)
            let store_watch = &self.db.watch;
            let each = |store: &Store, k: &[u8]| -> Result<()> {
                if strict && !crate::storage::rdel::is_marker(k) && db.overtaken(store, k, since(k))? {
                    return Err(Error::new(
                        code::SERIALIZATION_FAILURE,
                        "could not serialize access due to concurrent update",
                    ));
                }
                // (Too many to log: the structures over its tables are dropped, `watch`.)
                store_watch.committing_unlogged(k);
                if crate::storage::rdel::is_marker(k) {
                    store_watch.committing_table(TxnState::marker_table(k));
                }
                Ok(())
            };
            let mut catalog_records = std::mem::take(&mut writes);
            self.db.store.commit_rewriting(
                keys,
                &mut stream,
                |s, extra| {
                    *extra = std::mem::take(&mut catalog_records);
                    check(s, extra)
                },
                &each,
                publish_catalog,
                linked,
                rewrite,
            )
        } else if writes.is_empty() {
            Ok(self.db.store.visible_ts())
        } else if catalog.borrow().is_some() {
            // (Group-committed: the next DDL commit merges onto this one's catalog, which is
            // published once its fsync is done.)
            let db3 = &self.db;
            let appended = |ts| {
                if let Some(c) = catalog.borrow().clone() {
                    *db3.pending.lock() = Some((ts, c));
                }
            };
            self.db.store.commit_in_group(&self.commit_delay, writes, check, appended, publish_catalog)
        } else if let Some(delay) = self.async_commit.filter(|_| !self.prepared && !decoded) {
            // (RecordTransactionCommit: asynchronous unless it changed the catalog; COMMIT
            // PREPARED always waits.)
            self.db.store.commit_async(writes, check, delay)
        } else if !self.prepared && !decoded && writes.iter().all(|(k, _)| multixact::is_state_key(k)) {
            // A transaction that only locked rows: its locks are gone once it ends, and what
            // it left in their versions' xmax (`multixact`) needn't wait for an fsync.
            self.db.store.commit_async(writes, check, STATE_ONLY_DELAY_MS)
        } else {
            self.db.store.commit_in_group(&self.commit_delay, writes, check, |_| {}, |_| {})
        };
        // (Its own writes' sync covered this already, if it wrote any.)
        let result = match self.seq_logged.get() {
            seq if seq != 0 && (self.async_commit.is_none() || self.prepared || decoded) => {
                result.and_then(|ts| self.db.store.flush_logged(seq, &self.commit_delay).map(|()| ts))
            }
            _ => result,
        };
        // (Other commits move the WAL position by what the statistics count them writing:
        // `exec::pgstat`.)
        if let Some(lsn) = sealed.get() {
            crate::repl::log::finish_sealed(&self.db, lsn, &result);
        }
        // Roll back local state as usual, but keep the XIDs of a record
        // recovery might replay. A rejected write has no such timestamp.
        if let Err(e) = &result && e.uncertain_ts != 0 && self.xid != 0 {
            let mut ids = self.committed_subxids();
            ids.push(self.xid);
            self.db.xids().uncertain(self.db.oid, e.uncertain_ts, ids);
        }
        // (COMMIT PREPARED: the next use reads them again, from the records just written.)
        if result.is_ok()
            && let Some(new) = self.seq_new.get_mut().as_ref().filter(|n| !n.prepared.is_empty())
        {
            let mut seqs = self.db.seqs.lock();
            new.prepared.iter().for_each(|oid| drop(seqs.remove(oid)));
        }
        if let Err(e) = &result && told.get() && e.uncertain_ts == 0 {
            self.db.watch.refused();
        }
        // (A prepared transaction whose commit is known not to be in the WAL stays as it was, its
        // ids running and its locks held: `Session::finish_prepared` gives it back what this
        // took.)
        if let Err(e) = &result && self.prepared && e.uncertain_ts == 0 {
            return result;
        }
        self.finish_xid(result.is_ok());
        // (One whose COMMIT PREPARED may be in the WAL keeps its locks until recovery knows: `TwoPhase::unsure`.)
        if result.is_err() && self.prepared {
            return result;
        }
        // (Every session takes the committed DDL's relcache invalidations; this one alone those
        // of DDL that didn't commit.)
        for t in std::mem::take(&mut self.relcache) {
            match &result {
                Ok(_) => crate::exec::sizing::invalidated(t, &self.db),
                Err(_) => crate::exec::sizing::forget_own_target(t, &self.db),
            }
        }
        // (Again for a commit that published no catalog, where `publish_catalog` didn't run.)
        if let Ok(ts) = &result
            && !fresh.is_empty()
        {
            self.db.index_since.committed(&fresh, *ts, horizon);
        }
        if let Ok(ts) = &result {
            for (table, load) in self.loads.drain(..) {
                self.db.unchanged.keep(&self.db.store, table, load.measured(*ts));
            }
        }
        if let Ok(ts) = &result
            && !self.moved_out.is_empty()
        {
            let mut m = self.db.moved.lock();
            // (Kept bounded: what's waited on is recent.)
            if m.len() > 100_000 {
                m.clear();
            }
            for k in self.moved_out.drain(..) {
                m.insert(k, *ts);
            }
        }
        self.release_locks();
        if self.sxact {
            crate::engine::hold_at(|| format!("serializable commit {}", locks::proc_of(self.id, self.lock_peer) as u32 as i32));
        }
        match &result {
            Ok(ts) => self.ssi_finish(true, *ts),
            Err(_) => self.ssi_finish(false, 0),
        }
        result
    }

    /// A commit refused before it wrote anything: the transaction ends, but a prepared one.
    pub(crate) fn refused(&mut self) {
        if !self.prepared {
            self.rollback_in();
        }
    }

    /// The table whose range a range deletion's marker deletes (`storage::rdel`: the range
    /// starts with the table's oid).
    fn marker_table(marker: &[u8]) -> u32 {
        let p = crate::storage::rdel::PREFIX.len();
        marker.get(p..p + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// The writes storing catalog `c` over the one this transaction's DDL started from
    /// (`persist::writes`).
    fn catalog_writes(&self, c: &Catalog) -> Result<Vec<(Vec<u8>, Option<Bytes>)>> {
        let cur = self.db.catalog();
        persist::writes(&cur, c)
    }

    pub(crate) fn rollback_in(&mut self) {
        // (An abort rebuilds this session's relcache entries its DDL changed.)
        for t in std::mem::take(&mut self.relcache) {
            crate::exec::sizing::forget_own_target(t, &self.db);
        }
        self.finish_xid(false);
        self.release_locks();
        self.ssi_finish(false, 0);
    }

    /// ReleasePredicateLocks, once.
    fn ssi_finish(&mut self, commit: bool, ts: u64) {
        if std::mem::take(&mut self.sxact) {
            // (Before it goes: `register_serializable` of one that imports its snapshot.)
            if self.exported {
                self.db.xids().exports_over(self.db.instance, self.id);
            }
            self.db.ssi.finish(self.id, commit, ts);
        }
    }

    /// Release the locks of the subtransactions from savepoint `i` on (taken after the
    /// journal held `journal_len`): heavyweight ones, then their row locks and transaction
    /// locks.
    fn release_locks_above(&mut self, i: usize, journal_len: usize) {
        self.shared_holds.retain(|h| h.depth <= i);
        while self.lock_journal.len() > journal_len {
            let k = self.lock_journal.pop().unwrap();
            self.locks_held.remove(&k);
            self.release_key(&k.0, k.1);
        }
        let holders: Vec<u64> = self.savepoints[i..]
            .iter()
            .flat_map(|sp| sp.lock_ids.iter().copied().chain([sp.lock_id]))
            .collect();
        let rows: Vec<Vec<u8>> = self
            .row_locks
            .iter()
            .filter(|(_, d)| *d > i)
            .map(|(k, _)| k.clone())
            .collect();
        self.row_locks.retain(|(_, d)| *d <= i);
        self.db.locks.release_subxact(self.id, &holders, &rows);
        self.xact_locks.retain(|h| !holders.contains(h));
    }

    /// Undo storage replacements at and below the aborted nesting level
    /// before releasing the table locks. Keep each parent's depth so an
    /// eventual outer abort also discards its replacement heap.
    fn rollback_rewrites(&mut self, depth: usize, keep: usize) {
        crate::exec::sizing::estkeep::finish(&self.db, &mut self.est_undo, keep, false);
        self.new_storage.retain(|&rel, changes| {
            if changes.depths.last().is_some_and(|&d| d >= depth) {
                changes.depths.retain(|d| *d < depth);
                changes.newest_valid = false;
                crate::exec::sizing::storage_rolled_back(rel, &self.db);
            }
            !changes.depths.is_empty()
        });
        self.rekeyed.retain(|&(rel, d)| {
            if d >= depth {
                crate::exec::sizing::storage_rolled_back(rel, &self.db);
            }
            d < depth
        });
        while self.layouts.last().is_some_and(|l| l.1 >= depth) {
            if let Some((rel, _, old)) = self.layouts.pop() {
                crate::exec::sizing::put_back(rel, old, &self.db);
            }
        }
    }

    /// An error aborted the running (sub)transaction (AbortTransaction / AbortSubTransaction): it
    /// has aborted for everyone now, not when the block is rolled back. Before its locks go
    /// (`release_aborted_locks`), as ProcArrayEndTransaction comes before their release: whoever gets
    /// a row's lock next must not take what this one wrote for the row's newest version. (Once:
    /// a statement the failed block refuses ends nothing.)
    pub fn end_aborted_ids(&mut self) {
        let ids = match self.savepoints.last() {
            Some(sp) => (&sp.committed, sp.xid),
            None => (&self.sub_committed, self.xid),
        };
        // (They stay here for the rollback, which ends them again: no difference.)
        let mut ids = ids.0.iter().copied().chain([ids.1]).filter(|&x| x != 0).peekable();
        if ids.peek().is_some() {
            self.db.xids().finish_all(ids, false);
        }
        if self.savepoints.is_empty() {
            // The whole transaction: no snapshot of it holds VACUUM back or can be imported any
            // more, and nobody waits for what it might still have written (ReleasePredicateLocks).
            self.ssi_finish(false, 0);
            self.xmin = None;
            if self.exported {
                self.db.xids().exports_over(self.db.instance, self.id);
            }
        }
    }

    /// The locks of the (sub)transaction an error aborted go now, not when the block is rolled back.
    pub fn release_aborted_locks(&mut self) {
        self.rollback_rewrites(self.savepoints.len(), self.savepoints.last().map_or(0, |sp| sp.est_undo_len));
        match self.savepoints.len().checked_sub(1) {
            Some(i) => {
                let sp = &self.savepoints[i];
                self.subxid_cache.retain(|x| *x != sp.xid && !sp.committed.contains(x));
                let journal_len = sp.lock_journal_len;
                self.release_locks_above(i, journal_len);
            }
            None => {
                self.subxid_cache.clear();
                self.subxid_overflowed = false;
                self.release_locks();
            }
        }
        self.report_subxacts();
    }

    fn release_locks(&mut self) {
        if self.prepared {
            self.db.locks.forget_prepared(self.id);
        }
        if self.locks_held.is_empty() && self.row_locks.is_empty() && self.xact_locks.is_empty() {
            return;
        }
        let moved = self.fast().is_some_and(|s| self.db.locks.release_fast_owner(s, self.id));
        // (Only fast-path locks and its own lock there: nothing to release in the main table.)
        if !std::mem::take(&mut self.table_used) && !moved && !self.prepared && self.row_locks.is_empty() {
            self.locks_held.clear();
            self.xact_locks.clear();
            self.lock_journal.clear();
            return;
        }
        // (A key held in several modes comes once for each: `release_with_rows` releases all
        // of the owner's holds of a key at its first, and finds none at the next. The keys are
        // gathered before the lock manager's mutex is taken.)
        let mut keys: smallvec::SmallVec<[LockKey; 8]> = self.locks_held.drain().map(|((k, _), _)| k).collect();
        keys.extend(self.xact_locks.drain(..).map(|x| LockKey::from_slice(&locks::xact_key_bytes(x))));
        self.lock_journal.clear();
        self.shared_holds.clear();
        self.db.locks.release_with_rows(self.id, keys, self.row_locks.drain(..).map(|(k, _)| k));
    }

    /// pg_export_snapshot(): export this transaction's current snapshot under a new
    /// identifier (`%08X-%08X-%d`: the backend, the transaction, the count of exports so far
    /// + 1) for SET TRANSACTION SNAPSHOT in other sessions, until this transaction ends.
    pub fn export_snapshot(&mut self, backend: i32) -> Result<String> {
        if self.in_savepoint() {
            bail!(
                ACTIVE_SQL_TRANSACTION,
                "cannot export a snapshot from a subtransaction"
            );
        }
        let xids = self.db.xids();
        let n = xids.exported_by(self.db.instance, self.id) + 1;
        let id = format!("{:08X}-{:08X}-{n}", backend as u32, self.id as u32);
        xids.export(
            id.clone(),
            xids::Exported {
                db: self.db.instance,
                owner: self.id,
                db_oid: self.db.oid,
                ts: self.snapshot_ts,
                serializable: self.isolation == Isolation::Serializable,
                read_only: self.read_only,
                // (A READ COMMITTED transaction lets go of its own with the statement.)
                xmin: Some(match &self.xmin {
                    Some(x) => xids.register_as(x, None, Some(self.id)),
                    None => xids.register_snapshot_of(Some(self.id)),
                }),
                pin: self.db.store.pin(self.snapshot_ts),
            },
        );
        self.exported = true;
        Ok(id)
    }

    /// Take the store state `ts` as this fresh REPEATABLE READ transaction's snapshot (a
    /// logical slot's consistent point: CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use')).
    /// `xmin`: held back since before that point.
    pub fn use_snapshot(&mut self, pin: crate::storage::SnapshotPin, xmin: &xids::SnapshotXmin) {
        let ts = pin.ts;
        self._pin = Some(pin);
        self.xmin = Some(self.db.with_xids(|x| x.register_as(xmin, self.xmin_slot.as_ref(), Some(self.id))));
        self.snapshot_ts = ts;
        self.start_ts = ts;
        self.snapshot_fixed = true;
        self.first_snapshot = true;
    }

    /// SET TRANSACTION SNAPSHOT (ImportSnapshot): run on the exported snapshot `id`. The
    /// caller checked this is a fresh REPEATABLE READ / SERIALIZABLE transaction.
    pub fn import_snapshot(&mut self, id: &str) -> Result<()> {
        let Some((db_oid, ts, serializable, read_only)) = self.db.xids().exported(id) else {
            bail!(UNDEFINED_OBJECT, "snapshot \"{id}\" does not exist");
        };
        if self.isolation == Isolation::Serializable {
            if !serializable {
                bail!(
                    FEATURE_NOT_SUPPORTED,
                    "a serializable transaction cannot import a snapshot from a non-serializable transaction"
                );
            }
            if read_only && !self.read_only {
                bail!(
                    FEATURE_NOT_SUPPORTED,
                    "a non-read-only serializable transaction cannot import a snapshot from a read-only transaction"
                );
            }
        }
        if db_oid != self.db.oid {
            bail!(
                FEATURE_NOT_SUPPORTED,
                "cannot import a snapshot from a different database"
            );
        }
        if self.isolation == Isolation::Serializable {
            if self.read_only && self.deferrable {
                bail!(FEATURE_NOT_SUPPORTED, "a snapshot-importing transaction must not be READ ONLY DEFERRABLE");
            }
            self.register_serializable(Some((id, ts)))?;
        } else {
            let (xmin, pin) = self.import_held(id, ts)?;
            self.xmin = Some(xmin);
            self._pin = Some(pin);
            self.snapshot_ts = ts;
            self.start_ts = ts;
        }
        // (The transaction's snapshot is this one now.)
        self.snapshot_fixed = true;
        self.first_snapshot = true;
        Ok(())
    }

    /// The exported snapshot `id`, of timestamp `ts`, held for this transaction too: its xmin and
    /// the store's versions. (ProcArrayInstallImportedXmin finds an exporter that failed or ended
    /// without a snapshot.)
    fn import_held(&self, id: &str, ts: u64) -> Result<(xids::SnapshotXmin, SnapshotPin)> {
        let held = self.db.with_xids(|x| x.import(id, self.xmin_slot.as_ref(), Some(self.id), || self.db.store.pin(ts)));
        held.ok_or_else(|| Error::new(code::OBJECT_NOT_IN_PREREQUISITE_STATE, "could not import the requested snapshot"))
    }

    /// Whether a statement took the transaction's snapshot already (FirstSnapshotSet).
    pub fn snapshot_taken(&self) -> bool {
        self.snapshot_fixed
    }

    /// The session waits for its client between statements: a READ COMMITTED transaction
    /// lets go of its last statement's snapshot (its xmin no longer holds back pruning or
    /// WaitForOlderSnapshots: Postgres's backend then has xmin 0). The caller knows no cursor
    /// or suspended portal still reads with it.
    pub fn release_statement_snapshot(&mut self) {
        if !self.isolation.txn_snapshot() {
            self.xmin = None;
        }
    }

    /// CHECK_FOR_INTERRUPTS: a cancel, or the transaction's timeout (which ends the session).
    pub fn check_cancel(&self) -> Result<()> {
        interrupted(&self.cancel, &self.limits)
    }

    /// `check_cancel` for who holds the transaction meanwhile: a write that goes on for long.
    pub(crate) fn interrupts(&self) -> impl Fn() -> Result<()> + use<> {
        let (cancel, limits) = (self.cancel.clone(), self.limits.clone());
        move || interrupted(&cancel, &limits)
    }
}

/// What ends this thread's statement, for waits far from its context, which can't fail but may end early (`statement_over`).
#[derive(Clone)]
pub(crate) struct Ends {
    cancel: Arc<AtomicBool>,
    limits: Arc<limits::Limits>,
    deadline: Option<Instant>,
}

thread_local! {
    static ENDS: RefCell<Option<Ends>> = const { RefCell::new(None) };
}

impl Ends {
    /// Transaction `t`'s next statement begins on this thread.
    pub fn with(t: &TxnState) {
        ENDS.with_borrow_mut(|e| match e {
            Some(e) if Arc::ptr_eq(&e.cancel, &t.cancel) && Arc::ptr_eq(&e.limits, &t.limits) => e.deadline = t.deadline,
            _ => *e = Some(Ends { cancel: t.cancel.clone(), limits: t.limits.clone(), deadline: t.deadline }),
        })
    }

    /// This thread's, for a helper's thread (`set`).
    pub fn here() -> Option<Ends> {
        ENDS.with_borrow(|e| e.clone())
    }

    pub fn set(of: Option<Ends>) {
        ENDS.set(of);
    }
}

/// Whether this thread's statement was cancelled, its session ended, or its time is over: it fails at its next check.
pub(crate) fn statement_over() -> bool {
    ENDS.with_borrow(|e| e.as_ref().is_some_and(|e| interrupted(&e.cancel, &e.limits).is_err() || e.deadline.is_some_and(|d| Instant::now() >= d)))
}

fn interrupted(cancel: &AtomicBool, limits: &limits::Limits) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        // (ProcessInterrupts: a termination, or a client that is gone, before a cancel.)
        return Err(crate::exec::client_end().map_or_else(
            || Error::new(code::QUERY_CANCELED, "canceling statement due to user request"),
            |end| end.error,
        ));
    }
    if limits.deadline().is_some_and(|d| Instant::now() >= d) {
        return Err(locks::transaction_timeout());
    }
    Ok(())
}

/// The name of a system catalog whose rows are locked (lock waits' messages).
fn catalog_name(class: u32) -> &'static str {
    match class {
        1259 => "pg_class",
        1260 => "pg_authid",
        1261 => "pg_auth_members",
        1262 => "pg_database",
        1255 => "pg_proc",
        2615 => "pg_namespace",
        1247 => "pg_type",
        _ => "pg_catalog",
    }
}

impl Drop for Txn {
    fn drop(&mut self) {
        // (Rolled back: what it left in versions' xmax stays.)
        self.flush_state();
        self.ssi_finish(false, 0);
        self.finish_xid(false);
        self.release_locks();
        if std::mem::take(&mut self.exported) {
            self.db.xids().unexport(self.db.instance, self.id);
        }
        LockRoom::keep(self);
        // (The box goes to the thread's next transaction, its state dropped.)
        // SAFETY: the box isn't used again; `TxnState` and `MaybeUninit<TxnState>` share a layout.
        let b = unsafe { std::mem::ManuallyDrop::take(&mut self.0) };
        let raw = Box::into_raw(b);
        unsafe { std::ptr::drop_in_place(raw) };
        let spare = unsafe { Box::from_raw(raw.cast::<std::mem::MaybeUninit<TxnState>>()) };
        let _ = SPARE_TXN.try_with(|s| s.set(Some(spare)));
    }
}

/// A transaction's lock bookkeeping, empty, kept by its thread for the next transaction
/// there: a write transaction takes a few locks, and its tables and lists were allocated
/// (and grown) again for every one.
#[derive(Default)]
struct LockRoom {
    held: hashbrown::HashMap<HeldLock, usize>,
    journal: Vec<HeldLock>,
    rows: Vec<(Vec<u8>, usize)>,
    xacts: Vec<u64>,
}

thread_local! {
    static LOCK_ROOM: RefCell<Option<LockRoom>> = const { RefCell::new(None) };
}

impl LockRoom {
    /// (Kept only while small: a transaction that took thousands of locks gives its
    /// room back.)
    const KEEP: usize = 64;

    fn take() -> LockRoom {
        LOCK_ROOM.try_with(|r| r.borrow_mut().take()).ok().flatten().unwrap_or_default()
    }

    fn keep(t: &mut TxnState) {
        if t.locks_held.capacity() > Self::KEEP
            || t.lock_journal.capacity() > Self::KEEP
            || t.row_locks.capacity() > Self::KEEP
            || t.xact_locks.capacity() > Self::KEEP
        {
            return;
        }
        let mut room = LockRoom {
            held: std::mem::take(&mut t.locks_held),
            journal: std::mem::take(&mut t.lock_journal),
            rows: std::mem::take(&mut t.row_locks),
            xacts: std::mem::take(&mut t.xact_locks),
        };
        room.held.clear();
        room.journal.clear();
        room.rows.clear();
        room.xacts.clear();
        let _ = LOCK_ROOM.try_with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                *r = Some(room);
            }
        });
    }
}

/// A transaction's view at one moment (`Txn::snap`): what its later writes replaced, so
/// reads see past them.
pub struct Snap {
    /// The command it was taken for (the snapshot's curcid).
    pub cid: u32,
    st: RefCell<SnapState>,
}

impl Snap {
    /// The store time its committed reads are at.
    pub fn ts(&self) -> u64 {
        self.st.borrow().ts
    }
}

struct SnapState {
    txn: u64,
    ts: u64,
    _pin: Option<SnapshotPin>,
    /// The journal position when taken, and how far `prev` covers the journal.
    mark: usize,
    seen: usize,
    /// The journal's base `prev` was made against (a spill moves it).
    base: usize,
    rollbacks: u64,
    /// Keys written since, with what the write buffer held for them then (None: nothing).
    prev: BTreeMap<Vec<u8>, Option<Option<Bytes>>>,
}

type BufFn = fn((Vec<u8>, Option<Bytes>)) -> Result<(Vec<u8>, Option<Bytes>)>;
type Buffered<I> = std::iter::Map<I, BufFn>;

type SpilledWrites = Box<dyn Iterator<Item = Result<(Vec<u8>, Option<Bytes>)>>>;

/// Sort items by their keys (`key`), every key sharing its first `skip` bytes (one index's):
/// by the 24 bytes after them first, with the items' places, then runs of equal ones by the
/// whole key. (The keys aren't read while they differ there: a sort of plain numbers.)
///
/// Items are grouped by those bytes' first 8 first (a few groups: a statement's deleted rows
/// and each index's entries, each 8-byte prefix one), keeping their order, and a group that
/// came in order (a table's rows as its scan read them) isn't sorted again.
pub(crate) fn sort_by_key_after<T>(items: &mut Vec<T>, skip: usize, key: impl Fn(&T) -> &[u8]) {
    // (Three words, not a u64 and a u128: its 16-byte alignment made an item 48 bytes.)
    let word = |k: &[u8]| {
        let mut b = [0u8; 24];
        let rest = k.get(skip..).unwrap_or(&[]);
        let n = rest.len().min(24);
        // (By fixed copies, overlapping, the bytes past `n` left zero: a copy of `n` bytes was a
        // call to memcpy for every key.)
        match n {
            24 => b.copy_from_slice(&rest[..24]),
            16..24 => {
                b[..16].copy_from_slice(&rest[..16]);
                b[n - 8..n].copy_from_slice(&rest[n - 8..n]);
            }
            8..16 => {
                b[..8].copy_from_slice(&rest[..8]);
                b[n - 8..n].copy_from_slice(&rest[n - 8..n]);
            }
            _ => b[..n].copy_from_slice(&rest[..n]),
        }
        let w = |i: usize| u64::from_be_bytes(b[i..i + 8].try_into().unwrap());
        [w(0), w(8), w(16)]
    };
    let mut order: Vec<([u64; 3], usize)> = items.iter().enumerate().map(|(i, e)| (word(key(e)), i)).collect();
    // (The groups by the first 8 bytes, at most a few: else one sort of them all.)
    const GROUPS: usize = 8;
    let mut groups: Vec<(u64, usize)> = Vec::new();
    for o in &order {
        match groups.iter().position(|g| g.0 == o.0[0]) {
            Some(g) => groups[g].1 += 1,
            None if groups.len() < GROUPS => groups.push((o.0[0], 1)),
            None => {
                groups.clear();
                break;
            }
        }
    }
    // (Where each group starts in `order`; none or one: all of it, as one.)
    let mut starts = vec![0];
    if groups.len() > 1 {
        groups.sort_unstable();
        starts = groups.iter().scan(0, |n, g| Some(std::mem::replace(n, *n + g.1))).collect();
        let mut at = starts.clone();
        let mut grouped = vec![([0; 3], 0); order.len()];
        for o in &order {
            let g = groups.iter().position(|g| g.0 == o.0[0]).expect("a group");
            grouped[at[g]] = *o;
            at[g] += 1;
        }
        order = grouped;
    }
    let ends: Vec<usize> = starts.iter().skip(1).copied().chain([order.len()]).collect();
    let mut from = 0;
    for end in ends {
        let g = &mut order[from..end];
        if !g.is_sorted_by_key(|o| o.0) {
            crate::sort::radix_sort_by(g, |o| [o.0[0], o.0[1]], |a, b| a.0.cmp(&b.0));
        }
        from = end;
    }
    for run in order.chunk_by_mut(|a, b| a.0 == b.0) {
        if run.len() > 1 {
            run.sort_unstable_by(|a, b| key(&items[a.1]).cmp(key(&items[b.1])));
        }
    }
    let mut taken: Vec<Option<T>> = std::mem::take(items).into_iter().map(Some).collect();
    items.extend(order.into_iter().map(|(_, i)| taken[i].take().expect("each item once")));
}

/// The write buffer's bounds of the byte keys in `r` (`wkey`: the buffer holds its keys in
/// reverse, so the bounds trade places; a range of it then yields them last first).
fn wk_bounds<'a>(r: (Bound<&'a [u8]>, Bound<&'a [u8]>)) -> (Bound<&'a WK>, Bound<&'a WK>) {
    (r.1.map(WK::of), r.0.map(WK::of))
}

/// `wk_bounds` of the byte keys in [start, end).
fn wk_range<'a>(start: &'a [u8], end: &'a [u8]) -> (Bound<&'a WK>, Bound<&'a WK>) {
    (Bound::Excluded(WK::of(end)), Bound::Included(WK::of(start)))
}

/// A spilled transaction's writes for its commit, in key order: each key's last, the
/// buffer's over the runs' (the catalog's stand-in left out).
fn spilled_writes(mem: BTreeMap<WKey, Ent>, runs: Box<Runs>) -> SpilledWrites {
    let mut lower = runs.scan(&[], &[], LATEST);
    let mut lower_head: Option<(Vec<u8>, Option<Bytes>)> = None;
    let mut lower_done = false;
    let mut upper = mem.into_iter().rev().peekable();
    Box::new(std::iter::from_fn(move || {
        // (The runs' files live as long as the stream.)
        let _runs = &runs;
        loop {
            if lower_head.is_none() && !lower_done {
                match lower.next() {
                    Some(Ok(e)) => lower_head = Some(e),
                    Some(Err(e)) => return Some(Err(e)),
                    None => lower_done = true,
                }
            }
            let ord = match (upper.peek(), &lower_head) {
                (None, None) => return None,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some((uk, _)), Some((lk, _))) => uk.0.cmp(lk),
            };
            let (k, v) = match ord {
                std::cmp::Ordering::Greater => lower_head.take().unwrap(),
                ord => {
                    if ord == std::cmp::Ordering::Equal {
                        lower_head = None;
                    }
                    let (k, e) = upper.next().unwrap();
                    (k.0, e.v)
                }
            };
            if k.as_slice() != CATALOG_KEY {
                return Some(Ok((k, v)));
            }
        }
    }))
}

/// The entries of `upper` (None: deleted) over those of `lower`, merged in key order
/// (descending when `desc`); `upper` wins a key both have.
struct Overlay<U, L> {
    upper: U,
    upper_head: Option<(Vec<u8>, Option<Bytes>)>,
    upper_done: bool,
    lower: L,
    lower_head: Option<(Vec<u8>, Bytes)>,
    lower_done: bool,
    desc: bool,
}

impl<U, L> Overlay<U, L> {
    fn new(upper: U, lower: L, desc: bool) -> Self {
        Overlay {
            upper,
            upper_head: None,
            upper_done: false,
            lower,
            lower_head: None,
            lower_done: false,
            desc,
        }
    }
}

impl<U, L> Iterator for Overlay<U, L>
where
    U: Iterator<Item = Result<(Vec<u8>, Option<Bytes>)>>,
    L: Iterator<Item = Result<(Vec<u8>, Bytes)>>,
{
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        // (No entries of `upper` left: `lower`'s, as they come.)
        if self.upper_done && self.upper_head.is_none() {
            return match self.lower_head.take() {
                Some(e) => Some(Ok(e)),
                None if self.lower_done => None,
                None => {
                    let r = self.lower.next();
                    self.lower_done = r.is_none();
                    r
                }
            };
        }
        loop {
            if self.lower_head.is_none() && !self.lower_done {
                match self.lower.next() {
                    Some(Ok(e)) => self.lower_head = Some(e),
                    Some(Err(e)) => return Some(Err(e)),
                    None => self.lower_done = true,
                }
            }
            if self.upper_head.is_none() && !self.upper_done {
                match self.upper.next() {
                    Some(Ok(e)) => self.upper_head = Some(e),
                    Some(Err(e)) => return Some(Err(e)),
                    None => self.upper_done = true,
                }
            }
            let ord = match (&self.upper_head, &self.lower_head) {
                (None, None) => return None,
                (None, Some(_)) => return self.lower_head.take().map(Ok),
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some((uk, _)), Some((lk, _))) if self.desc => lk.cmp(uk),
                (Some((uk, _)), Some((lk, _))) => uk.cmp(lk),
            };
            match ord {
                std::cmp::Ordering::Greater => return self.lower_head.take().map(Ok),
                std::cmp::Ordering::Equal => self.lower_head = None,
                std::cmp::Ordering::Less => {}
            }
            let (k, v) = self.upper_head.take().unwrap();
            if let Some(v) = v {
                return Some(Ok((k, v)));
            }
        }
    }
}

/// What a scan merges the buffer over: the store, or a transaction's spilled writes over it.
enum Lower {
    Store(Box<crate::storage::Scan>),
    Runs(Box<Overlay<spill::RunScan, crate::storage::Scan>>),
}

impl Iterator for Lower {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Lower::Store(s) => s.next(),
            Lower::Runs(o) => o.next(),
        }
    }
}

/// Where a scan of [start, end) of the store may end when the ranges `gone` are left out: at its start when one of them is all of it
/// (a table rewritten by this transaction, whose old rows would be read to be passed over).
fn left_end<'a>(start: &'a [u8], end: &'a [u8], gone: &[(Vec<u8>, Vec<u8>)]) -> &'a [u8] {
    let all = !start.is_empty() && !end.is_empty() && gone.iter().any(|(s, e)| s.as_slice() <= start && e.as_slice() >= end);
    if all { start } else { end }
}

/// `Lower` in descending key order.
enum RevLower {
    Store(crate::storage::RevScan),
    Runs(Box<Overlay<spill::RunRevScan, crate::storage::RevScan>>),
}

impl Iterator for RevLower {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            RevLower::Store(s) => s.next(),
            RevLower::Runs(o) => o.next(),
        }
    }
}

/// `TxnScan` in descending key order.
pub struct TxnRevScan {
    inner: Overlay<Buffered<std::iter::Rev<std::collections::btree_map::IntoIter<Vec<u8>, Option<Bytes>>>>, RevLower>,
    src: Option<Arc<toast::Source>>,
}

impl Iterator for TxnRevScan {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        Some(match &self.src {
            Some(s) => item.and_then(|(k, v)| s.resolve(&k, v).map(|v| (k, v))),
            None => item,
        })
    }
}

/// Which of a transaction's writes a reader's out-of-line values come from
/// (`Txn::toast_source`).
enum OwnVals<'a> {
    /// None of the buffer (a snapshot from before the last spill: the runs as of its mark).
    Runs,
    /// The buffer as it is now.
    Now,
    /// The buffer as snapshot `st` sees it.
    Snap(&'a SnapState),
    /// Writes captured earlier (`writes_in`).
    Map(&'a BTreeMap<Vec<u8>, Option<Bytes>>),
}

/// Merge of buffered writes over a store scan (and the spilled writes); buffered entries
/// win. Rows come with their out-of-line values put back, unless `raw`.
pub struct TxnScan {
    inner: Overlay<Buffered<std::vec::IntoIter<(Vec<u8>, Option<Bytes>)>>, Lower>,
    /// Where the rows' out-of-line values come from (None: no row in the range).
    src: Option<Arc<toast::Source>>,
    resolve: bool,
    /// The values read so far (made at the first row that has some).
    reader: Option<toast::Reader>,
}

impl TxnScan {
    fn new(buffered: Vec<(Vec<u8>, Option<Bytes>)>, lower: Lower, src: Option<Arc<toast::Source>>) -> TxnScan {
        TxnScan {
            inner: Overlay::new(buffered.into_iter().map(Ok as BufFn), lower, false),
            src,
            resolve: true,
            reader: None,
        }
    }

    /// Rows as they are stored: a reader that decodes some columns puts back their values
    /// itself, from `source`.
    pub fn raw(mut self) -> TxnScan {
        self.resolve = false;
        self
    }

    /// Where the rows' out-of-line values come from (None: no row in the range).
    pub fn source(&self) -> Option<&Arc<toast::Source>> {
        self.src.as_ref()
    }

    /// Up to `max` more rows into `batch` (none: the scan is done). With none of the
    /// transaction's writes left in the range, the store's rows pass through by reference,
    /// a batch at a time (`Scan::fill_batch`), a row with values to put back only first in
    /// a call (they are read only for the rows a reader takes); else rows as `next` gives
    /// them, only one when it puts values back.
    pub fn fill_batch(&mut self, batch: &mut crate::storage::batch::RowBatch, max: usize) -> Result<()> {
        self.fill_batch_in::<false>(batch, max, None, None)
    }

    /// `fill_batch` for a reader that reads nothing of the rows (a bare `count(*)`): how many
    /// rows, up to `max`. With none of the transaction's writes left in the range and no row
    /// held, the store's count (`Scan::fill_count`); else the rows `fill_batch` gives, counted.
    pub fn fill_count(&mut self, scratch: &mut crate::storage::batch::RowBatch, max: usize) -> Result<usize> {
        let o = &mut self.inner;
        if o.upper_head.is_none() && !o.upper_done {
            match o.upper.next() {
                Some(e) => o.upper_head = Some(e?),
                None => o.upper_done = true,
            }
        }
        if o.upper_done
            && o.upper_head.is_none()
            && o.lower_head.is_none()
            && !o.lower_done
            && let Lower::Store(s) = &mut o.lower
        {
            return s.fill_count(scratch, max);
        }
        scratch.clear();
        self.fill_batch(scratch, max)?;
        let n = scratch.len();
        scratch.clear();
        Ok(n)
    }

    /// `fill_batch` for a reader that reads the rows' values but no key: with none of the
    /// transaction's writes left in the range, no row held and no values put back, the store's
    /// (`Scan::fill_values`: a row block's rows without their keys); else `fill_batch`.
    pub fn fill_values(&mut self, batch: &mut crate::storage::batch::RowBatch, max: usize) -> Result<()> {
        let resolving = self.resolve && self.src.is_some();
        let o = &mut self.inner;
        if o.upper_head.is_none() && !o.upper_done {
            match o.upper.next() {
                Some(e) => o.upper_head = Some(e?),
                None => o.upper_done = true,
            }
        }
        if !resolving
            && o.upper_done
            && o.upper_head.is_none()
            && o.lower_head.is_none()
            && !o.lower_done
            && let Lower::Store(s) = &mut o.lower
        {
            return s.fill_values(batch, max);
        }
        self.fill_batch(batch, max)
    }

    /// Whether the store's scan has column blocks among its sources (storage format 5).
    pub fn has_cols(&self) -> bool {
        matches!(&self.inner.lower, Lower::Store(s) if s.has_cols())
    }

    /// The store's rows of column blocks made with only the columns `mask` marks (`storage::
    /// Scan::read_cols`).
    pub fn read_cols(&mut self, mask: Option<Arc<[bool]>>) {
        if let Lower::Store(s) = &mut self.inner.lower {
            s.read_cols(mask);
        }
    }

    /// `fill_batch`, the store's rows of column blocks (storage format 5) left unmade into
    /// `lazy` (`FillRows::fill_lazy`).
    pub fn fill_batch_lazy(&mut self, batch: &mut crate::storage::batch::RowBatch, lazy: &mut crate::storage::batch::LazyRows, max: usize) -> Result<()> {
        self.fill_batch_in::<true>(batch, max, Some(lazy), None)
    }

    #[inline(always)]
    fn fill_batch_in<const L: bool>(
        &mut self,
        batch: &mut crate::storage::batch::RowBatch,
        max: usize,
        lazy: Option<&mut crate::storage::batch::LazyRows>,
        want: Option<&mut dyn crate::storage::batch::WantKeys>,
    ) -> Result<()> {
        let resolving = self.resolve && self.src.is_some();
        let o = &mut self.inner;
        if o.upper_head.is_none() && !o.upper_done {
            match o.upper.next() {
                Some(e) => o.upper_head = Some(e?),
                None => o.upper_done = true,
            }
        }
        if o.upper_done
            && o.upper_head.is_none()
            && (!resolving || o.lower_head.is_none())
            && let Lower::Store(s) = &mut o.lower
        {
            let target = batch.len() + max;
            if let Some((k, v)) = o.lower_head.take() {
                batch.push(&k, v);
            }
            if !o.lower_done && batch.len() < target {
                match (resolving, &self.src) {
                    (true, Some(src)) => {
                        let reader = self.reader.get_or_insert_with(|| toast::Reader::new(src.clone()));
                        let put_back = &mut |k: &[u8], v: Bytes| match crate::storage::toast::is_row_key(k) {
                            true => reader.splice(k, &v, None),
                            false => Ok(v),
                        };
                        match L {
                            true => s.fill_batch_lazy(batch, target - batch.len(), Some(put_back), lazy.expect("lazy rows"))?,
                            false => s.fill_batch_with(batch, target - batch.len(), Some(put_back))?,
                        }
                    }
                    _ => match (L, want) {
                        (true, _) => s.fill_batch_lazy(batch, target - batch.len(), None, lazy.expect("lazy rows"))?,
                        // (The store's rows alone, as stored: it passes the rows of keys
                        // the reader doesn't want.)
                        (false, Some(w)) => s.fill_batch_keyed(batch, target - batch.len(), w)?,
                        (false, None) => s.fill_batch(batch, target - batch.len())?,
                    },
                }
            }
            return Ok(());
        }
        for _ in 0..if resolving { 1 } else { max } {
            let Some(r) = self.next() else { break };
            let (k, v) = r?;
            batch.push(&k, v);
        }
        Ok(())
    }
}

impl crate::storage::batch::FillRows for TxnScan {
    fn fill(&mut self, b: &mut crate::storage::batch::RowBatch, max: usize) -> Result<()> {
        self.fill_batch(b, max)
    }

    fn fill_keyed(&mut self, b: &mut crate::storage::batch::RowBatch, max: usize, want: &mut dyn crate::storage::batch::WantKeys) -> Result<()> {
        self.fill_batch_in::<false>(b, max, None, Some(want))
    }

    fn fill_count(&mut self, b: &mut crate::storage::batch::RowBatch, max: usize) -> Result<usize> {
        self.fill_count(b, max)
    }

    fn fill_values(&mut self, b: &mut crate::storage::batch::RowBatch, max: usize) -> Result<()> {
        self.fill_values(b, max)
    }

    fn lazy(&self) -> bool {
        matches!(&self.inner.lower, Lower::Store(s) if s.has_cols())
    }

    /// (Its count is the store's, or the rows `fill_batch` gives into the caller's batch: it
    /// holds none between fills but the row it peeked, which both give first.)
    fn counts_after_lazy(&self) -> bool {
        true
    }

    fn fill_lazy(&mut self, b: &mut crate::storage::batch::RowBatch, lazy: &mut crate::storage::batch::LazyRows, max: usize) -> Result<()> {
        self.fill_batch_lazy(b, lazy, max)
    }

    fn keyed(&self) -> bool {
        matches!(&self.inner.lower, Lower::Store(_))
    }
}

impl Iterator for TxnScan {
    type Item = Result<(Vec<u8>, Bytes)>;

    fn next(&mut self) -> Option<Self::Item> {
        let item = self.inner.next()?;
        if !self.resolve {
            return Some(item);
        }
        // (The rows' values in their order, through one cursor: `toast::Reader`.)
        Some(item.and_then(|(k, v)| match &self.src {
            Some(s) if crate::storage::toast::has_external(&v) && crate::storage::toast::is_row_key(&k) => {
                let r = self.reader.get_or_insert_with(|| toast::Reader::new(s.clone()));
                r.splice(&k, &v, None).map(|v| (k, v))
            }
            _ => Ok((k, v)),
        }))
    }
}

/// Microseconds since the process first asked (`Database::touch`).
fn active_clock() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

#[cfg(test)]
mod tests {
    /// Every 32nd value is logged ahead under the lock all sessions' nextval takes: the call
    /// must not wait for the sync, and a commit must, even with nothing else to write.
    #[test]
    fn nextval_logs_ahead_and_the_commit_flushes_it() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), crate::storage::StoreOptions { sync: true, background: false, ..Default::default() }).unwrap();
        let db = Database::open("test", 1, s.clone(), "postgres").unwrap();
        // (The WAL writer started with a delay past the test's end: only commits sync.)
        s.commit_async(vec![(b"k".to_vec(), None)], |_, _| Ok(()), 60_000).unwrap();
        let seq = Sequence {
            oid: 20_000, schema: 0, name: "s".into(), owner: 10, ty: crate::types::DataType::Int8, start: 1, increment: 1,
            min: 1, max: i64::MAX, cache: 1, cycle: false, owned_by: None, unlogged: None,
        };
        let begin = || db.begin(Isolation::ReadCommitted, false, Default::default());
        let draw = |txn: &Txn, n: i64| (0..n).map(|_| db.nextval_logged(&seq, &txn.seq_logged).unwrap()).last().unwrap();

        let mut txn = begin();
        txn.commit_delay = crate::storage::CommitDelay::Session(Box::new(|| 123));
        assert_eq!(draw(&txn, 1), 1);
        let logged = txn.seq_logged.get();
        assert!(s.durable_ts() < logged);
        crate::storage::LAST_DELAY_US.set(0);
        txn.commit().unwrap();
        assert!(s.durable_ts() >= logged);
        assert_eq!(crate::storage::LAST_DELAY_US.get(), 123, "this flush delays as any commit's");

        // Under what is logged already nothing is written or waited for, and an abort waits
        // for nothing. The next commit in the WAL takes the record with it.
        let txn = begin();
        assert_eq!(draw(&txn, 31), 32);
        assert_eq!(txn.seq_logged.get(), 0);
        assert_eq!(draw(&txn, 1), 33);
        let logged = txn.seq_logged.get();
        txn.rollback();
        assert!(s.durable_ts() < logged);
        db.seqs.lock().clear();
        assert_eq!(draw(&begin(), 1), 65, "the newest record counts before it is visible");
        s.commit(vec![(b"row".to_vec(), None)], |_| Ok(())).unwrap();
        assert!(s.durable_ts() > logged);

        // A value under another session's record that no commit has flushed: this one does.
        let other = begin();
        draw(&other, 32);
        let logged = other.seq_logged.get();
        assert!(s.durable_ts() < logged);
        let txn = begin();
        draw(&txn, 1);
        assert_eq!(txn.seq_logged.get(), logged);
        txn.commit().unwrap();
        assert!(s.durable_ts() >= logged);

        let txn = begin();
        draw(&txn, 32);
        s.fail_next_wal_sync();
        assert_eq!(txn.commit().unwrap_err().severity, crate::error::Severity::Fatal);
        // (Also a value logged ahead already.)
        assert!(db.nextval_logged(&seq, &other.seq_logged).is_err());
    }

    /// A session still running at a clean shutdown draws after the positions were saved: its
    /// committed value doesn't come again when the database opens.
    #[test]
    fn a_draw_after_persist_sequences_is_kept() {
        use crate::engine::{Engine, EngineOptions};
        let dir = tempfile::tempdir().unwrap();
        let open = || Engine::open(EngineOptions { data_dir: dir.path().into(), ..Default::default() }).unwrap();
        let e = open();
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE SEQUENCE s; CREATE TABLE t (v bigint); INSERT INTO t VALUES (nextval('s'))").unwrap();
        s.state.db.persist_sequences().unwrap();
        s.query("INSERT INTO t VALUES (nextval('s'))").unwrap();
        s.state.db.store.close().unwrap();
        drop((s, e));
        let e = open();
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        let r = s.query("SELECT nextval('s') > max(v) FROM t").unwrap();
        assert!(matches!(r.last().unwrap().rows[0][0], crate::types::Value::Bool(true)));
    }

    /// The positions a shutdown saves never go over the record of a commit whose new file is
    /// about to take the committed one's place.
    #[test]
    fn persist_sequences_beside_a_commit_keeps_its_new_file() {
        use super::*;
        use crate::engine::{Engine, EngineOptions};
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(EngineOptions { data_dir: dir.path().into(), max_prepared_transactions: 5, ..Default::default() }).unwrap();
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE SEQUENCE s").unwrap();
        let db = s.state.db.clone();
        let mut draw = |sql: &str| s.query(sql).unwrap().last().and_then(|r| r.rows.last()?.first()?.as_i64());
        for i in 0..80u64 {
            let prepared = i % 2 == 1;
            draw("SELECT nextval('s')");
            let v = draw("BEGIN; ALTER SEQUENCE s INCREMENT 1; SELECT nextval('s') FROM generate_series(1, 3)").unwrap();
            if prepared {
                draw("PREPARE TRANSACTION 'p'");
            }
            let gate = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    gate.wait();
                    std::thread::sleep(Duration::from_micros(10 * i));
                    db.persist_sequences().unwrap();
                });
                gate.wait();
                draw(if prepared { "COMMIT PREPARED 'p'" } else { "COMMIT" });
            });
            // (What an open after the shutdown reads.)
            db.seqs.lock().clear();
            let next = draw("SELECT nextval('s')").unwrap();
            assert!(next > v, "round {i}: {next} after {v} was committed");
        }
    }

    /// Whoever gives a sequence a new file holds its lock, or others' draws are lost.
    #[test]
    fn a_new_sequence_file_needs_the_lock() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), Default::default()).unwrap();
        let db = Database::open("test", 1, s, "postgres").unwrap();
        let seq = Sequence {
            oid: 20_000, schema: 0, name: "s".into(), owner: 10, ty: crate::types::DataType::Int8, start: 1, increment: 1,
            min: 1, max: i64::MAX, cache: 1, cycle: false, owned_by: None, unlogged: None,
        };
        let mut txn = db.begin(Isolation::ReadCommitted, false, Default::default());
        for (mode, ok) in [(None, false), (Some(LockMode::RowExclusive), false), (Some(LockMode::ShareRowExclusive), true)] {
            if let Some(m) = mode {
                txn.lock_relation(seq.oid, m, WaitPolicy::Block, &|| "s".into()).unwrap();
            }
            assert_eq!(txn.new_seq_file(&seq, None, false).is_ok(), ok, "{mode:?}");
        }
    }

    #[test]
    fn rollback_to_restores_the_deferred_events_set_constraints_fired() {
        use super::DeferredMark;
        fn take(q: &mut Vec<u32>, sps: &mut [DeferredMark<u32>], due: impl Fn(&u32) -> bool) -> Vec<u32> {
            DeferredMark::take_due(q, sps.iter_mut().rev(), due, true)
        }
        // Nested: the inner savepoint gets back what it saw, then the outer one.
        let mut q = vec![1, 2];
        let mut sps = vec![DeferredMark::new(&q)];
        q.push(3);
        sps.push(DeferredMark::new(&q));
        q.push(4);
        assert_eq!(take(&mut q, &mut sps, |e| e % 2 == 1), [1, 3]);
        assert_eq!(q, [2, 4]);
        sps[1].restore(&mut q);
        assert_eq!(q, [1, 2, 3]);
        assert_eq!(take(&mut q, &mut sps, |_| true), [1, 2, 3]);
        sps[1].restore(&mut q);
        assert_eq!(q, [1, 2, 3]);
        sps.pop();
        sps[0].restore(&mut q);
        assert_eq!(q, [1, 2]);
        // Released: the events the child saw fired are the parent's to restore.
        let mut sps = vec![DeferredMark::new(&q)];
        q.push(5);
        sps.push(DeferredMark::new(&q));
        assert_eq!(take(&mut q, &mut sps, |&e| e == 1), [1]);
        sps.pop();
        q.push(6);
        sps[0].restore(&mut q);
        assert_eq!(q, [1, 2]);
        // Only what a savepoint saw is copied: none of its events fired, no copy.
        let mut sps = vec![DeferredMark::new(&q)];
        q.push(7);
        assert_eq!(take(&mut q, &mut sps, |&e| e == 7), [7]);
        assert!(sps[0].saved.is_none());
        // At COMMIT nothing is saved.
        assert_eq!(DeferredMark::take_due(&mut q, sps.iter_mut().rev(), |_| true, false), [1, 2]);
        assert!(sps[0].saved.is_none());
    }

    #[test]
    fn sort_by_key_after_sorts_as_the_keys() {
        // Keys sharing a 3-byte prefix, then tails short, long, equal for 8 bytes, padded.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut entries: Vec<(Vec<u8>, Vec<u8>)> = (0..5000u32)
            .map(|i| {
                let mut k = b"pfx".to_vec();
                let len = (next() % 14) as usize;
                k.extend((0..len).map(|_| (next() % 3) as u8));
                (k, i.to_be_bytes().to_vec())
            })
            .collect();
        let mut want = entries.clone();
        want.sort();
        super::sort_by_key_after(&mut entries, 3, |e| e.0.as_slice());
        let keys = |v: &[(Vec<u8>, Vec<u8>)]| v.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&entries), keys(&want));
        entries.sort();
        assert_eq!(entries, want);
        // A deletion's keys: a table's rows in order, an index's entries in order but for
        // equal first 24 bytes, another's in no order, interleaved.
        let mut keys3: Vec<Vec<u8>> = Vec::new();
        for i in 0..3000u64 {
            keys3.push([&[0, 0, 0, 9, 0, 0, 0, 0][..], &i.to_be_bytes()].concat());
            keys3.push([&[0, 0, 0, 9, 0, 0, 0, 2][..], &[0; 16], &[(3000 - i) as u8]].concat());
            keys3.push([&[0, 0, 0, 9, 0, 0, 0, 1][..], &next().to_be_bytes(), &i.to_be_bytes()].concat());
        }
        let mut want = keys3.clone();
        want.sort();
        super::sort_by_key_after(&mut keys3, 0, |k| k.as_slice());
        assert_eq!(keys3, want);
    }
}
