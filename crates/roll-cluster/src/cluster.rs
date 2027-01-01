//! The lease state machine: membership, leases with self-fencing, placement, routing, guards,
//! handoff, rebalancing, draining and the background threads that drive them.

use crate::backend::{Backend, Given, Holder, LeaseState, Registration, Timing};
use crate::{Error, Result, clock, placement, sign};
use axum::extract::MatchedPath;
use axum::http::Method;
use parking_lot::{Mutex, MutexGuard};
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

use crate::ClusterConfig;

/// A member of the cluster: its id and the base URL it's reached at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Node {
    pub id: String,
    pub url: String,
}

/// A change of ownership on this node. For each key, a subscriber sees `Acquired` and `Lost`
/// strictly alternating, starting with `Acquired`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ownership {
    /// This node now holds `key`. `epoch` goes up every time the holder changes.
    Acquired { key: String, epoch: i64 },
    /// This node no longer holds `key` (handed off, fenced, or taken by another node).
    Lost { key: String },
}

/// Where a request for a key runs.
pub enum Route {
    /// Here: this node holds a valid lease. The guard counts the request as in flight.
    Local(Guard),
    /// On another node, which holds a valid lease (or should take the key): forward it there.
    Forward(Node),
    /// Nowhere right now (the key is being handed off, this node's lease is past its local
    /// deadline, the holder is dead but its lease hasn't expired yet, or no node is live): ask
    /// again after `retry_after`.
    Unavailable { retry_after: Duration },
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Route::Local(g) => write!(f, "Local({} @{})", g.key, g.epoch),
            Route::Forward(n) => write!(f, "Forward({})", n.id),
            Route::Unavailable { retry_after } => write!(f, "Unavailable({retry_after:?})"),
        }
    }
}

/// One tenure of a key on this node: from acquiring it to losing it.
struct Tenure {
    /// No other one of this process has it.
    number: u64,
    inflight: AtomicUsize,
    /// Who they are, by when they came.
    under: Mutex<Under>,
    /// When a guard was last granted or dropped (ms on [`clock::now`]): how long the key has
    /// been idle.
    last_active: AtomicU64,
    /// Becomes true when the key starts being handed off or is lost.
    ending: watch::Sender<bool>,
    /// [`Guard::unheld`].
    unheld: AtomicBool,
}

/// The guards of a key that are out: what they're for, and since when (on [`clock::now`]).
#[derive(Default)]
struct Under {
    count: u64,
    guards: BTreeMap<u64, (Duration, What)>,
}

/// What a guard is for, as a log line says it: never a path or an id.
enum What {
    /// Work of this node's own: where it took its guard.
    At(&'static Location<'static>),
    Request(Method, Option<MatchedPath>),
}

const USUAL: [Method; 9] = [Method::GET, Method::HEAD, Method::POST, Method::PUT, Method::PATCH, Method::DELETE, Method::OPTIONS, Method::CONNECT, Method::TRACE];

impl std::fmt::Display for What {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            What::At(l) => write!(f, "{}:{}", l.file().trim_start_matches("crates/"), l.line()),
            // (A method is the client's own word, as long as it likes.)
            What::Request(m, p) => write!(f, "{} {}", if USUAL.contains(m) { m.as_str() } else { "other" }, p.as_ref().map_or("unmatched", |p| p.as_str())),
        }
    }
}

impl Under {
    /// The few that have been there for longest: `POST /v1/code/repos/{owner}/{repo}/land 31.2s, …`.
    fn longest(&self, now: Duration) -> String {
        let few = self.guards.values().take(5).map(|(since, what)| format!("{what} {:.1}s", now.saturating_sub(*since).as_secs_f64()));
        few.collect::<Vec<_>>().join(", ")
    }
}

struct Held {
    epoch: i64,
    /// Until when (on [`clock::now`]) the lease may be acted on.
    deadline: Duration,
    /// When a handoff started.
    handoff: Option<Duration>,
    tenure: Arc<Tenure>,
    /// Placement cache: (nodes generation, whether this node is still preferred).
    pref: (u64, bool),
    /// When its handoff completes, delete the lease (an idle key, a deleted repo) instead of
    /// expiring it for the preferred node to take.
    retire: bool,
}

#[derive(Clone)]
struct NodeRow {
    node: Node,
    zone: Option<String>,
    draining: bool,
}

fn zone_in(nodes: &[NodeRow], id: &str) -> Option<String> {
    nodes.iter().find(|n| n.node.id == id).and_then(|n| n.zone.clone())
}

struct State {
    held: HashMap<String, Held>,
    /// Keys this node wants gone: if the backend still says they're ours (a release that
    /// failed, a handoff that was fenced), they're released again instead of adopted. With their epochs.
    release: HashMap<String, i64>,
    /// Live nodes, as of the last refresh.
    nodes: Vec<NodeRow>,
    /// Bumped whenever the set of eligible nodes changes (placement cache).
    nodes_gen: u64,
    eligible: Vec<String>,
    remote: HashMap<String, Known>,
    /// Keys whose holder somebody is asking for, or that had none a moment ago.
    asked: HashMap<String, Asked>,
    subs: Vec<mpsc::UnboundedSender<Ownership>>,
    /// Singletons this node may not try to take again before the given time.
    singleton_backoff: HashMap<String, Duration>,
    /// Keys being handed off.
    handoffs: HashSet<String>,
    /// Leases this node no longer holds and hasn't given back yet, with their epochs, and whether they're deleted.
    giving: std::collections::VecDeque<(String, i64, bool)>,
    /// So many of them wait at a time: about as many as were given back in the last go. A lease that waits has no owner.
    pace: usize,
    /// No held lease's deadline is before this (a lower bound; `None` when nothing's held).
    earliest: Option<Duration>,
}

impl State {
    /// This node holds no lease any more, and has given back those it had.
    fn has_none(&self) -> bool {
        self.held.is_empty() && self.giving.is_empty()
    }

    /// Nothing is left to give back of lease `k`: the backend has it, or this node has taken it again.
    fn given(&mut self, k: &str) {
        self.release.remove(k);
        self.giving.retain(|g| g.0 != k);
    }
}

/// Which node has a key.
struct Known {
    node: Node,
    until: Duration,
    /// So long it is kept also if it didn't help ([`Cluster::forget`]).
    keep: Duration,
}

/// An answer holds for so long, and up to half as long again, for everybody who asks. A dead node's lease names it for some
/// seconds, and all who wait for the next one would ask the backend again and again.
const HOLDS: Duration = Duration::from_millis(100);

/// (Not all nodes ask again at one moment.)
fn holds() -> Duration {
    HOLDS + Duration::from_millis(RandomState::new().hash_one(0) % (HOLDS.as_millis() as u64 / 2))
}

enum Asked {
    /// Who asks says it here.
    Now(watch::Receiver<Option<Said>>),
    /// Nobody had it.
    Nowhere { until: Duration, retry_after: Duration },
}

/// What came of a question, for the others who had it too.
#[derive(Clone)]
pub(crate) enum Said {
    /// Each needs a guard of their own.
    Here,
    At(Node),
    Nowhere { retry_after: Duration },
    Failed(String),
}

/// How somebody gets to know who holds a key.
pub(crate) enum Ask {
    /// By asking, for others too.
    Backend(watch::Sender<Option<Said>>),
    /// Somebody else is asking.
    Others(watch::Receiver<Option<Said>>),
    /// It was asked just now.
    Nowhere { retry_after: Duration },
}

#[derive(Default)]
struct Flags {
    stop: AtomicBool,
    draining: AtomicBool,
    /// Joined held ([`ClusterConfig::held`]): out of placement until [`Cluster::serve`].
    held: AtomicBool,
    left: AtomicBool,
    superseded: AtomicBool,
}

/// What happened to this node's leases since it joined: counters only go up. The node's
/// process reports them (rolld publishes them as metrics); this crate does no I/O for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Keys this node handed to another node (drain, rebalancing, an idle or retired key).
    pub handoffs: u64,
    /// Handoffs that didn't go cleanly: they timed out with requests still in flight, their
    /// release didn't reach the backend (the lease lapses instead, so the key is unavailable
    /// for up to a lease length), or a drain ended with the key still held.
    pub handoff_failures: u64,
    /// Leases this node took from a holder that never released them (it died, was cut off,
    /// or left with requests in flight). Planned handoffs don't count.
    pub takeovers: u64,
    /// Leases this node stopped using because it couldn't renew them in time (self-fencing),
    /// or because a renewal found them gone.
    pub fenced: u64,
}

#[derive(Default)]
struct Counters {
    handoffs: AtomicU64,
    handoff_failures: AtomicU64,
    takeovers: AtomicU64,
    fenced: AtomicU64,
}

fn bump(c: &AtomicU64, n: usize) {
    c.fetch_add(n as u64, Ordering::Relaxed);
}

#[derive(Default)]
pub(crate) struct Faults {
    pub freeze: AtomicBool,
    #[cfg(debug_assertions)]
    pub suspend: AtomicBool,
    pub fail_db: AtomicBool,
    /// Each of its calls takes this long before it fails.
    pub fail_after_ms: AtomicU64,
}

#[derive(Default)]
struct Health {
    heartbeat_ok: Option<Duration>,
    renew_ok_sent: Option<Duration>,
}

pub(crate) struct Inner {
    pub(crate) cfg: ClusterConfig,
    backend: Box<dyn Backend>,
    validity: Duration,
    state: Mutex<State>,
    /// Serializes this node's lease writes (acquire, renew, release) with the local state
    /// changes that follow them, so the two never disagree in a way another write could see.
    /// Lock order: `ops` before `state`.
    ops: Mutex<()>,
    /// Held by the one of those that ask for a single lease who may wait for `ops` ([`Inner::acquire_one`]). Before `ops`.
    turn: Mutex<()>,
    /// How many ask for one now.
    asking: AtomicUsize,
    flags: Flags,
    pub(crate) faults: Faults,
    counters: Counters,
    health: Mutex<Health>,
    tick: OnceLock<Thread>,
    watchdog: OnceLock<Thread>,
    pub(crate) http: reqwest::Client,
    pub(crate) looked: crate::hop::Looked,
    pub(crate) room: crate::keep::Room,
    pub(crate) waits: crate::forward::Waits,
    /// Answers still being sent, whose keys may move, and clients' connections ([`Stay`]).
    staying: AtomicUsize,
}

/// A request (or unit of work) in flight on a key this node owns. While any guard of a key is
/// alive, a handoff of the key waits (up to `handoff_timeout`).
///
/// Keep it alive for as long as the work runs: a handler that returns a streamed body (an event
/// stream, a git pack) should move the guard into the stream, or the handoff won't wait for it.
/// Long-lived holders (event streams) should end when [`Guard::ending`] resolves: the key is
/// being handed off or was lost.
pub struct Guard {
    inner: Arc<Inner>,
    key: String,
    epoch: i64,
    tenure: Arc<Tenure>,
    /// Its place in [`Tenure::under`].
    place: u64,
}

impl Guard {
    pub fn key(&self) -> &str {
        &self.key
    }

    /// It's for this request, should a handoff wait for it in vain.
    pub(crate) fn of_request(&self, method: Method, route: Option<MatchedPath>) {
        if let Some((_, what)) = self.tenure.under.lock().guards.get_mut(&self.place) {
            *what = What::Request(method, route);
        }
    }

    /// The work needs its key no more, which may move now. What is left is an answer to send: keep the [`Stay`] until it's sent
    /// ([`Stay::until_sent`]).
    pub fn let_go(self) -> Stay {
        self.inner.staying.fetch_add(1, Ordering::AcqRel);
        Stay(self.inner.clone())
    }

    /// The lease epoch this guard was granted under.
    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    /// The number of the stay on this node this guard was granted in ([`Cluster::tenure`]).
    pub fn tenure(&self) -> u64 {
        self.tenure.number
    }

    /// Whether nobody else may still be finishing something for the key: there was no lease of it when this stay began (the
    /// last holder had given it up as idle, [`Cluster::release_if_idle`], or there never was one), or this node has put that
    /// out of the way ([`Guard::settle`]). False for a key that moved, whose holder is told after its lease went; for one
    /// whose lease ran out; and where it can't be told.
    pub fn unheld(&self) -> bool {
        self.tenure.unheld.load(Ordering::Acquire)
    }

    /// What an earlier holder may still do for the key can do no harm any more, for as long as this stay lasts.
    pub fn settle(&self) {
        self.tenure.unheld.store(true, Ordering::Release);
    }

    /// Whether the key is still held under this guard's epoch, within its local deadline, and
    /// not being handed off. Long operations can check this before committing to more work;
    /// correctness must still come from compare-and-swap writes.
    pub fn is_valid(&self) -> bool {
        if *self.tenure.ending.borrow() {
            return false;
        }
        let st = self.inner.state.lock();
        st.held.get(&self.key).is_some_and(|h| Arc::ptr_eq(&h.tenure, &self.tenure) && h.deadline > clock::now() && h.handoff.is_none())
    }

    /// Whether the key is still this node's, also while it's being handed off: until the last guard on it is gone or
    /// `handoff_timeout` is over, no other node can take it. It's renewed meanwhile like any other, and this says no as soon as a
    /// renewal is too late (the local deadline) or finds it gone. For finishing what began before the handoff; what is new asks
    /// [`Guard::is_valid`]. As there, correctness must still come from compare-and-swap writes.
    pub fn is_held(&self) -> bool {
        let st = self.inner.state.lock();
        st.held.get(&self.key).is_some_and(|h| Arc::ptr_eq(&h.tenure, &self.tenure) && h.deadline > clock::now())
    }

    /// Whether the key started being handed off or was lost.
    pub fn is_ending(&self) -> bool {
        *self.tenure.ending.borrow()
    }

    /// Resolves when the key starts being handed off or is lost. Not tied to the guard's
    /// lifetime, so it can be polled next to the work it should stop.
    pub fn ending(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut rx = self.tenure.ending.subscribe();
        async move {
            let _ = rx.wait_for(|v| *v).await;
        }
    }
}

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guard").field("key", &self.key).field("epoch", &self.epoch).finish()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.tenure.last_active.store(now_ms(), Ordering::Relaxed);
        self.tenure.under.lock().guards.remove(&self.place);
        let before = self.tenure.inflight.fetch_sub(1, Ordering::AcqRel);
        if before == 1 && *self.tenure.ending.borrow() {
            // A handoff may be waiting for this one.
            self.inner.wake_tick();
        }
    }
}

/// An answer that this node is still sending, after [`Guard::let_go`], or clients' connections that it still carries
/// ([`Cluster::stay`]). A node that drains stays a member until the last of them is over, for up to `handoff_timeout`, or
/// [`CARRIES_ON`] after its last key went: the others end what they pass on from a node that is gone, and what comes by it.
pub struct Stay(Arc<Inner>);

impl Drop for Stay {
    fn drop(&mut self) {
        self.0.staying.fetch_sub(1, Ordering::AcqRel);
    }
}

/// So long at least a node that drains waits for what it carries ([`Stay`]) once it holds no key, if its time isn't over.
const CARRIES_ON: Duration = Duration::from_secs(10);

/// How many pages of expired leases one sweep reads at most.
const SWEEP_PAGES: usize = 16;
/// Keys the sweeper asks the backend for at once. (It gets to as many as there is time for: [`Confirmed::asked`].)
const PIECE: usize = 64;
/// How many leases a node gives back in its first go. (See [`State::pace`].)
const FIRST_PACE: usize = 8;
/// How long `route` waits for another lease write of this node before answering Unavailable.
const ROUTE_OPS_WAIT: Duration = Duration::from_secs(2);

enum Local {
    Guard(Guard),
    Busy(Duration),
    None,
}

/// The leases a sweep found that this node is to take. It takes them a piece at a time, and everything else the lease
/// thread has to do goes on in between, renewals first.
struct Taking {
    keys: std::collections::VecDeque<String>,
    /// Pages this sweep may still read; 0: it is over once `keys` are.
    pages: usize,
}

impl Taking {
    fn over(&self) -> bool {
        self.keys.is_empty() && self.pages == 0
    }
}

impl Inner {
    fn me(&self) -> &str {
        &self.cfg.node_id
    }

    /// The backend, unless a test made it unreachable.
    fn backend(&self) -> Result<&dyn Backend> {
        if self.faults.fail_db.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(self.faults.fail_after_ms.load(Ordering::SeqCst)));
            return Err(Error::Fault("the cluster backend is unreachable from this node (test fault)"));
        }
        Ok(&*self.backend)
    }

    fn no_acquire(&self) -> bool {
        self.flags.draining.load(Ordering::SeqCst)
            || self.flags.held.load(Ordering::SeqCst)
            || self.flags.left.load(Ordering::SeqCst)
            || self.flags.superseded.load(Ordering::SeqCst)
    }

    pub(crate) fn wake_tick(&self) {
        if let Some(t) = self.tick.get() {
            t.unpark();
        }
    }

    fn emit(st: &mut State, ev: Ownership) {
        st.subs.retain(|s| s.send(ev.clone()).is_ok());
    }

    /// Stop holding `key` locally: end its guards' tenure and tell subscribers.
    fn drop_held(&self, st: &mut State, key: &str, why: &str) -> Option<Held> {
        let h = st.held.remove(key)?;
        // Many at a time leave no room behind that nobody needs: an idle node holds next to nothing.
        if st.held.capacity() > 64 && st.held.len() < st.held.capacity() / 8 {
            st.held.shrink_to(st.held.len() * 2);
        }
        h.tenure.ending.send_replace(true);
        st.remote.remove(key);
        st.handoffs.remove(key);
        tracing::info!(node = %self.me(), key, epoch = h.epoch, why, "lease lost");
        Self::emit(st, Ownership::Lost { key: key.to_string() });
        Some(h)
    }

    fn adopt(&self, st: &mut State, key: &str, epoch: i64, deadline: Duration, unheld: bool, why: &str) {
        let (ending, _) = watch::channel(false);
        static NUMBERS: AtomicU64 = AtomicU64::new(1);
        let tenure = Arc::new(Tenure { number: NUMBERS.fetch_add(1, Ordering::Relaxed), inflight: AtomicUsize::new(0), under: Default::default(), last_active: AtomicU64::new(now_ms()), ending, unheld: AtomicBool::new(unheld) });
        // Placement is computed on first use (no generation matches `u64::MAX`).
        st.held.insert(key.to_string(), Held { epoch, deadline, handoff: None, tenure, pref: (u64::MAX, true), retire: false });
        st.earliest = Some(st.earliest.map_or(deadline, |e| e.min(deadline)));
        st.given(key);
        st.remote.remove(key);
        st.singleton_backoff.remove(key);
        tracing::info!(node = %self.me(), key, epoch, why, "lease acquired");
        Self::emit(st, Ownership::Acquired { key: key.to_string(), epoch });
    }

    /// Fence every lease past its local deadline. Returns the earliest deadline still ahead.
    fn fence_expired(&self) -> Option<Duration> {
        let now = clock::now();
        let mut st = self.state.lock();
        // `earliest` is a lower bound (renewals only push deadlines out), so nothing can have
        // expired before it.
        if let Some(e) = st.earliest
            && now < e
        {
            return Some(e);
        }
        let expired: Vec<String> = st.held.iter().filter(|(_, h)| h.deadline <= now).map(|(k, _)| k.clone()).collect();
        bump(&self.counters.fenced, expired.len());
        for k in expired {
            self.drop_held(&mut st, &k, "its lease passed its local deadline without a renewal");
        }
        st.earliest = st.held.values().map(|h| h.deadline).min();
        st.earliest
    }

    // ---- membership ----

    fn heartbeat(&self) -> Result<()> {
        let sent = clock::now();
        match self.backend()?.heartbeat(self.flags.draining.load(Ordering::SeqCst) || self.flags.held.load(Ordering::SeqCst)) {
            Err(Error::Superseded) => {
                self.supersede();
                return Err(Error::Superseded);
            }
            r => r?,
        }
        self.health.lock().heartbeat_ok = Some(sent);
        Ok(())
    }

    /// Another process now runs as this node id: stop being a member at once.
    fn supersede(&self) {
        if self.flags.superseded.swap(true, Ordering::SeqCst) {
            return;
        }
        tracing::error!(node = %self.me(), "another process joined with this node id; this one stops owning anything");
        let mut st = self.state.lock();
        let keys: Vec<String> = st.held.keys().cloned().collect();
        for k in keys {
            self.drop_held(&mut st, &k, "this node id was taken over by another process");
        }
        // (Those on their way back are the other process's to settle.)
        st.giving.clear();
    }

    pub(crate) fn has_member(&self, url: &str) -> bool {
        self.state.lock().nodes.iter().any(|n| n.node.url == url)
    }

    pub(crate) fn refresh_nodes(&self) -> Result<()> {
        let rows: Vec<NodeRow> =
            self.backend()?.members()?.into_iter().map(|m| NodeRow { node: m.node, zone: m.zone, draining: m.draining }).collect();
        let mut st = self.state.lock();
        st.nodes = rows;
        self.recompute_eligible(&mut st);
        Ok(())
    }

    fn recompute_eligible(&self, st: &mut State) {
        let me_out = self.no_acquire();
        let eligible: Vec<String> =
            st.nodes.iter().filter(|n| !n.draining && !(me_out && n.node.id == self.me())).map(|n| n.node.id.clone()).collect();
        if eligible != st.eligible {
            st.eligible = eligible;
            st.nodes_gen += 1;
        }
    }

    fn preferred_in(&self, st: &State, key: &str) -> Option<Node> {
        let id = placement::place(key, &st.eligible, |id| zone_in(&st.nodes, id))?;
        st.nodes.iter().find(|n| n.node.id == id).map(|n| n.node.clone())
    }

    // ---- leases ----

    /// Renew every lease of this node (one write), then reconcile local state with what the
    /// backend says we hold.
    fn renew(&self) -> Result<()> {
        let _ops = self.ops.lock();
        let confirmed = match self.backend()?.renew() {
            Err(Error::Superseded) => {
                self.supersede();
                return Err(Error::Superseded);
            }
            r => r?,
        };
        let (rows, sent) = (confirmed.leases, confirmed.basis);
        let deadline = sent + self.validity;
        self.health.lock().renew_ok_sent = Some(sent);
        self.fence_expired();
        let now = clock::now();
        tracing::debug!(node = %self.me(), took = ?(now - sent), leases = rows.len(), "renewed");
        if now - sent > self.cfg.renew_every {
            tracing::warn!(node = %self.me(), took = ?(now - sent), "renewing leases was slow");
        }
        let returned: HashMap<String, i64> = rows.into_iter().collect();
        let mut to_release = Vec::new();
        {
            let mut st = self.state.lock();
            // Everything held was acquired before this renewal was sent (both happen under
            // `ops`), so a held key the renewal didn't extend is no longer ours.
            let gone: Vec<String> = st.held.iter().filter(|(k, h)| returned.get(*k) != Some(&h.epoch)).map(|(k, _)| k.clone()).collect();
            bump(&self.counters.fenced, gone.len());
            for k in gone {
                self.drop_held(&mut st, &k, "the renewal found it expired or held by another node");
            }
            // (Those have their turn anyway: [`Inner::progress_handoffs`].)
            let waiting: HashSet<String> = st.giving.iter().map(|g| g.0.clone()).collect();
            for (k, &epoch) in &returned {
                if let Some(h) = st.held.get_mut(k) {
                    h.deadline = h.deadline.max(deadline);
                    continue;
                }
                // Ours in the backend but not held here: an acquisition whose answer was lost,
                // a lease fenced while the backend was slow, or one we meant to give up.
                let leaving = self.no_acquire() || st.release.contains_key(k);
                if !leaving && deadline > now {
                    self.adopt(&mut st, k, epoch, deadline, false, "the renewal found it still ours");
                } else if !waiting.contains(k) {
                    to_release.push((k.clone(), epoch));
                }
            }
            st.release.retain(|k, _| returned.contains_key(k));
        }
        if !to_release.is_empty() {
            self.give_back(&to_release, false);
        }
        Ok(())
    }

    /// Give leases back that this node has dropped: expired, so that their preferred nodes take them, or deleted, so that
    /// nobody does until a request for the key comes. As many as there is time for: how many that was, and whether any
    /// of them worked. The others stay in `release`: they're released again if a renewal finds them still ours. Must be
    /// called with `ops` held.
    fn give_back(&self, rows: &[(String, i64)], delete: bool) -> (usize, bool) {
        let given = self.backend().and_then(|b| if delete { b.delete(rows) } else { b.release(rows) });
        let given = given.unwrap_or_else(|e| Given { asked: rows.len(), failed: rows.iter().map(|r| r.0.clone()).collect(), error: Some(e) });
        let (asked, failed) = (given.asked.min(rows.len()), given.failed.iter().collect::<HashSet<_>>());
        if let Some(e) = &given.error {
            tracing::warn!(node = %self.me(), error = %e, keys = failed.len(), "giving leases back failed; they'll be released again or expire");
            bump(&self.counters.handoff_failures, failed.len());
        }
        let mut st = self.state.lock();
        for (k, epoch) in &rows[..asked] {
            st.given(k);
            if failed.contains(k) {
                st.release.insert(k.clone(), *epoch);
            } else if delete {
                tracing::info!(node = %self.me(), key = %k, "gave a lease up");
            }
        }
        (asked, failed.len() < asked)
    }

    /// Whether this node's last renewal is so long ago that it has to see to that first: it takes no lease until it has
    /// renewed those it has. (It could hardly act on more, and nobody else could take them.)
    fn late(&self) -> bool {
        let half = self.cfg.renew_every + (self.validity.saturating_sub(self.cfg.renew_every)) / 3;
        self.health.lock().renew_ok_sent.is_none_or(|t| t + half <= clock::now())
    }

    /// Whether this node's last renewal is so long ago that its leases have run out: there is nothing to give back.
    fn lapsed(&self) -> bool {
        self.health.lock().renew_ok_sent.is_none_or(|t| t + self.cfg.lease_ttl <= clock::now())
    }

    /// Take `key` for somebody who waits for it. `wait`: how long at most for this node's other lease writes, and for its
    /// renewal if it is [`Inner::late`] (a while without one); then it answers `Ok(None)`.
    fn acquire_one(&self, key: &str, wait: Option<Duration>) -> Result<Option<HashMap<String, i64>>> {
        struct Asks<'a>(&'a AtomicUsize);
        impl Drop for Asks<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.asking.fetch_add(1, Ordering::SeqCst);
        let _asks = Asks(&self.asking);
        let (until, on_time) = (wait.map(|w| Instant::now() + w), Instant::now() + wait.unwrap_or(ROUTE_OPS_WAIT));
        // One of them at a time asks for `ops`, however many there are: the lease thread has at most that one before it.
        let _turn = match until {
            None => self.turn.lock(),
            Some(t) => match self.turn.try_lock_until(t) {
                Some(g) => g,
                None => return Ok(None),
            },
        };
        while self.late() {
            if Instant::now() >= on_time || self.no_acquire() {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let ops = match until {
            None => self.ops.lock(),
            Some(t) => match self.ops.try_lock_until(t) {
                Some(g) => g,
                None => return Ok(None),
            },
        };
        Ok(Some(self.acquire_keys(ops, &[key.to_string()])?.0))
    }

    /// Take `keys` and adopt the ones won. And those the backend had no time to get to.
    fn acquire_keys(&self, _ops: MutexGuard<'_, ()>, keys: &[String]) -> Result<(HashMap<String, i64>, Vec<String>)> {
        if self.no_acquire() {
            return Ok(Default::default());
        }
        let todo: Vec<&String> = {
            let st = self.state.lock();
            keys.iter().filter(|k| !st.held.contains_key(*k)).collect()
        };
        if todo.is_empty() {
            return Ok(Default::default());
        }
        let mut todo: Vec<String> = todo.into_iter().cloned().collect();
        let confirmed = self.backend()?.acquire(&todo)?;
        let left = todo.split_off(confirmed.asked.clamp(1, todo.len()));
        bump(&self.counters.takeovers, confirmed.taken_over);
        let (won, deadline) = (confirmed.leases, confirmed.basis + self.validity);
        let mut st = self.state.lock();
        // Too slow to act on, or we started leaving meanwhile: leave them to the renewal, which
        // adopts or releases what's still ours.
        if clock::now() >= deadline || self.no_acquire() {
            return Ok((HashMap::new(), left));
        }
        let mut out = HashMap::new();
        for (k, e) in won {
            self.adopt(&mut st, &k, e, deadline, confirmed.unheld.contains(&k), "acquired");
            out.insert(k, e);
        }
        Ok((out, left))
    }

    // ---- routing ----

    fn local(self: &Arc<Self>, key: &str, at: &'static Location<'static>) -> Local {
        let st = self.state.lock();
        let Some(h) = st.held.get(key) else { return Local::None };
        if h.deadline <= clock::now() {
            return Local::Busy(self.cfg.renew_every);
        }
        if h.handoff.is_some() {
            return Local::Busy(self.cfg.sweep_every);
        }
        h.tenure.inflight.fetch_add(1, Ordering::AcqRel);
        h.tenure.last_active.store(now_ms(), Ordering::Relaxed);
        let place = {
            let mut under = h.tenure.under.lock();
            under.count += 1;
            let place = under.count;
            under.guards.insert(place, (clock::now(), What::At(at)));
            place
        };
        Local::Guard(Guard { inner: self.clone(), key: key.to_string(), epoch: h.epoch, tenure: h.tenure.clone(), place })
    }

    /// The answer of [`Inner::route`] if it needs no backend call.
    #[track_caller]
    pub(crate) fn route_fast(self: &Arc<Self>, key: &str) -> Option<Route> {
        match self.local(key, Location::caller()) {
            Local::Guard(g) => return Some(Route::Local(g)),
            Local::Busy(d) => return Some(Route::Unavailable { retry_after: d }),
            Local::None => {}
        }
        let st = self.state.lock();
        st.remote.get(key).filter(|k| k.until > clock::now()).map(|k| Route::Forward(k.node.clone()))
    }

    pub(crate) fn route(self: &Arc<Self>, key: &str) -> Result<Route> {
        for _ in 0..3 {
            if let Some(r) = self.route_fast(key) {
                return Ok(r);
            }
            match self.backend()?.lookup(key)? {
                // Ours in the backend, not usable here: being released, fenced, or about to be
                // adopted by the next renewal.
                Holder::Me { left } => return Ok(Route::Unavailable { retry_after: left.min(self.cfg.renew_every) }),
                Holder::Other { id, url: Some(url), live: true, .. } => {
                    let n = Node { id, url };
                    self.cache_remote(key, &n);
                    return Ok(Route::Forward(n));
                }
                // The holder looks dead; its lease runs out first.
                Holder::Other { left, .. } => return Ok(Route::Unavailable { retry_after: left.min(self.cfg.lease_ttl) }),
                Holder::Free => {}
            }
            // Nobody holds it: its preferred node takes it.
            let pref = self.preferred_in(&self.state.lock(), key);
            match pref {
                None => return Ok(Route::Unavailable { retry_after: self.cfg.heartbeat }),
                Some(n) if n.id == self.me() => match self.acquire_one(key, Some(ROUTE_OPS_WAIT))? {
                    None => return Ok(Route::Unavailable { retry_after: self.cfg.renew_every }),
                    // Won (the next turn hands out a guard) or lost the CAS (the next turn reads
                    // who won).
                    Some(_) => continue,
                },
                Some(n) => {
                    self.cache_remote(key, &n);
                    return Ok(Route::Forward(n));
                }
            }
        }
        Ok(Route::Unavailable { retry_after: self.cfg.sweep_every })
    }

    fn cache_remote(&self, key: &str, n: &Node) {
        let now = clock::now();
        let mut st = self.state.lock();
        if st.remote.len() >= 8192 {
            st.remote.retain(|_, k| k.until > now);
        }
        let until = now + self.cfg.remote_cache_ttl;
        st.remote.insert(key.to_string(), Known { node: n.clone(), until, keep: until.min(now + holds()) });
    }

    /// Who wants to know where `key` is, when memory doesn't say: only one asks the backend at a time.
    pub(crate) fn ask(&self, key: &str) -> Ask {
        let now = clock::now();
        let mut st = self.state.lock();
        match st.asked.get(key) {
            // (Closed without an answer: whoever asked didn't get to it.)
            Some(Asked::Now(said)) if said.has_changed().is_ok() => return Ask::Others(said.clone()),
            Some(Asked::Nowhere { until, retry_after }) if *until > now => return Ask::Nowhere { retry_after: *retry_after },
            _ => {}
        }
        if st.asked.len() >= 8192 {
            st.asked.retain(|_, a| match a {
                Asked::Now(said) => said.has_changed().is_ok(),
                Asked::Nowhere { until, .. } => *until > now,
            });
        }
        let (tell, said) = watch::channel(None);
        st.asked.insert(key.to_string(), Asked::Now(said));
        Ask::Backend(tell)
    }

    /// [`Inner::route`] by the one who asks, who tells the others.
    pub(crate) fn route_for_all(self: &Arc<Self>, key: &str, tell: watch::Sender<Option<Said>>) -> Result<Route> {
        let route = self.route(key);
        let said = match &route {
            Ok(Route::Local(_)) => Said::Here,
            Ok(Route::Forward(n)) => Said::At(n.clone()),
            Ok(Route::Unavailable { retry_after }) => Said::Nowhere { retry_after: *retry_after },
            Err(e) => Said::Failed(e.to_string()),
        };
        {
            let mut st = self.state.lock();
            match said {
                Said::Nowhere { retry_after } => _ = st.asked.insert(key.to_string(), Asked::Nowhere { until: clock::now() + holds().min(retry_after), retry_after }),
                _ => _ = st.asked.remove(key),
            }
        }
        tell.send_replace(Some(said));
        route
    }

    // ---- handoff ----

    fn start_handoff(&self, st: &mut State, key: &str) -> bool {
        let Some(h) = st.held.get_mut(key) else { return false };
        if h.handoff.is_some() {
            return true;
        }
        h.handoff = Some(clock::now());
        h.tenure.ending.send_replace(true);
        let epoch = h.epoch;
        st.handoffs.insert(key.to_string());
        st.release.insert(key.to_string(), epoch);
        tracing::info!(node = %self.me(), key, "handing off");
        self.wake_tick();
        true
    }

    /// Finish handoffs whose guards are gone (or that timed out): `Lost`, then expire the lease (or delete it, if it was
    /// given up as idle). A piece of them; whether there are more, and whether some of these could go on at once.
    fn progress_handoffs(&self) -> (bool, bool) {
        let now = clock::now();
        let ready = |h: &Held| h.handoff.is_some_and(|t| h.tenure.inflight.load(Ordering::Acquire) == 0 || now >= t + self.cfg.handoff_timeout);
        let lapsed = self.lapsed();
        {
            let mut st = self.state.lock();
            if lapsed {
                // (They're in `release`, should a renewal find them still ours.)
                st.giving.clear();
            }
            if st.giving.is_empty() && !st.handoffs.iter().filter_map(|k| st.held.get(k)).any(ready) {
                st.pace = FIRST_PACE;
                return (!st.handoffs.is_empty(), false);
            }
        }
        let _ops = self.ops.lock();
        let (rows, retired) = {
            let mut st = self.state.lock();
            // (Those that wait keep their owner until it's their turn.)
            let room = st.pace.saturating_sub(st.giving.len());
            let next: Vec<(String, i64)> = st.handoffs.iter().filter_map(|k| st.held.get(k).filter(|h| ready(h)).map(|h| (k.clone(), h.epoch))).take(room).collect();
            for (k, epoch) in next {
                let (inflight, requests) = st.held.get(&k).map_or((0, String::new()), |h| (h.tenure.inflight.load(Ordering::Acquire), h.tenure.under.lock().longest(now)));
                bump(&self.counters.handoffs, 1);
                if inflight > 0 {
                    tracing::warn!(node = %self.me(), key = %k, inflight, requests, "handoff timed out waiting for requests in flight");
                    bump(&self.counters.handoff_failures, 1);
                }
                let retire = self.drop_held(&mut st, &k, "handed off").is_some_and(|h| h.retire);
                st.release.insert(k.clone(), epoch);
                st.giving.push_back((k, epoch, retire));
            }
            let of = |retire| st.giving.iter().filter(|g| g.2 == retire).map(|g| (g.0.clone(), g.1)).collect::<Vec<_>>();
            (of(false), of(true))
        };
        let retire = rows.is_empty();
        let rows = if retire { retired } else { rows };
        let asked = if rows.is_empty() { 0 } else { self.give_back(&rows, retire).0 };
        let mut st = self.state.lock();
        // (All of them in one go: it could have been more.)
        st.pace = if asked < rows.len() { asked.max(1) } else { (st.pace * 2).min(PIECE) };
        let more = !st.giving.is_empty() || st.handoffs.iter().filter_map(|k| st.held.get(k)).any(ready);
        (more || !st.handoffs.is_empty(), more)
    }

    fn rebalance(&self) {
        if self.no_acquire() {
            return;
        }
        let now = clock::now();
        let mut st = self.state.lock();
        if !st.eligible.iter().any(|n| n == self.me()) {
            // We don't see ourselves as live (our heartbeat is failing): don't shuffle keys.
            return;
        }
        let pending = st.handoffs.len();
        let budget = self.cfg.handoffs_per_round.saturating_sub(pending);
        if budget == 0 {
            return;
        }
        let generation = st.nodes_gen;
        let eligible = std::mem::take(&mut st.eligible);
        let nodes = std::mem::take(&mut st.nodes);
        let mut moving = Vec::new();
        for (k, h) in st.held.iter_mut() {
            if h.pref.0 != generation {
                h.pref = (generation, placement::place(k, &eligible, |id| zone_in(&nodes, id)) == Some(self.me()));
            }
            if !h.pref.1 && h.handoff.is_none() && h.deadline > now {
                moving.push(k.clone());
            }
        }
        st.eligible = eligible;
        st.nodes = nodes;
        moving.sort();
        moving.truncate(budget);
        for k in moving {
            self.start_handoff(&mut st, &k);
        }
    }

    /// Look for takeable leases (expired, released, or held by a node that's gone) whose preferred node is this one:
    /// the next page of them.
    fn look(&self, t: &mut Taking) -> Result<()> {
        // (An error ends the sweep.)
        let left = std::mem::take(&mut t.pages);
        if self.no_acquire() || left == 0 {
            return Ok(());
        }
        let (rows, more) = self.backend()?.sweep(self.cfg.sweep_page)?;
        if !rows.is_empty() {
            // Placement from a fresh view: a node that just started draining must not be
            // picked for the keys it's releasing.
            self.refresh_nodes()?;
            t.keys.extend(rows);
        }
        t.pages = if more { left - 1 } else { 0 };
        Ok(())
    }

    /// Take the next piece of what was found. (Placement and what is held are looked at now: the piece may have waited.)
    fn take_piece(&self, t: &mut Taking) -> Result<()> {
        let mut mine = Vec::new();
        {
            let st = self.state.lock();
            while mine.len() < PIECE && let Some(k) = t.keys.pop_front() {
                if !st.held.contains_key(&k) && self.preferred_in(&st, &k).is_some_and(|n| n.id == self.me()) {
                    mine.push(k);
                }
            }
        }
        if mine.is_empty() {
            return Ok(());
        }
        let (_, left) = self.acquire_keys(self.ops.lock(), &mine)?;
        left.into_iter().rev().for_each(|k| t.keys.push_front(k));
        Ok(())
    }

    /// Requests that wait for a lease have the backend for as long as a piece had it, but not past `until`.
    fn let_requests_go(&self, until: Duration) {
        let until = until.min(clock::now() + self.cfg.renew_every / 8);
        while self.asking.load(Ordering::SeqCst) > 0 && clock::now() < until && !self.paused() {
            std::thread::park_timeout(Duration::from_millis(2));
        }
    }

    fn delete_dead_nodes(&self) {
        if let Err(e) = self.backend().and_then(|b| b.cleanup()) {
            tracing::debug!(error = %e, "cleaning up dead nodes failed");
        }
    }

    // ---- threads ----

    fn tick_loop(self: Arc<Self>) {
        let c = self.cfg.clone();
        let start = clock::now();
        let (mut next_hb, mut next_sweep) = (start + c.heartbeat, start);
        let mut next_rebalance = start + c.rebalance_every;
        let mut next_cleanup = start + c.node_ttl * 12;
        let mut next_renew = start + c.renew_every;
        let mut taking = Taking { keys: Default::default(), pages: 0 };
        // Renewal comes first: it's checked again between every other step, so a slow
        // heartbeat or sweep doesn't push it back.
        let renew_if_due = |next_renew: &mut Duration| {
            let now = clock::now();
            if now < *next_renew || self.paused() {
                return;
            }
            *next_renew = match self.renew() {
                // Paced from when it was sent, not when it came back.
                Ok(()) => (now + c.renew_every).max(clock::now() + c.renew_every / 4),
                Err(Error::Superseded) => clock::now() + c.renew_every,
                Err(e) => {
                    tracing::warn!(node = %self.me(), error = %e, "renewing leases failed");
                    clock::now() + (c.renew_every / 4).max(Duration::from_millis(10))
                }
            };
        };
        while !self.flags.stop.load(Ordering::SeqCst) && !self.flags.superseded.load(Ordering::SeqCst) {
            if self.paused() {
                std::thread::park_timeout(Duration::from_millis(10));
                continue;
            }
            // Each step checks `paused` again: a stopped (or, in tests, frozen) node must not
            // finish the rest of a round after a slow statement.
            renew_if_due(&mut next_renew);
            if clock::now() >= next_hb && !self.paused() {
                let now = clock::now();
                match self.heartbeat().and_then(|_| self.refresh_nodes()) {
                    Ok(()) => {}
                    Err(Error::Superseded) => break,
                    Err(e) => tracing::warn!(node = %self.me(), error = %e, "heartbeat failed"),
                }
                next_hb = (now + c.heartbeat).max(clock::now() + c.heartbeat / 4);
                renew_if_due(&mut next_renew);
            }
            // One step of it, and then round again. A node that is late with its renewals takes nothing.
            if clock::now() >= next_sweep && !self.paused() && !self.late() {
                if taking.over() {
                    taking.pages = SWEEP_PAGES;
                }
                let (looks, r) = if taking.keys.is_empty() { (true, self.look(&mut taking)) } else { (false, self.take_piece(&mut taking)) };
                if let Err(e) = r {
                    tracing::warn!(node = %self.me(), error = %e, "sweeping expired leases failed");
                    taking.keys.clear();
                    taking.pages = 0;
                }
                if !looks && !taking.over() {
                    self.let_requests_go(next_renew);
                }
                if taking.over() {
                    next_sweep = clock::now() + c.sweep_every;
                }
                renew_if_due(&mut next_renew);
            }
            if clock::now() >= next_rebalance && !self.paused() {
                self.rebalance();
                next_rebalance = clock::now() + c.rebalance_every;
            }
            if clock::now() >= next_cleanup && !self.paused() {
                self.delete_dead_nodes();
                next_cleanup = clock::now() + c.node_ttl * 12;
                renew_if_due(&mut next_renew);
            }
            if self.paused() {
                continue;
            }
            let (handing_off, more) = self.progress_handoffs();
            let now = clock::now();
            // (A late node's sweep waits for its renewal.)
            let sweeps = if self.late() { next_renew.max(now + Duration::from_millis(10)) } else { next_sweep };
            let mut next = next_hb.min(next_renew).min(sweeps).min(next_rebalance).min(next_cleanup);
            if handing_off {
                // Handoffs end on guard drops (which wake us) or on their timeout.
                next = if more { now } else { next.min(now + Duration::from_millis(50)) };
            }
            if next > now {
                std::thread::park_timeout(next - now);
            }
        }
    }

    fn paused(&self) -> bool {
        self.flags.stop.load(Ordering::SeqCst) || self.flags.superseded.load(Ordering::SeqCst) || self.faults.freeze.load(Ordering::SeqCst) || self.suspended()
    }

    /// Only in a build with debug assertions, which no release is ([`Cluster::fault_suspend`]).
    fn suspended(&self) -> bool {
        #[cfg(debug_assertions)]
        return self.faults.suspend.load(Ordering::SeqCst);
        #[cfg(not(debug_assertions))]
        false
    }

    fn watchdog_loop(self: Arc<Self>) {
        let poll = (self.cfg.lease_margin / 8).clamp(Duration::from_millis(5), Duration::from_millis(100));
        while !self.flags.stop.load(Ordering::SeqCst) {
            let next = if self.suspended() { None } else { self.fence_expired() };
            let now = clock::now();
            let wait = next.map_or(poll, |d| d.saturating_sub(now).min(poll));
            std::thread::park_timeout(wait.max(Duration::from_millis(1)));
        }
    }

    /// Give everything up at once (leave): `Lost` for every key, and release the ones without
    /// requests in flight. Keys with requests in flight are left to expire.
    fn give_up_all(&self) {
        let ops = self.ops.try_lock_for(Duration::from_secs(5));
        let (rows, busy): (Vec<(String, i64)>, bool) = {
            let mut st = self.state.lock();
            let keys: Vec<String> = st.held.keys().cloned().collect();
            let mut busy = false;
            for k in keys {
                if let Some(h) = self.drop_held(&mut st, &k, "this node is leaving") {
                    if h.tenure.inflight.load(Ordering::Acquire) == 0 {
                        st.release.insert(k, h.epoch);
                    } else {
                        st.release.remove(&k);
                        busy = true;
                    }
                }
            }
            // (And those that failed before.)
            (st.release.iter().map(|(k, e)| (k.clone(), *e)).collect(), busy)
        };
        if ops.is_none() {
            tracing::warn!(node = %self.me(), "a lease write is stuck; leaving without releasing leases (they expire)");
            return;
        }
        // (Nothing else is due any more. Unless the backend is gone: then nobody waits for each of them.)
        let (mut left, mut in_vain) = (if self.lapsed() { &[] } else { &rows[..] }, 0);
        while !left.is_empty() && in_vain < 3 {
            let (asked, worked) = self.give_back(&left[..left.len().min(PIECE)], false);
            left = &left[asked.max(1)..];
            in_vain = if worked { 0 } else { in_vain + 1 };
        }
        let released_all = !busy && self.state.lock().release.is_empty();
        if let Err(e) = self.backend().and_then(|b| b.leave(released_all)) {
            tracing::warn!(node = %self.me(), error = %e, "removing this node's membership failed; it goes stale");
        }
    }
}

/// [`clock::now`] in ms.
fn now_ms() -> u64 {
    clock::now().as_millis() as u64
}

/// No guard of the tenure in flight, and none granted or dropped for `min_idle`.
fn is_idle(t: &Tenure, min_idle: Duration) -> bool {
    t.inflight.load(Ordering::Acquire) == 0 && now_ms().saturating_sub(t.last_active.load(Ordering::Relaxed)) >= min_idle.as_millis() as u64
}

/// This node's membership in the cluster. See the crate docs.
pub struct Cluster {
    pub(crate) inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl std::fmt::Debug for Cluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cluster").field("node_id", &self.inner.cfg.node_id).finish()
    }
}

impl Cluster {
    /// Join the cluster on `backend`: register this node (waiting for a previous process with
    /// the same pinned id to look dead), and start the lease thread and the fencing watchdog.
    /// Blocks on the backend.
    pub fn join(backend: Box<dyn Backend>, cfg: ClusterConfig) -> Result<Arc<Cluster>> {
        cfg.validate()?;
        // Before the node registers: a process's first client can take longer to build than a node counts as
        // live without a heartbeat, and none is sent until all of this is done.
        let http = reqwest::Client::builder()
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(cfg.connect_timeout)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| Error::Config(format!("http client: {e}")))?;
        let cfg_held = cfg.held;
        let reg = Registration { node_id: cfg.node_id.clone(), url: cfg.advertise_url.clone(), zone: cfg.zone.clone(), draining: cfg.held };
        backend.join(&reg, Timing { node_ttl: cfg.node_ttl, lease_ttl: cfg.lease_ttl, renew_every: cfg.renew_every })?;
        let (now, room) = (clock::now(), crate::keep::Room::new(cfg.keep));
        let inner = Arc::new(Inner {
            validity: cfg.lease_validity(),
            cfg,
            backend,
            state: Mutex::new(State {
                held: HashMap::new(),
                release: HashMap::new(),
                nodes: Vec::new(),
                nodes_gen: 0,
                eligible: Vec::new(),
                remote: HashMap::new(),
                asked: HashMap::new(),
                subs: Vec::new(),
                singleton_backoff: HashMap::new(),
                handoffs: HashSet::new(),
                giving: Default::default(),
                pace: FIRST_PACE,
                earliest: None,
            }),
            ops: Mutex::new(()),
            turn: Mutex::new(()),
            asking: AtomicUsize::new(0),
            flags: Flags { held: AtomicBool::new(cfg_held), ..Flags::default() },
            faults: Faults::default(),
            counters: Counters::default(),
            health: Mutex::new(Health { heartbeat_ok: Some(now), renew_ok_sent: Some(now) }),
            tick: OnceLock::new(),
            watchdog: OnceLock::new(),
            http,
            looked: Default::default(),
            room,
            waits: Default::default(),
            staying: AtomicUsize::new(0),
        });
        let cluster = Cluster { inner: inner.clone(), threads: Mutex::new(Vec::new()) };
        // From here on, dropping `cluster` on an error leaves cleanly.
        inner.refresh_nodes()?;
        let spawn = |name: &str, f: fn(Arc<Inner>)| {
            let i = inner.clone();
            std::thread::Builder::new().name(name.into()).spawn(move || f(i)).map_err(|e| Error::Config(format!("spawning {name}: {e}")))
        };
        let tick = spawn("roll-cluster-lease", Inner::tick_loop)?;
        let _ = inner.tick.set(tick.thread().clone());
        let watchdog = spawn("roll-cluster-fence", Inner::watchdog_loop)?;
        let _ = inner.watchdog.set(watchdog.thread().clone());
        cluster.threads.lock().extend([tick, watchdog]);
        tracing::info!(node = %inner.cfg.node_id, url = %inner.cfg.advertise_url, backend = inner.backend.name(), "joined the cluster");
        Ok(Arc::new(cluster))
    }

    pub fn node_id(&self) -> &str {
        &self.inner.cfg.node_id
    }

    /// This node.
    pub fn node(&self) -> Node {
        Node { id: self.inner.cfg.node_id.clone(), url: self.inner.cfg.advertise_url.clone() }
    }

    pub fn config(&self) -> &ClusterConfig {
        &self.inner.cfg
    }

    /// Ownership changes on this node. The receiver first gets `Acquired` for every key held
    /// right now, then every change as it happens. Per key, events strictly alternate
    /// (`Acquired`, `Lost`, `Acquired`, …): a `Lost` is always delivered before a later
    /// `Acquired` of the same key. Events are sent while the state lock is held, so all
    /// subscribers see one order. Dropping the receiver unsubscribes.
    pub fn subscribe_ownership(&self) -> mpsc::UnboundedReceiver<Ownership> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut st = self.inner.state.lock();
        for (k, h) in &st.held {
            let _ = tx.send(Ownership::Acquired { key: k.clone(), epoch: h.epoch });
        }
        st.subs.push(tx);
        rx
    }

    /// Whether this node holds `key` with a lease still within its local deadline (true until
    /// `Lost` is emitted for it, including while it's being handed off).
    pub fn owns(&self, key: &str) -> bool {
        let st = self.inner.state.lock();
        st.held.get(key).is_some_and(|h| h.deadline > clock::now())
    }

    /// The epoch of `key` if this node owns it.
    pub fn epoch(&self, key: &str) -> Option<i64> {
        let st = self.inner.state.lock();
        st.held.get(key).filter(|h| h.deadline > clock::now()).map(|h| h.epoch)
    }

    /// The number of `key`'s stay on this node, if this node owns it: another one after every time
    /// it was lost, and also while it's being handed off the same. To know whether nobody else had
    /// the key since some moment, compare this and not the epoch: a lease that is given up
    /// ([`Cluster::release_if_idle`], [`Cluster::retire`]) is deleted, and the next one's epoch goes
    /// by the time alone, which two nodes may see a second apart. It means nothing to another process.
    pub fn tenure(&self, key: &str) -> Option<u64> {
        let st = self.inner.state.lock();
        st.held.get(key).filter(|h| h.deadline > clock::now()).map(|h| h.tenure.number)
    }

    /// Every key this node owns, with its epoch.
    pub fn owned(&self) -> Vec<(String, i64)> {
        let now = clock::now();
        let st = self.inner.state.lock();
        let mut v: Vec<(String, i64)> = st.held.iter().filter(|(_, h)| h.deadline > now).map(|(k, h)| (k.clone(), h.epoch)).collect();
        v.sort();
        v
    }

    /// A guard for local work on `key` (a landing, a queue batch) if this node owns it and isn't
    /// handing it off. Never calls the backend.
    #[track_caller]
    pub fn guard(&self, key: &str) -> Option<Guard> {
        self.guard_at(key, Location::caller())
    }

    /// [`Cluster::guard`] for work that was asked for at `at`, which a handoff names that waits for it in vain.
    pub fn guard_at(&self, key: &str, at: &'static Location<'static>) -> Option<Guard> {
        match self.inner.local(key, at) {
            Local::Guard(g) => Some(g),
            _ => None,
        }
    }

    /// The live, non-draining nodes as last seen (every heartbeat), this one included if it's
    /// eligible.
    pub fn nodes(&self) -> Vec<Node> {
        let st = self.inner.state.lock();
        st.nodes.iter().filter(|n| st.eligible.contains(&n.node.id)).map(|n| n.node.clone()).collect()
    }

    /// Whether the node at `url` was alive when the members were last read (every heartbeat); one that
    /// drains is. It asks nobody: a node that stopped is missed for up to `node_ttl` and a heartbeat.
    pub fn is_alive(&self, url: &str) -> bool {
        self.inner.has_member(url)
    }

    /// The node `key` belongs on: rendezvous hashing over the live, non-draining nodes.
    pub fn preferred(&self, key: &str) -> Option<Node> {
        let st = self.inner.state.lock();
        self.inner.preferred_in(&st, key)
    }

    /// Where a standby of `key` belongs (a hot standby, a replica): the next node by rendezvous
    /// weight, in another zone than the preferred node's when one is live. A hint only: nothing
    /// about leases depends on zones. A key `<key>#<name>` is placed this way by itself
    /// ([`placement::place`]): a read replica's lease, say.
    pub fn standby(&self, key: &str) -> Option<Node> {
        let st = self.inner.state.lock();
        let pick = placement::standby(key, key, &st.eligible, |id| zone_in(&st.nodes, id))?;
        st.nodes.iter().find(|n| n.node.id == pick).map(|n| n.node.clone())
    }

    /// Take `key` regardless of placement if it's free (no lease, an expired or released one,
    /// or a holder that's gone) or already ours. `Some(epoch)` if this node now owns it (and
    /// isn't handing it off). `None` also while it can't take any: it leaves, or its own renewal is
    /// overdue. Blocks on the backend. Emits `Acquired` when it takes the key.
    pub fn acquire(&self, key: &str) -> Result<Option<i64>> {
        if let Some(r) = self.held_usable(key) {
            return Ok(r);
        }
        self.inner.acquire_one(key, None)?;
        Ok(self.held_usable(key).flatten())
    }

    /// Take `key` here (as [`Cluster::acquire`]) and a guard for work on it: `None` if another
    /// node holds it, or this one can't take any now (it leaves, or its own renewal is overdue). For
    /// async code; the backend is called on the blocking pool.
    pub async fn lease(self: &Arc<Self>, key: &str) -> Result<Option<Guard>> {
        if let Some(g) = self.guard(key) {
            return Ok(Some(g));
        }
        let (me, k) = (self.clone(), key.to_string());
        tokio::task::spawn_blocking(move || me.acquire(&k)).await.map_err(|e| Error::Internal(format!("lease task: {e}")))??;
        Ok(self.guard(key))
    }

    /// Run `fut` while this node owns `key`, holding a guard so a handoff waits for it (up to
    /// `handoff_timeout`). `None` if the key isn't ours, or stops being ours (the work is
    /// dropped at its next await, checked every 100 ms: its writes must be safe to leave half
    /// done, as for a crash).
    #[track_caller]
    pub fn while_owner<T>(&self, key: &str, fut: impl Future<Output = T>) -> impl Future<Output = Option<T>> {
        let at = Location::caller();
        async move {
            let g = self.guard_at(key, at)?;
            self.while_guarded(&g, fut).await
        }
    }

    /// [`Cluster::while_guarded`] for work that may take longer than a handoff can wait and that the next owner does again or goes
    /// on with: it has [`Cluster::patience`] from when `key` starts being handed off, and is dropped then (`None`), as it would be at
    /// the end of `handoff_timeout`, without the handoff having failed.
    pub async fn while_guarded_briefly<T>(&self, g: &Guard, fut: impl Future<Output = T>) -> Option<T> {
        let over = async {
            g.ending().await;
            tokio::time::sleep(self.patience()).await;
        };
        tokio::select! {
            biased;
            v = self.while_guarded(g, fut) => v,
            () = over => None,
        }
    }

    /// How long a handoff waits for what usually takes a moment, and now and then much longer: a third of `handoff_timeout`.
    pub fn patience(&self) -> Duration {
        self.inner.cfg.handoff_timeout / 3
    }

    /// [`Cluster::while_owner`] for work the next owner starts again (an import): it stops
    /// (`None`) as soon as `key` starts being handed off, so the handoff doesn't wait out
    /// `handoff_timeout` for work it would cut anyway, and count a failure. A GitHub import of a
    /// large repository held a swap's handoff for 30 s and failed a deploy (2026-12-11).
    pub async fn while_owner_yielding<T>(&self, key: &str, fut: impl Future<Output = T>) -> Option<T> {
        let g = self.guard(key)?;
        let ending = g.ending();
        tokio::select! {
            biased;
            _ = ending => None,
            v = self.while_guarded(&g, fut) => v,
        }
    }

    /// [`Cluster::while_owner`] under a guard already held.
    pub async fn while_guarded<T>(&self, g: &Guard, fut: impl Future<Output = T>) -> Option<T> {
        let mut fut = std::pin::pin!(fut);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                v = &mut fut => return Some(v),
                _ = tick.tick() => {
                    // Held through a handoff (which waits for this guard), gone once it's lost,
                    // fenced, or the process stopped taking part.
                    if self.epoch(g.key()) != Some(g.epoch()) {
                        return None;
                    }
                }
            }
        }
    }

    /// The backend's record of `key`'s lease: the node it names and its epoch (diagnostics and
    /// tests; a record doesn't mean the lease is held). Blocks on the backend.
    pub fn lease_record(&self, key: &str) -> Result<Option<(String, i64)>> {
        self.inner.backend()?.holder(key)
    }

    /// The backend's record of `key`'s lease, and whether it holds: to tell whether anything
    /// about it changed since it was last asked. Blocks on the backend.
    pub fn lease_state(&self, key: &str) -> Result<Option<LeaseState>> {
        self.inner.backend()?.state(key)
    }

    /// Who holds `key` by the backend's rule: [`Holder::Free`] for no lease, a released or an
    /// expired one; `live` when another holder heartbeated recently. Never takes it. Blocks on
    /// the backend.
    pub fn lease_holder(&self, key: &str) -> Result<Holder> {
        self.inner.backend()?.lookup(key)
    }

    /// Which backend this node runs on (`memory`, `postgres`, `dynamodb`).
    pub fn backend_name(&self) -> &'static str {
        self.inner.backend.name()
    }

    fn held_usable(&self, key: &str) -> Option<Option<i64>> {
        let st = self.inner.state.lock();
        let h = st.held.get(key)?;
        Some((h.deadline > clock::now() && h.handoff.is_none()).then_some(h.epoch))
    }

    /// Where a request for `key` runs (see [`Route`]). Answers from memory when this node owns
    /// the key or recently routed it elsewhere; otherwise reads the lease (and may acquire it),
    /// so it blocks on the backend: call it from blocking context, or use
    /// [`Cluster::dispatch`], which does that for you.
    pub fn route(&self, key: &str) -> Result<Route> {
        self.inner.route(key)
    }

    /// [`Guard::unheld`] of a key held here.
    pub fn unheld(&self, key: &str) -> Option<bool> {
        self.inner.state.lock().held.get(key).map(|h| h.tenure.unheld.load(Ordering::Acquire))
    }

    /// [`Guard::settle`] for whoever has no guard, but knows the stay it did that in ([`Cluster::tenure`]).
    pub fn settle(&self, key: &str, tenure: u64) {
        if let Some(h) = self.inner.state.lock().held.get(key).filter(|h| h.tenure.number == tenure) {
            h.tenure.unheld.store(true, Ordering::Release);
        }
    }

    /// This node itself may have left something unfinished for `key`: takes back what [`Guard::settle`] said.
    pub fn unsettle(&self, key: &str) {
        if let Some(h) = self.inner.state.lock().held.get(key) {
            h.tenure.unheld.store(false, Ordering::Release);
        }
    }

    /// Forget where `key` was routed (after a forward to that node failed or answered
    /// Unavailable), if that wasn't asked just now: all who wait for the owner of a dead node's
    /// key find that out one after the other, and one question does for them.
    pub fn forget(&self, key: &str) {
        if let Some(k) = self.inner.state.lock().remote.get_mut(key) {
            k.until = k.until.min(k.keep);
        }
    }

    /// Forget where `key` was routed, whenever that was asked: another node says that it's somewhere
    /// else (it sent a request or a connection here, or back). Where a node couldn't be reached it's
    /// [`Cluster::forget`].
    pub fn forget_now(&self, key: &str) {
        let mut st = self.inner.state.lock();
        st.remote.remove(key);
        if let Some(Asked::Nowhere { .. }) = st.asked.get(key) {
            st.asked.remove(key);
        }
    }

    /// Start handing `key` off now (normally rebalancing does this): no new guards, wait for
    /// the ones in flight, `Lost`, release. False if not held. A key whose preferred node is
    /// this one comes back at the next sweep.
    pub fn handoff(&self, key: &str) -> bool {
        let mut st = self.inner.state.lock();
        self.inner.start_handoff(&mut st, key)
    }

    /// Give `key` up for good (its repo was deleted): like [`Cluster::handoff`] (no new guards,
    /// wait for the ones in flight, `Lost`), but the lease is then deleted, so no node takes it
    /// until a request for the key comes. False if not held.
    pub fn retire(&self, key: &str) -> bool {
        let mut st = self.inner.state.lock();
        let Some(h) = st.held.get_mut(key) else { return false };
        h.retire = true;
        self.inner.start_handoff(&mut st, key)
    }

    /// Keys held with no guard in flight, granted or dropped none for `min_idle`, and not being
    /// handed off.
    pub fn idle(&self, min_idle: Duration) -> Vec<String> {
        let now = clock::now();
        let st = self.inner.state.lock();
        let mut v: Vec<String> = st
            .held
            .iter()
            .filter(|(_, h)| h.handoff.is_none() && h.deadline > now && is_idle(&h.tenure, min_idle))
            .map(|(k, _)| k.clone())
            .collect();
        v.sort();
        v
    }

    /// Retire `key` if it's still idle for `min_idle` and `still_idle` (asked while no guard can
    /// be granted for it, so nothing new can start meanwhile) says nothing is left to do: the
    /// lease is deleted after `Lost`, and the next request acquires it again. Requests that
    /// arrive while `still_idle` runs are answered Unavailable (forwarders retry). Blocks for as
    /// long as `still_idle` does. True if the key is being given up.
    pub fn release_if_idle(&self, key: &str, min_idle: Duration, still_idle: impl FnOnce() -> bool) -> bool {
        {
            let mut st = self.inner.state.lock();
            let now = clock::now();
            let Some(h) = st.held.get_mut(key) else { return false };
            if h.handoff.is_some() || h.deadline <= now || !is_idle(&h.tenure, min_idle) {
                return false;
            }
            // No guards while we look (as during a handoff, but nothing has ended yet).
            h.handoff = Some(now);
        }
        let idle = still_idle();
        let mut st = self.inner.state.lock();
        let Some(h) = st.held.get_mut(key) else { return false };
        let quiet = h.tenure.inflight.load(Ordering::Acquire) == 0;
        h.handoff = None;
        if !idle || !quiet || self.inner.no_acquire() {
            return false;
        }
        h.retire = true;
        tracing::info!(node = %self.inner.me(), key, "giving an idle lease up");
        self.inner.start_handoff(&mut st, key)
    }

    /// Whether this node runs the cluster-wide singleton `name` (the lease
    /// `singleton:<name>`). Takes it when this node is its preferred node and it's free; call
    /// it every time before doing the singleton's work. Blocks on the backend at most once
    /// per `sweep_every` while it isn't ours.
    pub fn singleton(&self, name: &str) -> bool {
        let key = format!("singleton:{name}");
        if let Some(r) = self.held_usable(&key) {
            return r.is_some();
        }
        let inner = &self.inner;
        if inner.no_acquire() {
            return false;
        }
        {
            let mut st = inner.state.lock();
            if inner.preferred_in(&st, &key).is_none_or(|n| n.id != inner.me()) {
                return false;
            }
            let now = clock::now();
            if st.singleton_backoff.get(&key).is_some_and(|t| *t > now) {
                return false;
            }
            if st.singleton_backoff.len() > 1024 {
                st.singleton_backoff.retain(|_, t| *t > now);
            }
            st.singleton_backoff.insert(key.clone(), now + inner.cfg.sweep_every);
        }
        match inner.acquire_one(&key, Some(Duration::from_millis(100))) {
            Ok(_) => self.held_usable(&key).flatten().is_some(),
            Err(e) => {
                tracing::debug!(error = %e, key, "taking a singleton failed");
                false
            }
        }
    }

    /// This node's lease counters since it joined.
    pub fn stats(&self) -> Stats {
        let c = &self.inner.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Stats { handoffs: get(&c.handoffs), handoff_failures: get(&c.handoff_failures), takeovers: get(&c.takeovers), fenced: get(&c.fenced) }
    }

    /// For the load balancer's health check: this node is a member, its heartbeat is recent,
    /// and its last successful renewal is still within the lease's local validity.
    pub fn is_healthy(&self) -> bool {
        let inner = &self.inner;
        if inner.flags.left.load(Ordering::SeqCst) || inner.flags.superseded.load(Ordering::SeqCst) {
            return false;
        }
        let now = clock::now();
        let h = inner.health.lock();
        h.heartbeat_ok.is_some_and(|t| now < t + inner.cfg.node_ttl) && h.renew_ok_sent.is_some_and(|t| now < t + inner.validity)
    }

    /// A node that joined held ([`ClusterConfig::held`]) now answers on its advertised URL: the
    /// other nodes may place keys on it, and it takes them. Marked in the backend before this
    /// returns, so a node that drains after reads it into placement. Blocks on the backend.
    pub fn serve(&self) -> Result<()> {
        let inner = &self.inner;
        if !inner.flags.held.load(Ordering::SeqCst) {
            return Ok(());
        }
        // A node draining already stays marked so. One failed write retries: a transient error
        // mustn't fail the handover.
        if !inner.flags.draining.load(Ordering::SeqCst) {
            let backend = inner.backend()?;
            let mut tries = 0;
            loop {
                match backend.set_draining(false) {
                    Ok(()) => break,
                    Err(e) if tries < 3 => {
                        tries += 1;
                        tracing::warn!(node = %inner.me(), error = %e, "serving: marking this node failed; trying again");
                        std::thread::sleep(Duration::from_millis(200 * tries));
                    }
                    Err(e) => return Err(e),
                }
            }
            // A drain that started while that write was in flight wrote `draining` first and
            // this write undid it: mark it again, so no node places keys on a node handing over.
            if inner.flags.draining.load(Ordering::SeqCst) {
                backend.set_draining(true)?;
            }
        }
        inner.flags.held.store(false, Ordering::SeqCst);
        // The backend says so already; the next heartbeat refreshes the view if this read fails.
        if let Err(e) = inner.refresh_nodes() {
            tracing::warn!(node = %inner.me(), error = %e, "serving: reading the nodes failed; the next heartbeat reads them");
        }
        inner.wake_tick();
        tracing::info!(node = %inner.me(), "serving: keys may be placed here");
        Ok(())
    }

    /// Whether this node joined held and doesn't serve yet.
    pub fn is_held(&self) -> bool {
        self.inner.flags.held.load(Ordering::SeqCst)
    }

    /// Keep this node a member while it drains, for connections it carries that belong to no key of its own (a client's, passed on to
    /// the key's owner). Taken before [`Cluster::drain`]; whoever has it drops it in time, or the drain waits its `handoff_timeout`.
    pub fn stay(&self) -> Stay {
        self.inner.staying.fetch_add(1, Ordering::AcqRel);
        Stay(self.inner.clone())
    }

    /// Returns once this node, which drains, holds no key any more, or has left.
    pub async fn handed_over(&self) {
        let f = &self.inner.flags;
        while !f.left.load(Ordering::SeqCst) && !(f.draining.load(Ordering::SeqCst) && self.inner.state.lock().has_none()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Leave gracefully (SIGTERM): mark this node draining so no node picks it, hand every key
    /// off (each waits for its guards, up to `handoff_timeout`), and [`Cluster::leave`] once
    /// nothing is held and what it still sends or carries is over ([`Stay`], up to `handoff_timeout` too), or
    /// `timeout` has passed.
    pub async fn drain(&self, timeout: Duration) {
        let inner = self.inner.clone();
        if inner.flags.left.load(Ordering::SeqCst) {
            return;
        }
        inner.flags.draining.store(true, Ordering::SeqCst);
        {
            let mut st = inner.state.lock();
            inner.recompute_eligible(&mut st);
        }
        let i = inner.clone();
        let marked = tokio::task::spawn_blocking(move || i.backend().and_then(|b| b.set_draining(true))).await;
        if !matches!(marked, Ok(Ok(_))) {
            tracing::warn!(node = %inner.me(), "marking this node draining failed; handing off anyway");
        }
        {
            let mut st = inner.state.lock();
            let keys: Vec<String> = st.held.keys().cloned().collect();
            for k in keys {
                inner.start_handoff(&mut st, &k);
            }
        }
        inner.wake_tick();
        let began = Instant::now();
        let (deadline, sent_by) = (began + timeout, began + timeout.min(inner.cfg.handoff_timeout));
        while Instant::now() < deadline && !inner.state.lock().has_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // (Clients begin to go when the last key has: it may have taken nearly all of that time.)
        let sent_by = sent_by.max(Instant::now() + CARRIES_ON.min(inner.cfg.handoff_timeout)).min(deadline);
        while Instant::now() < sent_by && inner.staying.load(Ordering::Acquire) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let left = inner.state.lock().held.len();
        if left > 0 {
            tracing::warn!(node = %inner.me(), keys = left, timeout_s = timeout.as_secs(), "drain timed out with keys still held");
            bump(&inner.counters.handoff_failures, left);
        }
        let me = self.inner.clone();
        let threads = std::mem::take(&mut *self.threads.lock());
        let _ = tokio::task::spawn_blocking(move || leave(&me, threads)).await;
    }

    /// Leave now: stop the threads, give up every key (`Lost`; released unless requests are in
    /// flight, in which case it expires), and delete this node's row. Idempotent; also runs on
    /// drop. Blocks on the backend (a few seconds at most if it's unreachable).
    pub fn leave(&self) {
        let threads = std::mem::take(&mut *self.threads.lock());
        leave(&self.inner, threads);
    }

    pub fn sign(&self, method: &axum::http::Method, path_and_query: &str) -> axum::http::HeaderMap {
        sign::sign(&self.inner.cfg.secret, self.node_id(), method, path_and_query, None, sign::Carried::default())
    }

    /// Check an internal request's signature (see [`crate::sign`]); the sender's node id.
    pub fn verify(&self, headers: &axum::http::HeaderMap, method: &axum::http::Method, path_and_query: &str) -> Result<String, sign::VerifyError> {
        sign::verify(&self.inner.cfg.secret, headers, method, path_and_query)
    }

    // ---- fault injection, for tests ----

    /// Test hook: stall the lease thread (no heartbeats, renewals, sweeps or handoffs), as a
    /// stuck process would. The fencing watchdog keeps running.
    #[doc(hidden)]
    pub fn fault_freeze(&self, on: bool) {
        self.inner.faults.freeze.store(on, Ordering::SeqCst);
        self.inner.wake_tick();
    }

    /// Test hook: stall all of the cluster layer's threads, the fencing watchdog too, as a suspended machine
    /// would. What runs on this node meanwhile and after it has nothing but [`Cluster::owns`] and
    /// [`Cluster::tenure`] to tell it that a lease ran out: nothing says `Lost`, and no guard ends. (It stops
    /// those threads, not calls: [`Cluster::acquire`] and [`Cluster::route`] still reach the backend, which a suspended
    /// machine's wouldn't. Not there in a release build.)
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn fault_suspend(&self, on: bool) {
        self.inner.faults.suspend.store(on, Ordering::SeqCst);
        self.inner.wake_tick();
    }

    /// Test hook: every backend call of this node fails (it is unreachable).
    #[doc(hidden)]
    pub fn fault_db(&self, on: bool) {
        self.inner.faults.fail_db.store(on, Ordering::SeqCst);
    }

    /// Test hook: every backend call of this node gets no answer, and fails after `wait`.
    #[doc(hidden)]
    pub fn fault_db_silent(&self, wait: Duration) {
        self.inner.faults.fail_after_ms.store(wait.as_millis() as u64, Ordering::SeqCst);
        self.fault_db(true);
    }

    /// Test hook: die without cleaning up (no `Lost`, no releases, the row stays), like a
    /// killed process. Its leases expire on their own.
    #[doc(hidden)]
    pub fn fault_kill(&self) {
        let inner = &self.inner;
        // What it's in the middle of doesn't reach the backend any more either.
        inner.faults.fail_db.store(true, Ordering::SeqCst);
        inner.flags.left.store(true, Ordering::SeqCst);
        inner.flags.stop.store(true, Ordering::SeqCst);
        inner.faults.freeze.store(true, Ordering::SeqCst);
        inner.wake_tick();
        if let Some(t) = inner.watchdog.get() {
            t.unpark();
        }
        let mut st = inner.state.lock();
        st.held.clear();
        st.subs.clear();
    }
}

fn leave(inner: &Arc<Inner>, threads: Vec<JoinHandle<()>>) {
    if inner.flags.left.swap(true, Ordering::SeqCst) {
        return;
    }
    {
        let mut st = inner.state.lock();
        inner.recompute_eligible(&mut st);
    }
    inner.flags.stop.store(true, Ordering::SeqCst);
    inner.wake_tick();
    if let Some(t) = inner.watchdog.get() {
        t.unpark();
    }
    // The lease thread may be stuck in a backend call; don't wait on it forever.
    let deadline = Instant::now() + Duration::from_secs(5);
    for t in threads {
        while !t.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if t.is_finished() {
            let _ = t.join();
        }
    }
    inner.give_up_all();
    tracing::info!(node = %inner.cfg.node_id, "left the cluster");
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.leave();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a handoff says of those it waited for in vain: those who were there longest, first.
    #[test]
    fn a_handoff_names_those_who_held_it_longest() {
        let mut under = Under::default();
        under.guards.insert(1, (Duration::from_secs(10), What::Request(Method::POST, None)));
        under.guards.insert(2, (Duration::from_millis(38_800), What::At(Location::caller())));
        let said = under.longest(Duration::from_secs(40));
        assert!(said.starts_with("POST unmatched 30.0s, ") && said.contains("roll-cluster/src/cluster.rs:") && said.ends_with(" 1.2s"), "{said}");
        assert_eq!(What::Request(Method::from_bytes(b"ANYTHING").unwrap(), None).to_string(), "other unmatched");
        for i in 3..9 {
            under.guards.insert(i, (Duration::from_secs(39), What::Request(Method::GET, None)));
        }
        assert_eq!(under.longest(Duration::from_secs(40)).split(", ").count(), 5);
    }
}
