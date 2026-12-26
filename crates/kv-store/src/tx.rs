//! Transactions: plain reads of a snapshot, locking reads of the newest rows, changes.

use crate::codec::Value;
use crate::db::DbInner;
use crate::locks::{Answer, Ask, Cut, TxId, Verdict};
use crate::merge::{Head, Merge, NEWEST, Step};
use crate::tree::{Commit, read_large};
use crate::writes::{self, Writes};
use crate::*;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use tokio::sync::oneshot;

/// Rows and bytes of one [`Batch`].
const BATCH_ROWS: usize = 1024;
const BATCH_BYTES: usize = 256 << 10;

/// A moment somebody reads at: what it sees is kept until it's dropped.
pub struct Snapshot {
    pub db: Arc<DbInner>,
    pub version: u64,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        self.db.end_snapshot(self.version);
    }
}

#[derive(Clone, Copy)]
enum Over {
    Finished,
    Deadlock,
    Ended(&'static str),
}

#[derive(Default)]
struct TxState {
    over: Option<Over>,
    snapshot: Option<Arc<Snapshot>>,
    writes: Writes,
}

pub(crate) struct TxInner {
    db: Arc<DbInner>,
    id: TxId,
    isolation: Isolation,
    lock_wait_ms: AtomicU64,
    state: Mutex<TxState>,
    /// The newest commit a locking read of it may have seen.
    saw: AtomicU64,
    /// Calls under way, and when the last one ended ([`crate::db::Store::now_ms`]).
    calls: AtomicUsize,
    used_ms: AtomicU64,
}

struct Call<'a>(&'a TxInner);

impl Drop for Call<'_> {
    fn drop(&mut self) {
        self.0.used_ms.store(self.0.db.store.now_ms(), Relaxed);
        self.0.calls.fetch_sub(1, Release);
    }
}

/// A wait for a lock. Dropped before it was answered, it leaves the queue.
struct Waiting<'a> {
    tx: &'a TxInner,
    told: Option<oneshot::Receiver<Verdict>>,
}

impl Waiting<'_> {
    /// Stop waiting; it may have been answered just before.
    fn leave(&mut self) -> Option<Verdict> {
        let mut told = self.told.take()?;
        self.tx.db.locks.lock().cancel(self.tx.id);
        told.try_recv().ok()
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Some(Verdict::Deadlock) = self.leave() {
            self.tx.end(Over::Deadlock);
        }
    }
}

impl TxInner {
    pub fn new(db: Arc<DbInner>, id: TxId, o: TxOptions) -> Arc<Self> {
        Arc::new(Self {
            id,
            isolation: o.isolation,
            lock_wait_ms: AtomicU64::new(o.lock_wait.as_millis() as u64),
            state: Mutex::default(),
            saw: AtomicU64::new(0),
            calls: AtomicUsize::new(0),
            used_ms: AtomicU64::new(db.store.now_ms()),
            db,
        })
    }

    fn call(&self) -> Result<Call<'_>> {
        self.db.check()?;
        let st = self.state.lock();
        match st.over {
            Some(Over::Finished) => Err(Error::Finished),
            Some(Over::Deadlock) => Err(Error::Deadlock),
            Some(Over::Ended(why)) => Err(Error::Ended(why)),
            None => {
                self.calls.fetch_add(1, Acquire);
                Ok(Call(self))
            }
        }
    }

    fn end(&self, how: Over) {
        self.end_if(how, || true);
    }

    fn end_if(&self, how: Over, now: impl FnOnce() -> bool) {
        {
            // No call begins while this is held, and none after it.
            let mut st = self.state.lock();
            if st.over.is_some() || !now() {
                return;
            }
            st.over = Some(how);
            st.writes = Writes::default();
            st.snapshot = None;
        }
        self.db.locks.lock().release(self.id);
        self.db.txs.lock().remove(&self.id);
    }

    pub fn end_if_idle(&self, since_ms: u64) {
        self.end_if(Over::Ended("it was idle for too long"), || self.calls.load(Acquire) == 0 && self.used_ms.load(Relaxed) < since_ms);
    }

    /// Its locks reach to the gaps between rows.
    fn gaps(&self) -> bool {
        matches!(self.isolation, Isolation::RepeatableRead | Isolation::Serializable)
    }

    /// `None`: another transaction has it, and [`OnLocked::SkipLocked`]. Else whether the lock is
    /// new.
    async fn lock(&self, ask: Ask, on_locked: OnLocked) -> Result<Option<bool>> {
        let mut spills = None;
        let answer = loop {
            match self.db.locks.lock().ask(self.id, ask.clone(), on_locked == OnLocked::Wait, spills) {
                Answer::Again => {}
                a => break a,
            }
            let (n, spillers) = self.db.locks.lock().spillers(self.id);
            spills = Some(n);
            let (Ask::Row { key, .. } | Ask::Insert { key }) = &ask else { continue };
            for id in spillers {
                let Some(other) = self.db.tx(id) else { continue };
                let runs = other.state.lock().writes.runs.clone();
                if writes::is_on_disk(&runs, key).await? {
                    self.db.locks.lock().hold_for(id, key);
                }
            }
        };
        let told = match answer {
            Answer::Now(v) => return self.told(v).map(Some),
            Answer::Locked if on_locked == OnLocked::SkipLocked => return Ok(None),
            Answer::Locked => return Err(Error::NoWait),
            Answer::TooMany => return Err(Error::TooManyLocks),
            Answer::Wait(told) => told,
            Answer::Again => unreachable!("asked again above"),
        };
        let mut w = Waiting { tx: self, told: Some(told) };
        let wait = Duration::from_millis(self.lock_wait_ms.load(Relaxed));
        let verdict = match tokio::time::timeout(wait, w.told.as_mut().expect("it was just put there")).await {
            Ok(v) => {
                w.told = None;
                v.unwrap_or(Verdict::Gone)
            }
            Err(_) => w.leave().ok_or(Error::LockWaitTimeout)?,
        };
        self.told(verdict).map(Some)
    }

    fn told(&self, v: Verdict) -> Result<bool> {
        match v {
            Verdict::Granted { new } => Ok(new),
            Verdict::Deadlock => {
                self.end(Over::Deadlock);
                Err(Error::Deadlock)
            }
            Verdict::Gone => Err(self.db.gone_error()),
        }
    }

    /// Its own change of `key`.
    async fn own(&self, key: &[u8]) -> Result<Option<Value>> {
        let (runs, undone) = {
            let st = self.state.lock();
            if let Some(v) = st.writes.get(key) {
                return Ok(Some(v));
            }
            if st.writes.runs.is_empty() {
                return Ok(None);
            }
            (st.writes.runs.clone(), st.writes.undone.clone())
        };
        writes::get_on_disk(&runs, &undone, key).await
    }

    fn own_heads(self: &Arc<Self>, from: &Bytes, to: &Bytes, backward: bool, rows: usize, window: usize, out: &mut Vec<Head>) {
        let st = self.state.lock();
        if st.writes.is_empty() {
            return;
        }
        let tx = self.clone();
        out.push(Head::rows(Box::new(move |f, t, b, n| tx.state.lock().writes.batch(f, t, b, n)), from, to, backward, rows));
        out.extend(writes::disk_heads(&st.writes.runs, &st.writes.undone, from, to, backward, window));
    }

    async fn resolve(&self, v: Value) -> Result<Option<Bytes>> {
        Ok(match v {
            Value::Put(b) => Some(b),
            Value::Large(l) => Some(read_large(&self.db.store.cache, &l).await?),
            Value::Delete => None,
        })
    }

    /// The newest row of `key`: its own, or the last committed.
    async fn newest(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let v = match self.own(key).await? {
            Some(v) => Some(v),
            None => self.db.tree().get(key, NEWEST).await?,
        };
        match v {
            Some(v) => self.resolve(v).await,
            None => Ok(None),
        }
    }

    /// The next `n` newest rows (its own, or committed) from `from` to `to`.
    async fn newest_rows(self: &Arc<Self>, from: &Bytes, to: &Bytes, backward: bool, n: usize) -> Result<VecDeque<(Bytes, Value)>> {
        let mut out = VecDeque::new();
        if from >= to {
            return Ok(out);
        }
        let tree = self.db.tree();
        let mut heads = tree.heads(from, to, backward, n, 1);
        self.own_heads(from, to, backward, n, 1, &mut heads);
        let mut merge = Merge::new(heads, backward);
        let mut key = Vec::new();
        while out.len() < n {
            match merge.next(NEWEST, &tree.drops, &mut key)? {
                Step::Row(v) => out.push_back((std::mem::take(&mut key).into(), v)),
                Step::Nothing => {}
                Step::Fill => merge.fill().await?,
                Step::End => break,
            }
        }
        Ok(out)
    }

    /// The first (or last) row between `from` and `to` that another transaction has written and not
    /// committed.
    async fn others_between(&self, from: &Bytes, to: &Bytes, last: bool) -> Result<Option<Bytes>> {
        let (mut found, spillers) = {
            let l = self.db.locks.lock();
            (l.written_between(self.id, from, to, last), l.spillers(self.id).1)
        };
        for other in spillers.into_iter().filter_map(|id| self.db.tx(id)) {
            let runs = other.state.lock().writes.runs.clone();
            let on_disk = writes::on_disk_between(&runs, from, to, last).await?;
            found = match (found, on_disk) {
                (Some(a), Some(b)) => Some(if last { a.max(b) } else { a.min(b) }),
                (a, b) => a.or(b),
            };
        }
        Ok(found)
    }

    /// Where the gap before `key` begins: after the row before it, committed or not.
    async fn gap_before(self: &Arc<Self>, index: &Span, key: &Bytes) -> Result<Cut> {
        let row = self.newest_rows(&index.start, key, true, 1).await?.pop_front().map(|r| r.0);
        let after = row.as_ref().map_or_else(|| index.start.clone(), |r| after(r));
        let theirs = self.others_between(&after, key, true).await?;
        Ok(theirs.or(row).map_or_else(|| (index.start.clone(), false), |k| (k, true)))
    }

    fn see_newest(&self) {
        self.saw.fetch_max(self.db.committed(), Relaxed);
    }

    async fn write(&self, key: Bytes, value: Value) -> Result<()> {
        let options = &self.db.store.options;
        let (rows, n, disk) = {
            let mut st = self.state.lock();
            st.writes.put(key, value);
            if st.writes.bytes() <= options.tx_memory {
                return Ok(());
            }
            (st.writes.sorted(), st.writes.n, st.writes.disk_bytes())
        };
        if options.spill_dir.is_none() {
            return Err(Error::TooLarge(options.tx_memory as u64));
        }
        if disk > options.spill_bytes {
            return Err(Error::TooLarge(options.spill_bytes));
        }
        let keys = rows.iter().map(|r| r.0.clone()).collect();
        let run = writes::spill(self.db.store.clone(), rows).await?;
        let (runs, undone) = {
            let mut st = self.state.lock();
            if st.writes.n != n {
                // Not one statement at a time, against the rules: the rows are still in memory.
                return Ok(());
            }
            st.writes.spilled(run);
            (st.writes.runs.clone(), st.writes.undone.clone())
        };
        self.db.locks.lock().forget_written(self.id, &keys);
        if let Some((from, times)) = writes::to_merge(&runs) {
            let merged = writes::merge(&self.db.store, &runs[from..], &undone).await?;
            let mut st = self.state.lock();
            st.writes.runs.truncate(from);
            st.writes.runs.push((times, merged));
        }
        Ok(())
    }

    fn snapshot(&self) -> Arc<Snapshot> {
        let mut st = self.state.lock();
        st.snapshot.get_or_insert_with(|| self.db.snapshot()).clone()
    }
}

/// A transaction. Its methods take `&self`; one statement at a time uses it.
pub struct Tx(Arc<TxInner>);

impl Drop for Tx {
    fn drop(&mut self) {
        self.0.end(Over::Finished);
    }
}

impl Tx {
    pub(crate) fn new(tx: Arc<TxInner>) -> Self {
        Self(tx)
    }

    pub fn isolation(&self) -> Isolation {
        self.0.isolation
    }

    /// `innodb_lock_wait_timeout` for the locks asked for from now on.
    pub fn set_lock_wait(&self, d: Duration) {
        self.0.lock_wait_ms.store(d.as_millis() as u64, Relaxed);
    }

    /// A statement begins: READ COMMITTED reads a new snapshot from here. Go back here if it
    /// fails.
    pub fn statement(&self) -> Savepoint {
        let mut st = self.0.state.lock();
        if !self.0.gaps() {
            st.snapshot = None;
        }
        Savepoint(st.writes.savepoint())
    }

    pub fn savepoint(&self) -> Savepoint {
        Savepoint(self.0.state.lock().writes.savepoint())
    }

    /// Undo every change made since. As in InnoDB, locks stay.
    pub fn rollback_to(&self, to: Savepoint) -> Result<()> {
        let _call = self.0.call()?;
        self.0.state.lock().writes.rollback_to(to.0);
        Ok(())
    }

    /// `START TRANSACTION WITH CONSISTENT SNAPSHOT`. Otherwise REPEATABLE READ's snapshot is
    /// taken by the first plain read.
    pub fn take_snapshot(&self) -> Result<()> {
        let _call = self.0.call()?;
        self.0.snapshot();
        Ok(())
    }

    /// A plain (consistent) read. At SERIALIZABLE a SELECT outside autocommit is a
    /// [`LockMode::Shared`] scan instead: the engine asks for that.
    pub async fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let _call = self.0.call()?;
        self.get_plain(key).await
    }

    async fn get_plain(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let tx = &self.0;
        let mut v = tx.own(key).await?;
        if v.is_none() && tx.isolation == Isolation::ReadUncommitted {
            v = self.get_uncommitted(key).await?;
        }
        if v.is_none() {
            let (_held, at) = match tx.isolation {
                Isolation::ReadUncommitted => (None, NEWEST),
                _ => {
                    let s = tx.snapshot();
                    let at = s.version;
                    (Some(s), at)
                }
            };
            v = tx.db.tree().get(key, at).await?;
        }
        match v {
            Some(v) => tx.resolve(v).await,
            None => Ok(None),
        }
    }

    async fn get_uncommitted(&self, key: &[u8]) -> Result<Option<Value>> {
        let tx = &self.0;
        let (writer, spillers) = {
            let l = tx.db.locks.lock();
            (l.writer(key), l.spillers(tx.id).1)
        };
        for other in writer.into_iter().chain(spillers).filter_map(|id| tx.db.tx(id)) {
            if let Some(v) = other.own(key).await? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// The rows of `keys`, in their order, read together.
    pub async fn multi_get(&self, keys: &[Bytes]) -> Result<Vec<Option<Bytes>>> {
        let _call = self.0.call()?;
        // Not `stream::iter(keys).map(…)`: a closure over borrowed keys that lives over an await keeps the
        // compiler from seeing that this future is `Send`, and the engine's sessions are spawned.
        let mut rows = FuturesOrdered::<BoxFuture<'_, Result<Option<Bytes>>>>::new();
        let mut keys = keys.iter();
        let mut out = Vec::with_capacity(keys.len());
        loop {
            while rows.len() < 32 {
                let Some(k) = keys.next() else { break };
                rows.push_back(Box::pin(self.get_plain(k)));
            }
            let Some(r) = rows.next().await else { break };
            out.push(r?);
        }
        Ok(out)
    }

    /// A plain read of a range. The cursor stays valid while the transaction writes; a row
    /// written ahead of it by this transaction may be seen or not.
    pub fn scan(&self, range: KeyRange, options: ScanOptions) -> Result<Cursor> {
        let tx = &self.0;
        let _call = tx.call()?;
        let backward = options.direction == Direction::Backward;
        let (snapshot, at) = match tx.isolation {
            Isolation::ReadUncommitted => (None, NEWEST),
            _ => {
                let s = tx.snapshot();
                let at = s.version;
                (Some(s), at)
            }
        };
        let tree = tx.db.tree();
        // A short read fetches a block, a long one several at once.
        let (rows, window) = match options.limit_hint {
            0 => (256, 8),
            n => (n.min(256), n.div_ceil(256).min(8)),
        };
        let mut heads = Vec::new();
        if range.from < range.to {
            heads = tree.heads(&range.from, &range.to, backward, rows, window);
            tx.own_heads(&range.from, &range.to, backward, rows, window, &mut heads);
            if tx.isolation == Isolation::ReadUncommitted {
                let others: Vec<_> = tx.db.txs.lock().iter().filter(|(id, _)| **id != tx.id).filter_map(|(_, t)| t.upgrade()).collect();
                others.iter().for_each(|o| o.own_heads(&range.from, &range.to, backward, rows, window, &mut heads));
            }
        }
        Ok(Cursor { tx: tx.clone(), _snapshot: snapshot, at, drops: tree.drops.clone(), merge: Merge::new(heads, backward), keys_only: options.keys_only, next: options.limit_hint })
    }

    /// A locking read. Nothing is locked until the cursor is moved.
    pub fn scan_locked(&self, scan: LockScan) -> Result<LockCursor> {
        let _call = self.0.call()?;
        Ok(LockCursor::new(self.0.clone(), scan))
    }

    /// The newest row of one whole key of a unique index, locked; without a row its gap is.
    /// [`OnLocked::SkipLocked`] answers `None` for a locked row too.
    pub async fn get_locked(&self, index: &Span, key: &[u8], mode: LockMode, on_locked: OnLocked) -> Result<Option<Bytes>> {
        let tx = &self.0;
        let _call = tx.call()?;
        let key = Bytes::copy_from_slice(key);
        let before = tx.db.committed();
        let found = tx.newest(&key).await?;
        if found.is_some() {
            let ask = Ask::Row { key: key.clone(), mode, gap: None, write: false };
            if tx.lock(ask, on_locked).await?.is_none() {
                return Ok(None);
            }
            tx.see_newest();
            if tx.db.committed() == before {
                return Ok(found);
            }
            if let Some(v) = tx.newest(&key).await? {
                return Ok(Some(v));
            }
        }
        let scan = LockScan { index: index.clone(), range: KeyRange::point(key), direction: Direction::Forward, mode, on_locked, semi_consistent: false };
        Ok(LockCursor::new(tx.clone(), scan).step().await?.map(|r| r.value))
    }

    /// Insert a row or an index entry whose key must be new. An existing row is locked as
    /// `duplicate` says. Waits for a transaction that has locked the gap, or has written the key
    /// and isn't over.
    pub async fn insert(&self, index: &Span, key: Bytes, value: Bytes, duplicate: DuplicateLock) -> Result<Inserted> {
        let tx = &self.0;
        let _call = tx.call()?;
        let own = tx.own(&key).await?;
        if let Some(v) = &own
            && let Some(row) = tx.resolve(v.clone()).await?
        {
            return Ok(Inserted::Duplicate(row));
        }
        // Not its own, deleted: see whether there is a row, or somebody is making one.
        let before = tx.db.committed();
        if own.is_none() {
            let theirs = tx.db.locks.lock().held_by_other(tx.id, &key);
            if theirs || tx.others_between(&key, &after(&key), false).await?.is_some() || tx.db.tree().get(&key, NEWEST).await?.is_some() {
                let gap = if duplicate.gap { Some(tx.gap_before(index, &key).await?) } else { None };
                tx.lock(Ask::Row { key: key.clone(), mode: duplicate.mode, gap, write: false }, OnLocked::Wait).await?;
                if let Some(row) = tx.newest(&key).await? {
                    tx.see_newest();
                    return Ok(Inserted::Duplicate(row));
                }
            }
        }
        tx.lock(Ask::Insert { key: key.clone() }, OnLocked::Wait).await?;
        // Somebody may have been faster.
        if own.is_none()
            && tx.db.committed() != before
            && let Some(row) = tx.newest(&key).await?
        {
            tx.see_newest();
            return Ok(Inserted::Duplicate(row));
        }
        tx.write(key, Value::Put(value)).await?;
        Ok(Inserted::Yes)
    }

    /// Change the row of a key that has one (it is locked if it isn't yet).
    pub async fn update(&self, key: Bytes, value: Bytes) -> Result<()> {
        self.change(key, Value::Put(value)).await
    }

    pub async fn delete(&self, key: Bytes) -> Result<()> {
        self.change(key, Value::Delete).await
    }

    async fn change(&self, key: Bytes, value: Value) -> Result<()> {
        let _call = self.0.call()?;
        self.0.lock(Ask::Row { key: key.clone(), mode: LockMode::Exclusive, gap: None, write: true }, OnLocked::Wait).await?;
        self.0.write(key, value).await
    }

    /// Write without a lock: into a table or index nobody else can see yet (CREATE INDEX, a
    /// copying ALTER TABLE, the engine's catalog under its own lock).
    pub async fn load(&self, key: Bytes, value: Option<Bytes>) -> Result<()> {
        let _call = self.0.call()?;
        self.0.write(key, value.map_or(Value::Delete, Value::Put)).await
    }

    /// Drop every row of an index at commit, whatever its size (DROP and TRUNCATE TABLE). This
    /// transaction has written nothing there, nobody else uses it, and its keys aren't used
    /// again: a truncated table gets a new prefix.
    pub fn drop_range(&self, index: &Span) -> Result<()> {
        let _call = self.0.call()?;
        let mut st = self.0.state.lock();
        if !st.writes.batch(&index.start, &index.end, false, 1).is_empty() {
            return Err(anyhow::anyhow!("a range this transaction has written to can't be dropped").into());
        }
        st.writes.n += 1;
        let n = st.writes.n;
        st.writes.drops.push((n, index.start.clone(), index.end.clone()));
        Ok(())
    }

    pub async fn lock_table(&self, table: u64, mode: TableLock, on_locked: OnLocked) -> Result<()> {
        let _call = self.0.call()?;
        match self.0.lock(Ask::Table { id: table, mode }, on_locked).await? {
            Some(_) => Ok(()),
            None => Err(Error::NoWait),
        }
    }

    /// It was ended from outside, nobody having used it for so long: nothing of it is left.
    pub fn is_ended(&self) -> bool {
        matches!(self.0.state.lock().over, Some(Over::Ended(_)))
    }

    /// Whether it changed anything.
    pub fn has_writes(&self) -> bool {
        !self.0.state.lock().writes.is_empty()
    }

    /// Returns when the changes are in object storage. On an error but [`Error::Gone`], nothing
    /// was committed and the transaction is rolled back.
    pub async fn commit(self) -> Result<Version> {
        let tx = self.0.clone();
        let call = tx.call()?;
        let db = tx.db.clone();
        if !self.has_writes() {
            let saw = tx.saw.load(Relaxed);
            drop(call);
            tx.end(Over::Finished);
            // What it answered may come from a commit that isn't stored yet.
            if saw > db.visible() {
                db.stored(saw).await?;
            }
            return Ok(db.visible());
        }
        db.ready().await?;
        let (large, drops) = {
            let mut st = tx.state.lock();
            let drops = std::mem::take(&mut st.writes.drops).into_iter().map(|d| (d.1, d.2)).collect::<Vec<_>>();
            (!st.writes.runs.is_empty(), drops)
        };
        if large {
            // It finishes, also if nobody waits for it any more.
            let (me, tx) = (self, tx.clone());
            return tokio::spawn(async move {
                let call = tx.call()?;
                let heads = {
                    let end = tx.state.lock().writes.end();
                    let mut heads = Vec::new();
                    tx.own_heads(&Bytes::new(), &end, false, 1024, 64, &mut heads);
                    heads
                };
                let tables = tx.db.write_unversioned(heads).await?;
                let lsn = tx.db.commit_tables(tables, drops).await?;
                drop((call, me));
                tx.db.stored(lsn).await?;
                Ok(lsn)
            })
            .await
            .map_err(anyhow::Error::from)?;
        }
        let rows = tx.state.lock().writes.take_rows();
        let commit = Commit { rows, drops, tables: Vec::new() };
        let body = commit.encode()?;
        let lsn = db.append(&body, commit.rows, commit.drops)?;
        drop(call);
        // Others may go on with what it changed: their commits come after this one in the log.
        tx.end(Over::Finished);
        db.stored(lsn).await?;
        Ok(lsn)
    }

    pub fn rollback(self) {}
}

/// A plain read of a range, in batches.
pub struct Cursor {
    tx: Arc<TxInner>,
    _snapshot: Option<Arc<Snapshot>>,
    at: u64,
    drops: Arc<Vec<crate::merge::Dropped>>,
    merge: Merge,
    keys_only: bool,
    /// Rows wanted next, if that was said.
    next: usize,
}

impl Cursor {
    /// The next rows, at least one; an empty batch is the end. After an error the cursor is of no
    /// more use.
    pub async fn next_batch(&mut self) -> Result<Batch> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        let mut batch = Batch::default();
        let most = if self.next == 0 { BATCH_ROWS } else { self.next.min(BATCH_ROWS) };
        self.next = 0;
        let mut large = Vec::new();
        let mut bytes = 0;
        while batch.len() < most && bytes < BATCH_BYTES {
            match self.merge.next(self.at, &self.drops, &mut batch.keys)? {
                Step::Fill if batch.is_empty() => self.merge.fill().await?,
                // Better these rows now than more later.
                Step::Fill => break,
                Step::Nothing => {}
                Step::End => break,
                Step::Row(v) => {
                    let value = match v {
                        Value::Put(b) if !self.keys_only => b,
                        Value::Large(l) if !self.keys_only => {
                            bytes += l.raw as usize;
                            large.push((batch.len(), l));
                            Bytes::new()
                        }
                        _ => Bytes::new(),
                    };
                    bytes += value.len();
                    batch.ends.push(batch.keys.len() as u32);
                    batch.values.push(value);
                }
            }
        }
        let read = futures::future::try_join_all(large.iter().map(|(_, l)| read_large(&tx.db.store.cache, l))).await?;
        for ((i, _), v) in large.iter().zip(read) {
            batch.values[*i] = v;
        }
        Ok(batch)
    }
}

/// A locking read of a range, a row at a time: only rows asked for are locked.
pub struct LockCursor {
    tx: Arc<TxInner>,
    scan: LockScan,
    /// Forward: the first key not passed. Backward: the key after the last one not passed.
    at: Bytes,
    /// Where the gap before the next row begins, once that's known (forward).
    gap: Option<Cut>,
    /// Rows to come, as of commit `read_at` and the transaction's change `own_at`.
    rows: VecDeque<(Bytes, Value)>,
    read_at: u64,
    own_at: u64,
    want: usize,
    began: bool,
    done: bool,
    /// The row given last, and whether its lock is this cursor's.
    current: Option<(Bytes, bool)>,
}

impl LockCursor {
    fn new(tx: Arc<TxInner>, scan: LockScan) -> Self {
        let backward = scan.direction == Direction::Backward;
        let at = if backward { scan.range.to.clone() } else { scan.range.from.clone() };
        let done = scan.range.from >= scan.range.to;
        Self { tx, scan, at, gap: None, rows: VecDeque::new(), read_at: 0, own_at: 0, want: 1, began: false, done, current: None }
    }

    pub async fn next(&mut self) -> Result<Option<LockedRow>> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        self.step().await
    }

    /// The row given last doesn't match: at READ COMMITTED and READ UNCOMMITTED its lock goes, if this
    /// cursor took it. At the other levels it stays, as in InnoDB.
    pub fn release_current(&mut self) {
        if let Some((key, true)) = self.current.take()
            && !self.tx.gaps()
        {
            self.tx.db.locks.lock().unlock(self.tx.id, &key);
        }
    }

    /// Lock the row that was given unlocked ([`LockScan::semi_consistent`]), waiting for it, and
    /// read it again. `None`: it's gone.
    pub async fn lock_current(&mut self) -> Result<Option<LockedRow>> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        let Some((key, _)) = self.current.clone() else { return Ok(None) };
        let ask = Ask::Row { key: key.clone(), mode: self.scan.mode, gap: None, write: false };
        let new = tx.lock(ask, OnLocked::Wait).await? == Some(true);
        self.current = Some((key.clone(), new));
        tx.see_newest();
        match tx.newest(&key).await? {
            Some(value) => Ok(Some(LockedRow { key, value, locked: true })),
            None => {
                self.release_current();
                Ok(None)
            }
        }
    }

    async fn step(&mut self) -> Result<Option<LockedRow>> {
        self.current = None;
        if self.done {
            return Ok(None);
        }
        match self.scan.direction {
            Direction::Forward => self.forward().await,
            Direction::Backward => self.backward().await,
        }
    }

    /// Have the next `n` rows of the index at hand (fewer: there are no more), as they are now.
    async fn look(&mut self, n: usize) -> Result<()> {
        let now = self.tx.db.committed();
        if self.read_at == now && self.rows.len() >= n {
            return Ok(());
        }
        // Others keep committing: read less ahead.
        self.want = if self.read_at == now { (self.want * 4).min(256) } else { n };
        self.read_at = now;
        self.own_at = self.tx.state.lock().writes.n;
        let i = &self.scan.index;
        self.rows = match self.scan.direction {
            Direction::Forward => self.tx.newest_rows(&self.at, &i.end, false, self.want.max(n)).await?,
            Direction::Backward => self.tx.newest_rows(&i.start, &self.at, true, self.want.max(n)).await?,
        };
        Ok(())
    }

    fn ask(&self, key: &Bytes, gap: Option<Cut>) -> Ask {
        Ask::Row { key: key.clone(), mode: self.scan.mode, gap, write: false }
    }

    /// A row somebody wrote and hasn't committed is in the way. True: it was skipped.
    async fn wait_for(&mut self, key: &Bytes) -> Result<bool> {
        // As last committed there is no such row.
        if self.scan.semi_consistent {
            return Ok(true);
        }
        let got = self.tx.lock(self.ask(key, None), self.scan.on_locked).await?;
        self.read_at = u64::MAX;
        if got == Some(true) && !self.tx.gaps() && self.tx.newest(key).await?.is_none() {
            self.tx.db.locks.lock().unlock(self.tx.id, key);
        }
        Ok(got.is_none())
    }

    /// The first row at hand is locked. Give it, unless it has changed meanwhile: `Err` then.
    async fn give(&mut self, key: Bytes, new: bool) -> Result<Result<LockedRow, ()>> {
        self.tx.see_newest();
        if self.read_at != self.tx.db.committed() {
            self.look(1).await?;
            if self.rows.front().is_none_or(|r| r.0 != key) {
                if new && !self.tx.gaps() {
                    self.tx.db.locks.lock().unlock(self.tx.id, &key);
                }
                return Ok(Err(()));
            }
        }
        let (key, mut value) = self.rows.pop_front().expect("it was just looked at");
        // The transaction may have changed it since the rows were read.
        if self.own_at != self.tx.state.lock().writes.n
            && let Some(v) = self.tx.own(&key).await?
        {
            value = v;
        }
        self.pass(&key);
        let Some(value) = self.tx.resolve(value).await? else { return Ok(Err(())) };
        self.current = Some((key.clone(), new));
        Ok(Ok(LockedRow { key, value, locked: true }))
    }

    fn pass(&mut self, key: &Bytes) {
        match self.scan.direction {
            Direction::Forward => {
                self.at = after(key);
                self.gap = Some((key.clone(), true));
            }
            Direction::Backward => self.at = key.clone(),
        }
        self.began = true;
    }

    /// Lock the first row at hand. `None`: go on with the next.
    async fn take(&mut self, key: Bytes, gap: Option<Cut>) -> Result<Option<LockedRow>> {
        let on = if self.scan.semi_consistent { OnLocked::SkipLocked } else { self.scan.on_locked };
        match self.tx.lock(self.ask(&key, gap), on).await? {
            Some(new) => Ok(self.give(key, new).await?.ok()),
            None => {
                let (_, value) = self.rows.pop_front().expect("it was just looked at");
                self.pass(&key);
                if !self.scan.semi_consistent {
                    return Ok(None);
                }
                self.current = Some((key.clone(), false));
                Ok(self.tx.resolve(value).await?.map(|value| LockedRow { key, value, locked: false }))
            }
        }
    }

    async fn forward(&mut self) -> Result<Option<LockedRow>> {
        let gaps = self.tx.gaps();
        loop {
            self.look(1).await?;
            let next = self.rows.front().map(|r| r.0.clone());
            let row = next.clone().filter(|k| *k < self.scan.range.to);
            let to = row.clone().unwrap_or_else(|| self.scan.range.to.clone());
            if let Some(theirs) = self.tx.others_between(&self.at, &to, false).await? {
                if self.wait_for(&theirs).await? {
                    self.pass(&theirs);
                }
                continue;
            }
            // Nothing fits between the start and a row that is there.
            let first = !self.began && row.as_ref() == Some(&self.scan.range.from);
            if gaps && self.gap.is_none() && !first {
                self.gap = Some(self.tx.gap_before(&self.scan.index, &self.scan.range.from).await?);
            }
            if let Some(key) = row {
                let gap = self.gap.clone().filter(|_| gaps && !first);
                if let Some(row) = self.take(key, gap).await? {
                    return Ok(Some(row));
                }
                continue;
            }
            // The gap after the last row, if the range goes on after it.
            let whole = matches!(&self.gap, Some((k, true)) if self.at == self.scan.range.to && after(k) == self.at);
            if gaps && !whole {
                let end = next.clone().unwrap_or_else(|| self.scan.index.end.clone());
                let end = self.tx.others_between(&self.scan.range.to, &end, false).await?.unwrap_or(end);
                let from = self.gap.clone().expect("it was found above");
                self.tx.db.locks.lock().lock_gap(self.tx.id, from, (end, false), self.scan.mode);
                // Nobody can insert there now; somebody may have just before.
                if self.read_at != self.tx.db.committed() {
                    self.look(1).await?;
                    if self.rows.front().map(|r| &r.0) != next.as_ref() {
                        continue;
                    }
                }
            }
            self.done = true;
            return Ok(None);
        }
    }

    async fn backward(&mut self) -> Result<Option<LockedRow>> {
        let gaps = self.tx.gaps();
        let index = self.scan.index.clone();
        loop {
            // The row before the next one is where its gap begins.
            self.look(2).await?;
            let next = self.rows.front().map(|r| r.0.clone());
            let from = next.as_ref().map_or_else(|| index.start.clone(), |k| after(k));
            if let Some(theirs) = self.tx.others_between(&from, &self.at, true).await? {
                if self.wait_for(&theirs).await? {
                    self.pass(&theirs);
                }
                continue;
            }
            if gaps && !self.began {
                // The gap above the first row.
                let to = &self.scan.range.to;
                let above = self.tx.newest_rows(to, &index.end, false, 1).await?.pop_front().map_or_else(|| index.end.clone(), |r| r.0);
                let above = self.tx.others_between(to, &above, false).await?.unwrap_or(above);
                let from = next.clone().map_or_else(|| (index.start.clone(), false), |k| (k, true));
                self.tx.db.locks.lock().lock_gap(self.tx.id, from, (above, false), self.scan.mode);
                self.began = true;
                continue;
            }
            let Some(key) = next else {
                self.done = true;
                return Ok(None);
            };
            let gap = if gaps {
                let before = self.rows.get(1).map(|r| r.0.clone());
                let from = before.as_ref().map_or_else(|| index.start.clone(), |k| after(k));
                let theirs = self.tx.others_between(&from, &key, true).await?;
                Some(theirs.or(before).map_or_else(|| (index.start.clone(), false), |k| (k, true)))
            } else {
                None
            };
            // InnoDB locks the row below the range too: it finds the end by looking at it.
            let below = key < self.scan.range.from;
            if let Some(row) = self.take(key, gap).await? {
                if below {
                    self.current = None;
                    self.done = true;
                    return Ok(None);
                }
                return Ok(Some(row));
            }
            if below {
                self.done = true;
                return Ok(None);
            }
        }
    }
}
