//! The cumulative statistics system (Postgres's pgstat): the counters of tables, indexes,
//! functions and the database that the pg_stat_* views show.
//!
//! As in Postgres, a backend counts into its own pending entries (`Pending`, in the
//! session), the transactional counts (rows inserted, updated, deleted, truncations) per
//! subtransaction level (`XactStats`, in the transaction), and flushes them into the
//! database's shared entries (`Shared`) when its transaction ends
//! (AtEOXact_PgStat + pgstat_report_stat). VACUUM and ANALYZE report into the shared
//! entries directly. Readers see the shared entries under stats_fetch_consistency: as they
//! are (none), each entry as first read in the transaction (cache), or a snapshot of all of
//! them taken at the first read (snapshot).

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub mod file;

/// How a client backend's session ends (SessionEndType): a Terminate message (not
/// counted), the client gone without one, a FATAL error, or a termination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionEnd {
    #[default]
    Normal,
    ClientEof,
    Fatal,
    Killed,
}

/// A table's (or index's) counts a backend has not flushed yet (PgStat_TableCounts).
#[derive(Clone, Copy, Debug, Default)]
pub struct TabCounts {
    pub numscans: i64,
    pub tuples_returned: i64,
    pub tuples_fetched: i64,
    pub tuples_inserted: i64,
    pub tuples_updated: i64,
    pub tuples_deleted: i64,
    pub tuples_hot_updated: i64,
    pub tuples_newpage_updated: i64,
    pub truncdropped: bool,
    pub delta_live_tuples: i64,
    pub delta_dead_tuples: i64,
    pub changed_tuples: i64,
    pub blocks_fetched: i64,
    pub blocks_hit: i64,
}

/// A table's (or index's) shared entry (PgStat_StatTabEntry).
#[derive(Clone, Debug, Default)]
pub struct TabEntry {
    pub numscans: i64,
    pub lastscan: Option<i64>,
    pub tuples_returned: i64,
    pub tuples_fetched: i64,
    pub tuples_inserted: i64,
    pub tuples_updated: i64,
    pub tuples_deleted: i64,
    pub tuples_hot_updated: i64,
    pub tuples_newpage_updated: i64,
    pub live_tuples: i64,
    pub dead_tuples: i64,
    pub mod_since_analyze: i64,
    pub ins_since_vacuum: i64,
    pub blocks_fetched: i64,
    pub blocks_hit: i64,
    pub last_vacuum_time: Option<i64>,
    pub vacuum_count: i64,
    pub last_analyze_time: Option<i64>,
    pub analyze_count: i64,
    pub total_vacuum_time: f64,
    pub total_analyze_time: f64,
    /// What autovacuum's workers did (the auto columns of pg_stat_all_tables).
    pub last_autovacuum_time: Option<i64>,
    pub autovacuum_count: i64,
    pub total_autovacuum_time: f64,
    pub last_autoanalyze_time: Option<i64>,
    pub autoanalyze_count: i64,
    pub total_autoanalyze_time: f64,
}

/// A function's counts (PgStat_FunctionCounts): calls, and times in milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct FuncCounts {
    pub calls: i64,
    pub total_time: f64,
    pub self_time: f64,
}

/// A database's counters (PgStat_StatDBEntry, those kept here).
#[derive(Clone, Debug, Default)]
pub struct DbEntry {
    pub xact_commit: i64,
    pub xact_rollback: i64,
    pub blocks_fetched: i64,
    pub blocks_hit: i64,
    pub tuples_returned: i64,
    pub tuples_fetched: i64,
    pub tuples_inserted: i64,
    pub tuples_updated: i64,
    pub tuples_deleted: i64,
    pub sessions: i64,
    pub parallel_workers_to_launch: i64,
    pub parallel_workers_launched: i64,
    /// Temporary files removed and their bytes (pgstat_report_tempfile).
    pub temp_files: i64,
    pub temp_bytes: i64,
    /// Client backends' time connected, running statements (active, fastpath) and idle in a
    /// transaction block, in microseconds (pgstat_update_dbstats).
    pub session_time: i64,
    pub active_time: i64,
    pub idle_in_transaction_time: i64,
    /// Client backends that ended by the client going away without a Terminate message, by
    /// a FATAL error, and terminated (pg_terminate_backend, a fast shutdown)
    /// (pgstat_report_disconnect).
    pub sessions_abandoned: i64,
    pub sessions_fatal: i64,
    pub sessions_killed: i64,
    pub stat_reset: Option<i64>,
}

/// The cluster's fixed-numbered statistics (WAL, checkpointer, I/O, SLRU and their reset
/// times) and its WAL position: one per cluster (`Cluster`'s, set on every database it
/// opens), so every database's sessions read and count the same ones, as in PostgreSQL.
#[derive(Clone, Debug, Default)]
pub struct Fixed {
    /// The cluster's WAL positions (`repl::lsn`), when the engine has them: the position
    /// is theirs, persisted ahead and shared with the change stream.
    pub wal: Option<std::sync::Arc<crate::repl::lsn::WalPos>>,
    /// Reset times of the fixed-numbered statistics: archiver, bgwriter, checkpointer,
    /// io, recovery_prefetch, wal, and `slru:<name>`.
    pub resets: HashMap<String, i64>,
    /// When the statistics were last discarded (a start after a crash, or without a
    /// statistics file): the reset time of those not reset since. None: this server's start.
    pub since: Option<i64>,
    pub checkpoints_requested: i64,
    pub checkpoints_performed: i64,
    /// pg_stat_checkpointer's buffers_written, write_time and sync_time (milliseconds): what
    /// the checkpoints' flushes wrote, in 8 kB blocks of table files, and how long writing and
    /// syncing took (`checkpoint_io`).
    pub checkpoint_io: [i64; 3],
    /// The shutdown checkpoint's start while it runs: the statistics file, written inside
    /// it, has what it did until then (`saved`).
    pub shutdown_checkpoint: Option<(crate::storage::fileio::FileIo, Instant)>,
    /// pg_stat_bgwriter's buffers_alloc: blocks the backends' queries read from table files
    /// into the block cache (8 kB each, `count_reads`).
    pub buffers_alloc: i64,
    pub wal_records: i64,
    pub wal_bytes: i64,
    /// pg_stat_io counts by (backend type, object, context, operation).
    pub io: super::fasthash::HashMap<IoKey, i64>,
    /// pg_stat_slru's blks_zeroed, by SLRU name (the notify queue's pages as NOTIFYs
    /// commit).
    pub slru_zeroed: HashMap<String, i64>,
    /// The WAL position the cluster started at (`wal_lsn`).
    pub lsn_base: u64,
    /// Where this run's WAL began: the first checkpoint's distance counts from it.
    pub start_lsn: u64,
    /// WAL bytes written since then (as pg_stat_wal's wal_bytes, but never reset).
    pub wal_written: u64,
    /// The last checkpoint: its record's and its redo's WAL positions and its time (None:
    /// the one the cluster started from).
    pub checkpoint: Option<(u64, u64, i64)>,
    /// CheckPointDistanceEstimate (bytes), for log_checkpoints' estimate.
    pub distance_estimate: f64,
    /// Backups in progress (pg_backup_start), by the backend running each.
    pub backups: HashMap<i32, Backup>,
}

/// A base backup a backend started (pg_backup_start), until it stops it.
#[derive(Clone, Debug)]
pub struct Backup {
    pub label: String,
    /// Its start (the checkpoint's redo) and checkpoint record's positions, and its time.
    pub start: u64,
    pub checkpoint: u64,
    pub time: i64,
}

/// The bytes of a checkpoint's two records (`Fixed::checkpoint_at`).
const SHUTDOWN_RECORDS: u64 = 0x58 + 122;

/// wal_segment_size.
pub const WAL_SEGMENT_SIZE: u64 = 16 * 1024 * 1024;
/// A segment's long page header: its first record follows it.
const SEGMENT_HEADER: u64 = 0x28;

/// A cluster's `Fixed` statistics, shared by its databases.
pub type ClusterStats = std::sync::Arc<parking_lot::Mutex<Fixed>>;

/// The WAL position a new cluster's first record follows (initdb's checkpoint: the start of
/// the second segment, as pg_control_checkpoint reports it before any checkpoint here).
pub const INITDB_LSN: u64 = 16 * 1024 * 1024 + 0x28;

impl Fixed {
    /// A cluster's statistics, its WAL resuming after `lsn` (where it was at shutdown; 0:
    /// a new cluster): at the next segment, as after a restart's checkpoint.
    pub fn starting_at(lsn: u64) -> ClusterStats {
        const SEG: u64 = 16 * 1024 * 1024;
        let base = if lsn <= INITDB_LSN { INITDB_LSN } else { (lsn / SEG + 1) * SEG + 0x28 };
        std::sync::Arc::new(parking_lot::Mutex::new(Fixed { lsn_base: base, ..Fixed::default() }))
    }

    /// pg_current_wal_lsn: where the next WAL record goes.
    pub fn wal_lsn(&self) -> u64 {
        match &self.wal {
            Some(w) => w.current(),
            None => self.lsn_base.max(INITDB_LSN) + self.wal_written,
        }
    }

    /// pg_stat_wal counts `records` records of `bytes` bytes (the position moved as they
    /// were written: `advance`).
    pub fn add_wal(&mut self, records: i64, bytes: i64) {
        self.wal_records += records;
        self.wal_bytes += bytes;
    }

    /// A transaction's `bytes` of WAL are written: the position moves past them.
    pub fn advance(&mut self, bytes: i64) {
        match &self.wal {
            Some(w) => {
                if bytes > 0 {
                    w.skip(bytes as u64);
                }
            }
            None => self.wal_written += bytes.max(0) as u64,
        }
    }

    /// One record of `bytes` bytes written now: where it starts (past a segment's header,
    /// at a segment's start) and ends.
    pub fn write_record(&mut self, bytes: u64) -> (u64, u64) {
        if self.wal_lsn().is_multiple_of(WAL_SEGMENT_SIZE) {
            self.advance(SEGMENT_HEADER as i64);
        }
        let at = self.wal_lsn();
        self.add_wal(1, bytes as i64);
        self.advance(bytes as i64);
        (at, at + bytes)
    }

    /// pg_switch_wal (RequestXLogSwitch): a switch record ends the segment, and the WAL
    /// goes on at the next one; its end (or, at a segment's start already, that position).
    pub fn switch(&mut self) -> u64 {
        let at = self.wal_lsn();
        if at.is_multiple_of(WAL_SEGMENT_SIZE) {
            return at;
        }
        let (_, end) = self.write_record(24);
        self.advance((end.next_multiple_of(WAL_SEGMENT_SIZE) - end) as i64);
        end
    }

    /// A checkpoint at `time`: its redo point, a running-transactions record, then its own
    /// record. Returns the redo and the checkpoint record's positions.
    pub fn checkpoint_at(&mut self, time: i64) -> (u64, u64) {
        // (SHUTDOWN_RECORDS: these two's bytes.)
        let (redo, _) = self.write_record(0x58);
        let (ckpt, _) = self.write_record(122);
        self.checkpoint = Some((ckpt, redo, time));
        (redo, ckpt)
    }
}

/// The shared statistics of a database (and, through `fixed`, the cluster's fixed ones).
#[derive(Clone, Debug, Default)]
pub struct Shared {
    pub tables: HashMap<u32, TabEntry>,
    /// The catalog version whose dropped relations' and functions' entries were last
    /// removed (`end_xact`).
    pub pruned_at: u64,
    /// That catalog (the next prune looks at what changed since).
    pub pruned: Option<std::sync::Arc<crate::catalog::Catalog>>,
    pub funcs: HashMap<u32, FuncCounts>,
    pub db: DbEntry,
    /// Database 0: shared relations' counts.
    pub shared_db: DbEntry,
    /// The cluster's fixed-numbered statistics (locked after this database's).
    pub fixed: ClusterStats,
    /// Backends' counts kept unflushed when they went idle, by process id: each backend's
    /// own slot (`UnflushedSlot`), registered the first time it keeps counts, so a backend
    /// keeping counts at each transaction's end or marking itself busy at each statement
    /// locks its slot, not these statistics (PostgreSQL's pending counts are backend-local).
    pub unflushed: HashMap<i32, UnflushedSlot>,
    /// Relations rewritten (new files) since they were last read: a scan reads them in.
    pub cold: std::collections::HashSet<u32>,
    /// User tables whose modification counters (n_mod_since_analyze, n_ins_since_vacuum,
    /// n_dead_tup) moved since autovacuum last looked at the database.
    pub av_changed: std::collections::HashSet<u32>,
    /// The autovacuum launcher (when the database has one), and the time of the changes it
    /// has been told about (a visit is due then).
    pub av: Option<crate::autovacuum::Hook>,
    pub av_noted: Option<Instant>,
}

/// A pg_stat_io cell: (backend type, object, context, operation).
pub type IoKey = (&'static str, &'static str, &'static str, &'static str);

impl Shared {
    fn table(&mut self, oid: u32) -> &mut TabEntry {
        self.tables.entry(oid).or_default()
    }
}

/// A transactional count level of a table (PgStat_TableXactStatus).
#[derive(Clone, Copy, Debug, Default)]
struct Trans {
    nest: usize,
    inserted: i64,
    updated: i64,
    deleted: i64,
    truncdropped: bool,
    inserted_pre: i64,
    updated_pre: i64,
    deleted_pre: i64,
}

impl Trans {
    /// save_truncdrop_counters.
    fn save_truncdrop(&mut self, is_drop: bool) {
        if !self.truncdropped || is_drop {
            self.inserted_pre = self.inserted;
            self.updated_pre = self.updated;
            self.deleted_pre = self.deleted;
            self.truncdropped = true;
        }
    }

    /// restore_truncdrop_counters.
    fn restore_truncdrop(&mut self) {
        if self.truncdropped {
            self.inserted = self.inserted_pre;
            self.updated = self.updated_pre;
            self.deleted = self.deleted_pre;
        }
    }
}

/// A transaction's transactional counts, per table and subtransaction level, and the
/// counts its aborted subtransactions left (applied with the rest at its end).
#[derive(Clone, Debug, Default)]
pub struct XactStats {
    /// (A table's levels inline: one, the top, for all but a subtransaction's changes.)
    levels: HashMap<u32, smallvec::SmallVec<[Trans; 1]>>,
    done: HashMap<u32, TabCounts>,
    /// The WAL records its row changes logged.
    wal_records: i64,
    /// A multi-insert COPY's rows stored since its buffer was last flushed, per table
    /// (`hold_inserts`): counted at the flush, or never if the buffer is lost.
    held: Option<Vec<(u32, i64)>>,
}

impl XactStats {
    /// The table's count level for subtransaction nesting level `nest` (1: the top).
    fn level(&mut self, rel: u32, nest: usize) -> &mut Trans {
        let v = self.levels.entry(rel).or_default();
        if v.last().is_none_or(|t| t.nest < nest) {
            v.push(Trans {
                nest,
                ..Default::default()
            });
        }
        v.last_mut().unwrap()
    }

    pub fn count_insert(&mut self, rel: u32, nest: usize, n: i64) {
        self.level(rel, nest).inserted += n;
        self.wal_records += n;
    }

    pub fn count_update(&mut self, rel: u32, nest: usize) {
        self.level(rel, nest).updated += 1;
        self.wal_records += 1;
    }

    pub fn count_delete(&mut self, rel: u32, nest: usize, n: i64) {
        self.level(rel, nest).deleted += n;
        self.wal_records += n;
    }

    /// pgstat_count_truncate.
    pub fn count_truncate(&mut self, rel: u32, nest: usize) {
        let t = self.level(rel, nest);
        t.save_truncdrop(false);
        t.inserted = 0;
        t.updated = 0;
        t.deleted = 0;
    }

    /// pgstat_drop_relation: the transaction's counts of a dropped table are forgotten
    /// (back if the drop rolls back).
    pub fn count_drop(&mut self, rel: u32, nest: usize) {
        let t = self.level(rel, nest);
        t.save_truncdrop(true);
        t.inserted = 0;
        t.updated = 0;
        t.deleted = 0;
    }

    /// The live (not yet ended) levels' counts of a table: (inserted, updated, deleted).
    pub fn live(&self, rel: u32) -> (i64, i64, i64) {
        self.levels.get(&rel).map_or((0, 0, 0), |v| {
            v.iter().fold((0, 0, 0), |a, t| {
                (a.0 + t.inserted, a.1 + t.updated, a.2 + t.deleted)
            })
        })
    }

    /// The counts aborted subtransactions left on a table.
    pub fn done(&self, rel: u32) -> Option<&TabCounts> {
        self.done.get(&rel)
    }

    /// The dead tuples aborted subtransactions left on a table.
    pub fn aborted_dead(&self, rel: u32) -> i64 {
        self.done.get(&rel).map_or(0, |c| c.delta_dead_tuples)
    }

    /// AtEOSubXact_PgStat_Relations: subtransaction level `nest` ends.
    pub fn end_subxact(&mut self, nest: usize, commit: bool) {
        for (rel, v) in self.levels.iter_mut() {
            let Some(top) = v.last() else { continue };
            if top.nest != nest {
                continue;
            }
            let mut t = v.pop().unwrap();
            if commit {
                match v.last_mut() {
                    Some(up) if up.nest == nest - 1 => {
                        if t.truncdropped {
                            up.save_truncdrop(false);
                            up.inserted = t.inserted;
                            up.updated = t.updated;
                            up.deleted = t.deleted;
                        } else {
                            up.inserted += t.inserted;
                            up.updated += t.updated;
                            up.deleted += t.deleted;
                        }
                    }
                    _ => {
                        t.nest = nest - 1;
                        v.push(t);
                    }
                }
            } else {
                t.restore_truncdrop();
                let d = self.done.entry(*rel).or_default();
                d.tuples_inserted += t.inserted;
                d.tuples_updated += t.updated;
                d.tuples_deleted += t.deleted;
                d.delta_dead_tuples += t.inserted + t.updated;
            }
        }
        self.levels.retain(|_, v| !v.is_empty());
    }

    /// AtEOXact_PgStat_Relations: the counts the transaction leaves, by table.
    /// (By table, inline: a short transaction's few tables need no map of their own.)
    pub fn end_xact(mut self, commit: bool) -> smallvec::SmallVec<[(u32, TabCounts); 4]> {
        // Subtransactions still open end with it.
        let depth = self
            .levels
            .values()
            .filter_map(|v| v.last().map(|t| t.nest))
            .max()
            .unwrap_or(1);
        for nest in (2..=depth).rev() {
            self.end_subxact(nest, commit);
        }
        let mut out: smallvec::SmallVec<[(u32, TabCounts); 4]> = std::mem::take(&mut self.done).into_iter().collect();
        for (rel, v) in self.levels {
            if v.is_empty() {
                continue;
            }
            let at = match out.iter().position(|(r, _)| *r == rel) {
                Some(at) => at,
                None => {
                    out.push((rel, TabCounts::default()));
                    out.len() - 1
                }
            };
            for mut t in v {
                let c = &mut out[at].1;
                if !commit {
                    t.restore_truncdrop();
                }
                c.tuples_inserted += t.inserted;
                c.tuples_updated += t.updated;
                c.tuples_deleted += t.deleted;
                if commit {
                    c.truncdropped = t.truncdropped;
                    if t.truncdropped {
                        c.delta_live_tuples = 0;
                        c.delta_dead_tuples = 0;
                    }
                    c.delta_live_tuples += t.inserted - t.deleted;
                    c.delta_dead_tuples += t.updated + t.deleted;
                    c.changed_tuples += t.inserted + t.updated + t.deleted;
                } else {
                    c.delta_dead_tuples += t.inserted + t.updated;
                }
            }
        }
        out
    }
}

/// How readers see the shared statistics (stats_fetch_consistency).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Consistency {
    None,
    #[default]
    Cache,
    Snapshot,
}

/// What a reader fetched (the snapshot or cache of stats_fetch_consistency).
#[derive(Clone, Debug, Default)]
struct Fetched {
    tables: HashMap<u32, Option<TabEntry>>,
    funcs: HashMap<u32, Option<FuncCounts>>,
    db: Option<DbEntry>,
    /// The SLRUs' counts, copied when first read.
    slru: Option<HashMap<String, i64>>,
}

/// Raw backend metadata, before applying the reader's current privileges. Wait events
/// and parallel leaders come from the live process, as in pg_stat_get_activity.
#[derive(Clone, Debug)]
pub(crate) struct BackendStatus {
    pub activity: crate::session::state::Activity,
    pub dbid: Option<u32>,
    pub userid: Option<u32>,
    pub query_id: Option<i64>,
    pub progress: Option<(&'static str, u32, [i64; 20])>,
}

/// A backend's pending (not yet flushed) counts, and its view of the shared ones.
#[derive(Debug, Default)]
pub struct Pending {
    /// The backend's own I/O counts (pg_stat_get_backend_io), never flushed away.
    pub io: super::fasthash::HashMap<IoKey, i64>,
    /// The latest I/O counted, still adding up (`count_io`): not yet in `io` or the
    /// shared counts.
    pub io_run: Option<(IoKey, i64)>,
    /// The backend's own WAL (pg_stat_get_backend_wal): records and bytes.
    pub wal: (i64, i64),
    pub tabs: super::fasthash::HashMap<u32, TabCounts>,
    /// Relations whose shared entry this backend made or found (`ensure`), while the
    /// database's statistics were pruned last at `ensured_at` (`Database::pgstat_pruned_at`):
    /// only a prune removes entries, so until the next one these need no look under the lock
    /// every session shares (`tabs` empties at every report).
    ensured: super::fasthash::HashSet<u32>,
    ensured_at: u64,
    /// Tuples returned and fetched and blocks read by scans of one relation in a row
    /// (`count_returned`, `count_fetched`, `count_blocks`: a row at a time), not yet in
    /// `tabs` (`flush_returned`).
    returned_run: Option<(u32, [i64; 3])>,
    pub funcs: HashMap<u32, FuncCounts>,
    /// New sessions to count in the database's entry.
    pub sessions: i64,
    /// A client backend's (pgstat_should_report_connstat): when its session time was last
    /// counted (its start, then each flush; 0: another kind of backend).
    session_from: i64,
    /// Microseconds active and idle in a transaction block since the last report
    /// (pgStatActiveTime, pgStatTransactionIdleTime).
    pub conn_times: (i64, i64),
    /// How the session ends (pgStatSessionEndCause), and once it has: abandoned, fatal,
    /// killed (one of them 1), and `ending` (its last report flushes whatever it has).
    end: SessionEnd,
    ended: [i64; 3],
    ending: bool,
    /// Parallel workers the backend's queries planned and launched
    /// (pgstat_update_parallel_workers_stats).
    pub parallel_workers: (i64, i64),
    /// Transactions ended since the last report.
    xact_commit: i64,
    xact_rollback: i64,
    /// WAL records, bytes and transactions writing them since the last report.
    wal_pending: (i64, i64, i64),
    /// SLRU pages zeroed since the last report, by SLRU.
    slru_zeroed: HashMap<String, i64>,
    /// The tables a running statement's parallel workers each read whole beside the
    /// leader (`Whole`; empty: none), and the rows counted for those workers so far, by
    /// table: not the backend's own counts (pg_stat_xact_*_tables doesn't show them); they
    /// go to the shared statistics when the workers exit (`end_whole`).
    whole: Vec<Whole>,
    whole_rows: Vec<(u32, i64)>,
    /// pg_stat_force_next_flush was called.
    force_next: bool,
    /// pgstat_report_stat's last_flush and pending_since.
    last_flush: Option<Instant>,
    pending_since: Option<Instant>,
    /// Counts are kept unflushed in `slot`.
    parked: bool,
    /// Its slot in `Shared::unflushed`, once registered.
    slot: Option<UnflushedSlot>,
    /// The idle timeout autovacuum was last told about (`note_autovacuum`): told once per
    /// timeout, not at every transaction's end.
    noted_due: Option<Instant>,
    /// A snapshot (snapshot mode, with its time) or the entries read (cache mode).
    snapshot: Option<(i64, Box<Shared>)>,
    cache: Fetched,
    pub(crate) backends: Option<Vec<BackendStatus>>,
    consistency_generation: u64,
}

impl Pending {
    /// A new backend's: its session counts once flushed.
    pub fn new_session() -> Pending {
        Pending {
            sessions: 1,
            session_from: now(),
            ..Default::default()
        }
    }

    /// Not a client backend (an autovacuum worker): no session, its times uncounted.
    pub fn not_a_session(&mut self) {
        self.sessions = 0;
        self.session_from = 0;
    }

    pub fn tab(&mut self, rel: u32) -> &mut TabCounts {
        self.flush_returned();
        self.tabs.entry(rel).or_default()
    }

    /// `returned_run` into `tabs`: before anything reads them.
    pub fn flush_returned(&mut self) {
        if let Some((rel, [returned, fetched, blocks])) = self.returned_run.take() {
            // (A table every process of a Gather's part reads whole: the rows this one
            // scan read are each worker's too, and the leader's only if it takes part.)
            let returned = match self.whole.iter().rev().find(|w| w.rel == rel) {
                Some(w) if returned > 0 => {
                    let (leader, each) = (w.leader, returned * w.workers);
                    match self.whole_rows.iter_mut().find(|r| r.0 == rel) {
                        Some(r) => r.1 += each,
                        None => self.whole_rows.push((rel, each)),
                    }
                    if leader { returned } else { 0 }
                }
                _ => returned,
            };
            let t = self.tabs.entry(rel).or_default();
            t.tuples_returned += returned;
            t.tuples_fetched += fetched;
            t.blocks_fetched += blocks;
            t.blocks_hit += blocks;
        }
    }

    /// pgstat_clear_snapshot.
    pub fn clear_snapshot(&mut self) {
        self.backends = None;
        self.snapshot = None;
        self.cache = Fetched::default();
    }

    /// GUC assignments invalidate both snapshots on the next cumulative fetch, even if
    /// no cumulative entry has been fetched yet. Backend-status reads do not consume it.
    fn prepare_snapshot(&mut self, generation: u64) {
        if self.consistency_generation != generation {
            self.clear_snapshot();
            self.consistency_generation = generation;
        }
    }

    /// The snapshot's time (snapshot mode), after a change of mode drops what was held.
    pub fn snapshot_timestamp(&mut self, generation: u64) -> Option<i64> {
        self.prepare_snapshot(generation);
        self.snapshot.as_ref().map(|(ts, _)| *ts)
    }
}

/// Explicit pg_stat_clear_snapshot also consumes a pending GUC-triggered clear.
pub fn clear_snapshot(sess: &crate::session::state::SessionState) {
    let mut p = sess.pgstat.borrow_mut();
    p.clear_snapshot();
    p.consistency_generation = sess.settings.borrow().stats_fetch_generation();
}

/// Apply a deferred GUC reset before fetching cumulative backend/fixed statistics.
pub(crate) fn prepare_snapshot(ctx: &ExecCtx) {
    ctx.sess.pgstat.borrow_mut().prepare_snapshot(ctx.sess.settings.borrow().stats_fetch_generation());
}

/// The shared catalogs, their TOAST tables and indexes (relisshared): their counts are
/// database 0's.
const SHARED_RELS: &[u32] = &[
    1260, 1261, 1262, 1213, 1214, 2396, 2964, 3592, 6000, 6100, 6243, 2671, 2672, 2676, 2677,
    2694, 2695, 2697, 2698, 2965, 2966, 2967, 3593, 4060, 4061, 4175, 4176, 4177, 4178, 4181,
    4182, 4183, 4184, 4185, 4186, 6001, 6002, 6114, 6115, 6244, 6245, 6246, 6247, 1232, 1233,
    2397, 3594, 4060,
];

/// Whether `rel` is a shared catalog (or its TOAST table or index).
pub fn is_shared(rel: u32) -> bool {
    SHARED_RELS.contains(&rel)
}

/// The current time as a timestamptz.
pub fn now() -> i64 {
    crate::types::datetime::Clock::system().now()
}

use super::ExecCtx;

fn consistency(ctx: &ExecCtx) -> Consistency {
    match ctx.sess.settings.borrow().stats_fetch_consistency() {
        0 => Consistency::None,
        2 => Consistency::Snapshot,
        _ => Consistency::Cache,
    }
}

/// Whether track_counts is on.
fn counting(ctx: &ExecCtx) -> bool {
    ctx.sess.settings.borrow().track_counts()
}

/// Run `f` on the shared entries as a reader sees them under stats_fetch_consistency
/// (building the snapshot, or, in cache mode, reading the entry the transaction cached:
/// `cached` finds it, `cache` copies it from the shared entries and returns it). A cached
/// entry is read without the shared lock, and only that entry: a scan of pg_stat_*_tables
/// reads each table's once per column, not every cached one (it copied them all per call,
/// 147 s over 10,000 tables).
fn read<T>(
    ctx: &ExecCtx,
    f: impl Fn(&Shared) -> T,
    cached: impl FnOnce(&Fetched) -> Option<T>,
    cache: impl FnOnce(&mut Fetched, &Shared) -> T,
) -> T {
    let mode = consistency(ctx);
    let mut p = ctx.sess.pgstat.borrow_mut();
    p.prepare_snapshot(ctx.sess.settings.borrow().stats_fetch_generation());
    match mode {
        Consistency::None => f(&shared(&ctx.sess.db)),
        Consistency::Snapshot => {
            if p.snapshot.is_none() {
                let mut s = shared(&ctx.sess.db).clone();
                // (The cluster's fixed statistics too, as they are now.)
                let copy = s.fixed.lock().clone();
                s.fixed = std::sync::Arc::new(parking_lot::Mutex::new(copy));
                p.snapshot = Some((now(), Box::new(s)));
            }
            f(&p.snapshot.as_ref().unwrap().1)
        }
        Consistency::Cache => {
            if let Some(v) = cached(&p.cache) {
                return v;
            }
            let shared = shared(&ctx.sess.db);
            cache(&mut p.cache, &shared)
        }
    }
}

/// A table's (or index's) shared entry as the reader sees it.
pub fn fetch_table(ctx: &ExecCtx, rel: u32) -> Option<TabEntry> {
    read(
        ctx,
        |s| s.tables.get(&rel).cloned(),
        |c| c.tables.get(&rel).cloned(),
        |c, s| c.tables.entry(rel).or_insert_with(|| s.tables.get(&rel).cloned()).clone(),
    )
}

/// A function's shared entry as the reader sees it.
pub fn fetch_function(ctx: &ExecCtx, func: u32) -> Option<FuncCounts> {
    read(
        ctx,
        |s| s.funcs.get(&func).copied(),
        |c| c.funcs.get(&func).copied(),
        |c, s| *c.funcs.entry(func).or_insert_with(|| s.funcs.get(&func).copied()),
    )
}

/// The database's entry as the reader sees it (database 0: shared relations').
pub fn fetch_db(ctx: &ExecCtx, db: u32) -> Option<DbEntry> {
    prepare_snapshot(ctx);
    let mine = ctx.sess.db.oid;
    if db != mine && db != 0 {
        // Another database's: as its entry is now (one without an entry counts nothing).
        return Some(ctx.sess.cluster.db_stats(db).unwrap_or_default());
    }
    if db == 0 {
        return Some(shared(&ctx.sess.db).shared_db.clone());
    }
    Some(read(
        ctx,
        |s| s.db.clone(),
        |c| c.db.clone(),
        |c, s| c.db.get_or_insert_with(|| s.db.clone()).clone(),
    ))
}

/// pg_stat_slru's counts as the reader sees them: the fixed-numbered statistics are part
/// of a snapshot (snapshot mode), or copied once per transaction when first read (cache
/// mode: pgstat_snapshot_fixed), or read as they are (none).
pub fn fetch_slru(ctx: &ExecCtx) -> HashMap<String, i64> {
    let mode = consistency(ctx);
    if mode == Consistency::Cache {
        let mut p = ctx.sess.pgstat.borrow_mut();
        p.prepare_snapshot(ctx.sess.settings.borrow().stats_fetch_generation());
        if p.cache.slru.is_none() {
            p.cache.slru = Some(shared(&ctx.sess.db).fixed.lock().slru_zeroed.clone());
        }
        return p.cache.slru.clone().unwrap_or_default();
    }
    read(ctx, |s| s.fixed.lock().slru_zeroed.clone(), |_| None, |_, s| s.fixed.lock().slru_zeroed.clone())
}

/// The fixed-numbered statistics and other cluster-wide values (no snapshot).
pub fn with_shared<T>(ctx: &ExecCtx, f: impl FnOnce(&mut Fixed) -> T) -> T {
    prepare_snapshot(ctx);
    flush_io(ctx.sess);
    let fixed = shared(&ctx.sess.db).fixed.clone();
    f(&mut fixed.lock())
}

/// Database `db`'s own entry, with its idle backends' counts flushed.
pub fn db_entry(db: &crate::txn::Database) -> DbEntry {
    shared(db).db.clone()
}

/// When a relation of `db` was last scanned, as pg_stat_all_tables and pg_stat_all_indexes say (last_seq_scan, last_idx_scan).
pub fn last_scans(db: &crate::txn::Database) -> HashMap<u32, i64> {
    shared(db).tables.iter().filter_map(|(r, e)| Some((*r, e.lastscan?))).collect()
}

/// The cluster's fixed statistics database `db` counts into.
pub fn fixed(db: &crate::txn::Database) -> ClusterStats {
    db.pgstat.lock().fixed.clone()
}

/// The cluster's WAL position now (pg_current_wal_lsn).
pub fn wal_lsn(db: &crate::txn::Database) -> u64 {
    fixed(db).lock().wal_lsn()
}

// ── counting ──

/// The relation gets its shared entry when the backend first counts for it
/// (pgstat_prep_pending_entry).
fn ensure(ctx: &ExecCtx, rel: u32) {
    let pruned_at = ctx.sess.db.pgstat_pruned_at.load(std::sync::atomic::Ordering::Acquire);
    {
        let mut p = ctx.sess.pgstat.borrow_mut();
        if p.ensured_at != pruned_at {
            p.ensured.clear();
            p.ensured_at = pruned_at;
        }
        if p.ensured.contains(&rel) {
            p.tab(rel);
            return;
        }
        if p.tabs.contains_key(&rel) {
            return;
        }
    }
    ctx.sess.db.pgstat.lock().tables.entry(rel).or_default();
    let mut p = ctx.sess.pgstat.borrow_mut();
    p.ensured.insert(rel);
    p.tab(rel);
}

/// A sequential scan of `rel` started (pgstat_count_heap_scan).
pub fn count_seqscan(ctx: &ExecCtx, rel: u32) {
    if counting(ctx) {
        ensure(ctx, rel);
        let mut p = ctx.sess.pgstat.borrow_mut();
        // (A scan only a Gather's workers run, each its own: theirs, counted at their
        // launch; the leader, taking no part, starts none.)
        if p.whole.iter().rev().find(|w| w.rel == rel).is_some_and(|w| !w.leader) {
            return;
        }
        p.tab(rel).numscans += 1;
    }
}

/// A table every process running a Gather's part reads whole (a plain Seq Scan below a
/// Hash that isn't parallel): the `workers` launched for the part each read what the
/// executor's one scan of it reads; `leader`: the leader takes part, so that scan's counts
/// are its own too (else they are the workers' alone).
#[derive(Clone, Copy, Debug)]
pub struct Whole {
    pub rel: u32,
    pub leader: bool,
    pub workers: i64,
}

/// Parallel workers started `n` sequential scans of `rel` (each its own
/// pgstat_count_heap_scan): straight into the shared statistics, as the workers report
/// them at their exit, before the leader's statement ends and not among the leader's own
/// counts.
pub fn count_worker_scans(ctx: &ExecCtx, rel: u32, n: i64) {
    if n > 0 && counting(ctx) {
        ensure(ctx, rel);
        let mut s = ctx.sess.db.pgstat.lock();
        let e = s.table(rel);
        e.numscans += n;
        e.lastscan = Some(now());
    }
}

/// A statement's Gathers start with these tables read whole by each process (`Whole`),
/// after those of a statement it runs inside (a function's query): how many there were, for
/// `end_whole`.
pub fn begin_whole(sess: &crate::session::state::SessionState, whole: Vec<Whole>) -> usize {
    let had = sess.pgstat.borrow().whole.len();
    if whole.is_empty() || !sess.settings.borrow().track_counts() {
        return had;
    }
    let mut p = sess.pgstat.borrow_mut();
    // (Rows counted before belong to none of these workers.)
    p.flush_returned();
    p.whole.extend(whole);
    had
}

/// The statement's workers exit (`keep`: `begin_whole`'s count): scans from here on are the
/// backend's own again, and once no statement has workers the rows counted for them go to
/// the shared statistics.
pub fn end_whole(sess: &crate::session::state::SessionState, keep: usize) {
    let Ok(mut p) = sess.pgstat.try_borrow_mut() else { return };
    if p.whole.len() <= keep && (keep > 0 || p.whole_rows.is_empty()) {
        return;
    }
    p.flush_returned();
    p.whole.truncate(keep);
    if keep > 0 {
        return;
    }
    let rows = std::mem::take(&mut p.whole_rows);
    drop(p);
    if rows.is_empty() {
        return;
    }
    // (Not of a table dropped since: its entry stays gone, as `flush` leaves it.)
    let cat = sess.db.catalog();
    let mut s = sess.db.pgstat.lock();
    for (rel, n) in rows {
        if rel < crate::catalog::FIRST_USER_OID || in_catalog(&cat, rel) {
            s.table(rel).tuples_returned += n;
        }
    }
}

/// A query ran with parallel workers: those it meant to launch and those it did.
pub fn count_parallel_workers(ctx: &ExecCtx, to_launch: i64, launched: i64) {
    let mut p = ctx.sess.pgstat.borrow_mut();
    p.parallel_workers.0 += to_launch;
    p.parallel_workers.1 += launched;
}

/// An index scan of index `ix` started (pgstat_count_index_scan).
pub fn count_index_scan(ctx: &ExecCtx, ix: u32) {
    if counting(ctx) {
        ensure(ctx, ix);
        ctx.sess.pgstat.borrow_mut().tab(ix).numscans += 1;
    }
}

/// Whether a scan starting now counts (track_counts): the per-tuple counts below are
/// made only when it does.
pub fn scan_counts(ctx: &ExecCtx) -> bool {
    counting(ctx)
}

/// Tuples a scan of `rel` returned (pgstat_count_heap_getnext /
/// pgstat_count_index_tuples).
pub fn count_returned(ctx: &ExecCtx, rel: u32, n: i64) {
    count_run(ctx, rel, [n, 0, 0]);
}

/// `n` added to `rel`'s counts in a row (`Pending::returned_run`).
fn count_run(ctx: &ExecCtx, rel: u32, n: [i64; 3]) {
    if n.iter().any(|&c| c > 0) {
        let mut p = ctx.sess.pgstat.borrow_mut();
        match &mut p.returned_run {
            Some((r, c)) if *r == rel => {
                for (c, n) in c.iter_mut().zip(n) {
                    *c += n;
                }
            }
            _ => {
                p.flush_returned();
                p.returned_run = Some((rel, n));
            }
        }
    }
}

/// An index scan's tuple: returned and fetched through `rel`, and a block of it read.
pub fn count_index_tuple(ctx: &ExecCtx, rel: u32) {
    count_run(ctx, rel, [1, 1, 1]);
}

/// Heap tuples fetched through `rel` (an index, or a table by a bitmap scan)
/// (pgstat_count_heap_fetch).
pub fn count_fetched(ctx: &ExecCtx, rel: u32, n: i64) {
    count_run(ctx, rel, [0, n, 0]);
}

/// Blocks of `rel` read (all hits here: everything is in memory).
pub fn count_blocks(ctx: &ExecCtx, rel: u32, n: i64) {
    count_run(ctx, rel, [0, 0, n]);
}

fn nest(ctx: &ExecCtx) -> usize {
    ctx.txn.borrow().savepoint_depth() + 1
}

pub fn count_insert(ctx: &ExecCtx, rel: u32, n: i64) {
    if counting(ctx) {
        ensure(ctx, rel);
        let nest = nest(ctx);
        ctx.txn.borrow_mut().pgstat.count_insert(rel, nest, n);
    }
}

/// An updated row (pgstat_count_heap_update): HOT and new-page updates aren't
/// transactional counts.
pub fn count_update(ctx: &ExecCtx, rel: u32, hot: bool, newpage: bool) {
    if counting(ctx) {
        ensure(ctx, rel);
        let nest = nest(ctx);
        ctx.txn.borrow_mut().pgstat.count_update(rel, nest);
        let mut p = ctx.sess.pgstat.borrow_mut();
        if hot {
            p.tab(rel).tuples_hot_updated += 1;
        } else if newpage {
            p.tab(rel).tuples_newpage_updated += 1;
        }
    }
}

/// The dead tuples pg_stat counts for `rel` now: its shared entry's, this backend's counts not
/// flushed yet, and the transaction's own (whose dead versions ANALYZE's sample counts too).
/// ANALYZE of a table too big to model reports these as acquire_sample_rows' dead rows.
pub fn dead_now(ctx: &ExecCtx, rel: u32) -> i64 {
    let shared = ctx.sess.db.pgstat.lock().tables.get(&rel).map_or(0, |t| t.dead_tuples);
    let pending = ctx.sess.pgstat.borrow().tabs.get(&rel).map_or(0, |t| t.delta_dead_tuples);
    let txn = ctx.txn.borrow();
    let (_, upd, del) = txn.pgstat.live(rel);
    shared + pending + upd + del + txn.pgstat.aborted_dead(rel)
}

/// Dead tuples of `rel` an on-access prune reclaimed (pgstat_update_heap_dead_tuples, from
/// heap_page_prune_opt): not transactional, like PostgreSQL's.
pub fn count_reclaimed(ctx: &ExecCtx, rel: u32, n: u64) {
    if n > 0 && counting(ctx) {
        ensure(ctx, rel);
        ctx.sess.pgstat.borrow_mut().tab(rel).delta_dead_tuples -= n as i64;
    }
}

pub fn count_delete(ctx: &ExecCtx, rel: u32, n: i64) {
    if counting(ctx) {
        ensure(ctx, rel);
        let nest = nest(ctx);
        ctx.txn.borrow_mut().pgstat.count_delete(rel, nest, n);
    }
}

pub fn count_drop(ctx: &ExecCtx, rel: u32) {
    if counting(ctx) {
        let nest = nest(ctx);
        ctx.txn.borrow_mut().pgstat.count_drop(rel, nest);
    }
}

pub fn count_truncate(ctx: &ExecCtx, rel: u32) {
    if counting(ctx) {
        let nest = nest(ctx);
        ctx.txn.borrow_mut().pgstat.count_truncate(rel, nest);
    }
}

/// A function call ended (pgstat_end_function_usage), under track_functions: PL
/// functions unless it's `none`, SQL and C ones only with `all`.
pub fn count_function(ctx: &ExecCtx, func: u32, language: &str, ms: f64) {
    let track = ctx
        .sess
        .settings
        .borrow()
        .get_raw("track_functions")
        .unwrap_or_else(|| "none".into());
    let tracked = match track.as_str() {
        "all" => true,
        "pl" => !matches!(language, "sql" | "c" | "internal"),
        _ => false,
    };
    if !tracked {
        return;
    }
    ctx.sess.db.pgstat.lock().funcs.entry(func).or_default();
    let mut p = ctx.sess.pgstat.borrow_mut();
    let f = p.funcs.entry(func).or_default();
    f.calls += 1;
    f.total_time += ms;
    f.self_time += ms;
}

/// I/O of the client backend (shared buffers are all hits; what the counts compare is
/// that they grow). Counts of one key in a row (a row-at-a-time insert's extends) add up
/// in the backend (`Pending::io_run`) and go into the shared and backend counts together:
/// when another key is counted, before anything reads or resets them (`flush_io`), and at
/// the transaction's end.
pub fn count_io(ctx: &ExecCtx, object: &'static str, context: &'static str, op: &'static str, n: i64) {
    if n <= 0 {
        return;
    }
    let key: IoKey = ("client backend", object, context, op);
    let prev = {
        let mut p = ctx.sess.pgstat.borrow_mut();
        match &mut p.io_run {
            Some((k, c)) if *k == key => {
                *c += n;
                return;
            }
            run => run.replace((key, n)),
        }
    };
    if let Some((k, c)) = prev {
        add_io(ctx.sess, k, c);
    }
}

fn add_io(sess: &crate::session::state::SessionState, key: IoKey, n: i64) {
    *sess.db.pgstat.lock().fixed.lock().io.entry(key).or_default() += n;
    *sess.pgstat.borrow_mut().io.entry(key).or_default() += n;
}

/// The backend's I/O counts still adding up (`count_io`), counted now.
pub fn flush_io(sess: &crate::session::state::SessionState) {
    let run = sess.pgstat.borrow_mut().io_run.take();
    if let Some((k, c)) = run {
        add_io(sess, k, c);
    }
}

/// A multi-insert COPY's stored rows wait to be counted until its buffer is flushed
/// (`count_held`), as heap_multi_insert counts them: `count_stored` holds them until
/// `take_held`.
pub fn hold_inserts(ctx: &ExecCtx) {
    ctx.txn.borrow_mut().pgstat.held.get_or_insert_with(Vec::new);
}

/// Hold a COPY heap insertion until its buffer flushes. Temporary tables count at once.
fn hold_insert(ctx: &ExecCtx, t: &crate::catalog::Table) -> bool {
    if !t.temporary {
        let mut txn = ctx.txn.borrow_mut();
        if let Some(h) = txn.pgstat.held.as_mut() {
            match h.iter_mut().find(|e| e.0 == t.oid) {
                Some(e) => e.1 += 1,
                None => h.push((t.oid, 1)),
            }
            return true;
        }
    }
    false
}

/// An index violation's heap insertion waits for the COPY buffer's flush too.
pub fn count_failed_insert(ctx: &ExecCtx, t: &crate::catalog::Table) {
    if !hold_insert(ctx, t) {
        count_insert(ctx, t.oid, 1);
    }
}

/// A stored row's counts and I/O (`store_inserted`), held until the COPY buffer flushes.
pub fn count_stored(ctx: &ExecCtx, t: &crate::catalog::Table) {
    if !hold_insert(ctx, t) {
        count_insert(ctx, t.oid, 1);
        io_insert(ctx, t, 1, "normal");
    }
}

/// The rows `count_stored` held since `hold_inserts`, per table; holding stops.
pub fn take_held(ctx: &ExecCtx) -> Vec<(u32, i64)> {
    ctx.txn.borrow_mut().pgstat.held.take().unwrap_or_default()
}

/// Held rows' counts go in (their multi-insert buffer was flushed).
pub fn count_held(ctx: &ExecCtx, held: Vec<(u32, i64)>) {
    for (rel, n) in held {
        count_insert(ctx, rel, n);
        count_io(ctx, "relation", "normal", "extends", n);
    }
}

/// The I/O a heap insert of `n` rows into `rel` does: it extends the relation (a
/// temporary one's local buffers, past temp_buffers, evicted and written out).
pub fn io_insert(ctx: &ExecCtx, t: &crate::catalog::Table, n: i64, context: &'static str) {
    let rel = t.oid;
    if !t.temporary {
        count_io(ctx, "relation", context, "extends", n);
        return;
    }
    count_io(ctx, "temp relation", "normal", "extends", n);
    let pages = super::sizing::modelled_blocks(rel, ctx).unwrap_or(0) as i64;
    let buffers = temp_buffers(ctx);
    if pages > buffers {
        count_io(ctx, "temp relation", "normal", "evictions", n);
        count_io(ctx, "temp relation", "normal", "writes", n);
    }
}

/// temp_buffers, in pages.
fn temp_buffers(ctx: &ExecCtx) -> i64 {
    let raw = ctx.sess.settings.borrow().get_raw("temp_buffers").unwrap_or_default();
    let n = raw.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let n: i64 = n.trim().parse().unwrap_or(1024);
    match raw.trim_start_matches(|c: char| c.is_ascii_digit()).trim() {
        "kB" => n / 8,
        "MB" => n * 128,
        "GB" => n * 131072,
        _ => n,
    }
}

/// The I/O of a sequential scan of `pages` pages of `rel`: hits, or reads of a relation
/// rewritten since it was last read (and of a temporary one's pages past temp_buffers).
pub fn io_scan(ctx: &ExecCtx, rel: u32, pages: i64) {
    let temp = ctx.catalog().tables.get(&rel).is_some_and(|t| t.temporary);
    let cold = ctx.sess.db.pgstat.lock().cold.remove(&rel);
    let object = if temp { "temp relation" } else { "relation" };
    if temp {
        let over = pages - temp_buffers(ctx);
        count_io(ctx, object, "normal", "reads", over.max(i64::from(cold)));
        count_io(ctx, object, "normal", "hits", pages - over.max(0));
    } else if cold {
        count_io(ctx, object, "normal", "reads", pages.max(1));
    } else {
        count_io(ctx, object, "normal", "hits", pages.max(1));
    }
}

/// A relation got new files (a rewrite): written out, and read in again by its next scan.
pub fn io_rewrite(ctx: &ExecCtx, rel: u32) {
    let temp = ctx.catalog().tables.get(&rel).is_some_and(|t| t.temporary);
    ctx.sess.db.pgstat.lock().cold.insert(rel);
    if temp {
        count_io(ctx, "temp relation", "normal", "writes", 1);
    } else {
        count_io(ctx, "relation", "normal", "writes", 1);
    }
}

/// pg_stat_reset_backend_stats of this backend.
pub fn reset_backend(ctx: &ExecCtx) {
    flush_io(ctx.sess);
    let mut p = ctx.sess.pgstat.borrow_mut();
    p.io.clear();
    p.wal = (0, 0);
}

// ── reports into the shared entries ──

/// pgstat_report_vacuum.
pub fn report_vacuum(ctx: &ExecCtx, rel: u32, live: i64, dead: i64, ms: f64) {
    if !counting(ctx) {
        return;
    }
    let mut s = ctx.sess.db.pgstat.lock();
    let t = s.table(rel);
    t.live_tuples = live;
    t.dead_tuples = dead;
    t.ins_since_vacuum = 0;
    if ctx.sess.autovacuum.get() {
        t.last_autovacuum_time = Some(now());
        t.autovacuum_count += 1;
        t.total_autovacuum_time += ms;
    } else {
        t.last_vacuum_time = Some(now());
        t.vacuum_count += 1;
        t.total_vacuum_time += ms;
    }
}

/// pgstat_report_analyze: the counts this transaction will report at its end are taken
/// off (a partitioned table's aren't counted).
pub fn report_analyze(
    ctx: &ExecCtx,
    rel: u32,
    mut live: i64,
    mut dead: i64,
    reset_counter: bool,
    partitioned: bool,
    ms: f64,
) {
    if !counting(ctx) {
        return;
    }
    if !partitioned {
        let txn = ctx.txn.borrow();
        let (ins, upd, del) = txn.pgstat.live(rel);
        live -= ins - del;
        dead -= upd + del;
        dead -= txn.pgstat.aborted_dead(rel);
        live = live.max(0);
        dead = dead.max(0);
    }
    let mut s = ctx.sess.db.pgstat.lock();
    let t = s.table(rel);
    t.live_tuples = live;
    t.dead_tuples = dead;
    if reset_counter {
        t.mod_since_analyze = 0;
    }
    if ctx.sess.autovacuum.get() {
        t.last_autoanalyze_time = Some(now());
        t.autoanalyze_count += 1;
        t.total_autoanalyze_time += ms;
    } else {
        t.last_analyze_time = Some(now());
        t.analyze_count += 1;
        t.total_analyze_time += ms;
    }
}

/// A checkpoint was requested and done (CHECKPOINT): it writes and syncs buffers and logs
/// a checkpoint record. `log_checkpoints` (the session's value): LogCheckpointStart /
/// LogCheckpointEnd's lines, from the checkpointer.
pub fn report_checkpoint(
    db: &crate::txn::Database,
    log_checkpoints: bool,
    flush: impl FnOnce() -> crate::error::Result<()>,
) -> crate::error::Result<()> {
    let fixed = db.pgstat.lock().fixed.clone();
    checkpoint(&fixed, "immediate force wait", log_checkpoints, flush)
}

/// A checkpoint of the cluster's (`flags` as LogCheckpointStart names them: "immediate force
/// wait" for CHECKPOINT, "shutdown immediate" at a smart or fast shutdown, "end-of-recovery
/// immediate wait" after a crash), `flush` making everything durable.
pub fn checkpoint(
    fixed: &ClusterStats,
    flags: &str,
    log_checkpoints: bool,
    flush: impl FnOnce() -> crate::error::Result<()>,
) -> crate::error::Result<()> {
    let started = Instant::now();
    let logging = log_checkpoints && crate::log::active();
    if logging {
        checkpointer_log(format!("checkpoint starting: {flags}"));
    }
    let shutdown = flags.starts_with("shutdown");
    if shutdown {
        // CheckpointerMain counts the shutdown checkpoint requested before ShutdownXLOG, and
        // never done, and its WAL (its records, one write) before the statistics file is
        // written (`flush`): the file has them so.
        let mut s = fixed.lock();
        s.checkpoints_requested += 1;
        s.add_wal(2, SHUTDOWN_RECORDS as i64);
        *s.io.entry(("checkpointer", "wal", "normal", "writes")).or_default() += 1;
    }
    let io = crate::storage::fileio::FileIo::begin();
    if shutdown {
        fixed.lock().shutdown_checkpoint = Some((io, started));
    }
    flush()?;
    let io = io.end();
    let mut s = fixed.lock();
    s.shutdown_checkpoint = None;
    if !shutdown {
        s.checkpoints_requested += 1;
    }
    let done = checkpoint_io(&io, started);
    for (c, n) in s.checkpoint_io.iter_mut().zip(done) {
        *c += n;
    }
    // (A shutdown or end-of-recovery checkpoint's record is its own redo point.)
    let own_redo = shutdown || flags.starts_with("end-of-recovery");
    let prev_redo = s.checkpoint.map_or(s.start_lsn, |(_, redo, _)| redo);
    let counted = (s.wal_records, s.wal_bytes);
    let (redo, ckpt) = s.checkpoint_at(now());
    let ckpt = if own_redo { redo } else { ckpt };
    s.checkpoints_performed += 1;
    // (pg_stat_io's stay one write and one fsync a checkpoint: a CHECKPOINT leaves the active
    // memtables alone, so it mostly writes no table file, where PostgreSQL's writes the dirty
    // buffers; the regression suite's stats test needs them to grow. HANDOFF, agent 339.)
    for op in ["writes", "fsyncs"] {
        *s.io
            .entry(("checkpointer", "relation", "normal", op))
            .or_default() += 1;
    }
    if shutdown {
        (s.wal_records, s.wal_bytes) = counted;
    } else {
        *s.io
            .entry(("checkpointer", "wal", "normal", "writes"))
            .or_default() += 1;
    }
    // UpdateCheckPointDistanceEstimate.
    let distance = redo.saturating_sub(prev_redo);
    s.distance_estimate = if s.distance_estimate < distance as f64 {
        distance as f64
    } else {
        0.9 * s.distance_estimate + 0.1 * distance as f64
    };
    let estimate = s.distance_estimate;
    drop(s);
    if logging {
        // What the flush did (`storage::fileio`): the table files it wrote, in 8 kB pages
        // out of shared_buffers' 16384 (the engine writes its memtables, not shared
        // buffers), the write-ahead log files it made and removed, the data files it
        // synced. Times in milliseconds, rounded up (TimestampDifferenceMilliseconds).
        let bufs = io.sst_bytes.div_ceil(8192);
        let total_us = started.elapsed().as_micros() as u64;
        let ms = |us: u64| us.div_ceil(1000);
        let secs = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
        let lsn = |p: u64| format!("{:X}/{:X}", p >> 32, p & 0xffff_ffff);
        let average = io.sync_us.checked_div(io.syncs).unwrap_or(0);
        checkpointer_log(format!(
            "checkpoint complete: wrote {bufs} buffers ({:.1}%), wrote 0 SLRU buffers; {} WAL file(s) added, \
             {} removed, 0 recycled; write={} s, sync={} s, total={} s; sync files={}, \
             longest={} s, average={} s; distance={} kB, estimate={} kB; lsn={}, redo lsn={}",
            bufs as f64 * 100.0 / 16384.0,
            io.wal_added,
            io.wal_removed,
            secs(ms(total_us.saturating_sub(io.sync_us))),
            secs(ms(io.sync_us)),
            secs(ms(total_us)),
            io.syncs,
            secs(ms(io.longest_us)),
            secs(ms(average)),
            distance / 1024,
            (estimate / 1024.0) as u64,
            lsn(ckpt),
            lsn(redo),
        ));
    }
    Ok(())
}

/// What a checkpoint started at `started` did through `io` (the store's writes and syncs since
/// then): blocks written (8 kB of table files each), the writing's and the syncing's
/// milliseconds, rounded up (LogCheckpointEnd's TimestampDifferenceMilliseconds).
fn checkpoint_io(io: &crate::storage::fileio::FileIo, started: Instant) -> [i64; 3] {
    let total = started.elapsed().as_micros() as u64;
    [io.sst_bytes.div_ceil(8192) as i64, total.saturating_sub(io.sync_us).div_ceil(1000) as i64, io.sync_us.div_ceil(1000) as i64]
}

/// A LOG line of the checkpointer (its pid in pg_stat_activity).
pub fn checkpointer_log(text: String) {
    static LINES: std::sync::OnceLock<std::sync::Arc<crate::log::Lines>> = std::sync::OnceLock::new();
    let f = crate::log::Format::from_files(None);
    crate::log::write(&f, &crate::log::Who::aux(30, "checkpointer", &LINES), &crate::log::Message::log(&text));
}


/// pg_stat_reset: the database's counters and every table's and function's entry
/// (pgstat_reset_counters: the entries stay, zeroed).
pub fn reset_db(ctx: &ExecCtx) {
    let mut s = ctx.sess.db.pgstat.lock();
    for (rel, e) in s.tables.iter_mut() {
        if !SHARED_RELS.contains(rel) {
            *e = TabEntry::default();
        }
    }
    for e in s.funcs.values_mut() {
        *e = FuncCounts::default();
    }
    s.db = DbEntry {
        stat_reset: Some(now()),
        ..Default::default()
    };
}

/// pg_stat_reset_single_table_counters: a shared relation's resets database 0's time.
/// (pgstat_reset: an existing entry stays, zeroed.)
pub fn reset_table(ctx: &ExecCtx, rel: u32, shared: bool) {
    let mut s = ctx.sess.db.pgstat.lock();
    if let Some(e) = s.tables.get_mut(&rel) {
        *e = TabEntry::default();
    }
    let t = now();
    if shared {
        s.shared_db.stat_reset = Some(t);
    } else {
        s.db.stat_reset = Some(t);
    }
}

/// pgstat_copy_relation_stats (index_concurrently_swap): relation `src`'s cumulative counts
/// (an index's scans, tuples read and fetched, last scan) become `dst`'s, at once, not with
/// the transaction, as Postgres's.
pub fn copy_relation_stats(ctx: &ExecCtx, dst: u32, src: u32) {
    let mut s = ctx.sess.db.pgstat.lock();
    if let Some(e) = s.tables.get(&src).cloned() {
        s.tables.insert(dst, e);
    }
}

/// pg_stat_reset_single_function_counters: an existing entry stays, zeroed (its calls
/// read 0, not NULL).
pub fn reset_function(ctx: &ExecCtx, func: u32) {
    let mut s = ctx.sess.db.pgstat.lock();
    if let Some(e) = s.funcs.get_mut(&func) {
        *e = FuncCounts::default();
    }
    s.db.stat_reset = Some(now());
}

/// pg_stat_reset_shared / pg_stat_reset_slru: `target`'s reset time is now.
pub fn reset_shared(ctx: &ExecCtx, target: &str) {
    flush_io(ctx.sess);
    let fixed = fixed(&ctx.sess.db);
    let mut s = fixed.lock();
    let t = now();
    if target == "io" {
        s.io.clear();
    }
    if let Some(name) = target.strip_prefix("slru:") {
        s.slru_zeroed.remove(name);
    }
    if target == "wal" {
        s.wal_bytes = 0;
        s.wal_records = 0;
    }
    if target == "checkpointer" {
        s.checkpoints_requested = 0;
        s.checkpoints_performed = 0;
        s.checkpoint_io = [0; 3];
    }
    if target == "bgwriter" {
        s.buffers_alloc = 0;
    }
    s.resets.insert(target.to_string(), t);
}

/// When the fixed-numbered statistics were last reset: at first, when the statistics
/// started (the server's start, or the last start that discarded them: `Fixed::since`).
/// recovery_prefetch's aren't cumulative statistics: they start at every start.
pub fn reset_time(ctx: &ExecCtx, target: &str) -> Option<i64> {
    prepare_snapshot(ctx);
    let start = ctx.sess.cluster.start_time();
    let fixed = fixed(&ctx.sess.db);
    let mut f = fixed.lock();
    let since = if target == "recovery_prefetch" { start } else { f.since.unwrap_or(start) };
    Some(*f.resets.entry(target.to_string()).or_insert(since))
}

// ── across restarts (`file`) ──

/// A database's statistics as a clean shutdown writes them: what its backends kept
/// unflushed flushed in, the entries of objects no longer in its catalog left out.
pub fn for_file(db: &crate::txn::Database) -> Shared {
    let mut s = db.pgstat.lock();
    let cat = db.catalog();
    let slots: Vec<UnflushedSlot> = s.unflushed.drain().map(|(_, u)| u).collect();
    let ts = now();
    for slot in slots {
        let u = std::mem::take(&mut *slot.lock());
        flush(&mut s, u, &cat, ts);
    }
    let user = crate::catalog::FIRST_USER_OID;
    Shared {
        tables: s.tables.iter().filter(|(r, _)| **r < user || in_catalog(&cat, **r)).map(|(r, e)| (*r, e.clone())).collect(),
        funcs: s.funcs.iter().filter(|(f, _)| **f < user || cat.functions.contains_key(f)).map(|(f, e)| (*f, *e)).collect(),
        db: s.db.clone(),
        shared_db: s.shared_db.clone(),
        ..Shared::default()
    }
}

/// The cluster's statistics a clean shutdown writes: the fixed-numbered ones (`start`: the
/// server's start, their reset time when not reset) and databases `dbs`'.
pub fn saved(fixed: &Fixed, start: i64, dbs: Vec<(u32, Shared)>) -> file::Saved {
    // (The shutdown checkpoint's writes and times until now: PostgreSQL's file has them.)
    let shutdown = fixed.shutdown_checkpoint.map(|(io, started)| checkpoint_io(&io.end(), started));
    file::Saved {
        since: Some(fixed.since.unwrap_or(start)),
        resets: fixed.resets.iter().filter(|(k, _)| *k != "recovery_prefetch").map(|(k, v)| (k.clone(), *v)).collect(),
        checkpoints_requested: fixed.checkpoints_requested,
        checkpoints_performed: fixed.checkpoints_performed,
        checkpoint_io: std::array::from_fn(|i| fixed.checkpoint_io[i] + shutdown.map_or(0, |d| d[i])),
        buffers_alloc: fixed.buffers_alloc,
        wal_records: fixed.wal_records,
        wal_bytes: fixed.wal_bytes,
        io: fixed.io.iter().map(|(k, v)| (*k, *v)).collect(),
        slru_zeroed: fixed.slru_zeroed.clone(),
        dbs,
        subscriptions: Vec::new(),
    }
}

/// A start's fixed-numbered statistics from the file (None: discarded, they start now).
pub fn restore(fixed: &mut Fixed, saved: Option<&file::Saved>, now: i64) {
    let Some(s) = saved else {
        fixed.since = Some(now);
        return;
    };
    fixed.since = s.since;
    fixed.resets = s.resets.clone();
    fixed.checkpoints_requested = s.checkpoints_requested;
    fixed.checkpoints_performed = s.checkpoints_performed;
    fixed.checkpoint_io = s.checkpoint_io;
    fixed.buffers_alloc = s.buffers_alloc;
    fixed.wal_records = s.wal_records;
    fixed.wal_bytes = s.wal_bytes;
    fixed.io = s.io.iter().copied().collect();
    fixed.slru_zeroed = s.slru_zeroed.clone();
}

/// A database's restored entries: the user tables whose counters autovacuum's thresholds
/// read are looked at by its first visit (as PostgreSQL's launcher reads every table's
/// entry); whether there are any.
pub fn restored(s: &mut Shared) -> bool {
    let user = crate::catalog::FIRST_USER_OID;
    s.av_changed = s
        .tables
        .iter()
        .filter(|(r, e)| **r >= user && (e.mod_since_analyze != 0 || e.ins_since_vacuum != 0 || e.dead_tuples != 0))
        .map(|(r, _)| *r)
        .collect();
    !s.av_changed.is_empty()
}

// ── the end of a transaction ──

/// pgstat_report_stat's intervals: a backend going idle flushes its pending counts only if
/// its last flush was at least PGSTAT_MIN_INTERVAL ago (unless forced); counts it keeps
/// go after PGSTAT_IDLE_INTERVAL of idleness, or at the first idle point once they have
/// waited PGSTAT_MAX_INTERVAL.
const MIN_INTERVAL: Duration = Duration::from_millis(1000);
const IDLE_INTERVAL: Duration = Duration::from_millis(10000);
const MAX_INTERVAL: Duration = Duration::from_millis(60000);

/// A backend's counts that went idle unflushed (in `Shared::unflushed`, by its process
/// id): flushed by the backend at its next idle point that may flush, or by any reader of
/// the statistics once the backend has been idle for PGSTAT_IDLE_INTERVAL (the backend's
/// idle-stats-update timeout).
#[derive(Clone, Debug, Default)]
pub struct Unflushed {
    /// (Added to by every transaction's report: hashed without SipHash. Only summed into
    /// the shared entries, in no order anything shows.)
    pub tabs: super::fasthash::HashMap<u32, TabCounts>,
    pub funcs: super::fasthash::HashMap<u32, FuncCounts>,
    sessions: i64,
    /// A client backend's: where its session time counts from (`Pending::session_from`),
    /// kept across flushes.
    session_from: i64,
    /// Microseconds active and idle in a transaction block, and the session's end.
    conn_times: (i64, i64),
    ended: [i64; 3],
    parallel_workers: (i64, i64),
    /// Temporary files removed and their bytes.
    temp: (i64, i64),
    xact_commit: i64,
    xact_rollback: i64,
    /// WAL records and bytes, and the transactions that wrote them (one WAL write and
    /// fsync each).
    wal: (i64, i64, i64),
    slru_zeroed: HashMap<String, i64>,
    /// When the idle timeout fires (None: the backend is busy).
    due: Option<Instant>,
    /// When a reader flushed these counts (the idle timeout), until the backend next reports.
    idle_flushed: Option<Instant>,
}

/// A backend's `Unflushed`, locked after `Shared` when both are.
pub type UnflushedSlot = std::sync::Arc<parking_lot::Mutex<Unflushed>>;

/// Add pending table counts `c` to `t` (a later transaction's after an earlier's: a
/// truncation in the later one starts the live / dead deltas over).
pub fn add_pending(t: &mut TabCounts, c: &TabCounts) {
    t.numscans += c.numscans;
    t.tuples_returned += c.tuples_returned;
    t.tuples_fetched += c.tuples_fetched;
    t.tuples_inserted += c.tuples_inserted;
    t.tuples_updated += c.tuples_updated;
    t.tuples_deleted += c.tuples_deleted;
    t.tuples_hot_updated += c.tuples_hot_updated;
    t.tuples_newpage_updated += c.tuples_newpage_updated;
    if c.truncdropped {
        t.truncdropped = true;
        t.delta_live_tuples = 0;
        t.delta_dead_tuples = 0;
    }
    t.delta_live_tuples += c.delta_live_tuples;
    t.delta_dead_tuples += c.delta_dead_tuples;
    t.changed_tuples += c.changed_tuples;
    t.blocks_fetched += c.blocks_fetched;
    t.blocks_hit += c.blocks_hit;
}

/// Flush a backend's unflushed counts into the shared entries (pgstat_flush_pending_entries
/// and the fixed-numbered statistics' flushes); entries of objects no longer in `cat` stay
/// gone.
fn flush(s: &mut Shared, u: Unflushed, cat: &crate::catalog::Catalog, ts: i64) {
    for (rel, c) in u.tabs {
        if rel >= crate::catalog::FIRST_USER_OID && !in_catalog(cat, rel) {
            continue;
        }
        let shared = SHARED_RELS.contains(&rel);
        let e = s.tables.entry(rel).or_default();
        e.numscans += c.numscans;
        if c.numscans > 0 && e.lastscan.is_none_or(|l| ts > l) {
            e.lastscan = Some(ts);
        }
        e.tuples_returned += c.tuples_returned;
        e.tuples_fetched += c.tuples_fetched;
        e.tuples_inserted += c.tuples_inserted;
        e.tuples_updated += c.tuples_updated;
        e.tuples_deleted += c.tuples_deleted;
        e.tuples_hot_updated += c.tuples_hot_updated;
        e.tuples_newpage_updated += c.tuples_newpage_updated;
        if c.truncdropped {
            e.live_tuples = 0;
            e.dead_tuples = 0;
            e.ins_since_vacuum = 0;
        }
        e.live_tuples += c.delta_live_tuples;
        e.dead_tuples += c.delta_dead_tuples;
        e.mod_since_analyze += c.changed_tuples;
        e.ins_since_vacuum += c.tuples_inserted;
        e.blocks_fetched += c.blocks_fetched;
        e.blocks_hit += c.blocks_hit;
        e.live_tuples = e.live_tuples.max(0);
        e.dead_tuples = e.dead_tuples.max(0);
        if rel >= crate::catalog::FIRST_USER_OID && modifies(&c) {
            s.av_changed.insert(rel);
        }
        let db = if shared { &mut s.shared_db } else { &mut s.db };
        db.tuples_returned += c.tuples_returned;
        db.tuples_fetched += c.tuples_fetched;
        db.tuples_inserted += c.tuples_inserted;
        db.tuples_updated += c.tuples_updated;
        db.tuples_deleted += c.tuples_deleted;
        db.blocks_fetched += c.blocks_fetched;
        db.blocks_hit += c.blocks_hit;
    }
    for (f, c) in u.funcs {
        if f >= crate::catalog::FIRST_USER_OID && !cat.functions.contains_key(&f) {
            continue;
        }
        let e = s.funcs.entry(f).or_default();
        e.calls += c.calls;
        e.total_time += c.total_time;
        e.self_time += c.self_time;
    }
    s.db.xact_commit += u.xact_commit;
    s.db.xact_rollback += u.xact_rollback;
    let (records, bytes, xacts) = u.wal;
    let mut f = s.fixed.lock();
    if xacts > 0 {
        f.add_wal(records, bytes);
        for op in ["writes", "fsyncs"] {
            *f.io
                .entry(("client backend", "wal", "normal", op))
                .or_default() += xacts;
        }
    }
    for (name, n) in u.slru_zeroed {
        *f.slru_zeroed.entry(name).or_default() += n;
    }
    drop(f);
    s.db.sessions += u.sessions;
    // (A client backend's: pgstat_should_report_connstat.)
    if u.session_from != 0 {
        s.db.session_time += (ts - u.session_from).max(0);
        s.db.active_time += u.conn_times.0;
        s.db.idle_in_transaction_time += u.conn_times.1;
    }
    s.db.sessions_abandoned += u.ended[0];
    s.db.sessions_fatal += u.ended[1];
    s.db.sessions_killed += u.ended[2];
    s.db.parallel_workers_to_launch += u.parallel_workers.0;
    s.db.parallel_workers_launched += u.parallel_workers.1;
    s.db.temp_files += u.temp.0;
    s.db.temp_bytes += u.temp.1;
    if !s.av_changed.is_empty() {
        note_autovacuum(s, Instant::now());
    }
}

/// Whether counts `c` move what autovacuum's thresholds read.
fn modifies(c: &TabCounts) -> bool {
    c.changed_tuples != 0 || c.tuples_inserted != 0 || c.delta_dead_tuples != 0 || c.truncdropped
}

/// Tell the database's autovacuum launcher (once until it visits, unless the changes come
/// sooner than it was told) that tables changed, or will have once counts kept unflushed
/// until `at` are flushed. (Counts kept for an idle timeout, then flushed by the backend's
/// next statement, are due now: told only once, the launcher waited for the timeout.)
fn note_autovacuum(s: &mut Shared, at: Instant) {
    if s.av_noted.is_none_or(|n| at < n)
        && let Some(h) = &s.av
        && h.note(at)
    {
        s.av_noted = Some(at);
    }
}

/// An autovacuum worker's look at the database (do_autovacuum's pgstat fetch): idle
/// backends' due counts flushed, the tables changed since the last look taken, and the
/// launcher told again about counts still kept unflushed (their idle timeout comes later).
pub fn take_autovacuum_changes(db: &crate::txn::Database) -> (Vec<u32>, HashMap<u32, TabEntry>) {
    let mut s = shared(db);
    s.av_noted = None;
    let changed: Vec<u32> = std::mem::take(&mut s.av_changed).into_iter().collect();
    let entries = changed.iter().filter_map(|r| s.tables.get(r).map(|e| (*r, e.clone()))).collect();
    let later = s
        .unflushed
        .values()
        .filter_map(|u| {
            let u = u.lock();
            u.tabs.iter().any(|(r, c)| *r >= crate::catalog::FIRST_USER_OID && modifies(c)).then_some(u.due).flatten()
        })
        .min();
    if let Some(at) = later {
        note_autovacuum(&mut s, at);
    }
    (changed, entries)
}

/// A table autovacuum wanted to process but didn't (its lock was taken, its work was
/// canceled): looked at again on the next visit.
pub fn autovacuum_retry(db: &crate::txn::Database, rel: u32) {
    let mut s = db.pgstat.lock();
    s.av_changed.insert(rel);
    note_autovacuum(&mut s, Instant::now());
}

/// Whether relation `rel` (a table, index, view or TOAST table) is in the catalog.
fn in_catalog(cat: &crate::catalog::Catalog, rel: u32) -> bool {
    cat.tables.contains_key(&rel)
        || cat.indexes.contains_key(&rel)
        || cat.views.contains_key(&rel)
        || cat.toast_owner(rel).is_some()
}

/// The entries of the relations and functions `cur` dropped since `old` (the catalog the
/// entries were last pruned for) gone: those its maps' changes name.
fn prune_since(s: &mut Shared, old: &crate::catalog::Catalog, cur: &crate::catalog::Catalog) {
    let mut gone: Vec<u32> = Vec::new();
    for (oid, x, _) in old.tables.changes(&cur.tables) {
        gone.push(oid);
        if let Some(t) = x.filter(|t| t.toast != 0) {
            gone.extend([t.toast, t.toast + 1]);
        }
    }
    for (oid, x, _) in old.views.changes(&cur.views) {
        gone.push(oid);
        if let Some(t) = x.and_then(|v| v.storage.as_ref()).filter(|t| t.toast != 0) {
            gone.extend([t.toast, t.toast + 1]);
        }
    }
    gone.extend(old.indexes.changes(&cur.indexes).into_iter().map(|c| c.0));
    for rel in gone {
        if !in_catalog(cur, rel) {
            s.tables.remove(&rel);
        }
    }
    for (f, _, now) in old.functions.changes(&cur.functions) {
        if now.is_none() {
            s.funcs.remove(&f);
        }
    }
}

/// Flush the counts of backends idle for PGSTAT_IDLE_INTERVAL (their idle timeouts have
/// fired): what readers of the shared statistics do first.
fn flush_idle(s: &mut Shared, db: &crate::txn::Database) {
    if s.unflushed.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut ts = None;
    let due: Vec<Unflushed> = s
        .unflushed
        .values()
        .filter_map(|slot| {
            let mut u = slot.lock();
            if !u.due.is_some_and(|d| d <= now) {
                return None;
            }
            let ts = *ts.get_or_insert_with(self::now);
            let session_from = if u.session_from != 0 { ts } else { 0 };
            Some(std::mem::replace(&mut *u, Unflushed { idle_flushed: Some(now), session_from, ..Default::default() }))
        })
        .collect();
    if due.is_empty() {
        return;
    }
    let cat = db.catalog();
    for u in due {
        flush(s, u, &cat, ts.unwrap_or_default());
    }
}

/// The shared statistics, locked, with the idle backends' counts flushed into them.
fn shared(db: &crate::txn::Database) -> parking_lot::MutexGuard<'_, Shared> {
    let mut s = db.pgstat.lock();
    flush_idle(&mut s, db);
    s
}

/// The backend's counts kept unflushed for table `rel` (pg_stat_get_xact_*'s pending
/// entry holds them too).
pub fn unflushed_table(sess: &crate::session::state::SessionState, rel: u32) -> Option<TabCounts> {
    let p = sess.pgstat.borrow();
    p.slot.as_ref().filter(|_| p.parked).and_then(|u| u.lock().tabs.get(&rel).copied())
}

/// The backend's counts kept unflushed for function `func`.
pub fn unflushed_function(sess: &crate::session::state::SessionState, func: u32) -> Option<FuncCounts> {
    let p = sess.pgstat.borrow();
    p.slot.as_ref().filter(|_| p.parked).and_then(|u| u.lock().funcs.get(&func).copied())
}

/// pg_stat_force_next_flush: the backend's next report flushes whatever the interval.
/// pgstat_report_tempfile: a temporary file of `bytes` bytes was deleted (counted past a
/// transaction's end: reported now, as pgstat_report_stat would at the next one).
pub fn count_temp_file(sess: &crate::session::state::SessionState, bytes: i64) {
    sess.temp.count_removed(bytes.max(0) as u64);
    report(sess, false, &sess.db.catalog());
}

pub fn force_next_flush(sess: &crate::session::state::SessionState) {
    sess.pgstat.borrow_mut().force_next = true;
}

/// SLRU `name` zeroed `n` new pages (counted by the backend, flushed with the rest).
pub fn count_slru_zeroed(sess: &crate::session::state::SessionState, name: &str, n: i64) {
    if n > 0 {
        *sess.pgstat.borrow_mut().slru_zeroed.entry(name.to_string()).or_default() += n;
    }
}

/// A statement starts: a backend that kept counts unflushed isn't idle any more (its
/// idle-stats-update timeout is disabled until it is idle again).
pub fn busy(sess: &crate::session::state::SessionState) {
    let p = sess.pgstat.borrow();
    if let Some(u) = p.slot.as_ref().filter(|_| p.parked) {
        u.lock().due = None;
    }
}

/// The session ends with `end` (pgStatSessionEndCause): the client went away, or a
/// termination; a FATAL error unless another cause is known.
pub fn session_end(sess: &crate::session::state::SessionState, end: SessionEnd) {
    let mut p = sess.pgstat.borrow_mut();
    if end != SessionEnd::Fatal || p.end == SessionEnd::Normal {
        p.end = end;
    }
}

/// The backend ends: what it kept goes now (pgstat_report_disconnect, then
/// pgstat_report_stat(true) at exit).
pub fn session_ends(sess: &crate::session::state::SessionState) {
    {
        let mut p = sess.pgstat.borrow_mut();
        if p.session_from != 0 {
            match p.end {
                SessionEnd::Normal => {}
                SessionEnd::ClientEof => p.ended[0] += 1,
                SessionEnd::Fatal => p.ended[1] += 1,
                SessionEnd::Killed => p.ended[2] += 1,
            }
            p.ending = true;
        }
    }
    flush_io(sess);
    report(sess, true, &sess.db.catalog());
    if let Some(slot) = sess.pgstat.borrow_mut().slot.take() {
        let mut shared = sess.db.pgstat.lock();
        if shared.unflushed.get(&sess.pid).is_some_and(|current| std::sync::Arc::ptr_eq(current, &slot)) {
            shared.unflushed.remove(&sess.pid);
        }
    }
}

/// AtEOXact_PgStat and the report that follows when the backend goes idle: the
/// transaction's counts join the backend's pending counts, which pgstat_report_stat
/// flushes into the shared entries unless the last flush was too recent (then they wait
/// for the next idle point, or the idle timeout). The entries of tables and functions no
/// longer in the catalog go at once (AtEOXact_PgStat_DroppedStats).
pub fn end_xact(
    sess: &crate::session::state::SessionState,
    xact: XactStats,
    commit: bool,
    cat: &crate::catalog::Catalog,
) {
    end_xact_counts(sess, xact, commit, cat, true)
}

/// A prepared transaction finished by COMMIT / ROLLBACK PREPARED in this backend
/// (pgstat_twophase_postcommit / postabort): its counts join this backend's pending ones,
/// without a transaction count of its own (the statement's transaction has one).
pub fn end_prepared(
    sess: &crate::session::state::SessionState,
    xact: XactStats,
    commit: bool,
    cat: &crate::catalog::Catalog,
) {
    end_xact_counts(sess, xact, commit, cat, false)
}

/// The relation whose keys start with (`table`, `id`): the table (its rows, id 0), its TOAST
/// table, or its index with that id (an index's keys under its id, its own entries under its
/// oid).
fn rel_of(cat: &crate::catalog::Catalog, table: u32, id: u32) -> Option<u32> {
    let t = cat.tables.get(&table)?;
    match id {
        0 => Some(table),
        crate::storage::toast::SPACE => (t.toast != 0).then_some(t.toast),
        _ => t.indexes.iter().copied().find(|&ix| ix == id || cat.index(ix).is_some_and(|i| i.id == id)),
    }
}

/// The blocks this backend's queries read from table files (block cache misses:
/// `storage::take_reads`), in 8 kB blocks of what was read: each relation's blocks fetched
/// and not hit (pg_statio_*'s heap / idx / toast blks_read, pg_stat_database's blks_read),
/// pg_stat_io's reads (bulkread for a bulk read's) and pg_stat_bgwriter's buffers_alloc.
/// (Out of line: a transaction's end runs only the flag's check.)
#[cold]
#[inline(never)]
fn count_reads(sess: &crate::session::state::SessionState, cat: &crate::catalog::Catalog) {
    let (mut normal, mut bulk) = (0, 0);
    let tables = sess.settings.borrow().track_counts();
    {
        let mut p = sess.pgstat.borrow_mut();
        for (table, id, in_bulk, bytes) in crate::storage::take_reads() {
            let n = bytes.div_ceil(8192) as i64;
            if tables && let Some(rel) = rel_of(cat, table, id) {
                p.tab(rel).blocks_fetched += n;
            }
            *(if in_bulk { &mut bulk } else { &mut normal }) += n;
        }
    }
    // (VACUUM's reads are its context's, as its ring's in PostgreSQL.)
    let normal_context = if sess.in_vacuum.get() { "vacuum" } else { "normal" };
    for (context, n) in [(normal_context, normal), ("bulkread", bulk)] {
        if n > 0 {
            add_io(sess, ("client backend", "relation", context, "reads"), n);
        }
    }
    fixed(&sess.db).lock().buffers_alloc += normal + bulk;
}

fn end_xact_counts(
    sess: &crate::session::state::SessionState,
    xact: XactStats,
    commit: bool,
    cat: &crate::catalog::Catalog,
    count_xact: bool,
) {
    if crate::storage::any_reads() {
        count_reads(sess, cat);
    }
    flush_io(sess);
    let wal = xact.wal_records;
    {
        let mut p = sess.pgstat.borrow_mut();
        // (A transaction that changed no rows has no counts: no list of them made and copied.)
        if !xact.levels.is_empty() || !xact.done.is_empty() {
            for (rel, c) in xact.end_xact(commit) {
                add_pending(p.tab(rel), &c);
            }
        }
        match (count_xact, commit) {
            (false, _) => {}
            (true, true) => p.xact_commit += 1,
            (true, false) => p.xact_rollback += 1,
        }
        // (A heap insert's record, about 60 bytes, and the commit record.)
        if wal > 0 {
            p.wal.0 += wal + 1;
            p.wal.1 += wal * 59 + 34;
            p.wal_pending.0 += wal + 1;
            p.wal_pending.1 += wal * 59 + 34;
            p.wal_pending.2 += 1;
            // (Its records are in the WAL now; the statistics count them when flushed.)
            fixed(&sess.db).lock().advance(wal * 59 + 34);
        }
        // Dropped objects' entries go, once per catalog version, by a transaction that sees
        // the database's current catalog. (Every transaction's end visited every table's
        // entry under the lock all sessions share; and one over an older catalog removed
        // the entries of tables made since.) Since the version pruned last, only what the
        // catalog's maps changed is looked at: each DDL commit of `pg_restore -j` visited
        // every table's entry. (Pruned at this version already: not even the lock.)
        if sess.db.pgstat_pruned_at.load(std::sync::atomic::Ordering::Acquire) != cat.version {
            let mut s = sess.db.pgstat.lock();
            let cur = sess.db.catalog();
            if s.pruned_at != cat.version && cur.version == cat.version {
                match s.pruned.take() {
                    Some(old) => prune_since(&mut s, &old, &cur),
                    None => {
                        s.tables.retain(|rel, _| *rel < crate::catalog::FIRST_USER_OID || in_catalog(cat, *rel));
                        s.funcs
                            .retain(|f, _| *f < crate::catalog::FIRST_USER_OID || cat.functions.contains_key(f));
                    }
                }
                s.pruned_at = cat.version;
                s.pruned = Some(cur);
            }
            sess.db.pgstat_pruned_at.store(s.pruned_at, std::sync::atomic::Ordering::Release);
        }
        p.clear_snapshot();
        p.consistency_generation = sess.settings.borrow().stats_fetch_generation();
    }
    report(sess, false, cat);
}

/// pgstat_report_stat: move the backend's pending counts to its unflushed ones, and flush
/// those when `force`d (pg_stat_force_next_flush, the backend's end), when they have
/// waited PGSTAT_MAX_INTERVAL, or when the last flush was PGSTAT_MIN_INTERVAL ago or more.
fn report(sess: &crate::session::state::SessionState, mut force: bool, cat: &crate::catalog::Catalog) {
    let mut p = sess.pgstat.borrow_mut();
    p.flush_returned();
    let temp = sess.temp.take_stats();
    // (The forced flush is absorbed even with nothing to flush.)
    if std::mem::take(&mut p.force_next) {
        force = true;
    }
    if !p.parked
        && p.tabs.is_empty()
        && p.funcs.is_empty()
        && p.slru_zeroed.is_empty()
        && p.wal_pending.2 == 0
        && p.sessions == 0
        && p.parallel_workers == (0, 0)
        && temp == (0, 0)
        && !p.ending
    {
        return;
    }
    // (Registered once: from then on keeping counts locks only the backend's slot.)
    let slot = match &p.slot {
        Some(slot) => slot.clone(),
        None => {
            let slot = UnflushedSlot::new(parking_lot::Mutex::new(Unflushed { session_from: p.session_from, ..Default::default() }));
            sess.db.pgstat.lock().unflushed.insert(sess.pid, slot.clone());
            p.slot = Some(slot.clone());
            slot
        }
    };
    let mut u = slot.lock();
    // (An idle timeout flushed what was kept: that was the last flush.)
    if let Some(t) = u.idle_flushed.take() {
        p.last_flush = Some(t);
        p.pending_since = None;
    }
    for (rel, c) in p.tabs.drain() {
        add_pending(u.tabs.entry(rel).or_default(), &c);
    }
    for (f, c) in p.funcs.drain() {
        let e = u.funcs.entry(f).or_default();
        e.calls += c.calls;
        e.total_time += c.total_time;
        e.self_time += c.self_time;
    }
    for (name, n) in p.slru_zeroed.drain() {
        *u.slru_zeroed.entry(name).or_default() += n;
    }
    u.sessions += std::mem::take(&mut p.sessions);
    let (a, i) = std::mem::take(&mut p.conn_times);
    u.conn_times.0 += a;
    u.conn_times.1 += i;
    if p.ending {
        for (u, p) in u.ended.iter_mut().zip(std::mem::take(&mut p.ended)) {
            *u += p;
        }
    }
    let (a, b) = std::mem::take(&mut p.parallel_workers);
    u.parallel_workers.0 += a;
    u.parallel_workers.1 += b;
    u.temp.0 += temp.0;
    u.temp.1 += temp.1;
    u.xact_commit += std::mem::take(&mut p.xact_commit);
    u.xact_rollback += std::mem::take(&mut p.xact_rollback);
    let (r, by, x) = std::mem::take(&mut p.wal_pending);
    u.wal.0 += r;
    u.wal.1 += by;
    u.wal.2 += x;
    let now = Instant::now();
    // Unless forced, or kept PGSTAT_MAX_INTERVAL already: not again within
    // PGSTAT_MIN_INTERVAL of the last flush.
    let overdue = p.pending_since.is_some_and(|t| now.duration_since(t) >= MAX_INTERVAL);
    if !force && !overdue && p.last_flush.is_some_and(|t| now.duration_since(t) < MIN_INTERVAL) {
        // (The idle timeout runs from the first count kept, as PostgreSQL's
        // PGSTAT_IDLE_INTERVAL - (now - pending_since).)
        let due = *p.pending_since.get_or_insert(now) + IDLE_INTERVAL;
        u.due = Some(due);
        let tell = p.noted_due != Some(due)
            && u.tabs.iter().any(|(r, c)| *r >= crate::catalog::FIRST_USER_OID && modifies(c));
        drop(u);
        p.parked = true;
        if tell {
            p.noted_due = Some(due);
            note_autovacuum(&mut sess.db.pgstat.lock(), due);
        }
        return;
    }
    // (The statistics, then the slot: a reader flushing idle backends locks them so.)
    drop(u);
    let mut s = sess.db.pgstat.lock();
    let ts = self::now();
    let u = {
        let mut g = slot.lock();
        let session_from = if g.session_from != 0 { ts } else { 0 };
        std::mem::replace(&mut *g, Unflushed { session_from, ..Default::default() })
    };
    flush(&mut s, u, cat, ts);
    p.parked = false;
    p.last_flush = Some(now);
    p.pending_since = None;
}
