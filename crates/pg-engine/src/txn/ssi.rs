//! Serializable Snapshot Isolation, as predicate.c does it: every SERIALIZABLE transaction
//! that could take part in an anomaly is a `Sxact`; its reads leave SIRead predicate locks
//! (relation, page or tuple targets) and its writes are remembered; a read that meets a
//! concurrent transaction's write, or a write that meets a concurrent reader's lock, is a
//! rw-conflict (reader → writer). A transaction with a conflict in and a conflict out (a
//! "pivot") of the dangerous shape is canceled, at the points and with the reason codes
//! Postgres uses: on identification during the write or read, by dooming it, or at commit.
//!
//! The internals differ: the engine knows which transaction wrote which row directly, where
//! Postgres reads it from tuple headers; what conflicts with what, and when the errors
//! come, follows predicate.c (OnConflict_CheckForSerializationFailure,
//! PreCommit_CheckForSerializationFailure, ReleasePredicateLocks, the read-only
//! optimisations and DEFERRABLE's safe snapshot). Not modelled: summarizing old
//! transactions into the SLRU (the engine keeps them as long as they matter), parallel
//! workers sharing a transaction.

use crate::error::{Error, Result, code};
use parking_lot::{Condvar, Mutex};
use crate::types::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A predicate lock target: (relation, page, tuple offset); page None: the relation,
/// tuple None: the page.
pub type Target = (u32, Option<u32>, Option<u16>);

#[derive(Default)]
struct Sxact {
    pid: i32,
    /// Its top-level transaction id once it has one (reason codes name it).
    xid: u64,
    /// Declared READ ONLY (topLevelIsDeclaredReadOnly).
    declared_ro: bool,
    /// SXACT_FLAG_READ_ONLY: declared, or committed without writing.
    read_only: bool,
    did_write: bool,
    committed: bool,
    /// Past PreCommit_CheckForSerializationFailure (SXACT_FLAG_PREPARED).
    prepared: bool,
    doomed: bool,
    rolled_back: bool,
    /// SXACT_FLAG_CONFLICT_OUT: committed with a conflict out to a committed transaction.
    conflict_out: bool,
    ro_safe: bool,
    ro_unsafe: bool,
    /// Waiting for a safe snapshot (SXACT_FLAG_DEFERRABLE_WAITING).
    deferrable_waiting: bool,
    last_commit_before_snapshot: u64,
    prepare_seq: u64,
    commit_seq: u64,
    earliest_out_conflict_commit: u64,
    /// The store timestamp of its snapshot, and of its commit (finishedBefore).
    snapshot_ts: u64,
    commit_ts: Option<u64>,
    /// The store timestamp its COMMIT was given, known before anyone can see its writes
    /// (`Ssi::committing`): between that and `finish` a snapshot may see it already.
    landed_ts: Option<u64>,
    /// Readers with a rw-conflict out to it, writers it has one out to.
    in_conflicts: Vec<u64>,
    out_conflicts: Vec<u64>,
    /// A read-only one: the writable transactions it might conflict with; a writable one:
    /// the read-only ones that might conflict with it.
    possible_unsafe: Vec<u64>,
    locks: Vec<Target>,
    /// Locks on whole tables it was given since, in place of finer ones (`Ssi::whole_table`):
    /// apart, because its session tells the others anew (`Ssi::set_locks`).
    whole: Vec<u32>,
    /// Tuple locks on rows of tables without a modelled heap (no tuple ids): the row and
    /// the commit timestamp of the version read.
    row_versions: HashSet<(u32, Vec<u8>, u64)>,
    /// Rows it changed (relation, data key), relations it changed, and the index entries it
    /// added (index, entry key).
    writes: HashSet<(u32, Vec<u8>)>,
    rels: HashSet<u32>,
    entries: Vec<(u32, Vec<u8>)>,
    /// The rows it added to indexes read by their rows, not by entry ranges (GiST, GIN, SP-GiST,
    /// BRIN, an extension's).
    rows: HashMap<u32, Vec<Arc<Vec<Value>>>>,
    /// The entry ranges it read of each index: what its index page locks stand for, whichever
    /// pages those entries are on by the time another transaction adds one (PredicateLockPageSplit
    /// copies a lock to the new page).
    ranges: HashMap<u32, Ranges>,
    /// The places it searched in each GiST index of points, whichever pages the search read: an
    /// insertion may have made the pages above cover its own place by the time another comes there.
    areas: HashMap<u32, Vec<Area>>,
    /// The index pages its writes went to (relation, page).
    pages: HashSet<(u32, u32)>,
    /// The indexes known by their pages alone (GiST, GIN) it read and wrote, and how many pages
    /// each had then. Once another has more, a page split: its entries may be on either page
    /// (PredicateLockPageSplit), so the pages of the two aren't compared (`moved`).
    read_sizes: HashMap<u32, u64>,
    write_sizes: HashMap<u32, u64>,
    /// Found at startup, prepared: it is taken to have conflicts in and out, which its record
    /// doesn't keep (SXACT_FLAG_SUMMARY_CONFLICT_IN / _OUT).
    recovered: bool,
    /// And the indexes it added to whose rows or pages the record doesn't keep, or whose rows were
    /// too many to keep (`MAX_ROWS`): a scan of one meets it whatever it asks for.
    added_to: HashSet<u32>,
}

/// The rows a transaction keeps of each index read by its rows (`Sxact::rows`): 60,000 took 20 MB.
const MAX_ROWS: usize = 4096;

/// Whether an index had another number of pages when one of two transactions used it (`at`) than
/// `size`, when the other does.
fn moved(at: &HashMap<u32, u64>, index: u32, size: u64) -> bool {
    at.get(&index).is_some_and(|n| *n != size)
}

/// `index` has `size` pages now. (Another number than before: never the same again.)
fn note_size(at: &mut HashMap<u32, u64>, index: u32, size: u64) {
    at.entry(index).and_modify(|n| if *n != size { *n = u64::MAX }).or_insert(size);
}

impl Sxact {
    /// It has an SIRead lock on `target`.
    fn locked(&self, target: &Target) -> bool {
        self.locks.contains(target) || (target.1.is_none() && self.whole.contains(&target.0))
    }
}

/// An index page set its writer or reader names: (index, page: None when it isn't known by its
/// pages; how many pages it has, 0 where that says nothing).
pub type IndexPage = (u32, Option<u32>, u64);

/// What a prepared transaction's state record keeps of its predicate locks and writes
/// (`Ssi::prepared_state`).
#[derive(Default)]
pub struct Prepared {
    pub locks: Vec<Target>,
    /// The rows it changed (relation, data key).
    pub writes: Vec<(u32, Vec<u8>)>,
    /// The versions of rows without tuple ids it read (relation, data key, commit timestamp).
    pub versions: Vec<(u32, Vec<u8>, u64)>,
    /// The entries it added (index, entry key), and the entry ranges it read.
    pub entries: Vec<(u32, Vec<u8>)>,
    pub ranges: Vec<(u32, Vec<u8>, Vec<u8>)>,
    /// The other indexes it added to.
    pub added_to: Vec<u32>,
}

/// What a search of a GiST index of points asks for: the points in a box (all sides included, at
/// least those its conditions hold for), and whether the rows without a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub low: (f64, f64),
    pub high: (f64, f64),
    pub nulls: bool,
}

impl Area {
    pub const ALL: Area = Area { low: (f64::NEG_INFINITY, f64::NEG_INFINITY), high: (f64::INFINITY, f64::INFINITY), nulls: true };

    /// (A NaN is in every box.)
    fn holds(&self, point: Option<(f64, f64)>) -> bool {
        match point {
            None => self.nulls,
            Some((x, y)) => !(x < self.low.0 || x > self.high.0 || y < self.low.1 || y > self.high.1),
        }
    }

    fn with(&self, o: &Area) -> Area {
        Area {
            low: (self.low.0.min(o.low.0), self.low.1.min(o.low.1)),
            high: (self.high.0.max(o.high.0), self.high.1.max(o.high.1)),
            nulls: self.nulls || o.nulls,
        }
    }
}

/// The areas a transaction keeps of one index: from there on the last one grows.
const MAX_AREAS: usize = 64;

/// Entry ranges [lo, hi) read of one index, none overlapping another.
#[derive(Default)]
struct Ranges(BTreeMap<Vec<u8>, Vec<u8>>);

impl Ranges {
    /// The last range that begins at `key` or before.
    fn at(&self, key: &[u8]) -> Option<(&Vec<u8>, &Vec<u8>)> {
        self.0.range::<[u8], _>((Bound::Unbounded, Bound::Included(key))).next_back()
    }

    fn add(&mut self, lo: &[u8], hi: &[u8]) {
        if lo >= hi || self.at(lo).is_some_and(|(_, h)| h.as_slice() >= hi) {
            return;
        }
        let (mut from, mut to) = (lo.to_vec(), hi.to_vec());
        while let Some((l, h)) = self.at(&to).filter(|(_, h)| h.as_slice() >= from.as_slice()) {
            let (l, h) = (l.clone(), h.clone());
            self.0.remove(&l);
            from = from.min(l);
            to = to.max(h);
        }
        self.0.insert(from, to);
    }

    fn holds(&self, entry: &[u8]) -> bool {
        self.at(entry).is_some_and(|(_, h)| entry < h.as_slice())
    }
}

#[derive(Default)]
struct State {
    sx: HashMap<u64, Sxact>,
    /// Those of `sx` that haven't ended, those that wrote something (kept as they are added and
    /// go), and the committed ones by their commit's timestamp: committed readers stay while a
    /// writer beside them is open, thousands of them beside a prepared one, and neither a new
    /// snapshot, a read nor a commit goes over them.
    active: BTreeSet<u64>,
    wrote: BTreeSet<u64>,
    done: BTreeSet<(u64, u64)>,
    /// PredXact->LastSxactCommitSeqNo.
    last_commit_seq: u64,
}

/// The database's serializable transactions.
#[derive(Default)]
pub struct Ssi {
    st: Mutex<State>,
    cv: Condvar,
}

const MESSAGE: &str = "could not serialize access due to read/write dependencies among transactions";

fn failure(reason: String) -> Error {
    Error::new(code::SERIALIZATION_FAILURE, MESSAGE)
        .detail(format!("Reason code: {reason}."))
        .hint("The transaction might succeed if retried.")
}

impl State {
    fn get(&self, id: u64) -> Option<&Sxact> {
        self.sx.get(&id)
    }

    fn active(&self) -> impl Iterator<Item = (&u64, &Sxact)> {
        self.active.iter().filter_map(|id| self.sx.get(id).map(|s| (id, s))).filter(|(_, s)| s.commit_ts.is_none() && !s.rolled_back)
    }

    fn add(&mut self, id: u64, s: Sxact) {
        self.sx.insert(id, s);
        self.active.insert(id);
    }

    /// The other transactions than `me` whose writes `wrote` finds something in.
    fn writers(&self, me: u64, wrote: impl Fn(&Sxact) -> bool) -> Vec<u64> {
        self.wrote.iter().filter(|w| **w != me && self.sx.get(w).is_some_and(&wrote)).copied().collect()
    }

    fn conflict_exists(&self, reader: u64, writer: u64) -> bool {
        self.get(reader).is_some_and(|r| r.out_conflicts.contains(&writer))
    }

    fn set_conflict(&mut self, reader: u64, writer: u64) {
        if let Some(r) = self.sx.get_mut(&reader)
            && !r.out_conflicts.contains(&writer)
        {
            r.out_conflicts.push(writer);
        }
        if let Some(w) = self.sx.get_mut(&writer)
            && !w.in_conflicts.contains(&reader)
        {
            w.in_conflicts.push(reader);
        }
    }

    fn release_conflict(&mut self, reader: u64, writer: u64) {
        if let Some(r) = self.sx.get_mut(&reader) {
            r.out_conflicts.retain(|x| *x != writer);
        }
        if let Some(w) = self.sx.get_mut(&writer) {
            w.in_conflicts.retain(|x| *x != reader);
        }
    }

    /// The possible-unsafe link between read-only `ro` and writable `rw`.
    fn release_unsafe(&mut self, ro: u64, rw: u64) {
        if let Some(r) = self.sx.get_mut(&ro) {
            r.possible_unsafe.retain(|x| *x != rw);
        }
        if let Some(w) = self.sx.get_mut(&rw) {
            w.possible_unsafe.retain(|x| *x != ro);
        }
    }

    /// FlagSxactUnsafe.
    fn flag_unsafe(&mut self, ro: u64) {
        let links = self.sx.get(&ro).map(|s| s.possible_unsafe.clone()).unwrap_or_default();
        for rw in links {
            self.release_unsafe(ro, rw);
        }
        if let Some(r) = self.sx.get_mut(&ro) {
            r.ro_unsafe = true;
        }
    }

    /// ReleaseOneSerializableXact: it goes, with its locks and conflicts.
    fn release_one(&mut self, id: u64) {
        let Some(s) = self.sx.remove(&id) else { return };
        self.active.remove(&id);
        self.wrote.remove(&id);
        if let Some(ts) = s.commit_ts {
            self.done.remove(&(ts, id));
        }
        for w in s.out_conflicts {
            if let Some(w) = self.sx.get_mut(&w) {
                w.in_conflicts.retain(|x| *x != id);
            }
        }
        for r in s.in_conflicts {
            if let Some(r) = self.sx.get_mut(&r) {
                r.out_conflicts.retain(|x| *x != id);
            }
        }
        for o in s.possible_unsafe {
            if let Some(o) = self.sx.get_mut(&o) {
                o.possible_unsafe.retain(|x| *x != id);
            }
        }
    }

    /// ClearOldPredicateLocks: committed transactions every active one's snapshot already
    /// sees finished can't conflict with anything any more.
    fn clear_old(&mut self) {
        let oldest = self.active().map(|(_, s)| s.snapshot_ts).min();
        while let Some(&(ts, id)) = self.done.first()
            && oldest.is_none_or(|o| ts <= o)
        {
            self.done.pop_first();
            self.release_one(id);
        }
    }

    /// FlagRWConflict, with OnConflict_CheckForSerializationFailure first: `me` is the
    /// transaction checking (the reader or the writer).
    fn flag_rw_conflict(&mut self, me: u64, reader: u64, writer: u64) -> Result<()> {
        let (Some(r), Some(w)) = (self.get(reader), self.get(writer)) else {
            return Ok(());
        };
        let mut failed = (w.committed && w.conflict_out) || w.recovered;
        if !failed {
            failed = w.out_conflicts.iter().filter_map(|t| self.get(*t)).any(|t2| {
                t2.prepared
                    && (!r.committed || t2.prepare_seq <= r.commit_seq)
                    && (!w.committed || t2.prepare_seq <= w.commit_seq)
                    && (!r.read_only || t2.prepare_seq <= r.last_commit_before_snapshot)
            });
        }
        if !failed && w.prepared && !r.read_only {
            failed = r.recovered || r.in_conflicts.iter().filter_map(|t| self.get(*t)).any(|t0| {
                !t0.doomed
                    && (!t0.committed || t0.commit_seq >= w.prepare_seq)
                    && (!t0.read_only || t0.last_commit_before_snapshot >= w.prepare_seq)
            });
        }
        if failed {
            if me == writer {
                return Err(failure("Canceled on identification as a pivot, during write".into()));
            }
            if w.prepared {
                return Err(failure(format!(
                    "Canceled on conflict out to pivot {}, during read",
                    w.xid
                )));
            }
            if let Some(w) = self.sx.get_mut(&writer) {
                w.doomed = true;
            }
        }
        self.set_conflict(reader, writer);
        Ok(())
    }

    /// CheckForSerializableConflictOut: `me` read a version `writer` made or replaced.
    fn conflict_out(&mut self, me: u64, writer: u64) -> Result<()> {
        let Some(m) = self.get(me) else { return Ok(()) };
        if m.doomed {
            return Err(failure(
                "Canceled on identification as a pivot, during conflict out checking".into(),
            ));
        }
        if writer == me {
            return Ok(());
        }
        let Some(w) = self.get(writer) else { return Ok(()) };
        if w.doomed {
            return Ok(());
        }
        if m.read_only
            && w.committed
            && (!w.conflict_out || m.last_commit_before_snapshot < w.earliest_out_conflict_commit)
        {
            return Ok(());
        }
        // XidIsConcurrent: it hadn't committed when our snapshot was taken.
        if w.commit_ts.or(w.landed_ts).is_some_and(|c| c <= m.snapshot_ts) {
            return Ok(());
        }
        if self.conflict_exists(me, writer) {
            return Ok(());
        }
        // (SxactHasSummaryConflictOut: the transaction it had a conflict out to committed first.)
        if w.recovered {
            return Err(failure("Canceled on conflict out to old pivot".into()));
        }
        self.flag_rw_conflict(me, me, writer)
    }

    /// CheckTargetForConflictsIn: `me` writes what the transactions `reads` picks have read.
    fn conflicts_in(&mut self, me: u64, reads: impl Fn(&Sxact) -> bool) -> Result<()> {
        self.wrote.insert(me);
        let snap = self.get(me).map_or(0, |m| m.snapshot_ts);
        // (Those that committed before its snapshot aren't concurrent, and aren't gone over.)
        let since = self.done.range((snap.saturating_add(1), 0)..).map(|d| &d.1);
        let mut readers: Vec<u64> = self
            .active
            .iter()
            .chain(since)
            .filter(|id| **id != me && self.sx.get(id).is_some_and(|s| !s.doomed && reads(s)))
            .copied()
            .collect();
        readers.sort_unstable();
        for r in readers {
            if !self.conflict_exists(r, me) {
                self.flag_rw_conflict(me, r, me)?;
            }
        }
        Ok(())
    }

    /// `me` met what these transactions wrote.
    fn conflicts_out(&mut self, me: u64, mut writers: Vec<u64>) -> Result<()> {
        writers.sort_unstable();
        writers.dedup();
        for w in writers {
            self.conflict_out(me, w)?;
        }
        Ok(())
    }
}

impl Ssi {
    /// GetSerializableTransactionSnapshotInt: transaction `id` of backend `pid` took its
    /// snapshot. False: it needn't be tracked (read only, with no concurrent writable
    /// serializable transaction). One past `pre_commit` still counts, prepared or in the middle
    /// of its COMMIT (WritableSxactCount goes down as it ends, SxactIsCommitted comes then):
    /// this snapshot doesn't see it, and what it wrote may be missing beside what it had read
    /// before another one's commit.
    ///
    /// `snapshot` takes that snapshot (its store timestamp), under the lock `finish` takes: a
    /// writer it doesn't see is still tracked then, and stays so while this one is. (Taken before,
    /// a writer that ended in between was gone, with what it wrote and its conflicts: nothing told
    /// this transaction that it reads around it.)
    /// An error of it (an imported snapshot whose transaction has ended) registers nothing.
    ///
    /// Lock order: the store's commit lock (`committing` runs under it), then this lock, then what
    /// `snapshot` takes: the exports' lock (`Xids::import`), a transaction ids' lock or a session's
    /// slot, the store's table of pins. Nothing else runs under this lock, and nobody may take it
    /// holding one of those: `txn::xids` and `SnapshotPin` know nothing of SSI. `finish`,
    /// `pre_commit` and the drops of a snapshot and an export each let go of one before the next.
    ///
    /// `imported`: the snapshot is older than this moment, and a writer that has committed since
    /// may have made it unsafe for a READ ONLY transaction (as `finish` finds for those registered
    /// by then). PostgreSQL 18.6 asks only for the writers still open.
    pub fn register(&self, id: u64, pid: i32, read_only: bool, imported: bool, snapshot: impl FnOnce() -> Result<u64>) -> Result<bool> {
        let mut st = self.st.lock();
        let snapshot_ts = snapshot()?;
        let ro_unsafe = read_only
            && imported
            && st.sx.values().any(|w| w.did_write && w.conflict_out && w.commit_ts.is_some_and(|c| c > snapshot_ts));
        let writable: Vec<u64> = st
            .active()
            .filter(|(_, s)| !s.declared_ro && !s.doomed && !ro_unsafe)
            .map(|(i, _)| *i)
            .collect();
        if read_only && writable.is_empty() && !ro_unsafe {
            return Ok(false);
        }
        let s = Sxact {
            pid,
            declared_ro: read_only,
            read_only,
            last_commit_before_snapshot: st.last_commit_seq,
            snapshot_ts,
            possible_unsafe: if read_only { writable.clone() } else { Vec::new() },
            ro_unsafe,
            ..Default::default()
        };
        st.add(id, s);
        if read_only {
            for w in writable {
                if let Some(w) = st.sx.get_mut(&w) {
                    w.possible_unsafe.push(id);
                }
            }
        }
        Ok(true)
    }

    /// GetSafeSnapshot (SERIALIZABLE READ ONLY DEFERRABLE): wait until the writable
    /// transactions concurrent with this snapshot have finished. Ok(true): the snapshot is
    /// safe (and needs no tracking); Ok(false): it isn't, take another.
    pub fn wait_safe(&self, id: u64, w: &super::locks::Waits<'_>) -> Result<bool> {
        let mut st = self.st.lock();
        if let Some(s) = st.sx.get_mut(&id) {
            s.deferrable_waiting = true;
        }
        loop {
            let Some(s) = st.get(id) else { return Ok(true) };
            if s.ro_unsafe {
                st.release_one(id);
                return Ok(false);
            }
            if s.possible_unsafe.is_empty() {
                st.release_one(id);
                return Ok(true);
            }
            // (GetSafeSnapshot's ProcWaitForSignal takes interrupts: a cancel, the
            // statement's or the transaction's timeout; it's no lock: lock_timeout isn't.)
            let now = std::time::Instant::now();
            let fail = if w.cancel.load(Ordering::Relaxed) {
                Some(Error::new(code::QUERY_CANCELED, "canceling statement due to user request"))
            } else if w.deadline.is_some_and(|d| now >= d) {
                Some(Error::new(code::QUERY_CANCELED, "canceling statement due to statement timeout"))
            } else if w.txn_deadline.is_some_and(|d| now >= d) {
                Some(super::locks::transaction_timeout())
            } else {
                None
            };
            if let Some(e) = fail {
                st.release_one(id);
                return Err(e);
            }
            let mut wake = now + Duration::from_millis(50);
            for d in [w.deadline, w.txn_deadline].into_iter().flatten() {
                wake = wake.min(d);
            }
            self.cv.wait_for(&mut st, wake.saturating_duration_since(now));
        }
    }

    /// GetSafeSnapshotBlockingPids: the backends whose transactions backend `pid`'s
    /// deferrable snapshot waits for.
    pub fn safe_snapshot_blockers(&self, pid: i32) -> Vec<i32> {
        let st = self.st.lock();
        let Some(s) = st.active().map(|(_, s)| s).find(|s| s.pid == pid && s.deferrable_waiting)
        else {
            return Vec::new();
        };
        s.possible_unsafe.iter().filter_map(|w| st.get(*w)).map(|w| w.pid).collect()
    }

    /// The backends that wait for a safe snapshot now (pg_stat_activity's wait_event SafeSnapshot).
    pub fn waiting_for_safe(&self) -> Vec<i32> {
        self.st.lock().active().filter(|(_, s)| s.deferrable_waiting).map(|(_, s)| s.pid).collect()
    }

    /// Whether `id` is tracked.
    pub fn tracked(&self, id: u64) -> bool {
        self.st.lock().sx.contains_key(&id)
    }

    pub fn set_xid(&self, id: u64, xid: u64) {
        if let Some(s) = self.st.lock().sx.get_mut(&id) {
            s.xid = xid;
        }
    }

    /// SerializationNeededForRead: false once it no longer takes part (its read-only
    /// snapshot turned out safe: it drops out, ReleasePredicateLocks).
    pub fn needed_for_read(&self, id: u64) -> bool {
        let mut st = self.st.lock();
        match st.get(id) {
            None => false,
            Some(s) if s.ro_safe => {
                st.release_one(id);
                false
            }
            Some(_) => true,
        }
    }

    /// Its SIRead locks are now these.
    pub fn set_locks(&self, id: u64, locks: &[Target]) {
        if let Some(s) = self.st.lock().sx.get_mut(&id) {
            s.locks.clear();
            s.locks.extend_from_slice(locks);
        }
    }

    /// The tracked transactions that changed row `key` of `rel`: what reading its version
    /// conflicts out to.
    pub fn read_row(&self, id: u64, rel: u32, key: &[u8]) -> Result<()> {
        let mut st = self.st.lock();
        let k = (rel, key.to_vec());
        let writers = st.writers(id, |s| s.writes.contains(&k));
        st.conflicts_out(id, writers)
    }

    /// A sequential scan of `rel` meets every tuple there: it conflicts out to every
    /// concurrent transaction that changed the relation.
    pub fn read_relation(&self, id: u64, rel: u32) -> Result<()> {
        let mut st = self.st.lock();
        let writers = st.writers(id, |s| s.rels.contains(&rel));
        st.conflicts_out(id, writers)
    }

    /// An index scan over these entry ranges of `index` meets the entries concurrent
    /// transactions added there (and their heap tuples), and those added from now on meet it
    /// (`wrote_entry`).
    pub fn read_entries(&self, id: u64, index: u32, ranges: &[(Vec<u8>, Vec<u8>)]) -> Result<()> {
        let mut st = self.st.lock();
        if let Some(m) = st.sx.get_mut(&id) {
            // (A lock on the whole index says it all.)
            if m.locked(&(index, None, None)) {
                m.ranges.remove(&index);
            } else {
                let read = m.ranges.entry(index).or_default();
                ranges.iter().for_each(|(lo, hi)| read.add(lo, hi));
            }
        }
        let writers = st.writers(id, |s| s.entries.iter().any(|(ix, e)| *ix == index && ranges.iter().any(|(lo, hi)| e >= lo && e < hi)));
        st.conflicts_out(id, writers)
    }

    /// A tuple lock on the version (committed at `ts`) of row `key` of `rel`, for a table
    /// whose tuples have no modelled ids.
    pub fn lock_row_version(&self, id: u64, rel: u32, key: &[u8], ts: u64) {
        if let Some(s) = self.st.lock().sx.get_mut(&id) {
            s.row_versions.insert((rel, key.to_vec(), ts));
        }
    }

    /// CheckForSerializableConflictIn: `id` writes `targets` (its tuple, page and relation,
    /// or an index page and the index); `row` names the row it changes, if any, and
    /// `version` the version (committed at that timestamp) it replaces when that has no
    /// tuple id. `sizes`: the pages of the indexes known by them alone.
    pub fn write(
        &self,
        id: u64,
        row: Option<(u32, &[u8])>,
        targets: &[Target],
        sizes: &[(u32, u64)],
        version: Option<u64>,
    ) -> Result<()> {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get_mut(&id) else { return Ok(()) };
        if m.doomed {
            return Err(failure(
                "Canceled on identification as a pivot, during conflict in checking".into(),
            ));
        }
        m.did_write = true;
        if let Some((rel, key)) = row {
            m.writes.insert((rel, key.to_vec()));
            m.rels.insert(rel);
            if let Some(ts) = version {
                let v = (rel, key.to_vec(), ts);
                st.conflicts_in(id, |s| s.row_versions.contains(&v))?;
            }
        }
        for t in targets {
            if let (rel, Some(page), None) = *t
                && let Some(m) = st.sx.get_mut(&id)
            {
                m.pages.insert((rel, page));
            }
            st.conflicts_in(id, |s| s.locked(t))?;
        }
        for &(index, size) in sizes {
            if let Some(m) = st.sx.get_mut(&id) {
                note_size(&mut m.write_sizes, index, size);
            }
            st.conflicts_in(id, |s| moved(&s.read_sizes, index, size))?;
        }
        Ok(())
    }

    /// A scan read these pages of `index` (one whose entries the engine doesn't keep as
    /// keys, GiST): it meets what concurrent transactions wrote there.
    /// It has `size` pages. (Not for a scan that has said what it searches for (`read_area`): it
    /// meets the rows added there, `rows_added`, whichever pages they are on.)
    pub fn read_pages(&self, id: u64, index: u32, pages: &[u32], size: u64) -> Result<()> {
        let mut st = self.st.lock();
        if let Some(m) = st.sx.get_mut(&id) {
            note_size(&mut m.read_sizes, index, size);
        }
        let writers = st.writers(id, |s| {
            pages.iter().any(|p| s.pages.contains(&(index, *p))) || moved(&s.write_sizes, index, size) || s.added_to.contains(&index)
        });
        st.conflicts_out(id, writers)
    }

    /// An index entry `id` adds: what index scans of concurrent readers meet from here on, and a
    /// conflict in from those that read its place before. Both at once, as _bt_doinsert checks
    /// holding the leaf page it inserts on: `write`'s check comes earlier, and a scan between the
    /// two found neither the entry nor a writer to tell.
    pub fn wrote_entry(&self, id: u64, index: u32, entry: &[u8]) -> Result<()> {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get_mut(&id) else { return Ok(()) };
        m.entries.push((index, entry.to_vec()));
        st.conflicts_in(id, |s| s.locked(&(index, None, None)) || s.ranges.get(&index).is_some_and(|r| r.holds(entry)))
    }

    /// `id` searches GiST index `index` for the points of `area`: whoever adds one there from here
    /// on meets it (`wrote_row`).
    pub fn read_area(&self, id: u64, index: u32, area: Area) {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get_mut(&id) else { return };
        let areas = m.areas.entry(index).or_default();
        if areas.iter().any(|a| a.with(&area) == *a) {
            return;
        }
        if areas.len() < MAX_AREAS {
            areas.push(area);
        } else if let Some(last) = areas.last_mut() {
            *last = last.with(&area);
        }
    }

    /// `wrote_entry` for a row added to an index read by its rows (GiST, GIN, SP-GiST, BRIN, an
    /// extension's), whose scans find it by their conditions (`rows_added`). `point`: its place in
    /// a GiST index of points.
    pub fn wrote_row(&self, id: u64, index: u32, row: &[Value], point: Option<(f64, f64)>) -> Result<()> {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get_mut(&id) else { return Ok(()) };
        if !m.added_to.contains(&index) {
            let rows = m.rows.entry(index).or_default();
            if rows.len() < MAX_ROWS {
                rows.push(Arc::new(row.to_vec()));
            } else {
                m.rows.remove(&index);
                m.added_to.insert(index);
            }
        }
        st.conflicts_in(id, |s| s.locked(&(index, None, None)) || s.areas.get(&index).is_some_and(|a| a.iter().any(|a| a.holds(point))))
    }

    /// The rows other tracked transactions added to `index`, for a scan of it to check its
    /// conditions on: it conflicts out to the writers of those it meets (`met`). (None: a row
    /// nobody knows any more.)
    pub fn rows_added(&self, id: u64, index: u32) -> Vec<(u64, Option<Arc<Vec<Value>>>)> {
        let st = self.st.lock();
        let others = st.wrote.iter().filter(|w| **w != id).filter_map(|w| st.sx.get(w).map(|s| (w, s)));
        others
            .flat_map(|(w, s)| {
                let lost = s.added_to.contains(&index).then_some((*w, None));
                s.rows.get(&index).into_iter().flatten().map(|r| (*w, Some(r.clone()))).chain(lost)
            })
            .collect()
    }

    /// CheckTableForSerializableConflictIn: `id` empties or drops table `rel`, writing whatever
    /// others have read of it, and what they have written to it: gone with the rest, so they come
    /// before `id`, which mustn't have read around them then. (PostgreSQL 18.6 asks for the reads'
    /// locks alone: a row inserted since `id` counted the table is lost there.)
    pub fn write_table(&self, id: u64, rel: u32) -> Result<()> {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get_mut(&id) else { return Ok(()) };
        m.did_write = true;
        st.conflicts_in(id, |s| {
            s.locks.iter().any(|l| l.0 == rel) || s.whole.contains(&rel) || s.rels.contains(&rel) || s.row_versions.iter().any(|v| v.0 == rel)
        })
    }

    /// TransferPredicateLocksToHeapRelation: the pages, tuples or entries of `of` (table `rel` and
    /// its indexes whose rows are stored anew, or an index of it that is dropped or built again)
    /// aren't what a later writer names: who has a lock there has one on all of `rel`.
    pub fn whole_table(&self, rel: u32, of: &[u32]) {
        let mut st = self.st.lock();
        for s in st.sx.values_mut() {
            let read = |x: u32| of.contains(&x);
            if !s.whole.contains(&rel)
                && (s.locks.iter().any(|l| read(l.0)) || s.ranges.keys().any(|i| read(*i)) || s.row_versions.iter().any(|v| read(v.0)))
            {
                s.whole.push(rel);
            }
        }
    }

    /// `id` met what `writers` wrote.
    pub fn met(&self, id: u64, writers: Vec<u64>) -> Result<()> {
        self.st.lock().conflicts_out(id, writers)
    }

    /// `id`'s COMMIT has timestamp `ts`, and nobody sees its writes yet (the store's commit lock
    /// is held). From here to `finish` it may be visible: a snapshot that sees it isn't concurrent
    /// with it, and one that sees it but not a transaction with a conflict out to it isn't safe.
    pub fn committing(&self, id: u64, ts: u64) {
        if let Some(m) = self.st.lock().sx.get_mut(&id) {
            m.landed_ts = Some(ts);
        }
    }

    /// PreCommit_CheckForSerializationFailure.
    pub fn pre_commit(&self, id: u64) -> Result<()> {
        let mut st = self.st.lock();
        let Some(m) = st.get(id) else { return Ok(()) };
        if m.doomed {
            return Err(failure(
                "Canceled on identification as a pivot, during commit attempt".into(),
            ));
        }
        let mut doom = Vec::new();
        for near in &m.in_conflicts {
            let Some(n) = st.get(*near) else { continue };
            if n.committed || n.doomed {
                continue;
            }
            let dangerous = n.in_conflicts.iter().any(|far| {
                *far == id
                    || st
                        .get(*far)
                        .is_some_and(|f| !f.committed && !f.read_only && !f.doomed)
            });
            if dangerous {
                if n.prepared {
                    return Err(failure(
                        "Canceled on commit attempt with conflict in from prepared pivot".into(),
                    ));
                }
                doom.push(*near);
            }
        }
        for d in doom {
            if let Some(n) = st.sx.get_mut(&d) {
                n.doomed = true;
            }
        }
        st.last_commit_seq += 1;
        let seq = st.last_commit_seq;
        let m = st.sx.get_mut(&id).unwrap();
        m.prepare_seq = seq;
        m.prepared = true;
        Ok(())
    }

    /// ReleasePredicateLocks: `id` committed (at store time `ts`) or rolled back.
    pub fn finish(&self, id: u64, commit: bool, ts: u64) {
        let mut st = self.st.lock();
        let Some(m) = st.sx.get(&id) else { return };
        let declared_ro = m.declared_ro;
        let did_write = m.did_write;
        st.last_commit_seq += commit as u64;
        let seq = st.last_commit_seq;
        {
            let m = st.sx.get_mut(&id).unwrap();
            if commit {
                m.committed = true;
                m.commit_seq = seq;
                m.commit_ts = Some(ts);
                if !m.did_write {
                    m.read_only = true;
                }
            } else {
                m.doomed = true;
                m.rolled_back = true;
                m.prepared = false;
            }
        }
        if declared_ro {
            let links = st.sx[&id].possible_unsafe.clone();
            for rw in links {
                st.release_unsafe(id, rw);
            }
        }
        // Conflicts out to committed transactions make it "conflict out"; those that can
        // no longer matter go.
        let read_only = st.sx[&id].read_only;
        if commit && !read_only && st.sx[&id].recovered {
            // (It isn't known which one, nor when that committed: before anything.)
            let m = st.sx.get_mut(&id).unwrap();
            m.conflict_out = true;
            m.earliest_out_conflict_commit = 0;
        }
        let outs = st.sx[&id].out_conflicts.clone();
        for w in outs {
            let Some(ws) = st.get(w) else { continue };
            let (w_committed, w_prepare, w_lcbs) =
                (ws.committed, ws.prepare_seq, ws.last_commit_before_snapshot);
            // (One whose commit came before this one and hasn't reached its own `finish`: readers
            // may see it by now. PostgreSQL waits for SXACT_FLAG_COMMITTED, set after the commit is
            // visible: a READ ONLY snapshot taken between the two is called safe there, and reads
            // the later one's changes without the earlier one's.)
            let w_first = w_committed || ws.landed_ts.is_some_and(|c| c < ts);
            if commit && !read_only && w_first {
                let m = st.sx.get_mut(&id).unwrap();
                if !m.conflict_out || w_prepare < m.earliest_out_conflict_commit {
                    m.earliest_out_conflict_commit = w_prepare;
                }
                m.conflict_out = true;
            }
            if !commit || w_committed || w_lcbs >= st.last_commit_seq {
                st.release_conflict(id, w);
            }
        }
        let ins = st.sx[&id].in_conflicts.clone();
        for r in ins {
            let release = st.get(r).is_none_or(|rs| rs.committed || rs.read_only);
            if !commit || release {
                st.release_conflict(r, id);
            }
        }
        if !declared_ro {
            let ros = st.sx[&id].possible_unsafe.clone();
            let m = &st.sx[&id];
            let (conflict_out, earliest) = (m.conflict_out, m.earliest_out_conflict_commit);
            for ro in ros {
                let lcbs = st.get(ro).map_or(0, |r| r.last_commit_before_snapshot);
                if commit && did_write && conflict_out && earliest <= lcbs {
                    st.flag_unsafe(ro);
                } else {
                    st.release_unsafe(ro, id);
                    if let Some(r) = st.sx.get_mut(&ro)
                        && r.possible_unsafe.is_empty()
                    {
                        r.ro_safe = true;
                    }
                }
            }
        }
        if commit {
            st.active.remove(&id);
            st.done.insert((ts, id));
        } else {
            st.release_one(id);
        }
        st.clear_old();
        drop(st);
        self.cv.notify_all();
    }

    /// PostPrepare_PredicateLocks: `id` (past `pre_commit`) belongs to no backend any more.
    /// (PredicateLockTwoPhaseFinish takes it to have written something.)
    pub fn detach(&self, id: u64) {
        if let Some(m) = self.st.lock().sx.get_mut(&id) {
            m.pid = 0;
            m.did_write = true;
        }
    }

    /// What a prepared transaction's state record keeps of `id` (AtPrepare_PredicateLocks): its
    /// SIRead locks and what it changed. Not the conflicts: more may come after it prepares.
    pub fn prepared_state(&self, id: u64) -> Option<Prepared> {
        let st = self.st.lock();
        let m = st.get(id)?;
        let by_pages = |index: &u32| m.read_sizes.contains_key(index) || m.areas.contains_key(index);
        let mut locks: Vec<Target> = m.locks.iter().filter(|l| !by_pages(&l.0)).copied().collect();
        // (An index known by its pages is laid out from its rows again: all of it.)
        locks.extend(m.whole.iter().chain(m.read_sizes.keys()).chain(m.areas.keys()).map(|r| (*r, None, None)));
        let sorted = |mut v: Vec<_>| {
            v.sort();
            v
        };
        let mut added_to: Vec<u32> = m.rows.keys().chain(m.write_sizes.keys()).chain(&m.added_to).copied().collect();
        added_to.sort_unstable();
        added_to.dedup();
        let mut versions: Vec<_> = m.row_versions.iter().cloned().collect();
        versions.sort();
        let mut ranges: Vec<_> = m.ranges.iter().flat_map(|(i, r)| r.0.iter().map(|(l, h)| (*i, l.clone(), h.clone()))).collect();
        ranges.sort();
        Some(Prepared { locks, writes: sorted(m.writes.iter().cloned().collect()), versions, entries: sorted(m.entries.clone()), ranges, added_to })
    }

    /// predicatelock_twophase_recover: a prepared serializable transaction found at startup,
    /// tracked again with its SIRead locks and writes, and taken to have conflicts in and out.
    pub fn recover_prepared(&self, id: u64, xid: u64, read_only: bool, p: Prepared) {
        let mut st = self.st.lock();
        st.last_commit_seq += 1;
        let seq = st.last_commit_seq;
        let mut ranges: HashMap<u32, Ranges> = HashMap::new();
        p.ranges.iter().for_each(|(i, lo, hi)| ranges.entry(*i).or_default().add(lo, hi));
        st.wrote.insert(id);
        st.add(
            id,
            Sxact {
                xid,
                declared_ro: read_only,
                read_only,
                did_write: true,
                prepared: true,
                recovered: true,
                prepare_seq: seq,
                last_commit_before_snapshot: seq.saturating_sub(1),
                rels: p.writes.iter().map(|w| w.0).collect(),
                locks: p.locks,
                writes: p.writes.into_iter().collect(),
                row_versions: p.versions.into_iter().collect(),
                entries: p.entries,
                ranges,
                added_to: p.added_to.into_iter().collect(),
                ..Default::default()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reports that committed beside a prepared writer are kept until it ends, and a new one's
    /// snapshot, reads and commit don't go over them; what they read still counts for a writer that
    /// is open, and all go with the last one.
    #[test]
    fn committed_readers_are_kept_apart() {
        let ssi = Ssi::default();
        let (prepared, open) = (1, 2);
        for id in [prepared, open] {
            assert!(ssi.register(id, id as i32, false, false, || Ok(10)).unwrap());
        }
        ssi.write(prepared, Some((7, b"row")), &[(7, None, None)], &[], None).unwrap();
        ssi.pre_commit(prepared).unwrap();
        ssi.detach(prepared);
        for id in 100..1100 {
            assert!(ssi.register(id, 9, true, false, || Ok(10)).unwrap());
            ssi.set_locks(id, &[(8, None, None)]);
            ssi.read_relation(id, 7).unwrap();
            ssi.pre_commit(id).unwrap();
            ssi.finish(id, true, 10 + id);
        }
        let sizes = |ssi: &Ssi| {
            let st = ssi.st.lock();
            (st.sx.len(), st.active.len(), st.wrote.len(), st.done.len())
        };
        assert_eq!(sizes(&ssi), (1002, 2, 1, 1000));
        ssi.write(open, Some((8, b"row")), &[(8, None, None)], &[], None).unwrap();
        assert_eq!(ssi.st.lock().sx[&open].in_conflicts.len(), 1000, "each has read what the open one writes");
        // One that began after they ended isn't concurrent with them.
        assert!(ssi.register(3, 3, false, false, || Ok(2000)).unwrap());
        ssi.write(3, Some((8, b"other")), &[(8, None, None)], &[], None).unwrap();
        assert!(ssi.st.lock().sx[&3].in_conflicts.is_empty());
        ssi.finish(3, false, 0);
        ssi.finish(prepared, true, 5000);
        assert_eq!(sizes(&ssi), (1002, 1, 2, 1001));
        ssi.finish(open, false, 0);
        assert_eq!(sizes(&ssi), (0, 0, 0, 0));
    }

    /// A writer of many rows in an index read by its rows keeps some of them, then none: every scan
    /// of that index meets it.
    #[test]
    fn many_rows_become_the_whole_index() {
        let ssi = Ssi::default();
        assert!(ssi.register(1, 1, false, false, || Ok(10)).unwrap());
        for i in 0..MAX_ROWS as i32 {
            ssi.wrote_row(1, 5, &[Value::Int4(i)], None).unwrap();
        }
        assert_eq!(ssi.rows_added(2, 5).len(), MAX_ROWS);
        ssi.wrote_row(1, 5, &[Value::Int4(-1)], None).unwrap();
        ssi.wrote_row(1, 5, &[Value::Int4(-2)], None).unwrap();
        ssi.wrote_row(1, 6, &[Value::Int4(0)], None).unwrap();
        let met = ssi.rows_added(2, 5);
        assert!(met.len() == 1 && met[0].0 == 1 && met[0].1.is_none());
        assert_eq!(ssi.rows_added(2, 6).len(), 1);
    }
}
