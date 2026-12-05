//! Scheduled refreshes, off the search path: Elasticsearch's `refresh` thread pool.
//!
//! A shard that was searched in the last `index.search.idle.after` (30 s) publishes its writes
//! every `index.refresh_interval` in the background, so a search reads the searcher already
//! published and never pays for the refresh (a 20,000-document buffer took about 90 ms to
//! write, the whole latency of a top-10 match on a shard indexing at that rate). A search-idle
//! shard is left alone, and its next search refreshes and waits, as on Elasticsearch
//! ([`ShardEngine::before_search`]); a shard nobody reads does no work.
//!
//! A shard joins the schedule when it first goes dirty while not search-idle
//! ([`ShardEngine::wrote`]) and leaves it once it is clean, search-idle or has periodic
//! refreshes off. The schedule is a heap on each shard's due time (its first unrefreshed write
//! plus its interval), read lazily: an entry is checked against the shard when it comes up, and
//! pushed back if the shard isn't due yet. Up to `clamp(cores / 2, 1, 10)` threads
//! (Elasticsearch's `refresh` pool size) refresh due shards, one refresh per shard at a time;
//! they start on demand and exit after [`IDLE`] with nothing scheduled. A refresh that fails or
//! panics leaves the writes unpublished and is tried again an interval later; the thread
//! survives it. A refresh's CPU is charged to the last charged request that scheduled the shard
//! or searched it (`search_index::cpu`).
//!
//! An interval lowered while a shard is queued takes effect at its due time under the old one
//! (at most the old interval late); searches that find writes due meanwhile publish them
//! themselves.

use super::{SEARCH_IDLE_MS, ShardEngine};
use parking_lot::{Condvar, Mutex};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

/// How long a refresh thread waits with nothing scheduled before it exits.
const IDLE: Duration = Duration::from_secs(2);

/// A shard's place in the schedule.
#[derive(Default)]
pub(crate) struct Slot {
    /// In the schedule (queued, or being refreshed); changed only under the schedule's lock.
    listed: AtomicBool,
    /// `index.refresh_interval` in ms as last applied (0 until then: the default, 1 s);
    /// negative: periodic refreshes are off.
    interval_ms: AtomicI64,
    /// Not before (ms since the engine epoch): set after a failed refresh.
    retry_at: AtomicI64,
    /// The CPU account a scheduled refresh is charged to.
    sink: Mutex<Option<search_index::cpu::Sink>>,
}

impl Slot {
    pub(crate) fn set_interval(&self, ms: i64) {
        self.interval_ms.store(if ms == 0 { 1 } else { ms }, Ordering::Relaxed);
    }

    pub(crate) fn interval(&self) -> i64 {
        match self.interval_ms.load(Ordering::Relaxed) {
            0 => 1000,
            i => i,
        }
    }
}

/// A queued shard, due at `at` as of when it was pushed.
struct Entry {
    at: i64,
    seq: u64,
    shard: Weak<ShardEngine>,
}

impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        (self.at, self.seq) == (o.at, o.seq)
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Entry {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.at, self.seq).cmp(&(o.at, o.seq))
    }
}

struct Schedule {
    st: Mutex<State>,
    cv: Condvar,
    max_threads: usize,
}

#[derive(Default)]
struct State {
    queue: BinaryHeap<Reverse<Entry>>,
    seq: u64,
    threads: usize,
    /// Threads waiting on the condition variable.
    waiting: usize,
}

impl State {
    fn push(&mut self, at: i64, shard: Weak<ShardEngine>) {
        self.seq += 1;
        let seq = self.seq;
        self.queue.push(Reverse(Entry { at, seq, shard }));
    }
}

fn schedule() -> &'static Schedule {
    static S: OnceLock<Schedule> = OnceLock::new();
    S.get_or_init(|| Schedule {
        st: Mutex::new(State::default()),
        cv: Condvar::new(),
        max_threads: (search_index::search::pool::cores() / 2).clamp(1, 10),
    })
}

/// Puts `shard` in the schedule (it has writes to publish and isn't search-idle), and charges
/// its scheduled refreshes to the calling request when it has an account.
pub(crate) fn keep(shard: &Arc<ShardEngine>) {
    if let Some(sink) = search_index::cpu::current() {
        *shard.bg.sink.lock() = Some(sink);
    }
    // SeqCst, paired with `wrote`'s mark: a refresh thread taking the shard off the schedule
    // reads `dirty_since` again after clearing `listed` (`Schedule::settle`).
    if shard.bg.listed.load(Ordering::SeqCst) {
        return;
    }
    let s = schedule();
    let mut st = s.st.lock();
    if shard.bg.listed.load(Ordering::SeqCst) {
        return;
    }
    shard.bg.listed.store(true, Ordering::SeqCst);
    let at = due(shard, super::epoch_ms()).unwrap_or(0);
    st.push(at, Arc::downgrade(shard));
    if st.waiting > 0 {
        s.cv.notify_one();
    } else if st.threads < s.max_threads {
        spawn(s, &mut st);
    }
}

fn spawn(s: &'static Schedule, st: &mut State) {
    st.threads += 1;
    if std::thread::Builder::new().name("roll-refresh".into()).spawn(move || s.run()).is_err() {
        // No thread: searches refresh the shard when it is due, as with no schedule.
        st.threads -= 1;
    }
}

/// When `shard` is due (ms since the engine epoch); `None`: it leaves the schedule.
fn due(shard: &ShardEngine, now: i64) -> Option<i64> {
    let interval = shard.bg.interval();
    let dirty = shard.dirty_since.load(Ordering::SeqCst);
    if interval < 0 || dirty == 0 || now - shard.last_search.load(Ordering::Acquire) >= SEARCH_IDLE_MS {
        return None;
    }
    Some(dirty.saturating_add(interval).max(shard.bg.retry_at.load(Ordering::Relaxed)))
}

impl Schedule {
    /// Queues `shard` again at its due time, or takes it off the schedule. A write that marked
    /// it dirty while it was being taken off (its `keep` saw `listed` still set) keeps it on.
    fn settle(&self, st: &mut State, shard: &Arc<ShardEngine>, now: i64) {
        if let Some(at) = due(shard, now) {
            st.push(at, Arc::downgrade(shard));
            return;
        }
        shard.bg.listed.store(false, Ordering::SeqCst);
        if let Some(at) = due(shard, now) {
            shard.bg.listed.store(true, Ordering::SeqCst);
            st.push(at, Arc::downgrade(shard));
        }
    }

    fn run(&'static self) {
        let mut st = self.st.lock();
        loop {
            let now = super::epoch_ms();
            let Some(top) = st.queue.peek().map(|Reverse(e)| e.at) else {
                st.waiting += 1;
                let timed_out = self.cv.wait_for(&mut st, IDLE).timed_out();
                st.waiting -= 1;
                if timed_out && st.queue.is_empty() {
                    st.threads -= 1;
                    return;
                }
                continue;
            };
            if top > now {
                st.waiting += 1;
                self.cv.wait_for(&mut st, Duration::from_millis((top - now) as u64).min(IDLE));
                st.waiting -= 1;
                continue;
            }
            let Some(Reverse(entry)) = st.queue.pop() else { continue };
            let Some(shard) = entry.shard.upgrade() else { continue };
            match due(&shard, now) {
                Some(at) if at <= now => {}
                // Its due time moved (a search published its writes, or a failure pushed it
                // back), or it leaves the schedule.
                _ => {
                    self.settle(&mut st, &shard, now);
                    continue;
                }
            }
            // More due work and no thread free to take it: one more thread.
            if st.waiting == 0 && st.threads < self.max_threads && st.queue.peek().is_some_and(|Reverse(e)| e.at <= now) {
                spawn(self, &mut st);
            }
            drop(st);
            let sink = shard.bg.sink.lock().clone();
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| search_index::cpu::charge(sink, || shard.scheduled_refresh())));
            let now = super::epoch_ms();
            // A failed or panicked refresh (the panic hook reports the panic) keeps its writes
            // and waits an interval before the next try.
            if !matches!(ok, Ok(true)) {
                shard.bg.retry_at.store(now + shard.bg.interval().max(1000), Ordering::Relaxed);
            }
            st = self.st.lock();
            self.settle(&mut st, &shard, now);
        }
    }
}

/// Live refresh threads.
#[cfg(test)]
pub(crate) fn threads() -> usize {
    schedule().st.lock().threads
}
