//! The worker threads of concurrent searches, started on demand and gone when idle.
//!
//! Spawning a thread per slice costs tens of microseconds per search — as much as a whole
//! medium query. Workers here take slices from one process-wide queue instead and exit after
//! [`IDLE`] without work, so a node that stops searching holds no search thread (the engine's
//! zero-idle-cost rule) while a busy one reuses warm threads. At most one worker per core
//! exists; a search beyond that waits in the queue (its calling thread works meanwhile, see
//! `Searcher::search_concurrent`). Parked workers form a stack and work goes to the most
//! recently parked one (warm caches, an awake core); the rest stay parked until they time out.
//! A job's result reaches its caller before the worker is back on the stack, so callers that
//! search again right away hand the pool a "hold" ([`execute_held`]) the worker drops only
//! once it has re-parked: waiting for every hold makes back-to-back searches wake the same
//! warm workers.
//! Jobs own everything they touch (`Arc`s), so no job outlives
//! borrowed data; a job that panics is reported by the caller's result channel closing.
//!
//! Someone waits on a search's slices and a response's compression ([`Kind::urgent`]), so
//! they go first. Other work (`_bulk`'s document preparation and shard applies, a refresh's
//! shards) reaches the pool only as a fan-out's helpers ([`for_each_index`]), whose caller runs
//! every index no helper started. A helper therefore only speeds its fan-out up, and the pool
//! can put it behind urgent work: workers take urgent jobs first, but one other job after every
//! [`OTHER_EVERY`] urgent ones while others wait, so no kind waits forever. A helper also runs
//! one waiting urgent job between its indices, then goes back to its fan-out. A fan-out that
//! ends takes its never-started helpers out of the queue. Without this, a 4-shard search on a
//! node indexing at full speed waited 36–54 ms on average for a worker behind `_bulk`'s
//! helpers, and ran 82–84% of its shards one after another on its own thread
//! (docs/benchmarks/search.md, "Searches first on the pool"). [`execute`] queues urgent work
//! only: a job of another kind that someone waits on could wait as long as searches keep every
//! worker busy.
//!
//! With [`count_waits`] on (`search-dev --stats-file`), each job's time in the queue is counted
//! by kind ([`waits`]): a clock read at each end and a few relaxed atomic adds. Off, a job pays
//! one relaxed load.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::thread::Thread;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// How long a worker waits for work before it exits.
pub const IDLE: Duration = Duration::from_secs(2);

/// While other jobs wait, a worker takes one of them after this many urgent ones.
pub const OTHER_EVERY: u32 = 4;

type Job = Box<dyn FnOnce() + Send + 'static>;
/// Dropped by the worker once it is back in the pool (see [`execute_held`]).
type Hold = Option<Box<dyn Send + 'static>>;

/// What a pool job does: urgent kinds go first, and queue time is counted by kind ([`waits`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A search's slices, shards, k-NN segments or fetch units.
    Search,
    /// A response's gzip chunks.
    Response,
    /// `_bulk` documents prepared ahead of the sequential loop.
    BulkPrep,
    /// `_bulk` items applied to their shards, one shard per index.
    BulkApply,
    /// A refresh broadcast to an index's shards.
    Refresh,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Search, Kind::Response, Kind::BulkPrep, Kind::BulkApply, Kind::Refresh];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Search => "search",
            Kind::Response => "response",
            Kind::BulkPrep => "bulk_prep",
            Kind::BulkApply => "bulk_apply",
            Kind::Refresh => "refresh",
        }
    }

    /// Whether a request waits on it: such jobs go first.
    pub fn urgent(self) -> bool {
        matches!(self, Kind::Search | Kind::Response)
    }
}

/// Queue-time buckets: bucket `b` counts waits of `[2^(b-1), 2^b)` µs (bucket 0: under 1 µs),
/// the last everything from about 4 s.
pub const WAIT_BUCKETS: usize = 24;

static COUNTING: AtomicBool = AtomicBool::new(false);

/// Starts counting queue time ([`waits`]); off by default, as nothing on a node reads it.
pub fn count_waits() {
    COUNTING.store(true, Relaxed);
}

fn counting() -> bool {
    COUNTING.load(Relaxed)
}

/// `ROLL_PERF_POOL_FIFO`: one queue in arrival order, nothing urgent (the pool before searches
/// went first), to compare against.
fn fifo() -> bool {
    static F: OnceLock<bool> = OnceLock::new();
    *F.get_or_init(|| std::env::var_os("ROLL_PERF_POOL_FIFO").is_some())
}

/// One kind's counters, on cache lines of its own (workers of different kinds add at once).
#[repr(align(128))]
struct Counters {
    jobs: AtomicU64,
    wait_ns: AtomicU64,
    buckets: [AtomicU64; WAIT_BUCKETS],
    /// [`help_each_index`] calls, their indices, and the indices their calling thread ran
    /// itself (all of them when every worker was busy).
    calls: AtomicU64,
    indices: AtomicU64,
    inline: AtomicU64,
}

static COUNTERS: [Counters; Kind::ALL.len()] = [const { Counters::new() }; Kind::ALL.len()];

impl Counters {
    const fn new() -> Counters {
        Counters {
            jobs: AtomicU64::new(0),
            wait_ns: AtomicU64::new(0),
            buckets: [const { AtomicU64::new(0) }; WAIT_BUCKETS],
            calls: AtomicU64::new(0),
            indices: AtomicU64::new(0),
            inline: AtomicU64::new(0),
        }
    }

    fn of(k: Kind) -> &'static Counters {
        &COUNTERS[k as usize]
    }

    fn waited(&self, d: Duration) {
        let ns = d.as_nanos().min(u64::MAX as u128) as u64;
        let b = (64 - (ns / 1000).leading_zeros() as usize).min(WAIT_BUCKETS - 1);
        self.jobs.fetch_add(1, Relaxed);
        self.wait_ns.fetch_add(ns, Relaxed);
        self.buckets[b].fetch_add(1, Relaxed);
    }
}

/// A kind's queue-time counters since [`count_waits`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waits {
    pub jobs: u64,
    /// Total time its jobs spent queued, enqueue to start.
    pub wait_ns: u64,
    /// Jobs by queue time (see [`WAIT_BUCKETS`]).
    pub buckets: [u64; WAIT_BUCKETS],
    /// Fan-outs ([`for_each_index`], [`help_each_index`]), their indices, and the indices the
    /// calling thread ran itself.
    pub calls: u64,
    pub indices: u64,
    pub inline: u64,
}

/// Every kind's queue-time counters, in [`Kind::ALL`] order.
pub fn waits() -> Vec<(Kind, Waits)> {
    Kind::ALL
        .iter()
        .map(|&k| {
            let c = Counters::of(k);
            let w = Waits {
                jobs: c.jobs.load(Relaxed),
                wait_ns: c.wait_ns.load(Relaxed),
                buckets: std::array::from_fn(|b| c.buckets[b].load(Relaxed)),
                calls: c.calls.load(Relaxed),
                indices: c.indices.load(Relaxed),
                inline: c.inline.load(Relaxed),
            };
            (k, w)
        })
        .collect()
}

struct Pool {
    state: Mutex<State>,
    max: usize,
    idle: Duration,
    /// `State::urgent.len()`, read without the lock by fan-out helpers between indices.
    urgent_queued: AtomicUsize,
}

struct Queued {
    job: Job,
    hold: Hold,
    /// The CPU sink of the request that queued it ([`crate::cpu`]).
    sink: Option<crate::cpu::Sink>,
    kind: Kind,
    /// When it was queued, while [`count_waits`] is on.
    at: Option<Instant>,
    /// The fan-out it helps (its shared state's address; 0: none), so the fan-out can take it
    /// back out of the queue if it never started.
    fanout: usize,
}

/// Runs a job taken off the queue; returns its hold.
fn run(q: Queued) -> Hold {
    if let Some(at) = q.at {
        Counters::of(q.kind).waited(at.elapsed());
    }
    let Queued { job, hold, sink, .. } = q;
    // A panicking job only drops its result sender; the worker carries on.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::cpu::charge(sink, job)));
    hold
}

#[derive(Default)]
struct State {
    /// Queued jobs: urgent ones ([`Kind::urgent`]) and the others.
    urgent: VecDeque<Queued>,
    other: VecDeque<Queued>,
    /// Urgent jobs taken in a row while others waited.
    streak: u32,
    threads: usize,
    /// Parked workers, most recently idle last: work goes to the top of the stack. A worker
    /// that just finished has a warm cache and a core still awake, while one parked for long
    /// may sit on a core in a deep sleep state; waking in FIFO order (a condition variable's)
    /// rotates through the coldest threads whenever there are more workers than jobs and
    /// measurably slows every slice. Invariant: every queued job either has a worker popped
    /// off this stack for it or waits for a busy worker, which checks the queue before it
    /// parks; so a worker on the stack never needs to look at the queue. (A job taken by a
    /// fan-out's helper or taken back by its fan-out leaves its woken worker nothing to do: it
    /// parks again.)
    idle: Vec<(u64, Thread)>,
    next_id: u64,
}

fn pool() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(|| Pool::new(cores().max(2), IDLE))
}

/// The CPUs this process may use (`std::thread::available_parallelism`), looked up once.
/// The std call re-reads the cgroup's `cpu.max` and the mount table on every call (a few
/// `open`/`read`/`statx` per call): called per search, it was more than a quarter of the CPU
/// time of a `size: 0` search.
pub fn cores() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// The physical cores among the CPUs this process may run on (hyperthread siblings count
/// once), at most [`cores`]; [`cores`] where the topology can't be read. Work that is
/// memory-bound and split for latency (a k-NN's segments) takes no more threads than this:
/// two siblings share a core's caches and units, so a second thread there adds little speed
/// and as much CPU time.
pub fn physical_cores() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| read_physical_cores().map_or(cores(), |n| n.clamp(1, cores())))
}

/// Distinct `(package, core)` pairs of the CPUs in this process's affinity mask (Linux).
fn read_physical_cores() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let list = status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:"))?.trim();
    let mut seen = std::collections::HashSet::new();
    for part in list.split(',').filter(|p| !p.is_empty()) {
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?),
            None => {
                let c = part.trim().parse::<usize>().ok()?;
                (c, c)
            }
        };
        for cpu in lo..=hi.min(lo + 4096) {
            let topo = |f: &str| std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/topology/{f}")).ok().map(|s| s.trim().to_string());
            seen.insert((topo("physical_package_id")?, topo("core_id")?));
        }
    }
    (!seen.is_empty()).then_some(seen.len())
}

thread_local! {
    static IN_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the current thread is a pool worker (nested concurrent searches run inline there,
/// so workers never wait on each other).
pub fn in_worker() -> bool {
    IN_WORKER.with(|w| w.get())
}

/// Runs an urgent `job` (a search's slice) on a worker: the most recently idle one, a new one
/// while under one per core, else the next free one.
pub fn execute(job: Job) {
    pool().execute(Kind::Search, job, None, 0);
}

/// [`execute`], and drops `hold` only once the worker that ran `job` is back in the pool
/// (parked on top of the idle stack, or onto its next job: another queued job, or the fan-out
/// whose helper ran it). A caller that waits for its jobs by a channel closing passes a sender
/// clone here: when the channel closes, every worker of the search has re-parked, so the next
/// search wakes the same warm threads instead of whichever parked earlier (results arrive
/// before a worker gets back).
pub fn execute_held(job: Job, hold: Box<dyn Send + 'static>) {
    pool().execute(Kind::Search, job, Some(hold), 0);
}

/// Runs `f(0)`, …, `f(n - 1)` on the calling thread and up to `helpers` pool workers, and
/// returns once every call has returned; a panic in any call is resumed here afterwards.
///
/// `f` may borrow from the caller (unlike [`execute`]'s `'static` jobs): workers reach it
/// through a pointer in shared state and claim indices from an atomic counter, and the caller
/// returns only after every claimed index has finished. A worker that starts late finds no
/// index left and never touches `f`, so the pointer is never used once this returns. The
/// caller claims indices too, so the call completes even when every worker is busy (it then
/// runs everything itself), and before it returns it takes its helpers that never started
/// back out of the queue. Inside a worker, everything runs inline. A fan-out that isn't
/// [`Kind::urgent`] may get no helper while urgent work keeps every worker busy.
pub fn for_each_index(kind: Kind, n: usize, helpers: usize, f: &(dyn Fn(usize) + Sync)) {
    if in_worker() {
        (0..n).for_each(f);
        return;
    }
    help_each_index(kind, n, helpers, f);
}

/// [`for_each_index`], also inside a pool worker (a shard's query phase that runs on a worker
/// splits into segment slices this way). It cannot deadlock: a thread only ever waits for
/// indices another thread has claimed and is running, never for one still queued, and a
/// claimed index only waits on work nested inside it, so every wait ends.
pub fn help_each_index(kind: Kind, n: usize, helpers: usize, f: &(dyn Fn(usize) + Sync)) {
    help_on(pool(), kind, n, helpers, f);
}

fn help_on(pool: &'static Pool, kind: Kind, n: usize, helpers: usize, f: &(dyn Fn(usize) + Sync)) {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    if n == 0 {
        return;
    }
    if n == 1 || helpers == 0 {
        (0..n).for_each(f);
        return;
    }
    struct Shared {
        /// `f`, lifetime erased: dereferenced only for a claimed index below `n`.
        f: *const (dyn Fn(usize) + Sync + 'static),
        n: usize,
        next: AtomicUsize,
        done: Mutex<(usize, Option<Box<dyn std::any::Any + Send>>)>,
        caller: Thread,
        pool: &'static Pool,
        /// Helpers that started: the caller takes the rest back out of the queue.
        started: AtomicUsize,
        /// Whether its helpers run a waiting urgent job between indices.
        serves: bool,
    }
    // SAFETY: `f` is `Sync`, and it is only called while `for_each_index` waits (see below).
    unsafe impl Send for Shared {}
    unsafe impl Sync for Shared {}
    impl Shared {
        /// Claims and runs indices until none is left; returns how many it ran. A helper of a
        /// fan-out that isn't urgent first runs one urgent job if one waits, at each index.
        fn drain(&self, helper: bool) -> usize {
            let mut ran = 0;
            loop {
                if helper && self.serves && self.pool.urgent_queued.load(Relaxed) > 0 {
                    self.pool.serve_urgent();
                }
                let i = self.next.fetch_add(1, Ordering::AcqRel);
                if i >= self.n {
                    return ran;
                }
                ran += 1;
                // SAFETY: `i < n` was claimed before the caller saw `done == n`, so the caller
                // is still waiting and `f` is alive.
                let f = unsafe { &*self.f };
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(i)));
                let mut d = self.done.lock();
                d.0 += 1;
                if let Err(p) = r {
                    d.1.get_or_insert(p);
                }
                if d.0 == self.n {
                    self.caller.unpark();
                }
            }
        }
    }
    // SAFETY: only the lifetime is erased; see `Shared::f`.
    let f: *const (dyn Fn(usize) + Sync + 'static) = unsafe { std::mem::transmute(f as *const (dyn Fn(usize) + Sync)) };
    let shared = Arc::new(Shared {
        f,
        n,
        next: AtomicUsize::new(0),
        done: Mutex::new((0, None)),
        caller: std::thread::current(),
        pool,
        started: AtomicUsize::new(0),
        serves: !kind.urgent(),
    });
    // Unique while `shared` lives, which outlasts every use below.
    let id = Arc::as_ptr(&shared) as usize;
    let queued = helpers.min(n - 1);
    for _ in 0..queued {
        let s = shared.clone();
        pool.execute(
            kind,
            Box::new(move || {
                s.started.fetch_add(1, Relaxed);
                s.drain(true);
            }),
            None,
            id,
        );
    }
    let mine = shared.drain(false);
    if shared.started.load(Relaxed) < queued {
        // Helpers that start from now on would find nothing to do: take them back.
        pool.forget(id);
    }
    if counting() {
        let c = Counters::of(kind);
        c.calls.fetch_add(1, Relaxed);
        c.indices.fetch_add(n as u64, Relaxed);
        c.inline.fetch_add(mine as u64, Relaxed);
    }
    loop {
        let mut d = shared.done.lock();
        if d.0 == n {
            if let Some(p) = d.1.take() {
                drop(d);
                std::panic::resume_unwind(p);
            }
            return;
        }
        drop(d);
        std::thread::park();
    }
}

/// Live worker threads (for tests and stats).
pub fn threads() -> usize {
    pool().state.lock().threads
}

impl Pool {
    fn new(max: usize, idle: Duration) -> Pool {
        Pool { state: Mutex::new(State::default()), max, idle, urgent_queued: AtomicUsize::new(0) }
    }

    /// The next job: the oldest urgent one, except that one other job goes after every
    /// [`OTHER_EVERY`] urgent ones taken while others waited.
    fn pop(&self, st: &mut State) -> Option<Queued> {
        if st.other.is_empty() {
            st.streak = 0;
        } else if st.urgent.is_empty() || st.streak >= OTHER_EVERY {
            st.streak = 0;
            return st.other.pop_front();
        } else {
            st.streak += 1;
        }
        self.pop_urgent(st)
    }

    fn pop_urgent(&self, st: &mut State) -> Option<Queued> {
        let q = st.urgent.pop_front();
        self.urgent_queued.store(st.urgent.len(), Relaxed);
        q
    }

    /// Runs one waiting urgent job on a fan-out's helper, if no worker took it first.
    fn serve_urgent(&self) {
        let q = self.pop_urgent(&mut self.state.lock());
        if let Some(q) = q {
            // The helper goes back to its fan-out: that is its next job.
            drop(run(q));
        }
    }

    /// Takes a fan-out's never-started helpers out of the queue.
    fn forget(&self, fanout: usize) {
        let mut gone = Vec::new();
        let mut guard = self.state.lock();
        let st = &mut *guard;
        for queue in [&mut st.urgent, &mut st.other] {
            if queue.iter().any(|q| q.fanout == fanout) {
                let (keep, theirs): (VecDeque<Queued>, VecDeque<Queued>) = std::mem::take(queue).into_iter().partition(|q| q.fanout != fanout);
                *queue = keep;
                gone.extend(theirs);
            }
        }
        self.urgent_queued.store(st.urgent.len(), Relaxed);
        drop(guard);
        // Their closures and CPU sinks go outside the lock.
        drop(gone);
    }

    fn execute(&'static self, kind: Kind, job: Job, hold: Hold, fanout: usize) {
        // The job's CPU is charged to the request that queued it.
        let sink = crate::cpu::current();
        let at = counting().then(Instant::now);
        let q = Queued { job, hold, sink, kind, at, fanout };
        let mut st = self.state.lock();
        if kind.urgent() && !fifo() {
            st.urgent.push_back(q);
            self.urgent_queued.store(st.urgent.len(), Relaxed);
        } else {
            st.other.push_back(q);
        }
        if let Some((_, t)) = st.idle.pop() {
            drop(st);
            t.unpark();
            return;
        }
        if st.threads < self.max {
            st.threads += 1;
            st.next_id += 1;
            let id = st.next_id;
            drop(st);
            let spawned = std::thread::Builder::new().name("roll-search".into()).spawn(move || self.worker(id));
            if spawned.is_err() {
                // Out of threads: the queued job waits for a running worker; with none left, run
                // it here rather than lose it.
                let mut st = self.state.lock();
                st.threads -= 1;
                if st.threads == 0
                    && let Some(q) = self.pop(&mut st)
                {
                    drop(st);
                    drop(run(q));
                }
            }
        }
    }

    fn worker(&'static self, id: u64) {
        IN_WORKER.with(|w| w.set(true));
        let mut st = self.state.lock();
        let mut hold: Hold = None;
        loop {
            if let Some(q) = self.pop(&mut st) {
                drop(st);
                // The previous job's hold goes once this worker has its next job.
                drop(hold.take());
                hold = run(q);
                st = self.state.lock();
                continue;
            }
            st.idle.push((id, std::thread::current()));
            let deadline = Instant::now() + self.idle;
            drop(st);
            drop(hold.take());
            loop {
                std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
                st = self.state.lock();
                // Popped off the stack: `execute` queued a job for this worker.
                let Some(i) = st.idle.iter().position(|(w, _)| *w == id) else { break };
                if Instant::now() >= deadline {
                    st.idle.remove(i);
                    st.threads -= 1;
                    return;
                }
                // A spurious wake-up.
                drop(st);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A private pool, so other tests' concurrent searches can't wake or park its workers.
    fn private(max: usize, idle: Duration) -> &'static Pool {
        Box::leak(Box::new(Pool::new(max, idle)))
    }

    /// Runs `job` and waits until the worker that ran it is back in the pool.
    fn run_held<T: Send + 'static>(p: &'static Pool, job: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        let held = tx.clone();
        p.execute(Kind::Search, Box::new(move || tx.send(job()).unwrap()), Some(Box::new(held)), 0);
        let v = rx.recv().unwrap();
        // Closed only when the hold drops too.
        assert!(rx.recv().is_err());
        v
    }

    #[test]
    fn work_goes_to_the_most_recently_idle_worker() {
        let p = private(4, Duration::from_secs(30));
        // Two workers, both busy at once, then both back in the pool.
        let gate = Arc::new(std::sync::Barrier::new(3));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        for _ in 0..2 {
            let (g, h) = (gate.clone(), tx.clone());
            p.execute(Kind::Search, Box::new(move || {
                g.wait();
            }), Some(Box::new(h)), 0);
        }
        drop(tx);
        gate.wait();
        assert!(rx.recv().is_err());
        assert_eq!(p.state.lock().idle.len(), 2);
        let ran: Vec<_> = (0..50).map(|_| run_held(p, || std::thread::current().id())).collect();
        // A condition variable's FIFO order would alternate between the two.
        assert!(ran.iter().all(|&t| t == ran[0]), "{ran:?}");
        let st = p.state.lock();
        assert_eq!((st.threads, st.idle.len()), (2, 2));
    }

    #[test]
    fn a_hold_drops_only_after_the_worker_parks() {
        let p = private(2, Duration::from_secs(30));
        for _ in 0..200 {
            run_held(p, || ());
            // The worker that ran the job is on the stack by the time the hold dropped.
            let st = p.state.lock();
            assert_eq!(st.idle.len(), st.threads);
        }
    }

    #[test]
    fn runs_every_job_and_survives_panics() {
        let p = private(4, Duration::from_millis(200));
        let done = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        for i in 0..200 {
            let (done, tx) = (done.clone(), tx.clone());
            p.execute(
                Kind::Search,
                Box::new(move || {
                    if i % 50 == 7 {
                        panic!("job {i}");
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                    tx.send(in_worker()).unwrap();
                }),
                None,
                0,
            );
        }
        drop(tx);
        let flags: Vec<bool> = rx.iter().collect();
        assert_eq!(flags.len(), 196);
        assert!(flags.iter().all(|&w| w));
        assert_eq!(done.load(Ordering::Relaxed), 196);
        assert!(p.state.lock().threads <= p.max);
        assert!(!in_worker());
    }

    #[test]
    fn workers_exit_when_idle() {
        let idle = Duration::from_millis(100);
        let p = private(4, idle);
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..4 {
            let tx = tx.clone();
            p.execute(Kind::Search, Box::new(move || tx.send(()).unwrap()), None, 0);
        }
        for _ in 0..4 {
            rx.recv().unwrap();
        }
        let t = Instant::now();
        while p.state.lock().threads > 0 {
            assert!(t.elapsed() < idle * 50, "{} workers still alive", p.state.lock().threads);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(p.state.lock().idle.is_empty());
    }

    #[test]
    fn global_pool_runs_held_jobs() {
        let (tx, rx) = std::sync::mpsc::channel();
        let held = tx.clone();
        execute_held(Box::new(move || tx.send(in_worker()).unwrap()), Box::new(held));
        assert!(rx.recv().unwrap());
        assert!(rx.recv().is_err());
    }

    /// A chain of searches on `p`, each queueing the next before it ends, so a search is always
    /// queued when the worker looks (a node whose search slots stay full), until `stop`.
    fn search_chain(p: &'static Pool, stop: Arc<std::sync::atomic::AtomicBool>, ran: Arc<AtomicUsize>) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        p.execute(Kind::Search, Box::new(move || {
            std::thread::sleep(Duration::from_micros(200));
            ran.fetch_add(1, Ordering::Relaxed);
            search_chain(p, stop, ran)
        }), None, 0);
    }

    /// A search queued while the only worker helps a long `_bulk` preparation starts within
    /// one of the bulk's indices, on that helper, ahead of other work queued before it; then
    /// the helper goes back to the bulk (#1888's leftover).
    #[test]
    fn a_search_queued_behind_bulk_work_starts_first() {
        use std::sync::atomic::AtomicBool;
        let p = private(1, Duration::from_secs(30));
        let helping = Arc::new(AtomicBool::new(false));
        // Indices the worker ran.
        let worker = Arc::new(AtomicUsize::new(0));
        let bulk = {
            let (helping, worker) = (helping.clone(), worker.clone());
            std::thread::spawn(move || {
                // About a second on the caller alone.
                help_on(p, Kind::BulkPrep, 1000, 1, &|_| {
                    if in_worker() {
                        helping.store(true, Ordering::Relaxed);
                    }
                    std::thread::sleep(Duration::from_millis(1));
                    if in_worker() {
                        worker.fetch_add(1, Ordering::Relaxed);
                    }
                });
            })
        };
        while !helping.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let t = tx.clone();
        p.execute(Kind::Refresh, Box::new(move || t.send(("refresh", 0)).unwrap()), None, 0);
        let before = worker.load(Ordering::Relaxed);
        let w = worker.clone();
        p.execute(Kind::Search, Box::new(move || tx.send(("search", w.load(Ordering::Relaxed))).unwrap()), None, 0);
        let (first, at_start) = rx.recv().unwrap();
        assert_eq!(first, "search");
        // The index it was in, at most.
        assert!(at_start - before <= 1, "the search waited for {} of the helper's indices", at_start - before);
        assert_eq!(rx.recv().unwrap().0, "refresh");
        bulk.join().unwrap();
        assert!(worker.load(Ordering::Relaxed) > at_start, "the helper left the bulk after the search");
    }

    /// A fan-out that ends while every worker is busy takes its never-started helpers back out of
    /// the queue: none are left to pile up behind steady searches.
    #[test]
    fn a_fanout_takes_back_its_helpers_that_never_started() {
        use std::sync::atomic::AtomicBool;
        let p = private(1, Duration::from_secs(30));
        let stop = Arc::new(AtomicBool::new(false));
        search_chain(p, stop.clone(), Arc::new(AtomicUsize::new(0)));
        for _ in 0..100 {
            help_on(p, Kind::BulkPrep, 2, 1, &|_| std::thread::sleep(Duration::from_micros(500)));
            assert_eq!(p.state.lock().other.len(), 0);
        }
        stop.store(true, Ordering::Relaxed);
    }

    /// While searches keep every worker busy, other work still gets a turn: one job after every
    /// `OTHER_EVERY` searches.
    #[test]
    fn other_work_gets_a_turn_between_searches() {
        use std::sync::atomic::AtomicBool;
        let p = private(1, Duration::from_secs(30));
        let stop = Arc::new(AtomicBool::new(false));
        let searches = Arc::new(AtomicUsize::new(0));
        search_chain(p, stop.clone(), searches.clone());
        for _ in 0..20 {
            let (tx, rx) = std::sync::mpsc::channel();
            let s = searches.clone();
            let before = s.load(Ordering::Relaxed);
            p.execute(Kind::Refresh, Box::new(move || tx.send(s.load(Ordering::Relaxed)).unwrap()), None, 0);
            let at = rx.recv_timeout(Duration::from_secs(60)).expect("the refresh never ran");
            // The search running when it was queued, then `OTHER_EVERY` more at most.
            assert!(at - before <= OTHER_EVERY as usize + 1, "{} searches went first", at - before);
        }
        stop.store(true, Ordering::Relaxed);
    }

    /// Borrowed state, every index exactly once, across threads, back to back.
    #[test]
    fn for_each_index_runs_every_index_once() {
        for n in [0usize, 1, 2, 7, 64, 1000] {
            let hits: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
            let threads = Mutex::new(std::collections::HashSet::new());
            for_each_index(Kind::Search, n, 8, &|i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
                threads.lock().insert(std::thread::current().id());
                if n == 1000 {
                    std::thread::sleep(Duration::from_micros(50));
                }
            });
            assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 1), "n {n}");
            if n == 1000 {
                assert!(threads.lock().len() > 1);
            }
        }
    }

    /// A panicking index still lets every other index finish, then reaches the caller.
    #[test]
    fn for_each_index_resumes_panics() {
        let done = AtomicUsize::new(0);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for_each_index(Kind::Search, 50, 4, &|i| {
                if i == 17 {
                    panic!("index 17");
                }
                done.fetch_add(1, Ordering::Relaxed);
            })
        }));
        assert_eq!(*r.unwrap_err().downcast::<&str>().unwrap(), "index 17");
        assert_eq!(done.load(Ordering::Relaxed), 49);
    }
}
