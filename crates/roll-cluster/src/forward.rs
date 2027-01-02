//! Forwarding requests to a key's owner, and accepting forwarded requests.

use crate::cluster::{Ask, Cluster, Guard, Node, Route, Said};
use crate::hop::answer;
use crate::keep::{Counted, Filled, Keep, Once, Passed, Place, Visitor, fill, read_off};
use crate::sign::{self, ACTING_HEADER, CLIENT_HEADER, Carried, DECIDED_HEADER, HEADERS, HOP_HEADER, INDEXING_HEADER, MARK_HEADER, MCP_HEADER, PIN_HEADER, UNAVAILABLE_HEADER, VerifyError};
use crate::{Door, Error, FromOutside, Own, Result, Whose};
use axum::body::{Body, HttpBody};
use axum::extract::{ConnectInfo, OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// Forwards a request may take at most; the next one answers [`unavailable`]: nodes disagree for a
/// moment about who the owner is, and nothing ran.
pub const MAX_HOPS: u8 = 3;

/// Set on requests that arrived signed from another node (by [`accept_forwarded`] or
/// [`require_signed`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forwarded {
    /// The node that sent it (verified).
    pub node: String,
    /// Forwards so far (1 after the first).
    pub hops: u8,
    /// The original client's address, as the first node saw it.
    pub client: Option<String>,
    /// The grant whose access decision the first node made ([`Decided`]).
    pub decided: Option<String>,
    /// The grant roll's own work acts for there ([`Acting`]): the gate acts for it here too.
    pub acting: Option<String>,
    /// Which of roll's own in-process callers made it there ([`Mark`]).
    pub mark: Option<String>,
    /// It came through roll's MCP server there (`roll_auth::mcp::hop_mark`): [`accept_forwarded`]
    /// and [`require_signed`] mark it so here too (`roll_auth::mcp::from_hop`).
    pub mcp: Option<String>,
    /// What the first node's gate checked of a service's own deploy ([`Pin`]).
    pub pin: Option<String>,
    /// Whose it is, as that node says.
    pub whose: Whose,
}

/// Set by the node that decided a request's access (roll-access's evaluator, for a grant): a
/// forward carries it signed, as [`Forwarded::decided`], so the owner doesn't ask a person again.
/// For a signed-in person's request that changes something it's `person:usr_…` (no grant's id
/// starts so): the node that took the request writes its audit row, and the owner writes none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decided(pub String);

/// Set by roll-access's evaluator on roll's own work for a grant (`roll_auth::ActAs`, which has no
/// token to forward): a forward carries it signed, as [`Forwarded::acting`], so the owner acts for
/// the same grant (and looks it up again, as it is now). A person roll acts for
/// (`roll_auth::ActAsPerson`: a press in chat) is carried the same way, as `person:usr_…`, set by
/// whoever makes the request; a grant's id never starts so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acting(pub String);

/// Set by roll's own code on a request it makes in process, naming which of its callers made it
/// (roll's MCP gateway calling roll apps: `apps_control::mcp_env::MARK`), when the owner must
/// know: a forward carries it signed, as [`Forwarded::mark`]. Only the product that set it reads
/// it on the owner, and decides there what it stands for. A client can't send one: an extension
/// isn't a header, and [`accept_forwarded`] refuses an unsigned `x-roll-code-mark`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark(pub String);

/// Set by roll-access's evaluator when it let a service's own deploy through on what it checked
/// (`roll_auth::OWN_DEPLOY_HEADER`, docs/mcp.md "A service's own deploy"): a forward carries it
/// signed, as [`Forwarded::pin`], and the owner's gate hands it to roll apps again. The owner
/// takes it only from a verified hop: a client's header never reaches roll apps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin(pub String);

/// What a forward carries past this node: the client's address, the access decision, the grant
/// roll acts for, roll's own caller's mark, whether it came through roll's MCP server and the
/// gate's pin of a service's own deploy.
#[derive(Clone, Debug, Default)]
struct Carry {
    client: Option<String>,
    decided: Option<String>,
    acting: Option<String>,
    mark: Option<String>,
    mcp: Option<String>,
    pin: Option<String>,
}

impl Carry {
    fn of(ext: &axum::http::Extensions) -> Carry {
        let hop = ext.get::<Forwarded>();
        let decided = ext.get::<Decided>().map(|d| d.0.clone()).or_else(|| hop.and_then(|f| f.decided.clone()));
        let acting = ext.get::<Acting>().map(|a| a.0.clone()).or_else(|| hop.and_then(|f| f.acting.clone()));
        let mark = ext.get::<Mark>().map(|m| m.0.clone()).or_else(|| hop.and_then(|f| f.mark.clone()));
        // Read from the request itself, whoever forwards it: a call through roll's MCP server
        // (a person's session's too) reaches the owner marked, on every product's forward.
        let mcp = roll_auth::mcp::hop_mark(ext).map(str::to_string).or_else(|| hop.and_then(|f| f.mcp.clone()));
        let pin = ext.get::<Pin>().map(|p| p.0.clone()).or_else(|| hop.and_then(|f| f.pin.clone()));
        Carry { client: client_in(ext), decided, acting, mark, mcp, pin }
    }

    fn signed(&self) -> Carried<'_> {
        Carried { client: self.client.as_deref(), decided: self.decided.as_deref(), acting: self.acting.as_deref(), mark: self.mark.as_deref(), mcp: self.mcp.as_deref(), pin: self.pin.as_deref() }
    }

    /// Put back on a request, so that [`Carry::of`] it is this again.
    fn onto(self, ext: &mut axum::http::Extensions) {
        if let Some(c) = self.client {
            ext.insert(ClientAddr(c));
        }
        if let Some(d) = self.decided {
            ext.insert(Decided(d));
        }
        if let Some(a) = self.acting {
            ext.insert(Acting(a));
        }
        if let Some(m) = self.mark {
            ext.insert(Mark(m));
        }
        if let Some(via) = self.mcp {
            roll_auth::mcp::from_hop(ext, &via);
        }
    }
}

/// What [`Cluster::forward`] carries past this node, read from `from` (the request this node took)
/// and put on `to` (a request built afresh to forward in its place, as a product does that
/// forwards from its handler): the client's address, the access decision, the grant roll acts for,
/// roll's own caller's mark and whether it came through roll's MCP server. Without it the owner
/// decides the request again as a plain one, and an MCP-only grant is refused there. Whose it is stays too ([`Whose`]).
pub fn carry(from: &axum::http::Extensions, to: &mut axum::http::Extensions) {
    Carry::of(from).onto(to);
    match Whose::of(from, "") {
        Whose::Passed | Whose::Door(_) => _ = to.insert(FromOutside),
        Whose::Own => _ = to.insert(Own),
        Whose::Unsaid | Whose::Before => {}
    }
    if let Some(door) = from.get::<Door>() {
        to.insert(*door);
    }
}

/// The client address to pass on when forwarding, if the application knows better than the TCP
/// peer (e.g. from a trusted load balancer's `X-Forwarded-For`). Insert it as a request
/// extension before [`Cluster::dispatch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientAddr(pub String);

/// The original client's address: from a verified forward, else [`ClientAddr`], else the TCP
/// peer (`ConnectInfo<SocketAddr>`).
pub fn client_addr(req: &Request) -> Option<String> {
    client_in(req.extensions())
}

/// The same by a request's extensions.
pub fn client_in(ext: &axum::http::Extensions) -> Option<String> {
    if let Some(f) = ext.get::<Forwarded>() {
        return f.client.clone();
    }
    if let Some(c) = ext.get::<ClientAddr>() {
        return Some(c.0.clone());
    }
    ext.get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_string())
}

/// Forwards the request has taken so far (0 if it came from a client).
pub fn hops(req: &Request) -> u8 {
    req.extensions().get::<Forwarded>().map_or(0, |f| f.hops)
}

/// Set by roll's own code on an answer that says a repo's index is still being built (roll code's
/// searches, a 503): rolld's access line says so and doesn't count it as an error. An extension,
/// so nothing a client or an app sends sets it. A forward carries it from the owner's
/// [`accept_forwarded`] to the node that forwarded, as a header neither lets out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indexing;

/// Requests that wait for the next owner of their key ([`Cluster::dispatch_waiting`]), by key.
#[derive(Default)]
pub(crate) struct Waits(parking_lot::Mutex<(usize, std::collections::HashMap<String, usize>)>);

impl Waits {
    /// A place among them, unless as many wait as may, on this node or for this key.
    fn enter<'a>(&'a self, key: &str, cfg: &crate::ClusterConfig) -> Option<Waiting<'a>> {
        let mut w = self.0.lock();
        let (all, keys) = &mut *w;
        let its = keys.get(key).copied().unwrap_or(0);
        if *all >= cfg.waits || its >= cfg.waits_for_one {
            return None;
        }
        *all += 1;
        keys.insert(key.to_string(), its + 1);
        Some(Waiting(self, key.to_string()))
    }
}

struct Waiting<'a>(&'a Waits, String);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut w = self.0.0.lock();
        let (all, keys) = &mut *w;
        *all -= 1;
        if let Some(n) = keys.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                keys.remove(&self.1);
            }
        }
        if keys.is_empty() {
            *keys = Default::default();
        }
    }
}

/// Request bodies up to this size are kept so a request can be routed again.
const RETRY_BODY: usize = 4 << 20;

/// How long to wait before routing again, if `resp` says nothing ran ([`unavailable`]).
fn unavailable_for(resp: &Response) -> Option<Duration> {
    if resp.status() != StatusCode::SERVICE_UNAVAILABLE {
        return None;
    }
    let ms = resp.headers().get(UNAVAILABLE_HEADER)?.to_str().ok()?.parse::<u64>().ok()?;
    Some(Duration::from_millis(ms))
}

/// The answer for a key this node can't serve right now: 503 with `Retry-After` (whole
/// seconds) and `x-roll-code-unavailable` (milliseconds), which tells a forwarding node to
/// route again rather than pass the 503 on.
pub fn unavailable(retry_after: Duration) -> Response {
    let ms = retry_after.as_millis().max(1) as u64;
    let secs = ms.div_ceil(1000);
    let mut r = (StatusCode::SERVICE_UNAVAILABLE, "what this is for is moving between nodes; retry shortly\n").into_response();
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    r.headers_mut().insert(UNAVAILABLE_HEADER, HeaderValue::from(ms));
    r
}

/// `resp` is what a handler answered: whatever it says, the request ran, and isn't sent again. (Another
/// node's [`unavailable`] can be in it, if the handler asked that node for something.) Whoever runs
/// requests with [`Cluster::dispatch_waiting_with`] puts this around its handlers' answers, and not
/// around an [`unavailable`] of its own, with which it says that nothing ran yet.
pub fn ran(mut resp: Response) -> Response {
    resp.headers_mut().remove(UNAVAILABLE_HEADER);
    resp
}

/// Set on the `502` a node answers when a request it forwarded failed after it was sent (the
/// owner died or the connection broke mid-way): whether it ran is unknown. Products turn it into
/// their own protocol's "internal error, retry" answer.
pub const FORWARD_FAILED: &str = "x-roll-forward-failed";

fn plain(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, msg.into()).into_response()
}

fn path_and_query(uri: &axum::http::Uri, ext: &axum::http::Extensions) -> String {
    let uri = ext.get::<OriginalUri>().map_or(uri, |o| &o.0);
    uri.path_and_query().map_or("/", |p| p.as_str()).to_string()
}

/// The answer to a request for a host where somebody's own pages are (a preview, a sandbox), if its path is under `/internal`, which is roll's.
pub fn kept_for_nodes(req: &Request) -> Option<Response> {
    let path = path_and_query(req.uri(), req.extensions());
    let path = path.split('?').next().unwrap_or_default();
    (path == "/internal" || path.starts_with("/internal/")).then(|| plain(StatusCode::NOT_FOUND, "paths that begin with /internal/ can't be opened at this address\n"))
}

/// Where a request with this path and query goes on at `node` (its URL), and the path and query as they're sent. `None`: written as a
/// URL they'd be another address than the one that was asked for. (A parser may write a character another way, `'` as `%27`; the
/// address stays the same.)
fn onward(node: &str, path_and_query: &str) -> Option<(reqwest::Url, String)> {
    let node = node.trim_end_matches('/');
    let url = reqwest::Url::parse(&format!("{node}{path_and_query}")).ok()?;
    let sent = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let base = reqwest::Url::parse(node).ok()?;
    let sent_here = match base.path() {
        "/" => sent.as_str(),
        under => sent.strip_prefix(under)?,
    };
    let same = |a: &str, b: &str| unescaped(a) == unescaped(b) && a.matches('/').count() == b.matches('/').count();
    let (asked, is) = (path_and_query.split_once('?'), sent_here.split_once('?'));
    let whole = path_and_query.starts_with('/')
        && url.origin() == base.origin()
        && url.fragment().is_none()
        && match (asked, is) {
            (Some((path, query)), Some((p, q))) => same(path, p) && same(query, q),
            (None, None) => same(path_and_query, sent_here),
            _ => false,
        };
    whole.then_some((url, sent))
}

/// The bytes that `s` stands for, `%2F` and the like undone.
fn unescaped(s: &str) -> Vec<u8> {
    let (b, mut out, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    while i < b.len() {
        let hex = |at: usize| b.get(at).and_then(|c| char::from(*c).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(a), Some(c)) => {
                out.push((a * 16 + c) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

fn no_way_on() -> Response {
    plain(StatusCode::BAD_REQUEST, "the address can't be passed on as it is: it holds `.` or `..` parts, or characters that an address can't have\n")
}

const HOP_BY_HOP: [&str; 10] =
    ["connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade", "expect"];

/// Headers to pass on: everything but hop-by-hop headers (and those `Connection` names), and,
/// on requests, our own headers (re-added, signed).
fn copy_headers(src: &HeaderMap, dst: &mut HeaderMap, request: bool, drop_length: bool) {
    let listed: Vec<HeaderName> = src
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .filter_map(|t| HeaderName::from_bytes(t.trim().as_bytes()).ok())
        .collect();
    for (name, value) in src {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || listed.contains(name) || (request && HEADERS.contains(&n)) || (drop_length && name == header::CONTENT_LENGTH) {
            continue;
        }
        dst.append(name.clone(), value.clone());
    }
}

enum Body2 {
    /// Not read yet.
    Fresh(Body),
    /// Read into memory: can be sent again.
    Buffered(Bytes, Option<Place>),
    /// Streamed to a node: gone.
    Spent,
}

enum Failed {
    /// Never reached the node: safe to send again.
    Connect(String),
    /// The node answered Unavailable (and did nothing).
    Unavailable(Duration, Box<Response>),
}

impl Cluster {
    /// Send `req` to `to` and stream its answer back (see the crate docs, "Forwarding").
    /// `hops`: forwards the request has taken so far ([`hops`]). Retries once on a connection
    /// error or an Unavailable answer if the body was small enough to buffer.
    pub async fn forward(&self, to: &Node, req: Request, hops: u8) -> Response {
        if hops >= MAX_HOPS {
            return disagree();
        }
        let carry = Carry::of(req.extensions());
        let (parts, body) = req.into_parts();
        let pq = path_and_query(&parts.uri, &parts.extensions);
        if onward(&to.url, &pq).is_none() {
            return no_way_on();
        }
        if is_upgrade(&parts.headers) {
            for attempt in 0..2 {
                match self.send_upgrade(to, &parts, &pq, hops, &carry).await {
                    Ok(r) => return r,
                    Err(Failed::Connect(e)) if attempt == 0 => tracing::debug!(to = %to.id, error = %e, "forward failed to connect; retrying"),
                    Err(Failed::Connect(e)) => return node_unreachable(to, &e),
                    Err(Failed::Unavailable(d, _)) if attempt == 0 => tokio::time::sleep(d.min(self.inner.cfg.max_retry_wait)).await,
                    Err(Failed::Unavailable(_, r)) => return *r,
                }
            }
            return unavailable(self.inner.cfg.sweep_every);
        }
        let (counted, visitor) = (parts.extensions.get::<Counted>().is_some(), parts.extensions.get::<Visitor>().is_some());
        let mut body = Body2::Fresh(body);
        for attempt in 0..2 {
            let (rb, replayable) = match self.body_for_send(&mut body, counted, visitor).await {
                Ok(b) => b,
                Err(r) => return *r,
            };
            let wait = match self.send(to, &parts, &pq, rb, replayable, hops, &carry).await {
                Ok(r) => return r,
                Err(Failed::Connect(e)) if attempt == 0 && replayable => {
                    tracing::debug!(to = %to.id, error = %e, "forward failed to connect; retrying");
                    Duration::from_millis(50)
                }
                Err(Failed::Connect(e)) => return node_unreachable(to, &e),
                Err(Failed::Unavailable(d, _)) if attempt == 0 && replayable => d,
                Err(Failed::Unavailable(_, r)) => return *r,
            };
            tokio::time::sleep(wait.min(self.inner.cfg.max_retry_wait)).await;
        }
        unavailable(self.inner.cfg.sweep_every)
    }

    /// Run a request for `key` where it belongs: here (calling `local` with a [`Guard`]) if
    /// this node owns the key, else forwarded to the owner (or to the node that should take
    /// it), else 503 [`unavailable`]. On a connection error or an Unavailable answer (local or
    /// remote) it routes again once, after a short wait, if the body is replayable. `local` is
    /// called at most once.
    pub async fn dispatch<F, Fut>(&self, key: &str, req: Request, local: F) -> Response
    where
        F: FnOnce(Request, Guard) -> Fut,
        Fut: Future<Output = Response>,
    {
        let hops = hops(&req);
        let carry = Carry::of(req.extensions());
        // Who sent it here, if a node did: sending it straight back means one of us has a stale
        // idea of the owner (a handoff in progress).
        let from = req.extensions().get::<Forwarded>().map(|f| f.node.clone());
        let (parts, body) = req.into_parts();
        let pq = path_and_query(&parts.uri, &parts.extensions);
        let (counted, visitor) = (parts.extensions.get::<Counted>().is_some(), parts.extensions.get::<Visitor>().is_some());
        // (Who expects to be told to go on sends nothing until it's asked for.)
        let waits = parts.headers.contains_key(header::EXPECT);
        let mut body = Body2::Fresh(body);
        let mut parts = Some(parts);
        let mut local = Some(local);
        let resp = async {
            for attempt in 0..2 {
                let last = attempt == 1;
                let mut route = match self.route_async(key).await {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::warn!(key, error = %e, "routing failed");
                        return unavailable(Duration::from_secs(1));
                    }
                };
                // Back to the node that sent it: what this node remembered is stale. Ask the backend
                // instead (the lease free mid-handoff is taken by its preferred node, maybe this one).
                // If that names the sender too, one of the two will know better in a moment: the first
                // node is told to ask again, which it does afresh. Never passed round.
                if let (Route::Forward(n), Some(f)) = (&route, &from)
                    && n.id == *f
                {
                    self.forget_now(key);
                    let (inner, k) = (self.inner.clone(), key.to_string());
                    route = match tokio::task::spawn_blocking(move || inner.route(&k)).await {
                        Ok(Ok(r)) => r,
                        _ => return unavailable(Duration::from_secs(1)),
                    };
                    if matches!(&route, Route::Forward(n) if n.id == *f) {
                        return disagree();
                    }
                }
                let wait = match route {
                    Route::Local(guard) => {
                        let b = match std::mem::replace(&mut body, Body2::Spent) {
                            Body2::Fresh(b) => b,
                            Body2::Buffered(b, _) => Body::from(b),
                            Body2::Spent => return unavailable(self.inner.cfg.sweep_every),
                        };
                        let (Some(mut p), Some(f)) = (parts.take(), local.take()) else { return unavailable(self.inner.cfg.sweep_every) };
                        guard.of_request(p.method.clone(), p.extensions.get().cloned());
                        // (What this node asks on its behalf from here on has bodies of its own.)
                        p.extensions.remove::<Counted>();
                        return f(Request::from_parts(p, b), guard).await;
                    }
                    Route::Unavailable { retry_after } => {
                        if last || matches!(body, Body2::Spent) {
                            return unavailable(retry_after);
                        }
                        retry_after
                    }
                    Route::Forward(node) => {
                        if hops >= MAX_HOPS {
                            return disagree();
                        }
                        let p = parts.as_ref().expect("parts are taken only on return");
                        // (Before any of its body is read.)
                        if onward(&node.url, &pq).is_none() {
                            return no_way_on();
                        }
                        if is_upgrade(&p.headers) {
                            // An upgrade (a WebSocket) carries no body: nothing to buffer or spend.
                            match self.send_upgrade(&node, p, &pq, hops, &carry).await {
                                Ok(r) => return r,
                                Err(Failed::Connect(e)) => {
                                    self.forget(key);
                                    if last {
                                        return node_unreachable(&node, &e);
                                    }
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                    continue;
                                }
                                Err(Failed::Unavailable(d, r)) => {
                                    self.forget(key);
                                    if last {
                                        return *r;
                                    }
                                    tokio::time::sleep(d.min(self.inner.cfg.max_retry_wait)).await;
                                    continue;
                                }
                            }
                        }
                        let (rb, replayable) = match self.body_for_send(&mut body, counted, visitor).await {
                            Ok(b) => b,
                            Err(r) => return *r,
                        };
                        let p = parts.as_ref().expect("parts are taken only on return");
                        match self.send(&node, p, &pq, rb, replayable, hops, &carry).await {
                            Ok(r) => return r,
                            Err(Failed::Connect(e)) => {
                                self.forget(key);
                                if last || !replayable {
                                    return node_unreachable(&node, &e);
                                }
                                Duration::from_millis(50)
                            }
                            Err(Failed::Unavailable(d, r)) => {
                                self.forget(key);
                                if last || !replayable {
                                    return *r;
                                }
                                d
                            }
                        }
                    }
                };
                tokio::time::sleep(wait.min(self.inner.cfg.max_retry_wait)).await;
            }
            unavailable(self.inner.cfg.sweep_every)
        }
        .await;
        if let Body2::Fresh(unread) = body
            && !waits
        {
            read_off(unread);
        }
        resp
    }

    /// How long a request waits for a tenant that's moving: a lease (its holder died), or a handoff
    /// that waits for what's under way there, two sweeps and a margin.
    pub fn ride_out(&self) -> Duration {
        let c = self.config();
        c.lease_ttl.max(c.handoff_timeout) + c.sweep_every * 2 + Duration::from_secs(1)
    }

    /// [`Cluster::dispatch`], riding out moves ([`Cluster::ride_out`]) when the request's body is
    /// small enough to send again. Only the nodes' own [`unavailable`] is waited out: any other
    /// answer, a 508 too, is `local`'s, and whatever it answers ran once.
    pub async fn dispatch_waiting<F, Fut>(&self, key: &str, req: Request, local: F) -> Response
    where
        F: FnOnce(Request) -> Fut + Clone,
        Fut: Future<Output = Response>,
    {
        let held = |req, guard: Guard| async move {
            let resp = local(req).await;
            drop(guard);
            resp
        };
        self.dispatch_waiting_with(key, req, held).await
    }

    /// The same for a `local` that decides itself how long it needs the key ([`Guard::let_go`]).
    pub async fn dispatch_waiting_with<F, Fut>(&self, key: &str, req: Request, local: F) -> Response
    where
        F: FnOnce(Request, Guard) -> Fut + Clone,
        Fut: Future<Output = Response>,
    {
        if let Some(from) = req.extensions().get::<Forwarded>().map(|f| f.node.clone()) {
            // Never back to where it came from: the two nodes disagree for a moment.
            if let Ok(Route::Forward(n)) = self.route_async(key).await
                && n.id == from
            {
                self.forget_now(key);
                read_off(req.into_body());
                return unavailable(Duration::from_millis(50));
            }
        }
        let small = req.body().size_hint().exact().is_some_and(|n| n <= RETRY_BODY as u64);
        if hops(&req) > 0 || !small {
            return Box::pin(self.dispatch(key, req, local)).await;
        }
        let (parts, body) = req.into_parts();
        let kept = match self.keep_of(body, RETRY_BODY, parts.extensions.get::<Visitor>().is_some()).await {
            Ok(Keep::Whole(kept)) => kept,
            Ok(Keep::Once(body)) => return Box::pin(self.dispatch(key, Request::from_parts(parts, body), local)).await,
            Err(e) => return plain(StatusCode::BAD_REQUEST, format!("reading the request body: {e}")),
        };
        let deadline = tokio::time::Instant::now() + self.ride_out();
        let mut waits = None;
        loop {
            // Boxed: what runs here is a deep future already, and a debug build's stack is small.
            let resp = Box::pin(self.dispatch(key, kept.request(&parts), local.clone())).await;
            let Some(wait) = unavailable_for(&resp) else { return resp };
            if tokio::time::Instant::now() + wait >= deadline {
                return resp;
            }
            // (As many as may wait do already: whoever comes now is told at once to come back.)
            if waits.is_none() {
                waits = self.inner.waits.enter(key, self.config());
                if waits.is_none() {
                    return resp;
                }
            }
            tokio::time::sleep(wait.min(self.config().max_retry_wait).max(Duration::from_millis(20))).await;
        }
    }

    /// [`Cluster::route`] without blocking the async runtime: answered from memory when it can,
    /// else on the blocking pool, once for all who ask for `key` meanwhile.
    pub async fn route_async(&self, key: &str) -> Result<Route> {
        loop {
            if let Some(r) = self.inner.route_fast(key) {
                return Ok(r);
            }
            let mut said = match self.inner.ask(key) {
                Ask::Nowhere { retry_after } => return Ok(Route::Unavailable { retry_after }),
                Ask::Others(said) => said,
                // (It goes on also if whoever asks leaves: the others wait for it.)
                Ask::Backend(tell) => {
                    let (inner, key) = (self.inner.clone(), key.to_string());
                    return tokio::task::spawn_blocking(move || inner.route_for_all(&key, tell)).await.map_err(|e| Error::Internal(format!("routing task: {e}")))?;
                }
            };
            let said = said.wait_for(Option::is_some).await.map(|s| s.clone());
            match said {
                Ok(Some(Said::At(node))) => return Ok(Route::Forward(node)),
                Ok(Some(Said::Nowhere { retry_after })) => return Ok(Route::Unavailable { retry_after }),
                Ok(Some(Said::Failed(e))) => return Err(Error::Internal(e)),
                Ok(Some(Said::Here) | None) | Err(_) => {}
            }
        }
    }

    /// The body to send this attempt, and whether it can be sent again.
    /// `counted`: who sends the request keeps its body, and has room for it ([`Counted`]).
    async fn body_for_send(&self, body: &mut Body2, counted: bool, visitor: bool) -> std::result::Result<(reqwest::Body, bool), Box<Response>> {
        // Streamed, and not again.
        let once = |b: Body| (reqwest::Body::wrap_stream(Passed::on(b).into_data_stream()), false);
        match std::mem::replace(body, Body2::Spent) {
            Body2::Buffered(b, place) => {
                *body = Body2::Buffered(b.clone(), place);
                Ok((reqwest::Body::from(b), true))
            }
            Body2::Fresh(b) => match b.size_hint().exact().filter(|n| *n <= self.inner.cfg.forward_buffer as u64).and_then(|n| {
                let place = if counted { None } else { Some(self.inner.room.take(n as usize, visitor)?) };
                Some((place, n as usize))
            }) {
                Some((place, n)) => match fill(b, n).await {
                    Ok(Filled::Whole(b)) => {
                        *body = Body2::Buffered(b.clone(), place);
                        Ok((reqwest::Body::from(b), true))
                    }
                    Ok(Filled::Partly(b)) => Ok(once(b)),
                    Err(e) => Err(Box::new(plain(StatusCode::BAD_REQUEST, format!("reading the request body failed: {e}\n")))),
                },
                // Big, of unknown size, or without room.
                None => Ok(once(b)),
            },
            Body2::Spent => Err(Box::new(unavailable(self.inner.cfg.sweep_every))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send(
        &self,
        to: &Node,
        parts: &Parts,
        pq: &str,
        body: reqwest::Body,
        buffered: bool,
        hops: u8,
        carry: &Carry,
    ) -> std::result::Result<Response, Failed> {
        // (Signed is what goes on the wire.)
        let Some((url, sent_pq)) = onward(&to.url, pq) else { return Ok(no_way_on()) };
        let mut headers = HeaderMap::new();
        copy_headers(&parts.headers, &mut headers, true, buffered);
        if !headers.contains_key(header::HOST)
            && let Some(a) = parts.uri.authority().and_then(|a| HeaderValue::from_str(a.as_str()).ok())
        {
            headers.insert(header::HOST, a);
        }
        let me = &self.inner.cfg;
        headers.extend(sign::sign(&me.secret, &me.node_id, &parts.method, &sent_pq, Some(hops + 1), &whose(parts, pq), carry.signed()));
        let req = self.inner.http.request(parts.method.clone(), url).headers(headers).body(body);
        // (A node that dies without a word would never answer.)
        let answered = tokio::select! {
            biased;
            r = req.send() => r,
            () = self.inner.gone(&to.url) => {
                let why = "it is gone, and hadn't answered";
                return if buffered && idempotent(parts) { Err(Failed::Connect(why.into())) } else { Ok(forward_failed(to, why)) };
            }
        };
        match answered {
            Ok(resp) => {
                let unavailable_ms = (resp.status() == StatusCode::SERVICE_UNAVAILABLE)
                    .then(|| resp.headers().get(UNAVAILABLE_HEADER))
                    .flatten()
                    .map(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(1000));
                let r = into_response(resp, self.inner.gone(&to.url));
                match unavailable_ms {
                    Some(ms) => Err(Failed::Unavailable(Duration::from_millis(ms), Box::new(r))),
                    None => Ok(r),
                }
            }
            Err(e) if e.is_connect() => Err(Failed::Connect(e.to_string())),
            // Never written: the pooled connection closed before the request went out, so
            // nothing ran and any request may go again.
            Err(e) if buffered && never_sent(&e) => {
                tracing::info!(to = %to.id, error = %chain(&e), "a forwarded request wasn't sent (its connection closed); sending it again");
                Err(Failed::Connect(chain(&e)))
            }
            // A pooled connection the other side closed as we reused it (or one that broke
            // before an answer came): an idempotent request whose body we kept can go again.
            Err(e) if buffered && idempotent(parts) => {
                tracing::info!(to = %to.id, error = %chain(&e), "forwarded request failed before an answer; it will be sent again");
                Err(Failed::Connect(chain(&e)))
            }
            Err(e) => {
                Ok(forward_failed(to, &chain(&e)))
            }
        }
    }

    /// Forward an HTTP/1.1 upgrade (a WebSocket): the request goes to `to` over a connection of
    /// its own; if it switches protocols, the client gets the 101 and, once both sides have
    /// upgraded, bytes are copied both ways until either side closes. Any other answer comes back
    /// as it is.
    async fn send_upgrade(&self, to: &Node, parts: &Parts, pq: &str, hops: u8, carry: &Carry) -> std::result::Result<Response, Failed> {
        // (Signed is what goes on the wire.)
        let Some((url, sent_pq)) = onward(&to.url, pq) else { return Ok(no_way_on()) };
        let (Some(host), Some(port)) = (url.host_str().map(str::to_string), url.port_or_known_default()) else {
            return Ok(plain(StatusCode::BAD_GATEWAY, format!("bad node url {}\n", to.url)));
        };
        if url.scheme() != "http" {
            return Ok(plain(StatusCode::BAD_GATEWAY, format!("upgrades are forwarded over http only, not to {}\n", to.url)));
        }
        let connect = tokio::time::timeout(self.inner.cfg.connect_timeout, tokio::net::TcpStream::connect((host.as_str(), port)));
        let stream = match connect.await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(Failed::Connect(e.to_string())),
            Err(_) => return Err(Failed::Connect("timed out connecting".into())),
        };
        let _ = stream.set_nodelay(true);
        let (mut sender, conn) = match hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await {
            Ok(c) => c,
            Err(e) => return Err(Failed::Connect(e.to_string())),
        };
        tokio::spawn(async move {
            if let Err(e) = conn.with_upgrades().await {
                tracing::debug!(error = %e, "forwarded upgrade connection");
            }
        });
        let mut headers = HeaderMap::new();
        copy_headers(&parts.headers, &mut headers, true, false);
        // The hop-by-hop headers an upgrade needs on the next hop too.
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        if let Some(u) = parts.headers.get(header::UPGRADE) {
            headers.insert(header::UPGRADE, u.clone());
        }
        if !headers.contains_key(header::HOST)
            && let Some(a) = parts.uri.authority().and_then(|a| HeaderValue::from_str(a.as_str()).ok())
        {
            headers.insert(header::HOST, a);
        }
        let me = &self.inner.cfg;
        headers.extend(sign::sign(&me.secret, &me.node_id, &parts.method, &sent_pq, Some(hops + 1), &whose(parts, pq), carry.signed()));
        let mut req = axum::http::Request::builder().method(parts.method.clone()).uri(sent_pq.as_str());
        if let Some(h) = req.headers_mut() {
            *h = headers;
        }
        let Ok(req) = req.body(http_body_util::Empty::<Bytes>::new()) else {
            return Ok(plain(StatusCode::BAD_REQUEST, "bad upgrade request\n"));
        };
        let answered = tokio::select! {
            biased;
            r = sender.send_request(req) => r.map_err(|e| e.to_string()),
            () = self.inner.gone(&to.url) => Err("it is gone, and hadn't answered".to_string()),
        };
        let mut resp = match answered {
            Ok(r) => r,
            Err(e) if idempotent(parts) => return Err(Failed::Connect(e)),
            // It may have run: also what asks for an upgrade isn't sent again then.
            Err(e) => return Ok(forward_failed(to, &e)),
        };
        if resp.status() == StatusCode::SERVICE_UNAVAILABLE
            && let Some(ms) = resp.headers().get(UNAVAILABLE_HEADER).map(|v| v.to_str().ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(1000))
        {
            let mut out = Response::new(Body::empty());
            *out.status_mut() = resp.status();
            copy_headers(resp.headers(), out.headers_mut(), false, false);
            return Err(Failed::Unavailable(Duration::from_millis(ms), Box::new(out)));
        }
        if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
            let mut out = Response::new(Body::empty());
            *out.status_mut() = resp.status();
            copy_headers(resp.headers(), out.headers_mut(), false, false);
            *out.body_mut() = answer(Body::new(resp.into_body()), self.inner.gone(&to.url));
            return Ok(out);
        }
        let Some(client_side) = parts.extensions.get::<hyper::upgrade::OnUpgrade>().cloned() else {
            // The server in front didn't offer the upgrade (not served with upgrades enabled).
            return Ok(plain(StatusCode::BAD_GATEWAY, "this server can't switch protocols\n"));
        };
        let node_side = hyper::upgrade::on(&mut resp);
        let mut out = Response::new(Body::empty());
        *out.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        copy_headers(resp.headers(), out.headers_mut(), false, false);
        out.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        if let Some(u) = resp.headers().get(header::UPGRADE) {
            out.headers_mut().insert(header::UPGRADE, u.clone());
        }
        let (to_id, to_url, inner) = (to.id.clone(), to.url.clone(), self.inner.clone());
        tokio::spawn(async move {
            match tokio::join!(client_side, node_side) {
                (Ok(c), Ok(n)) => {
                    let (mut c, mut n) = (hyper_util::rt::TokioIo::new(c), inner.attach(&to_url, hyper_util::rt::TokioIo::new(n)));
                    // (The cluster is left when nobody has it any more, not when the last of these ends.)
                    drop(inner);
                    if let Err(e) = roll_net::both_ways::both_ways(&mut c, &mut n).await {
                        tracing::debug!(to = %to_id, error = %e, "forwarded upgrade ended");
                    }
                }
                (c, n) => tracing::debug!(to = %to_id, client = ?c.err(), node = ?n.err(), "a forwarded upgrade didn't complete"),
            }
        });
        Ok(out)
    }

    /// The internal router: `GET /internal/code/ping` (signed) answers this node's id. Merge it
    /// into the API router.
    pub fn router(self: &Arc<Self>) -> axum::Router {
        axum::Router::new()
            .route("/internal/code/ping", axum::routing::get(ping))
            .route_layer(axum::middleware::from_fn_with_state(self.clone(), require_signed))
            .with_state(self.clone())
    }

    /// Ask `node` for its id over the signed ping route.
    pub async fn ping(&self, node: &Node) -> Result<String> {
        let pq = "/internal/code/ping";
        let resp = self
            .inner
            .http
            .get(format!("{}{pq}", node.url.trim_end_matches('/')))
            .headers(self.sign(&Method::GET, pq))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| Error::Internal(format!("ping {}: {e}", node.id)))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| Error::Internal(format!("ping {}: {e}", node.id)))?;
        if !status.is_success() {
            return Err(Error::Internal(format!("ping {}: {status}: {text}", node.id)));
        }
        Ok(text)
    }
}

async fn ping(State(c): State<Arc<Cluster>>) -> String {
    c.node_id().to_string()
}

/// An error and its sources, `: `-separated (reqwest's own text leaves out the cause).
fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cur = c.source();
    }
    out
}

/// Whether hyper gave up on a request before writing it (its pooled connection had closed).
fn never_sent(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(c) = cur {
        if c.downcast_ref::<hyper::Error>().is_some_and(hyper::Error::is_canceled) {
            return true;
        }
        cur = c.source();
    }
    false
}

/// Requests that may be sent twice: their methods don't change anything (RFC 9110 safe methods; PUT and
/// DELETE are idempotent in principle but answer differently the second time), and nobody said that this one may ([`Once`]).
fn idempotent(p: &Parts) -> bool {
    matches!(p.method, Method::GET | Method::HEAD | Method::OPTIONS) && p.extensions.get::<Once>().is_none()
}

/// An HTTP/1.1 upgrade request: `Connection: upgrade` and an `Upgrade` protocol.
pub fn is_upgrade(h: &HeaderMap) -> bool {
    h.contains_key(header::UPGRADE)
        && h.get_all(header::CONNECTION).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
}

/// The request may have run or not, and nobody sends it again.
fn forward_failed(to: &Node, why: &str) -> Response {
    tracing::warn!(to = %to.id, error = why, "forwarded request failed");
    let mut r = plain(StatusCode::BAD_GATEWAY, format!("forwarding to node {} failed: {why}\n", to.id));
    r.headers_mut().insert(FORWARD_FAILED, HeaderValue::from_static("1"));
    r
}

/// `gone` returns when the node that answers is.
fn into_response(resp: reqwest::Response, gone: impl Future<Output = ()> + Send + 'static) -> Response {
    let mut out = Response::new(Body::empty());
    *out.status_mut() = resp.status();
    copy_headers(resp.headers(), out.headers_mut(), false, false);
    if out.headers_mut().remove(INDEXING_HEADER).is_some() {
        out.extensions_mut().insert(Indexing);
    }
    *out.body_mut() = answer(Body::from_stream(resp.bytes_stream()), gone);
    out
}

/// Nodes have different ideas of who the owner is, as while a key moves.
fn disagree() -> Response {
    unavailable(Duration::from_millis(50))
}

fn node_unreachable(to: &Node, e: &str) -> Response {
    tracing::warn!(to = %to.id, error = %e, "node unreachable");
    unavailable(Duration::from_secs(1))
}

/// Whose the request is that goes on with this path and query.
fn whose(parts: &Parts, pq: &str) -> Whose {
    Whose::of(&parts.extensions, pq.split('?').next().unwrap_or_default())
}

fn unauthorized(e: VerifyError) -> Response {
    plain(StatusCode::UNAUTHORIZED, format!("bad internal request signature: {e}\n"))
}

fn verify_request(cluster: &Cluster, req: &Request) -> std::result::Result<Forwarded, VerifyError> {
    let pq = path_and_query(req.uri(), req.extensions());
    let (node, whose) = sign::verify(&cluster.inner.cfg.secret, req.headers(), req.method(), &pq)?;
    let get = |h: &str| req.headers().get(h).and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty());
    let hops = get(HOP_HEADER).map_or(Ok(0), |h| h.parse::<u8>()).map_err(|_| VerifyError::Malformed(HOP_HEADER))?;
    Ok(Forwarded {
        node,
        hops,
        client: get(CLIENT_HEADER).map(str::to_string),
        decided: get(DECIDED_HEADER).map(str::to_string),
        acting: get(ACTING_HEADER).map(str::to_string),
        mark: get(MARK_HEADER).map(str::to_string),
        mcp: get(MCP_HEADER).map(str::to_string),
        pin: get(PIN_HEADER).map(str::to_string),
        whose,
    })
}

/// Whether the verified request gets in where it's to go. What doesn't is answered as if nothing was there.
fn lets_in(cluster: &Cluster, req: &Request, f: &Forwarded) -> bool {
    let pq = path_and_query(req.uri(), req.extensions());
    let matched = req.extensions().get::<axum::extract::MatchedPath>();
    cluster.lets_in(f, pq.split('?').next().unwrap_or_default(), matched.map(|m| m.as_str()))
}

/// Middleware for the API router (`axum::middleware::from_fn_with_state(cluster,
/// accept_forwarded)`): a request carrying any `x-roll-code-*` header must be signed by a node
/// of this cluster, else 401; a verified one gets a [`Forwarded`] extension (node, hop count,
/// client address) and loses those headers (read the extension, never the headers). Requests
/// without them came from outside ([`FromOutside`]) and pass through. One that is a client's gets a 404 under `/internal`, but for
/// its door ([`Whose`]).
///
/// A hop that came through roll's MCP server on the node that sent it ([`Forwarded::mcp`]) is
/// marked so here before anything below decides (`roll_auth::mcp::from_hop`), a person's session
/// included. A client can't send the mark: an unsigned `x-roll-code-mcp` is a 401 here, and a
/// forward never copies a client's.
///
/// A product may have this layer of its own inside rolld's: what the outer one has verified passes here as it is.
pub async fn accept_forwarded(State(cluster): State<Arc<Cluster>>, mut req: Request, next: Next) -> Response {
    if req.extensions().get::<Forwarded>().is_some() {
        return next.run(req).await;
    }
    if !HEADERS.iter().any(|h| req.headers().contains_key(*h)) {
        req.extensions_mut().insert(FromOutside);
        return next.run(req).await;
    }
    match verify_request(&cluster, &req) {
        Ok(f) if !lets_in(&cluster, &req, &f) => StatusCode::NOT_FOUND.into_response(),
        Ok(f) => {
            accept(&mut req, f);
            let mut resp = next.run(req).await;
            resp.headers_mut().remove(INDEXING_HEADER);
            if resp.extensions().get::<Indexing>().is_some() {
                resp.headers_mut().insert(INDEXING_HEADER, HeaderValue::from_static("1"));
            }
            resp
        }
        Err(e) => unauthorized(e),
    }
}

/// Middleware for internal routes: only signed requests get through (401 otherwise).
pub async fn require_signed(State(cluster): State<Arc<Cluster>>, mut req: Request, next: Next) -> Response {
    if req.extensions().get::<Forwarded>().is_none() {
        match verify_request(&cluster, &req) {
            Ok(f) if !lets_in(&cluster, &req, &f) => return StatusCode::NOT_FOUND.into_response(),
            Ok(f) => accept(&mut req, f),
            Err(e) => return unauthorized(e),
        }
    }
    next.run(req).await
}

/// A verified hop: what it carries goes on the request, as [`Forwarded`], and its headers come
/// off. A signature is good for a minute on any node: whatever this request reaches next (a
/// preview's or an app's own code, behind a proxy) never holds one to replay.
fn accept(req: &mut Request, f: Forwarded) {
    for h in HEADERS {
        req.headers_mut().remove(h);
    }
    if let Some(via) = &f.mcp {
        roll_auth::mcp::from_hop(req.extensions_mut(), via);
    }
    req.extensions_mut().insert(f);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_of_somebodys_pages_has_no_path_of_the_nodes() {
        let kept = |uri: &str| kept_for_nodes(&Request::builder().uri(uri).body(Body::empty()).unwrap()).map(|r| r.status());
        for theirs in ["/", "/internals", "/a/internal/b", "/?a=/internal/b", "//internal/a", "/Internal/a", "http://a.example/internal-docs"] {
            assert_eq!(kept(theirs), None, "{theirs}");
        }
        for ours in ["/internal", "/internal/", "/internal?a", "/internal/a/b?c", "http://a.example/internal/a"] {
            assert_eq!(kept(ours), Some(StatusCode::NOT_FOUND), "{ours}");
        }
        // By the path it goes on with, whatever a router took off it.
        let mut nested = Request::builder().uri("/a").body(Body::empty()).unwrap();
        nested.extensions_mut().insert(OriginalUri("/internal/a".parse().unwrap()));
        assert!(kept_for_nodes(&nested).is_some());
    }

    /// What arrives is what was asked for, however a character of it is written; what would be another address isn't passed on.
    #[test]
    fn a_request_goes_on_with_the_address_it_came_with() {
        let sent = |pq: &str| onward("http://10.0.0.2:7070", pq).map(|(url, sent)| {
            assert!(url.as_str().starts_with("http://10.0.0.2:7070/") && url.as_str().ends_with(&sent), "{url}");
            sent
        });
        for as_it_is in [
            "/", "/?", "/a", "/a/", "//", "//a//b//", "/a%2Fb", "/a%2fb", "/a%25b", "/%2525", "/a+b?c+d", "/?a=%20b+c&&d", "/a?b?c/../d", "/~a%7Eb", "/a:b@c;d=e,f!$&()*",
            "/a.b/..c/d../.../e", "/a%2E%2Eb/%2e%2e%2e", "/a?q=%2e%2e/..", "/a%5Cb", "/a%00b%0Ac", "/%zz%2", "/a%C3%A9", "/a%ff",
        ] {
            assert_eq!(sent(as_it_is).as_deref(), Some(as_it_is), "{as_it_is}");
        }
        for (came, goes) in [("/?q=select'a'", "/?q=select%27a%27"), ("/a'b", "/a'b"), ("/a\"b", "/a%22b"), ("/{a}<b>", "/%7Ba%7D%3Cb%3E"), ("/?q=\"a\"<b>", "/?q=%22a%22%3Cb%3E"), ("/a|b^c`d", "/a|b^c%60d")] {
            let got = sent(came);
            assert_eq!(got.as_deref().map(unescaped), Some(unescaped(came)), "{came}: {got:?}, as {goes}");
        }
        for other in [
            "/a/../b", "/a/..", "/..", "/.", "/./a", "/a/.", "/a/./b", "/a/%2e%2e/b", "/a/%2E%2E/b", "/a/%2e./b", "/a/.%2E/b", "/a/%2e/b", "/a\\b", "/a/..\\b", "/a\tb", "/a\nb", "/a\r/b", "/a?b\nc", "/a#b", "/a?b#c",
            "", "a", "*", "@elsewhere/", ":80/", ".elsewhere/",
        ] {
            assert_eq!(sent(other), None, "{other:?}");
        }
        // A node's own URL may have a path of its own.
        assert_eq!(onward("http://10.0.0.2:7070/under/", "/a?b").map(|o| o.1).as_deref(), Some("/under/a?b"));
        assert!(onward("http://10.0.0.2:7070/under", "/../a").is_none());
    }
}
