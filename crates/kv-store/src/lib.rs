//! A multi-version key-value store on object storage with InnoDB's locking, for roll mysql
//! (docs/databases/README.md).
//!
//! - One [`Store`] a process, over the node's [`tenant_log::Log`]. A [`Db`] is one open
//!   database: this node is its only owner, so locks live in memory. Open databases have no
//!   task or timer unless a transaction is open or something is being written out.
//! - A [`Tx`] reads a snapshot, or the newest rows with locks, and keeps its changes to itself
//!   until [`Tx::commit`] returns: then they are in object storage. Plain reads only ever see
//!   commits that are.
//! - Every future may be dropped at any await (KILL QUERY): the transaction stays usable, and
//!   the statement is undone with [`Tx::rollback_to`]. A dropped [`Tx`] is rolled back.
//!
//! How a statement uses it:
//!
//! ```text
//! let sp = tx.statement();                       a new snapshot at READ COMMITTED
//! tx.lock_table(t, TableLock::IntentionExclusive).await?;
//! match tx.insert(&primary, key, row, LockMode::Shared).await? { Yes, Duplicate(old) => 1062 }
//! on an error: tx.rollback_to(sp)                (after Deadlock or Ended there is no transaction)
//! ```

mod api;

pub use api::*;
use bytes::Bytes;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;

/// The node's store: its caches and limits.
pub struct Store {
    _private: (),
}

impl Store {
    pub fn new(_log: Arc<Log>, _options: StoreOptions) -> Result<Arc<Store>> {
        todo!()
    }

    /// Make an empty database. `id` is the log's tenant id, `mysql/<id>`.
    pub async fn create(&self, _id: &str, _retention: Duration) -> Result<()> {
        todo!()
    }

    /// Take a database over, here. What the log holds after the last flush is replayed.
    pub async fn open(self: &Arc<Self>, _id: &str) -> Result<Db> {
        todo!()
    }
}

/// An open database. Clones are the same one.
#[derive(Clone)]
pub struct Db {
    _private: (),
}

impl Db {
    pub fn begin(&self, _options: TxOptions) -> Result<Tx> {
        todo!()
    }

    /// The AUTO_INCREMENT counter of `table`.
    pub async fn counter(&self, _table: u64) -> Result<Counter> {
        todo!()
    }

    /// How much `range` holds, without reading it: for the planner.
    pub async fn estimate(&self, _range: &KeyRange) -> Result<Estimate> {
        todo!()
    }

    /// Transactions open now: with none, the database may be closed.
    pub fn open_transactions(&self) -> usize {
        todo!()
    }

    /// The last commit plain reads see.
    pub fn version(&self) -> Version {
        todo!()
    }

    /// Resolves once the database can't be used here any more (another node took it over, or
    /// the log failed).
    pub async fn gone(&self) {
        todo!()
    }

    /// Write what is in memory to objects of its own, and shorten the log.
    pub async fn flush(&self) -> Result<()> {
        todo!()
    }

    /// Flush and forget it: nothing of it stays in memory. [`Error::Busy`] while transactions
    /// are open.
    pub async fn close(&self) -> Result<()> {
        todo!()
    }
}

/// An AUTO_INCREMENT counter as MySQL 8 keeps them: never rolled back, kept over a restart.
/// Values are handed out at once and without a lock (`innodb_autoinc_lock_mode` 2).
#[derive(Clone)]
pub struct Counter {
    _private: (),
}

impl Counter {
    /// The next value (what SHOW CREATE TABLE prints): at least 1.
    pub fn next(&self) -> u64 {
        todo!()
    }

    /// Take `n` values, `increment` apart, each `offset` plus a multiple of `increment`
    /// (`auto_increment_increment` and `_offset`). Returns the first. `None` if the last would
    /// be over `max`, the column's largest value; then nothing is taken.
    pub fn take(&self, _n: u64, _increment: u64, _offset: u64, _max: u64) -> Option<u64> {
        todo!()
    }

    /// A row was written with this value by hand: later ones come after it.
    pub fn at_least(&self, _used: u64) {
        todo!()
    }

    /// `ALTER TABLE … AUTO_INCREMENT = n`: the caller checked it's over the largest in use.
    pub fn set(&self, _next: u64) {
        todo!()
    }
}

/// A transaction. Its methods take `&self`; one statement at a time uses it.
pub struct Tx {
    _private: (),
}

impl Tx {
    pub fn isolation(&self) -> Isolation {
        todo!()
    }

    /// `innodb_lock_wait_timeout` for the locks asked for from now on.
    pub fn set_lock_wait(&self, _d: Duration) {
        todo!()
    }

    /// A statement begins: READ COMMITTED reads a new snapshot from here. Go back here if it
    /// fails.
    pub fn statement(&self) -> Savepoint {
        todo!()
    }

    pub fn savepoint(&self) -> Savepoint {
        todo!()
    }

    /// Undo every change made since. As in InnoDB, locks stay.
    pub fn rollback_to(&self, _to: Savepoint) -> Result<()> {
        todo!()
    }

    /// `START TRANSACTION WITH CONSISTENT SNAPSHOT`. Otherwise REPEATABLE READ's snapshot is
    /// taken by the first plain read.
    pub fn take_snapshot(&self) -> Result<()> {
        todo!()
    }

    /// A plain (consistent) read. At SERIALIZABLE a SELECT outside autocommit is a
    /// [`LockMode::Shared`] scan instead: the engine asks for that.
    pub async fn get(&self, _key: &[u8]) -> Result<Option<Bytes>> {
        todo!()
    }

    /// The rows of `keys`, in their order, read together.
    pub async fn multi_get(&self, _keys: &[Bytes]) -> Result<Vec<Option<Bytes>>> {
        todo!()
    }

    /// A plain read of a range. The cursor stays valid while the transaction writes; a row
    /// written ahead of it by this transaction may be seen or not.
    pub fn scan(&self, _range: KeyRange, _options: ScanOptions) -> Result<Cursor> {
        todo!()
    }

    /// A locking read. Nothing is locked until the cursor is moved.
    pub fn scan_locked(&self, _scan: LockScan) -> Result<LockCursor> {
        todo!()
    }

    /// The newest row of one whole key of a unique index, locked; without a row its gap is.
    /// [`OnLocked::SkipLocked`] answers `None` for a locked row too.
    pub async fn get_locked(&self, _index: &Span, _key: &[u8], _mode: LockMode, _on_locked: OnLocked) -> Result<Option<Bytes>> {
        todo!()
    }

    /// Insert a row or an index entry whose key must be new. An existing row is locked in
    /// `duplicate` mode: [`LockMode::Exclusive`] for REPLACE and ON DUPLICATE KEY UPDATE. Waits for a
    /// transaction that has locked the gap, or has written the key and isn't over.
    pub async fn insert(&self, _index: &Span, _key: Bytes, _value: Bytes, _duplicate: LockMode) -> Result<Inserted> {
        todo!()
    }

    /// Change the row of a key that has one (it is locked if it isn't yet).
    pub async fn update(&self, _key: Bytes, _value: Bytes) -> Result<()> {
        todo!()
    }

    pub async fn delete(&self, _key: Bytes) -> Result<()> {
        todo!()
    }

    /// Write without a lock: into a table or index nobody else can see yet (CREATE INDEX, a
    /// copying ALTER TABLE, the engine's catalog under its own lock).
    pub async fn load(&self, _key: Bytes, _value: Option<Bytes>) -> Result<()> {
        todo!()
    }

    /// Drop every row of an index at commit, whatever its size (DROP and TRUNCATE TABLE). This
    /// transaction has written nothing there, nobody else uses it, and its keys aren't used
    /// again: a truncated table gets a new prefix.
    pub fn drop_range(&self, _index: &Span) -> Result<()> {
        todo!()
    }

    pub async fn lock_table(&self, _table: u64, _mode: TableLock, _on_locked: OnLocked) -> Result<()> {
        todo!()
    }

    /// Whether it changed anything.
    pub fn has_writes(&self) -> bool {
        todo!()
    }

    /// Returns when the changes are in object storage. On an error but [`Error::Gone`], nothing
    /// was committed and the transaction is rolled back.
    pub async fn commit(self) -> Result<Version> {
        todo!()
    }

    pub fn rollback(self) {
        todo!()
    }
}

/// A plain read of a range, in batches.
pub struct Cursor {
    _private: (),
}

impl Cursor {
    /// The next rows, at least one; an empty batch is the end.
    pub async fn next_batch(&mut self) -> Result<Batch> {
        todo!()
    }
}

/// A locking read of a range, a row at a time: only rows asked for are locked.
pub struct LockCursor {
    _private: (),
}

impl LockCursor {
    pub async fn next(&mut self) -> Result<Option<LockedRow>> {
        todo!()
    }

    /// The row given last doesn't match: at READ COMMITTED and READ UNCOMMITTED its lock goes, if this
    /// cursor took it. At the other levels it stays, as in InnoDB.
    pub fn release_current(&mut self) {
        todo!()
    }

    /// Lock the row that was given unlocked ([`LockScan::semi_consistent`]), waiting for it, and
    /// read it again. `None`: it's gone.
    pub async fn lock_current(&mut self) -> Result<Option<LockedRow>> {
        todo!()
    }
}
