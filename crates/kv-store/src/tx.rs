//! Transactions: plain reads of a snapshot, locking reads of the newest rows, changes.

use crate::codec::{Large, Pieces, Value};
use crate::db::{DbInner, Held};
use crate::locks::{Answer, Ask, Cut, Free, TxId, Verdict};
use crate::mem::Row;
use crate::merge::{Head, Merge, NEWEST, Step};
use crate::room::{Aside, Counted, Ends, Grow, Reads, Wanted};
use crate::tree::{Commit, read_large};
use crate::writes::{self, Copied, Writes};
use crate::*;
use futures::{FutureExt, StreamExt};
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use hashbrown::HashSet;
use parking_lot::{Mutex, MutexGuard};
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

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

/// When little of the database's memory is left, a transaction goes to disk with so much of what it may
/// keep (256 KB of 8 MB).
const EARLY: usize = 32;
/// And with so much (64 KB) before it is refused for want of memory.
const AT_ONCE: usize = 128;

#[derive(Default)]
struct TxState {
    over: Option<Over>,
    snapshot: Option<Arc<Snapshot>>,
    /// Just before it was taken.
    snapshot_at: Option<Instant>,
    writes: Writes,
    /// They are committed.
    in_tree: bool,
    /// The memory `writes` takes.
    counted: Counted,
}

pub(crate) struct TxInner {
    pub db: Arc<DbInner>,
    id: TxId,
    isolation: Isolation,
    lock_wait_ms: AtomicU64,
    state: Mutex<TxState>,
    /// The newest commit it may know of: with every lock it's given it may depend on all commits
    /// until then, whether or not it reads the row, finds one, or finds none. Its snapshots have
    /// them, and what ends the transaction is only answered when they are stored: nobody has to
    /// find later that what they were told isn't so.
    saw: AtomicU64,
    /// Calls under way and [`InUse`]s held, and when the last one ended
    /// ([`crate::db::Store::now_ms`]).
    calls: AtomicUsize,
    used_ms: AtomicU64,
    tally: Arc<Tally>,
    grow: Option<Grow>,
    ends: Option<Ends>,
    wanted: Option<Wanted>,
    aside: Option<Aside>,
    reads: OnceLock<Reads>,
    /// It has locks or changes, or had its chance to wait before them.
    writes_began: AtomicBool,
    /// Its commit goes on by itself, also if nobody waits for it.
    commits: AtomicBool,
    /// [`Tx::grows`].
    grows: AtomicBool,
    /// What it said when this began.
    began: Used,
    /// Tables whose counters go with it, unless that was undone.
    counters: Mutex<Vec<u64>>,
}

/// From so many bytes on a value that is read is counted before it is, and read alone.
const COUNTED: usize = 256 << 10;

/// What came of asking for a lock.
enum Got {
    /// `new`: nothing was held there before.
    Lock { new: bool },
    /// Another transaction has it, and [`OnLocked::SkipLocked`].
    Skipped,
    /// Another transaction has written this key, where there was thought to be none.
    Theirs(Bytes),
    /// Something was committed there since it was read.
    Changed,
}

/// What a transaction had when it ended.
struct Had {
    writes: Writes,
    _counted: Counted,
}

struct Call<'a>(&'a TxInner);

impl Drop for Call<'_> {
    fn drop(&mut self) {
        self.0.used();
    }
}

/// Somebody uses the transaction, also between its calls: it isn't idle. For as long as a statement
/// runs, its last row on the way to the client included. Doesn't keep the [`Tx`] itself.
pub struct InUse(Arc<TxInner>);

impl Drop for InUse {
    fn drop(&mut self) {
        self.0.used();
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
            began: o.tally.used(),
            tally: o.tally,
            grow: o.grow,
            ends: o.ends,
            wanted: o.wanted,
            aside: o.aside,
            reads: o.reads.map_or_else(OnceLock::new, OnceLock::from),
            writes_began: AtomicBool::new(false),
            commits: AtomicBool::new(false),
            grows: AtomicBool::new(false),
            db,
            counters: Mutex::default(),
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

    /// A call or an [`InUse`] is over.
    fn used(&self) {
        self.used_ms.store(self.db.store.now_ms(), Relaxed);
        self.calls.fetch_sub(1, Release);
    }

    fn end(&self, how: Over) {
        self.end_if(how, || true);
    }

    fn end_if(&self, how: Over, now: impl FnOnce() -> bool) {
        if let Some(old) = self.over(how, now) {
            drop(old);
            self.let_go();
        }
    }

    /// From here on it is over, unless it was: what it had, for whoever called this to let go of, and then of its locks.
    fn over(&self, how: Over, now: impl FnOnce() -> bool) -> Option<Had> {
        // No call begins while this is held, and none after it.
        let mut st = self.state.lock();
        if st.over.is_some() || !now() {
            return None;
        }
        st.over = Some(how);
        st.snapshot = None;
        Some(Had { writes: std::mem::take(&mut st.writes), _counted: std::mem::take(&mut st.counted) })
    }

    /// It is over, or will be without anybody doing something for it: only what it had may be there yet.
    pub fn is_ending(&self) -> bool {
        self.commits.load(Acquire) || self.state.lock().over.is_some()
    }

    /// [`TxInner::end`] for who can wait: many rows are let go of on another thread, and the others have a turn here.
    /// It is over before the first wait, and if nobody waits to the end it gets there all the same.
    async fn finish(self: &Arc<Self>) {
        let Some(had) = self.over(Over::Finished, || true) else { return };
        let more = self.db.locks.lock().release(self.id);
        if !more && !had.writes.are_many() {
            drop(had);
            return self.gone();
        }
        /// Also done if that thread never comes to it.
        struct Rest(Arc<TxInner>, Option<Had>);
        impl Drop for Rest {
            fn drop(&mut self) {
                self.0.let_go();
                self.1 = None;
            }
        }
        let rest = Rest(self.clone(), Some(had));
        let _ = self.aside(move || drop(rest)).await;
    }

    /// Do it on a thread where nobody waits for a turn. It asks for none itself: others may be waiting for this one's locks.
    fn aside<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
        let aside = self.aside.clone();
        tokio::task::spawn_blocking(move || {
            let Some(Aside(does)) = aside else { return work() };
            let (mut work, mut done) = (Some(work), None);
            does(&mut || done = work.take().map(|w| w()));
            done.expect("it does what it's given")
        })
    }

    fn let_go(&self) {
        loop {
            let mut locks = self.db.locks.lock();
            let more = locks.release(self.id);
            MutexGuard::unlock_fair(locks);
            if !more {
                return self.gone();
            }
        }
    }

    /// Nothing is left of it.
    fn gone(&self) {
        self.db.txs.lock().remove(&self.id);
        let now = self.tally.used();
        self.db.count(Used { rows_read: now.rows_read - self.began.rows_read, rows_written: now.rows_written - self.began.rows_written, commits: 0 });
    }

    fn reads(&self, rows: usize) {
        self.tally.read.fetch_add(rows as u64, Relaxed);
    }

    /// Its commit is `lsn`. Not to be dropped before it was polled, or it would end as if it had none.
    async fn committed(self: &Arc<Self>, lsn: u64, held: Option<Held>) -> Result<Version> {
        // Others may go on with what it changed: their commits come after this one in the log. And both begin at once:
        // that it becomes visible doesn't depend on whether anybody waits here.
        let ((), stored) = tokio::join!(biased; self.finish(), self.db.stored_holding(lsn, held));
        stored?;
        self.db.count(Used { commits: 1, ..Used::default() });
        Ok(lsn)
    }

    pub fn end_if_idle(&self, since_ms: u64) {
        self.end_if(Over::Ended("it was idle for too long"), || self.calls.load(Acquire) == 0 && self.used_ms.load(Relaxed) < since_ms);
    }

    /// Its locks reach to the gaps between rows.
    fn gaps(&self) -> bool {
        matches!(self.isolation, Isolation::RepeatableRead | Isolation::Serializable)
    }

    /// Before its first lock or change it waits while storage is behind. Later it doesn't: others may be waiting for it.
    async fn begins_to_write(&self) -> Result<()> {
        if self.writes_began.load(Relaxed) {
            return Ok(());
        }
        tokio::select! {
            biased;
            r = self.db.room_to_begin() => r?,
            why = self.ended() => return Err(Error::Statement(why)),
        }
        self.writes_began.store(true, Relaxed);
        Ok(())
    }

    /// Whether somebody waits for a lock of its, or for something else that its session has.
    pub fn holds_somebody_up(&self) -> bool {
        self.db.locks.lock().is_wanted(self.id) || self.wanted.as_ref().is_some_and(|w| (w.0)())
    }

    /// Its statement is to end while it waits, and with what.
    pub async fn ended(&self) -> Box<dyn std::error::Error + Send + Sync> {
        match &self.ends {
            Some(ends) => (ends.0)().await,
            None => std::future::pending().await,
        }
    }

    async fn lock(&self, ask: Ask, on_locked: OnLocked) -> Result<Got> {
        self.lock_as_read(ask, on_locked, NEWEST).await
    }

    /// `read_at`: the last commit when the rows were read that `ask` relies on.
    async fn lock_as_read(&self, ask: Ask, on_locked: OnLocked, read_at: u64) -> Result<Got> {
        if on_locked == OnLocked::Wait {
            self.begins_to_write().await?;
        }
        let mut spills = None;
        let answer = loop {
            {
                let mut locks = self.db.locks.lock();
                if self.db.committed() > read_at {
                    let tree = self.db.tree();
                    if ask.relies_on().iter().flatten().any(|(from, to)| tree.changed_since(from, to, read_at)) {
                        return Ok(Got::Changed);
                    }
                }
                match locks.ask(self.id, ask.clone(), on_locked == OnLocked::Wait, spills, self.grow.as_ref()) {
                    Answer::Again => {}
                    a => break a,
                }
            }
            let (n, spillers) = self.db.locks.lock().spillers(self.id);
            spills = Some(n);
            for id in spillers {
                let Some(other) = self.db.tx(id) else { continue };
                let runs = other.state.lock().writes.runs.clone();
                for key in on_disk(&runs, &ask).await? {
                    self.db.locks.lock().hold_for(id, &key);
                }
            }
        };
        let told = match answer {
            Answer::Now(v) => return self.told(v).await,
            Answer::Theirs(key) => return Ok(Got::Theirs(key)),
            Answer::Locked if on_locked == OnLocked::SkipLocked => return Ok(Got::Skipped),
            Answer::Locked => return Err(Error::NoWait),
            Answer::TooMany => return Err(Error::TooManyLocks),
            Answer::NoMemory(full) => return Err(Error::NoMemory(full)),
            Answer::Wait(told) => told,
            Answer::Again => unreachable!("asked again above"),
        };
        let mut w = Waiting { tx: self, told: Some(told) };
        let wait = Duration::from_millis(self.lock_wait_ms.load(Relaxed));
        let heard = tokio::select! {
            biased;
            v = w.told.as_mut().expect("it was just put there") => Ok(v),
            why = self.ended() => Err(Error::Statement(why)),
            () = tokio::time::sleep(wait) => Err(Error::LockWaitTimeout),
        };
        let verdict = match heard {
            Ok(v) => {
                w.told = None;
                v.unwrap_or(Verdict::Gone)
            }
            Err(why) => w.leave().ok_or(why)?,
        };
        self.told(verdict).await
    }

    async fn get_locked(self: &Arc<Self>, index: &Span, key: &[u8], mode: LockMode, on_locked: OnLocked) -> Result<Option<Bytes>> {
        self.reads(1);
        let key = Bytes::copy_from_slice(key);
        let before = self.db.committed();
        let found = self.newest(&key).await?;
        if found.is_some() {
            let ask = Ask::Row { key: key.clone(), mode, gap: None, write: false, free: None };
            if let Got::Skipped = self.lock(ask, on_locked).await? {
                return Ok(None);
            }
            if self.db.committed() == before {
                return Ok(found);
            }
            if let Some(v) = self.newest(&key).await? {
                return Ok(Some(v));
            }
            self.unlock(&key);
        }
        let scan = LockScan { index: index.clone(), range: KeyRange::point(key), direction: Direction::Forward, mode, on_locked, semi_consistent: false };
        Ok(LockCursor::new(self.clone(), scan).step().await?.map(|r| r.value))
    }

    /// A read lets go of a row it has locked, which turned out not to be one, or not to be wanted: at READ COMMITTED
    /// and READ UNCOMMITTED ([`crate::locks::Locks::unlock`]). At the other levels it stays, as in InnoDB.
    fn unlock(&self, key: &Bytes) {
        if !self.gaps() {
            self.db.locks.lock().unlock(self.id, key);
        }
    }

    async fn told(&self, v: Verdict) -> Result<Got> {
        match v {
            Verdict::Granted { new } => {
                // (Also one that didn't wait for it, as SKIP LOCKED: from here on somebody may wait for this one.)
                self.writes_began.store(true, Relaxed);
                self.saw.fetch_max(self.db.committed(), AcqRel);
                Ok(Got::Lock { new })
            }
            Verdict::Deadlock => {
                self.end(Over::Deadlock);
                self.settle().await?;
                Err(Error::Deadlock)
            }
            Verdict::Gone => Err(self.db.gone_error()),
        }
    }

    /// The transaction is over: wait until what it saw is stored. [`Error::Gone`]: it may never be,
    /// and nothing that was found in it may be told.
    async fn settle(&self) -> Result<()> {
        let saw = self.saw.load(Acquire);
        if saw > self.db.visible() { self.db.stored(saw).await } else { Ok(()) }
    }

    /// What the database gets larger by once this commits: nothing any more if it has.
    pub fn changed_bytes(&self) -> u64 {
        let st = self.state.lock();
        if st.in_tree { 0 } else { st.writes.row_bytes() }
    }

    /// Its changes count as the database's from here on, though it has them for a moment yet.
    pub fn is_in_tree(&self) {
        self.state.lock().in_tree = true;
    }

    pub fn spilled(&self) -> u64 {
        self.state.lock().writes.disk_bytes()
    }

    /// Its own change of `key`, for `reader`: itself, or another that reads what isn't committed.
    async fn own(&self, key: &[u8], reader: &TxInner) -> Result<Option<Value>> {
        let (here, runs, undone) = {
            let st = self.state.lock();
            (st.writes.get(key), st.writes.runs.clone(), st.writes.undone.clone())
        };
        let found = match here {
            None if runs.is_empty() => return Ok(None),
            None => writes::get_on_disk(&runs, &undone, key).await?,
            v => v,
        };
        Ok(match found {
            // Now, while `runs` keep its file: whose transaction it is may end at any moment.
            Some(Value::Large(l)) => Some(Value::Put(reader.large(&l).await?)),
            v => v,
        })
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

    /// Room for what is about to be read, until whoever asked for it has it and counts it.
    fn room_to_read(&self, bytes: usize) -> Result<Option<Box<dyn Send + Sync>>> {
        match self.reads.get() {
            Some(r) if bytes >= COUNTED => (r.0)(bytes).map(Some).map_err(Error::Statement),
            _ => Ok(None),
        }
    }

    async fn large(&self, l: &Large) -> Result<Bytes> {
        let _room = self.room_to_read(l.room())?;
        Ok(read_large(&self.db.store.cache, l).await?)
    }

    async fn resolve(&self, v: Value) -> Result<Option<Bytes>> {
        Ok(match v {
            Value::Put(b) => Some(b),
            Value::Large(l) => Some(self.large(&l).await?),
            Value::Delete => None,
        })
    }

    /// The newest row of `key`: its own, or the last committed.
    async fn newest(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let v = match self.own(key, self).await? {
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

    /// Where the gap before `key` begins: after the row before it. (What isn't committed there the
    /// lock table knows, when the gap is locked.)
    async fn gap_before(self: &Arc<Self>, index: &Span, key: &Bytes) -> Result<Cut> {
        let row = self.newest_rows(&index.start, key, true, 1).await?.pop_front();
        Ok(row.map_or_else(|| (index.start.clone(), false), |r| (r.0, true)))
    }

    /// A row as the transaction keeps it. One that is larger than what it may keep in memory, or for which there is no
    /// room now, goes to disk from its pieces, and is never there as a whole.
    async fn made(&self, value: Pieces) -> Result<Value> {
        let (size, options) = (value.size(), &self.db.store.options);
        if options.spill_dir.is_none() || value.0.len() == 1 && size <= options.tx_memory {
            return Ok(Value::Put(value.joined()));
        }
        {
            // (Smaller ones go to disk together with others, or there would be a file for each.)
            let mut st = self.state.lock();
            let all = st.writes.bytes() + size;
            let here = all < options.tx_memory || size <= options.tx_memory / 2;
            // Counted before it is made; the write finds that it is.
            if here && st.counted.grow(self.db.room.get(), self.grow.as_ref(), all).is_ok() {
                return Ok(Value::Put(value.joined()));
            }
        }
        self.may_spill(size as u64)?;
        let _room = self.db.store.work.spill(options.tx_memory).await;
        writes::spill_value(self.db.store.clone(), value).await
    }

    /// So many bytes more go to disk, as far as that is known before they are packed.
    fn may_spill(&self, bytes: u64) -> Result<()> {
        let options = &self.db.store.options;
        if self.db.spilled() + bytes > options.spill_bytes {
            return Err(Error::TooLarge(options.spill_bytes));
        }
        if self.db.store.cache.spilled.load(Relaxed) + bytes > options.spill_bytes_all {
            return Err(Error::NoRoom);
        }
        Ok(())
    }

    async fn write(self: &Arc<Self>, key: Bytes, value: Value) -> Result<()> {
        self.tally.written.fetch_add(1, Relaxed);
        let options = &self.db.store.options;
        let more = (key.len() + value.size()) as u64 + writes::beside(&value);
        let bytes = {
            let mut st = self.state.lock();
            st.writes.put(key, value);
            let bytes = st.writes.bytes();
            // Many transactions, each smaller than it may be, are too much together.
            let may = |part| options.spill_dir.is_some() && bytes >= options.tx_memory / part;
            let spills = match st.counted.grow(self.db.room.get(), self.grow.as_ref(), bytes) {
                Ok(short) => short && may(EARLY),
                Err(_) if may(AT_ONCE) => true,
                Err(full) => return Err(Error::NoMemory(full)),
            };
            (bytes > options.tx_memory || spills).then_some(bytes as u64)
        };
        if !self.db.has_room(more, self.grows.load(Relaxed)) {
            return Err(Error::Full);
        }
        let Some(bytes) = bytes else { return Ok(()) };
        if options.spill_dir.is_none() {
            return Err(Error::TooLarge(options.tx_memory as u64));
        }
        self.may_spill(bytes)?;
        // All that takes as long as there are rows is done on another thread: here it would hold everybody up.
        let (at, keys, run) = {
            let _room = self.db.store.work.spill(options.tx_memory.max(1)).await;
            let tx = self.clone();
            let packed = self.aside(move || {
                let (at, rows) = tx.copied(Copied::for_a_file());
                let keys: HashSet<Bytes> = rows.iter().map(|r| r.0.clone()).collect();
                writes::spill(&tx.db.store, &rows).map(|run| (at, keys, run))
            });
            packed.await.map_err(anyhow::Error::from)??
        };
        let (runs, undone, old) = {
            let mut st = self.state.lock();
            if st.writes.at() != at {
                // Not one statement at a time, against the rules: the rows are still in memory.
                return Ok(());
            }
            // (Counted until they are gone.)
            let old = (st.writes.spilled(run), std::mem::take(&mut st.counted));
            (st.writes.runs.clone(), st.writes.undone.clone(), old)
        };
        // If nobody waits for this any more it goes on, and may: from here on the files have those keys for as long as
        // the transaction lasts.
        let (db, id) = (self.db.clone(), self.id);
        let forgotten = self.aside(move || {
            drop(old);
            let mut left = usize::MAX;
            while left > 0 {
                let mut locks = db.locks.lock();
                left = locks.forget_written(id, &keys, left);
                MutexGuard::unlock_fair(locks);
            }
        });
        forgotten.await.map_err(anyhow::Error::from)?;
        if let Some((from, times)) = writes::to_merge(&runs) {
            let merged = writes::merge(&self.db.store, &runs[from..], &undone).await?;
            let mut st = self.state.lock();
            st.writes.runs.truncate(from);
            st.writes.runs.push((times, merged));
            st.writes.moves += 1;
        }
        Ok(())
    }

    /// What it has in memory, and when that was. Never keeps others from `state` for long.
    fn copied(&self, mut rows: Copied) -> ((u64, u64), Vec<Row>) {
        let at = self.state.lock().writes.at();
        loop {
            let st = self.state.lock();
            let more = st.writes.copy(&mut rows);
            MutexGuard::unlock_fair(st);
            if !more {
                return (at, rows.sorted());
            }
        }
    }

    fn snapshot(&self) -> Arc<Snapshot> {
        let mut st = self.state.lock();
        if st.snapshot.is_none() {
            st.snapshot_at = Some(Instant::now());
        }
        st.snapshot.get_or_insert_with(|| self.db.snapshot(self.saw.load(Acquire))).clone()
    }
}

/// The keys files have of those `ask` is about: what it wants to lock, and what is in its way.
async fn on_disk(runs: &[(u32, crate::merge::Run)], ask: &Ask) -> Result<Vec<Bytes>> {
    let mut out = Vec::new();
    let mut between = async |from: &Bytes, to: &Bytes, last| -> Result<()> {
        out.extend(writes::on_disk_between(runs, from, to, last).await?);
        Ok(())
    };
    match ask {
        Ask::Row { key, gap, free, .. } => {
            between(key, &after(key), false).await?;
            if let Some(f) = free {
                between(&f.from, &f.to, f.last).await?;
            }
            if let Some(((from, _), _)) = gap {
                between(from, key, true).await?;
            }
        }
        Ask::Gap { free, from, to, .. } => {
            between(&free.from, &free.to, free.last).await?;
            between(&free.to, to, false).await?;
            if let Some((from, _)) = from {
                between(from, &free.from, true).await?;
            }
        }
        Ask::Insert { key } => between(key, &after(key), false).await?,
        Ask::Table { .. } => {}
    }
    Ok(out)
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

    /// Whether another transaction waits for a lock of this one now.
    pub fn is_wanted(&self) -> bool {
        self.0.db.locks.lock().is_wanted(self.0.id)
    }

    pub fn isolation(&self) -> Isolation {
        self.0.isolation
    }

    /// While what this returns is held, the transaction isn't idle ([`StoreOptions::tx_idle`]): for a
    /// statement, which may sleep, sort, or wait for its client. [`Error::Ended`] if it was idle for
    /// too long before.
    pub fn in_use(&self) -> Result<InUse> {
        // The call goes on as the guard.
        std::mem::forget(self.0.call()?);
        Ok(InUse(self.0.clone()))
    }

    /// Whether every commit it may know of by its locks is stored: what it read is certain then. Never waits.
    pub fn is_certain(&self) -> bool {
        self.0.saw.load(Acquire) <= self.0.db.visible()
    }

    /// Returns once that is so. [`Error::Gone`]: it may never be, and nothing it read may be told.
    pub async fn certain(&self) -> Result<()> {
        self.0.settle().await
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

    /// Whether what it changes from now on is held to what the database may be ([`crate::Db::may_grow`]); it isn't until this is said.
    /// Returns what was said before.
    pub fn grows(&self, yes: bool) -> bool {
        self.0.grows.swap(yes, Relaxed)
    }

    /// Undo every change made since. As in InnoDB, locks stay.
    pub fn rollback_to(&self, to: Savepoint) -> Result<()> {
        let _call = self.0.call()?;
        let mut st = self.0.state.lock();
        st.writes.rollback_to(to.0);
        let left = st.writes.bytes();
        st.counted.shrink(left);
        Ok(())
    }

    /// `START TRANSACTION WITH CONSISTENT SNAPSHOT`. Otherwise REPEATABLE READ's snapshot is
    /// taken by the first plain read.
    pub fn take_snapshot(&self) -> Result<()> {
        let _call = self.0.call()?;
        self.0.snapshot();
        Ok(())
    }

    /// When the snapshot that plain reads see was taken, if there is one.
    pub fn snapshot_at(&self) -> Option<Instant> {
        let st = self.0.state.lock();
        st.snapshot.as_ref().and(st.snapshot_at)
    }

    /// A plain (consistent) read. At SERIALIZABLE a SELECT outside autocommit is a
    /// [`LockMode::Shared`] scan instead: the engine asks for that.
    pub async fn get(&self, key: &[u8]) -> Result<Option<Bytes>> {
        let _call = self.0.call()?;
        self.0.reads(1);
        self.get_plain(key).await
    }

    async fn get_plain(&self, key: &[u8]) -> Result<Option<Bytes>> {
        match self.find_plain(key).await? {
            Some(v) => self.0.resolve(v).await,
            None => Ok(None),
        }
    }

    async fn find_plain(&self, key: &[u8]) -> Result<Option<Value>> {
        let tx = &self.0;
        let mut v = tx.own(key, tx).await?;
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
        Ok(v)
    }

    /// The row, unless it is so large that whoever reads several takes one after the other.
    async fn find_small(&self, key: &[u8]) -> Result<Result<Option<Bytes>, Large>> {
        match self.find_plain(key).await? {
            Some(Value::Large(l)) if l.raw as usize >= COUNTED => Ok(Err(l)),
            Some(v) => self.0.resolve(v).await.map(Ok),
            None => Ok(Ok(None)),
        }
    }

    async fn get_uncommitted(&self, key: &[u8]) -> Result<Option<Value>> {
        let tx = &self.0;
        let (writer, spillers) = {
            let l = tx.db.locks.lock();
            (l.writer(key), l.spillers(tx.id).1)
        };
        for other in writer.into_iter().chain(spillers).filter_map(|id| tx.db.tx(id)) {
            if let Some(v) = other.own(key, tx).await? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// [`TxOptions::reads`], for one that was begun without.
    pub fn reads_with(&self, reads: Reads) {
        _ = self.0.reads.set(reads);
    }

    /// The rows of `keys`, in their order, read together.
    pub async fn multi_get(&self, keys: &[Bytes]) -> Result<Vec<Option<Bytes>>> {
        self.multi_get_some(keys, usize::MAX).await
    }

    /// The same of the first of them, at least one: no more once there are `most` bytes.
    pub async fn multi_get_some(&self, keys: &[Bytes], most: usize) -> Result<Vec<Option<Bytes>>> {
        let _call = self.0.call()?;
        self.0.reads(keys.len());
        // Not `stream::iter(keys).map(…)`: a closure over borrowed keys that lives over an await keeps the
        // compiler from seeing that this future is `Send`, and the engine's sessions are spawned.
        let mut rows = FuturesOrdered::<BoxFuture<'_, Result<Result<Option<Bytes>, Large>>>>::new();
        let mut keys = keys.iter();
        let mut out = Vec::with_capacity(keys.len());
        let (mut bytes, mut done) = (0, VecDeque::new());
        while bytes < most {
            while done.is_empty() && rows.len() < 32 {
                let Some(k) = keys.next() else { break };
                rows.push_back(Box::pin(self.find_small(k)));
            }
            let Some(r) = (match done.pop_front() {
                Some(r) => Some(r),
                None => rows.next().await,
            }) else {
                break;
            };
            let row = match r? {
                Err(l) => {
                    // The reads that have begun come to their end first. This one may wait for memory, and others for a block that
                    // one of those is fetching: also whoever has the memory.
                    while let Some(r) = rows.next().await {
                        done.push_back(r);
                    }
                    Some(self.0.large(&l).await?)
                }
                Ok(row) => row,
            };
            bytes += row.as_ref().map_or(0, Bytes::len);
            out.push(row);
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
        // (Rarely any: a dropped table isn't read.)
        let drops: Vec<_> = tree.drops.iter().filter(|d| d.from < range.to && range.from < d.to).cloned().collect();
        let mut heads = Vec::new();
        if range.from < range.to {
            heads = tree.heads(&range.from, &range.to, backward, rows, window);
            if tx.isolation == Isolation::ReadUncommitted {
                let others: Vec<_> = tx.db.txs.lock().iter().filter(|(id, _)| **id != tx.id).filter_map(|(_, t)| t.upgrade()).collect();
                others.iter().for_each(|o| o.own_heads(&range.from, &range.to, backward, rows, window, &mut heads));
            }
        }
        let committed = heads.len();
        let moves = tx.state.lock().writes.moves;
        if range.from < range.to {
            tx.own_heads(&range.from, &range.to, backward, rows, window, &mut heads);
        }
        let own = (heads.len() > committed).then_some(Own { first: committed, moves, range, backward });
        Ok(Cursor { tx: tx.clone(), _snapshot: snapshot, at, drops, merge: Merge::new(heads, backward), own, keys_only: options.keys_only, next: options.limit_hint })
    }

    /// A locking read. Nothing is locked until the cursor is moved.
    pub fn scan_locked(&self, scan: LockScan) -> Result<LockCursor> {
        let _call = self.0.call()?;
        Ok(LockCursor::new(self.0.clone(), scan))
    }

    /// The newest row of one whole key of a unique index, locked; without a row its gap is.
    /// [`OnLocked::SkipLocked`] answers `None` for a locked row too.
    pub async fn get_locked(&self, index: &Span, key: &[u8], mode: LockMode, on_locked: OnLocked) -> Result<Option<Bytes>> {
        let _call = self.0.call()?;
        self.0.get_locked(index, key, mode, on_locked).await
    }

    /// Insert a row or an index entry whose key must be new. An existing row is locked as
    /// `duplicate` says. Waits for a transaction that has locked the gap, or has written the key
    /// and isn't over.
    pub async fn insert(&self, index: &Span, key: Bytes, value: Bytes, duplicate: DuplicateLock) -> Result<Inserted> {
        self.insert_pieces(index, key, value.into(), duplicate).await
    }

    /// The same of a row in pieces. A large one isn't put together in memory.
    pub async fn insert_pieces(&self, index: &Span, key: Bytes, value: Pieces, duplicate: DuplicateLock) -> Result<Inserted> {
        let tx = &self.0;
        let _call = tx.call()?;
        let own = tx.own(&key, tx).await?;
        if let Some(v) = &own
            && let Some(row) = tx.resolve(v.clone()).await?
        {
            return Ok(Inserted::Duplicate(row));
        }
        loop {
            // Not its own, deleted: see whether there is a row, or somebody is making one.
            let before = tx.db.committed();
            if own.is_none() {
                let theirs = tx.db.locks.lock().held_by_other(tx.id, &key);
                if theirs || tx.db.tree().get(&key, NEWEST).await?.is_some() {
                    let gap = if duplicate.gap { Some((tx.gap_before(index, &key).await?, (key.clone(), true))) } else { None };
                    let ask = Ask::Row { key: key.clone(), mode: duplicate.mode, gap, write: false, free: None };
                    if let Got::Changed = tx.lock_as_read(ask, OnLocked::Wait, before).await? {
                        continue;
                    }
                    if let Some(row) = tx.newest(&key).await? {
                        return Ok(Inserted::Duplicate(row));
                    }
                }
            }
            let got = tx.lock(Ask::Insert { key: key.clone() }, OnLocked::Wait).await?;
            if own.is_none() && tx.db.committed() != before && tx.newest(&key).await?.is_some() {
                // Somebody was faster. Again, to lock that row as it should be.
                tx.db.locks.lock().uninsert(tx.id, &key, matches!(got, Got::Lock { new: true }));
                continue;
            }
            let value = tx.made(value).await?;
            tx.write(key, value).await?;
            return Ok(Inserted::Yes);
        }
    }

    /// Change the row of a key that has one (it is locked if it isn't yet).
    pub async fn update(&self, key: Bytes, value: Bytes) -> Result<()> {
        self.change(key, Some(value.into())).await
    }

    pub async fn update_pieces(&self, key: Bytes, value: Pieces) -> Result<()> {
        self.change(key, Some(value)).await
    }

    pub async fn delete(&self, key: Bytes) -> Result<()> {
        self.change(key, None).await
    }

    async fn change(&self, key: Bytes, value: Option<Pieces>) -> Result<()> {
        let _call = self.0.call()?;
        self.0.lock(Ask::Row { key: key.clone(), mode: LockMode::Exclusive, gap: None, write: true, free: None }, OnLocked::Wait).await?;
        let value = match value {
            Some(v) => self.0.made(v).await?,
            None => Value::Delete,
        };
        self.0.write(key, value).await
    }

    /// Write without a lock: into a table or index nobody else can see yet (CREATE INDEX, a
    /// copying ALTER TABLE, the engine's catalog under its own lock).
    pub async fn load(&self, key: Bytes, value: Option<Bytes>) -> Result<()> {
        self.load_pieces(key, value.map(Into::into)).await
    }

    pub async fn load_pieces(&self, key: Bytes, value: Option<Pieces>) -> Result<()> {
        let _call = self.0.call()?;
        self.0.begins_to_write().await?;
        let value = match value {
            Some(v) => self.0.made(v).await?,
            None => Value::Delete,
        };
        self.0.write(key, value).await
    }

    /// The table's AUTO_INCREMENT counter goes at commit, with whatever is done later with a
    /// [`crate::Counter`] that somebody still has. The table's id isn't used again.
    pub async fn drop_counter(&self, table: u64) -> Result<()> {
        let _call = self.0.call()?;
        self.0.counters.lock().push(table);
        self.0.write(crate::db::counter_key(table), Value::Delete).await
    }

    /// Drop every row of an index at commit, whatever its size (DROP and TRUNCATE TABLE), those too
    /// that this transaction wrote before; until then it still reads them. Nobody else uses the
    /// index, and its keys aren't used again: a truncated table gets a new prefix.
    pub fn drop_range(&self, index: &Span) -> Result<()> {
        let _call = self.0.call()?;
        let mut st = self.0.state.lock();
        st.writes.n += 1;
        let n = st.writes.n;
        st.writes.drops.push((n, index.start.clone(), index.end.clone()));
        Ok(())
    }

    pub async fn lock_table(&self, table: u64, mode: TableLock, on_locked: OnLocked) -> Result<()> {
        let _call = self.0.call()?;
        match self.0.lock(Ask::Table { id: table, mode }, on_locked).await? {
            Got::Skipped => Err(Error::NoWait),
            _ => Ok(()),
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
        self.commit_holding(()).await
    }

    /// The same, and `held` is there until that's decided: also if nobody waits for this any more, while the commit goes on. For
    /// what keeps those away who would take a snapshot without it (the names of its tables).
    pub async fn commit_holding(self, held: impl Send + 'static) -> Result<Version> {
        let tx = self.0.clone();
        let mut held: Option<Held> = Some(Box::new(held));
        match self.commit_it(&mut held).await {
            // That it failed, or that there was nothing to commit any more, is an answer too.
            // (If what it saw is lost, `Gone` takes the error's place, which leaves open whether this commit is stored. It isn't:
            // that is too careful then, and never wrong.)
            Err(e) if !matches!(e, Error::Gone(_)) => {
                tx.finish().await;
                tx.settle().await?;
                Err(e)
            }
            r => r,
        }
    }

    async fn commit_it(self, held: &mut Option<Held>) -> Result<Version> {
        let tx = self.0.clone();
        let call = tx.call()?;
        let db = tx.db.clone();
        if !self.has_writes() {
            drop(call);
            tx.finish().await;
            tx.settle().await?;
            return Ok(db.visible());
        }
        let began = tokio::time::Instant::now();
        tx.log_to_commit(began).await?;
        // What goes into the log goes into memory too. (A large one is in tables from the start.)
        let bytes = {
            let st = tx.state.lock();
            (st.writes.runs.is_empty() && st.writes.beside == 0).then(|| st.writes.bytes())
        };
        let room = match bytes {
            Some(n) => Some(tx.room_to_commit(n, began).await?),
            None => None,
        };
        let mut counters = std::mem::take(&mut *tx.counters.lock());
        for i in (0..counters.len()).rev() {
            // Undone since, with its statement.
            if !matches!(tx.own(&crate::db::counter_key(counters[i]), &tx).await?, Some(Value::Delete)) {
                counters.swap_remove(i);
            }
        }
        let (many, rows, drops) = {
            let mut st = tx.state.lock();
            let many = st.writes.are_many();
            let rows = (bytes.is_some() && !many).then(|| st.writes.take_rows());
            (many, rows, std::mem::take(&mut st.writes.drops))
        };
        let ranges = drops.iter().map(|d| (d.1.clone(), d.2.clone())).collect();
        if many && let Some(room) = room {
            // As below, but not here: it would hold everybody up.
            let all = tx.clone();
            return self.commit_by_itself(held, async move {
                let _call = all.call()?;
                let from = all.clone();
                let append = move || {
                    // (They stay in the transaction too until it is over, for who reads what isn't committed.)
                    let rows = from.copied(Copied::for_the_log()).1.into_iter();
                    let rows = rows.filter(|(k, n, _)| !writes::dropped(&drops, k, *n)).map(|(k, _, v)| (k, v)).collect();
                    let commit = Commit { rows, drops: ranges, tables: Vec::new() };
                    from.db.append(&commit.pieces()?, commit.rows, commit.drops, &counters, room, &from)
                };
                let lsn = all.aside(append).await.expect("a commit broke off")?;
                let counted = std::mem::take(&mut all.state.lock().counted);
                Ok((lsn, counted))
            })
            .await;
        }
        let Some(rows) = rows else {
            let all = tx.clone();
            return self.commit_by_itself(held, async move {
                let _call = all.call()?;
                let heads = {
                    let end = all.state.lock().writes.end();
                    let mut heads = Vec::new();
                    all.own_heads(&Bytes::new(), &end, false, 1024, 64, &mut heads);
                    heads
                };
                let (bytes, largest) = all.state.lock().writes.table_bytes();
                let tables = all.db.write_unversioned(heads, bytes, largest, &drops).await?;
                Ok((all.db.commit_tables(tables, ranges, &counters, &all).await?, Counted::default()))
            })
            .await;
        };
        let lsn = {
            // Its encoding goes before the wait for storage.
            let commit = Commit { rows, drops: ranges, tables: Vec::new() };
            let body = commit.pieces()?;
            db.append(&body, commit.rows, commit.drops, &counters, room.expect("its rows are in memory"), &tx)?
        };
        // The log has them in memory until they are stored.
        let _counted = std::mem::take(&mut tx.state.lock().counted);
        drop(call);
        tx.committed(lsn, held.take()).await
    }

    /// Commit with `how`, in a task: it goes on also if nobody waits for it any more. `held` stays until it's over.
    async fn commit_by_itself(self, held: &mut Option<Held>, how: impl Future<Output = Result<(u64, Counted)>> + Send + 'static) -> Result<Version> {
        let (tx, mut held) = (self.0.clone(), held.take());
        let db = tx.db.clone();
        tx.commits.store(true, Release);
        let task = tokio::spawn(async move {
            let done = AssertUnwindSafe(async {
                let (lsn, _counted) = how.await?;
                tx.committed(lsn, held.take()).await
            });
            // It broke off, nobody knows where: then so does the database, before anybody has the locks.
            let r = done.catch_unwind().await.unwrap_or_else(|_| Err(tx.db.fail("a large commit broke off")));
            drop(self);
            drop(held);
            r
        });
        task.await.unwrap_or_else(|e| Err(db.fail(&format!("a large commit: {e}"))))
    }

    /// Undone, and its locks gone, at once, also if this isn't waited for. Returns when what the
    /// transaction saw is stored: a statement may have failed because of a row (a duplicate) that
    /// isn't yet, and whoever is told so has to find it. [`Error::Gone`]: that row may be lost, so
    /// this has to be the answer, not what the statement found.
    pub async fn rollback(self) -> Result<()> {
        self.0.finish().await;
        self.0.settle().await
    }
}

/// A plain read of a range, in batches.
pub struct Cursor {
    tx: Arc<TxInner>,
    _snapshot: Option<Arc<Snapshot>>,
    at: u64,
    drops: Vec<crate::merge::Dropped>,
    merge: Merge,
    own: Option<Own>,
    keys_only: bool,
    /// Rows wanted next, if that was said.
    next: usize,
}

/// What a cursor needs to find its transaction's own changes again after they moved.
struct Own {
    /// The first of their heads.
    first: usize,
    /// [`Writes::moves`] when they were looked up.
    moves: u64,
    /// Not passed yet.
    range: KeyRange,
    backward: bool,
}

impl Cursor {
    /// The next rows, at least one; an empty batch is the end. After an error the cursor is of no
    /// more use.
    pub async fn next_batch(&mut self) -> Result<Batch> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        if let Some(own) = &mut self.own {
            let moves = tx.state.lock().writes.moves;
            if own.moves != moves {
                own.moves = moves;
                let mut heads = Vec::new();
                tx.own_heads(&own.range.from, &own.range.to, own.backward, 256, 8, &mut heads);
                self.merge.replace(own.first, heads);
            }
        }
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
        let _room = tx.room_to_read(large.iter().map(|(_, l)| l.room()).sum())?;
        let read = futures::future::try_join_all(large.iter().map(|(_, l)| read_large(&tx.db.store.cache, l))).await?;
        for ((i, _), v) in large.iter().zip(read) {
            batch.values[*i] = v;
        }
        tx.reads(batch.len());
        if let (Some(own), false) = (&mut self.own, batch.is_empty()) {
            let last = batch.key(batch.len() - 1);
            if own.backward { own.range.to = Bytes::copy_from_slice(last) } else { own.range.from = after(last) }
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
    /// The row passed last, where the gap before the next one begins (forward).
    gap: Option<Cut>,
    /// Rows to come, as of commit `read_at` and the transaction's change `own_at`.
    rows: VecDeque<(Bytes, Value)>,
    read_at: u64,
    own_at: u64,
    want: usize,
    began: bool,
    done: bool,
    /// The row passed last was skipped.
    skipped: bool,
    /// The row given last, and whether it was locked.
    current: Option<(Bytes, bool)>,
    /// If that is an index entry, its row, if that was locked too ([`LockCursor::lock_row`]).
    row: Option<Bytes>,
}

impl LockCursor {
    fn new(tx: Arc<TxInner>, scan: LockScan) -> Self {
        let backward = scan.direction == Direction::Backward;
        let at = if backward { scan.range.to.clone() } else { scan.range.from.clone() };
        let done = scan.range.from >= scan.range.to;
        Self { tx, scan, at, gap: None, rows: VecDeque::new(), read_at: 0, own_at: 0, want: 1, began: false, done, skipped: false, current: None, row: None }
    }

    pub async fn next(&mut self) -> Result<Option<LockedRow>> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        let row = self.step().await?;
        tx.reads(row.is_some() as usize);
        Ok(row)
    }

    /// The entry given last is of the row `key` of the table's own `index`: that one as it is now, locked as this
    /// cursor locks. `None`: it's gone, or was skipped, and the entry is let go of.
    pub async fn lock_row(&mut self, index: &Span, key: &[u8]) -> Result<Option<Bytes>> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        let row = tx.get_locked(index, key, self.scan.mode, self.scan.on_locked).await?;
        match row {
            Some(_) => self.row = Some(Bytes::copy_from_slice(key)),
            None => self.release_current(),
        }
        Ok(row)
    }

    /// The row given last doesn't match: at READ COMMITTED and READ UNCOMMITTED its lock goes, and that of the row
    /// behind it, if the transaction has no other reason for them. At the other levels they stay, as in InnoDB.
    pub fn release_current(&mut self) {
        let given = self.current.take().and_then(|(key, locked)| locked.then_some(key));
        self.row.take().into_iter().chain(given).for_each(|key| self.tx.unlock(&key));
    }

    /// Lock the row that was given unlocked ([`LockScan::semi_consistent`]), waiting for it, and
    /// read it again. `None`: it's gone.
    pub async fn lock_current(&mut self) -> Result<Option<LockedRow>> {
        let tx = self.tx.clone();
        let _call = tx.call()?;
        let Some((key, _)) = self.current.clone() else { return Ok(None) };
        let ask = Ask::Row { key: key.clone(), mode: self.scan.mode, gap: None, write: false, free: None };
        tx.lock(ask, OnLocked::Wait).await?;
        self.current = Some((key.clone(), true));
        match tx.newest(&key).await? {
            Some(value) => Ok(Some(LockedRow { key, value, locked: true })),
            None => {
                self.release_current();
                Ok(None)
            }
        }
    }

    async fn step(&mut self) -> Result<Option<LockedRow>> {
        (self.current, self.row) = (None, None);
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
        let own_at = self.tx.state.lock().writes.n;
        let i = &self.scan.index;
        self.rows = match self.scan.direction {
            Direction::Forward => self.tx.newest_rows(&self.at, &i.end, false, self.want.max(n)).await?,
            Direction::Backward => self.tx.newest_rows(&i.start, &self.at, true, self.want.max(n)).await?,
        };
        (self.read_at, self.own_at) = (now, own_at);
        Ok(())
    }

    /// Another transaction has written `key` and isn't over: wait for it, unless the cursor doesn't
    /// wait. Then look again.
    async fn wait_for(&mut self, key: Bytes) -> Result<()> {
        self.read_at = u64::MAX;
        // As last committed there is no such row.
        if self.scan.semi_consistent {
            self.skip(&key);
            return Ok(());
        }
        let ask = Ask::Row { key: key.clone(), mode: self.scan.mode, gap: None, write: false, free: None };
        match self.tx.lock(ask, self.scan.on_locked).await? {
            // (If it is one now, its lock stays whether or not it matches, as InnoDB's does.)
            Got::Lock { .. } if self.tx.newest(&key).await?.is_none() => self.tx.unlock(&key),
            Got::Skipped => self.skip(&key),
            _ => {}
        }
        Ok(())
    }

    /// The first row at hand is locked. Give it, unless it has changed meanwhile: `None` then.
    async fn give(&mut self, key: Bytes) -> Result<Option<LockedRow>> {
        if self.read_at != self.tx.db.committed() {
            self.look(1).await?;
            if self.rows.front().is_none_or(|r| r.0 != key) {
                self.tx.unlock(&key);
                return Ok(None);
            }
        }
        let (key, mut value) = self.rows.pop_front().expect("it was just looked at");
        // The transaction may have changed it since the rows were read.
        if self.own_at != self.tx.state.lock().writes.n
            && let Some(v) = self.tx.own(&key, &self.tx).await?
        {
            value = v;
        }
        self.pass(&key);
        let Some(value) = self.tx.resolve(value).await? else { return Ok(None) };
        self.current = Some((key.clone(), true));
        Ok(Some(LockedRow { key, value, locked: true }))
    }

    fn skip(&mut self, key: &Bytes) {
        self.pass(key);
        self.skipped = true;
    }

    fn pass(&mut self, key: &Bytes) {
        self.skipped = false;
        match self.scan.direction {
            Direction::Forward => {
                self.at = after(key);
                self.gap = Some((key.clone(), true));
            }
            // Its gap is locked with the row above it, or with the first one.
            Direction::Backward => self.at = key.clone(),
        }
        self.began = true;
    }

    /// Lock the first row at hand, and the `gap` before it, if nobody has written in what was
    /// `free` before it. `None`: look again, or go on with the next.
    async fn take(&mut self, key: Bytes, gap: Option<(Cut, Cut)>, free: Free) -> Result<Option<LockedRow>> {
        let on = if self.scan.semi_consistent { OnLocked::SkipLocked } else { self.scan.on_locked };
        let ask = Ask::Row { key: key.clone(), mode: self.scan.mode, gap, write: false, free: Some(free) };
        match self.tx.lock_as_read(ask, on, self.read_at).await? {
            Got::Changed => {
                self.read_at = u64::MAX;
                Ok(None)
            }
            Got::Theirs(theirs) => self.wait_for(theirs).await.map(|()| None),
            Got::Lock { .. } => self.give(key).await,
            Got::Skipped => {
                let (_, value) = self.rows.pop_front().expect("it was just looked at");
                self.skip(&key);
                if !self.scan.semi_consistent {
                    return Ok(None);
                }
                self.current = Some((key.clone(), false));
                Ok(self.tx.resolve(value).await?.map(|value| LockedRow { key, value, locked: false }))
            }
        }
    }

    /// There is no row in `free`: lock the gap around it, `from` there `to` the next row (without
    /// `from` none). False: there may be one now, look again.
    async fn nothing(&mut self, free: Free, from: Option<Cut>, to: Bytes) -> Result<bool> {
        match self.tx.lock_as_read(Ask::Gap { free, from, to, mode: self.scan.mode }, self.scan.on_locked, self.read_at).await? {
            Got::Theirs(theirs) => self.wait_for(theirs).await.map(|()| false),
            Got::Changed => {
                self.read_at = u64::MAX;
                Ok(false)
            }
            _ => Ok(true),
        }
    }

    async fn forward(&mut self) -> Result<Option<LockedRow>> {
        let gaps = self.tx.gaps();
        loop {
            self.look(1).await?;
            let next = self.rows.front().map(|r| r.0.clone());
            let row = next.clone().filter(|k| *k < self.scan.range.to);
            // Nothing fits between the start and a row that is there.
            let first = !self.began && row.as_ref() == Some(&self.scan.range.from);
            let gap = match &self.gap {
                _ if !gaps || first => None,
                Some(gap) => Some(gap.clone()),
                // Each time: it has to be as new as the rows.
                None => Some(self.tx.gap_before(&self.scan.index, &self.scan.range.from).await?),
            };
            let free = Free { from: self.at.clone(), to: row.clone().unwrap_or_else(|| self.scan.range.to.clone()), last: false };
            if let Some(key) = row {
                let gap = gap.map(|from| (from, (key.clone(), true)));
                if let Some(row) = self.take(key, gap, free).await? {
                    return Ok(Some(row));
                }
                continue;
            }
            // The gap after the last row, if the range goes on after it.
            let whole = matches!(&self.gap, Some((k, true)) if self.at == self.scan.range.to && after(k) == self.at);
            if self.nothing(free, gap.filter(|_| !whole), next.unwrap_or_else(|| self.scan.index.end.clone())).await? {
                self.done = true;
                return Ok(None);
            }
        }
    }

    async fn backward(&mut self) -> Result<Option<LockedRow>> {
        let gaps = self.tx.gaps();
        let index = self.scan.index.clone();
        loop {
            // The row before the next one is where its gap begins.
            self.look(2).await?;
            let next = self.rows.front().map(|r| r.0.clone());
            let below = next.as_ref().map_or_else(|| (index.start.clone(), false), |k| (k.clone(), true));
            // The row below the range only says where the last gap begins. (InnoDB locks that one too, unless it looks
            // for equal keys and finds none.)
            let next = next.filter(|k| *k >= self.scan.range.from);
            let free = Free { from: next.as_ref().map_or_else(|| self.scan.range.from.clone(), |k| after(k)), to: self.at.clone(), last: true };
            if gaps && !self.began {
                // The gap above the first row.
                let above = self.tx.newest_rows(&self.scan.range.to, &index.end, false, 1).await?.pop_front().map_or_else(|| index.end.clone(), |r| r.0);
                // It may have come by a row there and skipped it: then it has begun, below that row.
                let done = self.nothing(free, Some(below), above).await?;
                self.began |= done;
                continue;
            }
            // Up to here everything is locked, or was when it was passed: but where another one had
            // written a row, which this one waited for and which was undone, there is a hole. Not
            // so after a row that was skipped: that one's gap isn't wanted.
            let hole = gaps && !self.skipped;
            let Some(key) = next else {
                self.done = self.nothing(free, hole.then_some(below), self.at.clone()).await?;
                if self.done {
                    return Ok(None);
                }
                continue;
            };
            let from = self.rows.get(1).map_or_else(|| (index.start.clone(), false), |r| (r.0.clone(), true));
            let to = if hole { (self.at.clone(), false) } else { (key.clone(), true) };
            let gap = gaps.then_some((from, to));
            if let Some(row) = self.take(key, gap, free).await? {
                return Ok(Some(row));
            }
        }
    }
}
