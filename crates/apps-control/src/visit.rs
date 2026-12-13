//! Sign-in-gated environments (Vercel Authentication, Cloud Run's IAM invoker, Netlify's team
//! access; docs/apps/README.md, "Signing in to an environment"): with `access.signed_in`, an
//! environment's names answer people signed in to roll who may open its project, instead of (or
//! as well as) a shared token. An app's host never sees roll's session cookie, so a visitor with
//! no session of the environment's own is sent to roll's dashboard (`/dashboard/apps/visit`),
//! which asks the API, as them, for a one-use ticket (`POST …/environments/{env}/visit`, a
//! minute) to the page they wanted. The ticket goes back to the environment's own host
//! (`/__roll/visit`), which trades it for a host-only session cookie (`roll_visit_<env>`, 12
//! hours) and sends them on. Tickets and sessions are kept by their SHA-256; changing the
//! environment's access ends every session, and a session whose person may no longer open the
//! project ([`crate::integrations::Visitors`], asked every `visitor_recheck`) ends at once.

use crate::{Apps, Error, Result};
use base64::Engine;
use std::sync::Arc;

/// Where a ticket comes back to on the environment's own host.
pub const PATH: &str = "/__roll/visit";
/// Where a visitor signs out of the environment (Cloudflare Access's `/cdn-cgi/access/logout`).
pub const LOGOUT: &str = "/__roll/logout";
/// How long a ticket is good for, and a session.
pub(crate) const TICKET_MS: i64 = 60_000;
pub const SESSION_S: i64 = 12 * 3600;
/// Sessions remembered on a node before the cache starts again.
const CACHE_MAX: usize = 10_000;

/// A visitor's session as this node last read it.
#[derive(Clone)]
pub(crate) struct Seen {
    env: String,
    until: i64,
    /// The access generation it was read under: a change to any environment's access reads it again.
    generation: u64,
    /// Who they are: the person's id and what the app is shown ([`Apps::visitor`]).
    user: String,
    shown: String,
    /// When its person was last asked about.
    checked: i64,
}

/// The session cookie's name in an environment.
pub fn cookie(env: &str) -> String {
    format!("roll_visit_{env}")
}

/// The cookie that binds a sign-in to the browser it began in: set where roll sends someone off
/// to sign in, its SHA-256 carried to the ticket, and asked for where the ticket comes back (a
/// ticket's link handed to someone else opens nothing for them).
pub fn state_cookie(env: &str) -> String {
    format!("roll_visit_state_{env}")
}

/// A new state: the cookie's value and the SHA-256 the ticket is bound to.
pub fn new_state() -> (String, String) {
    let v = crate::model::random(32);
    let h = crate::public::token_hash(&v);
    (v, h)
}

/// Whether `s` reads as a state's SHA-256.
fn a_binding(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A path to send someone back to on the same site: one leading slash, no backslash (browsers
/// read `/\host` as `//host`) and no control character (browsers drop tabs and newlines, so
/// `/\t/host` would be `//host` too): those are percent-encoded.
pub(crate) fn local_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len() + 1);
    for c in p.chars() {
        match c {
            '\\' => out.push_str("%5C"),
            c if c.is_control() => {
                let mut b = [0u8; 4];
                for x in c.encode_utf8(&mut b).bytes() {
                    out.push_str(&format!("%{x:02X}"));
                }
            }
            c => out.push(c),
        }
    }
    format!("/{}", out.trim_start_matches('/'))
}

impl Apps {
    /// `POST …/environments/{env}/visit {to}`, as a person signed in to roll: a one-use ticket
    /// to `to` (a URL at one of the environment's names), as the URL that opens it. Only an
    /// environment that lets people in by signing in gives one.
    pub async fn visit_ticket(self: &Arc<Self>, service: &str, env: &str, user: &str, login: &str, to: &str, binding: &str) -> Result<String> {
        if !a_binding(binding) {
            return Err(Error::BadRequest("state is the one the environment's page sent here with: open the page again".into()));
        }
        // A person's own roll login, whose end ends what it opens (never a token on their behalf).
        if !login.starts_with("ses_") {
            return Err(Error::Forbidden("signing in to an environment is for a person signed in to roll, not a token".into()));
        }
        if !self.access(service, env).await?.is_some_and(|a| a.signed_in) {
            return Err(Error::BadRequest("this environment doesn't let people in by signing in (access.signed_in)".into()));
        }
        let url = url::Url::parse(to).map_err(|_| Error::BadRequest("to is the URL of the page to open".into()))?;
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        let (sid, e) = (service.to_string(), env.to_string());
        let (row, domains) = self.db(move |s| Ok((s.environment(&sid, &e)?, s.domains(&sid, &e)?))).await?;
        // Its own names: the roll domain's, its active custom domains, and its label under its
        // project's active preview domain (`pr-7.preview.acme.dev`; never another project's).
        let (sid, e, h) = (service.to_string(), env.to_string(), host.clone());
        let preview = self
            .db(move |s| match h.split_once('.') {
                Some((label, base)) if !label.is_empty() => Ok(s.preview_target(&format!("*.{base}"), label)?.is_some_and(|(ts, te)| ts == sid && te == e)),
                _ => Ok(false),
            })
            .await?;
        let ours = host == format!("{}.{}", row.slug, self.cfg.domain) || domains.iter().any(|d| d.hostname == host && d.status == crate::model::DomainStatus::Active) || preview;
        if !ours || !matches!(url.scheme(), "http" | "https") {
            return Err(Error::BadRequest("to isn't at one of the environment's names".into()));
        }
        if !self.may_open(service, user).await {
            return Err(Error::Forbidden("you can't open this project's environments".into()));
        }
        let token = format!("rlv_{}", crate::model::random(32));
        let (hash, sid, e, u, l) = (crate::public::token_hash(&token), service.to_string(), env.to_string(), user.to_string(), login.to_string());
        let until = code_sql::now_ms() + TICKET_MS;
        let b = binding.to_ascii_lowercase();
        self.db(move |s| s.put_visit_ticket(&hash, &sid, &e, &u, &l, until, &b)).await?;
        let mut path = url.path().to_string();
        if let Some(q) = url.query() {
            path = format!("{path}?{q}");
        }
        let q = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
        // The environment's own scheme and port, never `to`'s: a ticket isn't sent over plain
        // HTTP, nor to whatever else listens on another port of that address.
        Ok(format!("{}{PATH}?ticket={token}&to={}", self.origin(&host), q(&local_path(&path))))
    }

    /// A ticket brought back to the environment: the session it opens (the cookie's value), or
    /// none (used, expired, another environment's).
    /// `state`: the state cookie the browser bringing it holds.
    pub(crate) async fn open_visit(self: &Arc<Self>, service: &str, env: &str, ticket: &str, state: &str) -> Option<String> {
        let (hash, sid, e, b) = (crate::public::token_hash(ticket), service.to_string(), env.to_string(), crate::public::token_hash(state));
        let now = code_sql::now_ms();
        let (user, login) = self.db(move |s| s.take_visit_ticket(&hash, &sid, &e, now, &b)).await.ok()??;
        let token = format!("rls_{}", crate::model::random(32));
        let (hash, sid, e) = (crate::public::token_hash(&token), service.to_string(), env.to_string());
        let (who, how, _) = described(&user, &login);
        self.db(move |s| s.put_visit_session(&hash, &sid, &e, &user, &login, now + SESSION_S * 1000)).await.ok()?;
        let (sid, e) = (service.to_string(), env.to_string());
        let _ = self.db(move |s| s.add_event("visit.admitted", &sid, &e, None, &serde_json::json!({ "who": who, "how": how }))).await;
        Some(token)
    }

    /// `GET …/environments/{env}/visitors`: who's signed in to it now (Cloudflare Access's
    /// sessions), newest first: `[{id, who, how, entry?, since, until}]`, `who` a provider's
    /// verified email or a roll person's id, `how` `github`, `google`, `sso` or `roll`.
    pub async fn visitors(self: &Arc<Self>, service: &str, env: &str) -> Result<serde_json::Value> {
        self.service_env(service, env).await?;
        let (sid, e, now) = (service.to_string(), env.to_string(), code_sql::now_ms());
        let rows = self.db(move |s| s.visit_sessions(&sid, &e, now)).await?;
        Ok(serde_json::Value::Array(
            rows.into_iter()
                .map(|(hash, user, login, since, until)| {
                    let (who, how, entry) = described(&user, login.as_deref().unwrap_or(""));
                    serde_json::json!({ "id": &hash[..16.min(hash.len())], "who": who, "how": how, "entry": entry, "since": since, "until": until })
                })
                .collect(),
        ))
    }

    /// `DELETE …/environments/{env}/visitors/{id}`: that session ends now (on the owner, where
    /// every request of the environment's is checked).
    pub async fn sign_out_visitor(self: &Arc<Self>, service: &str, env: &str, id: &str) -> Result<()> {
        self.service_env(service, env).await?;
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            return Err(Error::NotFound(format!("no visitor session {id}")));
        }
        let (sid, e, i) = (service.to_string(), env.to_string(), id.to_string());
        let gone = self.db(move |s| s.end_visit_session(&sid, &e, &i)).await?;
        let mut cache = self.visits.lock();
        for h in &gone {
            cache.remove(h);
        }
        Ok(())
    }

    /// Whether `user` may (still) open `service`'s project: yes where nothing says (no
    /// [`crate::integrations::Visitors`]); a failed lookup is a no.
    async fn may_open(self: &Arc<Self>, service: &str, user: &str) -> bool {
        let Some(v) = self.visitors.get().cloned() else { return true };
        let sid = service.to_string();
        let Ok(svc) = self.db(move |s| s.service(&sid)).await else { return false };
        let user = user.to_string();
        tokio::task::spawn_blocking(move || v.may_open(&user, &svc.project)).await.unwrap_or(false)
    }

    /// The key a visitor's sign-in request is signed with, made once and shared by every node.
    async fn sso_key(self: &Arc<Self>) -> Result<Vec<u8>> {
        if let Some(k) = self.sso_key.lock().clone() {
            return Ok(k);
        }
        let v = crate::model::random(32);
        let k = self.db(move |s| s.state_or("visit_sso_key", &v)).await?.into_bytes();
        *self.sso_key.lock() = Some(k.clone());
        Ok(k)
    }

    /// Where a visitor with no session goes to sign in through `access.sso`'s provider: roll's
    /// sign-in with a request signed for this environment, host and page, for ten minutes.
    /// `binding`: the SHA-256 of the state cookie set on the way out ([`state_cookie`]).
    pub(crate) async fn sso_start(self: &Arc<Self>, service: &str, env: &str, sso: &crate::model::Sso, host: &str, to: &str, binding: &str) -> Option<String> {
        let start = self.visitor_sign_in.get()?.clone();
        let key = self.sso_key().await.ok()?;
        let until = (code_sql::now_ms() + 600_000).to_string();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        // A page whose address is long goes back to its path, else the start (the request's room
        // at roll-accounts is 2048).
        let to = if to.len() <= 1024 { to } else { to.split('?').next().filter(|p| p.len() <= 1024).unwrap_or("/") };
        let parts = [service, env, until.as_str(), host, to, binding];
        let request = format!("{}.{}", b64.encode(parts.join("\n")), crate::challenge::mac(&key, &parts));
        start.start_url(&sso.provider, &request, sso.orgs())
    }

    /// A visitor a provider vouched for, coming back with the request [`Apps::sso_start`] signed:
    /// the URL that opens their session on the environment's host (a one-use ticket, as a roll
    /// sign-in's), or why not, in words for them.
    /// Whether the provider that signed `user` in (`sso:<provider>:<subject>`) still vouches for
    /// `email`: for an organisation's own (`sso:sso:<connection>:<sub>`), its connection still
    /// there and answering for the email's domain; GitHub and Google aren't asked.
    fn still_vouched(&self, user: &str, email: &str) -> bool {
        match user.strip_prefix("sso:sso:").and_then(|r| r.split_once(':')) {
            Some((connection, _)) => self.visitor_sign_in.get().is_some_and(|s| s.vouches(connection, email)),
            None => true,
        }
    }

    /// Whether `request` is one [`Apps::sso_start`] signed and still good: what a public visit
    /// start checks before it costs anything.
    pub async fn visit_request_ok(self: &Arc<Self>, request: &str) -> bool {
        let Some((body, mac)) = request.split_once('.') else { return false };
        let Some(text) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok().and_then(|b| String::from_utf8(b).ok()) else { return false };
        let parts: Vec<&str> = text.split('\n').collect();
        let Ok(key) = self.sso_key().await else { return false };
        parts.len() == 6 && crate::public::same(&crate::challenge::mac(&key, &parts), mac) && parts[2].parse::<i64>().is_ok_and(|u| u >= code_sql::now_ms())
    }

    pub async fn admit_visitor(self: &Arc<Self>, request: &str, who: &crate::integrations::SsoVisitor) -> std::result::Result<String, String> {
        let broken = || "This sign-in link isn't one. Open the page again.".to_string();
        let (body, mac) = request.split_once('.').ok_or_else(broken)?;
        let text = String::from_utf8(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).map_err(|_| broken())?).map_err(|_| broken())?;
        let parts: Vec<&str> = text.split('\n').collect();
        let [service, env, until, host, to, binding] = parts[..] else { return Err(broken()) };
        let key = self.sso_key().await.map_err(|_| broken())?;
        if !crate::public::same(&crate::challenge::mac(&key, &parts), mac) {
            return Err(broken());
        }
        if until.parse::<i64>().map_or(true, |u| u < code_sql::now_ms()) {
            return Err("The sign-in took too long. Open the page again.".into());
        }
        // Read now, not this node's copy: on a fleet the change may have been made on another.
        let (sid, e) = (service.to_string(), env.to_string());
        let Some(sso) = self.db(move |s| s.access(&sid, &e)).await.ok().flatten().and_then(|a| a.sso) else { return Err("This site no longer lets people in by signing in this way.".into()) };
        if sso.provider != who.provider {
            return Err(broken());
        }
        let Some(entry) = sso.admits(&who.email, &who.orgs, who.hosted_domain.as_deref(), &who.groups).map(str::to_string) else {
            // In its log (who tried, never a token), once in ten minutes a person.
            let now = code_sql::now_ms();
            let fresh = {
                let mut seen = self.visit_denials.lock();
                if seen.len() >= 10_000 {
                    seen.retain(|_, t| now - *t < 600_000);
                }
                let key = format!("{service}/{env}/{}", who.email);
                let fresh = seen.get(&key).is_none_or(|t| now - t >= 600_000);
                if fresh {
                    seen.insert(key, now);
                }
                fresh
            };
            if fresh {
                let (sid, e, d) = (service.to_string(), env.to_string(), serde_json::json!({ "who": who.email, "how": who.provider }));
                let _ = self.db(move |s| s.add_event("visit.denied", &sid, &e, None, &d)).await;
            }
            return Err(format!("{} isn't let in to this site. Sign in with an account it allows, or ask its owner.", who.email));
        };
        // The person by the provider's own id; what let them in, to check again while it lasts.
        let token = format!("rlv_{}", crate::model::random(32));
        let (hash, sid, e, u, l) = (crate::public::token_hash(&token), service.to_string(), env.to_string(), format!("sso:{}:{}", who.provider, who.subject), format!("sso:{entry} {}", who.email));
        let expires = code_sql::now_ms() + TICKET_MS;
        let b = binding.to_string();
        self.db(move |s| s.put_visit_ticket(&hash, &sid, &e, &u, &l, expires, &b)).await.map_err(|_| broken())?;
        let q = |v: &str| percent_encoding::utf8_percent_encode(v, percent_encoding::NON_ALPHANUMERIC).to_string();
        Ok(format!("{}{PATH}?ticket={token}&to={}", self.origin(host), q(&local_path(to))))
    }

    /// `GET …/environments/{env}/fetch?path=&head=&deployment=`: one of its pages as roll's own
    /// call reads it (past its gates; run on the owner): `{status, url, headers, body, truncated}`,
    /// the body as text, at most 256 KiB.
    pub async fn fetch_page(self: &Arc<Self>, service: &str, env: &str, path: &str, head: bool, deployment: Option<&str>) -> Result<serde_json::Value> {
        check_path(path)?;
        if let Some(d) = deployment {
            self.deployment(service, env, d).await?;
        }
        let host = self.env_host(service, env).await?;
        let method = if head { axum::http::Method::HEAD } else { axum::http::Method::GET };
        let req = axum::http::Request::builder().method(method).uri(path).header("user-agent", "roll-fetch/1.0").header("accept", "text/html,*/*").body(axum::body::Body::empty()).map_err(|e| Error::BadRequest(e.to_string()))?;
        let (status, headers, body, truncated) = crate::public::call_fetch(self.clone(), service, env, &host, req, deployment, FETCH_MAX).await.map_err(Error::Unavailable)?;
        let mut shown = serde_json::Map::new();
        for h in ["content-type", "content-length", "location", "cache-control", "x-roll-by"] {
            if let Some(v) = headers.get(h).and_then(|v| v.to_str().ok()) {
                shown.insert(h.into(), serde_json::json!(v));
            }
        }
        Ok(serde_json::json!({ "status": status, "url": format!("{}{path}", self.origin(&host)), "headers": shown, "body": String::from_utf8_lossy(&body), "truncated": truncated }))
    }

    /// `POST …/environments/{env}/fetch`: a request of the caller's own to the environment
    /// (Cloud Run's Testing tab, Lambda's test events; a function's "Send a request"), sent as
    /// `GET …/fetch` reads a page: through its own proxy in process, past its gates, on the owner.
    /// Only a path is taken, never a host, so it reaches nothing but the environment. The answer's
    /// status, every header (bounded) and at most 256 KiB of its body as text.
    pub async fn send_request(self: &Arc<Self>, service: &str, env: &str, ask: SendAsk) -> Result<serde_json::Value> {
        let path = ask.path.as_deref().unwrap_or("/");
        check_path(path)?;
        let method = ask.method.as_deref().unwrap_or("GET").to_ascii_uppercase();
        if !SEND_METHODS.contains(&method.as_str()) {
            return Err(Error::BadRequest(format!("method is one of {}", SEND_METHODS.join(", "))));
        }
        let body = ask.body.unwrap_or_default();
        if !body.is_empty() && matches!(method.as_str(), "GET" | "HEAD") {
            return Err(Error::BadRequest(format!("a {method} has no body")));
        }
        if body.len() > SEND_BODY_MAX {
            return Err(Error::TooLarge(format!("a request's body is at most {} KiB", SEND_BODY_MAX >> 10)));
        }
        let headers = ask.headers.unwrap_or_default();
        if headers.len() > SEND_HEADERS_MAX {
            return Err(Error::BadRequest(format!("a request has at most {SEND_HEADERS_MAX} headers")));
        }
        let mut req = axum::http::Request::builder().method(method.as_str()).uri(path);
        for (name, value) in &headers {
            let n = name.to_ascii_lowercase();
            if crate::public::HOP.contains(&n.as_str()) || n.starts_with("x-roll-") {
                return Err(Error::BadRequest(format!("{name} is set by roll or the connection, not a request")));
            }
            let (Ok(n), Ok(v)) = (axum::http::HeaderName::from_bytes(n.as_bytes()), axum::http::HeaderValue::from_str(value)) else {
                return Err(Error::BadRequest(format!("{name}: a header's name is a token and its value printable text")));
            };
            if v.len() > 8192 {
                return Err(Error::BadRequest(format!("{name}'s value is at most 8 KiB")));
            }
            req = req.header(n, v);
        }
        if !headers.keys().any(|k| k.eq_ignore_ascii_case("user-agent")) {
            req = req.header("user-agent", "roll-fetch/1.0");
        }
        let req = req.body(axum::body::Body::from(body)).map_err(|e| Error::BadRequest(e.to_string()))?;
        let host = self.env_host(service, env).await?;
        let started = std::time::Instant::now();
        let (status, got, body, truncated) = crate::public::call_fetch(self.clone(), service, env, &host, req, None, FETCH_MAX).await.map_err(Error::Unavailable)?;
        let mut shown = serde_json::Map::new();
        for name in got.keys().take(SEND_HEADERS_MAX) {
            let all: Vec<String> = got.get_all(name).iter().map(|v| String::from_utf8_lossy(v.as_bytes()).chars().take(4096).collect()).collect();
            shown.insert(name.as_str().into(), serde_json::json!(all.join(", ")));
        }
        Ok(serde_json::json!({ "status": status, "url": format!("{}{path}", self.origin(&host)), "headers": shown, "body": String::from_utf8_lossy(&body), "truncated": truncated, "took_ms": started.elapsed().as_millis() as u64 }))
    }

    /// The environment's generated hostname here (`<slug>.<domain>`), which its proxy answers.
    async fn env_host(self: &Arc<Self>, service: &str, env: &str) -> Result<String> {
        let (sid, e) = (service.to_string(), env.to_string());
        let row = self.db(move |s| s.environment(&sid, &e)).await?;
        Ok(format!("{}.{}", row.slug, self.cfg.domain))
    }

    /// The audience another service asks roll's token for to call this environment
    /// (`x-roll-caller`): never a URL, so it's nothing roll's pushes or schedules sign for.
    pub fn caller_audience(service: &str, env: &str) -> String {
        format!("roll-apps:{service}/{env}")
    }

    /// Another service's call with roll's token (`x-roll-caller`): its subject when the token
    /// checks out for this environment, the caller is of the same project, and `callers` names it
    /// (its name or id, all its environments or `/env` one).
    pub(crate) async fn caller_admits(self: &Arc<Self>, service: &str, env: &str, callers: &[String], token: &str) -> Option<String> {
        if callers.is_empty() || token.len() > 8192 {
            return None;
        }
        let sub = self.deps.secrets.verify_issued(token, &Self::caller_audience(service, env)).await?;
        let mut parts = sub.strip_prefix("roll-apps:")?.splitn(3, ':');
        let (project, caller, caller_env) = (parts.next()?, parts.next()?, parts.next()?);
        let sid = service.to_string();
        let ours = self.db(move |s| s.service(&sid)).await.ok()?;
        if ours.project != project {
            return None;
        }
        let c = caller.to_string();
        let theirs = self.db(move |s| s.service(&c)).await.ok()?;
        if theirs.project != project {
            return None;
        }
        callers
            .iter()
            .any(|entry| {
                let (who, on) = entry.split_once('/').map_or((entry.as_str(), None), |(s, e)| (s, Some(e)));
                (who == theirs.id || who == theirs.name) && on.is_none_or(|e| e == caller_env)
            })
            .then_some(sub)
    }

    /// A visitor signing out: their session (`token`) ends on every node at its next look.
    pub(crate) async fn end_visit(self: &Arc<Self>, token: &str) {
        let hash = crate::public::token_hash(token);
        self.visits.lock().remove(&hash);
        let _ = self.db(move |s| s.delete_visit_session(&hash)).await;
    }

    /// Whether the roll login a session came from is still live (no [`crate::integrations::Visitors`]:
    /// nothing to ask; a session from before logins were kept: no).
    async fn login_live(self: &Arc<Self>, user: &str, login: Option<&str>) -> bool {
        let Some(login) = login else { return false };
        let Some(v) = self.visitors.get().cloned() else { return true };
        let (user, login) = (user.to_string(), login.to_string());
        tokio::task::spawn_blocking(move || v.session_live(&user, &login)).await.unwrap_or(false)
    }

    /// The scheme, host and port the environment's names answer on here (`https://shop.example`,
    /// or `http://x.apps.localhost:7080` in development).
    pub(crate) fn origin(&self, host: &str) -> String {
        let port = self.cfg.url_port.filter(|p| !((self.cfg.scheme == "http" && *p == 80) || (self.cfg.scheme == "https" && *p == 443)));
        match port {
            Some(p) => format!("{}://{host}:{p}", self.cfg.scheme),
            None => format!("{}://{host}", self.cfg.scheme),
        }
    }

    /// Whose session `token` is in the environment, while it lasts and its person may still open
    /// the project (remembered on this node for `visitor_recheck`, and never past the
    /// environment's access changing).
    /// The answer is who they are: their id (`usr_…`, or `sso:<provider>:<subject>`) and what the
    /// app is shown (`x-roll-visitor`): a provider's visitor's email, or a roll person's id.
    pub(crate) async fn visitor(self: &Arc<Self>, service: &str, env: &str, token: &str) -> Option<(String, String)> {
        let hash = crate::public::token_hash(token);
        let key = crate::env_key(service, env);
        let generation = self.access_gen.load(std::sync::atomic::Ordering::SeqCst);
        let now = code_sql::now_ms();
        let fresh = now - self.cfg.visitor_recheck.as_millis() as i64;
        if let Some(s) = self.visits.lock().get(&hash).cloned()
            && s.env == key
            && s.generation == generation
            && s.checked > fresh
        {
            return (s.until > now).then_some((s.user, s.shown));
        }
        let (h, sid, e) = (hash.clone(), service.to_string(), env.to_string());
        let (user, until, login) = self.db(move |s| s.visit_session(&h, &sid, &e)).await.ok()??;
        if until <= now {
            return None;
        }
        // Their account went, they may no longer open the project, the roll login that let them
        // in ended (they signed out, or revoked it), or the environment no longer lets roll's
        // people in (`signed_in`): the session ends now. A visitor a provider signed in: while
        // what let them in is still in the environment's `sso.allow`.
        // `sso:<entry> <email>`: a group's entry can hold spaces, an email can't.
        let sso = login.as_deref().and_then(|l| l.strip_prefix("sso:")).map(|r| r.rsplit_once(' ').unwrap_or((r, "")));
        let still = match sso {
            // And the provider still vouches for them: an organisation's SSO connection removed,
            // or its domain no longer its, ends its visitors' sessions too.
            Some((entry, email)) => self.access(service, env).await.ok().flatten().and_then(|a| a.sso).is_some_and(|s| s.allow.iter().any(|a| a == entry)) && self.still_vouched(&user, email),
            None => self.access(service, env).await.ok().flatten().is_some_and(|a| a.signed_in) && self.may_open(service, &user).await && self.login_live(&user, login.as_deref()).await,
        };
        if !still {
            self.visits.lock().remove(&hash);
            let _ = self.db(move |s| s.delete_visit_session(&hash)).await;
            return None;
        }
        let mut cache = self.visits.lock();
        if cache.len() >= CACHE_MAX {
            cache.clear();
        }
        let shown = sso.map(|(_, email)| email.to_string()).filter(|e| !e.is_empty()).unwrap_or_else(|| user.clone());
        cache.insert(hash, Seen { env: key, until, generation, checked: now, user: user.clone(), shown: shown.clone() });
        Some((user, shown))
    }
}


/// Who a session is (`user`, the `login` that let them in): what's shown, how they signed in,
/// and the `access.sso` entry that let a provider's visitor in.
fn described(user: &str, login: &str) -> (String, String, Option<String>) {
    match login.strip_prefix("sso:").and_then(|r| r.rsplit_once(' ')) {
        Some((entry, email)) => {
            let how = user.strip_prefix("sso:").and_then(|r| r.split(':').next()).unwrap_or("sso");
            (email.to_string(), how.to_string(), Some(entry.to_string()))
        }
        None => (user.to_string(), "roll".to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_way_back_never_leaves_the_site() {
        assert_eq!(super::local_path("/dash?x=1"), "/dash?x=1");
        assert_eq!(super::local_path("//evil.example/"), "/evil.example/");
        assert_eq!(super::local_path("/\\evil.example"), "/%5Cevil.example");
        assert_eq!(super::local_path("\t/evil.example"), "/%09/evil.example");
        assert_eq!(super::local_path("/\r\nSet-Cookie: x=1"), "/%0D%0ASet-Cookie: x=1");
    }
}

/// The most of an answer's body `…/fetch` reads.
const FETCH_MAX: usize = 256 * 1024;
/// What `POST …/fetch` sends: these methods, at most this many headers (and shows of the answer's),
/// and a body of at most this many bytes.
const SEND_METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
const SEND_HEADERS_MAX: usize = 50;
const SEND_BODY_MAX: usize = 1 << 20;

/// `POST …/environments/{env}/fetch`'s body: `{method?, path?, headers?, body?}` (GET `/` by default).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendAsk {
    pub method: Option<String>,
    pub path: Option<String>,
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    pub body: Option<String>,
}

/// A path on the environment (`/…`, never `//host`), at most 2048 characters.
fn check_path(path: &str) -> Result<()> {
    if !path.starts_with('/') || path.starts_with("//") || path.len() > 2048 || path.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(Error::BadRequest("path is a path on the environment (/…), at most 2048 characters".into()));
    }
    Ok(())
}
