//! A person's own connection to an `oauth` upstream (docs/mcp.md, "A person's own sign-in"):
//! they start it signed in to roll, authorize roll at the upstream's authorization server, and
//! come back to roll with a code; from then on a call of that upstream's tools for them goes out
//! with their token, and nobody else's ever does.
//!
//! - **Only a person, in their session.** A token never starts or finishes a sign-in, and never
//!   disconnects one. The `state` is the session's that started it, kept as a hash, and taken
//!   once whoever presents it.
//! - **Their tokens are sealed** with rolld's key to the person, the upstream and the
//!   authorization server that issued them, and opened as exactly those on every use: a row moved
//!   to another person or upstream doesn't open. They're never answered, logged or printed.
//! - **Stepped up only by its person.** An upstream that answers their token 403
//!   `insufficient_scope` puts the connection in `step_up`, wanting what it had and what was
//!   asked; the call answers 409 `step_up`, and only the person connecting again in their browser
//!   gets the wider tokens. roll never asks for more scope on its own.
//! - **Refreshed when they lapse**, one refresh at a time (a refresh token is often good once):
//!   this node's lock, then the row's hold across nodes. A refresh the authorization server
//!   refuses ends the connection until its person connects again.

use super::oauth::{Client, GrantError, Server};
use super::{Failure, G, Gateway, Lane, Secret, blocking, by, refuse};
use axum::extract::{Path, State};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use roll_access::Error;
use roll_access::upstreams::{self, Auth, Connect, Connection, OauthClient, Upstream, verifier_bound};
// What each value is sealed to: roll-access's, where the reseal after a key rotation reads them too.
pub(super) use roll_access::upstreams::{client_bound, tokens_bound};
use roll_auth::scope::Action;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Where the browser lands after a sign-in when the start named nowhere.
const LANDING: &str = "/dashboard/access";
/// A token is refreshed this long before it lapses.
const REFRESH_AHEAD_MS: i64 = 60_000;
/// How long a refresh another request is making is waited for.
const REFRESH_WAIT: Duration = Duration::from_secs(10);

pub(super) fn routes() -> Router<Arc<Gateway>> {
    Router::new()
        .route("/v1/mcp/upstreams/{id}/connect", post(start))
        .route("/v1/mcp/upstreams/{id}/connect/callback", get(callback))
        .route("/v1/mcp/upstreams/{id}/connect/client", get(client_document))
        .route("/v1/mcp/upstreams/{id}/connection", delete(disconnect))
        .route("/v1/mcp/upstreams/{id}/connections", get(connected))
        .route("/v1/mcp/upstreams/{id}/connections/{user}", delete(drop_one))
}

/// The person a request acts for: whoever the gate signed in, by their session or by a token of
/// theirs (which acts within their session). The operator's token and a machine client's act for
/// nobody.
pub(super) fn person(ext: &Extensions) -> Option<&roll_auth::SignedIn> {
    ext.get::<roll_auth::SignedIn>()
}

/// The person in their own session: what starts, finishes and ends a connection.
pub(super) fn in_session(ext: &Extensions) -> Result<roll_auth::SignedIn, Box<Response>> {
    if roll_auth::Grant::on(ext).is_some() {
        return Err(Box::new(refuse(StatusCode::FORBIDDEN, "session_only", "a token never signs a person in to an upstream, or out: they do it signed in to roll")));
    }
    match person(ext).filter(|p| !p.session.is_empty()) {
        Some(p) => Ok(p.clone()),
        None => Err(Box::new(refuse(StatusCode::FORBIDDEN, "no_person", "connecting to an upstream takes a person signed in to roll: the operator's token acts for nobody"))),
    }
}

/// A path on the dashboard: where a sign-in may land.
fn landing_ok(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//") && path.len() <= 512 && path.bytes().all(|b| (0x21..0x7f).contains(&b) && b != b'\\')
}

/// A person's connection as their own answers show it.
pub(super) fn own_view(c: &Connection) -> Value {
    json!({ "state": c.state, "why": c.why, "issuer": c.issuer, "scopes": c.scopes, "wanted_scopes": c.wanted_scopes, "since": c.since, "expires_at": c.expires_at, "connected_at": c.connected_at, "refreshed_at": c.refreshed_at, "via": c.via })
}

/// `POST /v1/mcp/upstreams/{id}/connect {return_to?}` → `{authorize_url, expires_in}`: where the
/// person's browser goes to authorize roll at the upstream. `return_to` is a path on the
/// dashboard to land on after.
async fn start(State(g): G, Path(id): Path<String>, ext: Extensions, body: axum::body::Bytes) -> Result<Response, Error> {
    let who = match in_session(&ext) {
        Ok(p) => p,
        Err(r) => return Ok(*r),
    };
    let body: Value = if body.iter().all(u8::is_ascii_whitespace) { json!({}) } else { serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))? };
    let fields = body.as_object().ok_or_else(|| Error::BadRequest("the body is a JSON object".into()))?;
    if let Some(k) = fields.keys().find(|k| k.as_str() != "return_to") {
        return Err(Error::BadRequest(format!("unknown field {k:?}: a sign-in takes return_to")));
    }
    let return_to = return_to(fields)?;
    let up = g.oauth_upstream(&id).await?;
    g.must_reach(&up, &who.user).await?;
    g.begin(&up, &who, return_to).await
}

/// A sign-in's `return_to`: a path on the dashboard, or Connections.
pub(super) fn return_to(fields: &serde_json::Map<String, Value>) -> Result<String, Error> {
    match fields.get("return_to") {
        None | Some(Value::Null) => Ok(LANDING.to_string()),
        Some(Value::String(p)) if landing_ok(p) => Ok(p.clone()),
        Some(_) => Err(Error::BadRequest("return_to is a path on roll's dashboard (/app/…)".into())),
    }
}

impl Gateway {
    /// Start `who`'s sign-in to `up` (which they may reach): `{authorize_url, expires_in}`, or the
    /// refusal that says why not.
    pub(super) async fn begin(&self, up: &Upstream, who: &roll_auth::SignedIn, return_to: String) -> Result<Response, Error> {
        let g = self;
        let Some(seal) = g.settings.seal.clone() else { return Err(Error::BadRequest("people's connections aren't on this server (they need ROLL_SECRET_KEY)".into())) };
        let unreachable = |why: String| refuse(StatusCode::BAD_GATEWAY, "upstream_unreachable", format!("{}'s sign-in couldn't be started: {why}", up.name));
        let protected = match g.protected_resource(up).await {
            Ok(p) => p,
            Err(why) => return Ok(unreachable(why)),
        };
        // The authorization server is the upstream's first word on it, kept: one it names later
        // gets nobody's sign-in until the operator registers the upstream again.
        let wanted = up.oauth.as_ref().and_then(|o| o.issuer.clone()).unwrap_or_else(|| protected.issuers[0].clone());
        let (a, uid, w) = (g.access.clone(), up.id.clone(), wanted);
        let issuer = blocking(move || a.pin_issuer(&uid, &w)).await?;
        if !protected.issuers.contains(&issuer) {
            return Ok(refuse(StatusCode::CONFLICT, "issuer_changed", format!("{} no longer names the authorization server it was registered with: an operator registers it again", up.name)));
        }
        let server = match g.authorization_server(&issuer).await {
            Ok(s) => s,
            Err(why) => return Ok(unreachable(why)),
        };
        let client = match g.client_at(up, &server).await {
            Ok(c) => c,
            Err(r) => return Ok(*r),
        };
        let scopes = up.oauth.as_ref().and_then(|o| o.scopes.clone()).or(protected.scopes);
        // A step-up's: what the connection had and what the upstream asked for, besides.
        let scopes = match g.connection(up, &who.user).await.ok().flatten().and_then(|c| c.wanted_scopes) {
            Some(wanted) => upstreams::scope_union(scopes.as_deref(), &wanted).or(Some(wanted)),
            None => scopes,
        };
        let (state, verifier) = (upstreams::new_state(), Secret(upstreams::new_state()));
        let authorize_url = match g.authorize_url(&server, &client.id, &g.redirect(&up.id), &state, &verifier.0, &protected.resource, scopes.as_deref()) {
            Ok(u) => u,
            Err(why) => return Ok(unreachable(why)),
        };
        let pending = Connect {
            upstream_id: up.id.clone(),
            user_id: who.user.clone(),
            session_id: who.session.clone(),
            issuer,
            resource: protected.resource,
            client_id: client.id,
            verifier_sealed: seal.seal(&verifier_bound(&up.id, &who.user), &verifier.0).map_err(Error::Internal)?,
            scopes,
            return_to,
        };
        let a = g.access.clone();
        blocking(move || a.begin_connect(&state, &pending)).await?;
        Ok(Json(json!({ "authorize_url": authorize_url, "expires_in": upstreams::CONNECT_FOR_MS / 1000 })).into_response())
    }
}

/// `GET /v1/mcp/upstreams/{id}/connect/callback?code=&state=`: the authorization server sent the
/// person's browser back. The `state` is taken (it works once) and must be this session's and
/// this upstream's; the code is exchanged with the verifier kept for it; the tokens are sealed
/// to the person. Then the browser goes to the dashboard, told how it went and nothing else.
async fn callback(State(g): G, Path(id): Path<String>, ext: Extensions, axum::extract::RawQuery(query): axum::extract::RawQuery) -> Result<Response, Error> {
    let who = match in_session(&ext) {
        Ok(p) => p,
        Err(r) => return Ok(*r),
    };
    let query = query.unwrap_or_default();
    let param = |name: &str| url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).filter(|v| !v.is_empty() && v.len() <= 4096);
    let Some(state) = param("state") else { return Ok(g.land(LANDING, None, "expired")) };
    let a = g.access.clone();
    let Some(pending) = blocking(move || a.take_connect(&state)).await? else { return Ok(g.land(LANDING, None, "expired")) };
    let (up, _) = match g.read(&id).await {
        Ok(found) => found,
        Err(_) => return Ok(g.land(LANDING, None, "expired")),
    };
    // Someone else's sign-in (their `state` in this browser) connects nobody: not the account
    // they chose to this person, nor this person's to them.
    if pending.upstream_id != up.id || pending.user_id != who.user || pending.session_id != who.session {
        return Ok(g.land(LANDING, None, "mismatch"));
    }
    let done = |how: &str| g.land(&pending.return_to, Some(&up.name), how);
    if param("error").is_some() {
        return Ok(done("denied"));
    }
    let (Some(code), Some(seal), Auth::Oauth) = (param("code"), g.settings.seal.clone(), up.auth) else { return Ok(done("failed")) };
    let failed = |why: &str| {
        tracing::info!(upstream = %up.id, "a person's sign-in to an upstream MCP server didn't finish: {why}");
        done("failed")
    };
    if up.oauth.as_ref().and_then(|o| o.issuer.as_deref()) != Some(pending.issuer.as_str()) {
        return Ok(failed("the upstream's authorization server changed"));
    }
    let server = match g.authorization_server(&pending.issuer).await {
        Ok(s) => s,
        Err(why) => return Ok(failed(&why)),
    };
    // The server that sent the browser back names itself where it says it does (RFC 9207).
    match param("iss") {
        Some(iss) if iss.trim_end_matches('/') != server.issuer.trim_end_matches('/') => return Ok(failed("another authorization server answered")),
        None if server.names_itself => return Ok(failed("the authorization server didn't name itself")),
        _ => {}
    }
    let client = match g.client_of(&up).await {
        Ok(c) if c.id == pending.client_id => c,
        _ => return Ok(failed("roll's client there changed")),
    };
    let Ok(verifier) = seal.open(&verifier_bound(&up.id, &who.user), &pending.verifier_sealed).map(Secret) else { return Ok(failed("the sign-in can't be opened with this server's ROLL_SECRET_KEY")) };
    let redirect = g.redirect(&up.id);
    let form = [("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", redirect.as_str()), ("code_verifier", verifier.0.as_str()), ("resource", pending.resource.as_str())];
    let granted = match g.grant(&server, &client, &form).await {
        Ok(t) => t,
        Err(GrantError::Denied(code)) => return Ok(failed(&format!("the authorization server refused the code ({code})"))),
        Err(GrantError::Unreachable(why)) => return Ok(failed(&why)),
    };
    let sealed = seal.seal(&tokens_bound(&up.id, &who.user, &pending.issuer), &tokens_text(&granted.access, granted.refresh.as_ref())).map_err(Error::Internal)?;
    let expires_at = granted.expires_in.map(|s| code_sql_now() + s * 1000);
    let scopes = granted.scope.or(pending.scopes.clone());
    let (a, uid, user, handle, issuer, resource) = (g.access.clone(), up.id.clone(), who.user.clone(), who.handle.clone(), pending.issuer.clone(), pending.resource.clone());
    let stored = blocking(move || {
        a.connect(&uid, &user, &handle, &issuer, &resource, &sealed, scopes.as_deref(), expires_at)?;
        a.connection_event("connect", &uid, &user, &user, json!({ "issuer": issuer }));
        Ok(())
    })
    .await;
    if let Err(e) = stored {
        return Ok(failed(&e.to_string()));
    }
    g.forget_lane(&Lane::of(&up, &who.user));
    tracing::info!(upstream = %up.id, user = %who.user, "a person connected their account to an upstream MCP server");
    // A person's own is reviewed by them as they connect: what it lists to them is pinned now.
    if up.personal_to(&who.user)
        && let Err(why) = g.pin_own(&up, &who.user).await
    {
        tracing::info!(upstream = %up.id, "a person's own upstream couldn't be read as they connected: {why}");
    }
    Ok(done("connected"))
}

/// `GET /v1/mcp/upstreams/{id}/connect/client`: roll's Client ID Metadata Document for this
/// upstream's authorization server, which fetches it (public: it holds nothing but who roll is
/// and where a code may be sent).
async fn client_document(State(g): G, Path(id): Path<String>) -> Result<Response, Error> {
    let (a, i) = (g.access.clone(), id.clone());
    // By id alone: the URL an authorization server holds doesn't move when an upstream is renamed.
    let up = blocking(move || a.upstream(&i)).await?.filter(|u| u.id == id && u.auth == Auth::Oauth).ok_or_else(|| Error::NotFound("no such client".into()))?;
    let doc = json!({
        "client_id": g.document_url(&up.id),
        "client_name": "roll",
        "client_uri": g.settings.web_url.trim_end_matches('/'),
        "redirect_uris": [g.redirect(&up.id)],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    Ok(([(axum::http::header::CACHE_CONTROL, "public, max-age=300")], Json(doc)).into_response())
}

/// `DELETE /v1/mcp/upstreams/{id}/connection`: the person ends their own connection.
async fn disconnect(State(g): G, Path(id): Path<String>, ext: Extensions) -> Result<Response, Error> {
    let who = match in_session(&ext) {
        Ok(p) => p,
        Err(r) => return Ok(*r),
    };
    let up = g.oauth_upstream(&id).await?;
    if up.person.is_some() {
        if !up.personal_to(&who.user) {
            return Err(Error::NotFound(format!("no upstream {id} that takes a sign-in")));
        }
        // A person's own goes with their connection to it: nothing of it is left behind.
        return g.forget_own(&up, &who.user, "disconnect").await.map(|()| StatusCode::NO_CONTENT.into_response());
    }
    g.end(&up, &who.user, "disconnect", &who.user).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /v1/mcp/upstreams/{id}/connections`: who is connected (the operator's view; no token).
async fn connected(State(g): G, Path(id): Path<String>, ext: Extensions) -> Result<Json<Value>, Error> {
    let up = g.must_manage(&id, &ext).await?;
    let a = g.access.clone();
    Ok(Json(json!(blocking(move || a.connections(&up.id)).await?)))
}

/// `DELETE /v1/mcp/upstreams/{id}/connections/{user}`: the operator drops one person's connection.
async fn drop_one(State(g): G, Path((id, user)): Path<(String, String)>, ext: Extensions) -> Result<StatusCode, Error> {
    let up = g.must_manage(&id, &ext).await?;
    g.end(&up, &user, "drop", &by(&ext)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn code_sql_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A person's tokens as they're sealed.
pub(super) fn tokens_text(access: &Secret, refresh: Option<&Secret>) -> String {
    json!({ "access": access.0, "refresh": refresh.map(|r| r.0.as_str()) }).to_string()
}

struct Tokens {
    access: Secret,
    refresh: Option<Secret>,
}

impl Gateway {
    /// Where an authorization server sends a person's browser back for this upstream.
    pub(super) fn redirect(&self, upstream: &str) -> String {
        format!("{}/v1/mcp/upstreams/{upstream}/connect/callback", self.settings.api_url.trim_end_matches('/'))
    }

    fn document_url(&self, upstream: &str) -> String {
        format!("{}/v1/mcp/upstreams/{upstream}/connect/client", self.settings.api_url.trim_end_matches('/'))
    }

    /// The dashboard, told how a sign-in went: `?mcp_connect=connected|denied|failed|expired|mismatch`
    /// and the upstream's name. Only ever a page of roll's own.
    fn land(&self, path: &str, upstream: Option<&str>, how: &str) -> Response {
        let web = self.settings.web_url.trim_end_matches('/');
        let at = |p: &str| url::Url::parse(&format!("{web}{p}")).ok().filter(|u| url::Url::parse(web).is_ok_and(|w| w.origin() == u.origin()));
        let Some(mut url) = at(path).or_else(|| at(LANDING)) else { return refuse(StatusCode::OK, how, "the sign-in is over: go back to roll") };
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("mcp_connect", how);
            if let Some(name) = upstream {
                q.append_pair("mcp_upstream", name);
            }
        }
        Redirect::to(url.as_str()).into_response()
    }

    /// Whether person `user` may connect to `up`: anyone who signs in to roll, to one of the
    /// deployment's; to a project's, someone whose role there reads it (asked of their grant as it
    /// is now: these routes have no catalogue row, so the gate decided nothing). Anyone else is
    /// told there's no such upstream.
    async fn must_reach(&self, up: &Upstream, user: &str) -> Result<(), Error> {
        if up.deployment_wide() || up.personal_to(user) {
            return Ok(());
        }
        if up.person.is_some() {
            return Err(Error::NotFound(format!("no upstream {} that takes a sign-in", up.name)));
        }
        let (a, u, id) = (self.access.clone(), user.to_string(), up.id.clone());
        let reaches = blocking(move || Ok(a.person_reaches(&u, "mcp", upstreams::KIND, &id, Action::Read).unwrap_or(false))).await?;
        if reaches { Ok(()) } else { Err(Error::NotFound(format!("no upstream {} that takes a sign-in", up.name))) }
    }

    /// An upstream that takes people's own sign-in, by id or name: any other is not there to
    /// connect to.
    async fn oauth_upstream(&self, id: &str) -> Result<Upstream, Error> {
        let (up, _) = self.read(id).await?;
        if up.auth != Auth::Oauth {
            return Err(Error::NotFound(format!("no upstream {id} that takes a sign-in")));
        }
        Ok(up)
    }

    /// roll's client at an upstream's authorization server as stored, its secret opened.
    pub(super) async fn client_of(&self, up: &Upstream) -> Result<Client, String> {
        let (a, id) = (self.access.clone(), up.id.clone());
        let stored = blocking(move || a.upstream_client(&id)).await.map_err(|e| e.to_string())?.ok_or("roll has no client there yet")?;
        self.opened(up, stored)
    }

    fn opened(&self, up: &Upstream, stored: OauthClient) -> Result<Client, String> {
        let secret = match &stored.sealed {
            Some(sealed) => Some(Secret(self.settings.seal.as_ref().ok_or("no key to open with")?.open(&client_bound(&up.id), sealed).map_err(|_| "roll's client secret there can't be opened with this server's ROLL_SECRET_KEY".to_string())?)),
            None => None,
        };
        Ok(Client { id: stored.client_id, secret })
    }

    /// roll's client at the authorization server: the operator's, else the one roll made before,
    /// else a Client ID Metadata Document where the server takes one, else a dynamic registration
    /// (kept, so there's one per upstream).
    pub(super) async fn client_at(&self, up: &Upstream, server: &Server) -> Result<Client, Box<Response>> {
        let internal = |e: String| Box::new(refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", e));
        let (a, id) = (self.access.clone(), up.id.clone());
        if let Some(stored) = blocking(move || a.upstream_client(&id)).await.map_err(|e| internal(e.to_string()))? {
            return self.opened(up, stored).map_err(internal);
        }
        let documented = server.documents && (self.settings.api_url.starts_with("https://") || self.settings.allow_private);
        let made = if documented {
            OauthClient { client_id: self.document_url(&up.id), how: "document".into(), sealed: None }
        } else if server.registration_endpoint.is_some() {
            let c = self.register_client(server, &self.redirect(&up.id)).await.map_err(|why| Box::new(refuse(StatusCode::BAD_GATEWAY, "upstream_unreachable", format!("{}'s sign-in couldn't be started: {why}", up.name))))?;
            let sealed = match (&c.secret, &self.settings.seal) {
                (Some(s), Some(seal)) => Some(seal.seal(&client_bound(&up.id), &s.0).map_err(internal)?),
                _ => None,
            };
            OauthClient { client_id: c.id, how: "registered".into(), sealed }
        } else {
            return Err(Box::new(refuse(
                StatusCode::CONFLICT,
                "no_client",
                format!("{}'s authorization server takes neither a client metadata document nor dynamic registration: register roll there (redirect {}) and register the upstream with oauth.client_id", up.name, self.redirect(&up.id)),
            )));
        };
        let (a, id) = (self.access.clone(), up.id.clone());
        let kept = blocking(move || a.keep_client(&id, &made)).await.map_err(|e| internal(e.to_string()))?;
        self.opened(up, kept).map_err(internal)
    }

    /// A person's connection to an upstream, as stored.
    pub(super) async fn connection(&self, up: &Upstream, user: &str) -> Result<Option<Connection>, Failure> {
        let (a, id, user) = (self.access.clone(), up.id.clone(), user.to_string());
        blocking(move || a.connection(&id, &user)).await.map_err(|_| Failure::Unreachable("the connection couldn't be read".into()))
    }

    /// Why a person can't use an upstream as themselves now, if they can't.
    pub(super) fn unusable(&self, up: &Upstream, conn: Option<&Connection>) -> Option<Failure> {
        let connect = "connect signed in to roll (the dashboard's Connections page)";
        match conn {
            None => Some(Failure::Person { code: "not_connected", message: format!("you haven't connected your own account to {}: {connect}", up.name) }),
            Some(c) if !c.connected() => Some(Failure::Person { code: "reconnect", message: format!("your connection to {} stopped working ({}): {connect} again", up.name, c.why.as_deref().unwrap_or("its tokens lapsed")) }),
            Some(_) => None,
        }
    }

    fn open_tokens(&self, up: &Upstream, conn: &Connection) -> Result<Tokens, Failure> {
        let unopened = || Failure::Unreachable("this person's connection can't be opened with this server's ROLL_SECRET_KEY: they connect again".into());
        let (Some(seal), Some(sealed)) = (&self.settings.seal, &conn.sealed) else { return Err(unopened()) };
        // Opened as this person's, at this upstream, from this issuer: a row that isn't all three doesn't open.
        let text = seal.open(&tokens_bound(&up.id, &conn.user, &conn.issuer), sealed).map_err(|_| unopened())?;
        let v: Value = serde_json::from_str(&text).map_err(|_| unopened())?;
        let access = v["access"].as_str().map(|s| Secret(s.to_string())).ok_or_else(unopened)?;
        Ok(Tokens { access, refresh: v["refresh"].as_str().map(|s| Secret(s.to_string())) })
    }

    /// The connection's tokens stopped working: they're dropped, it waits for its person, and
    /// the audit log says so. The refusal the caller gets.
    pub(super) async fn lapsed(&self, up: &Upstream, conn: &Connection, why: &str) -> Failure {
        let (a, id, user, version, why2) = (self.access.clone(), up.id.clone(), conn.user.clone(), conn.version, why.to_string());
        let marked = blocking(move || {
            let marked = a.needs_reconnect(&id, &user, version, &why2)?;
            if marked {
                a.connection_event("reconnect", &id, &user, "roll", json!({ "why": why2 }));
            }
            Ok(marked)
        })
        .await;
        self.forget_lane(&Lane::of(up, &conn.user));
        if matches!(marked, Ok(true)) {
            tracing::info!(upstream = %up.id, user = %conn.user, "a person's connection to an upstream MCP server needs a reconnect: {why}");
        }
        let now = Connection { state: "reconnect".into(), why: Some(why.to_string()), since: Some(code_sql::now_ms()), sealed: None, ..conn.clone() };
        self.unusable(up, Some(&now)).unwrap_or_else(|| Failure::Unreachable(why.to_string()))
    }

    /// The upstream answered `user`'s token 403 `insufficient_scope`, asking for `asked`: their
    /// connection goes to `step_up` for the union (audited once per widening: scope names, never a
    /// token), and the caller is told to have them connect again. Their tokens are left as they
    /// are: nothing is asked of the authorization server until the person asks for it.
    pub(super) async fn step_up(&self, up: &Upstream, user: &str, asked: &str) -> Failure {
        let (a, id, u, ask, base) = (self.access.clone(), up.id.clone(), user.to_string(), asked.to_string(), up.oauth.as_ref().and_then(|o| o.scopes.clone()));
        let stepped = blocking(move || {
            let stepped = a.step_up(&id, &u, &ask, base.as_deref())?;
            if let Some((wanted, true)) = &stepped {
                a.connection_event("step_up", &id, &u, "roll", json!({ "asked": ask, "scopes": wanted }));
            }
            Ok(stepped)
        })
        .await;
        match stepped {
            Ok(Some((wanted, changed))) => {
                if changed {
                    tracing::info!(upstream = %up.id, user = %user, "an upstream MCP server asked for more scope than a person's connection has: it waits for them to connect again");
                }
                // Its scope words are its own text: counted in roll's words, and kept apart.
                let said = |s: &str, more: &str| roll_access::upstreams::scopes_said(s, more);
                Failure::StepUp {
                    message: format!(
                        "{} needs more of your authorization than your connection grants (it asked for {}): connect again signed in to roll (the dashboard's Connections page) and approve {} there. roll never widens a connection on its own",
                        up.name,
                        said(asked, " more"),
                        said(&wanted, "")
                    ),
                    asked: asked.to_string(),
                }
            }
            Ok(None) => Failure::Unreachable(Failure::Scope(asked.to_string()).words()),
            Err(_) => Failure::Unreachable("the connection couldn't be read".into()),
        }
    }

    /// The person's access token for one request: read, opened as theirs, and refreshed first
    /// when it's about to lapse or (`renew`) the upstream just refused it. One that came through
    /// their enterprise sign-in (`ema.rs`) is used only while that sign-in lasts, and is got again
    /// through it (there's no refresh token) when it's due; a person with none gets one through
    /// it when they may.
    pub(super) async fn person_token(&self, up: &Upstream, lane: &Lane, user: &str, renew: bool) -> Result<Secret, Failure> {
        let conn = self.current_connection(up, lane, user).await?;
        if conn.as_ref().is_none_or(|c| !c.connected()) && self.ema_eligible(up, user, lane.session.as_deref()).await {
            return self.ema_token(up, lane, conn.as_ref().map(|c| c.version)).await;
        }
        if let Some(f) = self.unusable(up, conn.as_ref()) {
            return Err(f);
        }
        let Some(conn) = conn else { return Err(Failure::Unreachable("the connection is gone".into())) };
        // Tokens from an authorization server the upstream isn't registered with now go nowhere.
        if up.oauth.as_ref().and_then(|o| o.issuer.as_deref()) != Some(conn.issuer.as_str()) {
            return Err(self.lapsed(up, &conn, "the upstream's authorization server changed").await);
        }
        let tokens = self.open_tokens(up, &conn)?;
        let now = code_sql_now();
        let due = renew || conn.expires_at.is_some_and(|at| at - now < REFRESH_AHEAD_MS);
        if !due {
            return Ok(tokens.access);
        }
        let lapsed_now = renew || conn.expires_at.is_some_and(|at| at <= now);
        if conn.enterprise() {
            return match self.ema_token(up, lane, Some(conn.version)).await {
                Ok(t) => Ok(t),
                // Still good for a moment: a new one that can't be got now doesn't fail this request.
                Err(_) if !lapsed_now => Ok(tokens.access),
                Err(f) => {
                    let (a, id, u, version) = (self.access.clone(), up.id.clone(), user.to_string(), conn.version);
                    let _ = blocking(move || a.drop_ema(&id, &u, version)).await;
                    self.forget_lane(lane);
                    Err(f)
                }
            };
        }
        let Some(refresh) = tokens.refresh else {
            return if lapsed_now { Err(self.lapsed(up, &conn, if renew { "the upstream refused its token, and there's none to renew it with" } else { "its token lapsed, and there's none to renew it with" }).await) } else { Ok(tokens.access) };
        };
        // One refresh at a time for this person here; the row's hold keeps other nodes off.
        let lock = self.refreshing.lock().unwrap_or_else(|e| e.into_inner()).entry(Lane::of(up, user).key).or_default().clone();
        let _one = lock.lock().await;
        let waited = std::time::Instant::now();
        loop {
            // Another request may have renewed it meanwhile: its tokens are the ones to use.
            let Some(current) = self.connection(up, user).await? else { return Err(self.unusable(up, None).unwrap_or_else(|| Failure::Unreachable("the connection is gone".into()))) };
            if current.version != conn.version {
                return match self.unusable(up, Some(&current)) {
                    Some(f) => Err(f),
                    None => Ok(self.open_tokens(up, &current)?.access),
                };
            }
            let (a, id, u, version) = (self.access.clone(), up.id.clone(), user.to_string(), conn.version);
            if blocking(move || a.hold_refresh(&id, &u, version)).await.map_err(|_| Failure::Unreachable("the connection couldn't be held for a refresh".into()))? {
                break;
            }
            if waited.elapsed() > REFRESH_WAIT {
                return Err(Failure::Unreachable("this person's authorization is being refreshed elsewhere: try again".into()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let release = || async {
            let (a, id, u, version) = (self.access.clone(), up.id.clone(), user.to_string(), conn.version);
            let _ = blocking(move || a.release_refresh(&id, &u, version)).await;
        };
        // Still good for a moment: a refresh that can't be made now doesn't fail this request.
        let or_current = |why: String, access: Secret| if lapsed_now { Err(Failure::Unreachable(why)) } else { Ok(access) };
        let (server, client) = match (self.authorization_server(&conn.issuer).await, self.client_of(up).await) {
            (Ok(s), Ok(c)) => (s, c),
            (Err(why), _) | (_, Err(why)) => {
                release().await;
                return or_current(format!("its authorization couldn't be refreshed: {why}"), tokens.access);
            }
        };
        let form = [("grant_type", "refresh_token"), ("refresh_token", refresh.0.as_str()), ("resource", conn.resource.as_str())];
        match self.grant(&server, &client, &form).await {
            Ok(granted) => {
                // A server that doesn't rotate keeps the refresh token it gave.
                let Some(seal) = &self.settings.seal else { return Err(Failure::Unreachable("no key to seal with".into())) };
                let sealed = seal.seal(&tokens_bound(&up.id, user, &conn.issuer), &tokens_text(&granted.access, granted.refresh.as_ref().or(Some(&refresh)))).map_err(Failure::Unreachable)?;
                let expires_at = granted.expires_in.map(|s| code_sql_now() + s * 1000);
                let (a, id, u, version, scope) = (self.access.clone(), up.id.clone(), user.to_string(), conn.version, granted.scope.clone());
                match blocking(move || a.refreshed(&id, &u, version, &sealed, scope.as_deref(), expires_at)).await {
                    Ok(true) => Ok(granted.access),
                    // It moved under the refresh (disconnected, or connected again): never these tokens.
                    _ => Err(Failure::Unreachable("this person's connection changed while it was refreshed: try again".into())),
                }
            }
            Err(GrantError::Denied(code)) => Err(self.lapsed(up, &conn, &format!("its authorization server refused to renew it ({code})")).await),
            Err(GrantError::Unreachable(why)) => {
                release().await;
                or_current(format!("its authorization couldn't be refreshed: {why}"), tokens.access)
            }
        }
    }

    /// Someone who can't sign in any more (disabled or deleted; docs/accounts.md, "Offboarding"):
    /// every connection of theirs ends as a `drop` by `offboarding`, and each authorization server
    /// is told its tokens are done with. roll accounts' outbox runs this until it succeeds.
    pub async fn person_offboarded(self: &Arc<Self>, user: &str) -> Result<(), String> {
        self.drop_person(user, "offboarding").await.map(|_| ())
    }

    /// Every connection of `user`'s ended as a `drop` by `by` (offboarding, or an admin cutting
    /// them off: docs/permissions.md, "Cutting a person off"), each authorization server told its
    /// tokens are done with. How many ended; one already gone isn't counted.
    pub async fn drop_person(self: &Arc<Self>, user: &str, by: &str) -> Result<usize, String> {
        let (a, u) = (self.access.clone(), user.to_string());
        let (theirs, own) = blocking(move || Ok((a.connections_of(&u)?, a.personal_upstreams(&u)?))).await.map_err(|e| e.to_string())?;
        let mut n = 0;
        // Their own upstreams go with them, connection and all.
        for up in &own {
            match self.forget_own(up, user, if by == "offboarding" { "offboarding" } else { "drop" }).await {
                Ok(()) => n += 1,
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        for c in theirs.into_iter().filter(|c| !own.iter().any(|u| u.id == c.upstream)) {
            match self.read(&c.upstream).await {
                Ok((up, _)) => match self.end(&up, user, "drop", by).await {
                    Ok(()) => n += 1,
                    Err(Error::NotFound(_)) => {}
                    Err(e) => return Err(e.to_string()),
                },
                // Gone with its upstream (removing one drops its connections).
                Err(Error::NotFound(_)) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(n)
    }

    /// End a person's connection (`what`: their own `disconnect`, the operator's `drop`): the row
    /// goes, the audit log says who did it, and the authorization server is told the tokens are
    /// done with, where it takes that.
    pub(super) async fn end(self: &Arc<Self>, up: &Upstream, user: &str, what: &'static str, by: &str) -> Result<(), Error> {
        let (a, id, u, by) = (self.access.clone(), up.id.clone(), user.to_string(), by.to_string());
        let was = blocking(move || {
            let was = a.disconnect(&id, &u)?;
            if was.is_some() {
                a.connection_event(what, &id, &u, &by, json!({}));
            }
            Ok(was)
        })
        .await?
        .ok_or_else(|| Error::NotFound(format!("{user} has no connection to {}", up.name)))?;
        self.forget_lane(&Lane::of(up, user));
        tracing::info!(upstream = %up.id, user = %user, "a person's connection to an upstream MCP server was ended ({what})");
        let (g, up) = (self.clone(), up.clone());
        tokio::spawn(async move {
            let Ok(tokens) = g.open_tokens(&up, &was) else { return };
            let (Ok(server), Ok(client)) = (g.authorization_server(&was.issuer).await, g.client_of(&up).await) else { return };
            match &tokens.refresh {
                Some(r) => g.revoke(&server, &client, r, "refresh_token").await,
                None => g.revoke(&server, &client, &tokens.access, "access_token").await,
            }
        });
        Ok(())
    }
}
