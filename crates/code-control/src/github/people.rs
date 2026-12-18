//! A person's own GitHub authorization (docs/code/http-api.md, "GitHub"): the App's web flow
//! ("user access tokens" of a GitHub App), kept per roll owner. The App's installations span
//! tenants, so listing every one stays the admin's; a person's token reaches only the
//! repositories the App is installed on *and* they can reach, so through it anyone who manages an
//! owner picks from, and imports, their own.
//!
//! - Tokens are sealed with `ROLL_SECRET_KEY`, bound to the owner and the field, and looked up on
//!   every request (never cached). They never go in a log, an error, an answer or a URL.
//! - The web flow's state is random, single-use and short-lived, kept hashed and bound to the
//!   owner *and* the browser that started it (a second random value in an HttpOnly cookie, set on
//!   the authenticated answer that made the state): someone else's authorization can't be stored
//!   under an owner they control by sending them the link.
//! - Installing the App is a trip of the same kind (`POST …/me/install`): its state rides on
//!   GitHub's install URL and comes back on the setup URL, so the person lands where they left.
//!   GitHub's page for an installation that exists ("Add repositories") drops the state, so the
//!   setup URL also finds the browser's own trip by its cookie: that keeps nothing, it only says
//!   where to go back to. A token is only ever kept from a callback carrying roll's state.
//! - None of these routes names a repo: any node answers (control.db is shared).
//! - The fallback: an owner with an installation bound to it ([`super::bindings`]) needs none of
//!   this, and bots never use it. A person's authorization still lists and imports from an
//!   installation no owner is bound to.
//! - A bind trip (`purpose` `bind`, [`bind_trip`]) is the same trip: its callback hands the token to
//!   [`super::bindings::finish`], which uses it once and never keeps it.

use crate::{Caller, Code, Error, Result, hash_token};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use code_github::UserToken;
use code_github::model::{Installation, Repository};
use code_sql::{OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS github_people (
    -- The roll owner the person authorized for.
    owner_id TEXT PRIMARY KEY,
    github_id INTEGER NOT NULL,
    login TEXT NOT NULL,
    avatar_url TEXT,
    -- Sealed with ROLL_SECRET_KEY to the owner and field.
    access_token TEXT NOT NULL,
    -- Unix seconds; NULL when the App's tokens don't expire.
    access_expires_at INTEGER,
    refresh_token TEXT,
    refresh_expires_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS github_oauth_states (
    -- sha256 of the state sent to GitHub.
    hash TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    -- sha256 of the browser's cookie value.
    browser TEXT NOT NULL,
    -- A dashboard path to go back to.
    return_to TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    -- `bind`: the trip binds an installation to the owner (github/bindings.rs), naming the one to
    -- bind when it's known (after GitHub's install page), and who started it (a roll owner id, or
    -- `admin`). NULL: a person's own authorization.
    purpose TEXT,
    installation_id INTEGER,
    started_by TEXT
);
"#;

/// How long a started authorization waits for GitHub's redirect.
const STATE_TTL_S: i64 = 10 * 60;
/// The cookie that ties a state to the browser that asked for it.
pub(crate) const COOKIE: &str = "roll_github_oauth";
const CALLBACK: &str = "/v1/code/github/callback";
/// Where the cookie goes: the callback and the setup URL, both GitHub's way back.
const COOKIE_PATH: &str = "/v1/code/github";
/// Where a trip back from GitHub goes when it isn't one of roll's (an install started on GitHub).
const NO_TRIP: &str = "/dashboard/code";
/// Bounds of `GET /me/repos`: installations, and pages of 100 repositories in each.
const MAX_INSTALLATIONS: usize = 10;
const MAX_PAGES: u32 = 3;
/// Refresh a token with less than this left.
const REFRESH_AHEAD_S: i64 = 60;

/// The 409 a dead authorization answers (expired, revoked, or GitHub refused the refresh): the
/// stored tokens are gone, and the dashboard asks the person to connect GitHub again.
pub(crate) fn reconnect() -> Error {
    Error::LandConflict(json!({
        "error": "roll's GitHub authorization for this owner expired or was revoked: connect GitHub again",
        "connected": false,
        "reconnect": true,
    }))
}

// ── configuration and callers ──

/// Whether people can authorize the App here: GitHub is on, with the App's client id and secret,
/// and `ROLL_SECRET_KEY` to seal their tokens with.
pub fn enabled(code: &Code) -> bool {
    code.github_hub().is_some_and(|h| h.config.user_auth()) && code.ai.sealer.is_some()
}

fn hub(code: &Code) -> Result<&Arc<super::Hub>> {
    match code.github_hub() {
        Some(h) if enabled(code) => Ok(h),
        _ => Err(Error::NotFound("GitHub authorization (the App's client id and secret, and ROLL_SECRET_KEY, aren't all configured)".into())),
    }
}

/// The owner `name`, if `caller` manages it: 401 anonymous, 404 no such owner, 403 otherwise
/// (another owner, an agent's token, a review app).
fn managed(code: &Code, caller: &Caller, name: Option<&str>) -> Result<crate::model::Owner> {
    let name = name.map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| Error::Invalid("owner is required".into()))?;
    if *caller == Caller::Anonymous {
        return Err(Error::Unauthorized);
    }
    let o = code.owner_or_404(name)?;
    if !Code::manages(caller, &o.id) {
        return Err(Error::Forbidden(format!("only {}'s own sign-in (not an agent's token) connects its GitHub", o.name)));
    }
    Ok(o)
}

// ── storage ──

struct Stored {
    github_id: i64,
    login: String,
    avatar_url: Option<String>,
    /// Sealed, as kept.
    access: String,
    access_expires_at: Option<i64>,
    refresh: Option<String>,
    refresh_expires_at: Option<i64>,
}

fn scope(owner_id: &str, what: &str) -> String {
    format!("github-user:{what}:{owner_id}")
}

fn seal(code: &Code, owner_id: &str, what: &str, value: &str) -> Result<String> {
    let sealer = code.ai.sealer.as_ref().ok_or_else(|| Error::Invalid("GitHub authorization needs ROLL_SECRET_KEY on the server".into()))?;
    Ok(sealer.seal(&scope(owner_id, what), value))
}

fn open(code: &Code, owner_id: &str, what: &str, sealed: &str) -> Result<String> {
    let sealer = code.ai.sealer.as_ref().ok_or_else(|| Error::Invalid("GitHub authorization needs ROLL_SECRET_KEY on the server".into()))?;
    sealer.open(&scope(owner_id, what), sealed).map_err(|_| Error::Internal(anyhow::anyhow!("a stored GitHub authorization doesn't open with this ROLL_SECRET_KEY")))
}

fn stored(code: &Code, owner_id: &str) -> Result<Option<Stored>> {
    Ok(code
        .db
        .sql()
        .query_row(
            "SELECT github_id, login, avatar_url, access_token, access_expires_at, refresh_token, refresh_expires_at FROM github_people WHERE owner_id = ?",
            [owner_id],
            |r| {
                Ok(Stored {
                    github_id: r.get(0)?,
                    login: r.get(1)?,
                    avatar_url: r.get(2)?,
                    access: r.get(3)?,
                    access_expires_at: r.get(4)?,
                    refresh: r.get(5)?,
                    refresh_expires_at: r.get(6)?,
                })
            },
        )
        .optional()?)
}

/// Seal and keep `t` for the owner (with who it is, when the caller knows).
fn put_tokens(code: &Code, owner_id: &str, t: &UserToken, who: Option<&code_github::GitHubUser>) -> Result<()> {
    let access = seal(code, owner_id, "access", &t.access_token)?;
    let refresh = t.refresh_token.as_deref().map(|r| seal(code, owner_id, "refresh", r)).transpose()?;
    let (exp, rexp) = (t.expires_at.map(|s| s as i64), t.refresh_expires_at.map(|s| s as i64));
    let now = crate::db::now();
    code.db.write(|c| {
        match who {
            Some(u) => c.execute(
                "INSERT INTO github_people (owner_id, github_id, login, avatar_url, access_token, access_expires_at, refresh_token, refresh_expires_at, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (owner_id) DO UPDATE SET github_id = excluded.github_id, login = excluded.login, \
                 avatar_url = excluded.avatar_url, access_token = excluded.access_token, access_expires_at = excluded.access_expires_at, \
                 refresh_token = excluded.refresh_token, refresh_expires_at = excluded.refresh_expires_at, updated_at = excluded.updated_at",
                params![owner_id, u.id as i64, u.login, u.avatar_url, access, exp, refresh, rexp, now, now],
            )?,
            None => c.execute(
                "UPDATE github_people SET access_token = ?, access_expires_at = ?, refresh_token = ?, refresh_expires_at = ?, updated_at = ? WHERE owner_id = ?",
                params![access, exp, refresh, rexp, now, owner_id],
            )?,
        };
        Ok(())
    })?;
    Ok(())
}

fn forget_tokens(code: &Code, owner_id: &str) -> Result<()> {
    code.db.write(|c| {
        c.execute("DELETE FROM github_people WHERE owner_id = ?", [owner_id])?;
        c.execute("DELETE FROM github_oauth_states WHERE owner_id = ?", [owner_id])?;
        Ok(())
    })?;
    Ok(())
}

fn random_b64(bytes: usize) -> String {
    use base64::Engine as _;
    let mut b = vec![0u8; bytes];
    roll_crypto::random(&mut b);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

// ── using a person's token ──

fn gh_error(e: code_github::Error) -> Error {
    match e {
        code_github::Error::RateLimited { .. } => Error::Unavailable("GitHub's rate limit for this account is used up; try again in a while".into()),
        code_github::Error::Http(_) => Error::Unavailable("GitHub didn't answer; try again shortly".into()),
        code_github::Error::Status { status, .. } if status >= 500 => Error::Unavailable("GitHub didn't answer; try again shortly".into()),
        e => Error::Internal(e.into()),
    }
}

/// A live access token for the owner: refreshed first when it's about to expire. `None`: nothing
/// is stored (never connected, or disconnected). [`reconnect`] when it can't be renewed.
async fn access_token(code: &Code, hub: &super::Hub, owner_id: &str, force: bool) -> Result<Option<String>> {
    let Some(s) = stored(code, owner_id)? else { return Ok(None) };
    let now = crate::db::now();
    let expiring = s.access_expires_at.is_some_and(|e| e <= now + REFRESH_AHEAD_S);
    if !force && !expiring {
        return Ok(Some(open(code, owner_id, "access", &s.access)?));
    }
    let lock = hub.people_lock(owner_id);
    let _held = lock.lock().await;
    // Another request (here or on another node) may have renewed it meanwhile.
    let Some(s2) = stored(code, owner_id)? else { return Ok(None) };
    if s2.access != s.access && s2.access_expires_at.is_none_or(|e| e > now + REFRESH_AHEAD_S) {
        return Ok(Some(open(code, owner_id, "access", &s2.access)?));
    }
    let refresh = match (&s2.refresh, s2.refresh_expires_at) {
        (Some(r), exp) if exp.is_none_or(|e| e > now) => open(code, owner_id, "refresh", r)?,
        _ => {
            forget_tokens(code, owner_id)?;
            return Err(reconnect());
        }
    };
    match hub.client.refresh_user_token(&refresh).await {
        Ok(t) => {
            put_tokens(code, owner_id, &t, None)?;
            Ok(Some(t.access_token))
        }
        Err(code_github::Error::Auth(_) | code_github::Error::Status { status: 400 | 401 | 403 | 404 | 422, .. }) => {
            // A refresh token works once: one renewed elsewhere since this read is still good.
            if let Some(s3) = stored(code, owner_id)?
                && s3.access != s2.access
            {
                return Ok(Some(open(code, owner_id, "access", &s3.access)?));
            }
            forget_tokens(code, owner_id)?;
            Err(reconnect())
        }
        Err(e) => Err(gh_error(e)),
    }
}

/// Run `f` with the owner's token; a 401 from GitHub renews it once and runs `f` again, and a
/// second one forgets it ([`reconnect`]). `Ok(None)`: the owner hasn't connected GitHub.
async fn as_person<T, F, Fut>(code: &Code, hub: &super::Hub, owner_id: &str, f: F) -> Result<Option<T>>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, code_github::Error>>,
{
    let Some(token) = access_token(code, hub, owner_id, false).await? else { return Ok(None) };
    match f(token).await {
        Ok(v) => return Ok(Some(v)),
        Err(e) if e.status() == Some(401) => {}
        Err(e) => return Err(gh_error(e)),
    }
    let Some(token) = access_token(code, hub, owner_id, true).await? else { return Ok(None) };
    match f(token).await {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.status() == Some(401) => {
            forget_tokens(code, owner_id)?;
            Err(reconnect())
        }
        Err(e) => Err(gh_error(e)),
    }
}

// ── routes ──

/// `GET /v1/code/github/me?owner=`: `enabled` says whether people can authorize here at all (the
/// App with its client id and secret, and `ROLL_SECRET_KEY`); it isn't an error when they can't.
pub async fn me(code: &Code, caller: &Caller, owner: Option<&str>) -> Result<Value> {
    let o = managed(code, caller, owner)?;
    if !enabled(code) {
        return Ok(json!({ "connected": false, "enabled": false }));
    }
    let Some(s) = stored(code, &o.id)? else { return Ok(json!({ "connected": false, "enabled": true })) };
    let now = crate::db::now();
    let access_live = s.access_expires_at.is_none_or(|e| e > now);
    let refresh_live = s.refresh.is_some() && s.refresh_expires_at.is_none_or(|e| e > now);
    if !access_live && !refresh_live {
        return Ok(json!({ "connected": false, "enabled": true }));
    }
    // When it lapses unless used: the refresh token's expiry when there is one.
    let expires_at = if s.refresh.is_some() { s.refresh_expires_at } else { s.access_expires_at };
    Ok(json!({ "connected": true, "enabled": true, "login": s.login, "id": s.github_id, "avatar_url": s.avatar_url, "expires_at": expires_at }))
}

/// A dashboard path: `/…`, not `//…` or `/\…` (another host), one line.
fn return_path(v: Option<&Value>) -> Result<String> {
    let Some(Value::String(p)) = v else { return Err(Error::Invalid("return_to is a dashboard path (/…)".into())) };
    let p = p.trim();
    if !p.starts_with('/') || p.starts_with("//") || p.contains('\\') || p.len() > 1000 || p.chars().any(char::is_control) {
        return Err(Error::Invalid("return_to is a dashboard path (/…)".into()));
    }
    Ok(p.to_string())
}

fn secure(code: &Code) -> bool {
    code.config.api_url.starts_with("https://")
}

fn redirect_uri(code: &Code) -> String {
    format!("{}{CALLBACK}", code.config.api_url.trim_end_matches('/'))
}

/// A trip to GitHub for the owner the body names: a single-use state bound to the owner, the
/// dashboard path to go back to, and the browser (whose cookie value is the second half).
/// The trip's state and the browser's half. `request`: a bot's card the trip answers (§4.6 of
/// docs/code/bots.md), open and for this owner's own person, checked here; and only from that
/// person's own signed-in session (never the admin's or the operator's, nor any token): whoever
/// finishes the trip is whose GitHub the bot then uses.
fn begin(code: &Code, caller: &Caller, via: crate::api::Via, body: &Value) -> Result<(String, String)> {
    let o = managed(code, caller, body.get("owner").and_then(Value::as_str))?;
    let return_to = return_path(body.get("return_to"))?;
    let request = match body.get("request") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => {
            let theirs = matches!(caller, Caller::Owner { id, bot: None, .. } if *id == o.id) && Code::in_person(caller, via);
            if !theirs {
                return Err(Error::Coded(403, "not_your_signin", format!("Only @{} answers a bot's GitHub card, in their own signed-in session: it's their GitHub sign-in.", o.name)));
            }
            Some(crate::bots::github::trip_request(code, &o.id, id)?)
        }
        Some(_) => return Err(Error::Invalid("request is a bot's card id (brq_…)".into())),
    };
    let started_by = request.as_ref().map(|_| o.id.clone());
    let (state, browser) = (random_b64(24), random_b64(24));
    let trip = Trip { owner_id: o.id, browser: String::new(), return_to, purpose: None, installation: None, started_by: None };
    keep_trip(code, &trip, &browser, &state)?;
    Ok((state, browser))
}

/// A bind trip for `owner_id` (`POST /v1/code/owners/{owner}/github/connect`, its caller checked
/// there): GitHub's authorize URL and the browser's cookie.
pub(crate) fn bind_trip(code: &Code, owner_id: &str, by: &str, installation: Option<u64>, return_to: Option<&Value>) -> Result<Response> {
    let hub = hub(code)?;
    let trip = Trip { owner_id: owner_id.into(), browser: String::new(), return_to: return_path(return_to)?, purpose: Some(BIND.into()), installation, started_by: Some(by.into()) };
    let (state, browser) = (random_b64(24), random_b64(24));
    keep_trip(code, &trip, &browser, &state)?;
    let url = hub.config.authorize_url(&state, &redirect_uri(code)).ok_or_else(|| Error::NotFound("GitHub authorization".into()))?;
    trip_answer(code, url, &browser)
}

/// Keeps trip `t` under `state`, for the browser whose cookie value is `browser`.
fn keep_trip(code: &Code, t: &Trip, browser: &str, state: &str) -> Result<()> {
    let now = crate::db::now();
    code.db.write(|c| {
        c.execute("DELETE FROM github_oauth_states WHERE expires_at < ?", [now])?;
        c.execute(
            "INSERT INTO github_oauth_states (hash, owner_id, browser, return_to, expires_at, purpose, installation_id, started_by) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![hash_token(state), t.owner_id, hash_token(browser), t.return_to, now + STATE_TTL_S, t.purpose, t.installation.map(|i| i as i64), t.started_by],
        )?;
        Ok(())
    })?;
    Ok(())
}

fn cookie(code: &Code, value: &str, max_age: i64) -> Result<HeaderValue> {
    let c = format!("{COOKIE}={value}; Path={COOKIE_PATH}; Max-Age={max_age}; HttpOnly; SameSite=Lax{}", if secure(code) { "; Secure" } else { "" });
    HeaderValue::from_str(&c).map_err(|e| Error::Internal(e.into()))
}

/// `{url}` to send the browser to, with the cookie that ties the trip to it.
fn trip_answer(code: &Code, url: String, browser: &str) -> Result<Response> {
    let mut r = axum::Json(json!({ "url": url })).into_response();
    r.headers_mut().insert(header::SET_COOKIE, cookie(code, browser, STATE_TTL_S)?);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `POST /v1/code/github/me/authorize {owner, return_to}` → `{url}`, and the browser's cookie.
pub async fn authorize(code: &Code, caller: &Caller, via: crate::api::Via, body: &Value) -> Result<Response> {
    let hub = hub(code)?;
    let (state, browser) = begin(code, caller, via, body)?;
    let url = hub.config.authorize_url(&state, &redirect_uri(code)).ok_or_else(|| Error::NotFound("GitHub authorization".into()))?;
    trip_answer(code, url, &browser)
}

/// `POST /v1/code/github/me/install {owner, return_to}` → `{url}`, and the browser's cookie:
/// GitHub's page to install the App or change what an installation reaches, coming back to
/// `return_to` through the setup URL. Needs only the App, not people's authorization.
pub async fn install(code: &Code, caller: &Caller, via: crate::api::Via, body: &Value) -> Result<Response> {
    let hub = code.github_hub().ok_or_else(|| Error::NotFound("GitHub (roll's App isn't configured)".into()))?;
    let (state, browser) = begin(code, caller, via, body)?;
    trip_answer(code, hub.config.install_url(Some(&state)), &browser)
}

/// The callback's query.
#[derive(serde::Deserialize)]
pub struct Callback {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    setup_action: Option<String>,
}

/// The setup URL's query: GitHub's after an install (or an update, with "Redirect on update").
#[derive(serde::Deserialize)]
pub struct Setup {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    setup_action: Option<String>,
    #[serde(default)]
    installation_id: Option<u64>,
}

/// A trip's `purpose` when it binds an installation.
const BIND: &str = "bind";

/// A trip to GitHub and back, as kept (the browser's half hashed).
pub(crate) struct Trip {
    pub owner_id: String,
    browser: String,
    pub return_to: String,
    /// `bind`, or none (a person's own authorization).
    purpose: Option<String>,
    /// The installation a bind trip binds, when it's known.
    pub installation: Option<u64>,
    /// Who started a bind trip.
    pub started_by: Option<String>,
}

impl Trip {
    fn binds(&self) -> bool {
        self.purpose.as_deref() == Some(BIND)
    }
}

const TRIP_COLS: &str = "owner_id, browser, return_to, purpose, installation_id, started_by";

fn trip_row(r: &code_sql::Row<'_>, at: usize) -> code_sql::Result<Trip> {
    Ok(Trip {
        owner_id: r.get(at)?,
        browser: r.get(at + 1)?,
        return_to: r.get(at + 2)?,
        purpose: r.get(at + 3)?,
        installation: r.get::<_, Option<i64>>(at + 4)?.map(|i| i as u64),
        started_by: r.get(at + 5)?,
    })
}

/// Every value of the cookie the browser sent (an older one under another path can come too).
fn cookie_values(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == COOKIE && !v.is_empty() && v.len() <= 200).then(|| v.to_string())
        })
        .take(4)
        .collect()
}

/// This browser's cookie value for the trip `st`, when it's the one that started it.
fn browser_of(headers: &HeaderMap, st: &Trip) -> Option<String> {
    cookie_values(headers).into_iter().find(|v| crate::constant_eq(hash_token(v).as_bytes(), st.browser.as_bytes()))
}

/// Takes (once) the trip `state` names.
fn take_state(code: &Code, state: &str) -> Result<Option<Trip>> {
    let hash = hash_token(state);
    let now = crate::db::now();
    Ok(code.db.write(|c| {
        let s = c.query_row(&format!("SELECT {TRIP_COLS} FROM github_oauth_states WHERE hash = ? AND expires_at > ?"), params![hash, now], |r| trip_row(r, 0)).optional()?;
        c.execute("DELETE FROM github_oauth_states WHERE hash = ?", [&hash])?;
        Ok(s)
    })?)
}

/// Takes (once) this browser's newest trip, for a way back that lost roll's state: the trip, and
/// the browser's cookie value that found it.
fn take_browsers(code: &Code, headers: &HeaderMap) -> Result<Option<(Trip, String)>> {
    let browsers: Vec<(String, String)> = cookie_values(headers).into_iter().map(|v| (hash_token(&v), v)).collect();
    if browsers.is_empty() {
        return Ok(None);
    }
    let now = crate::db::now();
    Ok(code.db.write(|c| {
        let mut newest: Option<(i64, String, Trip, String)> = None;
        for (b, value) in &browsers {
            let row = c
                .query_row(
                    &format!("SELECT hash, expires_at, {TRIP_COLS} FROM github_oauth_states WHERE browser = ? AND expires_at > ? ORDER BY expires_at DESC LIMIT 1"),
                    params![b, now],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, trip_row(r, 2)?)),
                )
                .optional()?;
            if let Some((hash, exp, st)) = row
                && newest.as_ref().is_none_or(|n| exp > n.0)
            {
                newest = Some((exp, hash, st, value.clone()));
            }
        }
        let Some((_, hash, st, value)) = newest else { return Ok(None) };
        c.execute("DELETE FROM github_oauth_states WHERE hash = ?", [&hash])?;
        Ok(Some((st, value)))
    })?)
}

/// Back to the dashboard with `github=<outcome>` (and a `reason` code), the cookie cleared.
pub(crate) fn back(code: &Code, path: &str, outcome: &str, reason: Option<&str>) -> Response {
    let (path, fragment) = match path.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (path, None),
    };
    let mut to = format!("{}{path}", code.config.web_url.trim_end_matches('/'));
    to.push(if path.contains('?') { '&' } else { '?' });
    to.push_str(&format!("github={outcome}"));
    if let Some(r) = reason {
        to.push_str(&format!("&reason={r}"));
    }
    if let Some(f) = fragment {
        to.push('#');
        to.push_str(f);
    }
    let clear = format!("{COOKIE}=; Path={COOKIE_PATH}; Max-Age=0; HttpOnly; SameSite=Lax{}", if secure(code) { "; Secure" } else { "" });
    (StatusCode::FOUND, [(header::LOCATION, to), (header::SET_COOKIE, clear), (header::CACHE_CONTROL, "no-store".into())]).into_response()
}

/// On to GitHub's install page, the same browser's trip going on (a new state, the cookie kept).
pub(crate) fn on_to_install(code: &Code, hub: &super::Hub, browser: &str, st: &Trip) -> Result<Response> {
    let state = random_b64(24);
    keep_trip(code, st, browser, &state)?;
    go(code, &hub.config.install_url(Some(&state)), browser)
}

/// A bind trip back from GitHub's install page with the installation's id: on to GitHub's
/// authorize page (it comes straight back for someone who authorized the App already), the same
/// browser's trip going on, now naming the installation. Only the callback after it binds.
fn on_to_authorize(code: &Code, hub: &super::Hub, browser: &str, st: &Trip, installation: u64) -> Result<Response> {
    let state = random_b64(24);
    let next = Trip { installation: Some(installation), purpose: st.purpose.clone(), started_by: st.started_by.clone(), owner_id: st.owner_id.clone(), return_to: st.return_to.clone(), browser: String::new() };
    keep_trip(code, &next, browser, &state)?;
    let url = hub.config.authorize_url(&state, &redirect_uri(code)).ok_or_else(|| Error::NotFound("GitHub authorization".into()))?;
    go(code, &url, browser)
}

fn go(code: &Code, url: &str, browser: &str) -> Result<Response> {
    let to = HeaderValue::from_str(url).map_err(|e| Error::Internal(e.into()))?;
    let headers = [(header::LOCATION, to), (header::SET_COOKIE, cookie(code, browser, STATE_TTL_S)?), (header::CACHE_CONTROL, HeaderValue::from_static("no-store"))];
    Ok((StatusCode::FOUND, headers).into_response())
}

/// What GitHub's setup redirect says happened: installed (or changed), or asked of an
/// organisation's owners (a member who can't install it there).
fn installed(setup_action: Option<&str>) -> &'static str {
    if setup_action == Some("request") { "requested" } else { "installed" }
}

/// `GET /v1/code/github/setup?installation_id&setup_action&state`: GitHub's redirect after the App
/// was installed or changed. Back where the browser's trip started (`?github=installed`, or
/// `requested`): the one its state names, else this browser's newest (an installation's own
/// settings page drops the state); `/dashboard/code` for an install that didn't start in roll. A
/// bind trip back with the installation's id goes on to GitHub's authorize page, whose callback
/// binds it. Nothing is kept here.
pub async fn setup(code: &Code, q: Setup, headers: &HeaderMap) -> Result<Response> {
    let outcome = installed(q.setup_action.as_deref());
    let named = match q.state.as_deref().filter(|s| !s.is_empty() && s.len() <= 200) {
        Some(state) => take_state(code, state)?.and_then(|st| browser_of(headers, &st).map(|b| (st, b))),
        None => None,
    };
    let trip = match named {
        Some(t) => Some(t),
        None => take_browsers(code, headers)?,
    };
    if let Some((st, browser)) = &trip
        && st.binds()
        && outcome == "installed"
        && let (Some(hub), Some(id)) = (code.github_hub().filter(|_| enabled(code)), q.installation_id.or(st.installation))
    {
        return on_to_authorize(code, hub, browser, st, id);
    }
    Ok(back(code, trip.as_ref().map_or(NO_TRIP, |(s, _)| s.return_to.as_str()), outcome, None))
}

/// `GET /v1/code/github/callback?code&state`: GitHub's redirect after a person authorized the
/// App. The state is taken once and must come with the cookie of the browser that started it;
/// the code becomes the person's tokens, sealed and kept for the owner. Then back to the
/// dashboard: `?github=connected` (`installed`/`requested` when an install brought them, with
/// "Request user authorization during installation"), or
/// `?github=error&reason=<state|denied|github|sealing>`. When the App is installed nowhere the
/// person reaches, the trip goes on to GitHub's install page first (a new state, the same browser).
pub async fn callback(code: &Arc<Code>, q: Callback, headers: &HeaderMap) -> Result<Response> {
    let hub = hub(code)?;
    // With "Request user authorization during installation", an install comes back here.
    let installing = q.setup_action.as_deref().map(|a| installed(Some(a)));
    let Some(state) = q.state.filter(|s| !s.is_empty() && s.len() <= 200) else {
        // Without roll's state the code is kept by nobody (it could be anyone's, sent in a link),
        // but the browser's own trip still says where to go back to.
        if let Some(outcome) = installing {
            // Without roll's state nothing is answered either: the trip only says where to go back to.
            let st = take_browsers(code, headers)?;
            return Ok(back(code, st.as_ref().map_or(NO_TRIP, |(s, _)| s.return_to.as_str()), outcome, None));
        }
        return Ok(back(code, "/dashboard", "error", Some("state")));
    };
    let Some(st) = take_state(code, &state)? else { return Ok(back(code, "/dashboard", "error", Some("state"))) };
    let Some(browser) = browser_of(headers, &st) else {
        return Ok(back(code, &st.return_to, "error", Some("state")));
    };
    if q.error.is_some() {
        return Ok(back(code, &st.return_to, "error", Some("denied")));
    }
    let Some(auth_code) = q.code.filter(|c| !c.is_empty() && c.len() <= 500) else {
        return Ok(back(code, &st.return_to, "error", Some("github")));
    };
    let t = match hub.client.exchange_code(&auth_code, &redirect_uri(code)).await {
        Ok(t) => t,
        Err(e) => {
            tracing::info!(error = %e, "GitHub authorization: exchanging the code");
            return Ok(back(code, &st.return_to, "error", Some("github")));
        }
    };
    let who = match hub.client.user(&t.access_token).await {
        Ok(u) => u,
        Err(e) => {
            tracing::info!(error = %e, "GitHub authorization: reading the user");
            return Ok(back(code, &st.return_to, "error", Some("github")));
        }
    };
    if code.db.owner_by_id(&st.owner_id)?.is_none() {
        return Ok(back(code, &st.return_to, "error", Some("state")));
    }
    // A bind uses the token once and never keeps it.
    if st.binds() {
        return super::bindings::finish(code, hub, &st, &browser, t.access_token).await;
    }
    if let Err(e) = put_tokens(code, &st.owner_id, &t, Some(&who)) {
        tracing::warn!(error = %e, "GitHub authorization: keeping the tokens");
        return Ok(back(code, &st.return_to, "error", Some("sealing")));
    }
    if let Some(outcome) = installing {
        resume(code, &st, outcome);
        return Ok(back(code, &st.return_to, outcome, None));
    }
    // Installed nowhere this person reaches: the only next step is installing it, so the trip
    // goes straight on to GitHub's install page (and comes back here after).
    let nowhere = hub.client.user_installations(&t.access_token).await.is_ok_and(|p| p.next.is_none() && p.items.iter().all(|i| i.suspended_at.is_some()));
    if nowhere {
        return on_to_install(code, hub, &browser, &st);
    }
    resume(code, &st, "connected");
    Ok(back(code, &st.return_to, "connected", None))
}

/// A trip a bot's card started came back (`connected`, `installed` or `requested`): the card is
/// answered and the bot's next turn queued, in one write. A failure is logged: the person still
/// lands back in the chat, where the card stays open to press again.
fn resume(code: &Code, st: &State, outcome: &str) {
    let (Some(request), Some(person)) = (&st.request, &st.started_by) else { return };
    if let Err(e) = crate::bots::github::resume(code, request, person, outcome) {
        tracing::warn!(request = %request, error = %e, "GitHub authorization: resuming a bot's card");
    }
}

/// `DELETE /v1/code/github/me?owner=` → 204: the tokens are forgotten here at once, and revoked at
/// GitHub in the background (best effort).
pub async fn disconnect(code: &Code, caller: &Caller, owner: Option<&str>) -> Result<()> {
    let hub = hub(code)?.clone();
    let o = managed(code, caller, owner)?;
    let token = stored(code, &o.id)?.and_then(|s| open(code, &o.id, "access", &s.access).ok());
    forget_tokens(code, &o.id)?;
    if let Some(token) = token {
        tokio::spawn(async move {
            if let Err(e) = hub.client.revoke_user_token(&token).await {
                tracing::info!(error = %e, "GitHub authorization: revoking a token at GitHub");
            }
        });
    }
    Ok(())
}

/// `GET /v1/code/github/me/repos?owner=&q=`: the repositories the App is installed on that the
/// person can reach, newest push first.
pub async fn repos(code: &Code, caller: &Caller, owner: Option<&str>, q: Option<&str>) -> Result<Value> {
    hub(code)?;
    let o = managed(code, caller, owner)?;
    match list_for(code, &o.id, q).await? {
        Signin::Ready(v) => Ok(v),
        Signin::Missing => Err(Error::LandConflict(json!({ "error": "connect GitHub first: roll lists the repositories your own GitHub authorization reaches", "connected": false, "reconnect": false }))),
        Signin::Expired => Err(reconnect()),
    }
}

/// What a kept authorization gave, when it was used: its answer, nothing kept (never connected,
/// or disconnected), or kept and dead (GitHub refused it and its refresh: forgotten now).
pub(crate) enum Signin<T> {
    Ready(T),
    Missing,
    Expired,
}

impl<T> Signin<T> {
    fn from(r: Result<Option<T>>) -> Result<Signin<T>> {
        match r {
            Ok(Some(v)) => Ok(Signin::Ready(v)),
            Ok(None) => Ok(Signin::Missing),
            Err(Error::LandConflict(v)) if v["reconnect"] == true => Ok(Signin::Expired),
            Err(e) => Err(e),
        }
    }
}

/// `GET …/me/repos`' answer for the authorization kept under `auth_owner` (a person's own owner,
/// for a bot's turn: docs/code/bots.md §4.6), read with it on this call. 404 when people can't
/// authorize here.
pub(crate) async fn list_for(code: &Code, auth_owner: &str, q: Option<&str>) -> Result<Signin<Value>> {
    let hub = hub(code)?;
    let q = q.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let client = &hub.client;
    let read = as_person(code, hub, auth_owner, |token| async move {
        let page = client.user_installations(&token).await?;
        let mut truncated = page.next.is_some();
        let live: Vec<Installation> = page.items.into_iter().filter(|i| i.suspended_at.is_none()).collect();
        if live.len() > MAX_INSTALLATIONS {
            truncated = true;
        }
        let mut out: Vec<(Installation, Vec<Repository>)> = Vec::new();
        for inst in live.into_iter().take(MAX_INSTALLATIONS) {
            let mut repos = Vec::new();
            for n in 1..=MAX_PAGES {
                let page = client.user_installation_repositories(&token, inst.id, n).await?;
                repos.extend(page.items);
                if page.next.is_none() {
                    break;
                }
                if n == MAX_PAGES {
                    truncated = true;
                }
            }
            out.push((inst, repos));
        }
        Ok((out, truncated))
    })
    .await;
    let (found, truncated) = match Signin::from(read)? {
        Signin::Ready(v) => v,
        Signin::Missing => return Ok(Signin::Missing),
        Signin::Expired => return Ok(Signin::Expired),
    };
    let connected: Vec<(super::Link, String)> =
        super::linked_repos(code)?.iter().filter_map(|r| super::link_of(r).filter(|l| l.connected).map(|l| (l, r.full_name()))).collect();
    let mut rows: Vec<(Option<u64>, Value)> = Vec::new();
    let mut installations = Vec::new();
    for (inst, list) in &found {
        let account = inst.account.clone().unwrap_or_default();
        installations.push(json!({
            "id": inst.id,
            "account": account.login,
            "account_type": if account.kind.as_deref() == Some("Organization") { "Organization" } else { "User" },
        }));
        for r in list {
            if q.as_ref().is_some_and(|q| !r.full_name.to_ascii_lowercase().contains(q.as_str())) {
                continue;
            }
            let (owner, name) = r.owner_and_name();
            let pushed = r.pushed_at_unix();
            rows.push((
                pushed,
                json!({
                    "owner": owner,
                    "name": name,
                    "full_name": r.full_name,
                    "private": r.private,
                    "default_branch": r.default_branch.clone().unwrap_or_else(|| "main".into()),
                    "pushed_at": pushed,
                    "installation_id": inst.id,
                    "can_import": r.can_push(),
                    "connected_repo": connected.iter().find(|(l, _)| l.matches(&r.full_name)).map(|(_, n)| n.clone()),
                }),
            ));
        }
    }
    // Newest push first; never pushed last.
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    Ok(Signin::Ready(json!({
        "installations": installations,
        "repos": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "install_url": hub.config.install_url(None),
        "truncated": truncated,
    })))
}

fn not_connected() -> Error {
    Error::Forbidden("connect GitHub first (POST /v1/code/github/me/authorize): importing a repository goes through your own GitHub authorization".into())
}

/// May `caller`, who isn't the admin, import `spec` for owner `owner_id`? They manage the owner,
/// and the owner's GitHub authorization reaches the repository (they can push to it) through the
/// installation they named. 403 otherwise, saying to connect GitHub.
pub(crate) async fn check_import(code: &Code, caller: &Caller, owner_id: &str, spec: &super::Spec) -> Result<()> {
    if !Code::manages(caller, owner_id) {
        return Err(Error::Forbidden("connecting a GitHub repository needs the owner's own sign-in (not an agent's token)".into()));
    }
    check_reach(code, owner_id, spec).await
}

/// [`reach`] as `POST /v1/code/repos`' refusals, for the authorization kept under `auth_owner`.
pub(crate) async fn check_reach(code: &Code, auth_owner: &str, spec: &super::Spec) -> Result<()> {
    if code.github_hub().filter(|_| enabled(code)).is_none() {
        return Err(Error::Forbidden("connecting a GitHub repository needs the admin token: people's own GitHub authorization isn't configured on this server".into()));
    }
    let (o, r, inst) = (spec.owner.as_str(), spec.repo.as_str(), spec.installation_id);
    match reach(code, auth_owner, spec).await? {
        Signin::Missing => Err(not_connected()),
        Signin::Expired => Err(reconnect()),
        Signin::Ready(Reach::Pushable { .. }) => Ok(()),
        Signin::Ready(Reach::Unseen) => Err(Error::Forbidden(format!("your GitHub authorization can't reach {o}/{r}: connect GitHub as someone who can, or install the App on it"))),
        Signin::Ready(Reach::NotInstalled) => Err(Error::Forbidden(format!("installation {inst} isn't one your GitHub authorization reaches: connect GitHub again, or install the App on {o}"))),
        Signin::Ready(Reach::ReadOnly) => Err(Error::Forbidden(format!("you can't push to {o}/{r} on GitHub: importing it makes roll its landing authority, so it needs write access"))),
    }
}

/// What a person's authorization says of a repository to import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// They can push to it, through an installation they reach; whether GitHub says it's private.
    Pushable { private: bool },
    /// GitHub doesn't show it to them (no such repository, or the App isn't on it).
    Unseen,
    /// The installation named isn't one they reach.
    NotInstalled,
    /// They read it but can't push.
    ReadOnly,
}

/// What the authorization kept under `auth_owner` reaches of `spec`, read with it on this call
/// (`GET /repos/{o}/{r}` and `/user/installations`, the person's token). 404 when people can't
/// authorize here.
pub(crate) async fn reach(code: &Code, auth_owner: &str, spec: &super::Spec) -> Result<Signin<Reach>> {
    let hub = hub(code)?;
    let client = &hub.client;
    let (o, r, inst) = (spec.owner.as_str(), spec.repo.as_str(), spec.installation_id);
    let read = as_person(code, hub, auth_owner, |token| async move {
        let repo = match client.user_repository(&token, o, r).await {
            Ok(repo) => Some(repo),
            Err(e) if matches!(e.status(), Some(403 | 404)) => None,
            Err(e) => return Err(e),
        };
        let installs = client.user_installations(&token).await?;
        Ok((repo, installs.items.iter().any(|i| i.id == inst && i.suspended_at.is_none())))
    })
    .await;
    Ok(match Signin::from(read)? {
        Signin::Ready((None, _)) => Signin::Ready(Reach::Unseen),
        Signin::Ready((Some(_), false)) => Signin::Ready(Reach::NotInstalled),
        Signin::Ready((Some(repo), true)) => Signin::Ready(if repo.can_push() { Reach::Pushable { private: repo.private } } else { Reach::ReadOnly }),
        Signin::Missing => Signin::Missing,
        Signin::Expired => Signin::Expired,
    })
}
