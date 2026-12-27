//! A person's token at an `oauth` upstream through their enterprise sign-in (docs/mcp.md, "Through
//! a person's enterprise sign-in"): MCP's Enterprise-Managed Authorization, formerly Cross App
//! Access, the IETF's Identity Assertion JWT Authorization Grant. The client side of what roll
//! does as a server (docs/permissions.md, machine clients).
//!
//! 1. The person signed in to roll through an enterprise connection whose admin turned this on.
//! 2. roll asks that connection's provider for an ID-JAG for the upstream's authorization server
//!    (roll accounts: [`Enterprise::id_jag`], an RFC 8693 token exchange of their ID token).
//! 3. roll trades the ID-JAG at that server (RFC 7523's JWT bearer grant) as its client there.
//! 4. The token is kept and used as a Connect's is; when it lapses, 2 and 3 run again.
//!
//! - **Off by default, per upstream**: the operator turns it on naming the connection, and the
//!   upstream's authorization server is pinned then. A token or a project admin never does.
//! - **Only for a person whose current sign-in came through that connection**: a request in a
//!   session of theirs from it, or a token of theirs while such a session lasts. A token made in
//!   a session is used only while that session lasts.
//! - **A refusal falls back to Connect**, never to a shared credential: it's logged without the
//!   assertion or a token, and the upstream's health shows it.

use super::oauth::GrantError;
use super::{Failure, Gateway, Lane, Secret, blocking, refuse};
use axum::http::{Extensions, StatusCode};
use axum::response::Response;
use roll_access::Error;
use roll_access::upstreams::{Auth, Connection, Ema, Upstream};
use serde_json::{Value, json};
use std::sync::Arc;

/// RFC 7523's grant, as the ID-JAG draft uses it.
pub(super) const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// After a person's enterprise sign-in got no token at an upstream, how long until it's tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Who signs people in to roll through their organisation (rolld: roll accounts' SSO
/// connections, `roll_accounts::ema`). Blocking methods run on blocking threads.
pub trait Enterprise: Send + Sync + 'static {
    /// An ID-JAG for `ask.audience` from the provider of `ask.connection`.
    fn id_jag<'a>(&'a self, ask: IdJagAsk<'a>) -> roll_auth::BoxFuture<'a, Result<IdJag, EnterpriseRefusal>>;
    /// Whether `user` is signed in through `connection` now with what an ID-JAG needs: in
    /// `session`, or (`None`) in any session. Blocking.
    fn signed_in(&self, user: &str, session: Option<&str>, connection: &str) -> bool;
    /// A connection's name and whether its admin turned enterprise-managed authorization on;
    /// `None`: there's no such connection. Blocking.
    fn connection(&self, id: &str) -> Option<(String, bool)>;
}

/// What an ID-JAG is asked for.
pub struct IdJagAsk<'a> {
    pub user: &'a str,
    /// The request's own session (`ses_…`); `None` for a token of the person's.
    pub session: Option<&'a str>,
    pub connection: &'a str,
    /// The upstream's authorization server, as pinned.
    pub audience: &'a str,
    /// The upstream (RFC 8707's `resource`).
    pub resource: &'a str,
    pub scope: Option<&'a str>,
}

/// An ID-JAG, and the session whose sign-in it came from.
pub struct IdJag {
    pub assertion: Secret,
    pub session: String,
}

/// Why there's no ID-JAG, in roll's words.
pub enum EnterpriseRefusal {
    /// Not signed in through that connection now: nothing was asked of the provider.
    NotSignedIn(String),
    /// The provider refused (its error code at most).
    Refused(String),
    /// It couldn't be asked.
    Unreachable(String),
}

/// Whether a token a person got through their enterprise sign-in may be used for a request now.
enum Usable {
    Yes,
    /// Not for this request (its session didn't come through the connection): the token stays.
    NotNow,
    /// Not any more (its session ended, or the upstream's setting changed): it goes.
    Gone(&'static str),
}

/// A request's session, when it's a session's (a token puts its own id there).
pub(super) fn session_of(p: &roll_auth::SignedIn) -> Option<String> {
    super::request_session(p).map(str::to_string)
}

impl Gateway {
    /// Who signs people in through their organisation, once rolld has it.
    pub fn set_enterprise(&self, e: Arc<dyn Enterprise>) {
        let _ = self.enterprise.set(e);
    }

    /// The upstream's setting, and who checks the sign-in, when it does this at all.
    fn ema_of<'a>(&'a self, up: &'a Upstream) -> Option<(&'a Ema, Arc<dyn Enterprise>)> {
        Some((up.oauth.as_ref()?.ema.as_ref()?, self.enterprise.get()?.clone()))
    }

    /// Whether a request may get a token through the person's enterprise sign-in now: the
    /// upstream does this, and the person is signed in through its connection (in this session,
    /// for a session's request).
    pub(super) async fn ema_eligible(&self, up: &Upstream, user: &str, session: Option<&str>) -> bool {
        let Some((ema, e)) = self.ema_of(up) else { return false };
        let key = Lane::of(up, user).key;
        {
            let mut refused = self.ema_refused.lock().unwrap_or_else(|e| e.into_inner());
            match refused.get(&key) {
                Some(at) if at.elapsed() < RETRY => return false,
                Some(_) => {
                    refused.remove(&key);
                }
                None => {}
            }
        }
        let (u, s, c) = (user.to_string(), session.map(str::to_string), ema.connection.clone());
        tokio::task::spawn_blocking(move || e.signed_in(&u, s.as_deref(), &c)).await.unwrap_or(false)
    }

    async fn usable(&self, up: &Upstream, lane: &Lane, c: &Connection) -> Usable {
        let (Some((ema, e)), Some(made_in)) = (self.ema_of(up), c.session.clone()) else { return Usable::Gone("the upstream no longer takes enterprise sign-ins") };
        if c.issuer != ema.issuer {
            return Usable::Gone("the upstream's authorization server changed");
        }
        let (u, conn, asked) = (c.user.clone(), ema.connection.clone(), lane.session.clone());
        let (made_live, asked_live) = tokio::task::spawn_blocking(move || {
            let made = e.signed_in(&u, Some(&made_in), &conn);
            // A session's request: its own sign-in must be through the connection too.
            let asked = asked.as_deref().is_none_or(|s| s == made_in || e.signed_in(&u, Some(s), &conn));
            (made, asked)
        })
        .await
        .unwrap_or((false, false));
        match (made_live, asked_live) {
            (false, _) => Usable::Gone("the enterprise sign-in it came through ended"),
            (true, false) => Usable::NotNow,
            (true, true) => Usable::Yes,
        }
    }

    /// Drop a token a person got through their enterprise sign-in, if it's still the one read:
    /// audited as roll's `drop`, with why.
    async fn drop_ema(&self, up: &Upstream, c: &Connection, why: &str) {
        let (a, id, user, version, why) = (self.access.clone(), up.id.clone(), c.user.clone(), c.version, why.to_string());
        let dropped = blocking(move || {
            let gone = a.drop_ema(&id, &user, version)?;
            if gone {
                a.connection_event("drop", &id, &user, "roll", json!({ "via": "ema", "why": why }));
            }
            Ok(gone)
        })
        .await;
        self.forget_lane(&Lane::of(up, &c.user));
        if matches!(dropped, Ok(true)) {
            tracing::info!(upstream = %up.id, user = %c.user, "a person's token through their enterprise sign-in was dropped");
        }
    }

    /// The connection a request's person may use now, with tokens from an enterprise sign-in
    /// that ended dropped first. `Err`: they have one, but not for this request.
    pub(super) async fn current_connection(&self, up: &Upstream, lane: &Lane, user: &str) -> Result<Option<Connection>, Failure> {
        let conn = self.connection(up, user).await?;
        let Some(c) = conn.as_ref().filter(|c| c.enterprise()) else { return Ok(conn) };
        match self.usable(up, lane, c).await {
            Usable::Yes => Ok(conn),
            Usable::NotNow => Err(self.connect_instead(up, "this session didn't come through your organisation's sign-in")),
            Usable::Gone(why) => {
                self.drop_ema(up, c, why).await;
                Ok(None)
            }
        }
    }

    /// The refusal that sends a person to Connect: their enterprise sign-in gave nothing here.
    pub(super) fn connect_instead(&self, up: &Upstream, why: &str) -> Failure {
        Failure::Person { code: "not_connected", message: format!("{why}, so roll has no token of yours for {}: connect signed in to roll (the dashboard's Connections page)", up.name) }
    }

    /// A token for the lane's person through their enterprise sign-in: an ID-JAG from their
    /// provider, traded at the upstream's authorization server, kept as a connection over
    /// `version` (the row read before; `None`: none). The access token, or why not (a refusal
    /// is the Connect prompt, never another credential).
    pub(super) async fn ema_token(&self, up: &Upstream, lane: &Lane, version: Option<i64>) -> Result<Secret, Failure> {
        let (Some((ema, enterprise)), Some(user)) = (self.ema_of(up), lane.person.clone()) else { return Err(self.connect_instead(up, "the upstream takes no enterprise sign-in")) };
        let ema = ema.clone();
        let refused = |why: String| {
            tracing::info!(upstream = %up.id, user = %user, "a person's enterprise sign-in got no token for an upstream MCP server: {why}");
            self.health.ema_refused(&up.id, &why);
            let mut held = self.ema_refused.lock().unwrap_or_else(|e| e.into_inner());
            if held.len() >= super::LANES_MAX {
                held.retain(|_, at| at.elapsed() < RETRY);
            }
            held.insert(Lane::of(up, &user).key, std::time::Instant::now());
            self.connect_instead(up, &format!("your organisation's sign-in got no token there ({why})"))
        };
        if up.oauth.as_ref().and_then(|o| o.issuer.as_deref()) != Some(ema.issuer.as_str()) {
            return Err(refused("its authorization server isn't the one this was turned on for".into()));
        }
        let protected = self.protected_resource(up).await.map_err(refused)?;
        if !protected.issuers.contains(&ema.issuer) {
            return Err(refused("it no longer names the authorization server this was turned on for".into()));
        }
        let scopes = up.oauth.as_ref().and_then(|o| o.scopes.clone()).or(protected.scopes.clone());
        let ask = IdJagAsk { user: &user, session: lane.session.as_deref(), connection: &ema.connection, audience: &ema.issuer, resource: &protected.resource, scope: scopes.as_deref() };
        let jag = match enterprise.id_jag(ask).await {
            Ok(j) => j,
            // Not signed in through it: the Connect prompt, and nothing to count against the upstream.
            Err(EnterpriseRefusal::NotSignedIn(why)) => return Err(self.connect_instead(up, &why)),
            Err(EnterpriseRefusal::Refused(why) | EnterpriseRefusal::Unreachable(why)) => return Err(refused(why)),
        };
        let server = self.authorization_server(&ema.issuer).await.map_err(refused)?;
        let client = self.client_of(up).await.map_err(refused)?;
        let granted = match self.grant(&server, &client, &[("grant_type", JWT_BEARER), ("assertion", jag.assertion.0.as_str())]).await {
            Ok(g) => g,
            Err(GrantError::Denied(code)) => return Err(refused(format!("its authorization server refused the ID-JAG ({code})"))),
            Err(GrantError::Unreachable(why)) => return Err(refused(why)),
        };
        // There's no refresh from this grant: when it lapses, the exchange runs again.
        let Some(seal) = &self.settings.seal else { return Err(Failure::Unreachable("no key to seal with".into())) };
        let sealed = seal.seal(&super::connect::tokens_bound(&up.id, &user, &ema.issuer), &super::connect::tokens_text(&granted.access, None)).map_err(Failure::Unreachable)?;
        let expires_at = granted.expires_in.map(|s| super::connect::code_sql_now() + s * 1000);
        let handle = match self.access.people.get().cloned() {
            Some(p) => {
                let u = user.clone();
                tokio::task::spawn_blocking(move || p.person_now(&u).ok().flatten().map(|p| p.handle)).await.ok().flatten()
            }
            None => None,
        }
        .unwrap_or_else(|| user.clone());
        let (a, id, u, resource, scope, session) = (self.access.clone(), up.id.clone(), user.clone(), protected.resource.clone(), granted.scope.clone().or(scopes), jag.session.clone());
        let stored = blocking(move || {
            let stored = a.connect_ema(&id, &u, &handle, &ema, &resource, &sealed, scope.as_deref(), expires_at, &session, version)?;
            if stored {
                // Audited as the person, never with a token or the assertion.
                a.connection_event("ema", &id, &u, &u, json!({ "connection": ema.connection, "session": session }));
            }
            Ok(stored)
        })
        .await;
        match stored {
            Ok(true) => {
                self.forget_lane(&Lane::of(up, &user));
                tracing::info!(upstream = %up.id, user = %user, "a person got a token for an upstream MCP server through their enterprise sign-in");
                Ok(granted.access)
            }
            // Something moved meanwhile (they connected, or another node stored one): this one isn't kept or sent.
            _ => Err(Failure::Unreachable("this person's connection changed while their enterprise sign-in was being traded: try again".into())),
        }
    }

    /// Enterprise sign-ins ended (roll accounts' hook): tokens made from sessions that ended go,
    /// for one person or for everyone through one connection (removed: the upstreams pointed at
    /// it stop taking it). Each use checks again too, so this is to drop them sooner.
    pub async fn enterprise_ended(self: &Arc<Self>, user: Option<&str>, connection: Option<&str>) {
        let a = self.access.clone();
        let Ok(ups) = blocking(move || a.upstreams()).await else { return };
        for up in ups.into_iter().filter(|u| u.oauth.as_ref().and_then(|o| o.ema.as_ref()).is_some_and(|e| connection.is_none_or(|c| e.connection == c))) {
            let (a, id) = (self.access.clone(), up.id.clone());
            let Ok(conns) = blocking(move || a.connections(&id)).await else { continue };
            for c in conns.iter().filter(|c| c.enterprise() && user.is_none_or(|u| c.user == u)) {
                if let Usable::Gone(why) = self.usable(&up, &Lane::of(&up, &c.user), c).await {
                    self.drop_ema(&up, c, why).await;
                }
            }
            // A connection that's gone takes the upstream's setting with it.
            let gone = match (connection, self.enterprise.get().cloned()) {
                (Some(c), Some(e)) => {
                    let c = c.to_string();
                    tokio::task::spawn_blocking(move || e.connection(&c).is_none()).await.unwrap_or(false)
                }
                _ => false,
            };
            if gone {
                let (a, id) = (self.access.clone(), up.id.clone());
                let _ = blocking(move || a.set_ema(&id, None)).await;
                tracing::info!(upstream = %up.id, "an upstream MCP server's enterprise sign-in connection was removed: it takes Connect alone now");
            }
        }
    }

    /// `PATCH /v1/mcp/upstreams/{id} {ema: {connection} | null}`: turn the upstream's
    /// Enterprise-Managed Authorization on through an enterprise connection, or off. The
    /// operator's alone (never a token, never a project's admin): it hands people's enterprise
    /// sign-ins to another app. On, the upstream's authorization server is read and pinned (it
    /// must take RFC 7523's JWT bearer grant) and roll's client there made if it has none. Either
    /// way, every token people got through the setting before goes.
    pub(super) async fn set_ema(&self, up: &Upstream, v: &Value, ext: &Extensions, by: &str) -> Result<Result<Upstream, Response>, Error> {
        if !self.sets_secrets(ext, false) {
            return Err(Error::Forbidden("enterprise-managed authorization is the operator's to turn on or off, in their own session or with their own token: it hands people's enterprise sign-ins to another app".into()));
        }
        if up.stdio.is_some() {
            return Err(Error::BadRequest("a stdio server runs on one credential of its project's (auth shared): it takes no enterprise sign-in, which gets each person's own token at an oauth upstream".into()));
        }
        if up.auth != Auth::Oauth {
            return Err(Error::BadRequest("an enterprise sign-in gets a person's own token: only an upstream with \"auth\": \"oauth\" takes one".into()));
        }
        let ema = match v {
            Value::Null => None,
            Value::Object(f) => {
                if let Some(k) = f.keys().find(|k| k.as_str() != "connection") {
                    return Err(Error::BadRequest(format!("unknown ema field {k:?}: ema is {{connection}}, or null for off")));
                }
                let connection = f.get("connection").and_then(Value::as_str).filter(|c| !c.is_empty() && c.len() <= 64).ok_or_else(|| Error::BadRequest("ema.connection is an enterprise sign-in connection's id (sso_…)".into()))?.to_string();
                let Some(e) = self.enterprise.get().cloned() else { return Err(Error::BadRequest("enterprise sign-in isn't on this server".into())) };
                let c = connection.clone();
                match tokio::task::spawn_blocking(move || e.connection(&c)).await.map_err(|e| Error::Internal(e.to_string()))? {
                    None => return Err(Error::BadRequest(format!("no enterprise sign-in connection {connection}"))),
                    Some((name, false)) => return Err(Error::BadRequest(format!("{name} doesn't do enterprise-managed authorization: its admin turns that on first (accounts' SSO settings), so its sign-ins keep what an ID-JAG needs"))),
                    Some((_, true)) => {}
                }
                let unreachable = |why: String| refuse(StatusCode::BAD_GATEWAY, "upstream_unreachable", format!("{}'s authorization server couldn't be read: {why}", up.name));
                let protected = match self.protected_resource(up).await {
                    Ok(p) => p,
                    Err(why) => return Ok(Err(unreachable(why))),
                };
                let issuer = up.oauth.as_ref().and_then(|o| o.issuer.clone()).unwrap_or_else(|| protected.issuers[0].clone());
                if !protected.issuers.contains(&issuer) {
                    return Ok(Err(refuse(StatusCode::CONFLICT, "issuer_changed", format!("{} no longer names the authorization server it was registered with: an operator registers it again", up.name))));
                }
                let server = match self.authorization_server(&issuer).await {
                    Ok(s) => s,
                    Err(why) => return Ok(Err(unreachable(why))),
                };
                if !server.grant_types.iter().any(|g| g == JWT_BEARER) {
                    return Ok(Err(refuse(StatusCode::CONFLICT, "no_jwt_bearer", format!("{}'s authorization server doesn't say it takes the JWT bearer grant (grant_types_supported), which an ID-JAG is traded with", up.name))));
                }
                if let Err(r) = self.client_at(up, &server).await {
                    return Ok(Err(*r));
                }
                Some(Ema { connection, issuer })
            }
            _ => return Err(Error::BadRequest("ema is {connection}, or null for off".into())),
        };
        let (a, id, by, on) = (self.access.clone(), up.id.clone(), by.to_string(), ema.clone());
        let up = blocking(move || {
            let dropped = a.set_ema(&id, on.as_ref())?;
            for user in &dropped {
                a.connection_event("drop", &id, user, &by, json!({ "via": "ema", "why": "the upstream's enterprise-managed authorization changed" }));
            }
            a.upstream(&id)?.ok_or_else(|| Error::NotFound(format!("no upstream {id}")))
        })
        .await?;
        self.forget(&up.id);
        tracing::info!(upstream = %up.id, name = %up.name, connection = ema.as_ref().map_or("-", |e| e.connection.as_str()), "an upstream MCP server's enterprise-managed authorization was set");
        Ok(Ok(up))
    }
}
