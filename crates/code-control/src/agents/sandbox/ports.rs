//! A sandbox's previews (docs/code/agents.md, "Previews"): what listens on a port of a sandbox,
//! opened in a browser at `https://sbx-<machine>-<port>.<domain>`. The sandbox opens no port to
//! the internet: the relay carries each request over the link its daemon keeps open
//! ([`super::super::tunnel::open_local`]).
//!
//! - **Routing** is by hostname alone: the machine and the port are in it. In a cluster the
//!   request then runs where the owner's agents are (lease `agents:<owner id>`).
//! - **Who gets in**: people signed in to roll who manage the sandbox's owner (who see its
//!   sandboxes in roll), unless one of them shared that port with anyone who has the address (`public_ports`). A preview's host never
//!   sees roll's session: a page load without one of its own goes to roll's dashboard
//!   (`/dashboard/agents/visit`), which asks for a one-use ticket as the person ([`visit`]); the
//!   preview's host trades it ([`VISIT`]) for a host-only cookie. Tickets and sessions are kept by
//!   their SHA-256. A session ends with the roll session that made it, and when its person leaves
//!   the owner: asked again every [`RECHECK`].
//! - **The app thinks it's on localhost**: `Host`, `Origin` and `Referer` say
//!   `http://localhost:<port>`, and a redirect or an allowed origin that names it comes back as
//!   the preview's address, so dev servers need no setting for it.
//! - **Sleep**: opening a page wakes a sandbox and keeps it up; a page left open doesn't for more
//!   than [`PAGE_COUNTS`] ([`One::counts`]), nor does the socket its live reload holds.

use super::super::store::{self as machines, MachineRow};
use super::super::tunnel::{self, Local, OpenError};
use crate::api::Via;
use crate::{Caller, Code, Error, Result, hash_token};
use agent_proto::tunnel::UNKNOWN_TARGET;
use agent_proto::{SandboxStatus, TunnelTarget};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use code_sql::{OptionalExtension, params};
use hyper::client::conn::http1::SendRequest;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// What every preview's label starts with. Buckets never do (`s3_store::validate`), and the CDN
/// hands these hosts to the origin untouched.
pub const PREFIX: &str = "sbx-";
/// Where a ticket comes back to on the preview's own host.
const VISIT: &str = "/__roll/visit";
const TICKET_MS: i64 = 60_000;
const SESSION_S: i64 = 12 * 3600;
/// How long a session that was let in goes before it's asked about again.
const RECHECK: Duration = Duration::from_secs(5);
/// Requests one sandbox answers at once; the rest wait their turn, at most [`TURN`].
const REQUESTS: usize = 40;
const TURN: Duration = Duration::from_secs(30);
/// WebSockets one sandbox holds.
const SOCKETS: usize = 32;
/// Connections kept for the next request, and for how long: under the five seconds after which
/// Node closes them itself.
const KEPT: usize = 16;
const KEEP: Duration = Duration::from_secs(4);
/// How long after it was last opened what a page asks for by itself still counts as someone using
/// the sandbox.
const PAGE_COUNTS: Duration = Duration::from_secs(3600);
/// Ports one sandbox may share with anyone.
const MAX_PUBLIC: usize = 32;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_sandbox_visits (
    -- SHA-256 of the ticket or of the session cookie.
    hash TEXT PRIMARY KEY,
    -- ticket | session
    kind TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    port INTEGER NOT NULL,
    -- Who: their roll code owner (own_…), or 'admin'.
    person TEXT NOT NULL,
    -- Their account (usr_…) and the roll session they were signed in with (ses_…); empty on a
    -- server without accounts.
    account TEXT NOT NULL,
    login TEXT NOT NULL,
    -- A ticket's: SHA-256 of the cookie of the browser it was asked for in.
    binding TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_sandbox_visits_expires ON agent_sandbox_visits (expires_at);
"#;

/// A preview's address: which machine, which port.
#[derive(Clone, Debug, PartialEq, Eq)]
struct At {
    machine: String,
    port: u16,
}

/// The domain previews are under, from `Config::sandbox_preview_url` (`https://roll.site`).
struct Domain {
    scheme: String,
    host: String,
    /// `:7070` where the address names a port.
    port: String,
}

impl Domain {
    fn of(code: &Code) -> Option<Domain> {
        let u = url::Url::parse(code.config.sandbox_preview_url.as_deref()?).ok()?;
        Some(Domain { scheme: u.scheme().into(), host: u.host_str()?.to_ascii_lowercase(), port: u.port().map(|p| format!(":{p}")).unwrap_or_default() })
    }

    fn origin(&self, at: &At) -> String {
        format!("{}://{}{}.{}{}", self.scheme, PREFIX, label(&at.machine, &at.port.to_string()), self.host, self.port)
    }

    fn secure(&self) -> bool {
        self.scheme == "https"
    }

    /// A cookie of roll's on a preview's host: `__Host-` where the browser holds it to that, so
    /// no other host under the domain can set it.
    fn cookie(&self, name: &str) -> String {
        if self.secure() { format!("__Host-{name}") } else { name.to_string() }
    }

    /// What `host` (a `Host` header, or a URL's host) names, if it's a preview's: `Some(None)` for
    /// one that names no port or machine.
    fn at(&self, host: &str) -> Option<Option<At>> {
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let rest = host.strip_suffix(&self.host)?.strip_suffix('.')?.strip_prefix(PREFIX)?;
        Some(rest.rsplit_once('-').and_then(|(machine, port)| {
            let named = !machine.is_empty() && machine.len() <= 40 && machine.bytes().all(|b| b.is_ascii_alphanumeric());
            let port = port.parse::<u16>().ok().filter(|p| *p != 0 && p.to_string() == port)?;
            named.then(|| At { machine: format!("mch_{machine}"), port })
        }))
    }

    /// `v` (an origin or a URL at one of `machine`'s previews) as the app there knows it.
    fn local(&self, machine: &str, v: &str) -> Option<String> {
        let (scheme, rest) = v.split_once("://")?;
        let (host, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let at = self.at(host)??;
        (scheme == self.scheme && at.machine == machine).then(|| format!("http://localhost:{}{path}", at.port))
    }

    /// `v` (an origin or a URL at `localhost`) as the browser knows it.
    fn public(&self, machine: &str, v: &str) -> Option<String> {
        let rest = v.strip_prefix("http://").or_else(|| v.strip_prefix("https://"))?;
        let (host, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        let (name, port) = host.rsplit_once(':')?;
        let port = port.parse().ok().filter(|p| *p != 0)?;
        matches!(name, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]").then(|| format!("{}{path}", self.origin(&At { machine: machine.into(), port })))
    }
}

fn label(machine: &str, port: &str) -> String {
    format!("{}-{port}", machine.strip_prefix("mch_").unwrap_or(machine))
}

impl Code {
    /// Where `machine`'s ports open, with `{port}` for the port (`SandboxInfo.preview`).
    pub(crate) fn preview_address(&self, machine: &str) -> Option<String> {
        let d = Domain::of(self)?;
        Some(format!("{}://{PREFIX}{}.{}{}", d.scheme, label(machine, "{port}"), d.host, d.port))
    }
}

/// Previews' live state on this node.
#[derive(Default)]
pub(crate) struct Previews {
    at: Mutex<HashMap<String, Arc<One>>>,
    /// Sessions let in lately, by hash: who asked, and when.
    let_in: Mutex<HashMap<String, (At, Instant)>>,
    next: AtomicU64,
}

/// One sandbox's.
struct One {
    requests: Arc<Semaphore>,
    sockets: Arc<Semaphore>,
    kept: Mutex<Vec<Kept>>,
    /// When someone last opened a page there.
    opened: Mutex<Option<Instant>>,
}

/// A connection to the app that waits for its next request.
struct Kept {
    id: u64,
    port: u16,
    /// The machine's link it goes over.
    conn: u64,
    sender: SendRequest<Body>,
}

impl Previews {
    fn one(&self, machine: &str) -> Arc<One> {
        let mut at = self.at.lock();
        if at.len() > 1024 {
            at.retain(|_, o| Arc::strong_count(o) > 1 || !o.kept.lock().is_empty() || o.opened.lock().is_some_and(|t| t.elapsed() < PAGE_COUNTS));
        }
        at.entry(machine.to_string())
            .or_insert_with(|| Arc::new(One { requests: Arc::new(Semaphore::new(REQUESTS)), sockets: Arc::new(Semaphore::new(SOCKETS)), kept: Mutex::default(), opened: Mutex::default() }))
            .clone()
    }
}

impl One {
    /// Whether `req` is someone using the sandbox: it wakes for them, and stays up. A page they
    /// opened is; so is what isn't a browser (a webhook, `curl`), and what a page they opened in
    /// the last [`PAGE_COUNTS`] asks for. A page reloading itself isn't, nor is a WebSocket: a tab
    /// left open would keep the sandbox running, and charged for, forever.
    fn counts(&self, h: &HeaderMap, upgrade: bool) -> bool {
        let is = |name: &str, v: &str| h.get(name).is_some_and(|x| x.as_bytes() == v.as_bytes());
        if upgrade {
            return false;
        }
        if !h.contains_key("sec-fetch-mode") {
            return true;
        }
        if is("sec-fetch-mode", "navigate") {
            let theirs = is("sec-fetch-user", "?1") || !is("sec-fetch-site", "same-origin");
            if theirs {
                *self.opened.lock() = Some(Instant::now());
            }
            return theirs;
        }
        self.opened.lock().is_some_and(|t| t.elapsed() < PAGE_COUNTS)
    }

    /// A connection kept for `port` on the link `conn`.
    fn take(&self, port: u16, conn: Option<u64>) -> Option<SendRequest<Body>> {
        let mut kept = self.kept.lock();
        kept.retain(|k| !k.sender.is_closed() && Some(k.conn) == conn);
        let i = kept.iter().rposition(|k| k.port == port && k.sender.is_ready())?;
        Some(kept.swap_remove(i).sender)
    }
}

/// rolld's layer, in front of its gate (who may open a preview is decided here): requests for a
/// preview's host are served here; every other request goes on.
pub async fn route(State(code): State<Arc<Code>>, req: Request, next: Next) -> Response {
    let named = Domain::of(&code).and_then(|d| {
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).or_else(|| req.uri().host())?;
        let at = d.at(host)?;
        Some((d, at))
    });
    let Some((domain, at)) = named else { return next.run(req).await };
    if let Some(no) = roll_cluster::kept_for_nodes(&req) {
        return no;
    }
    let started = Instant::now();
    let r = serve(code, domain, at, req).await;
    // Never the host, the path or a header: they name the sandbox and what's on it.
    tracing::info!(target: "roll::sandbox_previews", status = r.status().as_u16(), ms = started.elapsed().as_millis() as u64, "sandbox preview request");
    r
}

/// The sandbox machine `at` names, while it's there.
fn sandbox_at(code: &Code, at: &At) -> Result<Option<MachineRow>> {
    Ok(machines::machine(code.db.sql(), &at.machine)?.filter(|m| !m.revoked && m.sandbox.is_some()))
}

async fn serve(code: Arc<Code>, domain: Domain, at: Option<At>, req: Request) -> Response {
    let nothing = || page(StatusCode::NOT_FOUND, "Nothing here", "<p>This address opens what runs on a roll sandbox, and there's no such sandbox.</p>");
    let Some(at) = at else { return nothing() };
    let m = match sandbox_at(&code, &at) {
        Ok(Some(m)) => m,
        Ok(None) => return nothing(),
        Err(e) => return failed(&e),
    };
    match code.cluster().cloned() {
        Some(cluster) if req.extensions().get::<roll_cluster::Forwarded>().is_none() => {
            let lease = format!("{}{}", crate::cluster::AGENTS_KEY, m.owner_id);
            let (c, grace) = (code.clone(), crate::cluster::grace(&cluster));
            let moving = || page(StatusCode::SERVICE_UNAVAILABLE, "Try again", "<p>roll is moving this sandbox's connection to another server.</p>");
            let on_owner = move |req, guard| async move { crate::cluster::hold_briefly(here(&c, &domain, &at, m, req), guard, grace, Default::default()).await.unwrap_or_else(moving) };
            cluster.dispatch(&lease, req, on_owner).await
        }
        _ => here(&code, &domain, &at, m, req).await,
    }
}

fn failed(e: &Error) -> Response {
    tracing::warn!(error = %e, "a sandbox's preview");
    page(StatusCode::SERVICE_UNAVAILABLE, "Try again", "<p>roll couldn't look this address up.</p>")
}

/// On the node the owner's agents are on.
async fn here(code: &Arc<Code>, domain: &Domain, at: &At, m: MachineRow, req: Request) -> Response {
    if req.uri().path() == VISIT {
        return land(code, domain, at, &req);
    }
    let public = m.sandbox.as_ref().is_some_and(|s| s.public_ports.contains(&at.port));
    if !public {
        match cookie(req.headers(), &domain.cookie(SESSION)).map(|t| let_in(code, &m, at, &t)) {
            Some(Ok(true)) => {}
            Some(Err(e)) => return failed(&e),
            _ => return sign_in(code, domain, at, &req),
        }
        if foreign(domain, at, req.headers()) {
            return page(StatusCode::FORBIDDEN, "Not from here", "<p>Another site asked for this. Open the page itself.</p>");
        }
    }
    carry(code, domain, at, m, req).await
}

const SESSION: &str = "roll_sandbox";
const STATE: &str = "roll_sandbox_state";

fn cookie(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix(name)?.strip_prefix('=').map(str::to_string)).filter(|v| !v.is_empty())
}

/// Whether another site's page sent this with the visitor's cookie: every sandbox and site under
/// the domain is the same site to a browser, so `SameSite` alone doesn't tell them apart. Coming
/// here by a link is fine.
fn foreign(domain: &Domain, at: &At, h: &HeaderMap) -> bool {
    let text = |n: &str| h.get(n).and_then(|v| v.to_str().ok());
    if let Some(o) = text("origin").filter(|o| *o != "null") {
        return domain.local(&at.machine, o).is_none();
    }
    matches!(text("sec-fetch-site"), Some("same-site" | "cross-site")) && text("sec-fetch-mode") != Some("navigate")
}

/// Whether the session `token` may open `at` now.
fn let_in(code: &Code, m: &MachineRow, at: &At, token: &str) -> Result<bool> {
    let hash = hash_token(token);
    let seen = &code.agents.previews.let_in;
    if seen.lock().get(&hash).is_some_and(|(a, t)| a == at && t.elapsed() < RECHECK) {
        return Ok(true);
    }
    let found: Option<(String, String, String)> = code
        .db
        .sql()
        .query_row(
            "SELECT person, account, login FROM agent_sandbox_visits WHERE hash = ? AND kind = 'session' AND machine_id = ? AND port = ? AND expires_at > ?",
            params![hash, at.machine, at.port as i64, code_sql::now_ms()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((person, account, login)) = found else { return Ok(false) };
    use agent_proto::GatewayRole::{Admin, Owner};
    let manages = matches!(super::super::gateway_people::role_now(code, &m.owner_id, &person)?, Some(Owner | Admin));
    let live = || match code.org_reach.get() {
        Some(r) if !login.is_empty() => r.login_live(&account, &login, person == "admin").map_err(Error::Unavailable),
        _ => Ok(true),
    };
    if !manages || !live()? {
        code.db.sql().execute("DELETE FROM agent_sandbox_visits WHERE hash = ?", [&hash])?;
        return Ok(false);
    }
    let mut seen = seen.lock();
    if seen.len() > 4096 {
        seen.retain(|_, (_, t)| t.elapsed() < RECHECK);
    }
    seen.insert(hash, (at.clone(), Instant::now()));
    Ok(true)
}

/// 192 random bits, in hex.
fn new_secret() -> String {
    let mut b = [0u8; 24];
    roll_crypto::random(&mut b);
    hex::encode(b)
}

fn encode(v: &str) -> String {
    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn set_cookie(domain: &Domain, name: &str, value: &str, max_age_s: i64) -> HeaderValue {
    let secure = if domain.secure() { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_s}{secure}", domain.cookie(name))).unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// Nobody the preview knows: a page load goes to roll's dashboard and comes back with a ticket;
/// anything else is told it needs one.
fn sign_in(code: &Code, domain: &Domain, at: &At, req: &Request) -> Response {
    let page_load = matches!(*req.method(), Method::GET | Method::HEAD) && req.headers().get(header::ACCEPT).and_then(|a| a.to_str().ok()).is_some_and(|a| a.contains("text/html"));
    if !page_load {
        return page(StatusCode::UNAUTHORIZED, "Sign in to open this", "<p>Only people of this sandbox's owner can open it, signed in to roll. Open the page in a browser.</p>");
    }
    // The browser this began in: its ticket opens nothing anywhere else.
    let state = new_secret();
    let to = format!("{}{}", domain.origin(at), req.uri().path_and_query().map_or("/", |p| p.as_str()));
    let url = format!("{}/dashboard/agents/visit?to={}&state={}", code.config.web_url.trim_end_matches('/'), encode(&to), hash_token(&state));
    let Ok(url) = HeaderValue::from_str(&url) else { return page(StatusCode::BAD_REQUEST, "Bad address", "<p>This address can't be opened.</p>") };
    let mut r = (StatusCode::FOUND, [(header::LOCATION, url), (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))]).into_response();
    r.headers_mut().append(header::SET_COOKIE, set_cookie(domain, STATE, &state, 600));
    r
}

#[derive(Deserialize)]
pub(super) struct VisitBody {
    to: String,
    state: String,
}

/// `POST /v1/code/sandboxes/visit {to, state}`, as a person signed in to roll: a one-use ticket to
/// `to`, a page of a sandbox's preview, as the URL that opens it. `state` is the one its preview
/// sent the browser here with.
pub(super) async fn visit(State(code): State<Arc<Code>>, caller: Caller, via: Via, user: Option<Extension<roll_auth::SignedIn>>, Json(b): Json<VisitBody>) -> Result<Json<Value>> {
    let user = user.map(|Extension(u)| u);
    let person = match (&via, &caller) {
        (Via::Session, Caller::Owner { id, .. }) => id.clone(),
        // The operator's own token too: a server without accounts.
        (Via::Session | Via::Bearer, Caller::Admin) => "admin".into(),
        (_, Caller::Anonymous) => return Err(Error::Unauthorized),
        _ => return Err(Error::Forbidden("Opening a preview is for a person signed in to roll, not a token.".into())),
    };
    if b.state.len() != 64 || !b.state.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::Invalid("state is the one the preview sent here with: open the page again".into()));
    }
    let domain = Domain::of(&code).ok_or_else(|| Error::Unavailable("sandboxes' previews aren't set up on this server".into()))?;
    let uri: Uri = b.to.parse().map_err(|_| Error::Invalid("to is the URL of the page to open".into()))?;
    let at = uri.host().and_then(|h| domain.at(h)).flatten().ok_or_else(|| Error::Invalid("to isn't a sandbox's preview".into()))?;
    let gone = || Error::NotFound("this sandbox".into());
    let m = sandbox_at(&code, &at)?.ok_or_else(gone)?;
    if !Code::manages(&caller, &m.owner_id) {
        return Err(gone());
    }
    let (account, login) = user.filter(|_| via == Via::Session).map_or_else(Default::default, |u| (u.user, u.session));
    let ticket = format!("rlv_{}", new_secret());
    put(&code, &hash_token(&ticket), "ticket", &at, &person, &account, &login, &b.state.to_ascii_lowercase(), TICKET_MS)?;
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    // Its own address, never `to`'s scheme or port.
    Ok(Json(json!({ "url": format!("{}{VISIT}?ticket={ticket}&to={}", domain.origin(&at), encode(path)) })))
}

#[allow(clippy::too_many_arguments)]
fn put(code: &Code, hash: &str, kind: &str, at: &At, person: &str, account: &str, login: &str, binding: &str, for_ms: i64) -> Result<()> {
    let now = code_sql::now_ms();
    code.db.sql().write(|c| {
        c.execute("DELETE FROM agent_sandbox_visits WHERE expires_at < ?", [now])?;
        c.execute(
            "INSERT INTO agent_sandbox_visits (hash, kind, machine_id, port, person, account, login, binding, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![hash, kind, at.machine, at.port as i64, person, account, login, binding, now + for_ms],
        )
        .map(drop)
    })?;
    Ok(())
}

/// A path to send someone on to on the same host: one leading slash and nothing a browser reads
/// as another host's (`//host`, `/\host`, a tab between them).
fn local_path(p: &str) -> String {
    let p: String = p.chars().filter(|c| !c.is_control()).map(|c| if c == '\\' { '/' } else { c }).collect();
    format!("/{}", p.trim_start_matches('/'))
}

/// [`VISIT`]: the ticket traded for a session of this host's, then on to the page.
fn land(code: &Code, domain: &Domain, at: &At, req: &Request) -> Response {
    let of = |name: &str| {
        req.uri().query().unwrap_or_default().split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('=')).map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
    };
    let expired = || page(StatusCode::UNAUTHORIZED, "This link has expired", "<p>Open the page again, in the browser you started in. <a href=\"/\">Open it</a></p>");
    let (Some(ticket), Some(state)) = (of("ticket"), cookie(req.headers(), &domain.cookie(STATE))) else { return expired() };
    let hash = hash_token(&ticket);
    let taken: code_sql::Result<_> = code.db.sql().write(|c| {
        let found: Option<(String, String, String)> = c
            .query_row(
                "SELECT person, account, login FROM agent_sandbox_visits WHERE hash = ? AND kind = 'ticket' AND machine_id = ? AND port = ? AND binding = ? AND expires_at > ?",
                params![hash, at.machine, at.port as i64, hash_token(&state), code_sql::now_ms()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if c.execute("DELETE FROM agent_sandbox_visits WHERE hash = ?", [&hash])? == 0 { Ok(None) } else { Ok(found) }
    });
    let (person, account, login) = match taken {
        Ok(Some(t)) => t,
        Ok(None) => return expired(),
        Err(e) => return failed(&e.into()),
    };
    let session = format!("rls_{}", new_secret());
    if let Err(e) = put(code, &hash_token(&session), "session", at, &person, &account, &login, "", SESSION_S * 1000) {
        return failed(&e);
    }
    let Ok(to) = HeaderValue::from_str(&local_path(&of("to").unwrap_or_default())) else { return expired() };
    let mut r = (StatusCode::FOUND, [(header::LOCATION, to), (header::CACHE_CONTROL, HeaderValue::from_static("no-store")), (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"))]).into_response();
    r.headers_mut().append(header::SET_COOKIE, set_cookie(domain, SESSION, &session, SESSION_S));
    r.headers_mut().append(header::SET_COOKIE, set_cookie(domain, STATE, "", 0));
    r
}

/// Headers that never go on, either way: what belongs to one connection, and roll's own.
fn dropped(name: &str) -> bool {
    matches!(name, "connection" | "keep-alive" | "proxy-connection" | "proxy-authorization" | "proxy-authenticate" | "te" | "trailer" | "transfer-encoding" | "upgrade") || name.starts_with("x-roll-")
}

/// What proxies add on the way in: the app reads it's on localhost, from its `Host` alone.
fn from_proxies(name: &str) -> bool {
    matches!(name, "host" | "forwarded" | "x-real-ip" | "true-client-ip" | "cdn-loop") || name.starts_with("x-forwarded-") || name.starts_with("cf-")
}

/// The request as the app gets it.
fn inward(domain: &Domain, at: &At, req: Request, upgrade: bool) -> std::result::Result<axum::http::Request<Body>, axum::http::Error> {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let mut out = axum::http::Request::builder().method(parts.method).uri(path).header(header::HOST, format!("localhost:{}", at.port));
    let ours = [domain.cookie(SESSION), domain.cookie(STATE)];
    for (name, value) in &parts.headers {
        if dropped(name.as_str()) || from_proxies(name.as_str()) {
            continue;
        }
        let rewritten = match *name {
            header::ORIGIN | header::REFERER => value.to_str().ok().and_then(|v| domain.local(&at.machine, v)).and_then(|v| HeaderValue::from_str(&v).ok()),
            header::COOKIE => {
                let Ok(v) = value.to_str() else { continue };
                let kept: Vec<&str> = v.split(';').map(str::trim).filter(|c| !c.is_empty() && !ours.iter().any(|o| c.split('=').next() == Some(o))).collect();
                if kept.is_empty() {
                    continue;
                }
                HeaderValue::from_str(&kept.join("; ")).ok()
            }
            _ => None,
        };
        out = out.header(name, rewritten.as_ref().unwrap_or(value));
    }
    if upgrade {
        out = out.header(header::CONNECTION, "upgrade");
        if let Some(u) = parts.headers.get(header::UPGRADE) {
            out = out.header(header::UPGRADE, u);
        }
    }
    out.body(body)
}

/// The app's answer's headers as the browser gets them.
fn outward(domain: &Domain, at: &At, h: &mut HeaderMap, upgrade: bool) {
    let gone: Vec<HeaderName> = h.keys().filter(|k| dropped(k.as_str()) && !(upgrade && matches!(**k, header::CONNECTION | header::UPGRADE))).cloned().collect();
    for k in gone {
        h.remove(k);
    }
    for name in [header::LOCATION, header::ACCESS_CONTROL_ALLOW_ORIGIN] {
        if let Some(v) = h.get(&name).and_then(|v| v.to_str().ok()).and_then(|v| domain.public(&at.machine, v)).and_then(|v| HeaderValue::from_str(&v).ok()) {
            h.insert(name, v);
        }
    }
    // An app's cookies stay on its own host: `Domain=localhost` would be refused, and one for the
    // whole domain would reach every other site under it.
    let cookies: Vec<HeaderValue> = h.get_all(header::SET_COOKIE).iter().cloned().collect();
    h.remove(header::SET_COOKIE);
    for c in cookies {
        let kept = c.to_str().ok().map(|v| v.split(';').filter(|a| !a.trim().to_ascii_lowercase().starts_with("domain=")).collect::<Vec<_>>().join(";")).and_then(|v| HeaderValue::from_str(&v).ok());
        h.append(header::SET_COOKIE, kept.unwrap_or(c));
    }
    // No cache in between keeps it (a CDN goes by the file's name), and no search engine lists it.
    h.insert(HeaderName::from_static("cdn-cache-control"), HeaderValue::from_static("no-store"));
    h.insert(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex"));
}

fn is_upgrade(h: &HeaderMap) -> bool {
    h.contains_key(header::UPGRADE) && h.get_all(header::CONNECTION).iter().filter_map(|v| v.to_str().ok()).any(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case("upgrade")))
}

/// Carries the request to the app over a stream to its machine, and its answer back as it comes.
async fn carry(code: &Arc<Code>, domain: &Domain, at: &At, m: MachineRow, mut req: Request) -> Response {
    let live = &code.agents.previews;
    let one = live.one(&m.id);
    let upgrade = is_upgrade(req.headers());
    let counts = one.counts(req.headers(), upgrade);
    if counts {
        code.agents.touch(&m.id);
    } else if !code.agents.online(&m.id) && m.sandbox.as_ref().is_some_and(|s| s.status == SandboxStatus::Stopped) {
        return asleep(req.headers());
    }
    let turn = if upgrade {
        one.sockets.clone().try_acquire_owned().ok()
    } else {
        tokio::time::timeout(TURN, one.requests.clone().acquire_owned()).await.ok().and_then(|p| p.ok())
    };
    let Some(turn) = turn else { return busy() };
    let client = upgrade.then(|| hyper::upgrade::on(&mut req));
    let Ok(mut out) = inward(domain, at, req, upgrade) else { return page(StatusCode::BAD_REQUEST, "Bad request", "<p>The request couldn't be read.</p>") };
    let mut kept = if upgrade { None } else { one.take(at.port, code.agents.link_conn(&m.id)) };
    loop {
        let again = kept.is_some();
        let mut sender = match kept.take() {
            Some(s) => s,
            None => match connect(code, &m, at.port).await {
                Ok(s) => s,
                Err(r) => return *r,
            },
        };
        let conn = code.agents.link_conn(&m.id);
        let mut resp = match sender.try_send_request(out).await {
            Ok(r) => r,
            // The app closed a connection it had kept, before this request went out on it.
            Err(mut e) => match e.take_message().filter(|_| again) {
                Some(back) => {
                    out = back;
                    continue;
                }
                None => return page(StatusCode::BAD_GATEWAY, "It stopped answering", &format!("<p>What runs on port {} closed the connection before it answered.</p>", at.port)),
            },
        };
        let switched = resp.status() == StatusCode::SWITCHING_PROTOCOLS;
        outward(domain, at, resp.headers_mut(), switched);
        if switched {
            let Some(client) = client else { return page(StatusCode::BAD_GATEWAY, "It answered oddly", "<p>The app switched protocols without being asked.</p>") };
            let app = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                let _turn = turn;
                if let (Ok(a), Ok(b)) = tokio::join!(client, app) {
                    let _ = tokio::io::copy_bidirectional(&mut hyper_util::rt::TokioIo::new(a), &mut hyper_util::rt::TokioIo::new(b)).await;
                }
            });
            return resp.map(|_| Body::empty());
        }
        if let Some(conn) = conn.filter(|_| !upgrade) {
            keep(code.clone(), one, at.port, conn, sender);
        }
        return resp.map(|inner| Body::new(Sent { inner, _turn: turn }));
    }
}

/// An answer's body; its place among the sandbox's requests goes once it's sent.
struct Sent {
    inner: hyper::body::Incoming,
    _turn: OwnedSemaphorePermit,
}

impl http_body::Body for Sent {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<std::result::Result<http_body::Frame<Bytes>, hyper::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Keeps a connection for the next request once this one's answer is read, for [`KEEP`].
fn keep(code: Arc<Code>, one: Arc<One>, port: u16, conn: u64, mut sender: SendRequest<Body>) {
    tokio::spawn(async move {
        if sender.ready().await.is_err() {
            return;
        }
        let id = code.agents.previews.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut kept = one.kept.lock();
            if kept.len() >= KEPT {
                return;
            }
            kept.push(Kept { id, port, conn, sender });
        }
        tokio::time::sleep(KEEP).await;
        one.kept.lock().retain(|k| k.id != id);
    });
}

/// A new connection to the app, waking its sandbox if it has to.
async fn connect(code: &Arc<Code>, m: &MachineRow, port: u16) -> std::result::Result<SendRequest<Body>, Box<Response>> {
    let ask = Local { target: TunnelTarget::Port(port), owner_id: &m.owner_id, key: &m.id, per_owner: usize::MAX, per_key: REQUESTS + SOCKETS + KEPT };
    let stream = match tunnel::open_local(code, &ask, m).await {
        Ok(s) => s,
        Err(OpenError::Busy(_)) => return Err(Box::new(busy())),
        Err(OpenError::Unavailable(why)) => return Err(Box::new(unavailable(port, &why))),
    };
    let (sender, conn) = match hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await {
        Ok(x) => x,
        Err(e) => return Err(Box::new(unavailable(port, &e.to_string()))),
    };
    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            tracing::debug!(error = %e, "a sandbox preview's connection");
        }
    });
    Ok(sender)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn unavailable(port: u16, why: &str) -> Response {
    // An older daemon doesn't know the target.
    if why == UNKNOWN_TARGET {
        return page(StatusCode::BAD_GATEWAY, "Update this sandbox", "<p>It runs a version of roll from before previews. Update it from its menu in roll, then open this again.</p>");
    }
    page(StatusCode::BAD_GATEWAY, &format!("Port {port} isn't answering"), &format!("<p>{}.</p>", escape(&capital(why))))
}

fn capital(s: &str) -> String {
    let mut c = s.trim_end_matches('.').chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn busy() -> Response {
    let mut r = page(StatusCode::SERVICE_UNAVAILABLE, "Busy", "<p>This sandbox is answering as many requests as it takes. Try again in a moment.</p>");
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    r
}

/// What a page left open gets from a sandbox that went to sleep: a way to wake it, never the wake.
fn asleep(h: &HeaderMap) -> Response {
    let navigates = h.get("sec-fetch-mode").is_some_and(|v| v == "navigate");
    let body = if navigates { "<p>Nobody used this sandbox for a while. <a href=\"\">Wake it up</a></p>" } else { "<p>This sandbox is asleep. Reload the page to wake it.</p>" };
    page(StatusCode::SERVICE_UNAVAILABLE, "Asleep", body)
}

/// A page of roll's own on a preview's host. `body` is HTML.
fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{t} · roll</title><style>\
         :root{{color-scheme:dark light;--bg:#000;--fg:#ededed;--muted:#8f8f8f;--accent:#4c8dff}}\
         @media (prefers-color-scheme:light){{:root{{--bg:#fff;--fg:#111;--muted:#666;--accent:#2065df}}}}\
         body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--fg);font:14px/1.5 ui-sans-serif,system-ui,sans-serif}}\
         main{{max-width:420px;padding:24px}}h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:var(--muted);margin:0}}a{{color:var(--accent)}}</style></head>\
         <body><main><h1>{t}</h1>{body}</main></body></html>",
        t = escape(title),
    );
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer")], html).into_response()
}

#[derive(Deserialize)]
pub(super) struct ShareBody {
    public: bool,
}

/// `PUT …/sandboxes/{id}/ports/{port} {public}`: whether anyone with the address may open what
/// runs on the port, or only the owner's people. A person's to say, never a bot's.
pub(super) async fn share(State(code): State<Arc<Code>>, caller: Caller, Path((owner, id, port)): Path<(String, String, u16)>, Json(b): Json<ShareBody>) -> Result<Json<Value>> {
    let o = super::super::api::manageable(&code, &caller, &owner)?;
    if port == 0 {
        return Err(Error::Invalid("a port is 1 to 65535".into()));
    }
    if b.public && Domain::of(&code).is_none() {
        return Err(Error::Unavailable("sandboxes' previews aren't set up on this server".into()));
    }
    super::api::find(&code, &o.id, &id)?;
    let hub = code.agents.hub(&o.id);
    let order = hub.order.lock().await;
    match super::store::set_public_port(code.db.sql(), &id, port, b.public, MAX_PUBLIC)? {
        super::store::Shared::Changed(m) => {
            if let Some(m) = m {
                code.publish_machine(&m);
            }
            tracing::info!(sandbox = %id, port, public = b.public, by = %caller.identity().unwrap_or_default(), "a sandbox's port was shared or made private");
        }
        super::store::Shared::TooMany => return Err(Error::Conflict(format!("A sandbox shares at most {MAX_PUBLIC} ports."))),
        super::store::Shared::Same => {}
    }
    drop(order);
    Ok(Json(super::api::sandbox_json(&code, &super::api::find(&code, &o.id, &id)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain() -> Domain {
        Domain { scheme: "https".into(), host: "roll.site".into(), port: String::new() }
    }

    fn at() -> At {
        At { machine: "mch_7f3k".into(), port: 3000 }
    }

    fn headers(h: &[(&'static str, &str)]) -> HeaderMap {
        h.iter().map(|(k, v)| (HeaderName::from_static(k), HeaderValue::from_str(v).unwrap())).collect()
    }

    #[test]
    fn only_a_machine_and_a_port_make_an_address() {
        let d = domain();
        assert_eq!(d.at("sbx-7f3k-3000.roll.site"), Some(Some(at())));
        assert_eq!(d.at("SBX-7f3k-3000.roll.site.:443"), Some(Some(at())));
        for named_nothing in ["sbx-7f3k.roll.site", "sbx-7f3k-0.roll.site", "sbx-7f3k-03000.roll.site", "sbx-7f3k-70000.roll.site", "sbx-a.b-3000.roll.site", "sbx--3000.roll.site"] {
            assert_eq!(d.at(named_nothing), Some(None), "{named_nothing}");
        }
        for other in ["roll.site", "chg-7f3k.roll.site", "assets.roll.site", "sbx-7f3k-3000.roll.site.evil.example", "sbx-7f3k-3000.roll.sh"] {
            assert_eq!(d.at(other), None, "{other}");
        }
        assert_eq!(d.origin(&at()), "https://sbx-7f3k-3000.roll.site");
    }

    #[test]
    fn the_app_reads_localhost_and_the_browser_the_address() {
        let d = domain();
        let own = "https://sbx-7f3k-3000.roll.site";
        let req = axum::http::Request::builder()
            .uri("/a?b=1")
            .header("host", "sbx-7f3k-3000.roll.site")
            .header("origin", own)
            .header("referer", format!("{own}/a"))
            .header("cookie", "__Host-roll_sandbox=rls_x; theme=dark; __Host-roll_sandbox_state=y")
            .header("x-forwarded-host", "sbx-7f3k-3000.roll.site")
            .header("cf-ray", "1")
            .header("x-roll-code-hop", "1")
            .header("authorization", "Bearer the-apps-own")
            .body(Body::empty())
            .unwrap();
        let got = inward(&d, &at(), req, false).unwrap();
        let want = headers(&[("host", "localhost:3000"), ("origin", "http://localhost:3000"), ("referer", "http://localhost:3000/a"), ("cookie", "theme=dark"), ("authorization", "Bearer the-apps-own")]);
        assert_eq!((got.uri().to_string().as_str(), got.headers()), ("/a?b=1", &want));

        let mut h = headers(&[("location", "http://localhost:3000/login"), ("access-control-allow-origin", "http://localhost:5173"), ("x-roll-code-unavailable", "1")]);
        h.append(header::SET_COOKIE, HeaderValue::from_static("a=1; Domain=roll.site; Path=/"));
        h.append(header::SET_COOKIE, HeaderValue::from_static("b=2; HttpOnly"));
        outward(&d, &at(), &mut h, false);
        assert_eq!(h["location"], "https://sbx-7f3k-3000.roll.site/login");
        assert_eq!(h["access-control-allow-origin"], "https://sbx-7f3k-5173.roll.site");
        assert_eq!(h.get_all("set-cookie").iter().collect::<Vec<_>>(), ["a=1; Path=/", "b=2; HttpOnly"]);
        assert!(!h.contains_key("x-roll-code-unavailable") && h["cdn-cache-control"] == "no-store");
        assert_eq!(d.public("mch_7f3k", "https://github.com/login"), None);
    }

    /// Every site under the domain is one site to a browser: only this sandbox's own pages, and
    /// links, may act with a visitor's session.
    #[test]
    fn another_sites_page_cant_use_a_visitors_session() {
        let f = |h: &[(&'static str, &str)]| foreign(&domain(), &at(), &headers(h));
        assert!(f(&[("origin", "https://evil.roll.site")]));
        assert!(f(&[("origin", "https://sbx-other-3000.roll.site")]));
        assert!(f(&[("sec-fetch-site", "same-site"), ("sec-fetch-mode", "no-cors")]));
        assert!(!f(&[("origin", "https://sbx-7f3k-5173.roll.site"), ("sec-fetch-site", "same-site"), ("sec-fetch-mode", "cors")]));
        assert!(!f(&[("sec-fetch-site", "cross-site"), ("sec-fetch-mode", "navigate")]));
        assert!(!f(&[("sec-fetch-site", "same-origin"), ("sec-fetch-mode", "cors")]) && !f(&[]));
    }

    #[test]
    fn a_page_left_open_doesnt_keep_a_sandbox_up() {
        let p = Previews::default();
        let one = p.one("mch_7f3k");
        let fetch = headers(&[("sec-fetch-mode", "cors"), ("sec-fetch-site", "same-origin")]);
        assert!(!one.counts(&fetch, false), "nobody opened it");
        assert!(!one.counts(&headers(&[("sec-fetch-mode", "navigate"), ("sec-fetch-site", "same-origin")]), false), "it reloaded itself");
        assert!(one.counts(&headers(&[("sec-fetch-mode", "navigate"), ("sec-fetch-site", "none"), ("sec-fetch-user", "?1")]), false));
        assert!(one.counts(&fetch, false), "a page someone just opened");
        assert!(!one.counts(&headers(&[]), true), "live reload's socket");
        assert!(one.counts(&headers(&[]), false), "a webhook, curl");
        *one.opened.lock() = Instant::now().checked_sub(PAGE_COUNTS);
        assert!(!one.counts(&fetch, false), "opened too long ago");
    }

    #[test]
    fn a_ticket_sends_nobody_to_another_host() {
        for (p, want) in [("/a?b=1", "/a?b=1"), ("//evil.example", "/evil.example"), ("/\\evil.example", "/evil.example"), ("/\t/evil.example", "/evil.example"), ("", "/")] {
            assert_eq!(local_path(p), want);
        }
    }
}
