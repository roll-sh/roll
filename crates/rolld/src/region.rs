//! roll in several regions (docs/secrets/multi-region.md): the node's region settings, a read
//! region's forward to the home, and the home's beacon. Off unless `ROLL_REGION` is set: a single
//! node and a one-region fleet add no route, no layer and no work.
//!
//! - **At the home** (`ROLL_REGION` = `ROLL_HOME_REGION`): the `secrets:beacon` singleton bumps
//!   roll secrets' beacon every second, [`roll_region::BEACON_PATH`] answers its `seq` to a signed
//!   ask, and a hop a read region signed is taken with the client address it carries. A hop's
//!   signature never stands for the caller: the gate checks the caller's own credential again.
//! - **In a read region**: the system database is the region's replica, opened read-only for
//!   every product ([`code_sql::read_only_server`]); roll secrets serves what its table says is
//!   local while the node is fresh, and everything else goes to the home as it came
//!   ([`Forward`]). No other product runs there.
//!
//! The hops' key is derived from the deployment key (`roll_region::Keys`, where the reason is
//! written down): a region needs one.

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use clap::Args;
use roll_region::{ANSWER_MAX, BEACON_PATH, BODY_MAX, Keys, Served};
use std::sync::Arc;
use std::time::Duration;

/// A forward that can't connect within this answers 503 `home_unreachable` (4.7).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// …nor one the home doesn't answer within this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// The beacon's ask is small and asked every second: it gives up sooner.
const BEACON_TIMEOUT: Duration = Duration::from_secs(2);
/// The beacon's answer is a few bytes.
const BEACON_MAX: usize = 4096;

#[derive(Args, Clone, Default)]
pub struct RegionArgs {
    /// This node's region (docs/secrets/multi-region.md). Unset: one region, and nothing of
    /// regions runs.
    #[arg(id = "roll_region", long = "region", env = "ROLL_REGION")]
    pub region: Option<String>,
    /// The home region: the one region that writes.
    #[arg(id = "roll_home_region", long = "home-region", env = "ROLL_HOME_REGION")]
    pub home: Option<String>,
    /// Every region, comma-separated `name=https://internal-url`: where the other regions' nodes
    /// reach that region's API over the link between regions (the home's is the one forwarded to).
    #[arg(id = "roll_regions", long = "regions", env = "ROLL_REGIONS")]
    pub regions: Option<String>,
}

/// The region settings, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// This node's region.
    pub me: String,
    pub home: String,
    /// Where the home's API is reached (no trailing `/`).
    pub home_url: String,
}

impl Settings {
    /// `None` without `ROLL_REGION`; an error for settings that don't make one deployment.
    pub fn resolve(a: &RegionArgs) -> anyhow::Result<Option<Settings>> {
        let given = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let (me, home, list) = (given(&a.region), given(&a.home), given(&a.regions));
        let Some(me) = me else {
            anyhow::ensure!(home.is_none() && list.is_none(), "ROLL_HOME_REGION and ROLL_REGIONS need ROLL_REGION, this node's region");
            return Ok(None);
        };
        let home = home.ok_or_else(|| anyhow::anyhow!("ROLL_REGION needs ROLL_HOME_REGION: the region that writes"))?;
        let list = list.ok_or_else(|| anyhow::anyhow!("ROLL_REGION needs ROLL_REGIONS: name=https://internal-url for each region"))?;
        let mut regions: Vec<(String, String)> = Vec::new();
        for entry in list.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let (name, url) = entry.split_once('=').ok_or_else(|| anyhow::anyhow!("ROLL_REGIONS: {entry:?} isn't name=url"))?;
            let (name, url) = (name.trim(), url.trim().trim_end_matches('/'));
            anyhow::ensure!(name_ok(name), "ROLL_REGIONS: {name:?} isn't a region name (letters, digits and -)");
            anyhow::ensure!(!regions.iter().any(|(n, _)| n == name), "ROLL_REGIONS names {name} twice");
            check_url(url).map_err(|why| anyhow::anyhow!("ROLL_REGIONS: {name}'s URL {why}"))?;
            regions.push((name.to_string(), url.to_string()));
        }
        for (what, name) in [("ROLL_REGION", &me), ("ROLL_HOME_REGION", &home)] {
            anyhow::ensure!(regions.iter().any(|(n, _)| n == name), "{what} is {name}, which ROLL_REGIONS doesn't list");
        }
        let home_url = regions.iter().find(|(n, _)| *n == home).map(|(_, u)| u.clone()).expect("checked above");
        Ok(Some(Settings { me, home, home_url }))
    }

    pub fn is_home(&self) -> bool {
        self.me == self.home
    }
}

fn name_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A region's internal URL: `https://host[:port]`, or `http://` to a loopback host (a test, a
/// node beside its home). A forward carries callers' credentials: never in the clear between
/// regions. Nothing past the authority: the forward appends the request's own path.
fn check_url(url: &str) -> Result<(), String> {
    let (scheme, rest) = url.split_once("://").ok_or("has no scheme")?;
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return Err("must be scheme://host[:port], nothing after it".into());
    }
    let host = rest.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(rest, |(h, _)| h);
    let loopback = host == "localhost" || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    match scheme {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err("must be https (a forward carries callers' credentials); http only to a loopback host".into()),
        _ => Err(format!("has the scheme {scheme}: https only")),
    }
}

/// Whether this node is in a read region (settings already checked by [`Settings::resolve`]).
pub fn read_region(a: &RegionArgs) -> bool {
    Settings::resolve(a).ok().flatten().is_some_and(|s| !s.is_home())
}

/// A read region runs roll secrets alone (and the access, accounts and workspace stores its reads
/// check): every other product stays in the home.
pub fn read_region_products(named: bool) -> anyhow::Result<crate::products::Products> {
    anyhow::ensure!(!named, "a read region (ROLL_REGION isn't ROLL_HOME_REGION) runs roll secrets alone: unset ROLL_PRODUCTS and the --no-<product> and --<product>-only switches");
    Ok(crate::products::Products::from_iter([]))
}

/// Where a read region answers a request: `/v1/info` always here; roll secrets by its table;
/// everything else at the home.
pub fn served(method: &Method, path: &str) -> Served {
    if path == "/v1/info" {
        return Served::Always;
    }
    if path.strip_prefix("/v1/secrets").is_some_and(|rest| rest.is_empty() || rest.starts_with('/')) {
        return roll_secrets::region::served(method, path);
    }
    Served::Home
}

/// A read region's way to the home: signed HTTPS to the home's internal URL from the operator's
/// settings, no redirects, bounded both ways, timed out. Logs no path, query, header or body.
pub struct Forward {
    http: reqwest::Client,
    me: String,
    home_url: String,
    keys: Keys,
}

impl Forward {
    pub fn new(settings: &Settings, keys: Keys) -> anyhow::Result<Forward> {
        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(CONNECT_TIMEOUT).timeout(ANSWER_TIMEOUT).no_proxy().build()?;
        Ok(Forward { http, me: settings.me.clone(), home_url: settings.home_url.clone(), keys })
    }
}

/// Headers that belong to one connection, not to the request or answer (RFC 9110, 7.6.1), plus
/// what the client computes again (`host`, `content-length`).
fn hop_by_hop(name: &str) -> bool {
    matches!(name, "connection" | "keep-alive" | "proxy-authenticate" | "proxy-authorization" | "proxy-connection" | "te" | "trailer" | "transfer-encoding" | "upgrade" | "host" | "content-length")
}

/// What's read of an answer, at most `max` bytes.
async fn bounded(mut r: reqwest::Response, max: usize) -> Result<Bytes, String> {
    if r.content_length().is_some_and(|n| n > max as u64) {
        return Err(format!("the home's answer is over {max} bytes"));
    }
    let mut out = bytes::BytesMut::new();
    while let Some(chunk) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
        if out.len() + chunk.len() > max {
            return Err(format!("the home's answer is over {max} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.freeze())
}

#[async_trait::async_trait]
impl roll_region::Home for Forward {
    async fn forward(&self, req: Request<Bytes>, client: Option<String>) -> Result<Response, String> {
        let (parts, body) = req.into_parts();
        let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
        let mut headers = HeaderMap::new();
        for (k, v) in &parts.headers {
            if !hop_by_hop(k.as_str()) {
                headers.append(k.clone(), v.clone());
            }
        }
        headers.extend(self.keys.sign(&self.me, &parts.method, &pq, client.as_deref(), &body));
        let r = self.http.request(parts.method, format!("{}{pq}", self.home_url)).headers(headers).body(body).send().await.map_err(|e| e.without_url().to_string())?;
        let (status, theirs) = (r.status(), r.headers().clone());
        let body = bounded(r, ANSWER_MAX).await?;
        let mut answer = Response::new(Body::from(body));
        *answer.status_mut() = status;
        for (k, v) in &theirs {
            if !hop_by_hop(k.as_str()) {
                answer.headers_mut().append(k.clone(), v.clone());
            }
        }
        Ok(answer)
    }

    async fn beacon(&self) -> Result<u64, String> {
        let headers = self.keys.sign(&self.me, &Method::GET, BEACON_PATH, None, b"");
        let r = self.http.get(format!("{}{BEACON_PATH}", self.home_url)).headers(headers).timeout(BEACON_TIMEOUT).send().await.map_err(|e| e.without_url().to_string())?;
        if r.status() != StatusCode::OK {
            return Err(format!("the home's beacon answered {}", r.status()));
        }
        let body: serde_json::Value = serde_json::from_slice(&bounded(r, BEACON_MAX).await?).map_err(|e| format!("the home's beacon: {e}"))?;
        body["seq"].as_u64().ok_or_else(|| "the home's beacon named no seq".to_string())
    }
}

/// On a request whose hop from a read region checked out (the beacon asks for it).
#[derive(Clone, Copy, Debug)]
struct FromRegion;

/// The home: hops other regions signed are checked before anything else sees them; one that
/// doesn't check out is refused. A good one's client address becomes the request's (the gate
/// and the audit log see the caller's, not the read region's node's); nothing else about the
/// caller is taken from it.
pub fn accept_hops(router: Router, keys: Keys) -> Router {
    router.layer(axum::middleware::from_fn_with_state(Arc::new(keys), accept_hop))
}

async fn accept_hop(State(keys): State<Arc<Keys>>, req: Request, next: Next) -> Response {
    if !roll_region::carries(req.headers()) {
        return next.run(req).await;
    }
    let (mut parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, BODY_MAX).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, axum::Json(serde_json::json!({ "error": "the request body is larger than a region forwards", "code": "too_large" }))).into_response();
    };
    let pq = parts.uri.path_and_query().map_or("/", |p| p.as_str()).to_string();
    let verified = match keys.verify(&parts.headers, &parts.method, &pq, &body) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "a hop from another region didn't check out");
            return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "error": "this hop from another region isn't signed by this deployment", "code": "bad_hop" }))).into_response();
        }
    };
    if let Some(ip) = verified.client.as_deref().and_then(|c| c.parse::<std::net::IpAddr>().ok()) {
        parts.extensions.insert(roll_auth::ClientIp(ip));
        parts.extensions.insert(axum::extract::ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    }
    let ours: Vec<_> = parts.headers.keys().filter(|k| k.as_str().starts_with("x-roll-region-")).cloned().collect();
    for k in ours {
        parts.headers.remove(k);
    }
    parts.extensions.insert(FromRegion);
    next.run(Request::from_parts(parts, Body::from(body))).await
}

/// The home's beacon route: its `seq`, to a read region's signed ask only (a hop `accept_hops`
/// verified). `/internal`: the gate leaves it to the handler, as every signed hop between nodes.
pub fn beacon_routes(secrets: Arc<roll_secrets::Secrets>, me: String) -> Router {
    Router::new().route(BEACON_PATH, axum::routing::get(beacon)).with_state((secrets, Arc::new(me)))
}

async fn beacon(State((secrets, me)): State<(Arc<roll_secrets::Secrets>, Arc<String>)>, from: Option<axum::Extension<FromRegion>>) -> Response {
    if from.is_none() {
        return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "error": "only another region's signed ask", "code": "bad_hop" }))).into_response();
    }
    match tokio::task::spawn_blocking(move || secrets.beacon()).await {
        Ok(Ok(seq)) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(serde_json::json!({ "region": *me, "seq": seq }))).into_response(),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "reading the beacon");
            (StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({ "error": "the beacon can't be read", "code": "unavailable" }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

/// The home's `secrets:beacon` singleton: one beat a second, on whichever node holds it.
pub fn beat(secrets: Arc<roll_secrets::Secrets>, cluster: Arc<roll_cluster::Cluster>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(roll_region::POLL_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let (s, c) = (secrets.clone(), cluster.clone());
            let r = tokio::task::spawn_blocking(move || c.singleton("secrets:beacon").then(|| s.beacon_beat()).transpose()).await;
            if let Ok(Err(e)) = r {
                tracing::warn!(error = %e, "the region beacon's beat");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(region: &str, home: &str, regions: &str) -> RegionArgs {
        let s = |v: &str| (!v.is_empty()).then(|| v.to_string());
        RegionArgs { region: s(region), home: s(home), regions: s(regions) }
    }

    #[test]
    fn region_settings_are_off_by_default_and_checked_when_on() {
        assert_eq!(Settings::resolve(&RegionArgs::default()).unwrap(), None);
        let list = "us-east-1=https://home.internal:8080/, us-west-2=https://west.internal";
        let home = Settings::resolve(&args("us-east-1", "us-east-1", list)).unwrap().unwrap();
        assert!(home.is_home());
        let read = Settings::resolve(&args("us-west-2", "us-east-1", list)).unwrap().unwrap();
        assert_eq!((read.is_home(), read.home_url.as_str()), (false, "https://home.internal:8080"));
        for (region, home, regions) in [
            ("", "us-east-1", ""),
            ("us-west-2", "", list),
            ("us-west-2", "us-east-1", ""),
            ("eu-west-1", "us-east-1", list),
            ("us-west-2", "us-east-1", "us-east-1=https://h,us-west-2=https://w,us-east-1=https://x"),
            ("us-west-2", "us-east-1", "us-east-1=http://home.internal,us-west-2=https://w"),
            ("us-west-2", "us-east-1", "us-east-1=https://home.internal/v1,us-west-2=https://w"),
            ("us-west-2", "us-east-1", "us-east-1=https://user@home.internal,us-west-2=https://w"),
            ("us west", "us-east-1", "us west=https://w,us-east-1=https://h"),
        ] {
            assert!(Settings::resolve(&args(region, home, regions)).is_err(), "{region} {home} {regions}");
        }
        assert!(Settings::resolve(&args("b", "a", "a=http://127.0.0.1:5000,b=http://[::1]:5001")).is_ok(), "http to loopback");
    }

    #[test]
    fn a_read_region_answers_info_here_secrets_by_their_table_and_the_rest_at_home() {
        assert_eq!(served(&Method::GET, "/v1/info"), Served::Always);
        assert_eq!(served(&Method::GET, "/v1/secrets/projects/p/environments"), Served::Local);
        assert_eq!(served(&Method::POST, "/v1/secrets/projects/p/environments"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/secretsx"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/access/tokens"), Served::Home);
        assert_eq!(served(&Method::GET, "/v1/accounts/me"), Served::Home);
    }
}
