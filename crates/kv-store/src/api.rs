//! The types mysql-engine speaks to the store with.

use bytes::Bytes;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// A commit's place in its database's history: the log position of its frame.
pub type Version = tenant_log::Lsn;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 1205. The statement is to be rolled back ([`crate::Tx::rollback_to`]), the transaction lives.
    #[error("Lock wait timeout exceeded; try restarting transaction")]
    LockWaitTimeout,
    /// 1213: the transaction was rolled back already and its locks are gone. If what it saw could not
    /// be stored, [`Error::Gone`] comes instead.
    #[error("Deadlock found when trying to get lock; try restarting transaction")]
    Deadlock,
    /// 3572: `NOWAIT` met a lock.
    #[error("Statement aborted because lock(s) could not be acquired immediately and NOWAIT is set.")]
    NoWait,
    /// 1206. The statement is to be rolled back.
    #[error("The total number of locks exceeds the lock table size")]
    TooManyLocks,
    /// The open transactions of the database changed more than they may keep. This one is to be
    /// rolled back.
    #[error("the changes of open transactions are too large: more than {0} bytes")]
    TooLarge(u64),
    /// 1041: the database's part of the node's memory is used up ([`crate::Db::counts_in`]). The statement
    /// is to be rolled back; the transaction can go on.
    #[error("Out of memory: {0}")]
    NoMemory(budget::Full),
    /// The database may not get any larger ([`crate::Db::may_grow`]). The statement is to be rolled back; the transaction can go on.
    #[error("the database is full")]
    Full,
    /// 1041 of a commit: this node, the owner's databases, or this one have too much in memory that isn't in tables yet, and it
    /// didn't become less in time. Nothing was committed, and the transaction is rolled back.
    #[error("Out of memory: {0}. The transaction was rolled back")]
    NotCommitted(budget::Full),
    /// 1041 of a commit: storage doesn't take the log fast enough for more to be put into it. Nothing was committed, and the
    /// transaction is rolled back.
    #[error("Out of resources: storage is behind with what was committed before. The transaction was rolled back")]
    Behind,
    /// All databases' open transactions together changed more than the node keeps. This one is to be
    /// rolled back, and may go through later.
    #[error("this server has no room for a large transaction at the moment")]
    NoRoom,
    /// The transaction was forgotten: nothing used it for [`StoreOptions::tx_idle`], and it was rolled
    /// back, its locks gone. Never a deadlock, and nothing to try again unasked: the client believes
    /// that it's still in it.
    #[error("the transaction was rolled back: {0}")]
    Ended(&'static str),
    /// The transaction was committed or rolled back before.
    #[error("the transaction is over")]
    Finished,
    /// Transactions are open: [`crate::Db::close`] refuses.
    #[error("{0} transactions are open")]
    Busy(usize),
    /// The database was closed, or its log failed or was taken over by another node: drop it and
    /// open it again (where it lives now). A commit answered with this may or may not have
    /// happened.
    #[error("the database is closed here, and what was being committed may or may not be stored: {0}")]
    Gone(String),
    /// What the statement itself answered: there is no memory for what it reads ([`TxOptions::reads`]), or it was to end while it
    /// waited ([`TxOptions::ends`]). It is to be rolled back; of a commit, the transaction was.
    #[error(transparent)]
    Statement(Box<dyn std::error::Error + Send + Sync>),
    #[error(transparent)]
    Log(#[from] tenant_log::Error),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The node's settings: one [`crate::Store`] a process, its caches and limits shared by every
/// open database.
#[derive(Clone, Debug)]
pub struct StoreOptions {
    /// Decoded blocks, indexes and filters in memory, for all databases together.
    pub cache_bytes: usize,
    /// Pieces of objects on local disk, for all databases together. `None`: no disk cache. What was read is written there
    /// afterwards; when 16 MB wait for the disk, the next isn't.
    pub disk_cache: Option<(PathBuf, u64)>,
    /// A database writes its memory out once it holds this much, or up to a quarter less: each has its own bound.
    pub memtable_bytes: usize,
    /// All databases' unflushed memory: over it, the largest is written out. There is never more than twice as much
    /// (`unflushed.rs`): a commit takes its room before it is made, and waits for it. One owner's databases have at most
    /// an eighth of that, so those whose tables storage doesn't take hold up only themselves. (Such uploads end with the storage client's own timeouts, 30 seconds for the log and manifests and
    /// three minutes for tables, and are tried again.)
    pub memtables_bytes: usize,
    /// Memory for whatever writes tables, of all databases together: a quarter for flushes, a quarter for
    /// large transactions' files, half for merges. Who finds none waits (`work.rs`). A merge takes up to
    /// two `table_bytes` and 32 MB, so with less than four times that one of them alone goes over it. Work
    /// whose uploads hang may hold half as much again.
    pub work_bytes: usize,
    /// Databases whose tables are merged at the same time. (One that takes longer than half a minute
    /// doesn't count any more, up to four times as many.)
    pub merges: usize,
    /// What one account's full databases on the node have written anew at most, together and at once, to make room of what was deleted in
    /// them; and as much more in an hour (`freeing.rs`).
    pub freeing_bytes: u64,
    /// So long deletions in a full database are gathered before that.
    pub freeing_after: Duration,
    /// A transaction's changes in memory; more spill to `spill_dir`.
    pub tx_memory: usize,
    /// Where large transactions spill. `None`: a transaction is refused at `tx_memory`.
    pub spill_dir: Option<PathBuf>,
    /// The most the open transactions of one database may have spilled together: well below
    /// `spill_bytes_all`, or a database could refuse the others theirs.
    pub spill_bytes: u64,
    /// The most all transactions of the node may have spilled.
    pub spill_bytes_all: u64,
    /// Memory for the locks the transactions of one database hold: rows, and stretches of an index.
    /// (A scan's locks at REPEATABLE READ are one stretch.) Each takes its key and about 150 bytes.
    pub lock_bytes: usize,
    /// A transaction that nothing used for this long is rolled back. The time starts when the last
    /// call and the last [`crate::InUse`] are over.
    pub tx_idle: Duration,
    /// Roughly how large a table gets in object storage. A database's first level gets eight times
    /// as large, each other one ten times the one before.
    pub table_bytes: usize,
    /// Roughly how much is read, unpacked, for one row.
    pub block_bytes: usize,
    /// A table up to this size is kept in the manifest, and so is a table's index (up to 16 KiB).
    pub inline_bytes: usize,
    /// Values from this size live outside the tree, and are read only when asked for.
    pub large_value: usize,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            cache_bytes: 256 << 20,
            disk_cache: None,
            memtable_bytes: 16 << 20,
            memtables_bytes: 256 << 20,
            work_bytes: 512 << 20,
            merges: 2,
            freeing_bytes: 1 << 30,
            freeing_after: Duration::from_secs(1),
            tx_memory: 8 << 20,
            spill_dir: None,
            spill_bytes: 16 << 30,
            spill_bytes_all: 64 << 30,
            lock_bytes: 64 << 20,
            tx_idle: Duration::from_secs(600),
            table_bytes: 32 << 20,
            block_bytes: 32 << 10,
            inline_bytes: 16 << 10,
            large_value: 32 << 10,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Isolation {
    ReadUncommitted,
    ReadCommitted,
    #[default]
    RepeatableRead,
    Serializable,
}

#[derive(Clone, Debug)]
pub struct TxOptions {
    pub isolation: Isolation,
    /// `innodb_lock_wait_timeout`.
    pub lock_wait: Duration,
    /// Counts what it does, beside whoever counts for the database.
    pub tally: Arc<Tally>,
    /// Asked for the memory that its changes and locks take, instead of the database's part itself.
    pub grow: Option<crate::room::Grow>,
    /// Asked before large values are read, for the memory they take until they are handed over.
    pub reads: Option<crate::room::Reads>,
    /// Asked while it waits for a lock, of whatever kind, for room before its first, and at its commit.
    pub ends: Option<crate::room::Ends>,
    /// Asked while its commit waits, which goes soon when somebody waits for what it has.
    pub wanted: Option<crate::room::Wanted>,
    /// Has what it computes on another thread: many rows at once go to disk there, and are committed and let go of.
    pub aside: Option<crate::room::Aside>,
}

impl Default for TxOptions {
    fn default() -> Self {
        Self { isolation: Isolation::default(), lock_wait: Duration::from_secs(50), tally: Arc::default(), grow: None, reads: None, ends: None, wanted: None, aside: None }
    }
}

/// The keys of one index: `start <= key < end`. Gaps end at its ends (InnoDB's supremum). Keys
/// that begin with a zero byte are the store's own: an index's `start` begins with another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: Bytes,
    pub end: Bytes,
}

impl Span {
    /// Every key that begins with `prefix` (which isn't all 0xff).
    pub fn prefix(prefix: impl Into<Bytes>) -> Self {
        let start: Bytes = prefix.into();
        let mut end = start.to_vec();
        while end.last() == Some(&0xff) {
            end.pop();
        }
        *end.last_mut().expect("a prefix that has a successor") += 1;
        Self { start, end: end.into() }
    }
}

/// `from <= key < to`. The key after `k` in byte order is `k` and a zero byte: append one to
/// exclude `from`, or to include `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRange {
    pub from: Bytes,
    pub to: Bytes,
}

impl KeyRange {
    pub fn new(from: impl Into<Bytes>, to: impl Into<Bytes>) -> Self {
        Self { from: from.into(), to: to.into() }
    }

    /// Only `key`.
    pub fn point(key: impl Into<Bytes>) -> Self {
        let from: Bytes = key.into();
        let to = after(&from);
        Self { from, to }
    }
}

impl From<Span> for KeyRange {
    fn from(s: Span) -> Self {
        Self { from: s.start, to: s.end }
    }
}

/// The first key after `key` in byte order.
pub fn after(key: &[u8]) -> Bytes {
    let mut k = Vec::with_capacity(key.len() + 1);
    k.extend_from_slice(key);
    k.push(0);
    k.into()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Forward,
    Backward,
}

/// A consistent read of a range.
#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub direction: Direction,
    /// Roughly how many rows will be asked for: less is read ahead. 0: all of them.
    pub limit_hint: usize,
    /// Leave values empty: large ones aren't fetched.
    pub keys_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LockMode {
    /// `FOR SHARE`
    Shared,
    /// `FOR UPDATE`, UPDATE, DELETE
    Exclusive,
}

/// What to do about a row another transaction has locked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnLocked {
    #[default]
    Wait,
    /// [`Error::NoWait`]
    NoWait,
    SkipLocked,
}

/// A read that locks what it visits, and sees the newest committed rows (and its own changes)
/// whatever the transaction's snapshot. What is locked is what InnoDB locks: with REPEATABLE
/// READ and SERIALIZABLE each visited record and the gap before it, and the gap after the
/// last; with the others only the records. Where no key fits between the range's end and a
/// record there is no gap to lock: a whole key of a unique index ([`KeyRange::point`]) that is found
/// is locked alone.
#[derive(Clone, Debug)]
pub struct LockScan {
    /// The index scanned.
    pub index: Span,
    pub range: KeyRange,
    pub direction: Direction,
    pub mode: LockMode,
    pub on_locked: OnLocked,
    /// For UPDATE at READ COMMITTED: a row someone else has locked is given as last committed
    /// with [`LockedRow::locked`] false instead of waiting. If it matches, call
    /// [`crate::LockCursor::lock_current`]; if not, go on.
    pub semi_consistent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockedRow {
    pub key: Bytes,
    pub value: Bytes,
    /// False only with [`LockScan::semi_consistent`].
    pub locked: bool,
}

/// What an insert found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inserted {
    Yes,
    /// The key has a row, now locked as asked; this is its value. Nothing was written.
    Duplicate(Bytes),
}

/// How an insert locks the row it finds under its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DuplicateLock {
    /// Exclusive for REPLACE and ON DUPLICATE KEY UPDATE, else shared.
    pub mode: LockMode,
    /// With the gap before it: InnoDB does so in secondary indexes, at every isolation level.
    pub gap: bool,
}

/// InnoDB's table locks. An id is the engine's: a table's, or a metadata lock's, all of them
/// watched by the same deadlock detection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableLock {
    IntentionShared,
    IntentionExclusive,
    Shared,
    Exclusive,
}

/// A place in a transaction to go back to: a SAVEPOINT, or the start of a statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Savepoint(pub(crate) u64);

/// How much a range holds, from the indexes alone (old versions included).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Estimate {
    pub rows: u64,
    pub bytes: u64,
}

/// What a transaction did, for whoever counts it ([`crate::Db::meter`]). An index's entry is a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Used {
    pub rows_read: u64,
    /// Also those it took back.
    pub rows_written: u64,
    /// 1 when it was stored.
    pub commits: u64,
}

/// Counts what the transactions that got it ([`TxOptions::tally`]) do, one after the other: a
/// session's.
#[derive(Debug, Default)]
pub struct Tally {
    pub(crate) read: AtomicU64,
    pub(crate) written: AtomicU64,
}

impl Tally {
    /// All until now (without commits).
    pub fn used(&self) -> Used {
        Used { rows_read: self.read.load(Relaxed), rows_written: self.written.load(Relaxed), commits: 0 }
    }

    /// What was counted since `then` isn't: a statement begins again, for no fault of its own.
    pub fn back_to(&self, then: Used) {
        self.read.store(then.rows_read, Relaxed);
        self.written.store(then.rows_written, Relaxed);
    }
}

/// Rows of a scan. Keys share one buffer, values point into the blocks they were read from.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    pub(crate) keys: Vec<u8>,
    /// Where each key ends in `keys`.
    pub(crate) ends: Vec<u32>,
    pub(crate) values: Vec<Bytes>,
}

impl Batch {
    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn key(&self, i: usize) -> &[u8] {
        let from = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.keys[from..self.ends[i] as usize]
    }

    pub fn value(&self, i: usize) -> &Bytes {
        &self.values[i]
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&[u8], &Bytes)> {
        (0..self.len()).map(|i| (self.key(i), self.value(i)))
    }
}
