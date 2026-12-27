//! Transaction ids as Postgres hands them out: cluster-wide, never reused, given to a
//! transaction when it first writes (or asks for one), and remembered as running, committed
//! or aborted for snapshots and pg_xact_status().

use super::aborted::Aborted;
use crate::error::{Error, Result, code};
use crate::types::snapshot::Snapshot;
use parking_lot::Mutex;
use std::collections::BTreeSet;

/// Postgres's FirstNormalTransactionId: 0 to 2 are reserved.
pub const FIRST_NORMAL_XID: u64 = 3;
/// Where a new cluster's ids start: Postgres's initdb leaves the next id (and the frozen
/// horizon, datfrozenxid) here, its own transactions frozen and their status gone.
pub const INITDB_XID: u64 = 745;

/// How many ids are reserved at once: the counter saved is ahead of those handed out, or behind them by one reservation at
/// most, when the server ends as it is being saved.
pub const RESERVED: u64 = 1024;
/// How many of the newest ids' states `status` reads without the state's mutex (`Recent`).
const RECENT: usize = 4096;

/// The newest ids' states, read without the state's mutex: a slot per id modulo its size,
/// holding (id << 2) | state, written under the mutex as an id is assigned (running), ends
/// (committed or aborted) or runs again (`recover_running`). A slot holding another id says
/// nothing of this one: `status` takes the mutex. The size models look up the state of
/// every writer of the rows they reach that their thread hasn't seen end: about 20 times a
/// short write transaction, each a lock of the mutex every session shares.
struct Recent(Box<[std::sync::atomic::AtomicU64]>);

impl Recent {
    const RUNNING: u64 = 1;
    const COMMITTED: u64 = 2;
    const ABORTED: u64 = 3;

    fn new() -> Recent {
        Recent((0..RECENT).map(|_| std::sync::atomic::AtomicU64::new(0)).collect())
    }

    /// (Under the state's mutex.)
    fn set(&self, xid: u64, state: u64) {
        self.0[xid as usize % RECENT].store((xid << 2) | state, std::sync::atomic::Ordering::Release);
    }

    fn get(&self, xid: u64) -> Option<&'static str> {
        let v = self.0[xid as usize % RECENT].load(std::sync::atomic::Ordering::Acquire);
        if v >> 2 != xid {
            return None;
        }
        match v & 3 {
            Self::RUNNING => Some("in progress"),
            Self::COMMITTED => Some("committed"),
            Self::ABORTED => Some("aborted"),
            _ => None,
        }
    }
}

/// An exported snapshot (ExportSnapshot's file): what SET TRANSACTION SNAPSHOT installs and
/// checks.
pub struct Exported {
    /// The exporting transaction: its database (`Database::instance`) and lock owner id.
    pub db: u64,
    pub owner: u64,
    /// The database's oid (what "a different database" compares).
    pub db_oid: u32,
    pub ts: u64,
    pub serializable: bool,
    pub read_only: bool,
    /// Its xmin, held back for whoever imports it, whatever the exporter does since. None: the exporting
    /// transaction has failed, importing it is refused (its file goes with the ROLLBACK).
    pub xmin: Option<SnapshotXmin>,
    /// Keeps the snapshot's versions while it's exported.
    pub pin: crate::storage::SnapshotPin,
}

struct State {
    next: u64,
    /// Ids below this may have been handed out (persisted ahead of `next`).
    reserved: u64,
    running: BTreeSet<u64>,
    /// The running ones that are subtransactions' (a snapshot's subxip, not its xip).
    subs: BTreeSet<u64>,
    /// Every one since the start: an ended id that isn't here committed.
    aborted: Aborted,
    /// In `complete_from..next`, every id was assigned or recovered here.
    complete_from: u64,
    /// Failed syncs, by database and commit timestamp. Like the abort
    /// history, needed only when reopening within the same engine.
    uncertain: Vec<(u32, u64, Vec<u64>)>,
    latest_completed: u64,
    /// The xmins of the snapshots transactions hold (PGPROC.xmin), by registration, with
    /// how many hold each.
    snapshots: std::collections::BTreeMap<u64, usize>,
    /// The same, by the transaction (lock owner) holding them (GetCurrentVirtualXIDs).
    owners: std::collections::HashMap<u64, Vec<u64>>,
    /// Transactions building an index on plain columns concurrently (PROC_IN_SAFE_IC):
    /// other concurrent builds don't wait for their snapshots.
    safe_ic: BTreeSet<u64>,
}

pub struct Xids {
    state: crate::counter::Padded<Mutex<State>>,
    /// The newest ids' states, for `status` without the mutex (an engine's table only: a
    /// database outside one has none).
    recent: Option<Recent>,
    /// The snapshots pg_export_snapshot() exported, by identifier, until the exporting
    /// transaction ends (cluster-wide, like Postgres's pg_snapshots directory).
    exported: Mutex<std::collections::HashMap<String, Exported>>,
    /// Ids before this (and after the special ones) have no status any more.
    oldest: u64,
    persist: Box<dyn Fn(u64) + Send + Sync>,
    /// This table's own number in the process (`uid`).
    uid: u64,
    /// `horizon` as of the state's last change (`publish`): readers (pruning, the size
    /// models' per-row upkeep) load it instead of taking the state's mutex.
    horizon_now: std::sync::atomic::AtomicU64,
    /// How many times `xmin_now`'s inputs changed (a transaction id ended, or ran again at
    /// recovery), counted under the state's mutex: Postgres's xactCompletionCount. A
    /// snapshot whose count is still this one would get its xmin again
    /// (GetSnapshotDataReuse).
    completions: std::sync::atomic::AtomicU64,
    /// `xmin_now` as of the state's last change (`publish`), stored before `completions`
    /// counts it: what a session registers in its slot (`register_snapshot_in`).
    run_now: std::sync::atomic::AtomicU64,
    /// Past startup, recovery gaps and the highest abort. Below run_now
    /// these ids must have committed.
    committed_from: std::sync::atomic::AtomicU64,
    /// The sessions' slots of registered xmins (`xmin_slot`), which `publish` reads.
    slots: Mutex<Vec<std::sync::Arc<XminShared>>>,
}

/// One session's registered snapshot xmins (its PGPROC.xmin): kept under a mutex of its
/// own, the oldest published in `min`. Registering one and letting it go write only this
/// session's cache lines, where the state's mutex is every session's; `publish` reads the
/// slots' oldest into the horizon. A registration reads `Xids::run_now`, stores its xmin
/// and reads `run_now` again (a change meanwhile: it registers the new one), and `publish`
/// stores `run_now` before it reads the slots, all sequentially consistent: one that
/// `publish` missed then sees the xmin it published, which the horizon is no newer than.
pub struct XminSlot {
    /// The table it belongs to: its registrations reach it through the slot, a reference
    /// count of this session's, not one every session's count.
    xids: std::sync::Arc<Xids>,
    shared: std::sync::Arc<XminShared>,
}

impl std::ops::Deref for XminSlot {
    type Target = XminShared;
    fn deref(&self) -> &XminShared {
        &self.shared
    }
}

/// What `publish` reads of a slot (made by its session's thread, as `PinSlot` is).
pub struct XminShared {
    entries: Mutex<Vec<(u64, Option<u64>)>>,
    /// The oldest registered xmin, u64::MAX for none.
    min: std::sync::atomic::AtomicU64,
}

impl XminShared {
    fn add(&self, xmin: u64, owner: Option<u64>) {
        let mut e = self.entries.lock();
        e.push((xmin, owner));
        if xmin < self.min.load(std::sync::atomic::Ordering::Relaxed) {
            self.min.store(xmin, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Let one registration go; true when the slot's oldest moved on.
    fn remove(&self, xmin: u64, owner: Option<u64>) -> bool {
        let mut e = self.entries.lock();
        if let Some(i) = e.iter().position(|x| *x == (xmin, owner)) {
            e.swap_remove(i);
        }
        let min = e.iter().map(|x| x.0).min().unwrap_or(u64::MAX);
        if min != self.min.load(std::sync::atomic::Ordering::Relaxed) {
            self.min.store(min, std::sync::atomic::Ordering::SeqCst);
            return true;
        }
        false
    }
}

/// A snapshot's xmin, registered (`Xids::register_snapshot`) until this is dropped.
pub struct SnapshotXmin {
    /// Its table, unless it is registered in a slot (which holds it).
    table: Option<std::sync::Arc<Xids>>,
    xmin: u64,
    owner: Option<u64>,
    /// `Xids::completions` when the xmin was found.
    seen: u64,
    /// The session's slot it is registered in (None: the state's tables).
    slot: Option<std::sync::Arc<XminSlot>>,
}

impl SnapshotXmin {
    fn xids(&self) -> &std::sync::Arc<Xids> {
        match (&self.slot, &self.table) {
            (Some(s), _) => &s.xids,
            (None, Some(t)) => t,
            (None, None) => unreachable!("a registration without its table"),
        }
    }

    pub fn xmin(&self) -> u64 {
        self.xmin
    }

    /// A snapshot taken now would have another xmin: a transaction id ended since this one
    /// was found.
    pub fn stale(&self) -> bool {
        self.xids().completions.load(std::sync::atomic::Ordering::Acquire) != self.seen
    }
}

impl Drop for SnapshotXmin {
    fn drop(&mut self) {
        if let Some(slot) = &self.slot {
            // (An xmin older than `xmin_now` may be what holds the horizon back; one that is
            // `xmin_now` can't be: the horizon is no newer than it.)
            if slot.remove(self.xmin, self.owner)
                && self.xmin < slot.xids.run_now.load(std::sync::atomic::Ordering::SeqCst)
            {
                let s = slot.xids.state.lock();
                slot.xids.publish(&s);
            }
            return;
        }
        let xids = self.xids().clone();
        let mut s = xids.state.lock();
        if let Some(n) = s.snapshots.get_mut(&self.xmin) {
            *n -= 1;
            if *n == 0 {
                s.snapshots.remove(&self.xmin);
            }
        }
        if let Some(o) = self.owner
            && let Some(v) = s.owners.get_mut(&o)
        {
            if let Some(i) = v.iter().position(|x| *x == self.xmin) {
                v.swap_remove(i);
            }
            if v.is_empty() {
                s.owners.remove(&o);
            }
        }
        xids.publish(&s);
    }
}

impl std::fmt::Debug for SnapshotXmin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SnapshotXmin({})", self.xmin)
    }
}

impl std::fmt::Debug for Xids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Xids")
            .field("next", &self.state.lock().next)
            .finish()
    }
}

impl Xids {
    /// Ids from `next` on; `persist` durably records how far they may have gone.
    pub fn new(next: u64, persist: impl Fn(u64) + Send + Sync + 'static) -> Xids {
        Self::with_recent(next, persist, true)
    }

    fn with_recent(next: u64, persist: impl Fn(u64) + Send + Sync + 'static, recent: bool) -> Xids {
        let next = next.max(FIRST_NORMAL_XID);
        Xids {
            state: crate::counter::Padded(Mutex::new(State {
                next,
                reserved: next,
                running: BTreeSet::new(),
                subs: BTreeSet::new(),
                aborted: Aborted::default(),
                complete_from: next,
                uncertain: Vec::new(),
                latest_completed: next - 1,
                snapshots: Default::default(),
                owners: Default::default(),
                safe_ic: BTreeSet::new(),
            })),
            recent: recent.then(Recent::new),
            exported: Mutex::new(std::collections::HashMap::new()),
            oldest: FIRST_NORMAL_XID,
            persist: Box::new(persist),
            uid: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            horizon_now: std::sync::atomic::AtomicU64::new(next),
            completions: std::sync::atomic::AtomicU64::new(0),
            run_now: std::sync::atomic::AtomicU64::new(next),
            committed_from: std::sync::atomic::AtomicU64::new(next),
            slots: Mutex::new(Vec::new()),
        }
    }

    /// The horizon the state gives now, for `horizon` (under the state's mutex: every change
    /// that can move it publishes it before the mutex is let go), the slots' xmins counted.
    fn publish(&self, s: &State) {
        let run = Self::xmin_now(s);
        // (Before the slots are read: `XminSlot`.)
        self.run_now.store(run, std::sync::atomic::Ordering::SeqCst);
        let mut h = s.snapshots.first_key_value().map_or(run, |(x, _)| run.min(*x));
        for slot in self.slots.lock().iter() {
            h = h.min(slot.min.load(std::sync::atomic::Ordering::SeqCst));
        }
        self.horizon_now.store(h, std::sync::atomic::Ordering::Release);
    }

    /// A slot for one session's snapshot xmins (`register_snapshot_in`), read by the
    /// horizon for as long as a registration or its session holds it.
    pub fn xmin_slot(self: &std::sync::Arc<Self>) -> std::sync::Arc<XminSlot> {
        let shared = std::sync::Arc::new(XminShared {
            entries: Mutex::new(Vec::new()),
            min: std::sync::atomic::AtomicU64::new(u64::MAX),
        });
        let mut slots = self.slots.lock();
        // (Slots nothing else holds any more go.)
        slots.retain(|s| std::sync::Arc::strong_count(s) > 1);
        slots.push(shared.clone());
        drop(slots);
        std::sync::Arc::new(XminSlot { xids: self.clone(), shared })
    }

    /// Whether running id `x` is a subtransaction's.
    pub fn is_sub(&self, x: u64) -> bool {
        self.state.lock().subs.contains(&x)
    }

    /// A number no other transaction id table of the process has (caches of ended
    /// transactions' outcomes are keyed by it).
    pub fn uid(&self) -> u64 {
        self.uid
    }

    /// With ids before `oldest` too old to have a status (0: none).
    pub fn with_oldest(mut self, oldest: u64) -> Xids {
        self.oldest = oldest.max(FIRST_NORMAL_XID);
        self
    }

    /// The oldest id whose status is known (TransamVariables->oldestClogXid).
    pub fn oldest(&self) -> u64 {
        self.oldest
    }

    /// A counter kept only in memory (a database outside an engine).
    pub fn local() -> Xids {
        Xids::with_recent(FIRST_NORMAL_XID, |_| {}, false)
    }

    /// A new transaction id, now running.
    pub fn assign(&self) -> u64 {
        let (x, reserve) = {
            let mut s = self.state.lock();
            let x = s.next;
            s.next += 1;
            s.running.insert(x);
            if let Some(r) = &self.recent {
                r.set(x, Recent::RUNNING);
            }
            // (No new horizon: the new id is past the last completed one, so `xmin_now`
            // stays.)
            debug_assert_eq!(Self::xmin_now(&s), self.run_now.load(std::sync::atomic::Ordering::Relaxed));
            let reserve = (s.next > s.reserved).then(|| {
                s.reserved = s.next + RESERVED;
                s.reserved
            });
            (x, reserve)
        };
        if let Some(r) = reserve {
            (self.persist)(r);
        }
        x
    }

    /// A new subtransaction id, now running.
    pub fn assign_sub(&self) -> u64 {
        let x = self.assign();
        self.state.lock().subs.insert(x);
        x
    }

    pub(super) fn uncertain(&self, db: u32, ts: u64, ids: Vec<u64>) {
        self.state.lock().uncertain.push((db, ts, ids));
    }

    /// The fence prevents timestamp reuse until recovery. The recovered
    /// prefix decides the result before the first new commit can extend it.
    pub(crate) fn recovered(&self, db: u32, prefix: u64) {
        let mut s = self.state.lock();
        let State { aborted, uncertain, .. } = &mut *s;
        uncertain.retain(|(oid, ts, ids)| {
            if *oid != db {
                return true;
            }
            if *ts <= prefix {
                for &x in ids {
                    aborted.remove(x);
                    if let Some(r) = &self.recent && r.get(x).is_some() {
                        r.set(x, Recent::COMMITTED);
                    }
                }
            }
            false
        });
    }

    /// Transaction `xid` committed or aborted.
    pub fn finish(&self, xid: u64, committed: bool) {
        self.finish_all(std::iter::once(xid), committed);
    }

    /// A transaction's or subtransaction's ids `ids` (its children's with its own) ended, at once.
    pub fn finish_all(&self, ids: impl Iterator<Item = u64>, committed: bool) {
        let mut s = self.state.lock();
        for xid in ids {
            self.end(&mut s, xid, committed);
        }
        // (`run_now` first: a registration that reads this count reads that xmin.)
        self.publish(&s);
        self.completions.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    fn end(&self, s: &mut State, xid: u64, committed: bool) {
        s.running.remove(&xid);
        s.subs.remove(&xid);
        if let Some(r) = &self.recent {
            r.set(xid, if committed { Recent::COMMITTED } else { Recent::ABORTED });
        }
        if !committed {
            // Aborts need not finish in xid order. Move the floor
            // before publish lets run_now advance past this xid.
            self.committed_from.fetch_max(xid + 1, std::sync::atomic::Ordering::Relaxed);
            s.aborted.insert(xid);
        }
        s.latest_completed = s.latest_completed.max(xid);
    }

    /// A prepared transaction recovered at startup: its id and its subtransactions' are
    /// running again (ProcArrayAdd of its dummy proc).
    pub fn recover_running(&self, xid: u64, subs: &[u64]) {
        let mut s = self.state.lock();
        for &x in std::iter::once(&xid).chain(subs) {
            s.running.insert(x);
            s.aborted.remove(x);
            if let Some(r) = &self.recent {
                r.set(x, Recent::RUNNING);
            }
            if x > s.next {
                // Recovery skipped ids this instance never assigned.
                s.complete_from = x;
                self.committed_from.fetch_max(x, std::sync::atomic::Ordering::Relaxed);
            }
            s.next = s.next.max(x + 1);
        }
        s.subs.extend(subs.iter().copied());
        self.publish(&s);
        self.completions.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// The oldest id running, or the next one to hand out when none runs (every later
    /// transaction's is at least this).
    pub fn oldest_running(&self) -> u64 {
        let s = self.state.lock();
        s.running.first().copied().unwrap_or(s.next)
    }

    /// Every id running now, subtransactions' too: the newest ones as well, which a snapshot's
    /// `xip` doesn't list (they are past its xmax).
    pub fn all_running(&self) -> Vec<u64> {
        self.state.lock().running.iter().copied().collect()
    }

    /// Leave in `ids` those still running.
    pub fn keep_running(&self, ids: &mut Vec<u64>) {
        let s = self.state.lock();
        ids.retain(|x| s.running.contains(x));
    }

    /// How many transaction ends there have been (`completions`). A transaction's writes are
    /// in the store before its end counts here, and its locks go after: a unique key locked
    /// while the count stands was written by no transaction that ended meanwhile.
    pub fn completions(&self) -> u64 {
        self.completions.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The next id to hand out.
    pub fn next(&self) -> u64 {
        self.state.lock().next
    }

    /// What a snapshot taken now sees (`own`: the caller's transaction id, not listed as
    /// running but holding back xmin).
    pub fn snapshot(&self, own: Option<u64>) -> Snapshot {
        let s = self.state.lock();
        let xmax = s.latest_completed + 1;
        let xip: Vec<u64> = s
            .running
            .iter()
            .copied()
            .filter(|x| *x < xmax && Some(*x) != own && !s.subs.contains(x))
            .collect();
        let xmin = s
            .running
            .iter()
            .copied()
            .filter(|x| *x < xmax)
            .chain(std::iter::once(xmax))
            .min()
            .unwrap_or(xmax);
        Snapshot { xmin, xmax, xip }
    }

    /// The oldest transaction a snapshot taken now could see as running: its xmin.
    fn xmin_now(s: &State) -> u64 {
        let xmax = s.latest_completed + 1;
        s.running.first().map_or(xmax, |x| (*x).min(xmax))
    }

    /// A transaction took a snapshot: until the guard goes, the snapshot's xmin holds back
    /// what pruning and VACUUM may remove (the backend's PGPROC.xmin).
    pub fn register_snapshot(self: &std::sync::Arc<Self>) -> SnapshotXmin {
        self.register_snapshot_of(None)
    }

    /// `register_snapshot` for transaction (lock owner) `owner`: concurrent index builds
    /// wait for the transactions holding snapshots older than theirs.
    pub fn register_snapshot_of(self: &std::sync::Arc<Self>, owner: Option<u64>) -> SnapshotXmin {
        let mut s = self.state.lock();
        let xmin = Self::xmin_now(&s);
        *s.snapshots.entry(xmin).or_default() += 1;
        if let Some(o) = owner {
            s.owners.entry(o).or_default().push(xmin);
        }
        self.publish(&s);
        let seen = self.completions.load(std::sync::atomic::Ordering::Relaxed);
        SnapshotXmin { table: Some(self.clone()), xmin, owner, seen, slot: None }
    }

    /// `register_snapshot_of(owner)` in a session's slot (`xmin_slot`) when it has one of
    /// this table, without the state's mutex.
    pub fn register_snapshot_in(self: &std::sync::Arc<Self>, slot: Option<&std::sync::Arc<XminSlot>>, owner: Option<u64>) -> SnapshotXmin {
        use std::sync::atomic::Ordering::{Acquire, SeqCst};
        let Some(slot) = slot.filter(|s| std::sync::Arc::ptr_eq(&s.xids, self)) else {
            return self.register_snapshot_of(owner);
        };
        loop {
            // (The count before the xmin: a count that is new has its xmin published.)
            let seen = self.completions.load(Acquire);
            let xmin = self.run_now.load(SeqCst);
            slot.add(xmin, owner);
            if self.run_now.load(SeqCst) == xmin {
                return SnapshotXmin { table: None, xmin, owner, seen, slot: Some(slot.clone()) };
            }
            // (A `publish` may have counted it meanwhile: published again without it.)
            if slot.remove(xmin, owner) {
                let s = self.state.lock();
                self.publish(&s);
            }
        }
    }

    /// `register_snapshot_of(owner)` replacing `old` (the next statement's snapshot in place
    /// of the last one's), in one pass under the state's lock: the registration moves to the
    /// xmin a snapshot taken now has, or stays when that is its own.
    pub fn renew_snapshot(
        self: &std::sync::Arc<Self>,
        old: Option<SnapshotXmin>,
        owner: Option<u64>,
        slot: Option<&std::sync::Arc<XminSlot>>,
    ) -> SnapshotXmin {
        let mut o = match old {
            Some(o) if std::sync::Arc::ptr_eq(o.xids(), self) && o.owner == owner => o,
            old => {
                // (The new one registered before the old one goes, as assigning it did.)
                let new = self.register_snapshot_in(slot, owner);
                drop(old);
                return new;
            }
        };
        // (Nothing ended since it was found: the same xmin, without the state's mutex.)
        if !o.stale() {
            return o;
        }
        if o.slot.is_some() || slot.is_some_and(|s| std::sync::Arc::ptr_eq(&s.xids, self)) {
            let new = self.register_snapshot_in(slot, owner);
            drop(o);
            return new;
        }
        let mut s = self.state.lock();
        let xmin = Self::xmin_now(&s);
        o.seen = self.completions.load(std::sync::atomic::Ordering::Relaxed);
        if xmin != o.xmin {
            *s.snapshots.entry(xmin).or_default() += 1;
            if let Some(n) = s.snapshots.get_mut(&o.xmin) {
                *n -= 1;
                if *n == 0 {
                    s.snapshots.remove(&o.xmin);
                }
            }
            if let Some(ow) = owner {
                let v = s.owners.entry(ow).or_default();
                match v.iter_mut().find(|x| **x == o.xmin) {
                    Some(x) => *x = xmin,
                    None => v.push(xmin),
                }
            }
            o.xmin = xmin;
        }
        self.publish(&s);
        drop(s);
        o
    }

    /// The xmin a snapshot taken now would have.
    pub fn current_xmin(&self) -> u64 {
        // (Published with every change that moves it: no mutex every session shares.)
        self.run_now.load(std::sync::atomic::Ordering::Acquire)
    }

    /// GetCurrentVirtualXIDs for WaitForOlderSnapshots: the transactions other than `me`
    /// holding a snapshot whose xmin is `limit` or older, not building an index on plain
    /// columns concurrently.
    pub fn older_snapshot_owners(&self, limit: u64, me: u64) -> Vec<u64> {
        let s = self.state.lock();
        let mut out: Vec<u64> = s
            .owners
            .iter()
            .filter(|(o, x)| **o != me && !s.safe_ic.contains(o) && x.iter().any(|x| *x <= limit))
            .map(|(o, _)| *o)
            .collect();
        for slot in self.slots.lock().iter() {
            out.extend(
                slot.entries
                    .lock()
                    .iter()
                    .filter_map(|(x, o)| o.filter(|o| *o != me && *x <= limit && !s.safe_ic.contains(o))),
            );
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether transaction `owner` still holds a snapshot whose xmin is `limit` or older.
    pub fn holds_snapshot_older(&self, owner: u64, limit: u64) -> bool {
        let s = self.state.lock();
        !s.safe_ic.contains(&owner)
            && (s.owners.get(&owner).is_some_and(|x| x.iter().any(|x| *x <= limit))
                || self.slots.lock().iter().any(|sl| sl.entries.lock().iter().any(|(x, o)| *o == Some(owner) && *x <= limit)))
    }

    /// Mark transaction `owner` as building an index on plain columns concurrently
    /// (PROC_IN_SAFE_IC), or no longer.
    pub fn set_safe_ic(&self, owner: u64, on: bool) {
        let mut s = self.state.lock();
        if on {
            s.safe_ic.insert(owner);
        } else {
            s.safe_ic.remove(&owner);
        }
    }

    /// The pruning horizon of a database's relations (ComputeXidHorizons'
    /// data_oldest_nonremovable): deletions by transactions before it are dead to everyone.
    /// Every running transaction and every snapshot held counts.
    pub fn horizon(&self) -> u64 {
        #[cfg(debug_assertions)]
        {
            // (Under the mutex the published horizon is the state's, or older while a
            // slot's registration that went waits for the mutex to publish again.)
            let s = self.state.lock();
            let run = Self::xmin_now(&s);
            let h = self.horizon_now.load(std::sync::atomic::Ordering::Acquire);
            let mut want = s.snapshots.first_key_value().map_or(run, |(x, _)| run.min(*x));
            for slot in self.slots.lock().iter() {
                want = want.min(slot.min.load(std::sync::atomic::Ordering::SeqCst));
            }
            debug_assert!(h <= want, "published horizon {h} past {want}");
        }
        self.horizon_now.load(std::sync::atomic::Ordering::Acquire)
    }

    /// The pruning horizon of a session's temporary relations (temp_oldest_nonremovable):
    /// only its own changes matter, so its running transaction's id (`own`), else
    /// everything completed.
    pub fn temp_horizon(&self, own: Option<u64>) -> u64 {
        own.unwrap_or_else(|| self.state.lock().latest_completed + 1)
    }

    /// Register an exported snapshot under `id`.
    pub fn export(&self, id: String, e: Exported) {
        self.exported.lock().insert(id, e);
    }

    /// The exported snapshot `id`: (database oid, timestamp, serializable, read only).
    pub fn exported(&self, id: &str) -> Option<(u32, u64, bool, bool)> {
        self.exported
            .lock()
            .get(id)
            .map(|e| (e.db_oid, e.ts, e.serializable, e.read_only))
    }

    /// Transaction `owner` of database `db` has failed: nobody can import its snapshots any more.
    pub fn exports_over(&self, db: u64, owner: u64) {
        for e in self.exported.lock().values_mut().filter(|e| e.db == db && e.owner == owner) {
            e.xmin = None;
        }
    }

    /// The xmin of exported snapshot `id`, registered for transaction `owner` too
    /// (ProcArrayInstallImportedXmin): with one of today's, pruning would go past what the snapshot
    /// sees. With it what `pin` keeps the store's versions by. None: its transaction has failed.
    pub fn import<T>(
        self: &std::sync::Arc<Self>,
        id: &str,
        slot: Option<&std::sync::Arc<XminSlot>>,
        owner: Option<u64>,
        pin: impl FnOnce() -> T,
    ) -> Option<(SnapshotXmin, T)> {
        // (The export holds both back until this one does: under the lock it goes by.)
        let exported = self.exported.lock();
        let held = exported.get(id)?.xmin.as_ref()?;
        Some((self.register_as(held, slot, owner), pin()))
    }

    /// The xmin `held` holds back, registered once more, for transaction `owner`.
    pub fn register_as(self: &std::sync::Arc<Self>, held: &SnapshotXmin, slot: Option<&std::sync::Arc<XminSlot>>, owner: Option<u64>) -> SnapshotXmin {
        let xmin = held.xmin;
        let seen = self.completions.load(std::sync::atomic::Ordering::Relaxed);
        if let Some(slot) = slot.filter(|s| std::sync::Arc::ptr_eq(&s.xids, self)) {
            slot.add(xmin, owner);
            return SnapshotXmin { table: None, xmin, owner, seen, slot: Some(slot.clone()) };
        }
        let mut s = self.state.lock();
        *s.snapshots.entry(xmin).or_default() += 1;
        if let Some(o) = owner {
            s.owners.entry(o).or_default().push(xmin);
        }
        self.publish(&s);
        SnapshotXmin { table: Some(self.clone()), xmin, owner, seen, slot: None }
    }

    /// How many snapshots transaction `owner` of database `db` exported.
    pub fn exported_by(&self, db: u64, owner: u64) -> usize {
        self.exported
            .lock()
            .values()
            .filter(|e| e.db == db && e.owner == owner)
            .count()
    }

    /// The exporting transaction ended: its snapshots go.
    pub fn unexport(&self, db: u64, owner: u64) {
        self.exported
            .lock()
            .retain(|_, e| !(e.db == db && e.owner == owner));
    }

    /// Acquire run_now first. Its publication under the mutex includes
    /// every floor increase up to that point. A newer floor can only
    /// shorten this interval, possibly to empty.
    fn committed_suffix(&self) -> std::ops::Range<u64> {
        let end = self.current_xmin();
        self.committed_from.load(std::sync::atomic::Ordering::Relaxed)..end
    }

    /// Consecutive ids known to have committed, starting at `xid`. An
    /// empty range gives no permission to reuse a heap slot. Unlike
    /// pg_xact_status, never assume that an id from before the start committed.
    pub(crate) fn committed_run(&self, xid: u64) -> std::ops::Range<u64> {
        let Some(recent) = &self.recent else { return xid..xid };
        if let Some(status) = recent.get(xid) {
            return xid..xid + u64::from(status == "committed");
        }
        let committed = self.committed_suffix();
        if committed.contains(&xid) {
            return xid..committed.end;
        }
        let s = self.state.lock();
        if !(s.complete_from..s.next).contains(&xid) {
            return xid..xid;
        }
        // A page can have a different updater for every line pointer.
        // Stop at the first exception, including xid itself if necessary.
        let running = s.running.range(xid..).next().copied().unwrap_or(s.next);
        let aborted = s.aborted.next_from(xid).unwrap_or(s.next);
        xid..running.min(aborted)
    }

    /// pg_xact_status(): in progress, committed or aborted.
    pub fn status(&self, xid: u64) -> Result<&'static str> {
        if let Some(st) = self.recent.as_ref().and_then(|r| r.get(xid)) {
            return Ok(st);
        }
        let s = self.state.lock();
        if xid >= s.next {
            return Err(Error::new(
                code::INVALID_PARAMETER_VALUE,
                format!("transaction ID {xid} is in the future"),
            ));
        }
        Ok(if s.running.contains(&xid) {
            "in progress"
        } else if s.aborted.contains(xid) {
            "aborted"
        } else {
            "committed"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn committed_suffix_stops_at_running_ids_and_excludes_gaps_and_aborts() {
        let ids = Xids::new(100, |_| {});
        ids.recover_running(110, &[111]);
        let older = ids.assign();
        let newer = ids.assign_sub();
        ids.finish(newer, false);
        ids.finish(older, false);
        let first = ids.assign();
        ids.finish(first, true);
        let running = ids.assign();
        for _ in 0..RECENT {
            ids.finish(ids.assign(), true);
        }
        assert!(ids.committed_suffix().is_empty());
        ids.finish(110, true);
        ids.finish(111, true);
        assert_eq!(ids.committed_suffix(), first..running);
        assert_eq!(ids.committed_run(first), first..running);
        assert!(ids.committed_run(newer).is_empty());
        ids.finish(running, true);
        assert_eq!(ids.committed_suffix(), first..ids.next());
    }

    #[test]
    fn old_slot_reuse_requires_complete_history() {
        let ids = Xids::new(100, |_| {});
        let early = ids.assign();
        let committed = ids.assign();
        ids.finish(committed, true);
        let aborted = ids.assign_sub();
        ids.finish(aborted, false);
        let later = ids.assign();
        ids.finish(later, true);
        let running = ids.assign();
        for _ in 0..RECENT {
            ids.finish(ids.assign(), true);
        }
        assert!(ids.committed_run(99).is_empty());
        assert_eq!(ids.committed_run(committed), committed..aborted);
        assert!(ids.committed_run(aborted).is_empty());
        assert_eq!(ids.committed_run(later), later..running);
        assert!(ids.committed_run(running).is_empty());
        assert!(ids.committed_run(ids.next()).is_empty());

        // However many aborted since, an aborted id stays so.
        for _ in 0..70_000 {
            ids.finish(ids.assign(), false);
        }
        ids.finish(early, false);
        assert_eq!(ids.status(aborted).unwrap(), "aborted");
        assert_eq!(ids.status(early).unwrap(), "aborted");
        assert_eq!(ids.status(committed).unwrap(), "committed");
        assert!(ids.committed_run(aborted).is_empty());
        assert_eq!(ids.committed_run(later), later..running);
    }

    #[test]
    fn recovery_does_not_certify_skipped_ids() {
        let ids = Xids::new(100, |_| {});
        ids.recover_running(110, &[111]);
        assert_eq!(ids.committed_suffix().start, 110);
        let writer = ids.assign();
        ids.uncertain(1, 7, vec![writer]);
        ids.finish(writer, false);
        for _ in 0..RECENT {
            ids.finish(ids.assign(), true);
        }
        assert!(ids.committed_run(105).is_empty());
        assert!(ids.committed_run(110).is_empty());
        assert!(ids.committed_run(111).is_empty());
        assert!(ids.committed_run(writer).is_empty());
        ids.recovered(1, 7);
        assert_eq!(ids.committed_run(writer), writer..ids.next());
    }

    /// An import holds back the store's versions before the export can go: a row the snapshot
    /// sees could be dropped between the two.
    #[test]
    fn an_import_pins_before_the_export_goes() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::storage::Store::open(dir.path(), crate::storage::StoreOptions { background: false, ..Default::default() }).unwrap();
        let ids = std::sync::Arc::new(Xids::new(100, |_| {}));
        let xmin = Some(ids.register_snapshot_of(Some(7)));
        ids.export(
            "e".into(),
            Exported { db: 1, owner: 7, db_oid: 5, ts: 0, serializable: false, read_only: false, xmin, pin: store.pin(0) },
        );
        let got = ids.import("e", None, Some(8), || {
            assert!(ids.exported.try_lock().is_none(), "the export can go while its versions are pinned");
            store.pin(0)
        });
        assert!(got.is_some());
        ids.exports_over(1, 7);
        assert!(ids.import("e", None, Some(8), || ()).is_none());
    }
}
