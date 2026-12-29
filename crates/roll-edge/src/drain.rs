//! Whether this node should get new connections, and the order a stopping node lets go of them.
//!
//! `GET /healthz` (the NLB's health check) says 200 while the node serves, waits for nothing it
//! can't serve without ([`Drain::set_waiting`]) and isn't draining. On SIGTERM, [`Drain::stop`]
//! runs the stop in this order, so a client is moved once:
//!
//! 1. `/healthz` fails at once; the listeners keep accepting and serving while the NLB takes the
//!    node out (its health check every 5 s, out after 2 failures, then the NLB acting on it: the
//!    delay, 40 s), and each HTTP answer closes its connection, so the ones a proxy keeps open move
//!    too;
//! 2. the listeners stop accepting (a connection that still arrives is refused, or hangs where a
//!    supervisor holds the socket open: the delay has to outlast the NLB). The HTTP connections
//!    they took are still served: one with an answer under way closes behind it, and one that
//!    hasn't asked yet, or that a proxy keeps open, may have a request on the way. It closes with
//!    its next answer, or without one after a few seconds ([`HANDOVER_LINGER`]). A request that
//!    may do something, and an answer under way, get as long as the stop has ([`Asked`]);
//! 3. meanwhile the products drain: each hands its tenants to other nodes and closes those tenants'
//!    connections itself, gradually, as it lets each one go;
//! 4. the edge closes the connections still open: the ones no product here owns (spliced on to
//!    another node's tenant, or never past their first message).

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// How long an HTTP connection may stay silent once the listeners stopped accepting. A new one
/// needs a TLS handshake's round trips (and maybe a packet sent again) before its first request;
/// those a proxy keeps open had the whole delay to go, each with an answer.
const LINGER: Duration = Duration::from_secs(3);

/// The same when the next process serves already ([`Drain::set_relieved`]): there is no delay
/// then, so this is all the time a kept connection has to go with an answer. One closed while
/// it's silent can still cross a request on its way, the more rarely the longer it was silent.
/// No longer than queue clients get to move (rolld's `stop`), which runs beside it: a deploy
/// waits for it on every node.
pub const HANDOVER_LINGER: Duration = Duration::from_secs(10);

/// How long a closed HTTP connection waits for its client to close it too: a round trip, and some.
pub(crate) const GOODBYE: Duration = Duration::from_secs(1);

/// Requests that a stop waits for, beyond the few seconds it gives every connection: their answer is what says that they were
/// done. One that asks for something to be done (neither `GET` nor `HEAD`), from its start; every other from its
/// answer's start; each until its answer's last byte. Not an event stream or a WebSocket: they don't end by themselves.
#[derive(Clone)]
pub struct Asked(Arc<watch::Sender<usize>>);

impl Default for Asked {
    fn default() -> Self {
        Self(Arc::new(watch::channel(0).0))
    }
}

/// One of them, until it's dropped.
pub struct Held(Asked);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.0.send_modify(|n| *n -= 1);
    }
}

impl Asked {
    fn hold(&self) -> Held {
        self.0.send_modify(|n| *n += 1);
        Held(self.clone())
    }

    /// A request came.
    pub fn request(&self, method: &Method) -> Option<Held> {
        (!matches!(*method, Method::GET | Method::HEAD)).then(|| self.hold())
    }

    /// Its answer begins: what holds until its last byte.
    pub fn answer(&self, held: Option<Held>, status: StatusCode, headers: &HeaderMap) -> Option<Held> {
        let endless = status == StatusCode::SWITCHING_PROTOCOLS
            || headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/event-stream"));
        (!endless).then(|| held.unwrap_or_else(|| self.hold()))
    }

    pub fn count(&self) -> usize {
        *self.0.borrow()
    }

    /// Resolves once there is none.
    pub async fn none(&self) {
        let _ = self.0.subscribe().wait_for(|n| *n == 0).await;
    }
}

/// Where a stop is, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Running,
    /// Health checks fail; everything else goes on.
    Draining,
    /// The listeners take no new connections.
    Refusing,
    /// HTTP connections close, but for the request in flight.
    Finishing,
    /// The connections left are being closed.
    Closing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    serving: bool,
    /// Held by a supervisor: the listeners take nothing yet, though the node could serve.
    held: bool,
    /// What the node needs before it's put into service, in words.
    waiting: Option<&'static str>,
    /// The next process already accepts on this node's listeners: health checks go on passing.
    relieved: bool,
    phase: Phase,
    /// Listeners still accepting ([`Listening`] guards alive).
    listening: usize,
}

/// A listener's accept loop is running: the drain's stop waits for every one to close before the
/// products drain. Dropped when the listener's socket is closed (or its task ends).
pub struct Listening(Drain);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.0.send_modify(|s| s.listening = s.listening.saturating_sub(1));
    }
}

/// An HTTP connection a listener took, until it's dropped: a stop waits for it, for a few
/// seconds.
pub struct Open(Drain);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.1.send_modify(|n| *n -= 1);
    }
}

/// Shared by everything that needs to know: the health check, the listeners, the products' own
/// drains. The second is how many HTTP connections are open: apart, so that one coming or going
/// wakes nobody but a stop. The third is those of their requests a stop waits for.
#[derive(Clone)]
pub struct Drain(Arc<watch::Sender<State>>, Arc<watch::Sender<usize>>, Asked);

impl Default for Drain {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Drain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = *self.0.borrow();
        f.debug_struct("Drain").field("serving", &s.serving).field("phase", &s.phase).finish()
    }
}

impl Drain {
    /// Not serving yet, not draining.
    pub fn new() -> Self {
        let state = State { serving: false, held: false, waiting: None, relieved: false, phase: Phase::Running, listening: 0 };
        Self(Arc::new(watch::channel(state).0), Arc::new(watch::channel(0).0), Asked::default())
    }

    /// The listeners are up (or, `false`, down).
    pub fn set_serving(&self, serving: bool) {
        self.0.send_modify(|s| s.serving = serving);
    }

    /// Held (`true`): the listeners take no connection, even once serving, until released
    /// (`false`). A supervisor starts the next build held, beside the one serving, and releases
    /// it when the node switches to it.
    pub fn set_held(&self, held: bool) {
        self.0.send_modify(|s| s.held = held);
    }

    /// `/healthz` fails, naming what the node waits for, until it has it (`None`). The listeners
    /// take connections meanwhile: where no node has it, the NLB sends to every one of them, and
    /// what doesn't need it is answered.
    pub fn set_waiting(&self, on: Option<&'static str>) {
        self.0.send_modify(|s| s.waiting = on);
    }

    /// The next process already takes this node's connections: the node stays in service while
    /// this one drains (a health check it still answers passes), and silent connections get
    /// [`HANDOVER_LINGER`].
    pub fn set_relieved(&self) {
        self.0.send_modify(|s| s.relieved = true);
    }

    fn reach(&self, phase: Phase) {
        self.0.send_if_modified(|s| {
            let later = phase > s.phase;
            if later {
                s.phase = phase;
            }
            later
        });
    }

    async fn reached(&self, phase: Phase) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|s| s.phase >= phase).await;
    }

    /// Start draining: `/healthz` fails from now on. It doesn't stop.
    pub fn start(&self) {
        self.reach(Phase::Draining);
    }

    /// The listeners stop accepting (draining too).
    pub fn stop_accepting(&self) {
        self.reach(Phase::Refusing);
    }

    /// A listener starts accepting; it stops (and closes its socket) at [`Drain::stop_accepting`].
    pub fn listening(&self) -> Listening {
        self.0.send_modify(|s| s.listening += 1);
        Listening(self.clone())
    }

    /// An HTTP connection was taken: called before its listener's [`Listening`] can go, so a stop
    /// never misses it.
    pub fn opened(&self) -> Open {
        self.1.send_modify(|n| *n += 1);
        Open(self.clone())
    }

    /// The requests a stop waits for.
    pub fn asked(&self) -> &Asked {
        &self.2
    }

    /// Resolves once no listener accepts any more (every [`Listening`] guard dropped).
    async fn listeners_closed(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|s| s.listening == 0).await;
    }

    /// Close the connections still open (everything before it too).
    pub fn close(&self) {
        self.reach(Phase::Closing);
    }

    /// Give the HTTP connections still open time for their last answer, then have the silent ones
    /// closed, and wait for that: the process ends soon after the stop. The requests that count ([`Asked`]) are waited for until
    /// `until`.
    async fn last_answers(&self, until: tokio::time::Instant) {
        let linger = if self.0.borrow().relieved { HANDOVER_LINGER } else { LINGER };
        let mut open = self.1.subscribe();
        let _ = tokio::time::timeout(linger, open.wait_for(|n| *n == 0)).await;
        self.reach(Phase::Finishing);
        let (asked, began) = (self.2.count(), tokio::time::Instant::now());
        if asked > 0 {
            let _ = tokio::time::timeout_at(until, self.2.none()).await;
            let (left, waited_ms) = (self.2.count(), began.elapsed().as_millis() as u64);
            match left {
                0 => tracing::info!(asked, waited_ms, "edge: waited for the requests under way"),
                _ => tracing::warn!(asked, left, waited_ms, "edge: requests still under way at the end of a stop; they get no answer"),
            }
        }
        let _ = tokio::time::timeout(GOODBYE, open.wait_for(|n| *n == 0)).await;
    }

    /// The stop, in order (see the module docs): fail health checks, keep accepting for `delay`,
    /// stop accepting, run `products` (their drains, which close their own connections) while HTTP
    /// connections get their last answer, then close what's left. Returns what `products` returned.
    ///
    /// Requests under way ([`Asked`]) are waited for until `most` after the call, however soon `products` is done: a node that only
    /// passes them on has little to drain.
    pub async fn stop<T>(&self, delay: Duration, most: Duration, products: impl Future<Output = T>) -> T {
        let until = tokio::time::Instant::now() + most;
        self.start();
        tokio::time::sleep(delay).await;
        self.stop_accepting();
        // Closed before the products let go of anything (an accept loop stuck elsewhere doesn't
        // hold the stop up for long).
        let _ = tokio::time::timeout(Duration::from_secs(2), self.listeners_closed()).await;
        let (out, ()) = tokio::join!(products, self.last_answers(until));
        self.close();
        out
    }

    pub fn is_draining(&self) -> bool {
        self.0.borrow().phase >= Phase::Draining
    }

    /// Serving, waiting for nothing and not draining (or relieved): what `/healthz` reports.
    pub fn healthy(&self) -> bool {
        let s = *self.0.borrow();
        s.serving && s.waiting.is_none() && (s.phase == Phase::Running || s.relieved)
    }

    /// Resolves once the listeners are up ([`Drain::set_serving`]).
    pub async fn serving(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|s| s.serving).await;
    }

    /// Resolves once the listeners are up and not held ([`Drain::set_held`]).
    pub async fn accepting(&self) {
        let mut rx = self.0.subscribe();
        let _ = rx.wait_for(|s| s.serving && !s.held).await;
    }

    /// Resolves once draining has started.
    pub async fn draining(&self) {
        self.reached(Phase::Draining).await
    }

    /// Resolves once the listeners stop accepting.
    pub async fn refusing(&self) {
        self.reached(Phase::Refusing).await
    }

    /// Resolves once HTTP connections have had their time to ask.
    pub async fn finishing(&self) {
        self.reached(Phase::Finishing).await
    }

    /// Resolves once [`Drain::close`] was called.
    pub async fn closing(&self) {
        self.reached(Phase::Closing).await
    }

    /// Run a connection's handler until it ends or the edge closes what's left: `None` if it was
    /// closed (the handler dropped, and its stream with it).
    pub async fn until_closing<T>(&self, conn: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            v = conn => Some(v),
            _ = self.closing() => None,
        }
    }

    /// The health check's answer.
    pub fn healthz(&self) -> Response {
        if self.healthy() {
            return (StatusCode::OK, "ok\n").into_response();
        }
        let s = *self.0.borrow();
        let why = match s.waiting {
            _ if s.phase >= Phase::Draining => "draining\n".to_string(),
            Some(on) => format!("starting: {on}\n"),
            None => "starting\n".to_string(),
        };
        let mut r = (StatusCode::SERVICE_UNAVAILABLE, why).into_response();
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        r
    }

    /// `GET /healthz`.
    pub fn router(&self) -> axum::Router {
        let d = self.clone();
        axum::Router::new().route("/healthz", axum::routing::get(move || std::future::ready(d.healthz())))
    }
}
