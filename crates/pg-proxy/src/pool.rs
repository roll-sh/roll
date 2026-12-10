//! The pooled URL's pools (docs/postgres/pooled-url.md): backends logged into a compute as one
//! role to one database, shared by that role's clients a transaction at a time.
//!
//! A backend belongs to one key (endpoint, role, database) for its whole life. Every count here
//! is kept by [`Slot`]s: one per backend open or opening, given back when it drops, whoever
//! drops it. Clients waiting for a backend wait in FIFO order per pool and are handed one
//! directly as it comes back or a slot frees.

use crate::scram::Key;
use bytes::{Bytes, BytesMut};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Notify, oneshot};

/// What the pooled URL allows, per endpoint (docs/postgres/pooled-url.md, section 11).
#[derive(Clone, Debug)]
pub struct Limits {
    /// Pooled backends, every pool of the endpoint together.
    pub pool_size: usize,
    /// Pooled client connections.
    pub max_clients: usize,
    /// How long a client waits for a backend (a compute's start included).
    pub wait: Duration,
    /// How long an idle backend is kept.
    pub idle: Duration,
    /// `idle_in_transaction_session_timeout` on every backend.
    pub idle_in_transaction: Duration,
    /// Named statements per client.
    pub statements: usize,
    /// Bytes in rolld per client, and per endpoint ([`Ledger`], [`Budget`]).
    pub connection_bytes: usize,
    pub endpoint_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            pool_size: 100,
            max_clients: 10_000,
            wait: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            idle_in_transaction: Duration::from_secs(60),
            statements: 1_000,
            connection_bytes: 32 << 20,
            endpoint_bytes: 128 << 20,
        }
    }
}

/// The most a pooled connection buffers of answers for its client, as allocated (the pg-engine
/// coordinator's cap, review 8): past it, its backend is read no further.
pub const ANSWERS: usize = crate::relay::ANSWERS;

/// An endpoint's bytes in rolld, its clients' together: what their [`Ledger`]s hold.
///
/// The budget is shared out (review 8) so no one use can take another's room:
/// - reads, statements copied to prepare again and kept statements together take at most three
///   quarters of it, kept statements at most half;
/// - whole messages being admitted take the last quarter, and no role more than half of that, so
///   one tenant's slow statements leave room for another's;
/// - the answers each connection buffers for its client (at most [`crate::relay::ANSWERS`] a
///   connection, by construction) are counted apart, in `answers`, and take none of it: a client
///   that reads slowly holds back its own backend, as a direct session does, and no one else.
pub struct Budget {
    limit: usize,
    /// Everything its ledgers hold but answers.
    used: Counter,
    /// Of that, statements kept and whole messages admitted.
    kept: Counter,
    admitted: Counter,
    /// What each role's connections have admitted.
    roles: std::sync::Mutex<HashMap<String, usize>>,
    /// Kept statements' texts, once each, and how many of its connections' statements keep each.
    texts: std::sync::Mutex<HashMap<Bytes, usize>>,
    /// The answers its connections buffer.
    answers: Counter,
}

/// A count of bytes that's taken against a ceiling and given back.
#[derive(Default)]
struct Counter(std::sync::atomic::AtomicUsize);

impl Counter {
    fn take(&self, n: usize, ceiling: usize) -> bool {
        self.change(|u| u.checked_add(n).filter(|t| *t <= ceiling))
    }
    fn give(&self, n: usize) {
        self.change(|u| Some(u.saturating_sub(n)));
    }
    fn force(&self, n: usize) {
        self.change(|u| Some(u.saturating_add(n)));
    }
    fn get(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn change(&self, f: impl Fn(usize) -> Option<usize>) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let mut u = self.0.load(Relaxed);
        loop {
            let Some(next) = f(u) else { return false };
            match self.0.compare_exchange_weak(u, next, Relaxed, Relaxed) {
                Ok(_) => return true,
                Err(now) => u = now,
            }
        }
    }
}

impl Budget {
    pub fn new(limit: usize) -> Arc<Budget> {
        Arc::new(Budget { limit, used: Counter::default(), kept: Counter::default(), admitted: Counter::default(), roles: Default::default(), texts: Default::default(), answers: Counter::default() })
    }

    /// What's charged now, answers apart.
    #[cfg(test)]
    pub(crate) fn used(&self) -> usize {
        self.used.get()
    }

    /// Review 10: what's charged to the kept statements' half now, and how many texts are shared.
    #[cfg(test)]
    pub(crate) fn kept_bytes(&self) -> usize {
        self.kept.get()
    }

    #[cfg(test)]
    pub(crate) fn shared_texts(&self) -> usize {
        self.texts.lock().unwrap().len()
    }

    /// The answers the endpoint's connections buffer for their clients now (allocated).
    pub fn answers(&self) -> usize {
        self.answers.get()
    }

    /// Where reads, copies and kept statements stop: the rest is for admissions.
    fn flow_ceiling(&self) -> usize {
        self.limit - self.limit / 4
    }
}

/// Why [`Ledger::keep_statement`] didn't keep a statement.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Keep {
    Refused,
    /// Not now: the endpoint's budget is full of what's in flight.
    Later,
}

/// One connection's bytes in rolld, all of them (docs/postgres/pooled-url.md, "Built (phase 2)",
/// invariant A), charged here and to the endpoint's [`Budget`]:
/// - `kept`: what outlives a message, its statements' names and texts (each with a fixed cost).
///   Past half the connection's cap, or past half the endpoint's budget in kept statements, a
///   statement is refused (`54000`).
/// - `flow`: its buffers but its answers, the backend's it holds, and the answers it's owed. Room
///   for a client's read is reserved before the read; with none, the proxy stops reading the
///   client (backpressure, looking again shortly), and never ends it for that. A message read
///   whole is admitted with its whole room, from the endpoint's share for admissions.
/// - `answers`: what it buffers for its client, its own and its backend's ([`Budget`]).
pub(crate) struct Ledger {
    budget: Arc<Budget>,
    cap: usize,
    /// Its role, for the role's part of the admissions.
    role: String,
    /// What it keeps, its statements' shared texts included (its own half counts them), and of
    /// that what's charged to the endpoint as its own (the rest is the endpoint's shared texts).
    kept: usize,
    charged: usize,
    flow: usize,
    admitted: usize,
    answers: usize,
}

impl Ledger {
    pub fn new(budget: Arc<Budget>, cap: usize, role: &str) -> Ledger {
        Ledger { budget, cap, role: role.to_string(), kept: 0, charged: 0, flow: 0, admitted: 0, answers: 0 }
    }

    /// What's kept now.
    #[cfg(test)]
    pub fn kept(&self) -> usize {
        self.kept
    }

    /// Keep a statement: `own` bytes (its name and fixed cost) the connection's, its `text` the
    /// endpoint's, stored and charged once however many connections keep it (review 9: drivers'
    /// warm caches, the same statements in every connection of an app, filled the endpoint's
    /// half). The connection's own half counts the whole statement. The endpoint's copy of the
    /// text, or why not.
    pub fn keep_statement(&mut self, own: usize, text: &[u8]) -> Result<Bytes, Keep> {
        if self.kept + own + text.len() > self.cap / 2 {
            return Err(Keep::Refused);
        }
        let b = self.budget.clone();
        let mut texts = b.texts.lock().unwrap();
        let shared = texts.get_key_value(text).map(|(k, _)| k.clone());
        let n = own + if shared.is_some() { 0 } else { text.len() };
        if !b.kept.take(n, b.limit / 2) {
            return Err(Keep::Refused);
        }
        if !b.used.take(n, b.flow_ceiling()) {
            b.kept.give(n);
            return Err(Keep::Later);
        }
        let shared = shared.unwrap_or_else(|| Bytes::copy_from_slice(text));
        *texts.entry(shared.clone()).or_default() += 1;
        self.kept += own + text.len();
        self.charged += own;
        Ok(shared)
    }

    /// A statement [`Ledger::keep_statement`] kept is gone: its text is the endpoint's still while
    /// another connection keeps it.
    pub fn unkeep_statement(&mut self, own: usize, text: &Bytes) {
        self.kept = self.kept.saturating_sub(own + text.len());
        self.unkeep_charged(own);
        let mut texts = self.budget.texts.lock().unwrap();
        if let Some(n) = texts.get_mut(&text[..]) {
            *n -= 1;
            if *n == 0 {
                texts.remove(&text[..]);
                self.budget.kept.give(text.len());
                self.budget.used.give(text.len());
            }
        }
    }

    fn unkeep_charged(&mut self, n: usize) {
        let n = n.min(self.charged);
        self.charged -= n;
        self.budget.kept.give(n);
        self.budget.used.give(n);
    }

    /// Whether a message of `n` bytes read whole could ever be admitted: within its role's part of
    /// the admissions (review 9: one past it waited for good).
    pub fn admissible(&self, n: usize) -> bool {
        n <= self.budget.limit / 8
    }

    /// Whether a message of `n` bytes could ever be held whole, beside what's kept.
    pub fn fits_message(&self, n: usize) -> bool {
        self.kept + n <= self.cap
    }

    /// Room for `n` more bytes of flow (a read), if there is some.
    pub fn reserve(&mut self, n: usize) -> bool {
        if self.kept + self.flow + n > self.cap || !self.budget.used.take(n, self.budget.flow_ceiling()) {
            return false;
        }
        self.flow += n;
        true
    }

    /// Room for a read of `n` that's never held back by others: a client holding a backend (review
    /// 7: it would hold its backend meanwhile), or the head of an idle client's next message
    /// (review 8). Within its own cap, and past the endpoint's budget when that's full (counted, as
    /// a backend's reads are); its buffers bound it.
    pub fn reserve_held(&mut self, n: usize) -> bool {
        if self.kept + self.flow + n > self.cap {
            return false;
        }
        if !self.budget.used.take(n, self.budget.flow_ceiling()) {
            self.budget.used.force(n);
        }
        self.flow += n;
        true
    }

    /// Room for `n` bytes copying a statement it keeps (one prepared again on another backend):
    /// within the cap beside the rest of the flow (the kept text is counted once as kept, once
    /// here as the copy) and within the endpoint's budget.
    pub fn reserve_copy(&mut self, n: usize) -> bool {
        if self.flow + n > self.cap || !self.budget.used.take(n, self.budget.flow_ceiling()) {
            return false;
        }
        self.flow += n;
        true
    }

    /// Admit a message of `need` bytes to be read whole: its room (past `have`, what the
    /// connection holds of it already) is reserved now, from the endpoint's share for admissions
    /// (the last quarter of its budget, which nothing else takes), and no role more than half of
    /// that. `false`: not now (it waits, unread).
    pub fn admit(&mut self, need: usize, have: usize) -> bool {
        let extra = need.saturating_sub(self.admitted);
        let room = need.saturating_sub(have);
        if self.kept + self.flow + room > self.cap {
            return false;
        }
        let b = self.budget.clone();
        let mut roles = b.roles.lock().unwrap();
        let mine = roles.get(&self.role).copied().unwrap_or(0);
        if mine + extra > b.limit / 8 || !b.admitted.take(extra, b.limit / 4) {
            return false;
        }
        *roles.entry(self.role.clone()).or_default() += extra;
        drop(roles);
        b.used.force(room);
        self.flow += room;
        self.admitted += extra;
        true
    }

    /// The admitted message has arrived (or gone): its share for admissions is given back (its
    /// bytes are flow now).
    pub fn unadmit(&mut self) {
        let n = std::mem::take(&mut self.admitted);
        if n > 0 {
            self.give_role(n);
            self.budget.admitted.give(n);
        }
    }

    fn give_role(&self, n: usize) {
        let mut roles = self.budget.roles.lock().unwrap();
        if let Some(r) = roles.get_mut(&self.role) {
            *r = r.saturating_sub(n);
            if *r == 0 {
                roles.remove(&self.role);
            }
        }
    }

    /// The flow and the answers as they are now: what a reservation didn't use goes back.
    pub fn settle(&mut self, flow: usize, answers: usize) {
        if flow >= self.flow {
            self.budget.used.force(flow - self.flow);
        } else {
            self.budget.used.give(self.flow - flow);
        }
        self.flow = flow;
        if answers >= self.answers {
            self.budget.answers.force(answers - self.answers);
        } else {
            self.budget.answers.give(self.answers - answers);
        }
        self.answers = answers;
    }
}

impl Drop for Ledger {
    fn drop(&mut self) {
        // (Kept texts are given back as the relay drops its statements.)
        self.budget.used.give(self.charged + self.flow);
        self.budget.kept.give(self.charged);
        self.budget.answers.give(self.answers);
        self.unadmit();
    }
}

pub(crate) fn refusal(what: &str) -> String {
    format!("the pooled URL keeps no more {what} for this connection (or this endpoint's connections together): close prepared statements, or use the direct URL (DATABASE_URL)")
}

/// Told when a backend opens or closes: backends count toward a compute's connections, clients
/// don't (section 9).
pub trait Hooks: Send + Sync + 'static {
    fn opened(&self, endpoint: &str);
    fn closed(&self, endpoint: &str);
}

/// A pool: one role's backends to one database of one endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PoolKey {
    pub role: String,
    pub database: String,
}

/// What a compute said about a role, from one read of `pg_authid` on each pooled login; never
/// cached (a rotation, `NOLOGIN`, a drop or a passed `VALID UNTIL` counts at the next login).
#[derive(Clone)]
pub struct RoleSecret {
    /// `rolpassword`: a verifier, never logged.
    pub password: Option<String>,
    pub can_login: bool,
    /// `rolvaliduntil` has passed.
    pub expired: bool,
    /// `rolsuper` or `rolreplication`: never on the pooled URL.
    pub privileged: bool,
}

impl std::fmt::Debug for RoleSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoleSecret").field("can_login", &self.can_login).field("expired", &self.expired).field("privileged", &self.privileged).finish_non_exhaustive()
    }
}

/// What a backend holds that the relay reads and changes: carried between clients with it.
#[derive(Default)]
pub(crate) struct BackendState {
    /// Bytes read from it and not yet handled.
    pub inbox: BytesMut,
    /// Its reported settings (`ParameterStatus`), as it last said.
    pub params: BTreeMap<String, String>,
    /// Statements the proxy prepared on it: a `Parse` body (text and types) → its name here.
    pub stmts: HashMap<Bytes, Bytes>,
    pub next_stmt: u64,
}

impl BackendState {
    /// A name of the proxy's own for a statement on this backend (`_roll_p<n>`), never reused.
    pub fn fresh_name(&mut self) -> Bytes {
        self.next_stmt += 1;
        Bytes::from(format!("_roll_p{}", self.next_stmt))
    }
}

/// A backend logged in to a compute.
pub(crate) struct Backend {
    pub r: OwnedReadHalf,
    pub w: OwnedWriteHalf,
    pub state: BackendState,
    pub addr: SocketAddr,
    pub pid: i32,
    pub secret: Vec<u8>,
    pub idle_since: Instant,
    pub slot: Slot,
}

impl Backend {
    /// Whether an idle backend is still there: it sent nothing (an idle one never does but to
    /// say it's going) and isn't closed.
    fn alive(&self) -> bool {
        self.state.inbox.is_empty() && matches!(self.r.try_read(&mut [0u8; 1]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    }
}

/// One backend open or opening, counted against its pool and endpoint until it drops.
pub(crate) struct Slot {
    pooler: Weak<Pooler>,
    pub endpoint: Arc<str>,
    pub key: PoolKey,
    pid: Option<i32>,
}

impl Slot {
    /// Its backend's process id, once logged in (rolld leaves these to the pool when it ends a
    /// role's sessions).
    pub fn set_pid(&mut self, pid: i32) {
        if let Some(p) = self.pooler.upgrade() {
            p.state.lock().unwrap().eps.entry(self.endpoint.to_string()).or_default().pids.push(pid);
        }
        self.pid = Some(pid);
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(p) = self.pooler.upgrade() {
            p.freed(self);
        }
    }
}

/// What a waiting client is handed.
#[allow(clippy::large_enum_variant)] // each moves once, per backend handed out
pub(crate) enum Grant {
    Backend(Backend),
    /// A free slot: the client opens a backend in it.
    Slot(Slot),
}

/// What [`Pooler::take`] found.
#[allow(clippy::large_enum_variant)] // each moves once, per backend handed out
pub(crate) enum Take {
    Backend(Backend),
    Open(Slot),
    Wait(oneshot::Receiver<Grant>),
}

/// A pooled client, as others see it: to end it, and to cancel its query.
pub(crate) struct Shared {
    pub kill: Notify,
    pub current: Mutex<Current>,
}

/// The backend a client holds now, for its cancel requests.
#[derive(Default)]
pub(crate) struct Current {
    pub target: Option<(SocketAddr, i32, Vec<u8>)>,
    /// A cancel went to it: it's closed on release, never pooled.
    pub cancelled: bool,
}

struct ClientEntry {
    endpoint: String,
    role: String,
    /// Unix ms when its login began (before its verifier was read).
    at: i64,
    shared: Arc<Shared>,
    /// Its pool, once its login is done; `None` while it's still logging in.
    joined: Option<PoolKey>,
}

#[derive(Default)]
struct Ep {
    /// The compute's address the pools were filled from: another empties them.
    addr: Option<SocketAddr>,
    /// Backends open or opening, every pool together.
    open: usize,
    clients: usize,
    pools: HashMap<PoolKey, Pool>,
    /// The pooled backends' process ids.
    pids: Vec<i32>,
    /// Its clients' statement bytes together.
    budget: Option<Arc<Budget>>,
}

#[derive(Default)]
struct Pool {
    idle: Vec<Backend>,
    open: usize,
    waiters: VecDeque<oneshot::Sender<Grant>>,
    clients: usize,
    /// The newest login's key: what opens new backends. Gone with the pool's last client.
    key: Option<Key>,
    /// What a backend reported at login (`ParameterStatus`), to answer logins that need none.
    params: Option<BTreeMap<String, String>>,
}

impl Pool {
    fn live_waiter(&mut self) -> Option<oneshot::Sender<Grant>> {
        while let Some(tx) = self.waiters.pop_front() {
            if !tx.is_closed() {
                return Some(tx);
            }
        }
        None
    }

    fn has_waiters(&mut self) -> bool {
        self.waiters.retain(|tx| !tx.is_closed());
        !self.waiters.is_empty()
    }
}

#[derive(Default)]
struct State {
    eps: HashMap<String, Ep>,
    clients: HashMap<u64, ClientEntry>,
    cancels: HashMap<(i32, Vec<u8>), Arc<Shared>>,
    next_client: u64,
}

pub struct Pooler {
    pub limits: Limits,
    hooks: Box<dyn Hooks>,
    state: Mutex<State>,
    /// The proxy's own: a missing role's mock salt.
    pub(crate) mock_secret: [u8; 32],
    /// Refused logins logged in the current minute, and how many more weren't.
    refused: Mutex<(Instant, u32, u64)>,
}

/// Refused pooled logins logged a minute, at most.
const REFUSED_LOGGED: u32 = 20;

impl Pooler {
    /// A pooler, with its reaper of idle backends running (it needs a Tokio runtime).
    pub fn new(limits: Limits, hooks: impl Hooks) -> Arc<Pooler> {
        // The largest statement a connection may send is admissible only within its role's part
        // of the admissions: a connection's cap at most a quarter of its endpoint's budget
        // (review 9).
        assert!(limits.connection_bytes <= limits.endpoint_bytes / 4, "the pooled URL's connection_bytes must be at most a quarter of endpoint_bytes");
        let mut mock_secret = [0u8; 32];
        getrandom::fill(&mut mock_secret).expect("os randomness");
        let pooler = Arc::new(Pooler { limits, hooks: Box::new(hooks), state: Mutex::default(), mock_secret, refused: Mutex::new((Instant::now(), 0, 0)) });
        let weak = Arc::downgrade(&pooler);
        let every = (pooler.limits.idle / 4).clamp(Duration::from_millis(100), Duration::from_secs(5));
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            loop {
                tick.tick().await;
                let Some(p) = weak.upgrade() else { return };
                p.reap();
            }
        });
        pooler
    }

    /// A pooled login refused (`code`): logged with ids only, at most [`REFUSED_LOGGED`] a minute,
    /// as the compute logs a direct one's; the rest are counted and said when the minute turns.
    pub(crate) fn refused_login(&self, endpoint: &str, role: &str, peer: Option<SocketAddr>, code: &str) {
        let mut r = self.refused.lock().unwrap();
        if r.0.elapsed() >= Duration::from_secs(60) {
            if r.2 > 0 {
                tracing::info!(unlogged = r.2, "more pooled logins were refused in the last minute");
            }
            *r = (Instant::now(), 0, 0);
        }
        if r.1 < REFUSED_LOGGED {
            r.1 += 1;
            tracing::info!(endpoint, role, peer = ?peer.map(|p| p.ip()), code, "a pooled login was refused");
        } else {
            r.2 += 1;
        }
    }

    /// Close the backends idle longer than the limit.
    fn reap(&self) {
        let mut gone = Vec::new();
        {
            let mut st = self.state.lock().unwrap();
            for ep in st.eps.values_mut() {
                for pool in ep.pools.values_mut() {
                    let (old, keep): (Vec<_>, Vec<_>) = pool.idle.drain(..).partition(|b| b.idle_since.elapsed() >= self.limits.idle);
                    pool.idle = keep;
                    gone.extend(old);
                }
            }
        }
        drop(gone);
    }

    /// A client's way to a backend: an idle one, a slot to open one in (an idle one of the
    /// endpoint's largest pool closed to make room, if need be), or a place in the queue.
    pub(crate) fn take(self: &Arc<Self>, endpoint: &str, key: &PoolKey) -> Take {
        let mut gone = Vec::new();
        let mut opened = false;
        let take = {
            let mut st = self.state.lock().unwrap();
            let ep = st.eps.entry(endpoint.to_string()).or_default();
            let pool = ep.pools.entry(key.clone()).or_default();
            let mut found = None;
            while let Some(b) = pool.idle.pop() {
                if b.alive() {
                    found = Some(b);
                    break;
                }
                gone.push(b);
            }
            if let Some(b) = found {
                Take::Backend(b)
            } else if ep.open < self.limits.pool_size {
                opened = true;
                Take::Open(reserve(&Arc::downgrade(self), ep, endpoint, key))
            } else if let Some(victim) = largest_idle(ep, key) {
                // Its slot is this pool's now: the endpoint's count doesn't move.
                let Backend { r, w, mut slot, .. } = victim;
                ep.pids.retain(|p| Some(*p) != slot.pid);
                ep.pools.get_mut(&slot.key).unwrap().open -= 1;
                ep.pools.get_mut(key).unwrap().open += 1;
                slot.key = key.clone();
                slot.pid = None;
                drop((r, w));
                Take::Open(slot)
            } else {
                let (tx, rx) = oneshot::channel();
                ep.pools.get_mut(key).unwrap().waiters.push_back(tx);
                Take::Wait(rx)
            }
        };
        if opened {
            self.hooks.opened(endpoint);
        }
        drop(gone);
        take
    }

    /// A slot given back (its backend closed, or it never opened): a waiter of the pool first,
    /// else one of the endpoint's other pools, gets a slot in its place.
    fn freed(&self, slot: &Slot) {
        let endpoint = &*slot.endpoint;
        let grant = {
            let mut st = self.state.lock().unwrap();
            let Some(ep) = st.eps.get_mut(endpoint) else { return };
            ep.open = ep.open.saturating_sub(1);
            if let Some(pid) = slot.pid {
                ep.pids.retain(|p| *p != pid);
            }
            if let Some(pool) = ep.pools.get_mut(&slot.key) {
                pool.open = pool.open.saturating_sub(1);
            }
            let waiter = std::iter::once(slot.key.clone())
                .chain(ep.pools.keys().filter(|k| **k != slot.key).cloned().collect::<Vec<_>>())
                .find_map(|k| ep.pools.get_mut(&k).and_then(Pool::live_waiter).map(|tx| (k, tx)));
            let grant = waiter.filter(|_| ep.open < self.limits.pool_size).map(|(k, tx)| (reserve(&slot.pooler, ep, endpoint, &k), tx));
            prune(&mut st, endpoint);
            grant
        };
        self.hooks.closed(endpoint);
        if let Some((slot, tx)) = grant {
            self.hooks.opened(endpoint);
            // A waiter that just left gives it back (its drop frees it again).
            let _ = tx.send(Grant::Slot(slot));
        }
    }

    /// A backend that was reset, back to its pool: to the first waiter of its pool, else idle
    /// (or closed, when another pool waits for room at the endpoint's cap).
    pub(crate) fn put_back(&self, mut b: Backend) {
        loop {
            let to = {
                let mut st = self.state.lock().unwrap();
                let cap = self.limits.pool_size;
                let Some(ep) = st.eps.get_mut(&*b.slot.endpoint) else { return };
                if ep.addr != Some(b.addr) {
                    None
                } else {
                    let key = b.slot.key.clone();
                    match ep.pools.get_mut(&key).and_then(Pool::live_waiter) {
                        Some(tx) => Some(tx),
                        None => {
                            let others_wait = ep.open >= cap && ep.pools.iter_mut().any(|(k, p)| *k != key && p.has_waiters());
                            if !others_wait {
                                b.idle_since = Instant::now();
                                ep.pools.get_mut(&key).unwrap().idle.push(b);
                                return;
                            }
                            None
                        }
                    }
                }
            };
            match to {
                // Closed: its slot goes to whoever waits.
                None => return,
                Some(tx) => match tx.send(Grant::Backend(b)) {
                    Ok(()) => return,
                    Err(Grant::Backend(back)) => b = back,
                    Err(Grant::Slot(_)) => unreachable!(),
                },
            }
        }
    }

    /// The address the endpoint's compute answers on now: another empties its pools' idle
    /// backends (a restart, a restore); those in use close as they come back.
    pub(crate) fn saw_addr(&self, endpoint: &str, addr: SocketAddr) {
        let gone: Vec<Backend> = {
            let mut st = self.state.lock().unwrap();
            let ep = st.eps.entry(endpoint.to_string()).or_default();
            if ep.addr == Some(addr) {
                return;
            }
            ep.addr = Some(addr);
            ep.pools.values_mut().flat_map(|p| p.idle.drain(..)).collect()
        };
        drop(gone);
    }

    /// The pool's key for opening backends.
    pub(crate) fn key(&self, endpoint: &str, key: &PoolKey) -> Option<Key> {
        self.state.lock().unwrap().eps.get(endpoint)?.pools.get(key)?.key.clone()
    }

    pub(crate) fn params(&self, endpoint: &str, key: &PoolKey) -> Option<BTreeMap<String, String>> {
        self.state.lock().unwrap().eps.get(endpoint)?.pools.get(key)?.params.clone()
    }

    pub(crate) fn set_params(&self, endpoint: &str, key: &PoolKey, params: &BTreeMap<String, String>) {
        if let Some(pool) = self.state.lock().unwrap().eps.get_mut(endpoint).and_then(|e| e.pools.get_mut(key)) {
            pool.params = Some(params.clone());
        }
    }

    /// A pooled login begins (at `at`, before its verifier is read): from now on ending the role's
    /// sessions ([`Pooler::end_clients`]) reaches it, through the returned `Shared`'s `kill`, even
    /// in the middle of its SCRAM exchange.
    pub(crate) fn begin(&self, endpoint: &str, role: &str, at: i64) -> (u64, Arc<Shared>) {
        let mut st = self.state.lock().unwrap();
        let shared = Arc::new(Shared { kill: Notify::new(), current: Mutex::default() });
        st.next_client += 1;
        let id = st.next_client;
        st.clients.insert(id, ClientEntry { endpoint: endpoint.to_string(), role: role.to_string(), at, shared: shared.clone(), joined: None });
        (id, shared)
    }

    /// A login done: counted, its key the pool's, its cancel key known. `false` when the endpoint
    /// has as many clients as it takes.
    pub(crate) fn join(&self, id: u64, key: &PoolKey, login: Key, cancel: (i32, Vec<u8>)) -> bool {
        let mut st = self.state.lock().unwrap();
        let Some(endpoint) = st.clients.get(&id).map(|c| c.endpoint.clone()) else { return false };
        let ep = st.eps.entry(endpoint).or_default();
        if ep.clients >= self.limits.max_clients {
            return false;
        }
        ep.clients += 1;
        let pool = ep.pools.entry(key.clone()).or_default();
        pool.clients += 1;
        pool.key = Some(login);
        let c = st.clients.get_mut(&id).expect("begun");
        c.joined = Some(key.clone());
        let shared = c.shared.clone();
        st.cancels.insert(cancel, shared);
        true
    }

    /// The endpoint's statement budget, shared by its clients.
    /// What `endpoint`'s connections buffer of answers for their clients now (at most
    /// [`crate::relay::ANSWERS`] each), as allocated.
    pub fn answers(&self, endpoint: &str) -> usize {
        let st = self.state.lock().unwrap();
        st.eps.get(endpoint).and_then(|e| e.budget.as_ref()).map_or(0, |b| b.answers())
    }

    pub(crate) fn budget(&self, endpoint: &str) -> Arc<Budget> {
        let mut st = self.state.lock().unwrap();
        st.eps.entry(endpoint.to_string()).or_default().budget.get_or_insert_with(|| Budget::new(self.limits.endpoint_bytes)).clone()
    }

    /// A client gone (or a login that didn't finish). The pool's key goes with its last client.
    pub(crate) fn leave(&self, id: u64, cancel: &(i32, Vec<u8>)) {
        let mut st = self.state.lock().unwrap();
        st.cancels.remove(cancel);
        let Some(c) = st.clients.remove(&id) else { return };
        if let (Some(key), Some(ep)) = (&c.joined, st.eps.get_mut(&c.endpoint)) {
            ep.clients = ep.clients.saturating_sub(1);
            if let Some(pool) = ep.pools.get_mut(key) {
                pool.clients = pool.clients.saturating_sub(1);
                if pool.clients == 0 {
                    pool.key = None;
                }
            }
        }
        prune(&mut st, &c.endpoint);
    }

    /// Whether a client could log in at `endpoint` now (the count is checked again at join).
    pub(crate) fn room(&self, endpoint: &str) -> bool {
        self.state.lock().unwrap().eps.get(endpoint).is_none_or(|e| e.clients < self.limits.max_clients)
    }

    /// Where a pooled cancel request goes: the backend its client holds, marked so it's never
    /// pooled again. `None`: no such client, or it holds none (dropped, as Postgres drops an
    /// unknown key).
    pub fn cancel(&self, pid: i32, key: &[u8]) -> Option<(SocketAddr, i32, Vec<u8>)> {
        let shared = self.state.lock().unwrap().cancels.get(&(pid, key.to_vec()))?.clone();
        let mut current = shared.current.lock().unwrap();
        let target = current.target.clone()?;
        current.cancelled = true;
        Some(target)
    }

    /// End `role`'s pooled clients at `endpoint` whose login began before `before` (and at or
    /// after `after`, if given; unix ms), with `57P01`, as `pg_terminate_backend` ends a session:
    /// those still logging in too. How many.
    pub fn end_clients(&self, endpoint: &str, role: &str, after: Option<i64>, before: i64) -> u64 {
        let st = self.state.lock().unwrap();
        let mut ended = 0;
        for c in st.clients.values().filter(|c| c.endpoint == endpoint && c.role == role && c.at < before && after.is_none_or(|a| c.at >= a)) {
            c.shared.kill.notify_one();
            ended += 1;
        }
        ended
    }

    /// The process ids of the endpoint's pooled backends: rolld's own ending of a role's
    /// sessions leaves them to the pool (their clients are ended here instead).
    pub fn backend_pids(&self, endpoint: &str) -> Vec<i32> {
        self.state.lock().unwrap().eps.get(endpoint).map(|e| e.pids.clone()).unwrap_or_default()
    }

    /// Backends open or opening at `endpoint`, and pooled clients.
    pub fn counts(&self, endpoint: &str) -> (usize, usize) {
        self.state.lock().unwrap().eps.get(endpoint).map_or((0, 0), |e| (e.open, e.clients))
    }
}

/// Count a backend open or opening.
fn reserve(pooler: &Weak<Pooler>, ep: &mut Ep, endpoint: &str, key: &PoolKey) -> Slot {
    ep.open += 1;
    ep.pools.entry(key.clone()).or_default().open += 1;
    Slot { pooler: pooler.clone(), endpoint: endpoint.into(), key: key.clone(), pid: None }
}

/// An idle backend of the endpoint's largest other pool, to close for room.
fn largest_idle(ep: &mut Ep, but: &PoolKey) -> Option<Backend> {
    let key = ep.pools.iter().filter(|(k, p)| *k != but && !p.idle.is_empty()).max_by_key(|(_, p)| p.open).map(|(k, _)| k.clone())?;
    let pool = ep.pools.get_mut(&key)?;
    // The longest idle.
    Some(pool.idle.remove(0))
}

/// Forget what's empty.
fn prune(st: &mut State, endpoint: &str) {
    let Some(ep) = st.eps.get_mut(endpoint) else { return };
    ep.pools.retain(|_, p| p.open > 0 || p.clients > 0 || !p.waiters.is_empty());
    if ep.pools.is_empty() && ep.clients == 0 && ep.open == 0 {
        // The address stays: it's how a restart is told apart.
        ep.pids.clear();
    }
}
