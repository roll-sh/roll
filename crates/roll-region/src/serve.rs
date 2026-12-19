//! A read region's router: each request answered from the replica where its product says
//! [`Served::Local`] and the node is fresh, sent to the home everywhere else.

use crate::freshness::{Freshness, Position, Refusal};
use crate::spool::{MERGE_MAX_LAG, Mark, Writer};
use crate::{BODY_MAX, CATCH_UP_EVERY, LOCAL_BODY_MAX, MIN_SEQ_AHEAD, MIN_SEQ_WAIT, MIN_SEQ_WAITERS, MIN_SEQ_WAITERS_PER_CLIENT, POLL_EVERY, READ_ONLY_HEADER, REGION_HEADER, SEQ_HEADER, STALE_HEADER, sign};
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Where a route is answered in a read region (docs/secrets/multi-region.md, 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Served {
    /// From the replica, while the node is fresh: names and metadata.
    Local,
    /// A read of values from the replica (a reveal, `…/values`, a resolve, an export), while the
    /// replica is within [`crate::VALUES_MAX_STALE`] of the home. The product audits it through the
    /// region's spool before it answers, and sends it home (`READ_ONLY_HEADER`) when it can't: no
    /// spool, or the read would issue a dynamic credential or read a live link (the design's
    /// `LocalOrHome`: whether a read issues is known only as it resolves).
    Values,
    /// Forwarded to the home, as it came.
    Home,
    /// Here whatever the node's freshness: health and `/v1/info`, which say what this node is.
    Always,
    /// Nowhere from a read region: 404 (the home's `/internal/` routes, which only another
    /// region's signed hop may call).
    NotFound,
}

/// The home's answer to a beacon ask.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Beacon {
    pub seq: u64,
    /// Each spool run the ask named, as far as the home merged it (`batch` 0: none of it yet);
    /// `None` from a home that doesn't say.
    pub merged: Option<Vec<Mark>>,
}

/// The home region, as a read region reaches it: rolld's signed HTTPS client, or a test's
/// in-process home behind a fault switch.
#[async_trait::async_trait]
pub trait Home: Send + Sync {
    /// Send a request to the home as it came (its own credentials, never a decision made here);
    /// the home's answer, or why there's none. `client`: the caller's address as this node saw it.
    async fn forward(&self, req: Request<Bytes>, client: Option<String>) -> Result<Response, String>;

    /// The home's beacon `seq`, asked now, telling it each spool run's last stored batch
    /// (`marks`, for its high-water marks) and asking how far it merged them.
    async fn beacon(&self, marks: &[Mark]) -> Result<Beacon, String>;
}

/// A product's table: where a request (its method and path) is answered.
pub type Classify = fn(&Method, &str) -> Served;

/// The replica's own beacon `seq` (a blocking database read).
pub type Replica = Arc<dyn Fn() -> Result<u64, String> + Send + Sync>;
/// This node's monotonic clock (a test's can be moved on).
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;
/// The caller's address as this node decides it (rolld: its trusted proxies'); the connection's
/// peer when unset.
pub type ClientOf = Arc<dyn Fn(&Request) -> Option<String> + Send + Sync>;

/// A read-region node: its region, the home, and how fresh its replica is.
pub struct Region {
    name: String,
    home: Arc<dyn Home>,
    replica: Replica,
    clock: Clock,
    client: Option<ClientOf>,
    fresh: Mutex<Freshness>,
    /// This node's spool writers: their marks go to the home with each beacon ask, and values
    /// wait while the home leaves their batches unmerged.
    spools: Vec<Arc<Writer>>,
    /// The replica's `seq` as last read, for reads waiting on their `X-Roll-Min-Seq`.
    applied: tokio::sync::watch::Sender<u64>,
    /// Held by the one waiting read that reads the replica, with when it last did.
    reading: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    /// Reads waiting on the replica now ([`MIN_SEQ_WAITERS`] at most), and by client address
    /// ([`MIN_SEQ_WAITERS_PER_CLIENT`] each).
    waiting: Mutex<Waiters>,
}

/// Reads waiting on the replica: all of them, and each client address's.
#[derive(Default)]
struct Waiters {
    all: usize,
    by_client: HashMap<String, usize>,
}

/// A read counted among [`Region::waiting`] until it's dropped.
struct Waiting<'a> {
    waiters: &'a Mutex<Waiters>,
    client: String,
}

impl<'a> Waiting<'a> {
    /// Counted in, unless the node or the client (`None`: an address nobody knows, one client)
    /// already has as many waiting as it may. Counted before anyone is asked who the caller is, so
    /// one client can't hold every place.
    fn enter(waiters: &'a Mutex<Waiters>, client: Option<&str>) -> Option<Waiting<'a>> {
        let client = client.map(client_key).unwrap_or_default();
        let mut w = waiters.lock().unwrap_or_else(|e| e.into_inner());
        let theirs = w.by_client.get(&client).copied().unwrap_or(0);
        if w.all >= MIN_SEQ_WAITERS || theirs >= MIN_SEQ_WAITERS_PER_CLIENT {
            return None;
        }
        w.all += 1;
        w.by_client.insert(client.clone(), theirs + 1);
        Some(Waiting { waiters, client })
    }
}

/// Whose share a client address counts against: an IPv6 address's /56 (one host holds a whole /64,
/// and one customer is commonly given a /56 of them), any other address itself (an IPv4-mapped one
/// as its IPv4 address).
fn client_key(addr: &str) -> String {
    match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let s = v6.segments();
                format!("{:x}:{:x}:{:x}:{:x}::/56", s[0], s[1], s[2], s[3] & 0xff00)
            }
        },
        _ => addr.to_string(),
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut w = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        w.all -= 1;
        match w.by_client.get_mut(&self.client) {
            Some(n) if *n > 1 => *n -= 1,
            _ => {
                w.by_client.remove(&self.client);
            }
        }
    }
}

impl Region {
    pub fn new(name: impl Into<String>, home: Arc<dyn Home>, replica: Replica) -> Region {
        Region {
            name: name.into(),
            home,
            replica,
            clock: Arc::new(Instant::now),
            client: None,
            fresh: Mutex::new(Freshness::default()),
            spools: Vec::new(),
            applied: tokio::sync::watch::channel(0).0,
            reading: tokio::sync::Mutex::new(None),
            waiting: Mutex::new(Waiters::default()),
        }
    }

    /// This node's spool writers (its region has a spool).
    pub fn spools(mut self, writers: Vec<Arc<Writer>>) -> Region {
        self.spools = writers;
        self
    }

    /// Another clock than [`Instant::now`] (a test's).
    pub fn clock(mut self, clock: Clock) -> Region {
        self.clock = clock;
        self
    }

    /// How the caller's address is found (else the connection's peer).
    pub fn client(mut self, client: ClientOf) -> Region {
        self.client = Some(client);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn fresh(&self) -> std::sync::MutexGuard<'_, Freshness> {
        self.fresh.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One round: ask the home's beacon, then read the replica's.
    pub async fn poll(&self) {
        let asked = (self.clock)();
        let marks: Vec<Mark> = self.spools.iter().filter_map(|w| w.mark()).collect();
        match self.home.beacon(&marks).await {
            Ok(b) => {
                self.fresh().confirm(b.seq, asked);
                if let Some(merged) = b.merged {
                    for w in &self.spools {
                        let node = w.node();
                        let to = merged.iter().find(|m| m.product == w.product() && m.node == node).map_or(0, |m| m.batch);
                        w.merged(to);
                    }
                }
            }
            Err(e) => tracing::debug!(region = %self.name, error = %e, "the home's beacon didn't answer"),
        }
        if let Err(e) = self.read_replica().await {
            tracing::warn!(region = %self.name, error = %e, "reading the replica's beacon");
        }
    }

    /// The replica's own beacon `seq`, read now and kept.
    async fn read_replica(&self) -> Result<u64, String> {
        let replica = self.replica.clone();
        let seq = tokio::task::spawn_blocking(move || replica()).await.map_err(|e| e.to_string()).and_then(|r| r)?;
        self.fresh().replica(seq);
        self.applied.send_if_modified(|at| {
            let newer = seq > *at;
            if newer {
                *at = seq;
            }
            newer
        });
        Ok(seq)
    }

    /// Whether the replica reaches `seq` within [`MIN_SEQ_WAIT`]. Never for a `seq` past what the
    /// home could have given ([`MIN_SEQ_AHEAD`]), nor past [`MIN_SEQ_WAITERS`] reads waiting or
    /// [`MIN_SEQ_WAITERS_PER_CLIENT`] of `client`'s: those go home at once. One waiting read at a
    /// time reads the replica, every [`CATCH_UP_EVERY`]; the others watch what it reads.
    async fn catch_up(&self, seq: u64, client: Option<&str>) -> bool {
        if self.fresh().newest().is_none_or(|n| seq > n.saturating_add(MIN_SEQ_AHEAD)) {
            return false;
        }
        let Some(_waiting) = Waiting::enter(&self.waiting, client) else { return false };
        let deadline = tokio::time::Instant::now() + MIN_SEQ_WAIT;
        let mut applied = self.applied.subscribe();
        loop {
            if *applied.borrow_and_update() >= seq {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            match self.reading.try_lock() {
                Ok(mut last) => {
                    if let Some(at) = *last {
                        tokio::time::sleep_until((at + CATCH_UP_EVERY).min(deadline)).await;
                    }
                    *last = Some(tokio::time::Instant::now());
                    if let Err(e) = self.read_replica().await {
                        tracing::debug!(region = %self.name, error = %e, "reading the replica's beacon for a waiting read");
                    }
                }
                Err(_) => {
                    let _ = tokio::time::timeout_at((now + CATCH_UP_EVERY).min(deadline), applied.changed()).await;
                }
            }
        }
    }

    /// Poll every [`POLL_EVERY`] until the runtime stops. Warns when the node stops being fresh,
    /// and when it is again.
    pub fn spawn(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let region = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(POLL_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut was = None;
            loop {
                tick.tick().await;
                region.poll().await;
                let now = region.check().err();
                if now != was {
                    match now {
                        Some(r) => tracing::warn!(region = %region.name, code = r.code(), "not serving from the replica: {}", r.message()),
                        None => tracing::info!(region = %region.name, "serving from the replica"),
                    }
                    was = now;
                }
            }
        })
    }

    /// Whether this node serves from its replica now.
    pub fn check(&self) -> Result<Position, Refusal> {
        let now = (self.clock)();
        self.fresh().check(now)
    }

    /// Whether this node serves values from its replica now ([`Freshness::check_values`]), and
    /// the home merges its spool ([`MERGE_MAX_LAG`]).
    pub fn check_values(&self) -> Result<Position, Refusal> {
        let now = (self.clock)();
        let at = self.fresh().check_values(now)?;
        if self.spools.iter().any(|w| w.unmerged_for().is_some_and(|d| d > MERGE_MAX_LAG)) {
            return Err(Refusal::Unmerged);
        }
        Ok(at)
    }

    async fn forward(&self, req: Request<Bytes>, client: Option<String>) -> Response {
        // The request as it came: its method, URI, headers and body. Nothing this node attached
        // (its router's path parameters, its peer) goes along.
        let (mut parts, body) = req.into_parts();
        parts.extensions = Default::default();
        match self.home.forward(Request::from_parts(parts, body), client).await {
            Ok(r) => r,
            // Never the request's path or anything it carried: only why the hop failed.
            Err(e) => {
                tracing::warn!(region = %self.name, error = %e, "forwarding to the home region");
                refuse(StatusCode::SERVICE_UNAVAILABLE, "home_unreachable", "this region can't reach the home region: ask another region")
            }
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        refuse(StatusCode::SERVICE_UNAVAILABLE, self.code(), self.message())
    }
}

fn refuse(status: StatusCode, code: &str, message: &str) -> Response {
    let mut r = (status, axum::Json(serde_json::json!({ "error": message, "code": code }))).into_response();
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// `router` as a read region serves it: `served` says where each request is answered.
pub fn layer(router: Router, region: Arc<Region>, served: Classify) -> Router {
    router.layer(axum::middleware::from_fn_with_state((region, served), serve))
}

async fn serve(State((region, served)): State<(Arc<Region>, Classify)>, req: Request, next: Next) -> Response {
    let class = served(req.method(), req.uri().path());
    match class {
        Served::Always => return next.run(req).await,
        Served::NotFound => return refuse(StatusCode::NOT_FOUND, "not_found", "no such route here"),
        _ => {}
    }
    let client = match &region.client {
        Some(f) => f(&req),
        None => req.extensions().get::<ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_string()),
    };
    let (mut parts, body) = req.into_parts();
    let min = if class == Served::Home {
        None
    } else {
        match crate::min_seq(&parts.headers) {
            Ok(min) => min,
            Err(crate::BadMinSeq) => return crate::seq::bad_min_seq(),
        }
    };
    // A hop's headers are this node's to add: a client's own never reach the home, nor roll-cluster's.
    let theirs: Vec<_> = parts.headers.keys().filter(|k| k.as_str().starts_with(sign::PREFIX) || k.as_str().starts_with("x-roll-code-")).cloned().collect();
    for k in theirs {
        parts.headers.remove(k);
    }
    // Nothing about the caller is known yet: a read this node may answer holds a small body only.
    let max = if class == Served::Home { BODY_MAX } else { LOCAL_BODY_MAX };
    let Ok(body) = axum::body::to_bytes(body, max).await else {
        return refuse(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the request body is larger than a region takes for this route");
    };
    if class == Served::Home {
        return region.forward(Request::from_parts(parts, body), client).await;
    }
    let check = || if class == Served::Values { region.check_values() } else { region.check() };
    let mut at = match check() {
        Ok(at) => at,
        Err(refusal) => return refusal.into_response(),
    };
    // The caller has seen the home at `min` (a write's answer): never an answer older than that.
    // The replica gets a moment to reach it; else the home answers.
    if let Some(min) = min.filter(|m| *m > at.seq) {
        match region.catch_up(min, client.as_deref()).await.then(check) {
            Some(Ok(now)) if now.seq >= min => at = now,
            _ => return region.forward(Request::from_parts(parts, body), client).await,
        }
    }
    let mut answer = next.run(Request::from_parts(parts.clone(), Body::from(body.clone()))).await;
    // The replica couldn't answer without a write: the home can.
    if answer.headers().contains_key(READ_ONLY_HEADER) {
        return region.forward(Request::from_parts(parts, body), client).await;
    }
    let h = answer.headers_mut();
    h.insert(SEQ_HEADER, HeaderValue::from(at.seq));
    h.insert(STALE_HEADER, HeaderValue::from(at.stale.as_millis() as u64));
    if let Ok(v) = HeaderValue::from_str(&region.name) {
        h.insert(REGION_HEADER, v);
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `X-Roll-Min-Seq` waits before anyone has said who the caller is: one address holds at
    /// most its share of the node's waiting places, and its place is free again once it's done.
    #[test]
    fn one_client_never_holds_every_waiting_place() {
        let waiters = Mutex::new(Waiters::default());
        let theirs: Vec<_> = (0..MIN_SEQ_WAITERS_PER_CLIENT).map(|_| Waiting::enter(&waiters, Some("203.0.113.9")).expect("its share")).collect();
        assert!(Waiting::enter(&waiters, Some("203.0.113.9")).is_none(), "past its share it goes home at once");
        let other = Waiting::enter(&waiters, Some("198.51.100.4")).expect("another address still waits");
        drop(theirs);
        drop(other);
        assert!(Waiting::enter(&waiters, Some("203.0.113.9")).is_some());
        // An IPv6 customer has a whole /56: its addresses, in any of its /64s, share one share.
        let v6: Vec<_> = (0..MIN_SEQ_WAITERS_PER_CLIENT).map(|i| Waiting::enter(&waiters, Some(&format!("2001:db8:1:{:x}::{i:x}", i % 2 * 0xff))).expect("its share")).collect();
        assert!(Waiting::enter(&waiters, Some("2001:db8:1:3:ffff::1")).is_none(), "another /64 of the same /56");
        assert!(Waiting::enter(&waiters, Some("2001:db8:1:100::1")).is_some(), "another /56");
        drop(v6);
        let w = waiters.lock().unwrap();
        assert_eq!((w.all, w.by_client.len()), (0, 0), "all given back");
    }
}
