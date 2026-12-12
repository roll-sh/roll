//! Elasticsearch's request thread pools as observable behaviour: admission, queueing,
//! rejection and the counters `_cat/thread_pool` and `_nodes/stats` report.
//!
//! roll runs a request's work on its own threads (a search fans out over the shared search
//! pool, writes run where they arrive), so these pools don't own threads. They gate requests
//! the way Elasticsearch's fixed executors gate the work items requests turn into: a pool of
//! `size` slots and a bounded queue in front of it. A request of a pooled API takes a slot for
//! as long as its handler runs; when all are taken it waits in the queue (FIFO), and when the
//! queue is full too it is refused with Elasticsearch's 429 `es_rejected_execution_exception`
//! and the executor's own description as the reason (`EsAbortPolicy`). Each pool keeps the
//! counters Elasticsearch reports: active, queued, largest, completed, rejected, and the task
//! execution time and its EWMA that appear in the rejection text.
//!
//! Sizes follow Elasticsearch 9.5.5 for the node's allocated processors (`node.processors`,
//! else what the node reports), and `thread_pool.<name>.size` / `.queue_size` node settings
//! override them as they do on Elasticsearch. Pools gate one request per slot (Elasticsearch
//! takes one per shard and phase), so a single request never queues behind itself.
//!
//! Cost when a slot is free: one uncontended semaphore acquire and a few relaxed atomics.
//!
//! **Waits on remote services hold no slot.** A request that waits on something outside the
//! node (an inference endpoint the tenant chose, up to `roll.inference.max_timeout`; a remote
//! cluster `_reindex` reads from; a by-query run's throttle delay; an internal call's queue for
//! its pool, [`admit_request`]) gives its pool slot back for
//! the wait, and the node's slots too ([`NodeSlots`]: a shared node's running slot and write
//! share), then takes them again in the same order and queues as when it was admitted: its
//! pool's FIFO, then the node's round-robin by cluster ([`remote`]). So tenants whose endpoints
//! are slow hold no slot another tenant's request could run in (Elasticsearch's bulk inference
//! filter likewise runs before the write reaches the `write` pool). A JWT realm's key fetch
//! gives back the node's slots but keeps the request's pool slot (it's taken before the request
//! is authenticated, and the pool is the cluster's own). A request coming back from a wait
//! queues in its pool like any other and counts toward the pool's `queued` (so toward
//! `queue_size`), but it's never refused: it was admitted already.
//!
//! CPU work always runs inside the slots. A request may run several branches at once (a
//! by-query run's slices, a bulk's embedding calls in a wave: [`join_branches`]), so it gives
//! its slots back only while every live branch waits, and a branch whose wait ends takes them
//! back before it goes on, one take-back at a time per request. A wait answered at its first
//! poll gives nothing back. A wait dropped before its end (a `select!`, a timeout) leaves the
//! slots owed when they're out; [`settle`] takes them back, and every place that drops a wait
//! and goes on calls it.
//!
//! Nothing a request holds across such a wait (a lock, a turn) may be what another request
//! waits for while it holds slots: that request would hold the slots the first needs back. So
//! a wait on another request's remote wait (a realm's key fetch) is inside the wait too.

use crate::cluster::{ClusterConfig, Dialect};
use crate::error::EsError;
use crate::routes::Api;
use parking_lot::Mutex;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

/// The pools that gate requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolName {
    Search,
    Write,
    Get,
    Analyze,
}

impl PoolName {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolName::Search => "search",
            PoolName::Write => "write",
            PoolName::Get => "get",
            PoolName::Analyze => "analyze",
        }
    }
}

/// The pool a REST API's work runs on (`None`: not gated). Only APIs that hold their pool
/// for a bounded time are gated: an API that waits on something else (a cluster state change,
/// a task, an async search) never ties up a slot meanwhile.
pub fn pool_of(api: Api) -> Option<PoolName> {
    Some(match api {
        Api::Search
        | Api::Msearch
        | Api::Count
        | Api::Scroll
        | Api::SearchTemplate
        | Api::MsearchTemplate
        | Api::KnnSearch
        | Api::OpenPointInTime
        | Api::RankEval
        | Api::SearchMvt
        | Api::TermsEnum
        | Api::FleetSearch
        | Api::FleetMsearch
        | Api::EqlSearch
        | Api::SqlQuery => PoolName::Search,
        Api::Bulk | Api::Index | Api::Create | Api::Update | Api::Delete => PoolName::Write,
        Api::Get | Api::GetSource | Api::Exists | Api::ExistsSource | Api::Mget | Api::Explain | Api::Termvectors | Api::Mtermvectors => PoolName::Get,
        Api::IndicesAnalyze => PoolName::Analyze,
        _ => return None,
    })
}

/// One fixed pool.
pub struct Pool {
    pub name: PoolName,
    /// `<node name>/<pool>`, as the executor names itself.
    executor: String,
    /// The size the pool reports (Elasticsearch's for the node's processors).
    pub size: usize,
    /// `None`: unbounded (`-1`).
    pub queue_size: Option<usize>,
    /// One permit a request the pool runs at once: its size, or more on a shared node's write
    /// pool ([`ClusterConfig::write_processors`]), which reports its size all the same (the
    /// host's cores stay hidden, as [`ClusterConfig::host_metrics`] wants) and counts at most
    /// that many threads active.
    slots: tokio::sync::Semaphore,
    active: AtomicUsize,
    queued: AtomicUsize,
    largest: AtomicUsize,
    completed: AtomicU64,
    rejected: AtomicU64,
    /// Whether the executor tracks task execution time (`TaskExecutionTimeTrackingEsThreadPoolExecutor`).
    tracked: bool,
    total_nanos: AtomicU64,
    /// The EWMA of execution time in nanoseconds, as `f64` bits.
    ewma: AtomicU64,
    /// The `Object.hashCode` the executor prints, fixed per pool.
    hash: u32,
}

/// What a pool reports (`ThreadPoolStats.Stats`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    pub threads: usize,
    pub queue: usize,
    pub active: usize,
    pub rejected: u64,
    pub largest: usize,
    pub completed: u64,
}

/// `TaskTrackingConfig.DEFAULT_EWMA_ALPHA`.
const EWMA_ALPHA: f64 = 0.3;

impl Pool {
    fn new(name: PoolName, node: &str, size: usize, gate: usize, queue_size: Option<usize>, tracked: bool) -> Arc<Pool> {
        let (size, gate) = (size.max(1), gate.max(1));
        Arc::new(Pool {
            name,
            executor: format!("{node}/{}", name.as_str()),
            size,
            queue_size,
            slots: tokio::sync::Semaphore::new(gate),
            active: AtomicUsize::new(0),
            queued: AtomicUsize::new(0),
            largest: AtomicUsize::new(0),
            completed: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            tracked,
            total_nanos: AtomicU64::new(0),
            ewma: AtomicU64::new(0f64.to_bits()),
            hash: crate::meta::names::random_uuid().bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193)),
        })
    }

    pub fn stats(&self) -> PoolStats {
        let largest = self.largest.load(Ordering::Relaxed).min(self.size);
        PoolStats {
            // A fixed executor keeps the threads it started.
            threads: largest,
            queue: self.queued.load(Ordering::Relaxed),
            active: self.active.load(Ordering::Relaxed).min(self.size),
            rejected: self.rejected.load(Ordering::Relaxed),
            largest,
            completed: self.completed.load(Ordering::Relaxed),
        }
    }

    /// Takes a slot, waiting in the queue when all are busy; `Err` (counted as rejected) when
    /// the queue is full too.
    pub async fn admit(self: &Arc<Self>) -> Result<Admission, Rejected> {
        let permit = match self.slots.try_acquire() {
            Ok(p) => p,
            Err(_) => {
                let queued = self.queued.fetch_add(1, Ordering::SeqCst);
                if self.queue_size.is_some_and(|q| queued >= q) {
                    self.queued.fetch_sub(1, Ordering::SeqCst);
                    self.rejected.fetch_add(1, Ordering::Relaxed);
                    return Err(Rejected { pool: self.clone(), stats: self.stats_with_queue(queued) });
                }
                let _dequeue = Dequeue(&self.queued);
                self.slots.acquire().await.expect("pool semaphores are never closed")
            }
        };
        Ok(self.admitted(permit, Duration::ZERO))
    }

    /// A slot again for a request that gave its own back for a remote wait ([`remote`]): it
    /// waits in the queue (counted there) while all are busy, and is never refused, since the
    /// request was admitted already.
    async fn readmit(self: &Arc<Self>, before: Duration) -> Admission {
        let permit = match self.slots.try_acquire() {
            Ok(p) => p,
            Err(_) => {
                self.queued.fetch_add(1, Ordering::SeqCst);
                let _dequeue = Dequeue(&self.queued);
                self.slots.acquire().await.expect("pool semaphores are never closed")
            }
        };
        self.admitted(permit, before)
    }

    fn admitted(self: &Arc<Self>, permit: tokio::sync::SemaphorePermit<'_>, before: Duration) -> Admission {
        permit.forget();
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.largest.fetch_max(active, Ordering::Relaxed);
        Admission { pool: self.clone(), started: Instant::now(), before, completes: true }
    }

    fn stats_with_queue(&self, queue: usize) -> PoolStats {
        PoolStats { queue, ..self.stats() }
    }

    fn record(&self, nanos: u64) {
        self.completed.fetch_add(1, Ordering::Relaxed);
        if !self.tracked {
            return;
        }
        self.total_nanos.fetch_add(nanos, Ordering::Relaxed);
        let _ = self.ewma.try_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            let avg = f64::from_bits(bits);
            Some((avg + EWMA_ALPHA * (nanos as f64 - avg)).to_bits())
        });
    }

    /// `EsThreadPoolExecutor.toString()` as the rejection prints it.
    fn describe(&self, stats: PoolStats) -> String {
        let class = if self.tracked { "TaskExecutionTimeTrackingEsThreadPoolExecutor" } else { "EsThreadPoolExecutor" };
        let mut s = format!("{class}[name = {}, ", self.executor);
        if let Some(q) = self.queue_size {
            s.push_str(&format!("queue capacity = {q}, "));
        }
        if self.tracked {
            let ewma = f64::from_bits(self.ewma.load(Ordering::Relaxed)) as i64;
            let nanos = |n: i64| crate::units::TimeValue { duration: n, unit: crate::units::TimeUnit::Nanos }.human();
            s.push_str(&format!("task execution EWMA = {}, total task execution time = {}, ", nanos(ewma), nanos(self.total_nanos.load(Ordering::Relaxed) as i64)));
        }
        s.push_str(&format!(
            "org.elasticsearch.common.util.concurrent.{class}@{:x}[Running, pool size = {}, active threads = {}, queued tasks = {}, completed tasks = {}]]",
            self.hash, stats.threads, stats.active, stats.queue, stats.completed
        ));
        s
    }
}

/// Leaves a pool's queue however the wait ends (the request may be dropped).
struct Dequeue<'a>(&'a AtomicUsize);

impl Drop for Dequeue<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A slot of a pool, given back when dropped.
pub struct Admission {
    pool: Arc<Pool>,
    started: Instant,
    /// The time the task held a slot before it last gave one back for a remote wait: its
    /// execution time counts only the spans it held one ([`remote`]).
    before: Duration,
    /// Counted as a completed task when dropped (not when given back for a remote wait).
    completes: bool,
}

impl Drop for Admission {
    fn drop(&mut self) {
        self.pool.active.fetch_sub(1, Ordering::SeqCst);
        if self.completes {
            self.pool.record((self.before + self.started.elapsed()).as_nanos() as u64);
        }
        self.pool.slots.add_permits(1);
    }
}

/// The node's slots a request holds besides its pool's (search-server's running slot and a
/// write's share of the writes' slots), which it gives back while it waits on a remote service
/// ([`remote`]) and takes again after.
pub trait NodeSlots: Send + Sync {
    /// Gives back what it holds (nothing when it holds nothing).
    fn give_back(&self);
    /// Takes back what it gave, in the node's turn order. Dropped while it waits, it keeps what
    /// it took so far and leaves the queues.
    fn take_back(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// A pool slot, as [`remote`] moves it.
enum PoolSlot {
    Held(Admission),
    /// Given back for a remote wait: the pool to take one again from, and the time the task held
    /// one so far.
    Out(Arc<Pool>, Duration),
}

/// Where a request's branches are.
#[derive(Default)]
struct Flows {
    /// Branches running or waiting: 1, more inside [`join_branches`].
    live: usize,
    /// Of them, those in a remote wait.
    waiting: usize,
    /// The slots are given back: every live branch waits, or a dropped wait left them owed.
    out: bool,
    /// A branch is taking them back; any other waits on [`Held::taken`] and checks again.
    taking: bool,
}

/// What a request holds while it runs on its cluster, for [`remote`] to give back. Its internal
/// calls (through [`crate::rest::handle`]) run inside it: their waits and fan-outs are its own.
pub(crate) struct Held {
    /// Its pool slots by [`hold`]'s id: its own, then one for each pool its running internal
    /// calls took that it held no slot of.
    pool: Mutex<Vec<(u64, PoolSlot)>>,
    node: Option<Arc<dyn NodeSlots>>,
    flows: Mutex<Flows>,
    taken: tokio::sync::Notify,
}

tokio::task_local! {
    /// The slots of the request being handled ([`crate::rest::handle_admitted`]).
    static HELD: Arc<Held>;
}

impl Held {
    /// Gives the slots back once every live branch waits (and none is taking them back): under
    /// the branches' lock, so a wait that ends meanwhile finds them out and takes them back.
    fn release_if_idle(&self) {
        let mut f = self.flows.lock();
        if f.out || f.taking || f.waiting == 0 || f.waiting < f.live {
            return;
        }
        f.out = true;
        for (_, slot) in self.pool.lock().iter_mut() {
            if let PoolSlot::Held(a) = slot {
                a.completes = false;
                *slot = PoolSlot::Out(a.pool.clone(), a.before + a.started.elapsed());
            }
        }
        if let Some(n) = &self.node {
            n.give_back();
        }
    }

    fn enter(&self) {
        let mut f = self.flows.lock();
        f.waiting += 1;
        // More waits than branches: a fan-out of the request that isn't `join_branches` (its
        // waits would give the slots back while its other branches run).
        debug_assert!(f.waiting <= f.live, "a fan-out of a request that isn't join_branches ({} waits, {} branches)", f.waiting, f.live);
        drop(f);
        self.release_if_idle();
    }

    /// A wait ended, or was dropped before its end: then the slots stay out (owed) if they are,
    /// until [`settle`].
    fn leave(&self) {
        self.flows.lock().waiting -= 1;
    }

    /// Takes the slots back if they're out, one branch at a time: a branch that finds another
    /// taking them waits for it and checks again. Every pool slot first, in [`PoolName`] order,
    /// then the node's, as the server admits a request (pool, then node): while every branch of
    /// it waits, a request never holds a node-wide slot while it queues in its cluster's pools, so
    /// two requests can't each hold what the other queues for. (A branch that queues while a
    /// sibling runs keeps the node's slot until every branch waits: held by running work, not a
    /// cycle.)
    async fn settle(&self) {
        loop {
            let taken = self.taken.notified();
            {
                let mut f = self.flows.lock();
                if !f.out {
                    return;
                }
                if !f.taking {
                    f.taking = true;
                    break;
                }
            }
            taken.await;
        }
        struct Taking<'a>(&'a Held, bool);
        impl Drop for Taking<'_> {
            fn drop(&mut self) {
                let mut f = self.0.flows.lock();
                f.taking = false;
                // Taken back. Dropped half way, they stay out (owed) for the next `settle`.
                if self.1 {
                    f.out = false;
                }
                drop(f);
                self.0.taken.notify_waiters();
            }
        }
        let mut taking = Taking(self, false);
        while self.readmit().await {}
        if let Some(n) = &self.node {
            n.take_back().await;
        }
        taking.1 = true;
        drop(taking);
        // Branches that began waiting meanwhile may all be waiting now.
        self.release_if_idle();
    }

    /// Takes back the first pool slot that is out, in [`PoolName`] order; false when none is.
    async fn readmit(&self) -> bool {
        let out = self.pool.lock().iter().filter_map(|(id, slot)| match slot {
            PoolSlot::Out(pool, before) => Some((*id, pool.clone(), *before)),
            PoolSlot::Held(_) => None,
        }).min_by_key(|(_, pool, _)| pool.name as u8);
        let Some((id, pool, before)) = out else { return false };
        let mut a = pool.readmit(before).await;
        match self.pool.lock().iter_mut().find(|(i, _)| *i == id) {
            Some((_, slot)) => *slot = PoolSlot::Held(a),
            // An internal call that ended meanwhile (cancelled in another branch) took its entry:
            // no task ran on this slot.
            None => a.completes = false,
        }
        true
    }

    /// `n` branches replace the running one ([`join_branches`]).
    fn fan_out(&self, n: usize) {
        let mut f = self.flows.lock();
        f.live = f.live + n - 1;
    }

    /// A branch of a fan-out ended (`ended`), and the others may all be waiting now; or it was
    /// dropped with its fan-out (a cancel), which only lowers the count: the fan-out's other
    /// branches are dropped right after it, and whoever drops it settles.
    fn branch_ended(&self, ended: bool) {
        self.flows.lock().live -= 1;
        if ended {
            self.release_if_idle();
        }
    }
}

/// Runs `fut` holding the slots of a request: its pool's (put in with [`hold`]) and the node's
/// (`node`). Inside a request (an internal call) it runs in that request's. In debug builds, a
/// request that ends with its slots owed fails: a wait dropped and gone on from without
/// [`settle`] (its pool task never counted completed).
pub(crate) async fn holding<F: Future>(node: Option<Arc<dyn NodeSlots>>, fut: F) -> F::Output {
    if HELD.try_with(|_| ()).is_ok() {
        // Another request's node slots held across this one's waits are the deadlock remote
        // waits exist to avoid: such a request runs on a task of its own.
        debug_assert!(node.is_none(), "a request with node slots inside another request");
        return fut.await;
    }
    let held = Arc::new(Held { pool: Mutex::new(Vec::new()), node, flows: Mutex::new(Flows { live: 1, ..Flows::default() }), taken: tokio::sync::Notify::new() });
    let out = HELD.scope(held.clone(), fut).await;
    debug_assert!(!held.flows.lock().out, "a request ends with its slots owed: a dropped wait went on without thread_pool::settle");
    out
}

/// The request's pool slot, kept where [`remote`] can give it back; it ends (a completed task)
/// when the guard drops.
pub(crate) fn hold(a: Option<Admission>) -> Holding {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    match (a, HELD.try_with(Arc::clone)) {
        (Some(a), Ok(held)) => {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            held.pool.lock().push((id, PoolSlot::Held(a)));
            Holding(Ok((held, id)))
        }
        (a, _) => Holding(Err(a)),
    }
}

/// A request's pool slot ([`hold`]).
pub(crate) struct Holding(Result<(Arc<Held>, u64), Option<Admission>>);

impl Drop for Holding {
    fn drop(&mut self) {
        if let Ok((held, id)) = &self.0 {
            let mut slots = held.pool.lock();
            if let Some(i) = slots.iter().position(|(i, _)| i == id) {
                drop(slots.remove(i));
            }
        }
    }
}

/// Waits for `wait` (an answer from outside the node, or a delay) holding none of the request's
/// slots once every branch of the request waits, and takes them back before it returns, so the
/// CPU work after it runs inside them. A wait answered at its first poll gives nothing back.
/// Outside a request (background work, a pool worker's thread) it just waits.
///
/// Dropped before its end, it takes nothing back: whoever drops a wait and goes on with the
/// request calls [`settle`].
pub async fn remote<F: Future>(wait: F) -> F::Output {
    let mut wait = std::pin::pin!(wait);
    // A cached answer, or a delay already over, pays no queue turn.
    if let Poll::Ready(v) = std::future::poll_fn(|cx| Poll::Ready(wait.as_mut().poll(cx))).await {
        return v;
    }
    let Ok(held) = HELD.try_with(Arc::clone) else { return wait.await };
    struct Waiting<'a>(&'a Held);
    impl Drop for Waiting<'_> {
        fn drop(&mut self) {
            self.0.leave();
        }
    }
    held.enter();
    let out = {
        let _waiting = Waiting(&held);
        wait.await
    };
    held.settle().await;
    out
}

/// Takes the request's slots back if a wait dropped before its end left them out ([`remote`]).
/// A no-op otherwise, and outside a request.
pub async fn settle() {
    if let Ok(held) = HELD.try_with(Arc::clone) {
        held.settle().await;
    }
}

/// Whether the request already holds a slot of `pool` (an internal call's caller, up the chain):
/// the internal call runs on it rather than admitting on the pool again. Otherwise callers that
/// hold every slot of a pool (SQL, EQL, MVT, whose internal `_search`es admit on the same
/// `search` pool) would wait for each other's internal calls forever.
///
/// A riding call counts as no task of its own (the pool's `active`, `completed` and task time
/// count its caller once): don't re-admit it to make `_cat/thread_pool` count it. Internal calls
/// a request makes in parallel branches share its one slot, as a pool gates one request per slot;
/// one that rides another internal call's slot goes on with no slot of that pool once the other
/// ends. None of the pooled APIs fans out internal calls today.
pub(crate) fn rides_caller(pool: &Arc<Pool>) -> bool {
    HELD.try_with(|h| h.pool.lock().iter().any(|(_, slot)| matches!(slot, PoolSlot::Held(a) if Arc::ptr_eq(&a.pool, pool)))).unwrap_or(false)
}

/// Polls `futs` to completion together, as branches of the request ([`remote`] gives its slots
/// back only while every branch waits), and returns their outputs in order.
pub(crate) async fn join_branches<F: Future>(futs: Vec<F>) -> Vec<F::Output> {
    let held = HELD.try_with(Arc::clone).ok().filter(|_| !futs.is_empty());
    // Branches still running. The last one to end is the caller going on: its count stays and
    // nothing is given back for it (however the fan-out ends: dropping `futs` drops them all).
    let left = AtomicUsize::new(futs.len());
    /// A branch's place in the count; `.2`: it ended (not dropped with its fan-out).
    struct Branch<'a>(Option<&'a Held>, &'a AtomicUsize, bool);
    impl Drop for Branch<'_> {
        fn drop(&mut self) {
            if let Some(h) = self.0
                && self.1.fetch_sub(1, Ordering::SeqCst) > 1
            {
                h.branch_ended(self.2);
            }
        }
    }
    if let Some(h) = &held {
        h.fan_out(futs.len());
    }
    let mut futs: Vec<Pin<Box<_>>> = futs
        .into_iter()
        .map(|f| {
            let mut branch = Branch(held.as_deref(), &left, false);
            Box::pin(async move {
                let out = f.await;
                branch.2 = true;
                drop(branch);
                out
            })
        })
        .collect();
    let mut out: Vec<Option<F::Output>> = futs.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (i, f) in futs.iter_mut().enumerate() {
            if out[i].is_some() {
                continue;
            }
            match f.as_mut().poll(cx) {
                Poll::Ready(v) => out[i] = Some(v),
                Poll::Pending => pending = true,
            }
        }
        if pending { Poll::Pending } else { Poll::Ready(()) }
    })
    .await;
    drop(futs);
    out.into_iter().map(|o| o.expect("polled to completion")).collect()
}

/// A request a full pool refused.
pub struct Rejected {
    pub pool: Arc<Pool>,
    stats: PoolStats,
}

impl Rejected {
    /// The `es_rejected_execution_exception` (429) for the work item `runnable` describes
    /// (`TimedRunnable{original=…}` as the pool would have run it).
    pub fn error(&self, runnable: &str) -> EsError {
        let nanos = (crate::time::now_millis() as u64).wrapping_mul(1_000_000);
        EsError::new(
            429,
            "es_rejected_execution_exception",
            format!(
                "rejected execution of TimedRunnable{{original={runnable}, creationTimeNanos={nanos}, startTimeNanos=0, finishTimeNanos=-1, failedOrRejected=false}} on {}",
                self.pool.describe(self.stats)
            ),
        )
    }

    /// The rejection of a search's query phase on a shard.
    pub fn search_error(&self) -> EsError {
        self.error(&format!("ActionRunnable#wrap[org.elasticsearch.search.SearchService$$Lambda/0x000000003884e400@{:x}]", lambda_hash()))
    }

    /// The rejection of a bulk's shard-level write (`indices:data/write/bulk[s][p]`).
    pub fn write_error(&self) -> EsError {
        self.error(&format!(
            "org.elasticsearch.action.support.replication.TransportReplicationAction$AsyncPrimaryAction/org.elasticsearch.action.ActionListenerImplementations$RunBeforeActionListener/ChannelActionListener{{TaskTransportChannel{{task=0}}{{DirectResponseChannel{{req=0}}{{indices:data/write/bulk[s][p]}}}}}}/org.elasticsearch.action.support.replication.TransportReplicationAction$$Lambda/0x0000000038766400@{:x}",
            lambda_hash()
        ))
    }

    /// The rejection of a single-shard read (`get`, `mget`, `explain`, term vectors) or `_analyze`.
    pub fn shard_error(&self) -> EsError {
        self.error(&format!("org.elasticsearch.action.support.single.shard.TransportSingleShardAction$AsyncSingleAction$1@{:x}", lambda_hash()))
    }
}

/// A Java identity hash for a rejected work item.
fn lambda_hash() -> u32 {
    static NEXT: AtomicU64 = AtomicU64::new(0x68d2_442d);
    (NEXT.fetch_add(0x9e37_79b9, Ordering::Relaxed) & 0x7fff_ffff) as u32
}

/// The gated pools of a node.
pub struct ThreadPools {
    search: Arc<Pool>,
    write: Arc<Pool>,
    get: Arc<Pool>,
    analyze: Arc<Pool>,
}

impl std::fmt::Debug for ThreadPools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadPools").field("search", &self.search.size).field("write", &self.write.size).finish()
    }
}

/// The processors pools are sized for: `node.processors`, else what the node reports (the
/// host's when it reports host metrics, one otherwise).
pub fn allocated_processors(config: &ClusterConfig) -> usize {
    config.processors().unwrap_or_else(|| if config.host_metrics { search_index::search::pool::cores() } else { 1 })
}

/// `size` and `queue_size` of a gated pool for `p` processors (Elasticsearch 9.5.5; OpenSearch
/// 3.9 for its dialect), before node settings.
pub fn default_size(d: Dialect, name: PoolName, p: usize) -> (usize, Option<usize>) {
    let p = p.max(1);
    let search_or_get = p * 3 / 2 + 1;
    match (d, name) {
        (Dialect::Elasticsearch, PoolName::Search) => (search_or_get, Some(search_or_get * 1000)),
        (Dialect::OpenSearch, PoolName::Search) => (search_or_get, Some(1000)),
        (Dialect::Elasticsearch, PoolName::Write) => (p, Some((750 * p).max(10_000))),
        (Dialect::OpenSearch, PoolName::Write) => (p, Some(10_000)),
        (Dialect::Elasticsearch, PoolName::Get) => (search_or_get, Some(1000)),
        (Dialect::OpenSearch, PoolName::Get) => (p, Some(1000)),
        (_, PoolName::Analyze) => (1, Some(16)),
    }
}

impl ThreadPools {
    pub fn new(config: &ClusterConfig) -> ThreadPools {
        let p = allocated_processors(config);
        let pool = |name: PoolName, tracked: bool| {
            let (mut size, mut queue) = default_size(config.dialect, name, p);
            let mut gate = match name {
                PoolName::Write => config.write_processors.unwrap_or(size),
                _ => size,
            };
            if let Some(s) = config.node_setting(&format!("thread_pool.{}.size", name.as_str())).and_then(|v| v.trim().parse::<usize>().ok()) {
                (size, gate) = (s.max(1), s.max(1));
            }
            if let Some(q) = config.node_setting(&format!("thread_pool.{}.queue_size", name.as_str())).and_then(|v| v.trim().parse::<i64>().ok()) {
                queue = usize::try_from(q).ok();
            }
            Pool::new(name, &config.node_name, size, gate, queue, tracked)
        };
        ThreadPools {
            search: pool(PoolName::Search, true),
            write: pool(PoolName::Write, true),
            get: pool(PoolName::Get, false),
            analyze: pool(PoolName::Analyze, false),
        }
    }

    pub fn pool(&self, name: PoolName) -> &Arc<Pool> {
        match name {
            PoolName::Search => &self.search,
            PoolName::Write => &self.write,
            PoolName::Get => &self.get,
            PoolName::Analyze => &self.analyze,
        }
    }

    /// A gated pool by name (`_cat/thread_pool`, node stats).
    pub fn by_name(&self, name: &str) -> Option<&Arc<Pool>> {
        [&self.search, &self.write, &self.get, &self.analyze].into_iter().find(|p| p.name.as_str() == name)
    }
}

/// Takes the pool slot a REST request's API needs (none for ungated APIs). A refusal is the
/// reply Elasticsearch gives when that pool rejects the request's work: searches fail every
/// shard (`search_phase_execution_exception`, 429), `_msearch` and `_bulk` answer 200 with
/// each item refused, single-document APIs fail with the rejection itself.
pub(crate) async fn admit_request(ctx: &crate::rest::Ctx<'_>) -> Result<Option<Admission>, crate::error::EsResult<crate::rest::Reply>> {
    let Some(name) = pool_of(ctx.api) else { return Ok(None) };
    admit_in_request(ctx.cluster.thread_pools.pool(name)).await.map_err(|r| rejection_reply(ctx, &r))
}

/// A slot of `pool` for a request ([`admit_request`]); `None` when it runs on its caller's slot
/// of that pool ([`rides_caller`]).
async fn admit_in_request(pool: &Arc<Pool>) -> Result<Option<Admission>, Rejected> {
    if rides_caller(pool) {
        return Ok(None);
    }
    // Pools are taken back in `PoolName` order after a wait, and an internal call that queues
    // holds the slot it's granted while its request takes back the others: so it may only take
    // a pool ranked at or below every pool its request holds (a write's enrich reload: `write`,
    // then an internal `_search`), or two requests could each hold the pool the other queues for.
    if cfg!(debug_assertions) {
        let lower = HELD
            .try_with(|h| h.pool.lock().iter().map(|(_, slot)| pool_name(slot)).filter(|held| (*held as u8) < pool.name as u8).min_by_key(|held| *held as u8))
            .ok()
            .flatten();
        assert!(lower.is_none(), "an internal call on the {} pool, above the {} pool its request holds", pool.name.as_str(), lower.map_or("", |l| l.as_str()));
    }
    // Queued, it holds none of the request's slots (an internal call's caller's) while every
    // branch of it waits: taking the pool's while it held the node's would be the order inversion
    // `settle` avoids. A free slot, or a full queue's refusal, answers at the first poll. A task
    // only from when the request holds the rest of its slots again: dropped while it takes them
    // back, the slot counts as no completed task.
    let granted = remote(async {
        pool.admit().await.map(|mut a| {
            a.completes = false;
            a
        })
    })
    .await;
    Ok(Some(granted.map(|mut a| {
        a.completes = true;
        a.started = Instant::now();
        a
    })?))
}

fn pool_name(slot: &PoolSlot) -> PoolName {
    match slot {
        PoolSlot::Held(a) => a.pool.name,
        PoolSlot::Out(p, _) => p.name,
    }
}

/// The pool a request will need, by its method and path alone (what the server queues for
/// before the request runs, [`crate::rest::handle_admitted`]).
pub fn pool_for<'a>(cluster: &'a crate::cluster::Cluster, method: &str, uri: &str) -> Option<&'a Arc<Pool>> {
    let path = uri.split_once('?').map_or(uri, |(p, _)| p);
    let method = crate::routes::Method::parse(&method.to_ascii_uppercase())?;
    match crate::routes::route_in(cluster.dialect, method, if path.is_empty() { "/" } else { path }) {
        crate::routes::Routed::Found(r) => pool_of(r.api).map(|name| cluster.thread_pools.pool(name)),
        _ => None,
    }
}

pub(crate) fn rejection_reply(ctx: &crate::rest::Ctx<'_>, r: &Rejected) -> crate::error::EsResult<crate::rest::Reply> {
    use crate::json::Value;
    use crate::rest::Reply;
    match ctx.api {
        Api::Msearch | Api::MsearchTemplate => {
            let items = crate::tasks::msearch_items(ctx);
            let responses = items.iter().map(|req| {
                let e = search_rejection(ctx.cluster, req, r);
                crate::obj! { "error" => e.to_value_with_root(false), "status" => 429 }
            });
            Reply::ok(crate::obj! { "took" => 0, "responses" => Value::Arr(responses.collect()) })
        }
        Api::Bulk => {
            let defaults = crate::write::WriteArgs::default();
            let items = crate::api::bulk::parse(&ctx.body, &defaults, ctx.path_param("index"), None, true, false)?;
            let out = items.iter().map(|it| {
                let id = it.args.id.clone().unwrap_or_else(crate::meta::names::time_based_id);
                let mut m = crate::json::Map::new();
                m.insert("_index".into(), it.index.clone().unwrap_or_default().into());
                m.insert("_id".into(), id.into());
                m.insert("status".into(), 429.into());
                m.insert("error".into(), r.write_error().to_value(false));
                let mut o = crate::json::Map::new();
                o.insert(it.action.name().into(), Value::Obj(m));
                Value::Obj(o)
            });
            Reply::ok(crate::obj! { "errors" => true, "took" => 0, "items" => Value::Arr(out.collect()) })
        }
        Api::Index | Api::Create | Api::Update | Api::Delete => Err(r.write_error()),
        _ if r.pool.name == PoolName::Search => {
            let body = ctx.body()?;
            let req = crate::search::parse_request(ctx, body.as_ref(), ctx.raw_json())?;
            Err(search_rejection(ctx.cluster, &req, r))
        }
        _ => Err(r.shard_error()),
    }
}

/// A search whose every shard's query phase the search pool refused.
fn search_rejection(cluster: &crate::cluster::Cluster, req: &crate::search::SearchRequest, r: &Rejected) -> EsError {
    use crate::json::Value;
    let st = cluster.state();
    let mut failures = Vec::new();
    let mut roots = Vec::new();
    for (idx, _, _) in crate::search::resolve_targets(cluster, &st, req).unwrap_or_default() {
        for shard in 0..idx.number_of_shards() {
            let e = r.search_error();
            failures.push(crate::obj! { "shard" => shard as i64, "index" => idx.name.clone(), "node" => cluster.node.id.clone(), "reason" => e.to_value(false) });
            roots.push(e);
        }
    }
    let first = roots.first().cloned().unwrap_or_else(|| r.search_error());
    EsError::new(429, "search_phase_execution_exception", "all shards failed")
        .with_meta("phase", "query")
        .with_meta("grouped", true)
        .with_meta("failed_shards", Value::Arr(failures))
        .caused_by(first.clone().caused_by(first))
        .with_root_causes(roots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(settings: &[(&str, &str)]) -> ClusterConfig {
        let mut c = ClusterConfig::new("n");
        c.node_settings = settings.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        c
    }

    /// `_cat/thread_pool` of Elasticsearch 9.5.5 with `node.processors` 1, 2, 16 and 36.
    #[test]
    fn sizes_match_elasticsearch() {
        let es = Dialect::Elasticsearch;
        for (p, search, write, get) in [(1, (2, 2000), (1, 10_000), (2, 1000)), (2, (4, 4000), (2, 10_000), (4, 1000)), (16, (25, 25_000), (16, 12_000), (25, 1000)), (36, (55, 55_000), (36, 27_000), (55, 1000))] {
            assert_eq!(default_size(es, PoolName::Search, p), (search.0, Some(search.1)), "search at {p}");
            assert_eq!(default_size(es, PoolName::Write, p), (write.0, Some(write.1)), "write at {p}");
            assert_eq!(default_size(es, PoolName::Get, p), (get.0, Some(get.1)), "get at {p}");
            assert_eq!(default_size(es, PoolName::Analyze, p), (1, Some(16)));
        }
        let pools = ThreadPools::new(&config(&[("node.processors", "2"), ("thread_pool.search.size", "3"), ("thread_pool.search.queue_size", "-1")]));
        assert_eq!((pools.search.size, pools.search.queue_size), (3, None));
        assert_eq!((pools.write.size, pools.write.queue_size), (2, Some(10_000)));
        // A shared node lets the write pool run more at once than it reports: the host stays hidden.
        let mut c = config(&[]);
        c.write_processors = Some(16);
        let pools = ThreadPools::new(&c);
        let runs = |p: &Pool| p.slots.available_permits();
        assert_eq!((pools.write.size, runs(&pools.write), pools.write.queue_size, runs(&pools.search)), (1, 16, Some(10_000), 2));
        c.node_settings.push(("thread_pool.write.size".into(), "1".into()));
        assert_eq!(runs(&ThreadPools::new(&c).write), 1);
    }

    #[tokio::test]
    async fn queues_then_rejects_with_the_executor_text() {
        let pools = ThreadPools::new(&config(&[("thread_pool.search.size", "2"), ("thread_pool.search.queue_size", "1")]));
        let pool = pools.pool(PoolName::Search).clone();
        let a = pool.admit().await.ok().unwrap();
        let b = pool.admit().await.ok().unwrap();
        let p2 = pool.clone();
        let waiter = tokio::spawn(async move { p2.admit().await.map(|_| ()).is_ok() });
        while pool.stats().queue == 0 {
            tokio::task::yield_now().await;
        }
        let Err(r) = pool.admit().await else { panic!("a full queue must reject") };
        let e = r.search_error();
        assert_eq!((e.status, e.kind.as_ref()), (429, "es_rejected_execution_exception"));
        let reason = e.reason();
        assert!(reason.starts_with("rejected execution of TimedRunnable{original=ActionRunnable#wrap[org.elasticsearch.search.SearchService$$Lambda/"), "{reason}");
        assert!(reason.contains("on TaskExecutionTimeTrackingEsThreadPoolExecutor[name = n/search, queue capacity = 1, task execution EWMA = "), "{reason}");
        assert!(reason.ends_with("[Running, pool size = 2, active threads = 2, queued tasks = 1, completed tasks = 0]]"), "{reason}");
        assert_eq!(pool.stats(), PoolStats { threads: 2, queue: 1, active: 2, rejected: 1, largest: 2, completed: 0 });
        drop(a);
        assert!(waiter.await.unwrap(), "the queued request runs once a slot frees");
        drop(b);
        assert_eq!(pool.stats(), PoolStats { threads: 2, queue: 0, active: 0, rejected: 1, largest: 2, completed: 3 });
    }

    #[tokio::test]
    async fn a_dropped_waiter_leaves_the_queue() {
        let pools = ThreadPools::new(&config(&[("thread_pool.get.size", "1"), ("thread_pool.get.queue_size", "1")]));
        let pool = pools.pool(PoolName::Get).clone();
        let a = pool.admit().await.ok().unwrap();
        let waiting = tokio::time::timeout(std::time::Duration::from_millis(20), pool.admit()).await;
        assert!(waiting.is_err());
        assert_eq!(pool.stats().queue, 0);
        drop(a);
        assert!(pool.admit().await.is_ok());
    }

    /// A node whose take-back waits for the test to open `gate`: counts the take-backs in flight
    /// and whether the request holds its slots.
    struct Gated {
        taking: AtomicUsize,
        most: AtomicUsize,
        held: std::sync::atomic::AtomicBool,
        gate: tokio::sync::Semaphore,
    }

    impl NodeSlots for Gated {
        fn give_back(&self) {
            self.held.store(false, Ordering::SeqCst);
        }

        fn take_back(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async move {
                let n = self.taking.fetch_add(1, Ordering::SeqCst) + 1;
                self.most.fetch_max(n, Ordering::SeqCst);
                self.gate.acquire().await.unwrap().forget();
                self.taking.fetch_sub(1, Ordering::SeqCst);
                self.held.store(true, Ordering::SeqCst);
            })
        }
    }

    async fn until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..1000 {
            if f() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("never: {what}");
    }

    /// Branches of one request (a by-query run's slices, a wave of embedding calls): one
    /// branch's CPU runs inside the slots while its sibling waits; they go back once every branch
    /// waits; and when both waits end together they're taken back once, the second branch
    /// waiting for the first's take-back.
    #[tokio::test]
    async fn branches_give_slots_back_only_while_all_wait_and_take_them_back_once() {
        let node = Arc::new(Gated { taking: AtomicUsize::new(0), most: AtomicUsize::new(0), held: true.into(), gate: tokio::sync::Semaphore::new(0) });
        let slots: Arc<dyn NodeSlots> = node.clone();
        let n = node.clone();
        holding(Some(slots), async move {
            let (ta, ra) = tokio::sync::oneshot::channel::<()>();
            let (tb, rb) = tokio::sync::oneshot::channel::<()>();
            let a: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
                remote(async move { ra.await.ok() }).await;
            });
            let m = n.clone();
            let b: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
                tokio::task::yield_now().await;
                assert!(m.held.load(Ordering::SeqCst), "a branch ran its CPU work while its sibling waited, holding no slot");
                remote(async move { rb.await.ok() }).await;
                assert!(m.held.load(Ordering::SeqCst), "a branch went on after its wait holding no slot");
            });
            let driver = async {
                until("every branch waits, the slots go back", || !n.held.load(Ordering::SeqCst)).await;
                ta.send(()).unwrap();
                tb.send(()).unwrap();
                until("a take-back starts", || n.taking.load(Ordering::SeqCst) == 1).await;
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                n.gate.add_permits(2);
            };
            tokio::join!(join_branches(vec![a, b]), driver);
        })
        .await;
        assert_eq!(node.most.load(Ordering::SeqCst), 1, "take-backs of one request in flight at once");
        assert!(node.held.load(Ordering::SeqCst));
    }

    fn gated(permits: usize) -> Arc<Gated> {
        Arc::new(Gated { taking: AtomicUsize::new(0), most: AtomicUsize::new(0), held: true.into(), gate: tokio::sync::Semaphore::new(permits) })
    }

    /// A fan-out inside a branch (a by-query slice's `semantic_text` embedding wave): when its
    /// last branch ends, the branch it ran in goes on holding the slots, whether the wave was
    /// answered at once or waited, while a sibling branch (another slice's throttle delay) waits.
    /// Cancelled, nested fan-outs balance their counts and give nothing back while one ran.
    #[tokio::test]
    async fn a_nested_fan_out_ends_into_its_branch_holding_the_slots() {
        let node = gated(16);
        let slots: Arc<dyn NodeSlots> = node.clone();
        let (n, m) = (node.clone(), node.clone());
        holding(Some(slots), async move {
            let (ta, ra) = tokio::sync::oneshot::channel::<()>();
            let (tb, rb) = tokio::sync::oneshot::channel::<()>();
            let a: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
                tokio::task::yield_now().await;
                join_branches(vec![async {}]).await;
                assert!(n.held.load(Ordering::SeqCst), "the slice went on after a wave answered at once holding no slot");
                join_branches(vec![async move {
                    remote(async move { ra.await.ok() }).await;
                }])
                .await;
                assert!(n.held.load(Ordering::SeqCst), "the slice went on after a wave that waited holding no slot");
                tb.send(()).unwrap();
            });
            let b: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
                remote(async move { rb.await.ok() }).await;
            });
            let driver = async {
                until("the wave waits too, the slots go back", || !m.held.load(Ordering::SeqCst)).await;
                ta.send(()).unwrap();
            };
            tokio::join!(join_branches(vec![a, b]), driver);
            // The same fan-outs cancelled (a `select!` drops them): the counts come back; with a
            // branch still running nothing is given back on the way out, and with every branch
            // waiting the slots are owed until settled.
            let flows = || HELD.with(|h| {
                let f = h.flows.lock();
                (f.live, f.waiting, f.out)
            });
            type B = Pin<Box<dyn Future<Output = ()> + Send>>;
            let forever = || -> B { Box::pin(async { remote(std::future::pending::<()>()).await }) };
            for running in [true, false] {
                let inner: B = if running { Box::pin(std::future::pending()) } else { forever() };
                let a: B = Box::pin(async move {
                    join_branches(vec![forever(), inner]).await;
                });
                tokio::select! {
                    biased;
                    _ = join_branches(vec![a, forever()]) => {}
                    _ = async {
                        for _ in 0..5 {
                            tokio::task::yield_now().await;
                        }
                    } => {}
                }
                assert_eq!(flows(), (1, 0, !running), "cancelled with a branch running: {running}");
                assert_eq!(m.held.load(Ordering::SeqCst), running);
                settle().await;
                assert!(m.held.load(Ordering::SeqCst));
            }
        })
        .await;
        assert!(node.held.load(Ordering::SeqCst));
    }

    /// An internal call dropped by its caller's timeout while all of it waited (chat's
    /// retrieval): the caller is owed its slots until it settles.
    #[tokio::test]
    async fn a_caller_that_drops_a_waiting_internal_call_settles_its_slots() {
        let node = gated(16);
        let slots: Arc<dyn NodeSlots> = node.clone();
        let n = node.clone();
        holding(Some(slots), async move {
            tokio::select! {
                biased;
                _ = holding(None, remote(std::future::pending::<()>())) => {}
                _ = tokio::task::yield_now() => {}
            }
            assert!(!n.held.load(Ordering::SeqCst), "the internal call's wait gave the caller's slots back");
            settle().await;
            assert!(n.held.load(Ordering::SeqCst), "settled");
        })
        .await;
    }

    /// A node of one running slot shared by every request, granted in FIFO order (the fair queue
    /// within one cluster).
    struct OneSlot {
        sem: Arc<tokio::sync::Semaphore>,
        held: Mutex<Option<tokio::sync::OwnedSemaphorePermit>>,
    }

    impl NodeSlots for OneSlot {
        fn give_back(&self) {
            let p = self.held.lock().take();
            drop(p);
        }

        fn take_back(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(async move {
                let p = self.sem.clone().acquire_owned().await.unwrap();
                *self.held.lock() = Some(p);
            })
        }
    }

    /// A request's place on [`OneSlot`]'s node, admitted holding the slot.
    fn one_slot(sem: &Arc<tokio::sync::Semaphore>) -> Arc<dyn NodeSlots> {
        Arc::new(OneSlot { sem: sem.clone(), held: Mutex::new(Some(sem.clone().try_acquire_owned().unwrap())) })
    }

    /// Two requests take back the same two slots after their waits: Q (a `_search` waiting on its
    /// inference endpoint) its own `search` slot and the node's; W (chat's `_answer`, a watch's
    /// `_execute`: no `search` slot of its own) the node's and its internal `_search`'s `search`
    /// slot. W's wait ends while another tenant holds the node's one slot, then Q's. Taking the
    /// node's before a pool's, W would hold the node and queue for the `search` slot Q holds,
    /// while Q waits for the node: every running slot of the node could stall that way. Pools
    /// come back first, so W takes `search`, then the node, and both end.
    #[tokio::test]
    async fn pool_slots_come_back_before_the_nodes_so_two_requests_never_wait_on_each_other() {
        let search = Pool::new(PoolName::Search, "n", 1, 1, Some(10), true);
        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let idle = || search.stats().active == 0 && sem.available_permits() == 1;
        let (tq, rq) = tokio::sync::oneshot::channel::<()>();
        let (tw, rw) = tokio::sync::oneshot::channel::<()>();
        let s = search.clone();
        let q = tokio::spawn(holding(Some(one_slot(&sem)), async move {
            let _h = hold(Some(s.admit().await.ok().unwrap()));
            remote(async { rq.await.ok() }).await;
        }));
        until("Q waits holding nothing", idle).await;
        let s = search.clone();
        let w = tokio::spawn(holding(Some(one_slot(&sem)), async move {
            holding(None, async move {
                let _h = hold(Some(s.admit().await.ok().unwrap()));
                remote(async { rw.await.ok() }).await;
            })
            .await
        }));
        until("W waits holding nothing", idle).await;
        let other_tenant = sem.clone().acquire_owned().await.unwrap();
        tw.send(()).unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tq.send(()).unwrap();
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        drop(other_tenant);
        let both = tokio::time::timeout(Duration::from_secs(2), async { (q.await.is_ok(), w.await.is_ok()) }).await;
        assert_eq!(both.ok(), Some((true, true)), "deadlock: one holds the search slot and waits for the node, the other holds the node and waits for the search slot");
    }

    /// The same two requests at admission, through `rest::handle`: W (chat's `_answer`, a watch's
    /// `_execute`), holding the node's one slot, makes an internal `_search` while Q holds the only
    /// `search` slot and queues for the node. W's internal call queues for `search` holding
    /// nothing, so Q takes the node, ends, and W goes on.
    #[tokio::test]
    async fn an_internal_call_queues_for_its_pool_holding_no_node_slot() {
        let mut cfg = crate::ClusterConfig::new("c");
        cfg.node_settings = vec![("thread_pool.search.size".into(), "1".into())];
        let c = Arc::new(crate::Cluster::open(cfg, Arc::new(crate::MemoryStore::new())).await.unwrap());
        let search = c.thread_pools.pool(PoolName::Search).clone();
        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let (tq, rq) = tokio::sync::oneshot::channel::<()>();
        let (tw, rw) = tokio::sync::oneshot::channel::<()>();
        let s = search.clone();
        let q = tokio::spawn(holding(Some(one_slot(&sem)), async move {
            let _h = hold(Some(s.admit().await.ok().unwrap()));
            remote(async { rq.await.ok() }).await;
        }));
        until("Q waits holding nothing", || search.stats().active == 0 && sem.available_permits() == 1).await;
        let w = tokio::spawn(holding(Some(one_slot(&sem)), {
            let c = c.clone();
            async move {
                // CPU work, holding the node's slot.
                let _ = rw.await;
                crate::rest::handle(&c, crate::EsRequest::json("POST", "/_search", "{}".to_string())).await.status
            }
        }));
        until("W holds the node", || sem.available_permits() == 0).await;
        tq.send(()).unwrap();
        until("Q took its search slot back and queues for the node", || search.stats().active == 1).await;
        tw.send(()).unwrap();
        let both = tokio::time::timeout(Duration::from_secs(5), async { (q.await.is_ok(), w.await.ok()) }).await;
        assert_eq!(both.ok(), Some((true, Some(200))), "deadlock: W holds the node and queues for search, Q holds search and queues for the node");
    }

    /// EQL's internal point in time and `_search` pages admit on the `search` pool their caller
    /// already holds a slot of (as SQL's and MVT's do): with one slot (and so whenever callers hold
    /// every slot) they run on the caller's slot instead of waiting for it forever.
    #[tokio::test]
    async fn an_internal_call_runs_on_its_callers_slot_of_the_same_pool() {
        let mut cfg = crate::ClusterConfig::new("c");
        cfg.node_settings = vec![("thread_pool.search.size".into(), "1".into())];
        let c = crate::Cluster::open(cfg, Arc::new(crate::MemoryStore::new())).await.unwrap();
        let doc = r#"{"@timestamp":"2020-01-01T00:00:00Z","event":{"category":"process"}}"#;
        let r = crate::rest::handle(&c, crate::EsRequest::json("PUT", "/t/_doc/1?refresh=true", doc.to_string())).await;
        assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
        let eql = crate::rest::handle(&c, crate::EsRequest::json("POST", "/t/_eql/search", r#"{"query":"process where true"}"#.to_string()));
        let r = tokio::time::timeout(std::time::Duration::from_secs(10), eql).await.expect("an EQL search waited for its own internal search's slot");
        let body = String::from_utf8_lossy(&r.body).into_owned();
        assert_eq!(r.status, 200, "{body}");
        assert!(body.contains(r#""_id":"1""#), "{body}");
        assert_eq!(c.thread_pools.pool(PoolName::Search).stats().active, 0);
    }
}
