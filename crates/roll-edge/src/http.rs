//! The HTTPS listener (node port 8443, the NLB's 443): HTTP/1.1 (what Cloudflare speaks to
//! origins), routed by `Host` to an in-process router or a reverse proxy (the dashboard, the
//! WebSocket listeners). Bodies stream both ways, and upgrades (WebSockets) pass through.
//!
//! Every request reaches its handler with the client's address as `ConnectInfo<SocketAddr>` and
//! in `X-Forwarded-For` (whatever the client sent there is dropped): the PROXY header's source,
//! or, for a hostname Cloudflare proxies and a peer that is Cloudflare, `CF-Connecting-IP`; and
//! with a [`ViaEdge`] extension. Every response, the listener's own included, passes through
//! [`HttpsConfig::observe`] (access logs, metrics).
//!
//! [`serve_plain`] is the plain-HTTP listener: ACME HTTP-01 answers and redirects to HTTPS.

use crate::acme::Http01;
use crate::drain::{Drain, GOODBYE, Route};
use crate::hosts::{Host, Hostnames};
use crate::listener::{self, Accepted, ListenOptions};
use crate::trusted::TrustedProxies;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri, header};
use http_body_util::BodyExt as _;
use hyper::body::Incoming;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::server::TlsStream;
use tower::ServiceExt as _;
use tracing::{debug, info};

/// Where a request goes.
#[derive(Clone)]
pub enum Target {
    Router(axum::Router),
    /// The router, with `prefix` put in front of the path (`git.roll.sh/o/r.git/info/refs`
    /// is the API's `/git/o/r.git/info/refs`).
    Prefixed(&'static str, axum::Router),
    Proxy(Upstream),
    NotFound,
}

/// Picks the target for a request: by its host, and where one host serves several things (git
/// paths on the dashboard's host, the two WebSocket protocols on a queue's), its path or headers.
pub trait Routes: Send + Sync + 'static {
    fn target(&self, host: &Host, uri: &Uri, headers: &HeaderMap) -> Target;
}

impl<F: Fn(&Host, &Uri, &HeaderMap) -> Target + Send + Sync + 'static> Routes for F {
    fn target(&self, host: &Host, uri: &Uri, headers: &HeaderMap) -> Target {
        self(host, uri, headers)
    }
}

/// Marks a request that came in through the HTTPS listener (a request extension), so a router's
/// own access logging can leave the request to [`Observe`].
#[derive(Clone, Copy, Debug)]
pub struct ViaEdge;

/// Sees every response the listener sends (it may wrap the body, e.g. to log when it ends).
pub trait Observe: Send + Sync + 'static {
    /// What a log calls requests for `host` whose route it doesn't know.
    fn name(&self, host: &Host) -> &'static str;

    fn observe(&self, host: &Host, method: &Method, started: Instant, resp: Response<Body>) -> Response<Body>;

    /// The client of a request left before its answer began: there is no response to see. `route`: its pattern, where it's known.
    /// `stopping`: this node was, which may have ended it.
    fn left(&self, host: &Host, method: &Method, started: Instant, route: Option<&str>, stopping: bool);
}

/// A request until its answer begins: dropped before, its client left.
struct Waiting<'a> {
    observe: Option<&'a dyn Observe>,
    host: &'a Host,
    method: &'a Method,
    started: Instant,
    route: Option<Route>,
    drain: &'a Drain,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        // (A handler's panic drops it as well, and speaks for itself.)
        if let Some(o) = self.observe
            && !std::thread::panicking()
        {
            o.left(self.host, self.method, self.started, self.route.as_ref().and_then(Route::pattern), self.drain.is_draining());
        }
    }
}

pub struct HttpsConfig {
    pub hosts: Hostnames,
    /// Whose `CF-Connecting-IP` to believe.
    pub cloudflare: TrustedProxies,
    pub listen: ListenOptions,
    /// Authenticated origin pulls: the TLS config (requiring Cloudflare's client certificate)
    /// for the hostnames Cloudflare proxies. Requests for those hostnames on a connection
    /// without that certificate are refused, whatever its server name was.
    pub origin_pull: Option<Arc<ServerConfig>>,
    pub observe: Option<Arc<dyn Observe>>,
}

/// The ALPN the HTTPS listener offers.
pub const ALPN: &[&[u8]] = &[b"http/1.1"];

/// While `drain` runs, an answer closes its connection, so that the client's next one goes where
/// the listener is still open. A WebSocket's 101 stays as it is (and HTTP/2 has no such header).
pub fn close_with_answer(drain: &Drain, resp: &mut Response<Body>) {
    if drain.is_draining() && resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
}

/// Serve HTTPS on `listener` until the drain stops accepting. From the drain's start each answer
/// says `Connection: close`: a load balancer moves new connections only, and Cloudflare keeps its
/// own busy for as long as they last, so without it a stopping node had as many requests in its last
/// second as before, and closing under them failed some. What the listener took is served: a
/// connection with no request in flight is closed only after a few seconds ([`crate::drain`]), as
/// its request may be on the way. Requests in flight (a clone, a forwarded push) aren't cut by the
/// edge: they finish, as the stop waits for them ([`crate::drain::Asked`]), and their connection
/// closes behind them.
pub async fn serve(listener: TcpListener, tls: Arc<ServerConfig>, cfg: Arc<HttpsConfig>, routes: Arc<dyn Routes>, drain: Drain) -> std::io::Result<()> {
    let opts = cfg.listen;
    let pick = {
        let cfg = cfg.clone();
        Arc::new(move |sni: Option<&str>| match (&cfg.origin_pull, sni) {
            (Some(pull), Some(name)) if cfg.hosts.classify(name).proxied() => pull.clone(),
            _ => tls.clone(),
        })
    };
    listener::accept(listener, opts, drain.clone(), true, move |sock, peer| {
        let (cfg, routes, drain, pick) = (cfg.clone(), routes.clone(), drain.clone(), pick.clone());
        async move {
            let (stream, accepted) = match tokio::time::timeout(opts.handshake_timeout, listener::handshake_by_name(sock, peer, pick.as_ref())).await {
                Ok(Ok(x)) => x,
                Ok(Err(e)) => return debug!(%peer, error = %e, "edge: TLS handshake failed"),
                Err(_) => return debug!(%peer, "edge: TLS handshake timed out"),
            };
            let stopping = drain.clone();
            // Held by each request too, until its answer's last byte.
            let requests = Arc::new(());
            let request = Arc::downgrade(&requests);
            let svc = hyper::service::service_fn(move |mut req: Request<Incoming>| {
                let (cfg, routes, accepted, stopping, held) = (cfg.clone(), routes.clone(), accepted.clone(), stopping.clone(), request.upgrade());
                async move {
                    let asked = stopping.asked().request(req.method());
                    req.extensions_mut().insert(asked.route());
                    let mut resp = handle(req, &accepted, &cfg, routes.as_ref(), &stopping).await;
                    close_with_answer(&stopping, &mut resp);
                    let asked = stopping.asked().answer(asked, resp.status(), resp.headers());
                    Ok::<_, Infallible>(until_sent(resp, (held, asked)))
                }
            });
            // An answer under way may have begun without `Connection: close` (an event stream's):
            // its connection must not stay open behind it, for a client to ask on again.
            let last = async {
                drain.refusing().await;
                if Arc::strong_count(&requests) == 1 {
                    drain.finishing().await;
                }
                // What arrived by now is read first, as a rule: the runtime hears of sockets before it looks at its timers.
                tokio::time::sleep(Duration::from_millis(1)).await;
            };
            let mut conn = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(30))
                .serve_connection(TokioIo::new(stream), svc)
                .with_upgrades();
            // Closed with nothing asked on it: whatever still comes is a request that's lost.
            let mut silent = false;
            let result = tokio::select! {
                biased;
                r = &mut conn => r,
                _ = last => {
                    silent = Arc::strong_count(&requests) == 1;
                    std::pin::Pin::new(&mut conn).graceful_shutdown();
                    (&mut conn).await
                }
            };
            // `None`: a WebSocket's now.
            let Some(left) = conn.into_parts() else { return };
            if let Err(e) = result {
                silent |= e.is_timeout() && left.read_buf.is_empty();
                debug!(%peer, error = %e, "edge: HTTP connection ended with an error");
            }
            if goodbye(left.io.into_inner()).await && silent {
                info!("edge: a request came on a connection just closed; it got no answer");
            }
        }
    })
    .await
}

/// `resp`, holding `held` until its last byte.
pub fn until_sent<T: Send + 'static>(resp: Response<Body>, held: T) -> Response<Body> {
    // `map_err` for what its closure owns: it goes with the body.
    resp.map(|body| {
        Body::new(body.map_err(move |e| {
            let _held = &held;
            e
        }))
    })
}

/// Close `io`'s socket, and wait for the client to close it too ([`GOODBYE`] at most). Letting go
/// of it at once resets the connection when anything still comes in on it, a TLS client's own
/// goodbye included, and a reset can take the last answer from a client that hasn't read it yet
/// (RFC 9112 §9.6). Whether the client sent more than its goodbye.
async fn goodbye(mut io: TlsStream<TcpStream>) -> bool {
    let mut more = false;
    let _ = tokio::time::timeout(GOODBYE, async {
        let _ = io.get_mut().0.shutdown().await;
        let mut buf = vec![0; 4096];
        while io.read(&mut buf).await? > 0 {
            more = true;
        }
        Ok::<_, std::io::Error>(())
    })
    .await;
    more
}

/// Where ACME HTTP-01 tokens are asked for.
pub const ACME_CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";

/// The plain-HTTP listener (port 80 on a node alone): `GET /.well-known/acme-challenge/<token>`
/// is answered from `challenges` for any host, before anything else routes (an unknown token, or
/// anything else under that path, is a 404); every other request is redirected to HTTPS. Nothing
/// is served in the clear.
pub async fn serve_plain(listener: TcpListener, opts: ListenOptions, challenges: Arc<Http01>, drain: Drain) -> std::io::Result<()> {
    listener::accept(listener, opts, drain.clone(), true, move |sock, peer| {
        let (challenges, drain) = (challenges.clone(), drain.clone());
        async move {
            let stopping = drain.clone();
            let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                let mut resp = plain(&req, &challenges);
                close_with_answer(&stopping, &mut resp);
                std::future::ready(Ok::<_, Infallible>(resp))
            });
            let conn = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(10)).serve_connection(TokioIo::new(sock), svc);
            tokio::pin!(conn);
            let result = tokio::select! {
                r = conn.as_mut() => r,
                _ = drain.finishing() => {
                    conn.as_mut().graceful_shutdown();
                    conn.await
                }
            };
            if let Err(e) = result {
                debug!(%peer, error = %e, "edge: plain HTTP connection ended with an error");
            }
        }
    })
    .await
}

/// One request on the plain-HTTP listener.
pub fn plain<B>(req: &Request<B>, challenges: &Http01) -> Response<Body> {
    if let Some(token) = req.uri().path().strip_prefix(ACME_CHALLENGE_PATH) {
        let well_formed = (1..=256).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let answer = well_formed.then(|| challenges.answer(token)).flatten();
        return match (req.method(), answer) {
            (&Method::GET | &Method::HEAD, Some(key_authorization)) => {
                let mut r = Response::new(Body::from(key_authorization));
                r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
                r
            }
            _ => text(StatusCode::NOT_FOUND, "no such challenge\n"),
        };
    }
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(crate::hosts::normalize);
    let host = host.filter(|h| !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'));
    let Some(host) = host else { return text(StatusCode::BAD_REQUEST, "no Host header\n") };
    let pq = req.uri().path_and_query().map_or("/", |p| p.as_str());
    match HeaderValue::from_str(&format!("https://{host}{pq}")) {
        Ok(location) => {
            let mut r = text(StatusCode::PERMANENT_REDIRECT, "");
            r.headers_mut().insert(header::LOCATION, location);
            r
        }
        Err(_) => text(StatusCode::BAD_REQUEST, "bad path\n"),
    }
}

/// The client's address for a request (see the module docs).
pub fn client_addr(accepted: &Accepted, host: &Host, headers: &HeaderMap, cloudflare: &TrustedProxies) -> SocketAddr {
    if host.proxied()
        && cloudflare.contains(accepted.peer.ip())
        && let Some(ip) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<IpAddr>().ok())
    {
        return SocketAddr::new(ip, 0);
    }
    accepted.peer
}

fn text(status: StatusCode, msg: &'static str) -> Response<Body> {
    let mut r = Response::new(Body::from(msg));
    *r.status_mut() = status;
    r
}

const FORWARDING_HEADERS: &[&str] = &["x-forwarded-for", "x-forwarded-proto", "x-forwarded-host", "x-real-ip", "forwarded"];

async fn handle(req: Request<Incoming>, accepted: &Accepted, cfg: &HttpsConfig, routes: &dyn Routes, drain: &Drain) -> Response<Body> {
    let started = Instant::now();
    let method = req.method().clone();
    let host_name = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string).or_else(|| req.uri().authority().map(|a| a.to_string()));
    let host = host_name.as_deref().map_or(Host::Unknown, |h| cfg.hosts.classify(h));
    if let (Some(o), Some(r)) = (&cfg.observe, req.extensions().get::<Route>()) {
        r.on(o.name(&host));
    }
    let mut waiting = Waiting { observe: cfg.observe.as_deref(), host: &host, method: &method, started, route: req.extensions().get::<Route>().cloned(), drain };
    let resp = match host_name {
        Some(name) => route(req, accepted, cfg, routes, &host, &name).await,
        None => text(StatusCode::BAD_REQUEST, "no Host header\n"),
    };
    waiting.observe = None;
    match &cfg.observe {
        Some(o) => o.observe(&host, &method, started, resp),
        None => resp,
    }
}

async fn route(mut req: Request<Incoming>, accepted: &Accepted, cfg: &HttpsConfig, routes: &dyn Routes, host: &Host, host_name: &str) -> Response<Body> {
    if cfg.origin_pull.is_some() && host.proxied() && !accepted.client_verified {
        return text(StatusCode::FORBIDDEN, "this hostname is served only through Cloudflare\n");
    }
    let client = client_addr(accepted, host, req.headers(), &cfg.cloudflare);
    let headers = req.headers_mut();
    for h in FORWARDING_HEADERS {
        headers.remove(*h);
    }
    if client == accepted.peer {
        // Not believed: nothing downstream should believe it either.
        headers.remove("cf-connecting-ip");
    }
    if let Ok(v) = HeaderValue::from_str(&client.ip().to_string()) {
        headers.insert(HeaderName::from_static("x-forwarded-for"), v);
    }
    headers.insert(HeaderName::from_static("x-forwarded-proto"), HeaderValue::from_static("https"));
    if let Ok(v) = HeaderValue::from_str(host_name) {
        headers.insert(HeaderName::from_static("x-forwarded-host"), v);
    }
    req.extensions_mut().insert(ConnectInfo(client));
    req.extensions_mut().insert(ViaEdge);
    req.extensions_mut().insert(roll_auth::FromOutside);
    let req = req.map(Body::new);
    match routes.target(host, req.uri(), req.headers()) {
        Target::Router(r) => r.oneshot(req).await.unwrap_or_else(|e| match e {}),
        Target::Prefixed(prefix, r) => {
            let (mut parts, body) = req.into_parts();
            let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str());
            match format!("{prefix}{pq}").parse::<Uri>() {
                Ok(uri) => parts.uri = uri,
                Err(_) => return text(StatusCode::BAD_REQUEST, "bad path\n"),
            }
            r.oneshot(Request::from_parts(parts, body)).await.unwrap_or_else(|e| match e {})
        }
        Target::Proxy(u) => u.forward(req).await,
        Target::NotFound => text(StatusCode::NOT_FOUND, "no such host\n"),
    }
}

/// A reverse proxy to an HTTP/1.1 server (`http://127.0.0.1:3000`), WebSockets included.
#[derive(Clone)]
pub struct Upstream {
    base: Arc<str>,
    client: Arc<Client<HttpConnector, Body>>,
}

impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Upstream").field(&self.base).finish()
    }
}

/// Hop-by-hop headers (RFC 9110 §7.6.1), not forwarded.
const HOP_HEADERS: &[&str] = &["connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "proxy-connection", "te", "trailer", "transfer-encoding", "upgrade"];

fn strip_hop_headers(h: &mut HeaderMap) {
    let listed: Vec<HeaderName> = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()).collect::<Vec<_>>())
        .filter_map(|n| HeaderName::from_bytes(n.as_bytes()).ok())
        .collect();
    for n in listed {
        h.remove(n);
    }
    for n in HOP_HEADERS {
        h.remove(*n);
    }
}

impl Upstream {
    pub fn new(base: &str) -> anyhow::Result<Self> {
        let base = base.trim_end_matches('/').to_string();
        let uri: Uri = base.parse().map_err(|_| anyhow::anyhow!("{base} isn't a URL"))?;
        anyhow::ensure!(uri.scheme_str() == Some("http") && uri.host().is_some(), "{base}: an upstream is http://host:port");
        // No Nagle on the hop to the upstream either: WebSockets pass through it.
        let mut connector = HttpConnector::new();
        connector.set_nodelay(true);
        let client = Client::builder(TokioExecutor::new()).pool_idle_timeout(Duration::from_secs(30)).build(connector);
        Ok(Self { base: base.into(), client: Arc::new(client) })
    }

    pub async fn forward(&self, mut req: Request<Body>) -> Response<Body> {
        let wants_upgrade = req.headers().get(header::CONNECTION).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")));
        let upgrade = req.headers().get(header::UPGRADE).cloned().filter(|_| wants_upgrade);
        let pq = req.uri().path_and_query().map_or("/", |p| p.as_str());
        match format!("{}{pq}", self.base).parse::<Uri>() {
            Ok(uri) => *req.uri_mut() = uri,
            Err(_) => return text(StatusCode::BAD_REQUEST, "bad path\n"),
        }
        // A request with no body that changes nothing can go again if its connection fails: the
        // upstream (the dashboard swapping builds) may close an idle pooled one just as it's used.
        let again = (upgrade.is_none() && matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS) && !req.headers().contains_key(header::CONTENT_LENGTH) && !req.headers().contains_key(header::TRANSFER_ENCODING))
            .then(|| {
                let mut r = Request::new(Body::empty());
                *r.method_mut() = req.method().clone();
                *r.uri_mut() = req.uri().clone();
                *r.version_mut() = req.version();
                *r.headers_mut() = req.headers().clone();
                r
            });
        strip_hop_headers(req.headers_mut());
        let client_side = upgrade.map(|u| {
            req.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
            req.headers_mut().insert(header::UPGRADE, u);
            hyper::upgrade::on(&mut req)
        });
        let mut resp = match self.client.request(req).await {
            Ok(r) => r,
            Err(e) => {
                let retried = match again {
                    Some(mut r) => {
                        debug!(upstream = %self.base, error = %e, "edge: upstream request failed; trying once more");
                        strip_hop_headers(r.headers_mut());
                        self.client.request(r).await
                    }
                    None => Err(e),
                };
                match retried {
                    Ok(r) => r,
                    Err(e) => {
                        debug!(upstream = %self.base, error = %e, "edge: upstream request failed");
                        return text(StatusCode::BAD_GATEWAY, "upstream unavailable\n");
                    }
                }
            }
        };
        if resp.status() == StatusCode::SWITCHING_PROTOCOLS {
            if let Some(client_side) = client_side {
                let upstream_side = hyper::upgrade::on(&mut resp);
                tokio::spawn(async move {
                    if let (Ok(c), Ok(u)) = tokio::join!(client_side, upstream_side) {
                        let _ = roll_net::both_ways::both_ways(&mut TokioIo::new(c), &mut TokioIo::new(u)).await;
                    }
                });
            }
        } else {
            strip_hop_headers(resp.headers_mut());
        }
        resp.map(Body::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a token an order is waiting on is answered, for any host; nothing else under the
    /// challenge path; everything else goes to HTTPS.
    #[test]
    fn the_plain_listener_answers_challenges_and_redirects_the_rest() {
        let challenges = Http01::new();
        challenges.put("tok-1_A", "tok-1_A.thumbprint");
        let req = |method: Method, path: &str| Request::builder().method(method).uri(path).header(header::HOST, "Shop.Example.com:80").body(()).unwrap();
        let r = plain(&req(Method::GET, "/.well-known/acme-challenge/tok-1_A"), &challenges);
        assert_eq!(r.status(), StatusCode::OK);
        for (m, p) in [(Method::GET, "/.well-known/acme-challenge/other"), (Method::GET, "/.well-known/acme-challenge/tok-1_A/x"), (Method::POST, "/.well-known/acme-challenge/tok-1_A"), (Method::GET, "/.well-known/acme-challenge/")] {
            assert_eq!(plain(&req(m, p), &challenges).status(), StatusCode::NOT_FOUND, "{p}");
        }
        let r = plain(&req(Method::GET, "/cart?x=1"), &challenges);
        assert_eq!(r.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(r.headers()[header::LOCATION], "https://shop.example.com/cart?x=1");
        let odd = Request::builder().uri("/").header(header::HOST, "evil.com@x").body(()).unwrap();
        assert_eq!(plain(&odd, &challenges).status(), StatusCode::BAD_REQUEST);
    }
}
