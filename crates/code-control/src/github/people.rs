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
//! - None of these routes names a repo: any node answers (control.db is shared).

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
    expires_at INTEGER NOT NULL
);
"#;

/// How long a started authorization waits for GitHub's redirect.
const STATE_TTL_S: i64 = 10 * 60;
/// The cookie that ties a state to the browser that asked for it.
pub(crate) const COOKIE: &str = "roll_github_oauth";
const CALLBACK: &str = "/v1/code/github/callback";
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
    getrandom::fill(&mut b).expect("system randomness");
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

/// `POST /v1/code/github/me/authorize {owner, return_to}` → `{url}`, and the browser's cookie.
pub async fn authorize(code: &Code, caller: &Caller, body: &Value) -> Result<Response> {
    let hub = hub(code)?;
    let o = managed(code, caller, body.get("owner").and_then(Value::as_str))?;
    let return_to = return_path(body.get("return_to"))?;
    let (state, browser) = (random_b64(24), random_b64(24));
    let now = crate::db::now();
    code.db.write(|c| {
        c.execute("DELETE FROM github_oauth_states WHERE expires_at < ?", [now])?;
        c.execute(
            "INSERT INTO github_oauth_states (hash, owner_id, browser, return_to, expires_at) VALUES (?, ?, ?, ?, ?)",
            params![hash_token(&state), o.id, hash_token(&browser), return_to, now + STATE_TTL_S],
        )?;
        Ok(())
    })?;
    let url = hub.config.authorize_url(&state, &redirect_uri(code)).ok_or_else(|| Error::NotFound("GitHub authorization".into()))?;
    let cookie = format!(
        "{COOKIE}={browser}; Path={CALLBACK}; Max-Age={STATE_TTL_S}; HttpOnly; SameSite=Lax{}",
        if secure(code) { "; Secure" } else { "" }
    );
    let mut r = axum::Json(json!({ "url": url })).into_response();
    r.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).map_err(|e| Error::Internal(e.into()))?);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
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

struct State {
    owner_id: String,
    browser: String,
    return_to: String,
}

fn cookie_value(headers: &HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == COOKIE && !v.is_empty()).then(|| v.to_string())
    })
}

/// Back to the dashboard with `github=<outcome>` (and a `reason` code), the cookie cleared.
fn back(code: &Code, path: &str, outcome: &str, reason: Option<&str>) -> Response {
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
    let clear = format!("{COOKIE}=; Path={CALLBACK}; Max-Age=0; HttpOnly; SameSite=Lax{}", if secure(code) { "; Secure" } else { "" });
    (StatusCode::FOUND, [(header::LOCATION, to), (header::SET_COOKIE, clear), (header::CACHE_CONTROL, "no-store".into())]).into_response()
}

/// `GET /v1/code/github/callback?code&state`: GitHub's redirect after a person authorized the
/// App. The state is taken once and must come with the cookie of the browser that started it;
/// the code becomes the person's tokens, sealed and kept for the owner. Then back to the
/// dashboard: `?github=connected`, or `?github=error&reason=<state|denied|github|sealing>`.
pub async fn callback(code: &Code, q: Callback, headers: &HeaderMap) -> Result<Response> {
    let hub = hub(code)?;
    let Some(state) = q.state.filter(|s| !s.is_empty() && s.len() <= 200) else {
        // "Request user authorization during installation" comes back here without roll's state:
        // nothing to keep (it isn't bound to an owner), so on to the dashboard as after an install.
        if q.setup_action.is_some() {
            return Ok(back(code, "/dashboard/code", "installed", None));
        }
        return Ok(back(code, "/dashboard", "error", Some("state")));
    };
    let hash = hash_token(&state);
    let now = crate::db::now();
    let st = code.db.write(|c| {
        let s = c
            .query_row(
                "SELECT owner_id, browser, return_to FROM github_oauth_states WHERE hash = ? AND expires_at > ?",
                params![hash, now],
                |r| Ok(State { owner_id: r.get(0)?, browser: r.get(1)?, return_to: r.get(2)? }),
            )
            .optional()?;
        c.execute("DELETE FROM github_oauth_states WHERE hash = ?", [&hash])?;
        Ok(s)
    })?;
    let Some(st) = st else { return Ok(back(code, "/dashboard", "error", Some("state"))) };
    let browser = cookie_value(headers).map(|v| hash_token(&v));
    if !browser.is_some_and(|b| crate::constant_eq(b.as_bytes(), st.browser.as_bytes())) {
        return Ok(back(code, &st.return_to, "error", Some("state")));
    }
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
    if let Err(e) = put_tokens(code, &st.owner_id, &t, Some(&who)) {
        tracing::warn!(error = %e, "GitHub authorization: keeping the tokens");
        return Ok(back(code, &st.return_to, "error", Some("sealing")));
    }
    Ok(back(code, &st.return_to, "connected", None))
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
    let hub = hub(code)?;
    let o = managed(code, caller, owner)?;
    let q = q.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let client = &hub.client;
    let read = as_person(code, hub, &o.id, |token| async move {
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
    .await?;
    let Some((found, truncated)) = read else {
        return Err(Error::LandConflict(json!({ "error": "connect GitHub first: roll lists the repositories your own GitHub authorization reaches", "connected": false, "reconnect": false })));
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
    Ok(json!({
        "installations": installations,
        "repos": rows.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "install_url": hub.config.install_url(None),
        "truncated": truncated,
    }))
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
    let Some(hub) = code.github_hub().filter(|_| enabled(code)) else {
        return Err(Error::Forbidden("connecting a GitHub repository needs the admin token: people's own GitHub authorization isn't configured on this server".into()));
    };
    let client = &hub.client;
    let (o, r, inst) = (spec.owner.as_str(), spec.repo.as_str(), spec.installation_id);
    let read = as_person(code, hub, owner_id, |token| async move {
        let repo = match client.user_repository(&token, o, r).await {
            Ok(repo) => Some(repo),
            Err(e) if matches!(e.status(), Some(403 | 404)) => None,
            Err(e) => return Err(e),
        };
        let installs = client.user_installations(&token).await?;
        Ok((repo, installs.items.iter().any(|i| i.id == inst && i.suspended_at.is_none())))
    })
    .await?;
    let Some((repo, installed)) = read else { return Err(not_connected()) };
    let Some(repo) = repo else {
        return Err(Error::Forbidden(format!("your GitHub authorization can't reach {o}/{r}: connect GitHub as someone who can, or install the App on it")));
    };
    if !installed {
        return Err(Error::Forbidden(format!("installation {inst} isn't one your GitHub authorization reaches: connect GitHub again, or install the App on {o}")));
    }
    if !repo.can_push() {
        return Err(Error::Forbidden(format!("you can't push to {o}/{r} on GitHub: importing it makes roll its landing authority, so it needs write access")));
    }
    Ok(())
}
