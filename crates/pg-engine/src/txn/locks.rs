//! Heavyweight locks and row locks, as Postgres's lock manager and heap_lock_tuple behave.
//!
//! - Heavyweight locks (`acquire`): Postgres's eight modes and conflict table, per-backend
//!   holds (a backend's session and transaction never conflict with each other), FIFO wait
//!   queues with JoinWaitQueue's rules (a request conflicting with an earlier waiter queues
//!   behind it; one already holding what a waiter wants goes ahead of that waiter, or fails at
//!   once when the two block each other), ProcLockWakeup's grants on release, and
//!   DeadLockCheck after the waiter's `deadlock_timeout`: a hard cycle fails the waiter that
//!   checks ("deadlock detected" with its DETAIL), a soft one is broken by reordering wait
//!   queues (deadlock.c's search, ported).
//! - Row locks (`lock_row`): the four strengths (FOR KEY SHARE … FOR UPDATE; an UPDATE holds
//!   NO KEY UPDATE or UPDATE, a DELETE UPDATE) held by (sub)transactions. A request
//!   conflicting with other transactions' holds takes the heavyweight tuple lock (its place in
//!   line), then waits for each conflicting holder's transaction lock, as heap_lock_tuple
//!   does; one not conflicting is granted whoever waits.
//! - Every (sub)transaction that locks rows holds its transaction lock (ExclusiveLock on
//!   `xact_key`) until it ends; waiting for a transaction is a ShareLock request on it.

use super::bulklocks::{BulkLocks, Placed, row_tag, untag};
use crate::error::{Error, Result, code};
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A heavyweight lock mode (lockdefs.h), in Postgres's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockMode {
    AccessShare = 1,
    RowShare = 2,
    RowExclusive = 3,
    ShareUpdateExclusive = 4,
    Share = 5,
    ShareRowExclusive = 6,
    Exclusive = 7,
    AccessExclusive = 8,
}

const fn bits(modes: &[u8]) -> u16 {
    let mut m = 0;
    let mut i = 0;
    while i < modes.len() {
        m |= 1 << modes[i];
        i += 1;
    }
    m
}

/// lock.c's LockConflicts.
const CONFLICTS: [u16; 9] = [
    0,
    bits(&[8]),
    bits(&[7, 8]),
    bits(&[5, 6, 7, 8]),
    bits(&[4, 5, 6, 7, 8]),
    bits(&[3, 4, 6, 7, 8]),
    bits(&[3, 4, 5, 6, 7, 8]),
    bits(&[2, 3, 4, 5, 6, 7, 8]),
    bits(&[1, 2, 3, 4, 5, 6, 7, 8]),
];

impl LockMode {
    pub const ALL: [LockMode; 8] = [
        LockMode::AccessShare,
        LockMode::RowShare,
        LockMode::RowExclusive,
        LockMode::ShareUpdateExclusive,
        LockMode::Share,
        LockMode::ShareRowExclusive,
        LockMode::Exclusive,
        LockMode::AccessExclusive,
    ];

    /// The mode numbered as in lockdefs.h (LOCK TABLE's `mode`).
    pub fn from_number(n: i32) -> Option<LockMode> {
        Self::ALL.get((n as usize).checked_sub(1)?).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            LockMode::AccessShare => "AccessShareLock",
            LockMode::RowShare => "RowShareLock",
            LockMode::RowExclusive => "RowExclusiveLock",
            LockMode::ShareUpdateExclusive => "ShareUpdateExclusiveLock",
            LockMode::Share => "ShareLock",
            LockMode::ShareRowExclusive => "ShareRowExclusiveLock",
            LockMode::Exclusive => "ExclusiveLock",
            LockMode::AccessExclusive => "AccessExclusiveLock",
        }
    }

    fn bit(self) -> u16 {
        1 << self as u8
    }

    fn conflicts(self) -> u16 {
        CONFLICTS[self as usize]
    }

    pub fn conflicts_with(self, other: LockMode) -> bool {
        self.conflicts() & other.bit() != 0
    }
}

/// A row lock's strength (LockTupleMode).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowLockMode {
    KeyShare,
    Share,
    NoKeyUpdate,
    Update,
}

impl RowLockMode {
    /// The heavyweight mode of its tuple lock (tupleLockExtraInfo); the strengths conflict
    /// as these do.
    pub fn heavy(self) -> LockMode {
        match self {
            RowLockMode::KeyShare => LockMode::AccessShare,
            RowLockMode::Share => LockMode::RowShare,
            RowLockMode::NoKeyUpdate => LockMode::Exclusive,
            RowLockMode::Update => LockMode::AccessExclusive,
        }
    }

    pub fn conflicts_with(self, other: RowLockMode) -> bool {
        self.heavy().conflicts_with(other.heavy())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitPolicy {
    Block,
    NoWait,
    SkipLocked,
}

/// How a wait may end other than by the lock being granted.
pub struct Waits<'a> {
    pub policy: WaitPolicy,
    pub cancel: &'a AtomicBool,
    pub lock_timeout: Option<Duration>,
    /// When the statement times out (statement_timeout).
    pub deadline: Option<Instant>,
    /// When the transaction times out (transaction_timeout: the session ends).
    pub txn_deadline: Option<Instant>,
    pub deadlock_timeout: Duration,
}

/// transaction_timeout passed: ProcessInterrupts ends the session.
pub fn transaction_timeout() -> Error {
    Error::new(code::TRANSACTION_TIMEOUT, "terminating connection due to transaction timeout").fatal()
}

impl<'a> Waits<'a> {
    pub fn new(policy: WaitPolicy, cancel: &'a AtomicBool) -> Self {
        Waits {
            policy,
            cancel,
            lock_timeout: None,
            deadline: None,
            txn_deadline: None,
            deadlock_timeout: Duration::from_secs(1),
        }
    }

    /// Why a wait that began at `start` ends now without what it waits for: canceled, or out of time.
    pub fn refused(&self, start: Instant, now: Instant) -> Option<Error> {
        if self.cancel.load(Ordering::Relaxed) {
            Some(Error::new(code::QUERY_CANCELED, "canceling statement due to user request"))
        } else if self.lock_timeout.is_some_and(|t| now >= start + t) {
            Some(Error::new(code::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout"))
        } else if self.deadline.is_some_and(|d| now >= d) {
            Some(Error::new(code::QUERY_CANCELED, "canceling statement due to statement timeout"))
        } else {
            self.txn_deadline.is_some_and(|d| now >= d).then(transaction_timeout)
        }
    }

    fn with_policy(&self, policy: WaitPolicy) -> Waits<'a> {
        Waits {
            policy,
            cancel: self.cancel,
            lock_timeout: self.lock_timeout,
            deadline: self.deadline,
            txn_deadline: self.txn_deadline,
            deadlock_timeout: self.deadlock_timeout,
        }
    }
}

/// The 8-byte prefixes of lock keys that aren't data keys.
pub const ADVISORY: u8 = 3;
pub const RELATION: u8 = 6;
pub const TUPLE: u8 = 7;
pub const TRANSACTION: u8 = 8;
pub const OBJECT: u8 = 9;
pub const SPECTOKEN: u8 = 10;
/// A parallel apply lock (LOCKTAG_APPLY_TRANSACTION, `apply_transaction_key`).
pub const APPLY_TRANSACTION: u8 = 13;
/// A system catalog row's key for row locks (`catalog_row_key`).
pub const CATALOG_ROW: u8 = 11;
/// A unique index key's lock (the engine's in-progress index entry, `unique_key_lock`).
pub const UNIQUE_KEY: u8 = 4;
/// An exclusion constraint's entry in progress (`excl_entry_key`): what a dirty snapshot
/// sees of another writer's index entry, held by the writer until its (sub)transaction ends.
pub const EXCL_ENTRY: u8 = 12;

/// A system catalog's unique index entry of name `name` in namespace `ns` (`index`: the
/// catalog index's oid, which no user table's index prefix starts with): the lock a
/// transaction creating or renaming an object to that name holds until it ends, as
/// PostgreSQL's in-progress entry of the uncommitted catalog row makes another transaction
/// inserting the same key wait for it (`Ddl::reserve_names`).
pub fn catalog_name_key(index: u32, ns: u32, name: &str) -> Vec<u8> {
    let mut k = prefixed(UNIQUE_KEY);
    k.extend_from_slice(&index.to_be_bytes());
    k.extend_from_slice(&ns.to_be_bytes());
    k.extend_from_slice(name.as_bytes());
    k
}

/// The lock standing for row `row`'s entry in exclusion constraint `con` while its writer
/// runs (`Txn::hold_exclusion_entry`).
pub fn excl_entry_key(con: u32, row: &[u8]) -> Vec<u8> {
    let mut k = prefixed(EXCL_ENTRY);
    k.extend_from_slice(&con.to_be_bytes());
    k.extend_from_slice(row);
    k
}

/// The constraint and row key of lock `key`, if it is an `excl_entry_key`.
pub fn excl_entry_of(key: &[u8]) -> Option<(u32, &[u8])> {
    let rest = key.strip_prefix(&prefixed(EXCL_ENTRY)[..])?;
    Some((u32::from_be_bytes(*rest.first_chunk()?), &rest[4..]))
}

/// A logical replication parallel apply lock (LOCKTAG_APPLY_TRANSACTION) on remote
/// transaction `xid` of subscription `sub`: `objid` 0 the leader's stream lock, 1 the
/// parallel apply worker's transaction lock (applyparallelworker.c's PARALLEL_APPLY_LOCK_*).
pub fn apply_transaction_key(db: u32, sub: u32, xid: u32, objid: u16) -> Vec<u8> {
    let mut k = prefixed(APPLY_TRANSACTION);
    k.extend_from_slice(&db.to_be_bytes());
    k.extend_from_slice(&sub.to_be_bytes());
    k.extend_from_slice(&xid.to_be_bytes());
    k.extend_from_slice(&objid.to_be_bytes());
    k
}

fn prefixed(kind: u8) -> Vec<u8> {
    vec![0, 0, 0, 0, 0, 0, 0, kind]
}

/// The row of object `oid` in system catalog `class` (pg_class, pg_database, ...), as row
/// locks name it: the engine keeps catalogs as objects, Postgres as heap tuples other
/// transactions lock, update and update in place.
pub fn catalog_row_key(class: u32, oid: u32) -> Vec<u8> {
    let mut k = prefixed(CATALOG_ROW);
    k.extend_from_slice(&class.to_be_bytes());
    k.extend_from_slice(&oid.to_be_bytes());
    k
}

/// A speculative insertion's token lock (LOCKTAG_SPECULATIVE_TOKEN): held by the inserter
/// until its tuple is either completed or killed, waited for by others meeting the tuple.
pub fn spectoken_key(xid: u64, token: u32) -> Vec<u8> {
    let mut k = prefixed(SPECTOKEN);
    k.extend_from_slice(&xid.to_be_bytes());
    k.extend_from_slice(&token.to_be_bytes());
    k
}

/// What a unique key's lock holder has put in the index, as another writer's check of the
/// key finds it (Postgres's dirty snapshot seeing an in-progress index entry): the
/// (sub)transaction to wait for, its speculative insertion's token while that is
/// unfinished, and the row (whose index expressions the check evaluates).
#[derive(Clone, Debug)]
pub struct KeyHolder {
    pub holder: u64,
    pub xid: u64,
    pub token: Option<u32>,
    pub row: Option<Arc<Vec<crate::types::Value>>>,
    /// Of a prepared transaction's exclusion entry after a restart, in place of `row`: the row as stored,
    /// whose key values a check works out.
    pub stored: Option<bytes::Bytes>,
    /// The row's storage key (its heap tuple, which a wait for it names in its CONTEXT).
    pub row_key: Option<Vec<u8>>,
}

/// The lock on relation `rel` of database `db` (LOCKTAG_RELATION).
pub fn relation_key(db: u32, rel: u32) -> Vec<u8> {
    relation_key_bytes(db, rel).to_vec()
}

/// `relation_key`, on the stack.
pub fn relation_key_bytes(db: u32, rel: u32) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[7] = RELATION;
    k[8..12].copy_from_slice(&db.to_be_bytes());
    k[12..].copy_from_slice(&rel.to_be_bytes());
    k
}

/// The heavyweight lock of a row (LOCKTAG_TUPLE), by its data key.
pub fn tuple_key(db: u32, rel: u32, row: &[u8]) -> Vec<u8> {
    let mut k = prefixed(TUPLE);
    k.extend_from_slice(&db.to_be_bytes());
    k.extend_from_slice(&rel.to_be_bytes());
    k.extend_from_slice(row);
    k
}

/// A (sub)transaction's own lock (LOCKTAG_TRANSACTION), by its lock id.
pub fn xact_key(id: u64) -> Vec<u8> {
    xact_key_bytes(id).to_vec()
}

/// `xact_key`, on the stack.
pub fn xact_key_bytes(id: u64) -> [u8; 16] {
    let mut k = [0u8; 16];
    k[7] = TRANSACTION;
    k[8..].copy_from_slice(&id.to_be_bytes());
    k
}

/// The transaction whose lock `key` is (an `xact_key`), if it is one.
fn xact_key_owner(key: &[u8]) -> Option<u64> {
    (key.len() == 16 && key[..8] == [0, 0, 0, 0, 0, 0, 0, TRANSACTION]).then(|| u64::from_be_bytes(key[8..].try_into().unwrap()))
}

/// A lock on a database object (LOCKTAG_OBJECT).
pub fn object_key(db: u32, class: u32, obj: u32, sub: u16) -> Vec<u8> {
    let mut k = prefixed(OBJECT);
    k.extend_from_slice(&db.to_be_bytes());
    k.extend_from_slice(&class.to_be_bytes());
    k.extend_from_slice(&obj.to_be_bytes());
    k.extend_from_slice(&sub.to_be_bytes());
    k
}

/// Whether `key` is an object's that belongs to no database (LockSharedObject).
pub fn is_shared_object(key: &[u8]) -> bool {
    key.len() == 22 && key[..12] == [0, 0, 0, 0, 0, 0, 0, OBJECT, 0, 0, 0, 0]
}

/// What a lock key names, for pg_locks and deadlock reports.
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Relation { db: u32, rel: u32 },
    Tuple { db: u32, rel: u32, row: Vec<u8> },
    /// A transaction's lock, with the transaction id it shows (0: none assigned).
    Transaction { id: u64, xid: u64 },
    Object { db: u32, class: u32, obj: u32, sub: u16 },
    Advisory(Vec<u8>),
    /// A speculative insertion's token.
    SpecToken { xid: u64, token: u32 },
    /// A parallel apply lock on a remote transaction of a subscription.
    ApplyTransaction { db: u32, sub: u32, xid: u32, objid: u16 },
    /// The engine's own locks (unique keys, exclusion constraints, large objects).
    Other(Vec<u8>),
}

fn be32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_be_bytes(s.try_into().unwrap()))
}

pub fn tag_of(key: &[u8], xid: u64) -> Tag {
    if key.len() < 8 || key[..7] != [0; 7] {
        return Tag::Other(key.to_vec());
    }
    let b = &key[8..];
    match key[7] {
        RELATION => Tag::Relation { db: be32(b, 0), rel: be32(b, 4) },
        TUPLE => Tag::Tuple {
            db: be32(b, 0),
            rel: be32(b, 4),
            row: b.get(8..).unwrap_or_default().to_vec(),
        },
        TRANSACTION => Tag::Transaction {
            id: b.get(..8).map_or(0, |s| u64::from_be_bytes(s.try_into().unwrap())),
            xid,
        },
        OBJECT => Tag::Object {
            db: be32(b, 0),
            class: be32(b, 4),
            obj: be32(b, 8),
            sub: b.get(12..14).map_or(0, |s| u16::from_be_bytes(s.try_into().unwrap())),
        },
        ADVISORY => Tag::Advisory(key.to_vec()),
        SPECTOKEN => Tag::SpecToken {
            xid: b.get(..8).map_or(0, |s| u64::from_be_bytes(s.try_into().unwrap())),
            token: be32(b, 8),
        },
        APPLY_TRANSACTION => Tag::ApplyTransaction {
            db: be32(b, 0),
            sub: be32(b, 4),
            xid: be32(b, 8),
            objid: b.get(12..14).map_or(0, |s| u16::from_be_bytes(s.try_into().unwrap())),
        },
        _ => Tag::Other(key.to_vec()),
    }
}

/// A lock on a relation of a database (not a shared catalog): what the fast path takes.
fn is_local_relation(key: &[u8]) -> bool {
    key.len() >= 16 && key[..7] == [0; 7] && key[7] == RELATION && be32(&key[8..], 0) != 0
}

/// DescribeLockTag.
fn describe(tag: &Tag, db: u32) -> String {
    match tag {
        Tag::Relation { db, rel } => format!("relation {rel} of database {db}"),
        Tag::Tuple { db, rel, .. } => format!("tuple of relation {rel} of database {db}"),
        Tag::Transaction { xid, .. } if *xid != 0 => format!("transaction {xid}"),
        Tag::Transaction { id, .. } => format!("virtual transaction {}", super::procs::vxid_of_owner(*id).unwrap_or_default()),
        Tag::Object { db, class, obj, .. } => {
            format!("object {obj} of class {class} of database {db}")
        }
        Tag::Advisory(k) => {
            let b = &k[8..];
            let (f2, f3, f4) = match b.first() {
                Some(1) => {
                    let v = b.get(1..9).map_or(0, |s| i64::from_be_bytes(s.try_into().unwrap()));
                    ((v >> 32) as u32, v as u32, 1)
                }
                _ => (be32(b, 1), be32(b, 5), 2),
            };
            format!("advisory lock [{db},{f2},{f3},{f4}]")
        }
        Tag::SpecToken { xid, token } => {
            format!("speculative token {token} of transaction {xid}")
        }
        Tag::ApplyTransaction { db, sub, xid, .. } => {
            format!("remote transaction {xid} of subscription {sub} of database {db}")
        }
        Tag::Other(_) => "a row".to_string(),
    }
}

/// One transaction's exclusion constraint entries in progress (`State::excl`): (lock key, row
/// key, writer, its place among all entries), and the length at which its ended ones are dropped
/// next.
#[derive(Default)]
struct ExclList {
    entries: Vec<(Vec<u8>, Vec<u8>, KeyHolder, u64)>,
    prune_at: usize,
    /// The lock keys of the entries a speculative insertion made and hasn't completed: the only
    /// ones looked for again among all of them.
    speculative: std::collections::HashSet<Vec<u8>>,
}

/// Whether `owner`'s entry with lock `key` is still in progress: `owner` itself holds the lock, not a
/// later writer of the row, and the subtransaction that made it wasn't rolled back. (An ended one is a
/// wait that ends at once, again and again: a check spun on it for as long as another transaction
/// wrote the row.)
fn excl_alive(locks: &crate::exec::fasthash::HashMap<Vec<u8>, Entry>, owner: u64, key: &[u8], kh: &KeyHolder) -> bool {
    let held = |k: &[u8]| locks.get(k).is_some_and(|e| e.holds.iter().any(|h| h.owner == owner));
    held(key) && (kh.holder == owner || held(&xact_key(kh.holder)))
}

/// Entries of `con` made after this many are kept when they end (`State::excl_watched`).
fn excl_kept(watched: &HashMap<u32, Vec<u64>>, con: u32) -> u64 {
    watched.get(&con).and_then(|w| w.iter().min().copied()).unwrap_or(u64::MAX)
}

/// A granted hold: one owner's (a transaction's or a session's) hold of one mode.
#[derive(Clone, Debug)]
struct Hold {
    owner: u64,
    proc: u64,
    mode: LockMode,
    count: u32,
    /// Taken through the fast path (a weak relation lock while no strong one was held or
    /// asked for), as pg_locks shows.
    fastpath: bool,
    /// When it was taken (`next_seq`): holds moved in from the fast path go in that order.
    seq: u64,
}

/// A process-wide order of holds: when they were taken (a thread's own in the order it took
/// them), without a counter every backend's locks write.
fn next_seq() -> u64 {
    thread_local! {
        static LAST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let t = hold_clock();
    LAST.with(|l| {
        let s = (t << 6).max(l.get() + 1);
        l.set(s);
        s
    })
}

/// `next_seq`'s clock, from the process's first lock: on x86-64 the time stamp counter
/// (one instruction, the same on every core of a CPU with an invariant one, where a clock
/// read through the vDSO was three a point select's locks took), elsewhere nanoseconds.
fn hold_clock() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        // SAFETY: rdtsc reads a counter; it has no other effect.
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        now.saturating_sub(*START.get_or_init(|| now))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
    }
}

impl Hold {
    fn new(owner: u64, proc: u64, mode: LockMode, fastpath: bool) -> Hold {
        Hold { owner, proc, mode, count: 1, fastpath, seq: next_seq() }
    }
}

/// A backend's weak relation locks taken on the fast path (PGPROC's fpRelId / fpLockBits):
/// AccessShare, RowShare and RowExclusive locks of relations of the database, taken while no
/// backend holds or waits for a lock of a stronger mode on any relation of the key's
/// partition (`FastPath::strong`), without the lock table's mutex. A strong request first
/// counts itself there, then moves every backend's fast-path holds of its relation into the
/// lock table (FastPathTransferRelationLocks); a backend checks the count under its own
/// slot's mutex, so it either sees it or had its hold moved. The rare readers of every hold
/// (pg_locks, prepared transactions, WaitForLockers) move them all first, still shown as
/// fast-path locks.
pub struct FastSlot {
    proc: u64,
    holds: Mutex<FastHolds>,
    /// The transaction whose own lock is held here (`hold_xact_fast`), 0 for none: a request
    /// for that lock moves it to the main table first (VirtualXactLock's transfer).
    xact: AtomicU64,
}

#[derive(Default)]
struct FastHolds {
    holds: Vec<FastHold>,
    /// Owners with holds transferred to the main table, protected by the same mutex as
    /// transfer and release so another transaction on this backend cannot clear them.
    moved: HashSet<u64>,
}

struct FastHold {
    /// (Inline: a relation's or a transaction's key, so a hold allocates nothing.)
    key: super::LockKey,
    owner: u64,
    mode: LockMode,
    count: u32,
    seq: u64,
}

const FAST_PARTITIONS: usize = 1024;

struct FastPath {
    /// Per partition of relation keys, how many keys have a strong lock held or awaited
    /// (FastPathStrongRelationLocks): kept by the lock table (`State::strong_keys`).
    strong: Arc<[std::sync::atomic::AtomicU32]>,
    slots: parking_lot::RwLock<HashMap<u64, Arc<FastSlot>>>,
}

impl Default for FastPath {
    fn default() -> Self {
        FastPath {
            strong: (0..FAST_PARTITIONS).map(|_| std::sync::atomic::AtomicU32::new(0)).collect(),
            slots: Default::default(),
        }
    }
}

fn fast_partition(key: &[u8]) -> usize {
    be32(&key[12..], 0) as usize % FAST_PARTITIONS
}

/// Whether a lock of `mode` on `key` conflicts with the fast path's (ConflictsWithRelationFastPath).
fn strong_relation_lock(key: &[u8], mode: LockMode) -> bool {
    mode > LockMode::ShareUpdateExclusive && is_local_relation(key)
}

#[derive(Default)]
struct Entry {
    holds: Vec<Hold>,
    /// Waiting backends, in queue order.
    queue: Vec<u64>,
    /// A transaction lock's transaction id (pg_locks, deadlock reports).
    xid: u64,
    /// A unique key lock's in-progress entry: (the top-level transaction holding it, what
    /// it put there). Stale once that transaction holds it no longer.
    key_holder: Option<(u64, KeyHolder)>,
}

impl Entry {
    /// The modes held by backends other than `proc`.
    fn others_mask(&self, proc: u64) -> u16 {
        self.holds
            .iter()
            .filter(|h| h.proc != proc)
            .fold(0, |m, h| m | h.mode.bit())
    }

    fn held_mask(&self, proc: u64) -> u16 {
        self.holds
            .iter()
            .filter(|h| h.proc == proc)
            .fold(0, |m, h| m | h.mode.bit())
    }

    /// LockCheckConflicts.
    fn conflicts(&self, proc: u64, mode: LockMode) -> bool {
        mode.conflicts() & self.others_mask(proc) != 0
    }

    fn grant(&mut self, owner: u64, proc: u64, mode: LockMode, key: &[u8]) {
        match self
            .holds
            .iter_mut()
            .find(|h| h.owner == owner && h.proc == proc && h.mode == mode)
        {
            Some(h) => h.count += 1,
            None => {
                let fastpath = mode <= LockMode::RowExclusive
                    && is_local_relation(key)
                    && !self.holds.iter().any(|h| h.mode > LockMode::ShareUpdateExclusive);
                self.holds.push(Hold::new(owner, proc, mode, fastpath))
            }
        }
    }

    /// The backends holding it, in the order they first took it.
    fn holder_procs(&self) -> Vec<u64> {
        let mut v: Vec<u64> = Vec::new();
        for h in &self.holds {
            if !v.contains(&h.proc) {
                v.push(h.proc);
            }
        }
        v
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    Waiting,
    Granted,
}

struct Waiter {
    key: Vec<u8>,
    owner: u64,
    mode: LockMode,
    /// What the backend held of the lock when it joined the queue (PGPROC.heldLocks).
    held: u16,
    status: Status,
    since: Instant,
    /// What the waiting backend sleeps on (its PGPROC semaphore): signalled when the lock
    /// is granted, so a release wakes the backends it lets in, not every waiter.
    cv: Arc<Condvar>,
}

/// A row lock held by a (sub)transaction.
#[derive(Clone, Debug)]
struct RowHold {
    /// The lock id of the (sub)transaction holding it (its transaction lock).
    holder: u64,
    /// The top-level transaction.
    owner: u64,
    proc: u64,
    mode: RowLockMode,
    /// The lock is an update's or a delete's (the tuple's xmax isn't lock-only).
    modifies: bool,
}

#[derive(Default)]
struct State {
    /// (Keyed with the fast hasher: a row lock is taken for every row a statement writes.)
    locks: crate::exec::fasthash::HashMap<Vec<u8>, Entry>,
    /// Waiting backends' requests (a backend waits for one lock at a time).
    waiters: HashMap<u64, Waiter>,
    /// The process id of each backend. (Keyed with the fast hasher: looked at for every row
    /// lock; only looked up, never iterated.)
    pids: crate::exec::fasthash::HashMap<u64, i32>,
    rows: crate::exec::fasthash::HashMap<Vec<u8>, Vec<RowHold>>,
    /// Prepared transactions' dummy backends (`transfer`).
    prepared: std::collections::HashSet<u64>,
    /// Transactions' compact row and unique-key locks (`bulklocks`), by transaction: what
    /// `rows` and the unique keys of `locks` would otherwise hold for them.
    bulk: crate::exec::fasthash::HashMap<u64, BulkLocks>,
    /// Exclusion constraints' entries in progress, by constraint and writing transaction (its lock
    /// owner): their lock (`EXCL_ENTRY`), row key and writer. An ended one (`excl_alive`) is gone
    /// (dropped lazily). By transaction, so a check reads only the others' entries: a
    /// statement's own thousands of new rows used to be filtered for each of them.
    excl: HashMap<u32, HashMap<u64, ExclList>>,
    /// How many entries were made so far.
    excl_made: u64,
    /// Who checks a constraint or unique index before entering (`watch_excl`): how many entries had been made when each read
    /// the lists. One made later stays there when it ends, for its row may be there since they read the table; an earlier one
    /// they had in the lists, or read the table after its end.
    excl_watched: HashMap<u32, Vec<u64>>,
    /// Autovacuum workers' backends, with what cancels each one's work.
    autovacuum: HashMap<u64, std::sync::Arc<AtomicBool>>,
    /// Relation keys with a strong lock held or awaited, counted in `strong` (the fast path's
    /// partitions: `FastPath::strong`).
    strong_keys: std::collections::HashSet<Vec<u8>>,
    strong: Arc<[std::sync::atomic::AtomicU32]>,
}

impl State {
    fn add_excl_entry(&mut self, con: u32, key: &[u8], row: &[u8], owner: u64, kh: KeyHolder) {
        let State { locks, excl, excl_made, excl_watched, .. } = self;
        *excl_made += 1;
        let list = excl.entry(con).or_default().entry(owner).or_default();
        // (An earlier try of the row's speculative insertion, given up.)
        if list.speculative.remove(key)
            && let Some(i) = list.entries.iter().rposition(|(k, ..)| k == key).filter(|&i| list.entries[i].2.token.is_some())
        {
            list.entries.remove(i);
        }
        if kh.token.is_some() {
            list.speculative.insert(key.to_vec());
        }
        list.entries.push((key.to_vec(), row.to_vec(), kh, *excl_made));
        // (Its ended entries dropped as the list doubles: amortized, not per entry.)
        if list.entries.len() >= list.prune_at {
            let kept = excl_kept(excl_watched, con);
            list.entries.retain(|(k, _, kh, n)| *n > kept || excl_alive(locks, owner, k, kh));
            list.prune_at = (list.entries.len() * 2).max(64);
        }
    }

    fn excl_entries(&mut self, con: u32, me: u64) -> (u64, Vec<(Vec<u8>, KeyHolder)>) {
        let State { locks, excl, excl_made, excl_watched, .. } = self;
        let Some(by) = excl.get_mut(&con) else { return (*excl_made, Vec::new()) };
        let kept = excl_kept(excl_watched, con);
        let mut out = Vec::new();
        by.retain(|&owner, list| {
            if owner == me {
                return true;
            }
            list.entries.retain(|(k, row, kh, n)| {
                let alive = excl_alive(locks, owner, k, kh);
                if alive {
                    out.push((*n, (row.clone(), kh.clone())));
                }
                alive || *n > kept
            });
            !list.entries.is_empty()
        });
        if by.is_empty() {
            excl.remove(&con);
        }
        out.sort_unstable_by_key(|(n, _)| *n);
        (*excl_made, out.into_iter().map(|(_, e)| e).collect())
    }

    /// A strong lock of relation `key` is held or asked for.
    fn mark_strong(&mut self, key: &[u8]) {
        if self.strong_keys.insert(key.to_vec()) {
            self.strong[fast_partition(key)].fetch_add(1, Ordering::SeqCst);
        }
    }

    /// `key` marked strong, but no longer held or awaited in a strong mode: unmark it.
    fn sync_strong(&mut self, key: &[u8]) {
        if !self.strong_keys.contains(key) {
            return;
        }
        let strong = self.locks.get(key).is_some_and(|e| {
            e.holds.iter().any(|h| strong_relation_lock(key, h.mode))
                || e.queue.iter().any(|p| self.waiters.get(p).is_some_and(|w| strong_relation_lock(key, w.mode)))
        });
        if !strong {
            self.strong_keys.remove(key);
            self.strong[fast_partition(key)].fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// The lock waits in progress, by their cancel flag's address: what a cancel or terminate
/// request signals (Postgres's SIGINT sets the waiter's latch), so it ends the wait at
/// once, not at the next poll. Touched only by backends that wait.
static SLEEPING: std::sync::LazyLock<Mutex<HashMap<usize, Arc<Condvar>>>> =
    std::sync::LazyLock::new(Default::default);

/// A cancel or terminate request set `flag`: wake its backend if it waits for a lock or
/// sleeps (`latch_sleep`).
pub fn interrupt(flag: &AtomicBool) {
    let key = flag as *const AtomicBool as usize;
    if let Some(cv) = SLEEPING.lock().get(&key) {
        cv.notify_one();
    }
    let latches = LATCHES.lock().get(&key).cloned().unwrap_or_default();
    for l in latches {
        // (Under the latch's mutex: the sleeper checks the flag and waits under it, so the
        // wakeup can't fall between the two.)
        let _g = l.0.lock();
        l.1.notify_all();
    }
}

/// Backends sleeping in `latch_sleep`, by their cancel flag's address (parallel workers
/// share their leader's flag).
type Latch = Arc<(Mutex<()>, Condvar)>;
static LATCHES: std::sync::LazyLock<Mutex<HashMap<usize, Vec<Latch>>>> = std::sync::LazyLock::new(Default::default);

/// Sleep up to `d`, ending at once when a cancel or terminate request sets `flag`: pg_sleep's
/// WaitLatch on MyLatch, which the request's signal sets. (A poll would let a request that
/// comes in its last interval go unnoticed: the statement ends, and the next message read
/// discards the request, as ProcessInterrupts does while DoingCommandRead.)
pub fn latch_sleep(flag: &AtomicBool, d: Duration) {
    let key = flag as *const AtomicBool as usize;
    let latch: Latch = Arc::new((Mutex::new(()), Condvar::new()));
    LATCHES.lock().entry(key).or_default().push(latch.clone());
    struct Registered(usize, Latch);
    impl Drop for Registered {
        fn drop(&mut self) {
            let mut all = LATCHES.lock();
            if let Some(v) = all.get_mut(&self.0) {
                v.retain(|l| !Arc::ptr_eq(l, &self.1));
                if v.is_empty() {
                    all.remove(&self.0);
                }
            }
        }
    }
    let _registered = Registered(key, latch.clone());
    let mut g = latch.0.lock();
    if !flag.load(Ordering::Relaxed) {
        latch.1.wait_for(&mut g, d);
    }
}

/// Whether `key` is a unique key's lock (`UNIQUE_KEY`).
fn is_unique_key(key: &[u8]) -> bool {
    key.len() >= 8 && key[..7] == [0; 7] && key[7] == UNIQUE_KEY
}

/// What a compact unique key keeps of its row's storage key: the part after the table's
/// heap prefix, which the lock key already names (its table's oid follows the tag); none
/// when the row key isn't under it.
fn compact_row_payload<'a>(key: &[u8], row_key: Option<&'a [u8]>) -> &'a [u8] {
    match (key.get(8..12), row_key) {
        (Some(table), Some(r)) if r.len() > 8 && r[..4] == *table && r[4..8] == [0; 4] => &r[8..],
        _ => &[],
    }
}

/// The row key a compact unique key's payload stands for (`compact_row_payload`).
fn compact_row_key(key: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    if payload.is_empty() {
        return None;
    }
    let mut r = key.get(8..12)?.to_vec();
    r.extend_from_slice(&[0; 4]);
    r.extend_from_slice(payload);
    Some(r)
}

/// Locks taken into compact sets so far (row locks and unique keys; tests read it).
pub static COMPACT_HOLDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl State {
    /// The compact row locks on `row`, as holds (none when no transaction has any).
    fn bulk_row_holds(&self, row: &[u8]) -> Vec<RowHold> {
        let mut out = Vec::new();
        for (&owner, b) in &self.bulk {
            for g in &b.segs {
                if let Some(t) = g.rows.get(row) {
                    let (mode, modifies) = untag(t);
                    out.push(RowHold { holder: g.holder, owner, proc: b.proc, mode, modifies });
                }
            }
        }
        out
    }

    /// Move a compact unique-key lock on `key` into the main table (someone else asks for
    /// it): from there it is queued for, released and reported as any lock.
    fn materialize(&mut self, key: &[u8]) {
        if self.bulk.is_empty() || !is_unique_key(key) {
            return;
        }
        let mut found = None;
        'all: for (&owner, b) in self.bulk.iter_mut() {
            for g in &mut b.segs {
                let row_key = g.ukeys.payload(key).and_then(|p| compact_row_key(key, p));
                if g.ukeys.remove(key) {
                    g.moved.push(key.to_vec());
                    found = Some((owner, b.proc, g.holder, g.xid, row_key));
                    break 'all;
                }
            }
        }
        if let Some((owner, proc, holder, xid, row_key)) = found {
            let e = self.locks.entry(key.to_vec()).or_default();
            e.holds.push(Hold::new(owner, proc, LockMode::Exclusive, false));
            e.key_holder = Some((owner, KeyHolder { holder, xid, token: None, row: None, stored: None, row_key }));
        }
    }

    /// Release `owner`'s holds of the unique keys a compact segment moved to the main table
    /// (one count each: a later lock of the key by the transaction is its own).
    fn release_moved(&mut self, owner: u64, moved: Vec<Vec<u8>>) {
        for k in moved {
            if let Some(e) = self.locks.get_mut(&k)
                && let Some(i) = e.holds.iter().position(|h| h.owner == owner && h.mode == LockMode::Exclusive)
            {
                e.holds[i].count -= 1;
                if e.holds[i].count == 0 {
                    e.holds.remove(i);
                }
                LockManager::wakeup(self, &k);
                LockManager::drop_empty(self, &k);
            }
        }
    }
}

pub struct LockManager {
    state: Mutex<State>,
    fast: FastPath,
    /// The cluster's locks on shared objects, some of which are in every database's manager.
    pub across: std::sync::OnceLock<std::sync::Weak<super::sharedlocks::SharedLocks>>,
}

impl Default for LockManager {
    fn default() -> Self {
        let fast = FastPath::default();
        let state = State { strong: fast.strong.clone(), ..Default::default() };
        LockManager { state: Mutex::new(state), fast, across: Default::default() }
    }
}

/// One heavyweight lock as pg_locks shows it.
#[derive(Clone, Debug)]
pub struct LockInfo {
    pub tag: Tag,
    pub pid: Option<i32>,
    pub owner: u64,
    pub mode: LockMode,
    pub granted: bool,
    pub fastpath: bool,
    pub wait_start: Option<Instant>,
}

/// The backend of a lock owner: a session's own owner carries its pid (`SessionState::
/// lock_owner`); a transaction's is its session's (`peer`), or itself without one.
pub fn proc_of(owner: u64, peer: Option<u64>) -> u64 {
    if owner >> 63 == 1 { owner } else { peer.unwrap_or(owner) }
}

fn pid_of(proc: u64) -> Option<i32> {
    (proc >> 63 == 1).then_some(proc as u32 as i32)
}

/// ProcSleep's log_lock_waits lines for the lock at `key` that `proc` waits for in `mode`:
/// `what` is "still waiting for", "acquired", "detected deadlock while waiting for" or
/// "avoided deadlock for" (whose message ends "by rearranging queue order"); `holders`: the
/// DETAIL listing the lock's holders and wait queue.
fn log_wait(s: &State, key: &[u8], proc: u64, mode: LockMode, start: Instant, what: &str, holders: bool) {
    let pid = |p: u64| s.pids.get(&p).copied().or_else(|| pid_of(p)).unwrap_or(0);
    let e = s.locks.get(key);
    // DescribeLockTag.
    let tag = match tag_of(key, e.map_or(0, |e| e.xid)) {
        Tag::Relation { db, rel } => format!("relation {rel} of database {db}"),
        Tag::Tuple { db, rel, .. } => format!("tuple of relation {rel} of database {db}"),
        Tag::Transaction { xid, .. } if xid != 0 => format!("transaction {xid}"),
        Tag::Transaction { id, .. } => format!("virtual transaction {}", super::procs::vxid_of_owner(id).unwrap_or_default()),
        Tag::Object { db, class, obj, .. } => format!("object {obj} of class {class} of database {db}"),
        Tag::SpecToken { xid, token } => format!("speculative token {token} of transaction {xid}"),
        Tag::ApplyTransaction { db, sub, xid, .. } => format!("remote transaction {xid} of subscription {sub} of database {db}"),
        Tag::Advisory(_) | Tag::Other(_) => "advisory lock".to_string(),
    };
    let us = start.elapsed().as_micros();
    let after = format!("after {}.{:03} ms", us / 1000, us % 1000);
    let me = pid(proc);
    let text = match what {
        "avoided deadlock for" => format!("process {me} avoided deadlock for {} on {tag} by rearranging queue order {after}", mode.name()),
        _ => format!("process {me} {what} {} on {tag} {after}", mode.name()),
    };
    let detail = holders.then(|| {
        let mut held: Vec<i32> = Vec::new();
        for h in e.map_or(&[][..], |e| &e.holds[..]) {
            if !held.contains(&pid(h.proc)) {
                held.push(pid(h.proc));
            }
        }
        let list = |v: &[i32]| v.iter().map(i32::to_string).collect::<Vec<_>>().join(", ");
        let queue: Vec<i32> = e.map_or(&[][..], |e| &e.queue[..]).iter().map(|p| pid(*p)).collect();
        let (one, many) = ("Process holding the lock", "Processes holding the lock");
        format!("{}: {}. Wait queue: {}.", if held.len() == 1 { one } else { many }, list(&held), list(&queue))
    });
    crate::log::backend(&crate::log::Message { detail: detail.as_deref(), ..crate::log::Message::log(&text) });
}

enum Deadlock {
    None,
    Soft,
    /// The cycle: (backend, lock key, mode it waits for).
    Hard(Vec<(u64, Vec<u8>, LockMode)>),
}

/// The fast path (`FastSlot`).
impl LockManager {
    /// Backend `proc`'s fast-path slot (a session's backend only: a transaction without one
    /// has a backend of its own).
    pub fn fast_slot(&self, proc: u64) -> Option<Arc<FastSlot>> {
        if proc >> 63 == 0 {
            return None;
        }
        if let Some(s) = self.fast.slots.read().get(&proc) {
            return Some(s.clone());
        }
        let mut slots = self.fast.slots.write();
        Some(
            slots
                .entry(proc)
                .or_insert_with(|| {
                    Arc::new(FastSlot { proc, holds: Mutex::new(FastHolds::default()), xact: AtomicU64::new(0) })
                })
                .clone(),
        )
    }

    /// Backend `proc` is gone: its slot too.
    pub fn end_proc(&self, proc: u64) {
        let Some(slot) = self.fast.slots.write().remove(&proc) else { return };
        if !slot.holds.lock().holds.is_empty() {
            // (Not expected: what it still held goes to the main table.)
            let mut s = self.state.lock();
            Self::move_slot(&mut s, &slot, None);
        }
    }

    /// Lock `key` in `mode` for `owner` on the fast path, when it can be (a weak lock of a
    /// relation of the database, no strong one held or asked for in its partition).
    pub fn acquire_fast(&self, slot: &FastSlot, key: &[u8], owner: u64, mode: LockMode) -> bool {
        if mode > LockMode::RowExclusive || !is_local_relation(key) {
            return false;
        }
        let mut fast = slot.holds.lock();
        let holds = &mut fast.holds;
        if self.fast.strong[fast_partition(key)].load(Ordering::SeqCst) != 0 {
            return false;
        }
        match holds.iter_mut().find(|h| h.owner == owner && h.mode == mode && h.key.as_slice() == key) {
            Some(h) => h.count += 1,
            None => holds.push(FastHold { key: super::LockKey::from_slice(key), owner, mode, count: 1, seq: next_seq() }),
        }
        true
    }

    /// Release one of `owner`'s fast-path holds of `key` in `mode`; false when it has none
    /// there (it is in the main table).
    pub fn release_fast(&self, slot: &FastSlot, key: &[u8], owner: u64, mode: LockMode) -> bool {
        let mut fast = slot.holds.lock();
        let holds = &mut fast.holds;
        let Some(i) = holds.iter().position(|h| h.owner == owner && h.mode == mode && h.key.as_slice() == key) else {
            return false;
        };
        holds[i].count -= 1;
        if holds[i].count == 0 {
            holds.swap_remove(i);
        }
        true
    }

    /// Release every fast-path hold of `owner`; true when any of this owner's holds moved
    /// to the main table meanwhile (they are released there).
    pub fn release_fast_owner(&self, slot: &FastSlot, owner: u64) -> bool {
        let mut fast = slot.holds.lock();
        let holds = &mut fast.holds;
        holds.retain(|h| h.owner != owner);
        if slot.xact.load(Ordering::Relaxed) == owner {
            slot.xact.store(0, Ordering::Relaxed);
        }
        // (Mostly none moved: no hash of the owner.)
        !fast.moved.is_empty() && fast.moved.remove(&owner)
    }

    /// Hold transaction `owner`'s own lock (`hold_xact_lock` in Exclusive mode, before its
    /// first snapshot is registered) on backend `slot`'s fast path, as PostgreSQL's
    /// VirtualXactLockTableInsert does: nothing of the main table is locked until another
    /// backend asks for it (`acquire` moves it there first).
    pub fn hold_xact_fast(&self, slot: &FastSlot, owner: u64) {
        let mut fast = slot.holds.lock();
        let holds = &mut fast.holds;
        holds.push(FastHold {
            key: super::LockKey::from_slice(&xact_key_bytes(owner)),
            owner,
            mode: LockMode::Exclusive,
            count: 1,
            seq: next_seq(),
        });
        slot.xact.store(owner, Ordering::Release);
    }

    /// Move transaction `owner`'s own lock (`key`) from the fast path of the backend holding
    /// it, if one does, into the main table.
    fn move_fast_xact(&self, s: &mut State, key: &[u8], owner: u64) {
        let slots = self.fast.slots.read();
        for slot in slots.values().filter(|sl| sl.xact.load(Ordering::Acquire) == owner) {
            Self::move_slot(s, slot, Some(key));
        }
    }

    /// Move the fast-path holds of relation `key` (every relation: None) into the main table,
    /// in the order they were taken among the holds there.
    fn move_fast(&self, s: &mut State, key: Option<&[u8]>) {
        let slots: Vec<Arc<FastSlot>> = self.fast.slots.read().values().cloned().collect();
        for slot in slots {
            Self::move_slot(s, &slot, key);
        }
    }

    fn move_slot(s: &mut State, slot: &FastSlot, key: Option<&[u8]>) {
        let mut fast = slot.holds.lock();
        let holds = &mut fast.holds;
        if holds.is_empty() {
            return;
        }
        let moved: Vec<FastHold> = match key {
            Some(k) if holds.iter().any(|h| h.key.as_slice() == k) => {
                let (m, kept) = std::mem::take(holds).into_iter().partition(|h| h.key.as_slice() == k);
                *holds = kept;
                m
            }
            Some(_) => return,
            None => std::mem::take(holds),
        };
        for h in moved {
            fast.moved.insert(h.owner);
            let e = s.locks.entry(h.key.to_vec()).or_default();
            if let Some(x) = e.holds.iter_mut().find(|x| x.owner == h.owner && x.proc == slot.proc && x.mode == h.mode) {
                x.count += h.count;
                continue;
            }
            let at = e.holds.iter().position(|x| x.seq > h.seq).unwrap_or(e.holds.len());
            let hold = Hold { owner: h.owner, proc: slot.proc, mode: h.mode, count: h.count, fastpath: true, seq: h.seq };
            e.holds.insert(at, hold);
        }
    }
}

impl LockManager {
    /// Acquire heavyweight lock `key` in `mode` for `owner`, of backend `proc`. Ok(false)
    /// only for SKIP LOCKED when it isn't free; NOWAIT errors with "could not obtain lock on
    /// {what}".
    pub fn acquire(
        &self,
        key: &[u8],
        owner: u64,
        proc: u64,
        mode: LockMode,
        w: &Waits<'_>,
        what: &dyn Fn() -> String,
    ) -> Result<bool> {
        let mut s = self.state.lock();
        // (A compact unique-key lock someone else asks for goes to the main table first.)
        s.materialize(key);
        // A strong relation lock: counted for the fast path, whose holds of the relation move
        // here (FastPathTransferRelationLocks).
        if strong_relation_lock(key, mode) {
            s.mark_strong(key);
            self.move_fast(&mut s, Some(key));
        }
        // A transaction's own lock may be on its backend's fast path.
        if let Some(id) = xact_key_owner(key) {
            self.move_fast_xact(&mut s, key, id);
        }
        if let Some(pid) = pid_of(proc) {
            s.pids.insert(proc, pid);
        }
        let wait_mask = {
            let e = s.locks.get(key);
            e.map_or(0, |e| {
                e.queue
                    .iter()
                    .filter_map(|p| s.waiters.get(p))
                    .fold(0, |m, w| m | w.mode.bit())
            })
        };
        let e = s.locks.entry(key.to_vec()).or_default();
        // A strong relation lock moves the fast-path holds into the main table.
        if mode > LockMode::ShareUpdateExclusive {
            for h in &mut e.holds {
                h.fastpath = false;
            }
        }
        // Held in this mode already (by this owner or another of the backend's): granted.
        if e.holds.iter().any(|h| h.proc == proc && h.mode == mode) {
            e.grant(owner, proc, mode, key);
            return Ok(true);
        }
        if mode.conflicts() & wait_mask == 0 && !e.conflicts(proc, mode) {
            e.grant(owner, proc, mode, key);
            return Ok(true);
        }
        // JoinWaitQueue.
        let my_held = e.held_mask(proc);
        let mut insert_at = None;
        if my_held != 0 {
            let mut ahead = 0u16;
            let queue = e.queue.clone();
            for (i, wp) in queue.iter().enumerate() {
                let Some(other) = s.waiters.get(wp) else { continue };
                if other.mode.conflicts() & my_held != 0 {
                    if mode.conflicts() & other.held != 0 {
                        // RememberSimpleDeadLock: each waits for the other.
                        let cycle = vec![
                            (proc, key.to_vec(), mode),
                            (*wp, other.key.clone(), other.mode),
                        ];
                        let msg = self.report(&s, &cycle);
                        Self::drop_empty(&mut s, key);
                        return Err(msg);
                    }
                    let e = s.locks.get_mut(key).unwrap();
                    if mode.conflicts() & ahead == 0 && !e.conflicts(proc, mode) {
                        e.grant(owner, proc, mode, key);
                        return Ok(true);
                    }
                    insert_at = Some(i);
                    break;
                }
                ahead |= other.mode.bit();
            }
        }
        match w.policy {
            WaitPolicy::NoWait => {
                Self::drop_empty(&mut s, key);
                return Err(Error::new(
                    code::LOCK_NOT_AVAILABLE,
                    format!("could not obtain lock on {}", what()),
                ));
            }
            WaitPolicy::SkipLocked => {
                Self::drop_empty(&mut s, key);
                return Ok(false);
            }
            WaitPolicy::Block => {}
        }
        // An autovacuum worker holding a conflicting lock is canceled
        // (GetBlockingAutoVacuumPgproc: PostgreSQL's deadlock checker does it after
        // deadlock_timeout; it is done at once here, so the wait is shorter).
        if !s.autovacuum.is_empty() {
            for h in &s.locks[key].holds {
                if h.proc != proc
                    && h.mode.conflicts_with(mode)
                    && let Some(c) = s.autovacuum.get(&h.proc)
                {
                    c.store(true, Ordering::Relaxed);
                    interrupt(c);
                }
            }
        }
        let e = s.locks.get_mut(key).unwrap();
        match insert_at {
            Some(i) => e.queue.insert(i, proc),
            None => e.queue.push(proc),
        }
        let start = Instant::now();
        let cv = Arc::new(Condvar::new());
        s.waiters.insert(
            proc,
            Waiter {
                key: key.to_vec(),
                owner,
                mode,
                held: my_held,
                status: Status::Waiting,
                since: start,
                cv: cv.clone(),
            },
        );
        // (Registered for `interrupt` while it waits.)
        struct Sleeping(usize);
        impl Drop for Sleeping {
            fn drop(&mut self) {
                SLEEPING.lock().remove(&self.0);
            }
        }
        let flag = w.cancel as *const AtomicBool as usize;
        SLEEPING.lock().insert(flag, cv.clone());
        let _sleeping = Sleeping(flag);
        // What the statement said so far reaches the client before it waits.
        drop(s);
        crate::exec::flush_live_notices();
        let mut s = self.state.lock();
        let mut checked = false;
        // Whether the check found nothing in this manager: the other databases' come next.
        let mut across = false;
        // log_lock_waits (the statement carries a log context only when it is on).
        let log_waits = crate::log::logs_lock_waits();
        let mut logged = false;
        loop {
            if s.waiters.get(&proc).is_some_and(|w| w.status == Status::Granted) {
                if logged {
                    log_wait(&s, key, proc, mode, start, "acquired", false);
                }
                s.waiters.remove(&proc);
                // A cancel that came while it slept was Postgres's interrupt of the wait, before
                // the grant: the lock goes back.
                if w.cancel.load(Ordering::Relaxed) {
                    drop(s);
                    self.release(key, owner, mode);
                    return Err(Error::new(code::QUERY_CANCELED, "canceling statement due to user request"));
                }
                return Ok(true);
            }
            let now = Instant::now();
            let fail = if let Some(e) = w.refused(start, now) {
                Some(e)
            } else if !checked && now >= start + w.deadlock_timeout {
                checked = true;
                match self.deadlock_check(&mut s, proc) {
                    Deadlock::Hard(cycle) => {
                        if log_waits {
                            log_wait(&s, key, proc, mode, start, "detected deadlock while waiting for", true);
                        }
                        Some(self.report(&s, &cycle))
                    }
                    Deadlock::Soft => {
                        if log_waits {
                            log_wait(&s, key, proc, mode, start, "avoided deadlock for", true);
                            logged = true;
                            log_wait(&s, key, proc, mode, start, "still waiting for", true);
                        }
                        // (Queues reordered: whoever that lets in was woken.)
                        continue;
                    }
                    Deadlock::None => {
                        if log_waits {
                            logged = true;
                            log_wait(&s, key, proc, mode, start, "still waiting for", true);
                        }
                        across = true;
                        None
                    }
                }
            } else {
                None
            };
            if std::mem::take(&mut across)
                && let Some(all) = self.across.get().and_then(std::sync::Weak::upgrade)
            {
                drop(s);
                if let Some(e) = all.deadlock(proc) {
                    return Err(e);
                }
                s = self.state.lock();
                continue;
            }
            if let Some(e) = fail {
                self.remove_waiter(&mut s, proc);
                drop(s);
                return Err(e);
            }
            let mut wake = now + Duration::from_millis(50);
            if !checked {
                wake = wake.min(start + w.deadlock_timeout);
            }
            if let Some(t) = w.lock_timeout {
                wake = wake.min(start + t);
            }
            if let Some(d) = w.deadline {
                wake = wake.min(d);
            }
            if let Some(d) = w.txn_deadline {
                wake = wake.min(d);
            }
            cv.wait_until(&mut s, wake.max(now + Duration::from_millis(1)));
        }
    }

    fn drop_empty(s: &mut State, key: &[u8]) {
        s.sync_strong(key);
        if s.locks.get(key).is_some_and(|e| e.holds.is_empty() && e.queue.is_empty()) {
            s.locks.remove(key);
        }
    }

    /// RemoveFromWaitQueue, and the wakeups it may allow.
    fn remove_waiter(&self, s: &mut State, proc: u64) {
        let Some(w) = s.waiters.remove(&proc) else { return };
        if let Some(e) = s.locks.get_mut(&w.key) {
            e.queue.retain(|p| *p != proc);
        }
        Self::wakeup(s, &w.key);
        Self::drop_empty(s, &w.key);
    }

    /// ProcLockWakeup: grant waiters in queue order while they conflict neither with what
    /// is held nor with the waiters still ahead of them.
    fn wakeup(s: &mut State, key: &[u8]) {
        let Some(e) = s.locks.get_mut(key) else { return };
        let mut ahead = 0u16;
        let mut i = 0;
        while i < e.queue.len() {
            let p = e.queue[i];
            let Some(w) = s.waiters.get_mut(&p) else {
                e.queue.remove(i);
                continue;
            };
            if w.mode.conflicts() & ahead == 0 && !e.conflicts(p, w.mode) {
                e.grant(w.owner, p, w.mode, key);
                w.status = Status::Granted;
                w.cv.notify_one();
                e.queue.remove(i);
            } else {
                ahead |= w.mode.bit();
                i += 1;
            }
        }
    }

    /// Release one count of `owner`'s hold of `mode`.
    /// Backend `proc` is an autovacuum worker whose work `cancel` cancels (None: no more).
    pub fn set_autovacuum(&self, proc: u64, cancel: Option<std::sync::Arc<AtomicBool>>) {
        let mut s = self.state.lock();
        match cancel {
            Some(c) => s.autovacuum.insert(proc, c),
            None => s.autovacuum.remove(&proc),
        };
    }

    pub fn release(&self, key: &[u8], owner: u64, mode: LockMode) {
        let mut s = self.state.lock();
        if let Some(e) = s.locks.get_mut(key)
            && let Some(i) = e.holds.iter().position(|h| h.owner == owner && h.mode == mode)
        {
            e.holds[i].count -= 1;
            if e.holds[i].count == 0 {
                e.holds.remove(i);
            }
            Self::wakeup(&mut s, key);
            Self::drop_empty(&mut s, key);
        }
        drop(s);
    }

    /// Release everything `owner` holds of these heavyweight locks.
    pub fn release_all(&self, owner: u64, keys: impl IntoIterator<Item = Vec<u8>>) {
        self.release_with_rows(owner, keys, std::iter::empty::<Vec<u8>>());
    }

    /// A transaction ending: its row locks on `rows`, then its heavyweight locks (its
    /// transaction locks among them, so waiters see the rows free when they wake). A key may
    /// come more than once: its first releases every hold `owner` has of it.
    pub fn release_with_rows(
        &self,
        owner: u64,
        keys: impl IntoIterator<Item = impl AsRef<[u8]>>,
        rows: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) {
        let mut s = self.state.lock();
        if let Some(b) = s.bulk.remove(&owner) {
            for g in b.segs {
                s.release_moved(owner, g.moved);
            }
        }
        for r in rows {
            let r = r.as_ref();
            if let Some(holds) = s.rows.get_mut(r) {
                holds.retain(|h| h.owner != owner);
                if holds.is_empty() {
                    s.rows.remove(r);
                }
            }
        }
        for k in keys {
            let k = k.as_ref();
            if let Some(e) = s.locks.get_mut(k) {
                e.holds.retain(|h| h.owner != owner);
                Self::wakeup(&mut s, k);
                Self::drop_empty(&mut s, k);
            }
        }
        drop(s);
    }

    /// Subtransactions aborting: their row locks on `rows` go, then their transaction locks.
    pub fn release_subxact(&self, owner: u64, holders: &[u64], rows: &[Vec<u8>]) {
        let mut s = self.state.lock();
        if let Some(b) = s.bulk.get_mut(&owner) {
            let (gone, kept): (Vec<_>, Vec<_>) =
                std::mem::take(&mut b.segs).into_iter().partition(|g| holders.contains(&g.holder));
            b.segs = kept;
            for g in gone {
                s.release_moved(owner, g.moved);
            }
        }
        for r in rows {
            if let Some(holds) = s.rows.get_mut(r) {
                holds.retain(|h| !(h.owner == owner && holders.contains(&h.holder)));
                if holds.is_empty() {
                    s.rows.remove(r);
                }
            }
        }
        for id in holders {
            let k = xact_key(*id);
            if let Some(e) = s.locks.get_mut(&k) {
                e.holds.retain(|h| h.owner != owner);
                Self::wakeup(&mut s, &k);
                Self::drop_empty(&mut s, &k);
            }
        }
        drop(s);
    }

    /// MinimumActiveBackends, only for a positive commit_delay. An assigned
    /// top-level XID already owns an exclusive transaction lock until release.
    /// A subtransaction's owner differs from its holder, a prepared transaction
    /// has no backend pid, and a virtual transaction alone has no xid.
    pub(crate) fn commit_siblings(&self, me: u64, limit: u32) -> u32 {
        let s = self.state.lock();
        let mut count = 0;
        for (key, entry) in &s.locks {
            if entry.xid == 0 {
                continue;
            }
            let Some(holder) = xact_key_owner(key) else { continue };
            if entry.holds.iter().any(|h| {
                h.owner == holder && h.mode == LockMode::Exclusive && h.proc != me
                    && pid_of(h.proc).is_some()
                    && !s.waiters.get(&h.proc).is_some_and(|w| w.status == Status::Waiting)
            }) {
                count += 1;
                if count == limit {
                    break;
                }
            }
        }
        count
    }

    /// The holder of a lock of one of the transaction ids `xids` (`hold_xact_lock`), to wait
    /// for by `xact_key`: None when none of them holds one here (it is another database's, or
    /// just gets its id).
    pub fn holder_of_xids(&self, xids: &[u64]) -> Option<u64> {
        let s = self.state.lock();
        s.locks
            .iter()
            .filter(|(_, e)| e.xid != 0 && !e.holds.is_empty() && xids.contains(&e.xid))
            .find_map(|(k, _)| xact_key_owner(k))
    }

    /// Hold (sub)transaction `holder`'s own lock from when it gets a transaction id
    /// (`xid`), so others can wait for it to end.
    pub fn hold_xact_lock(&self, holder: u64, owner: u64, proc: u64, xid: u64) {
        let mut s = self.state.lock();
        if let Some(pid) = pid_of(proc) {
            s.pids.insert(proc, pid);
        }
        Self::hold_xact(&mut s, holder, owner, proc, xid);
    }

    /// Hold (sub)transaction `holder`'s own lock, so others can wait for it to end.
    fn hold_xact(s: &mut State, holder: u64, owner: u64, proc: u64, xid: u64) {
        let e = s.locks.entry(xact_key(holder)).or_default();
        if xid != 0 {
            e.xid = xid;
        }
        // (One moved from the fast path is the transaction id's lock now: not fast-path.)
        match e.holds.iter_mut().find(|h| h.owner == owner) {
            Some(h) => h.fastpath = false,
            None => e.holds.push(Hold::new(owner, proc, LockMode::Exclusive, false)),
        }
    }

    /// Lock row `row` (its data key) in `mode` for (sub)transaction `holder` of top-level
    /// transaction `owner`, as heap_lock_tuple does: Ok(false) only for SKIP LOCKED. `tuple_of`
    /// gives the row's heavyweight tuple lock key; `xid` the holder's transaction id. The
    /// holder's transaction lock (`xact_key(holder)`) is held from here on. With `compact`,
    /// a new hold may go into the transaction's compact set (`bulklocks`), which it is told:
    /// such a hold is released with the transaction (or its subtransaction), not by row.
    #[allow(clippy::too_many_arguments)]
    pub fn lock_row(
        &self,
        row: &[u8],
        tuple_of: &dyn Fn() -> Vec<u8>,
        holder: u64,
        owner: u64,
        proc: u64,
        xid: u64,
        mode: RowLockMode,
        w: &Waits<'_>,
        what: &dyn Fn() -> String,
        mut compact: Option<&mut bool>,
        xact_ctx: &dyn Fn() -> Option<String>,
    ) -> Result<bool> {
        // (The tuple lock's key, made only for a wait.)
        let tuple_key = std::cell::OnceCell::new();
        let tuple = || tuple_key.get_or_init(tuple_of).as_slice();
        let mut have_tuple_lock = false;
        let mut first = true;
        let mut skip_tuple_lock = false;
        let release_tuple = |this: &Self, have: bool| {
            if have {
                this.release(tuple(), owner, mode.heavy());
            }
        };
        loop {
            let mut s = self.state.lock();
            if let Some(pid) = pid_of(proc)
                && s.pids.get(&proc) != Some(&pid)
            {
                s.pids.insert(proc, pid);
            }
            // (A bulk statement's next row: no hold in the main table, and only this
            // transaction has compact ones, so nothing can conflict: its compact set takes it
            // without the holds listed.)
            if first
                && compact.is_some()
                && !s.rows.contains_key(row)
                && s.bulk.keys().all(|&o| o == owner)
            {
                // (One probe when the transaction's only compact set is this holder's, as
                // without savepoints: that set's transaction lock is held already.)
                if let Some(b) = s.bulk.get_mut(&owner)
                    && let [g] = &mut b.segs[..]
                    && g.holder == holder
                    && g.xid != 0
                {
                    let mut prior = None;
                    if g.rows.upsert(row, |t| {
                        prior = t;
                        t.unwrap_or(row_tag(mode, false))
                    }) {
                        match prior.map(|t| untag(t).0) {
                            None => {
                                if let Some(flag) = compact.as_deref_mut() {
                                    *flag = true;
                                }
                                COMPACT_HOLDS.fetch_add(1, Ordering::Relaxed);
                                return Ok(true);
                            }
                            Some(m) if m >= mode => return Ok(true),
                            // (A weaker hold of ours: promoted the usual way.)
                            Some(_) => {}
                        }
                    }
                }
                let held = s.bulk.get(&owner).and_then(|b| b.segs.iter().filter_map(|g| g.rows.get(row)).map(|t| untag(t).0).max());
                if held.is_some_and(|m| m >= mode) {
                    return Ok(true);
                }
                if held.is_none() {
                    Self::hold_xact(&mut s, holder, owner, proc, xid);
                    let b = s.bulk.entry(owner).or_insert_with(|| BulkLocks { proc, segs: Vec::new() });
                    if b.seg(holder, xid).rows.upsert(row, |_| row_tag(mode, false)) {
                        if let Some(flag) = compact.as_deref_mut() {
                            *flag = true;
                        }
                        COMPACT_HOLDS.fetch_add(1, Ordering::Relaxed);
                        return Ok(true);
                    }
                }
            }
            let bulk = if s.bulk.is_empty() { Vec::new() } else { s.bulk_row_holds(row) };
            let holds = || s.rows.get(row).map_or(&[][..], |h| h.as_slice()).iter().chain(&bulk);
            if first {
                first = false;
                let mine: Vec<&RowHold> = holds().filter(|h| h.owner == owner).collect();
                if mine.iter().any(|h| h.mode >= mode) {
                    // Held at least this strongly by this transaction already.
                    return Ok(true);
                }
                // Promoting a weaker lock: no tuple lock, or we'd deadlock with a waiter
                // holding it and waiting for us.
                skip_tuple_lock = !mine.is_empty();
            }
            let conflicting: Vec<u64> = holds()
                .filter(|h| h.owner != owner && h.mode.conflicts_with(mode))
                .map(|h| h.holder)
                .collect();
            if conflicting.is_empty() {
                Self::hold_xact(&mut s, holder, owner, proc, xid);
                // (A holder's lock stays where it is; a new one goes compact when it may.)
                let in_main = s.rows.get(row).is_some_and(|h| h.iter().any(|h| h.holder == holder));
                if !in_main && let Some(flag) = compact.as_deref_mut() {
                    let b = s.bulk.entry(owner).or_insert_with(|| BulkLocks { proc, segs: Vec::new() });
                    let g = b.seg(holder, xid);
                    let held = |t: Option<u8>| match t.map(untag) {
                        Some((h, modifies)) => row_tag(h.max(mode), modifies),
                        None => row_tag(mode, false),
                    };
                    if g.rows.upsert(row, held) {
                        *flag = true;
                        COMPACT_HOLDS.fetch_add(1, Ordering::Relaxed);
                        drop(s);
                        release_tuple(self, have_tuple_lock);
                        return Ok(true);
                    }
                }
                let holds = s.rows.entry(row.to_vec()).or_default();
                match holds.iter_mut().find(|h| h.holder == holder) {
                    Some(h) => h.mode = h.mode.max(mode),
                    None => holds.push(RowHold { holder, owner, proc, mode, modifies: false }),
                }
                drop(s);
                release_tuple(self, have_tuple_lock);
                return Ok(true);
            }
            drop(s);
            match w.policy {
                WaitPolicy::NoWait if !have_tuple_lock && !skip_tuple_lock => {}
                WaitPolicy::NoWait => {
                    release_tuple(self, have_tuple_lock);
                    return Err(Error::new(
                        code::LOCK_NOT_AVAILABLE,
                        format!("could not obtain lock on row in relation \"{}\"", what()),
                    ));
                }
                WaitPolicy::SkipLocked if have_tuple_lock || skip_tuple_lock => {
                    release_tuple(self, have_tuple_lock);
                    return Ok(false);
                }
                _ => {}
            }
            if !have_tuple_lock && !skip_tuple_lock {
                let got = match self.acquire(tuple(), owner, proc, mode.heavy(), w, &|| {
                    format!("row in relation \"{}\"", what())
                }) {
                    Ok(g) => g,
                    Err(e) if e.code == code::LOCK_NOT_AVAILABLE && w.policy == WaitPolicy::NoWait => {
                        return Err(Error::new(
                            code::LOCK_NOT_AVAILABLE,
                            format!("could not obtain lock on row in relation \"{}\"", what()),
                        ));
                    }
                    Err(e) => return Err(e),
                };
                if !got {
                    return Ok(false);
                }
                have_tuple_lock = true;
                continue;
            }
            // Wait for the conflicting (sub)transactions to end.
            for h in conflicting {
                let k = xact_key(h);
                let wait = w.with_policy(match w.policy {
                    WaitPolicy::Block => WaitPolicy::Block,
                    _ => WaitPolicy::NoWait,
                });
                match self.acquire(&k, owner, proc, LockMode::Share, &wait, &String::new) {
                    Ok(_) => self.release(&k, owner, LockMode::Share),
                    Err(e) if e.code == code::LOCK_NOT_AVAILABLE && w.policy != WaitPolicy::Block => {
                        release_tuple(self, have_tuple_lock);
                        if w.policy == WaitPolicy::SkipLocked {
                            return Ok(false);
                        }
                        return Err(Error::new(
                            code::LOCK_NOT_AVAILABLE,
                            format!("could not obtain lock on row in relation \"{}\"", what()),
                        ));
                    }
                    Err(e) => {
                        release_tuple(self, have_tuple_lock);
                        // XactLockTableWait's error context callback ("while updating
                        // tuple ..."): only this wait has it, not the tuple lock's.
                        return Err(e.inner_context(xact_ctx()));
                    }
                }
            }
        }
    }

    /// `lock_row` of a bulk statement's next rows, in their order, under one hold of the
    /// table: each row that `lock_row`'s compact path would take at once (no hold in the main
    /// table, compact sets of this transaction alone, its one segment `holder`'s with its
    /// transaction id) goes into that segment in `mode`, or is held at least that strongly
    /// there already. Stops at the first row that can't go that way (for `lock_row`, which
    /// may wait for it) and returns how many it took, each one's place in the set pushed to
    /// `placed` (`mark_rows_modified_compact`).
    pub(crate) fn lock_rows_compact<'k>(
        &self,
        rows: impl IntoIterator<Item = &'k [u8]>,
        holder: u64,
        owner: u64,
        proc: u64,
        mode: RowLockMode,
        placed: &mut Vec<Placed>,
    ) -> usize {
        let mut s = self.state.lock();
        if s.bulk.keys().any(|&o| o != owner) {
            return 0;
        }
        if let Some(pid) = pid_of(proc)
            && s.pids.get(&proc) != Some(&pid)
        {
            s.pids.insert(proc, pid);
        }
        let State { rows: main, bulk, .. } = &mut *s;
        let Some(b) = bulk.get_mut(&owner) else { return 0 };
        let [g] = &mut b.segs[..] else { return 0 };
        if g.holder != holder || g.xid == 0 {
            return 0;
        }
        let (mut n, mut new) = (0, 0u64);
        for row in rows {
            // (`get`, not `contains_key`: the one `lock_row` calls stays inline there.)
            if main.get(row).is_some() {
                break;
            }
            let mut prior = None;
            let Some(p) = g.rows.upsert_placed(row, |t| {
                prior = t;
                t.unwrap_or(row_tag(mode, false))
            }) else {
                break;
            };
            match prior.map(|t| untag(t).0) {
                None => new += 1,
                Some(m) if m >= mode => {}
                // (A weaker hold of ours: promoted by `lock_row`.)
                Some(_) => break,
            }
            placed.push(p);
            n += 1;
        }
        COMPACT_HOLDS.fetch_add(new, Ordering::Relaxed);
        n
    }

    /// `mark_row_modified` of rows `rows`, each held by `holder` of transaction `owner`, under
    /// one hold of the table.
    pub fn mark_rows_modified<'k>(&self, rows: impl IntoIterator<Item = &'k [u8]>, owner: u64, holder: u64) {
        let mut s = self.state.lock();
        for row in rows {
            Self::mark_modified(&mut s, row, owner, holder);
        }
    }

    /// `mark_rows_modified`, each row with its place in the compact set of `holder` when
    /// `lock_rows_compact` took it: its hold is then that set's, tagged there first.
    /// (The main table held nothing for such a row when it was taken, and nothing can be added
    /// there while this transaction holds it for an update or delete, which conflicts with
    /// every hold: `mark_modified`'s look into the main table finds nothing for it.) Rows
    /// marked one by one commute: the others go `mark_modified`'s way after them.
    pub(crate) fn mark_rows_modified_compact<'k>(&self, rows: impl IntoIterator<Item = (&'k [u8], Option<Placed>)>, owner: u64, holder: u64) {
        let mut s = self.state.lock();
        let modified = |t: u8| row_tag(untag(t).0, true);
        let mut g = s.bulk.get_mut(&owner).and_then(|b| b.segs.iter_mut().find(|g| g.holder == holder));
        let mut rest: Vec<&[u8]> = Vec::new();
        for (row, placed) in rows {
            let marked = match (placed, &mut g) {
                (Some(p), Some(g)) => g.rows.update_placed(p, row, modified),
                _ => false,
            };
            if !marked {
                rest.push(row);
            }
        }
        for row in rest {
            Self::mark_modified(&mut s, row, owner, holder);
        }
    }

    /// GetLockConflicts: the transactions (owners) of other backends than `proc` holding
    /// heavyweight lock `key` in a mode conflicting with `mode`.
    pub fn conflicting_owners(&self, key: &[u8], mode: LockMode, proc: u64) -> Vec<u64> {
        let mut s = self.state.lock();
        self.move_fast(&mut s, Some(key));
        let mut out = Vec::new();
        if let Some(e) = s.locks.get(key) {
            for h in &e.holds {
                if h.proc != proc && h.owner >> 63 == 0 && mode.conflicts_with(h.mode) && !out.contains(&h.owner) {
                    out.push(h.owner);
                }
            }
        }
        out
    }

    /// Record what transaction `owner` (holding unique key lock `key`) put in the index.
    pub fn set_key_holder(&self, key: &[u8], owner: u64, kh: KeyHolder) {
        let mut s = self.state.lock();
        if let Some(e) = s.locks.get_mut(key)
            && e.holds.iter().any(|h| h.owner == owner)
        {
            e.key_holder = Some((owner, kh));
        }
    }

    /// Exclusion constraint `con`'s entry for row `row` is in progress: lock `key`, just
    /// taken by `owner`, stands for it until its writer `kh` ends.
    pub fn add_excl_entry(&self, con: u32, key: &[u8], row: &[u8], owner: u64, kh: KeyHolder) {
        self.state.lock().add_excl_entry(con, key, row, owner, kh);
    }

    /// `add_excl_entry` if no other transaction made one after the first `seen` entries of all; else those (ended ones
    /// too, while somebody watches) and how many there are now. So of two writers of equal keys one enters and the other
    /// knows of it, as under the lock of a btree's leaf page.
    #[allow(clippy::type_complexity)]
    pub fn add_excl_entry_after(&self, con: u32, key: &[u8], row: &[u8], owner: u64, kh: KeyHolder, seen: u64) -> Option<(u64, Vec<(Vec<u8>, KeyHolder)>)> {
        let mut s = self.state.lock();
        let others = s.excl.get(&con).into_iter().flatten().filter(|(o, _)| **o != owner);
        // (Each list is in the order its entries were made.)
        let new: Vec<_> = others.flat_map(|(_, l)| l.entries.iter().rev().take_while(|e| e.3 > seen)).map(|(_, row, kh, _)| (row.clone(), kh.clone())).collect();
        if !new.is_empty() {
            return Some((s.excl_made, new));
        }
        s.add_excl_entry(con, key, row, owner, kh);
        None
    }

    /// `excl_entries`, and entries made after those stay in the lists when they end, until `unwatch_excl` with the same
    /// number: one step, else the lists were never cleaned, everybody who reads them being such a one.
    pub fn watch_excl(&self, con: u32, me: u64) -> (u64, Vec<(Vec<u8>, KeyHolder)>) {
        let mut s = self.state.lock();
        let (seen, entries) = s.excl_entries(con, me);
        s.excl_watched.entry(con).or_default().push(seen);
        (seen, entries)
    }

    pub fn unwatch_excl(&self, con: u32, seen: u64) {
        let mut s = self.state.lock();
        if let Some(w) = s.excl_watched.get_mut(&con) {
            if let Some(i) = w.iter().position(|x| *x == seen) {
                w.swap_remove(i);
            }
            if w.is_empty() {
                s.excl_watched.remove(&con);
            }
        }
    }

    /// A speculative insertion's entry `key` of exclusion constraint `con` is complete: it
    /// stands for its (sub)transaction from now on.
    pub fn settle_excl_entry(&self, con: u32, key: &[u8]) {
        let mut s = self.state.lock();
        let owners: Vec<u64> = s.locks.get(key).map(|e| e.holds.iter().map(|h| h.owner).collect()).unwrap_or_default();
        if let Some(by) = s.excl.get_mut(&con) {
            for o in owners {
                let Some(list) = by.get_mut(&o) else { continue };
                // (The entry just added is the last one, or near it.)
                if list.speculative.remove(key)
                    && let Some((_, _, kh, _)) = list.entries.iter_mut().rev().find(|(k, _, kh, _)| k == key && kh.token.is_some())
                {
                    kh.token = None;
                }
            }
        }
    }

    /// The entries in progress of exclusion constraint `con` that transactions other than `me`
    /// are writing: (row key, writer). (A prepared one's too, for the session that prepared it as for any;
    /// ended writers' entries go.) In the order they were made,
    /// as an index scan meets them: of two that conflict with a new row its writer waits for the
    /// first. (By backend, it waited for the later one, whose session could be waiting for it.)
    /// With them, how many entries were made so far (`add_excl_entry_after`).
    pub fn excl_entries(&self, con: u32, me: u64) -> (u64, Vec<(Vec<u8>, KeyHolder)>) {
        self.state.lock().excl_entries(con, me)
    }

    /// The in-progress entry another backend than `proc` holds unique key lock `key` for:
    /// what it recorded, or (when it recorded nothing) its top-level transaction.
    pub fn key_holder(&self, key: &[u8], proc: u64) -> Option<KeyHolder> {
        let s = self.state.lock();
        let Some(e) = s.locks.get(key) else {
            // A compact one: its (sub)transaction's in-progress entry.
            return s.bulk.values().filter(|b| b.proc != proc).find_map(|b| {
                b.segs.iter().find_map(|g| {
                    let row_key = g.ukeys.payload(key)?;
                    Some(KeyHolder {
                        holder: g.holder,
                        xid: g.xid,
                        token: None,
                        row: None,
                        stored: None,
                        row_key: compact_row_key(key, row_key),
                    })
                })
            });
        };
        let h = e.holds.iter().find(|h| h.proc != proc)?;
        match &e.key_holder {
            Some((owner, kh)) if e.holds.iter().any(|h| h.owner == *owner && h.proc != proc) => {
                Some(kh.clone())
            }
            _ => Some(KeyHolder { holder: h.owner, xid: 0, token: None, row: None, stored: None, row_key: None }),
        }
    }

    /// Row `row`'s lock by transaction `owner` is now an update's or a delete's (the
    /// tuple's xmax is no longer lock-only): other writers' checks of its unique keys wait
    /// for it to end. (Its hold of `holder`'s, else any of the transaction's.)
    pub fn mark_row_modified(&self, row: &[u8], owner: u64, holder: u64) {
        Self::mark_modified(&mut self.state.lock(), row, owner, holder);
    }

    #[inline(always)]
    fn mark_modified(s: &mut State, row: &[u8], owner: u64, holder: u64) {
        let State { rows, bulk, .. } = s;
        let modified = |t: u8| row_tag(untag(t).0, true);
        let mut main = rows.get_mut(row);
        // The hold of `holder`'s: in the main table, else in its compact set.
        if let Some(h) = main
            .as_deref_mut()
            .and_then(|holds| holds.iter_mut().find(|h| h.owner == owner && h.holder == holder))
        {
            h.modifies = true;
            return;
        }
        let segs = match bulk.get_mut(&owner) {
            Some(b) => &mut b.segs[..],
            None => &mut [],
        };
        if let Some(g) = segs.iter_mut().find(|g| g.holder == holder)
            && g.rows.update(row, modified)
        {
            return;
        }
        // Else any of the transaction's.
        if let Some(h) = main.and_then(|holds| holds.iter_mut().find(|h| h.owner == owner)) {
            h.modifies = true;
            return;
        }
        for g in segs.iter_mut().filter(|g| g.holder != holder) {
            if g.rows.update(row, modified) {
                return;
            }
        }
    }

    /// Every hold of row `row`: the main table's, then the compact sets'.
    fn all_row_holds(s: &State, row: &[u8]) -> Vec<RowHold> {
        let mut out: Vec<RowHold> = s.rows.get(row).cloned().unwrap_or_default();
        if !s.bulk.is_empty() {
            out.extend(s.bulk_row_holds(row));
        }
        out
    }

    /// The (sub)transactions (lock ids) of other transactions than `owner` holding row
    /// `row` in a mode conflicting with `mode`.
    pub fn row_conflicts(&self, row: &[u8], owner: u64, mode: RowLockMode) -> Vec<u64> {
        let s = self.state.lock();
        Self::all_row_holds(&s, row)
            .iter()
            .filter(|h| h.owner != owner && h.mode.conflicts_with(mode))
            .map(|h| h.holder)
            .collect()
    }

    /// The (sub)transaction of another backend than `proc` updating or deleting row `row`
    /// (HeapTupleSatisfiesDirty's in-progress xmax), if any.
    pub fn row_modifier(&self, row: &[u8], proc: u64) -> Option<u64> {
        let s = self.state.lock();
        if s.bulk.is_empty() {
            return s.rows.get(row)?.iter().find(|h| h.modifies && h.proc != proc).map(|h| h.holder);
        }
        Self::all_row_holds(&s, row)
            .iter()
            .find(|h| h.modifies && h.proc != proc)
            .map(|h| h.holder)
    }

    /// The row locks on `row` other transactions than `owner` hold: (mode, pid).
    pub fn row_holders(&self, row: &[u8], owner: u64) -> Vec<(RowLockMode, Option<i32>)> {
        let s = self.state.lock();
        Self::all_row_holds(&s, row)
            .iter()
            .filter(|h| h.owner != owner)
            .map(|h| (h.mode, pid_of(h.proc)))
            .collect()
    }

    /// The strongest row lock `owner` holds on `row`.
    pub fn row_held(&self, row: &[u8], owner: u64) -> Option<RowLockMode> {
        let s = self.state.lock();
        Self::all_row_holds(&s, row)
            .iter()
            .filter(|h| h.owner == owner)
            .map(|h| h.mode)
            .max()
    }

    /// pg_blocking_pids: the backends whose holds of the lock backend `pid` waits for
    /// conflict with its request, and those ahead of it in the queue wanting a conflicting
    /// mode.
    pub fn blocking_pids(&self, pid: i32) -> Vec<i32> {
        let s = self.state.lock();
        let mut out = Vec::new();
        for (proc, w) in &s.waiters {
            if s.pids.get(proc) != Some(&pid) || w.status != Status::Waiting {
                continue;
            }
            let Some(e) = s.locks.get(&w.key) else { continue };
            for h in &e.holds {
                if h.proc != *proc
                    && w.mode.conflicts_with(h.mode)
                    && let Some(p) = s
                        .pids
                        .get(&h.proc)
                        .copied()
                        .or_else(|| pid_of(h.proc))
                        .or_else(|| s.prepared.contains(&h.proc).then_some(0))
                    && !out.contains(&p)
                {
                    out.push(p);
                }
            }
            for q in &e.queue {
                if q == proc {
                    break;
                }
                if let Some(other) = s.waiters.get(q)
                    && w.mode.conflicts_with(other.mode)
                    && let Some(p) = s.pids.get(q).copied().or_else(|| pid_of(*q))
                    && !out.contains(&p)
                {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Every heavyweight lock held or awaited (pg_locks).
    pub fn snapshot(&self) -> Vec<LockInfo> {
        let mut s = self.state.lock();
        self.move_fast(&mut s, None);
        let mut out = Vec::new();
        for (k, e) in &s.locks {
            let tag = tag_of(k, e.xid);
            let first = out.len();
            for h in &e.holds {
                if out.iter().any(|i: &LockInfo| {
                    i.tag == tag && i.owner == h.owner && i.mode == h.mode && i.granted
                }) {
                    continue;
                }
                out.push(LockInfo {
                    tag: tag.clone(),
                    pid: s.pids.get(&h.proc).copied().or_else(|| pid_of(h.proc)),
                    owner: h.owner,
                    mode: h.mode,
                    granted: true,
                    fastpath: h.fastpath,
                    wait_start: None,
                });
            }
            // (pg_lock_status: one holder's modes of a lock in lockdefs.h order, whatever the
            // order they were taken in; holders in their first hold's order.)
            let held = &mut out[first..];
            let rank: Vec<u64> = held.iter().map(|i| i.owner).collect();
            held.sort_by_key(|i| (rank.iter().position(|o| *o == i.owner), i.mode));
            for p in &e.queue {
                if let Some(w) = s.waiters.get(p) {
                    out.push(LockInfo {
                        tag: tag.clone(),
                        pid: s.pids.get(p).copied().or_else(|| pid_of(*p)),
                        owner: w.owner,
                        mode: w.mode,
                        granted: false,
                        fastpath: false,
                        wait_start: Some(w.since),
                    });
                }
            }
        }
        out
    }

    /// The keys `owner` holds, with the modes (pg_locks).
    pub fn held_by(&self, owner: u64) -> Vec<(Vec<u8>, LockMode)> {
        let mut s = self.state.lock();
        self.move_fast(&mut s, None);
        let mut v = Vec::new();
        for (k, e) in &s.locks {
            for h in e.holds.iter().filter(|h| h.owner == owner) {
                v.push((k.clone(), h.mode));
            }
        }
        v
    }

    /// PostPrepare_Locks: what transaction `owner` holds (heavyweight locks, row locks, its
    /// transaction locks) now belongs to its prepared transaction's dummy backend `proc`,
    /// which has no pid: its holds conflict with every session, the one that prepared it
    /// too, and pg_blocking_pids reports it as 0.
    pub fn transfer(&self, owner: u64, proc: u64) {
        let mut s = self.state.lock();
        self.move_fast(&mut s, None);
        s.prepared.insert(proc);
        for e in s.locks.values_mut() {
            for h in e.holds.iter_mut().filter(|h| h.owner == owner) {
                h.proc = proc;
                h.fastpath = false;
            }
        }
        for holds in s.rows.values_mut() {
            for h in holds.iter_mut().filter(|h| h.owner == owner) {
                h.proc = proc;
            }
        }
        if let Some(b) = s.bulk.get_mut(&owner) {
            b.proc = proc;
        }
        for slot in self.fast.slots.read().values() {
            slot.holds.lock().moved.remove(&owner);
        }
    }

    /// A prepared transaction's dummy backend is gone (COMMIT / ROLLBACK PREPARED).
    pub fn forget_prepared(&self, proc: u64) {
        self.state.lock().prepared.remove(&proc);
    }

    /// AtPrepare_Locks' check: a lock `owner` holds that `peer` (its session's own owner)
    /// holds too.
    pub fn held_by_both(&self, owner: u64, peer: u64) -> bool {
        let mut s = self.state.lock();
        self.move_fast(&mut s, None);
        s.locks.values().any(|e| {
            e.holds.iter().any(|h| h.owner == owner) && e.holds.iter().any(|h| h.owner == peer)
        })
    }

    /// The row locks on `row` (pgrowlocks), in the order they were taken: (mode, whether an
    /// update's or delete's, the holder's transaction id, its backend's pid).
    pub fn row_lockers(&self, row: &[u8]) -> Vec<(RowLockMode, bool, u64, Option<i32>)> {
        let s = self.state.lock();
        Self::all_row_holds(&s, row)
            .iter()
            .map(|h| {
                let xid = s.locks.get(&xact_key(h.holder)).map_or(0, |e| e.xid);
                let pid = s.pids.get(&h.proc).copied().or_else(|| pid_of(h.proc));
                (h.mode, h.modifies, xid, pid)
            })
            .collect()
    }

    /// The row locks `owner` holds: (row, strongest mode, whether an update's or delete's).
    pub fn rows_of(&self, owner: u64) -> Vec<(Vec<u8>, RowLockMode, bool)> {
        let s = self.state.lock();
        let mut out = Vec::new();
        for (row, holds) in &s.rows {
            let mine = holds.iter().filter(|h| h.owner == owner);
            let mut best: Option<(RowLockMode, bool)> = None;
            for h in mine {
                let b = best.get_or_insert((h.mode, h.modifies));
                b.0 = b.0.max(h.mode);
                b.1 |= h.modifies;
            }
            if let Some((m, modifies)) = best {
                out.push((row.clone(), m, modifies));
            }
        }
        out
    }

    /// The unique key locks `owner` recorded an in-progress index entry for: (key, the
    /// entry's transaction id).
    pub fn key_holders_of(&self, owner: u64) -> Vec<(Vec<u8>, u64)> {
        let s = self.state.lock();
        s.locks
            .iter()
            .filter_map(|(k, e)| match &e.key_holder {
                Some((o, kh)) if *o == owner => Some((k.clone(), kh.xid)),
                _ => None,
            })
            .collect()
    }

    /// A recovered prepared transaction's row lock (lock_row's grant, without waiting: at
    /// recovery nothing else holds any).
    pub fn restore_row(&self, row: &[u8], owner: u64, proc: u64, mode: RowLockMode, modifies: bool) {
        let mut s = self.state.lock();
        s.rows.entry(row.to_vec()).or_default().push(RowHold {
            holder: owner,
            owner,
            proc,
            mode,
            modifies,
        });
    }

    /// Whether anyone holds a lock (for idle detection and tests).
    pub fn held_count(&self) -> usize {
        let s = self.state.lock();
        let fast: usize = self.fast.slots.read().values().map(|f| f.holds.lock().holds.len()).sum();
        fast + s.locks.len() + s.rows.len() + s.bulk.values().map(BulkLocks::len).sum::<usize>()
    }

    /// Take unique key lock `key` (Exclusive) for (sub)transaction `holder` (transaction id
    /// `xid`) of transaction `owner` into its compact set, standing for its in-progress index
    /// entry. Only while nobody else holds or wants the key: else not taken, for the caller to
    /// take it the usual way (`acquire`, which first moves another's compact hold, or
    /// `holder`'s own, into the main table). Some(true): taken now; Some(false): not taken,
    /// `holder`'s compact set holds it (one probe of that set for both); None: not taken.
    /// `row_key`: the entry's heap tuple (named by the CONTEXT of a wait for it).
    /// `xact_held`: the holder's transaction lock is in the main table already (`hold_xact`). Err: nothing done, as its set would grow
    /// by so many bytes, for which nobody has asked yet (`may_grow`).
    #[allow(clippy::too_many_arguments)]
    pub fn hold_compact_unique_key(
        &self,
        key: &[u8],
        owner: u64,
        proc: u64,
        holder: u64,
        xid: u64,
        row_key: Option<&[u8]>,
        xact_held: bool,
        may_grow: bool,
    ) -> std::result::Result<Option<bool>, usize> {
        let mut s = self.state.lock();
        if s.locks.contains_key(key)
            || s.bulk.iter().any(|(o, b)| b.segs.iter().any(|g| (*o != owner || g.holder != holder) && g.ukeys.get(key).is_some()))
        {
            return Ok(None);
        }
        if !xact_held {
            Self::hold_xact(&mut s, holder, owner, proc, xid);
        }
        let b = s.bulk.entry(owner).or_insert_with(|| BulkLocks { proc, segs: Vec::new() });
        let keys = &mut b.seg(holder, xid).ukeys;
        if !may_grow && let n @ 1.. = keys.grows_by(1) {
            return Err(n);
        }
        let new = keys.insert_new_with(key, 0, compact_row_payload(key, row_key));
        if new == Some(true) {
            COMPACT_HOLDS.fetch_add(1, Ordering::Relaxed);
        }
        Ok(new)
    }

    /// Unique key `key`, whose lock `owner` took the usual way, stands from now on for (sub)transaction `holder`'s in-progress index
    /// entry, its speculative insertion being over: it moves into the compact set (`hold_compact_unique_key`, whose arguments these
    /// are). Ok(false): it stays where it is, as somebody waits for it, or it was taken more than once. Asked and done under one hold
    /// of the mutex, so nobody who comes for the key misses it.
    #[allow(clippy::too_many_arguments)]
    pub fn settle_compact_unique_key(
        &self,
        key: &[u8],
        owner: u64,
        proc: u64,
        holder: u64,
        xid: u64,
        row_key: Option<&[u8]>,
        may_grow: bool,
    ) -> std::result::Result<bool, usize> {
        let mut s = self.state.lock();
        let alone = s.locks.get(key).is_some_and(|e| {
            let once = |h: &Hold| h.owner == owner && h.proc == proc && h.mode == LockMode::Exclusive && h.count == 1 && !h.fastpath;
            e.queue.is_empty() && matches!(&e.holds[..], [h] if once(h))
        });
        if !alone {
            return Ok(false);
        }
        let b = s.bulk.entry(owner).or_insert_with(|| BulkLocks { proc, segs: Vec::new() });
        let keys = &mut b.seg(holder, xid).ukeys;
        if !may_grow && let n @ 1.. = keys.grows_by(1) {
            return Err(n);
        }
        if keys.insert_new_with(key, 0, compact_row_payload(key, row_key)).is_none() {
            return Ok(false);
        }
        COMPACT_HOLDS.fetch_add(1, Ordering::Relaxed);
        Self::hold_xact(&mut s, holder, owner, proc, xid);
        s.locks.remove(key);
        Ok(true)
    }

    /// The bytes transaction `owner`'s compact row locks take at once with one of the next `rows` (`KeySet::grows_by`).
    pub fn compact_rows_grow_by(&self, owner: u64, rows: usize) -> usize {
        self.state.lock().bulk.get(&owner).map_or(0, |b| b.segs.iter().map(|g| g.rows.grows_by(rows)).max().unwrap_or(0))
    }

    /// Move all of `owner`'s compact locks into the main tables (PREPARE TRANSACTION: they
    /// are recorded, moved to its dummy backend and restored as any): the unique keys it
    /// holds there now, and the rows.
    pub fn expand_compact(&self, owner: u64) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let mut s = self.state.lock();
        let Some(b) = s.bulk.remove(&owner) else {
            return (Vec::new(), Vec::new());
        };
        let (mut keys, mut rows) = (Vec::new(), Vec::new());
        for g in b.segs {
            for (row, t) in g.rows.iter() {
                let (mode, modifies) = untag(t);
                let holds = s.rows.entry(row.to_vec()).or_default();
                match holds.iter_mut().find(|h| h.holder == g.holder) {
                    Some(h) => {
                        h.mode = h.mode.max(mode);
                        h.modifies |= modifies;
                    }
                    None => holds.push(RowHold { holder: g.holder, owner, proc: b.proc, mode, modifies }),
                }
                rows.push(row.to_vec());
            }
            for (k, _, row_key) in g.ukeys.entries() {
                let e = s.locks.entry(k.to_vec()).or_default();
                e.holds.push(Hold::new(owner, b.proc, LockMode::Exclusive, false));
                let row_key = compact_row_key(k, row_key);
                e.key_holder = Some((owner, KeyHolder { holder: g.holder, xid: g.xid, token: None, row: None, stored: None, row_key }));
                keys.push(k.to_vec());
            }
            keys.extend(g.moved);
        }
        (keys, rows)
    }

    /// The DETAIL of a deadlock error for this cycle (DeadLockReport).
    fn report(&self, s: &State, cycle: &[(u64, Vec<u8>, LockMode)]) -> Error {
        let pid = |p: u64| s.pids.get(&p).copied().or_else(|| pid_of(p)).unwrap_or(0);
        let mut detail = String::new();
        for (i, (p, key, mode)) in cycle.iter().enumerate() {
            let next = cycle.get(i + 1).unwrap_or(&cycle[0]).0;
            let xid = s.locks.get(key).map_or(0, |e| e.xid);
            let db = match tag_of(key, xid) {
                Tag::Relation { db, .. } | Tag::Tuple { db, .. } | Tag::Object { db, .. } => db,
                _ => 0,
            };
            if i > 0 {
                detail.push('\n');
            }
            detail.push_str(&format!(
                "Process {} waits for {} on {}; blocked by process {}.",
                pid(*p),
                mode.name(),
                describe(&tag_of(key, xid), db),
                pid(next)
            ));
        }
        Error::new(code::DEADLOCK_DETECTED, "deadlock detected")
            .detail(detail)
            .hint("See server log for query details.")
    }

    /// DeadLockCheck for waiting backend `proc`: a hard deadlock is reported (and `proc`
    /// left for the caller to remove from its queue); a soft one is resolved by reordering
    /// wait queues, granting what that allows.
    fn deadlock_check(&self, s: &mut State, proc: u64) -> Deadlock {
        let mut d = Dl {
            s,
            visited: Vec::new(),
            details: Vec::new(),
            wait_orders: Vec::new(),
            cur: Vec::new(),
        };
        if d.check_recurse(proc) {
            d.wait_orders.clear();
            let mut soft = Vec::new();
            d.find_cycle(proc, &mut soft);
            let cycle: Vec<(u64, Vec<u8>, LockMode)> = d.details.iter().flatten().cloned().collect();
            return Deadlock::Hard(cycle);
        }
        let orders = std::mem::take(&mut d.wait_orders);
        if orders.is_empty() {
            return Deadlock::None;
        }
        for (key, procs) in orders {
            if let Some(e) = s.locks.get_mut(&key) {
                e.queue = procs;
            }
            Self::wakeup(s, &key);
        }
        Deadlock::Soft
    }
}

/// `SharedLocks::deadlock`: a cycle of waits from backend `proc` back to it through the locks of
/// `managers`, one for each open database, always in the same order. It waits no more then: the
/// others in the circle find none.
pub(super) fn deadlock_across(managers: &[&LockManager], proc: u64) -> Option<Error> {
    // (A transaction of no session, the engine's own, waits in its own database only.)
    if proc >> 62 == 0 {
        return None;
    }
    let mut states: Vec<_> = managers.iter().map(|m| m.state.lock()).collect();
    // (A session is one backend in all of them; an owner without one, a prepared transaction, is
    // its own database's.)
    let node = |at: usize, p: u64| if p >> 62 == 0 { (at, p) } else { (usize::MAX, p) };
    let mut path: Vec<(usize, u64)> = Vec::new();
    let mut seen = HashSet::new();
    fn go(states: &[parking_lot::MutexGuard<'_, State>], node: &dyn Fn(usize, u64) -> (usize, u64), n: (usize, u64), to: u64, seen: &mut HashSet<(usize, u64)>, path: &mut Vec<(usize, u64)>) -> bool {
        if !seen.insert(n) {
            return false;
        }
        for (at, s) in states.iter().enumerate().filter(|(at, _)| n.0 == usize::MAX || n.0 == *at) {
            let Some(w) = s.waiters.get(&n.1).filter(|w| w.status == Status::Waiting) else { continue };
            let Some(e) = s.locks.get(&w.key) else { continue };
            path.push((at, n.1));
            let ahead = e.queue.iter().take_while(|q| **q != n.1).filter(|q| s.waiters.get(q).is_some_and(|o| w.mode.conflicts_with(o.mode)));
            let holders = e.holds.iter().filter(|h| h.proc != n.1 && w.mode.conflicts_with(h.mode)).map(|h| &h.proc);
            for p in holders.chain(ahead) {
                if *p == to || go(states, node, node(at, *p), to, seen, path) {
                    return true;
                }
            }
            path.pop();
        }
        false
    }
    if !go(&states, &node, node(0, proc), proc, &mut seen, &mut path) {
        return None;
    }
    let mut detail = Vec::new();
    for (i, (at, p)) in path.iter().enumerate() {
        let s = &states[*at];
        let w = &s.waiters[p];
        let pid = |p: u64| s.pids.get(&p).copied().or_else(|| pid_of(p)).unwrap_or(0);
        let tag = tag_of(&w.key, s.locks.get(&w.key).map_or(0, |e| e.xid));
        let db = match tag {
            Tag::Relation { db, .. } | Tag::Tuple { db, .. } | Tag::Object { db, .. } => db,
            _ => 0,
        };
        let next = path.get(i + 1).unwrap_or(&path[0]).1;
        detail.push(format!("Process {} waits for {} on {}; blocked by process {}.", pid(*p), w.mode.name(), describe(&tag, db), pid(next)));
    }
    let at = path[0].0;
    managers[at].remove_waiter(&mut states[at], proc);
    Some(Error::new(code::DEADLOCK_DETECTED, "deadlock detected").detail(detail.join("\n")).hint("See server log for query details."))
}

/// A waits-for edge of a soft cycle: `waiter` is queued behind `blocker` on `lock`.
#[derive(Clone, Debug)]
struct Edge {
    waiter: u64,
    blocker: u64,
    lock: Vec<u8>,
}

/// deadlock.c's search state.
struct Dl<'s> {
    s: &'s mut State,
    visited: Vec<u64>,
    details: Vec<Option<(u64, Vec<u8>, LockMode)>>,
    /// Wait queues reordered (by ExpandConstraints): (lock, its queue).
    wait_orders: Vec<(Vec<u8>, Vec<u64>)>,
    cur: Vec<Edge>,
}

enum Config {
    Hard,
    Edges(Vec<Edge>),
}

impl Dl<'_> {
    /// DeadLockCheckRecurse: true if no deadlock-free ordering exists.
    fn check_recurse(&mut self, proc: u64) -> bool {
        let edges = match self.test_configuration(proc) {
            Config::Hard => return true,
            Config::Edges(e) if e.is_empty() => return false,
            Config::Edges(e) => e,
        };
        if self.cur.len() >= 64 {
            return true;
        }
        for e in edges {
            self.cur.push(e);
            if !self.check_recurse(proc) {
                return false;
            }
            self.cur.pop();
        }
        true
    }

    fn test_configuration(&mut self, start: u64) -> Config {
        let cur = self.cur.clone();
        if !self.expand_constraints(&cur) {
            return Config::Hard;
        }
        let mut found = Vec::new();
        let mut soft = Vec::new();
        for c in &cur {
            for p in [c.waiter, c.blocker] {
                if self.find_cycle(p, &mut soft) {
                    if soft.is_empty() {
                        return Config::Hard;
                    }
                    found = soft.clone();
                }
            }
        }
        if self.find_cycle(start, &mut soft) {
            if soft.is_empty() {
                return Config::Hard;
            }
            found = soft.clone();
        }
        Config::Edges(found)
    }

    fn find_cycle(&mut self, proc: u64, soft: &mut Vec<Edge>) -> bool {
        self.visited.clear();
        self.details.clear();
        soft.clear();
        self.find_cycle_recurse(proc, 0, soft)
    }

    fn find_cycle_recurse(&mut self, proc: u64, depth: usize, soft: &mut Vec<Edge>) -> bool {
        if let Some(i) = self.visited.iter().position(|p| *p == proc) {
            if i == 0 {
                self.details.clear();
                self.details.resize(depth, None);
                return true;
            }
            return false;
        }
        self.visited.push(proc);
        if self
            .s
            .waiters
            .get(&proc)
            .is_some_and(|w| w.status == Status::Waiting)
        {
            return self.find_cycle_member(proc, depth, soft);
        }
        false
    }

    fn find_cycle_member(&mut self, proc: u64, depth: usize, soft: &mut Vec<Edge>) -> bool {
        let (key, mode) = {
            let w = &self.s.waiters[&proc];
            (w.key.clone(), w.mode)
        };
        let Some(e) = self.s.locks.get(&key) else { return false };
        let conflict = mode.conflicts();
        // Hard edges: holders of a conflicting mode.
        let holders: Vec<u64> = e
            .holder_procs()
            .into_iter()
            .filter(|p| *p != proc && e.held_mask(*p) & conflict != 0)
            .collect();
        let real_queue = e.queue.clone();
        for p in holders {
            if self.find_cycle_recurse(p, depth + 1, soft) {
                self.details[depth] = Some((proc, key.clone(), mode));
                return true;
            }
        }
        // Soft edges: waiters ahead of us wanting a conflicting mode.
        let queue = match self.wait_orders.iter().find(|(k, _)| *k == key) {
            Some((_, q)) => q.clone(),
            None => real_queue,
        };
        for p in queue {
            if p == proc {
                break;
            }
            let Some(m) = self.s.waiters.get(&p).map(|w| w.mode) else { continue };
            if m.bit() & conflict != 0 && self.find_cycle_recurse(p, depth + 1, soft) {
                self.details[depth] = Some((proc, key.clone(), mode));
                soft.push(Edge { waiter: proc, blocker: p, lock: key.clone() });
                return true;
            }
        }
        false
    }

    /// ExpandConstraints: the wait queue orders the constraints call for.
    fn expand_constraints(&mut self, constraints: &[Edge]) -> bool {
        self.wait_orders.clear();
        for i in (0..constraints.len()).rev() {
            let lock = &constraints[i].lock;
            if self.wait_orders.iter().any(|(k, _)| k == lock) {
                continue;
            }
            match self.topo_sort(lock, &constraints[..=i]) {
                Some(order) => self.wait_orders.push((lock.clone(), order)),
                None => return false,
            }
        }
        true
    }

    /// TopoSort: an order of `lock`'s queue putting each constraint's waiter before its
    /// blocker, otherwise keeping the queue's order as far as possible.
    fn topo_sort(&self, lock: &[u8], constraints: &[Edge]) -> Option<Vec<u64>> {
        let queue = self.s.locks.get(lock).map(|e| e.queue.clone()).unwrap_or_default();
        let n = queue.len();
        let mut topo: Vec<Option<u64>> = queue.iter().copied().map(Some).collect();
        let mut before = vec![0i32; n];
        let mut after = vec![0usize; n];
        let mut pred = vec![0usize; constraints.len()];
        let mut link = vec![0usize; constraints.len()];
        for (i, c) in constraints.iter().enumerate() {
            if c.lock != lock {
                continue;
            }
            let Some(jj) = queue.iter().rposition(|p| *p == c.waiter) else { continue };
            let Some(kk) = queue.iter().rposition(|p| *p == c.blocker) else { continue };
            before[jj] += 1;
            pred[i] = jj;
            link[i] = after[kk];
            after[kk] = i + 1;
        }
        let mut ordering = vec![0u64; n];
        let mut last = n as isize - 1;
        let mut i = n as isize - 1;
        while i >= 0 {
            while topo[last as usize].is_none() {
                last -= 1;
            }
            let mut j = last;
            while j >= 0 && !(topo[j as usize].is_some() && before[j as usize] == 0) {
                j -= 1;
            }
            if j < 0 {
                return None;
            }
            let j = j as usize;
            ordering[i as usize] = topo[j].take().unwrap();
            i -= 1;
            let mut k = after[j];
            while k > 0 {
                before[pred[k - 1]] -= 1;
                k = link[k - 1];
            }
        }
        Some(ordering)
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    /// Transaction `owner` enters row `owner`; `seen`: only if nobody did since.
    fn enter(l: &LockManager, owner: u64, seen: Option<u64>) -> Option<usize> {
        let row = owner.to_be_bytes();
        let key = excl_entry_key(1, &row);
        let none = AtomicBool::new(false);
        l.acquire(&key, owner, owner, LockMode::Exclusive, &Waits::new(WaitPolicy::NoWait, &none), &String::new).unwrap();
        let kh = KeyHolder { holder: owner, xid: owner, token: None, row: None, stored: None, row_key: None };
        match seen {
            Some(seen) => l.add_excl_entry_after(1, &key, &row, owner, kh, seen).map(|(_, new)| new.len()),
            None => {
                l.add_excl_entry(1, &key, &row, owner, kh);
                None
            }
        }
    }

    fn end(l: &LockManager, owner: u64) {
        l.release_all(owner, [excl_entry_key(1, &owner.to_be_bytes())]);
    }

    fn kept(l: &LockManager) -> usize {
        l.state.lock().excl.values().flatten().map(|(_, o)| o.entries.len()).sum()
    }

    /// An entry made since a writer read the lists is known to it although it ended; what ended before goes, whoever
    /// watches. (Kept while anybody watched, none ever went: every writer does, and each read all of them.)
    #[test]
    fn ended_entries_stay_only_for_those_who_have_not_seen_them() {
        let l = LockManager::default();
        let (seen, others) = l.watch_excl(1, 1);
        assert!(others.is_empty());
        enter(&l, 2, None);
        end(&l, 2);
        assert_eq!(enter(&l, 1, Some(seen)), Some(1));
        l.unwatch_excl(1, seen);
        let (seen, others) = l.watch_excl(1, 1);
        assert_eq!((others.len(), kept(&l)), (0, 0));
        assert_eq!(enter(&l, 1, Some(seen)), None);
        l.unwatch_excl(1, seen);
        end(&l, 1);
        for owner in 10..1000 {
            let (seen, _) = l.watch_excl(1, owner);
            assert_eq!(enter(&l, owner, Some(seen)), None);
            l.unwatch_excl(1, seen);
            end(&l, owner);
            assert!(kept(&l) <= 1, "{owner}: {}", kept(&l));
        }
        // (Two who watch: what came after the earlier one is kept, and goes with it.)
        let (a, _) = l.watch_excl(1, 1);
        for owner in 2000..2010 {
            enter(&l, owner, None);
            end(&l, owner);
        }
        let (b, _) = l.watch_excl(1, 3);
        assert_eq!((kept(&l), b - a), (10, 10));
        l.unwatch_excl(1, a);
        l.excl_entries(1, 3);
        assert_eq!(kept(&l), 0);
        l.unwatch_excl(1, b);
        assert!(l.state.lock().excl_watched.is_empty());
    }
}
