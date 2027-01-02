//! A model gateway's public address (docs/code/gateway.md, "The public address"):
//! `https://<slug>.gateway.roll.sh` reaches the owner's gateway from any computer, with a key of
//! its own per person or computer. The gateway's machine opens no port: the relay carries each
//! request over the link that machine's daemon keeps open, as it does for a member's forwarded
//! port (`tunnel.rs`, [`super::tunnel::open_local`]).
//!
//! - **Routing** is by hostname, through a lookup (`agent_gateway_slugs`): nothing in a request
//!   but its `Host` names the gateway, on the node that took it and on the owner's alike. In a
//!   cluster the request then runs where the owner's agents are (lease `agents:<owner id>`); the
//!   hop keeps the client's `Host`, and the owner reads the slug from it again.
//! - **Keys**: a key is the gateway's client key (`rgk_…`), minted and checked by the gateway on
//!   its machine on every request (limits, expiry, its daily tokens). The relay checks first that
//!   it's a live key made for this address (`agent_gateway_keys`: its SHA-256 only), so an unknown,
//!   revoked or leaked key never reaches the machine. Looked up on every request, never cached.
//! - **Failures** (no key, an unknown one, one the gateway refused) are counted per source address
//!   (an IPv6 one by its /64); past [`FREE_FAILURES`] in [`WINDOW`] a source's failures wait, longer
//!   each time ([`Failures`]). A live key is looked up first and never waits: one bad client behind
//!   an office's, a CI's or a carrier's address never locks out the others there.
//! - **What goes through**: the APIs (`POST /v1/messages`, `/v1/messages/count_tokens`,
//!   `/v1/chat/completions`, `/v1/responses`, `GET /v1/models`), bodies up to [`MAX_BODY`], answers
//!   and SSE streams as they come. A request's `x-roll-*`, cookies and proxy headers are dropped.
//! - **Logs** name the route pattern, the status and the time: never the slug, a key or a header.
//!
//! On the bare domain, `GET /v1/connect` tells `roll connect` where a key's gateway is.

use super::store as machines;
use crate::Code;
use agent_proto::{GatewayConnect, GatewayPlan};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use code_sql::OptionalExtension;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A request body, as the gateway takes them.
pub const MAX_BODY: u64 = 32 << 20;
/// Failed keys a source may send in [`WINDOW`] before it waits.
pub const FREE_FAILURES: u32 = 20;
pub const WINDOW: Duration = Duration::from_secs(600);
/// The longest a source waits.
const MAX_WAIT: Duration = Duration::from_secs(900);
/// Sources remembered at once (each node its own); past it the least recently seen goes.
const SOURCES: usize = 100_000;

/// The routes the address serves, as they're logged.
const ROUTES: [(Method, &str); 5] = [
    (Method::POST, "/v1/messages"),
    (Method::POST, "/v1/messages/count_tokens"),
    (Method::POST, "/v1/chat/completions"),
    (Method::POST, "/v1/responses"),
    (Method::GET, "/v1/models"),
];

/// Failed keys by source address, the least recently seen forgotten first past [`SOURCES`].
#[derive(Default)]
pub struct Failures {
    by: Mutex<Sources>,
}

#[derive(Default)]
struct Sources {
    map: HashMap<IpAddr, Source>,
    /// By when each was last seen (a tick, unique): the oldest first.
    seen: BTreeMap<u64, IpAddr>,
    tick: u64,
}

struct Source {
    since: Instant,
    failures: u32,
    until: Option<Instant>,
    tick: u64,
}

/// The address failures are counted by: an IPv6 one by its /64 (one subscriber's), an IPv4 one
/// (mapped or not) whole.
fn counted_as(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        v4 => v4,
    }
}

impl Failures {
    /// How long `ip`'s failures wait now, if they wait.
    fn waiting(&self, ip: Option<IpAddr>) -> Option<Duration> {
        let now = Instant::now();
        let by = self.by.lock();
        by.map.get(&counted_as(ip?)).and_then(|s| s.until).and_then(|u| u.checked_duration_since(now)).filter(|d| !d.is_zero())
    }

    /// One more failure from `ip`: past the free ones it waits, twice as long each time.
    fn failed(&self, ip: Option<IpAddr>) {
        let Some(ip) = ip.map(counted_as) else { return };
        let now = Instant::now();
        let mut by = self.by.lock();
        let by = &mut *by;
        by.tick += 1;
        let tick = by.tick;
        match by.map.get_mut(&ip) {
            Some(s) => {
                by.seen.remove(&s.tick);
                s.tick = tick;
                if now.duration_since(s.since) >= WINDOW && s.until.is_none_or(|u| u <= now) {
                    *s = Source { since: now, failures: 0, until: None, tick };
                }
            }
            None => {
                while by.map.len() >= SOURCES {
                    let Some((_, oldest)) = by.seen.pop_first() else { break };
                    by.map.remove(&oldest);
                }
                by.map.insert(ip, Source { since: now, failures: 0, until: None, tick });
            }
        }
        by.seen.insert(tick, ip);
        let s = by.map.get_mut(&ip).expect("just put");
        s.failures = s.failures.saturating_add(1);
        if s.failures > FREE_FAILURES {
            let over = (s.failures - FREE_FAILURES).min(10);
            s.until = Some(now + Duration::from_secs(1 << over).min(MAX_WAIT));
        }
    }

    /// A key that didn't work from `ip`: the answer, a 429 while the source waits, else a 401
    /// (and the failure counted).
    fn refuse(&self, ip: Option<IpAddr>) -> Response {
        if let Some(wait) = self.waiting(ip) {
            let mut r = error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "too many requests with keys that didn't work: wait, then try again");
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)));
            return r;
        }
        self.failed(ip);
        refused()
    }
}

/// What a request's `Host` names.
#[derive(Debug, PartialEq, Eq)]
enum Address {
    /// The bare domain (`gateway.roll.sh`): `roll connect`'s lookup.
    Domain,
    Gateway(String),
}

/// rolld's layer, in front of its gate (a key is the gateway's, not a roll token): requests for the
/// public domain are served here; every other request goes on.
pub async fn route(State(code): State<Arc<Code>>, req: Request, next: Next) -> Response {
    let domain = code.config.gateway_public_url.as_deref().and_then(|u| url::Url::parse(u).ok()).and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    match domain.and_then(|d| address(&d, &req)) {
        Some(a) => serve(code, a, req).await,
        None => next.run(req).await,
    }
}

/// What `req`'s `Host` names under the public `domain`, if anything. Only the `Host`: on the owner's
/// node too (a hop keeps it), never a header a client could add.
fn address(domain: &str, req: &Request) -> Option<Address> {
    let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).or_else(|| req.uri().host())?;
    let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == domain {
        return Some(Address::Domain);
    }
    let label = host.strip_suffix(&domain)?.strip_suffix('.')?;
    let ok = !label.is_empty() && label.len() <= 63 && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    Some(Address::Gateway(if ok { label.to_string() } else { String::new() }))
}

/// The client's address: what a signed hop carries, else the connection's (roll's edge hands the
/// client's address over as the connection's own), or what a proxy the operator trusts saw.
fn source(code: &Code, req: &Request) -> Option<IpAddr> {
    if let Some(f) = req.extensions().get::<roll_cluster::Forwarded>() {
        return f.client.as_deref().and_then(|c| c.parse().ok());
    }
    let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip().to_canonical());
    let forwarded = code.config.trust_forwarded_for.then(|| crate::streams::forwarded_client(req.headers(), peer)).flatten();
    forwarded.or(peer)
}

/// An error in the shape every API's clients read: `{"type":"error","error":{"type","message"}}`
/// carries Anthropic's and OpenAI's fields both.
fn error(status: StatusCode, kind: &str, message: &str) -> Response {
    (status, axum::Json(json!({ "type": "error", "error": { "type": kind, "message": message, "code": kind } }))).into_response()
}

fn refused() -> Response {
    error(StatusCode::UNAUTHORIZED, "authentication_error", "a roll gateway key for this address is needed (Authorization: Bearer rgk_…, or x-api-key)")
}

/// The key a request carries, as the gateway reads it.
fn key_of(headers: &HeaderMap) -> Option<String> {
    let value = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty());
    if let Some(a) = value("authorization")
        && let Some(k) = a.strip_prefix("Bearer ").or_else(|| a.strip_prefix("bearer "))
    {
        return Some(k.trim().to_string());
    }
    value("x-api-key").or_else(|| value("api-key")).map(str::to_string)
}

/// A live key made for an address and the name given to it.
struct Known {
    owner_id: String,
    name: String,
    /// Made for an org the gateway is shared with (`gateway_share.rs`).
    shared: bool,
}

/// Check the maker's current role on every request. Look up guest status with the key, in
/// the same read, so this check costs no extra round trip to the control database.
fn known(code: &Code, key: &str) -> crate::Result<Option<Known>> {
    if !roll_auth::credentials::checksum_ok(key) || !key.starts_with(roll_auth::credentials::GATEWAY_KEY_PREFIX) {
        return Ok(None);
    }
    let hash = super::gateway::model_hash(key);
    let found = code
        .db
        .sql()
        .query_row(
            "SELECT k.owner_id, k.name, k.created_by, l.id, k.org_id FROM agent_gateway_keys k
             LEFT JOIN agent_gateway_links l ON l.owner_id = k.owner_id AND l.client_id = k.client_id
             WHERE k.key_hash = ? AND k.public = 1 AND k.revoked_at IS NULL",
            [&hash],
            |r| {
                let org: Option<String> = r.get(4)?;
                Ok((Known { owner_id: r.get(0)?, name: r.get(1)?, shared: org.is_some() }, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?.is_some(), org))
            },
        )
        .optional()?;
    let Some((known, maker, guest, org)) = found else { return Ok(None) };
    if let Some(org) = org {
        return Ok(super::gateway_share::stands(code, &org, &known.owner_id)?.then_some(known));
    }
    Ok(super::gateway_people::maker_in(code, &known.owner_id, maker.as_deref(), guest)?.then_some(known))
}

/// Neither a wrong key nor a gateway that isn't there: that can't be told just now.
fn unread(pattern: &str, e: &crate::Error, started: Instant) -> Response {
    tracing::warn!(error = %e, "looking a gateway or its key up");
    let mut r = error(StatusCode::SERVICE_UNAVAILABLE, "overloaded_error", "roll can't look this up just now: try again in a moment");
    r.headers_mut().insert(header::RETRY_AFTER, axum::http::HeaderValue::from_static("3"));
    log(pattern, r.status(), started);
    r
}

/// The owner whose gateway `slug` is, and its plan.
fn gateway_of(code: &Code, slug: &str) -> crate::Result<Option<(String, GatewayPlan)>> {
    let owner: Option<String> = code.db.sql().query_row("SELECT owner_id FROM agent_gateway_slugs WHERE slug = ?", [slug], |r| r.get(0)).optional()?;
    match owner {
        Some(owner) => gateway_of_owner(code, &owner),
        None => Ok(None),
    }
}

fn log(pattern: &str, status: StatusCode, started: Instant) {
    tracing::info!(target: "roll::gateway_public", route = pattern, status = status.as_u16(), ms = started.elapsed().as_millis() as u64, "gateway public request");
}

async fn serve(code: Arc<Code>, a: Address, req: Request) -> Response {
    let started = Instant::now();
    let ip = source(&code, &req);
    match a {
        Address::Domain => connect(&code, ip, &req, started),
        Address::Gateway(slug) => gateway(code, slug, ip, req, started).await,
    }
}

/// `GET /v1/connect` on the bare domain: the address of the key's gateway, and the key's name.
fn connect(code: &Code, ip: Option<IpAddr>, req: &Request, started: Instant) -> Response {
    let pattern = "/v1/connect";
    if req.method() != Method::GET || req.uri().path() != pattern {
        let r = error(StatusCode::NOT_FOUND, "not_found_error", "no such route");
        log("unknown", r.status(), started);
        return r;
    }
    let found = || -> crate::Result<Option<GatewayConnect>> {
        let Some(k) = key_of(req.headers()).map(|k| known(code, &k)).transpose()?.flatten() else { return Ok(None) };
        let Some((_, p)) = gateway_of_owner(code, &k.owner_id)? else { return Ok(None) };
        Ok(p.public.and_then(|p| code.gateway_url(&p.slug)).map(|url| GatewayConnect { url, name: k.name }))
    };
    let answer = match found() {
        Ok(answer) => answer,
        Err(e) => return unread(pattern, &e, started),
    };
    let r = match answer {
        Some(c) => axum::Json(c).into_response(),
        None => code.agents.public_failures.refuse(ip),
    };
    log(pattern, r.status(), started);
    r
}

fn gateway_of_owner(code: &Code, owner_id: &str) -> crate::Result<Option<(String, GatewayPlan)>> {
    Ok(super::gateway::plan(code.db.sql(), owner_id)?.map(|p| (owner_id.to_string(), p)))
}

async fn gateway(code: Arc<Code>, slug: String, ip: Option<IpAddr>, req: Request, started: Instant) -> Response {
    let Some(pattern) = ROUTES.iter().find(|(m, p)| m == req.method() && *p == req.uri().path()).map(|(_, p)| *p) else {
        let r = error(StatusCode::NOT_FOUND, "not_found_error", "no such route");
        log("unknown", r.status(), started);
        return r;
    };
    let found = match gateway_of(&code, &slug) {
        Ok(found) => found,
        Err(e) => return unread(pattern, &e, started),
    };
    let Some((owner_id, p)) = found else {
        let r = error(StatusCode::NOT_FOUND, "not_found_error", "no gateway is at this address");
        log(pattern, r.status(), started);
        return r;
    };
    // The key first: a live one is served whatever else its source sent.
    let key = key_of(req.headers());
    let live = match key.as_deref().map(|k| known(&code, k)).transpose() {
        Ok(k) => k.flatten().filter(|k| k.owner_id == owner_id),
        Err(e) => return unread(pattern, &e, started),
    };
    // Off is for its owner's own keys: an org it's shared with has no other way to it.
    let on = p.public.as_ref().is_some_and(|x| x.slug == slug && (x.on || live.as_ref().is_some_and(|k| k.shared)));
    if !on {
        let r = error(StatusCode::FORBIDDEN, "permission_error", "this gateway's public address is turned off");
        log(pattern, r.status(), started);
        return r;
    }
    let opens = live.is_some();
    let Some(key) = key.filter(|_| opens) else {
        let r = code.agents.public_failures.refuse(ip);
        log(pattern, r.status(), started);
        return r;
    };
    let key = super::gateway::model_hash(&key);
    if req.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).is_some_and(|n| n > MAX_BODY) {
        let r = error(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", &format!("the request body is over {} MiB", MAX_BODY >> 20));
        log(pattern, r.status(), started);
        return r;
    }
    let r = match code.cluster().cloned() {
        Some(cluster) if req.extensions().get::<roll_cluster::Forwarded>().is_none() => {
            let lease = format!("{}{owner_id}", crate::cluster::AGENTS_KEY);
            let (c, grace) = (code.clone(), crate::cluster::grace(&cluster));
            cluster
                .dispatch(&lease, req, move |req, guard| async move {
                    let answer = forward(&c, &owner_id, &key, &p, ip, req);
                    crate::cluster::hold_briefly(answer, guard, grace, Default::default()).await.unwrap_or_else(moving)
                })
                .await
        }
        _ => forward(&code, &owner_id, &key, &p, ip, req).await,
    };
    log(pattern, r.status(), started);
    r
}

/// The model hadn't answered when the owner's agents moved to another server: clients send it again.
fn moving() -> Response {
    let mut r = error(StatusCode::SERVICE_UNAVAILABLE, "overloaded_error", "the gateway is moving to another server: try again");
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(1));
    r
}

/// Request headers that never go on: hop-by-hop ones, roll's own, the client's cookies and what
/// proxies add.
fn dropped(name: &str) -> bool {
    matches!(name, "connection" | "keep-alive" | "proxy-connection" | "proxy-authorization" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "host" | "cookie" | "forwarded" | "x-real-ip" | "true-client-ip")
        || name.starts_with("x-roll-")
        || name.starts_with("x-forwarded-")
        || name.starts_with("cf-")
}

/// Carries the request to the gateway over a stream to its machine, and its answer back as it
/// comes. Runs where the owner's agents are (the host's link is there).
async fn forward(code: &Arc<Code>, owner_id: &str, key: &str, p: &GatewayPlan, ip: Option<IpAddr>, req: Request) -> Response {
    let unavailable = |why: String| error(StatusCode::SERVICE_UNAVAILABLE, "overloaded_error", &why);
    let host = match machines::machine(code.db.sql(), &p.host.0) {
        Ok(Some(h)) if h.owner_id == owner_id && !h.revoked => h,
        _ => return unavailable("the gateway's machine is gone".into()),
    };
    let stream = match super::tunnel::open_local(code, &super::tunnel::Local { target: agent_proto::TunnelTarget::Gateway, owner_id, key, per_owner: super::tunnel::PUBLIC_PER_OWNER, per_key: super::tunnel::PUBLIC_PER_KEY }, &host).await {
        Ok(s) => s,
        Err(super::tunnel::OpenError::Busy(why)) => {
            let mut r = error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", &format!("{why}: try again shortly"));
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(1));
            return r;
        }
        Err(super::tunnel::OpenError::Unavailable(why)) => return unavailable(format!("the gateway can't be reached now: {why}")),
    };
    let (mut sender, conn) = match hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await {
        Ok(x) => x,
        Err(_) => return unavailable("the gateway can't be reached now".into()),
    };
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "a gateway public request's connection");
        }
    });
    let (parts, body) = req.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    let mut out = axum::http::Request::builder().method(parts.method.clone()).uri(path).header(header::HOST, "127.0.0.1");
    for (name, value) in &parts.headers {
        if !dropped(name.as_str()) {
            out = out.header(name, value);
        }
    }
    let body = http_body_util::Limited::new(body, MAX_BODY as usize);
    let Ok(out) = out.body(body) else { return error(StatusCode::BAD_REQUEST, "invalid_request_error", "the request couldn't be read") };
    let resp = match sender.send_request(out).await {
        Ok(r) => r,
        Err(e) if e.is_user() => return error(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", &format!("the request body is over {} MiB", MAX_BODY >> 20)),
        Err(_) => return unavailable("the gateway stopped answering".into()),
    };
    // The gateway refused the key (expired, revoked there): it counts against the source.
    if resp.status() == StatusCode::UNAUTHORIZED {
        code.agents.public_failures.failed(ip);
    }
    let (mut parts, body) = resp.into_parts();
    for name in ["connection", "keep-alive", "transfer-encoding", "upgrade", "proxy-connection"] {
        parts.headers.remove(name);
    }
    Response::from_parts(parts, Body::new(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(host: &str, slug: Option<&str>, hop: bool) -> Request {
        let mut b = axum::http::Request::builder().uri("/v1/messages").header(header::HOST, host);
        if let Some(s) = slug {
            b = b.header("x-roll-gateway-slug", s);
        }
        let mut r = b.body(Body::empty()).unwrap();
        if hop {
            r.extensions_mut().insert(roll_cluster::Forwarded { node: "n2".into(), hops: 1, client: None, decided: None, acting: None, mark: None, mcp: None, pin: None, whose: roll_cluster::Whose::Passed });
        }
        r
    }

    /// Only the `Host` names a gateway, on a signed hop too: a header a client sent never does.
    #[test]
    fn a_client_sent_slug_header_names_nothing() {
        let d = "gateway.roll.sh";
        for hop in [false, true] {
            assert_eq!(address(d, &request("api.roll.sh", Some("victim-abcd"), hop)), None);
            assert_eq!(address(d, &request("acme-wxyz.gateway.roll.sh", Some("victim-abcd"), hop)), Some(Address::Gateway("acme-wxyz".into())));
        }
        assert_eq!(address(d, &request("gateway.roll.sh:443", None, false)), Some(Address::Domain));
    }

    #[test]
    fn an_ipv6_source_is_counted_by_its_64() {
        let f = Failures::default();
        for i in 0..=FREE_FAILURES {
            f.failed(Some(format!("2001:db8:1:2::{i:x}").parse().unwrap()));
        }
        assert!(f.waiting(Some("2001:db8:1:2:ffff::1".parse().unwrap())).is_some());
        assert_eq!(f.waiting(Some("2001:db8:1:3::1".parse().unwrap())), None);
    }

    #[test]
    fn the_least_recently_seen_source_is_forgotten_first() {
        let f = Failures::default();
        let ip = |i: u32| Some(IpAddr::V4(std::net::Ipv4Addr::from(i)));
        for _ in 0..=FREE_FAILURES {
            f.failed(ip(1));
        }
        for i in 2..=SOURCES as u32 {
            f.failed(ip(i));
        }
        f.failed(ip(1));
        f.failed(ip(SOURCES as u32 + 1));
        assert!(f.waiting(ip(1)).is_some(), "seen lately: kept");
        assert_eq!(f.by.lock().map.len(), SOURCES);
        assert!(!f.by.lock().map.contains_key(&ip(2).unwrap()), "the oldest went");
    }

    #[test]
    fn a_source_waits_once_its_free_failures_are_spent() {
        let f = Failures::default();
        let ip: Option<IpAddr> = Some("203.0.113.9".parse().unwrap());
        for _ in 0..FREE_FAILURES {
            f.failed(ip);
        }
        assert_eq!(f.waiting(ip), None);
        f.failed(ip);
        assert!(f.waiting(ip).is_some_and(|d| d <= Duration::from_secs(2)));
        assert_eq!(f.waiting(Some("203.0.113.10".parse().unwrap())), None, "only that source");
        for _ in 0..30 {
            f.failed(ip);
        }
        assert!(f.waiting(ip).is_some_and(|d| d <= MAX_WAIT));
    }
}
