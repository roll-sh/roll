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
//! ([`ShardEngine::wrote`]) and leaves it once it is clean or search-idle. Up to
//! `clamp(cores / 2, 1, 10)` threads (Elasticsearch's `refresh` pool size) refresh due shards,
//! one refresh per shard at a time; they start on demand and exit after [`IDLE`] with nothing
//! scheduled. A refresh's CPU is charged to the request that dirtied the shard
//! (`search_index::cpu`), as when a search ran it.

use super::{SEARCH_IDLE_MS, ShardEngine};
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

/// How long a refresh thread waits with nothing scheduled before it exits.
const IDLE: Duration = Duration::from_secs(2);

/// A shard's place in the schedule.
#[derive(Default)]
pub(crate) struct Slot {
    /// In the schedule's list (changed only under the schedule's lock).
    listed: AtomicBool,
    /// A refresh thread is refreshing it.
    running: AtomicBool,
    /// `index.refresh_interval` in ms as last applied or searched with (0 until then: the
    /// default, 1 s); negative: periodic refreshes are off.
    interval_ms: AtomicI64,
    /// The CPU account of the write that put the shard in the schedule.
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

struct Schedule {
    st: Mutex<State>,
    cv: Condvar,
    max_threads: usize,
}

#[derive(Default)]
struct State {
    shards: Vec<Weak<ShardEngine>>,
    threads: usize,
    /// Threads waiting on the condition variable.
    waiting: usize,
}

fn schedule() -> &'static Schedule {
    static S: OnceLock<Schedule> = OnceLock::new();
    S.get_or_init(|| Schedule {
        st: Mutex::new(State::default()),
        cv: Condvar::new(),
        max_threads: (search_index::search::pool::cores() / 2).clamp(1, 10),
    })
}

/// Puts `shard` in the schedule (it has writes to publish and isn't search-idle).
pub(crate) fn keep(shard: &Arc<ShardEngine>) {
    if shard.bg.listed.load(Ordering::Acquire) {
        return;
    }
    let s = schedule();
    let mut st = s.st.lock();
    // Checked again under the lock: a thread may be taking it off the list right now, which
    // it does only after reading `dirty_since` clean under this lock.
    if shard.bg.listed.load(Ordering::Acquire) {
        return;
    }
    shard.bg.listed.store(true, Ordering::Release);
    *shard.bg.sink.lock() = search_index::cpu::current();
    st.shards.push(Arc::downgrade(shard));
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
    let dirty = shard.dirty_since.load(Ordering::Acquire);
    if interval < 0 || dirty == 0 || now - shard.last_search.load(Ordering::Acquire) >= SEARCH_IDLE_MS {
        return None;
    }
    Some(dirty.saturating_add(interval))
}

impl Schedule {
    fn run(&'static self) {
        let mut st = self.st.lock();
        loop {
            let now = super::epoch_ms();
            let mut next: Option<(i64, Arc<ShardEngine>)> = None;
            st.shards.retain(|w| {
                let Some(shard) = w.upgrade() else { return false };
                if shard.bg.running.load(Ordering::Acquire) {
                    return true;
                }
                match due(&shard, now) {
                    None => {
                        shard.bg.listed.store(false, Ordering::Release);
                        false
                    }
                    Some(at) => {
                        if next.as_ref().is_none_or(|(t, _)| at < *t) {
                            next = Some((at, shard));
                        }
                        true
                    }
                }
            });
            match next {
                Some((at, shard)) if at <= now => {
                    shard.bg.running.store(true, Ordering::Release);
                    // Another due shard and no thread free to take it: one more thread.
                    if st.waiting == 0 && st.threads < self.max_threads && st.shards.len() > 1 {
                        spawn(self, &mut st);
                    }
                    drop(st);
                    let sink = shard.bg.sink.lock().clone();
                    search_index::cpu::charge(sink, || shard.scheduled_refresh());
                    shard.bg.running.store(false, Ordering::Release);
                    drop(shard);
                    st = self.st.lock();
                }
                next => {
                    let wait = next.map_or(IDLE, |(at, _)| Duration::from_millis((at - now) as u64).min(IDLE));
                    st.waiting += 1;
                    let timed_out = self.cv.wait_for(&mut st, wait).timed_out();
                    st.waiting -= 1;
                    if timed_out && st.shards.is_empty() {
                        st.threads -= 1;
                        return;
                    }
                }
            }
        }
    }
}
