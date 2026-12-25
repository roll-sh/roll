//! A private preview's gate across its services (roll previews' `pv-` environments; roll's own
//! runtime's `Runtime::gate` in roll-previews, #1451 and #1502, is the behaviour this follows):
//! - its services call each other with the preview's key (`x-roll-preview-key`);
//! - a page's CORS preflight to one of them from another of its hosts is answered here;
//! - a visitor let in at one host is handed on to the others (`/__roll/pass`), since cookies are
//!   host-only and every preview shares the preview domain;
//! - a request a visitor's cookie lets in is refused when another site's page made it (`Origin`,
//!   and Fetch Metadata with `Referer` when it names no origin);
//! - a fork's code registers no service worker.
//!
//! A preview's own hosts ([`PreviewHosts`]) are the same `pv-` environment's names across the
//! project's services: its name on the apps domain, its label under the project's active preview
//! domain, and its active custom domains (as a fork's CSP names them, [`crate::Apps::fork_policy`]).

use crate::public::{host_only, same, take_cookie, token_hash};
use crate::{Apps, env_key};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use std::time::Instant;

/// The header one of a preview's services sends another with the preview's key.
pub const KEY_HEADER: &str = "x-roll-preview-key";
/// Where a visitor's access is handed on to another of the preview's hosts ([`pass`]).
pub const PASS_PATH: &str = "/__roll/pass";
/// The most hosts a visitor's access is handed on to (a browser follows about 20 redirects).
const PASS_HOSTS: usize = 8;
/// The query parameters that let a visitor in (a link's token, a share link's): roll's own,
/// taken off a URL before the app sees it.
const GRANTS: [&str; 2] = ["roll_access", "roll_share"];
/// What a visitor's request from a page outside the preview gets.
const FROM_ELSEWHERE: &str = "a private preview takes a visitor's requests from its own pages only";
/// What a visitor's request for something that runs in its page gets when it names no page
/// (`Referer`), from another host: the preview's own page reads it in its console.
const FROM_NO_PAGE: &str = "This preview is private, and this request doesn't say which page asked. A script or stylesheet on another of the preview's hosts has to name its page: referrerpolicy=\"strict-origin\" on its tag, or a Referrer-Policy that sends the origin.";
/// What a request from one of the preview's own pages reads when the gate turns it away.
const OWN_PAGE_TURNED_AWAY: &str = "This preview is private. From its own pages, call its services with the visitor's cookies: fetch(url, {credentials: \"include\"}). From its own services, send ROLL_PREVIEW_KEY in x-roll-preview-key.";
/// The destinations (`Sec-Fetch-Dest`) whose answer runs in the page that asked, or styles it:
/// what another page gets out of an answer it can't read.
const RUNS_IN_ITS_PAGE: [&str; 9] = ["script", "style", "worker", "sharedworker", "serviceworker", "json", "audioworklet", "paintworklet", "xslt"];

/// A preview's hosts: one `pv-` environment's names across its project's services, in the
/// project's order (the service made first, first). Each is an origin (`scheme://host[:port]`).
#[derive(Debug, Default)]
pub(crate) struct PreviewHosts {
    /// The project the preview's services are in: an environment name (`pv-1`) repeats across
    /// projects, so the preview is the project's environment of that name.
    project: String,
    services: Vec<PreviewService>,
}

/// [`PreviewHosts`] as this node last read them: when, and at which `hosts_gen`.
pub(crate) type Seen = (Instant, u64, Arc<PreviewHosts>);

#[derive(Debug)]
struct PreviewService {
    id: String,
    /// Its environment's gate: a visitor's access is handed on only to a host with one (a public
    /// one would pass `/__roll/pass`, with the token in it, to its app), and a session only to
    /// one that takes its kind of login ([`takes`]).
    access: Option<crate::model::Access>,
    /// Its name on the apps domain.
    generated: String,
    /// Its label under the project's active preview domain.
    labelled: Option<String>,
    /// Its active custom domains.
    domains: Vec<String>,
}

/// An origin's host, without its scheme or port, in lower case.
fn host_of(origin: &str) -> String {
    let rest = origin.split_once("://").map_or(origin, |(_, r)| r);
    bare_host(rest)
}

/// A `Host` header's name: no port, no trailing dot, lower case.
fn bare_host(raw: &str) -> String {
    let h = match raw.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => raw,
    };
    h.trim_end_matches('.').to_ascii_lowercase()
}

impl PreviewHosts {
    /// The preview's key on this node (its project's environment `env`): what its request lines
    /// are kept under ([`crate::feedback::RequestLog`]).
    pub(crate) fn preview_key(&self, env: &str) -> String {
        format!("{}/{env}", self.project)
    }

    /// Every one of the preview's origins.
    pub(crate) fn origins(&self) -> impl Iterator<Item = &str> {
        self.services.iter().flat_map(|s| std::iter::once(s.generated.as_str()).chain(s.labelled.as_deref()).chain(s.domains.iter().map(String::as_str)))
    }

    /// Whether `origin` is one of the preview's own.
    fn owns(&self, origin: &str) -> bool {
        self.origins().any(|o| o.eq_ignore_ascii_case(origin))
    }

    fn access(&self, service: &str) -> Option<&crate::model::Access> {
        self.services.iter().find(|s| s.id == service)?.access.as_ref()
    }

    /// The round a visitor at `service`'s `host` goes: the private services' origins on the same
    /// kind of name (the apps domain's, or the preview domain's), `service`'s own among them.
    /// None when `host` is neither of `service`'s (a custom domain is handed nothing on).
    fn round(&self, service: &str, host: &str) -> Option<Vec<(&str, &str)>> {
        let me = self.services.iter().find(|s| s.id == service)?;
        let host = bare_host(host);
        let labelled = if host_of(&me.generated) == host {
            false
        } else if me.labelled.as_deref().is_some_and(|l| host_of(l) == host) {
            true
        } else {
            return None;
        };
        Some(
            self.services
                .iter()
                .filter(|s| s.access.is_some())
                .filter_map(|s| match labelled {
                    true => s.labelled.as_deref().map(|o| (s.id.as_str(), o)),
                    false => Some((s.id.as_str(), s.generated.as_str())),
                })
                .collect(),
        )
    }
}

/// The services a visitor in at `from` is handed on to, in order.
fn others<'a>(round: &'a [(&'a str, &'a str)], from: &'a str) -> impl Iterator<Item = &'a (&'a str, &'a str)> {
    round.iter().filter(move |(id, _)| *id != from).take(PASS_HOSTS)
}

/// The services of a round from `from` still to visit after `here` (all of them at `from`).
fn after<'a>(round: &'a [(&'a str, &'a str)], from: &'a str, here: &str) -> Vec<&'a (&'a str, &'a str)> {
    let all: Vec<_> = others(round, from).collect();
    match all.iter().position(|(id, _)| *id == here) {
        Some(i) => all[i + 1..].to_vec(),
        None if here == from => all,
        None => Vec::new(),
    }
}

/// Whether an environment's gate takes a session handed on for `user` and the `login` that let
/// them in: a roll login only where people sign in to roll (`signed_in`), a provider's
/// (`sso:<entry> <email>`) only where `sso` is that provider and its `allow` names that entry, as
/// [`Apps::visitor`] checks it at every request.
fn takes(access: &crate::model::Access, user: &str, login: &str) -> bool {
    match login.strip_prefix("sso:") {
        Some(rest) => {
            let entry = rest.rsplit_once(' ').map_or(rest, |(e, _)| e);
            let provider = user.strip_prefix("sso:").and_then(|r| r.split(':').next());
            access.sso.as_ref().is_some_and(|s| Some(s.provider.as_str()) == provider && s.allow.iter().any(|a| a == entry))
        }
        None => access.signed_in,
    }
}

impl Apps {
    /// A `pv-` environment's hosts across its project's services ([`PreviewHosts`]): kept as a
    /// public host's answer is (a second here, forgotten at once on any change of names here).
    pub(crate) async fn preview_hosts(self: &Arc<Self>, service: &str, env: &str) -> Option<Arc<PreviewHosts>> {
        let key = env_key(service, env);
        let generation = self.hosts_gen.load(std::sync::atomic::Ordering::SeqCst);
        if let Some((at, g, v)) = self.preview_hosts_seen.lock().get(&key).cloned()
            && g == generation
            && at.elapsed() < self.cfg.host_ttl
        {
            return Some(v);
        }
        let (sid, e) = (service.to_string(), env.to_string());
        type Row = (String, String, Option<crate::model::Access>, Option<String>, Vec<String>);
        let (project, wildcard, rows): (String, Option<String>, Vec<Row>) = self
            .db(move |s| {
                let project = s.service(&sid)?.project;
                let wildcard = s.preview_domain(&project)?.filter(|d| d.1 == crate::model::DomainStatus::Active).map(|d| d.0);
                let mut rows = Vec::new();
                for svc in s.services(Some(&project))? {
                    // Only a public HTTP service's names serve it (`Apps::env_for_host`).
                    if !svc.run.public || svc.run.tcp || svc.run.udp {
                        continue;
                    }
                    let Ok(row) = s.environment(&svc.id, &e) else { continue };
                    let label = s.preview_host(&svc.id, &e)?;
                    let domains = s.domains(&svc.id, &e)?.into_iter().filter(|d| d.status == crate::model::DomainStatus::Active).map(|d| d.hostname).collect();
                    let access = s.access(&svc.id, &e)?;
                    rows.push((svc.id, row.slug, access, label, domains));
                }
                Ok((project, wildcard, rows))
            })
            .await
            .ok()?;
        let under = wildcard.as_deref().and_then(|w| w.strip_prefix("*."));
        let services = rows
            .into_iter()
            .map(|(id, slug, access, label, domains)| PreviewService {
                id,
                access,
                generated: self.url(&slug),
                labelled: label.zip(under).map(|(l, u)| self.origin(&format!("{l}.{u}"))),
                domains: domains.iter().map(|d| self.origin(d)).collect(),
            })
            .collect();
        let v = Arc::new(PreviewHosts { project, services });
        let mut seen = self.preview_hosts_seen.lock();
        if seen.len() >= 10_000 {
            seen.clear();
        }
        seen.insert(key, (Instant::now(), generation, v.clone()));
        Some(v)
    }
}

/// A 403 that tells a page nothing it may read (no CORS header) and that nothing keeps.
fn refused(why: &'static str) -> Response {
    (StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store"), (header::CONTENT_TYPE, "text/plain; charset=utf-8")], why).into_response()
}

/// A fork's code registers no service worker on a private preview: one sees its host's
/// navigations before roll does, with what a link or a hand-on carries in their URLs (the
/// link's token, a share link's, a ticket). A browser asks for a worker's script with this header
/// and registers nothing without an answer. A fork's is the preview roll previews says is
/// (`access.untrusted`), or one roll apps runs closed for it (an ephemeral environment built
/// closed, as its CSP is). The repo's own code may (it holds the preview's key anyway).
pub(crate) fn no_worker(untrusted: bool, req: &Request) -> Option<Response> {
    let asks = req.headers().get("service-worker").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"script"));
    (asks && untrusted).then(|| refused("a private preview of code from outside the repo registers no service worker"))
}

/// Whether the request carries the preview's key (`x-roll-preview-key` hashing to `key_hash`).
pub(crate) fn keyed(key_hash: Option<&str>, req: &Request) -> bool {
    let given = req.headers().get(KEY_HEADER).and_then(|v| v.to_str().ok()).filter(|g| !g.is_empty());
    matches!((key_hash, given), (Some(want), Some(given)) if same(&token_hash(given), want))
}

/// roll's answer to a CORS preflight (`OPTIONS` with `Access-Control-Request-Method`) whose
/// `Origin` is one of the preview's own hosts: that origin, with credentials (the request it
/// clears brings the visitor's cookie for this host), for the method and headers it asked.
/// Anyone can send one, so it never reaches the app (nor wakes it) and says nothing about it.
/// Any other preflight falls to the gate.
pub(crate) async fn preflight(apps: &Arc<Apps>, service: &str, env: &str, method: &Method, headers: &HeaderMap) -> Option<Response> {
    if method != Method::OPTIONS {
        return None;
    }
    let asked_method = headers.get(header::ACCESS_CONTROL_REQUEST_METHOD)?.clone();
    let origin = headers.get(header::ORIGIN)?.clone();
    let asked = origin.to_str().ok()?;
    if !apps.preview_hosts(service, env).await?.owns(asked) {
        return None;
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    let h = r.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    h.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, asked_method);
    if let Some(asked) = headers.get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked.clone());
    }
    h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    h.insert(header::VARY, HeaderValue::from_static("Origin, Access-Control-Request-Method, Access-Control-Request-Headers"));
    Some(r)
}

/// How a visitor is in at this host, as what hands them on: the link's token, a share link's
/// (with when it ends, in ms), or their session here (a signed-in person's).
pub(crate) enum Came {
    Link(String),
    Share(String, i64),
    Session(String),
}

impl Came {
    /// What a host's cookie says once the visitor's access was handed on from it: this way in and
    /// these hosts, by a hash (never the token), so a new link, session or service hands on again.
    fn mark(&self, round: &[(&str, &str)]) -> String {
        let (kind, token) = match self {
            Came::Link(t) => ("link", t),
            Came::Share(t, _) => ("share", t),
            Came::Session(t) => ("session", t),
        };
        let hosts: Vec<&str> = round.iter().map(|(_, o)| *o).collect();
        token_hash(&format!("pass\0{kind}\0{token}\0{}", hosts.join(" ")))[..16].to_string()
    }
}

/// A request the gate lets in by a visitor's cookie, on a `pv-` environment, before it goes on:
/// refused when another site's page made it ([`from_elsewhere`]); else the link's and share
/// link's tokens taken off its URL (a link followed again by someone already in), and a page
/// load handed on to the preview's other hosts ([`hand_on`]). `None`: let it on.
pub(crate) async fn admitted(apps: &Arc<Apps>, service: &str, env: &str, req: &mut Request, came: Option<Came>) -> Option<Response> {
    if let Some(r) = from_elsewhere(apps, service, env, req.headers()).await {
        return Some(r);
    }
    take_grants(req);
    // The round's own cookie is roll's: the app never sees it.
    let remembered = take_cookie(req, &pass_cookie(apps, env));
    match came {
        Some(c) => hand_on(apps, service, env, req.method(), req.uri(), req.headers(), &c, remembered.as_deref()).await,
        None => None,
    }
}

/// Every preview is the same site, so a browser sends this host's `SameSite=Lax` cookie with a
/// request another preview's page makes (another tenant's code):
/// - one that names where it comes from (`Origin`: a `fetch`, a form's post, a WebSocket) and
///   isn't this host or one of the preview's own is refused. `null` (a form posted under
///   `Referrer-Policy: no-referrer`, which any page can ask for) is this host's own only when
///   the browser says so (`Sec-Fetch-Site: same-origin`);
/// - one that names none (a `<script src>`, a stylesheet, an image) is judged by Fetch
///   Metadata, which a page can neither set nor take off: from this host (`same-origin`), one a
///   person started (`none`), a navigation (`Sec-Fetch-Mode: navigate`) and a client that sends
///   none of it go on. From another host, its `Referer` must be one of the preview's; without
///   one, what would run in or style the page that asked ([`RUNS_IN_ITS_PAGE`]) is refused (any
///   page can leave `Referer` out, so refusing only a foreign one would stop nobody). An image or
///   a `no-cors` fetch without one goes on: nothing of its answer is the page's to read.
async fn from_elsewhere(apps: &Arc<Apps>, service: &str, env: &str, headers: &HeaderMap) -> Option<Response> {
    let said = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_ascii_lowercase());
    let raw_host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    // This host itself (on roll's scheme: `http://` isn't an `https` host's own), or another of
    // the preview's.
    let own = async |origin: &str| {
        origin.split_once("://").is_some_and(|(scheme, h)| scheme.eq_ignore_ascii_case(&apps.cfg.scheme) && !h.is_empty() && h.eq_ignore_ascii_case(&raw_host))
            || apps.preview_hosts(service, env).await.is_some_and(|h| h.owns(origin))
    };
    if let Some(origin) = headers.get(header::ORIGIN) {
        let ok = match origin.to_str() {
            Ok("null") => said("sec-fetch-site").as_deref() == Some("same-origin"),
            Ok(o) => own(o).await,
            Err(_) => false,
        };
        return (!ok).then(|| refused(FROM_ELSEWHERE));
    }
    let another = matches!(said("sec-fetch-site").as_deref(), Some("same-site" | "cross-site"));
    if !another || said("sec-fetch-mode").as_deref() == Some("navigate") {
        return None;
    }
    match headers.get(header::REFERER).filter(|r| !r.is_empty()) {
        Some(page) => {
            let ok = match page.to_str().ok().and_then(|p| url::Url::parse(p).ok()) {
                Some(u) => own(&u.origin().ascii_serialization()).await,
                None => false,
            };
            (!ok).then(|| refused(FROM_ELSEWHERE))
        }
        None => said("sec-fetch-dest").is_some_and(|d| RUNS_IN_ITS_PAGE.contains(&d.as_str())).then(|| refused(FROM_NO_PAGE)),
    }
}

/// [`GRANTS`] off the request's URL.
fn take_grants(req: &mut Request) {
    let Some(query) = req.uri().query() else { return };
    let carried = |kv: &&str| GRANTS.contains(&kv.split('=').next().unwrap_or(""));
    if !query.split('&').any(|kv| carried(&kv)) {
        return;
    }
    let rest: Vec<&str> = query.split('&').filter(|kv| !kv.is_empty() && !carried(kv)).collect();
    let path = req.uri().path();
    let pq = if rest.is_empty() { path.to_string() } else { format!("{path}?{}", rest.join("&")) };
    let mut parts = req.uri().clone().into_parts();
    if let Ok(p) = pq.parse() {
        parts.path_and_query = Some(p);
        if let Ok(u) = axum::http::Uri::from_parts(parts) {
            *req.uri_mut() = u;
        }
    }
}

/// The cookie that remembers a host handed its visitor's access on ([`Came::mark`]).
fn pass_cookie(apps: &Apps, env: &str) -> String {
    host_only(apps, format!("roll_pass_{env}"))
}

/// One of roll's own cookies on a preview's host: host-only, `HttpOnly`, for `life` seconds
/// (none: the browser's session).
fn roll_cookie(apps: &Apps, name: &str, value: &str, life: Option<i64>) -> Option<HeaderValue> {
    let secure = if apps.cfg.scheme == "https" { "; Secure" } else { "" };
    let age = life.map(|s| format!("; Max-Age={s}")).unwrap_or_default();
    HeaderValue::from_str(&format!("{name}={value}; Path=/; HttpOnly; SameSite=Lax{age}{secure}")).ok()
}

/// A redirect to `location` that nothing keeps, and that tells the next host nothing of this URL.
fn passed_on(location: &str) -> Option<Response> {
    let mut r = StatusCode::FOUND.into_response();
    r.headers_mut().insert(header::LOCATION, HeaderValue::from_str(location).ok()?);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Some(r)
}

fn encode(v: &str) -> String {
    percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// A page load the gate let in by a cookie of this host's: the visitor's access handed on to
/// the preview's other services, so the page's requests to them (`credentials: "include"`) carry
/// a cookie of each host's own. Nothing is set on a parent domain (every preview shares it):
/// the browser goes through [`PASS_PATH`] on each other host and back, once per way in (a cookie
/// here remembers it for as long as the way in lasts, a link's for the browser's session; a new
/// link, share, session or service starts another round). Only a navigation a
/// browser says is one (`Sec-Fetch-Dest: document`): a browser keeps the cookie that ends the
/// round, and a script sending a pasted cookie, which may keep none, is never sent round in
/// circles.
/// `remembered`: this host's [`pass_cookie`], as the request brought it.
#[allow(clippy::too_many_arguments)]
async fn hand_on(apps: &Arc<Apps>, service: &str, env: &str, method: &Method, uri: &Uri, headers: &HeaderMap, came: &Came, remembered: Option<&str>) -> Option<Response> {
    let navigation = headers.get("sec-fetch-dest").and_then(|v| v.to_str().ok()).is_some_and(|d| d.eq_ignore_ascii_case("document"));
    if method != Method::GET || !navigation || uri.path().starts_with("/__roll/") {
        return None;
    }
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok())?;
    let hosts = apps.preview_hosts(service, env).await?;
    let round = hosts.round(service, host)?;
    let (name, mark) = (pass_cookie(apps, env), came.mark(&round));
    if remembered.is_some_and(|v| same(v, &mark)) {
        return None;
    }
    let stop = next_stop(apps, &hosts, &round, service, service, env, came).await?;
    let to = uri.path_and_query().map_or("/", |p| p.as_str());
    let mut r = passed_on(&format!("{}{PASS_PATH}?{}&from={}&to={}", stop.origin, stop.grant, encode(service), encode(to)))?;
    r.headers_mut().append(header::SET_COOKIE, roll_cookie(apps, &name, &mark, stop.life)?);
    Some(r)
}

/// The next host of a round, what lets the visitor in there, and how long the way in lasts in
/// seconds (none: the browser's session, a link's).
struct Stop<'a> {
    origin: &'a str,
    grant: String,
    life: Option<i64>,
}

/// A link's or a share link's token as the links roll hands out carry it (taken off the URL at once).
fn carried(param: &str, token: &str) -> String {
    format!("{param}={}", encode(token))
}

/// Where a visitor in at `here` goes next on the round from `from`: for the link's or the share
/// link's token, the next host (a host it doesn't hold at passes it on, [`pass`]); for a session
/// at `here`, the next host whose gate takes its login ([`takes`]), with a one-use ticket (a
/// minute) to it for the session's person and login, carrying when that session ends.
async fn next_stop<'a>(apps: &Arc<Apps>, hosts: &PreviewHosts, round: &'a [(&'a str, &'a str)], from: &'a str, here: &str, env: &str, came: &Came) -> Option<Stop<'a>> {
    let rest = after(round, from, here);
    let now = code_sql::now_ms();
    match came {
        Came::Link(t) => rest.first().map(|&&(_, origin)| Stop { origin, grant: carried("roll_access", t), life: None }),
        Came::Share(t, ends) => rest.first().map(|&&(_, origin)| Stop { origin, grant: carried("roll_share", t), life: Some(((ends - now) / 1000).max(1)) }),
        Came::Session(t) => {
            // Nobody further on signs anyone in: no session to read.
            if !rest.iter().any(|(id, _)| hosts.access(id).is_some_and(|a| a.signed_in || a.sso.is_some())) {
                return None;
            }
            let (hash, sid, e) = (token_hash(t), here.to_string(), env.to_string());
            let (user, until, login) = apps.db(move |s| s.visit_session(&hash, &sid, &e)).await.ok()??;
            let login = login.filter(|_| until > now)?;
            let &&(next, origin) = rest.iter().find(|(id, _)| hosts.access(id).is_some_and(|a| takes(a, &user, &login)))?;
            let ticket = format!("rlv_{}", crate::model::random(32));
            let (hash, sid, e) = (token_hash(&ticket), next.to_string(), env.to_string());
            apps.db(move |s| s.put_pass_ticket(&hash, &sid, &e, &user, &login, now + crate::visit::TICKET_MS, until)).await.ok()?;
            Some(Stop { origin, grant: format!("ticket={ticket}"), life: Some(((until - now) / 1000).max(1)) })
        }
    }
}

/// [`PASS_PATH`] on one of the preview's hosts: what the visitor came in by at host `from` (the
/// link's token, a share link's, or a hand-on ticket for a session) becomes this host's own
/// cookie, as it would have here, and the browser goes on to the next service, or back to
/// `from` at the page it asked for. Only ever to one of the preview's own hosts. A grant that
/// doesn't hold sets nothing: the link's or a share link's token goes on to the next host (one
/// sibling with another token or no shares stops nobody else's cookie), a ticket straight back.
/// A ticket opens a session only for a login this host's gate takes ([`takes`]). Anything but a
/// navigation is refused before any of it, the ticket left unused. The app never
/// sees any of it. A session opened here ends with the one it came from: going from host to
/// host renews nothing.
pub(crate) async fn pass(apps: &Arc<Apps>, service: &str, env: &str, access: &crate::model::Access, uri: &Uri, headers: &HeaderMap) -> Response {
    // Its grant becomes a cookie: only on a navigation ([`crate::public::not_navigated`]).
    if let Some(r) = crate::public::not_navigated(apps, headers) {
        return r;
    }
    let nowhere = || crate::public::page(StatusCode::UNAUTHORIZED, "This preview is private", "Open it from its link in roll (the change, the pull request or the dashboard).");
    let param = |k: &str| {
        uri.query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
    };
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return nowhere() };
    let Some(hosts) = apps.preview_hosts(service, env).await else { return nowhere() };
    let Some(round) = hosts.round(service, host) else { return nowhere() };
    let from = param("from").unwrap_or_default();
    let Some(&(_, back)) = round.iter().find(|(id, _)| *id == from && *id != service) else { return nowhere() };
    let to = crate::visit::local_path(&param("to").unwrap_or_default());
    let home = format!("{back}{to}");
    let now = code_sql::now_ms();
    // How they're in here now, and this host's cookie for it: its name, value and life in
    // seconds, each as it would be had they come in here (a share link's ends with the link).
    let mut came = None;
    // A link's or share link's token that doesn't hold here, to pass on.
    let mut not_here = None;
    if let Some(t) = param("roll_access") {
        if access.token_hash.as_deref().is_some_and(|h| same(&token_hash(&t), h)) {
            came = Some((host_only(apps, format!("roll_access_{env}")), t.clone(), Came::Link(t), None));
        } else {
            not_here = Some(carried("roll_access", &t));
        }
    } else if let Some(t) = param("roll_share") {
        let live = match apps.preview_shares() {
            Some(shares) => match shares.live(service, env, &t, true).await {
                Ok(live) => live,
                Err(_) => return crate::public::share_unasked(),
            },
            None => None,
        };
        match live {
            Some(s) => came = Some((host_only(apps, format!("roll_share_{env}")), t.clone(), Came::Share(t, s.ends_ms), Some(((s.ends_ms - now) / 1000).max(1)))),
            None => not_here = Some(carried("roll_share", &t)),
        }
    } else if (access.signed_in || access.sso.is_some())
        && let Some(t) = param("ticket")
    {
        let (hash, sid, e) = (token_hash(&t), service.to_string(), env.to_string());
        if let Ok(Some((user, login, until))) = apps.db(move |s| s.take_pass_ticket(&hash, &sid, &e, now)).await
            && takes(access, &user, &login)
        {
            let session = format!("rls_{}", crate::model::random(32));
            let ends = until.min(now + crate::visit::SESSION_S * 1000);
            let (hash, sid, e) = (token_hash(&session), service.to_string(), env.to_string());
            if apps.db(move |s| s.put_visit_session(&hash, &sid, &e, &user, &login, ends)).await.is_ok() {
                came = Some((host_only(apps, crate::visit::cookie(env)), session.clone(), Came::Session(session), Some(((ends - now) / 1000).max(1))));
            }
        }
    }
    let onward = |origin: &str, grant: &str| format!("{origin}{PASS_PATH}?{grant}&from={}&to={}", encode(&from), encode(&to));
    let Some((name, value, came, life)) = came else {
        let next = not_here.and_then(|g| after(&round, &from, service).first().map(|&&(_, origin)| onward(origin, &g)));
        return passed_on(next.as_deref().unwrap_or(&home)).unwrap_or_else(nowhere);
    };
    // The service after this one that takes the way in, in their order; after the last, back
    // where they were.
    let next = next_stop(apps, &hosts, &round, &from, service, env, &came).await.map(|s| onward(s.origin, &s.grant));
    let Some(mut r) = passed_on(next.as_deref().unwrap_or(&home)) else { return nowhere() };
    // This host's round is done for as long as the way in lasts.
    for c in [roll_cookie(apps, &name, &value, life), roll_cookie(apps, &pass_cookie(apps, env), &came.mark(&round), life)].into_iter().flatten() {
        r.headers_mut().append(header::SET_COOKIE, c);
    }
    r
}

/// A request from one of the preview's own pages that the gate turns away (a `fetch` without
/// the visitor's cookie for this host): a 401 that page's code may read, saying how to bring
/// it. A page load, or a request from anywhere else, keeps the gate's own answer.
pub(crate) async fn turned_away(apps: &Arc<Apps>, service: &str, env: &str, uri: &Uri, headers: &HeaderMap) -> Option<Response> {
    let origin = headers.get(header::ORIGIN)?.clone();
    let page_load = headers.get("sec-fetch-dest").and_then(|v| v.to_str().ok()).is_some_and(|d| d.eq_ignore_ascii_case("document"))
        || headers.get(header::ACCEPT).and_then(|a| a.to_str().ok()).is_some_and(|a| a.contains("text/html"));
    if page_load || uri.path().starts_with("/__roll/") || !apps.preview_hosts(service, env).await?.owns(origin.to_str().ok()?) {
        return None;
    }
    let mut r = (StatusCode::UNAUTHORIZED, [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], OWN_PAGE_TURNED_AWAY).into_response();
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
    r.headers_mut().insert(header::VARY, HeaderValue::from_static("Origin"));
    Some(r)
}
