//! Whether whoever opened something would still be let in (`roll_auth::stay`; docs/permissions.md,
//! "What's open asks again"). roll-accounts knows a session, roll-access a token and what somebody
//! may reach. Roll code decides its own callers, so it's asked by opening the same thing again as
//! them, or with the token of its own they opened it with, and letting go of it at once.

use crate::auth::Auth;
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use roll_auth::stay::{LetIn, LongRequest, OwnToken, Question, Rules, Said, Still, StillIn, Who};
use roll_auth::{Access as Route, ActAsPerson, BoxFuture, ClientIp, Gate, Sessions};
use std::sync::{Arc, OnceLock};
use tower::ServiceExt;

/// What asks for itself what it has open (the workspace's live feed; the link of roll secrets'
/// gateway).
const ASKS_ITSELF: [&str; 2] = ["/v1/workspace/", "/v1/secrets/gateways/{id}/connect"];

pub struct Door {
    accounts: Arc<roll_accounts::Accounts>,
    people: Arc<dyn Sessions>,
    access: Arc<roll_access::Access>,
    gate: Arc<Gate>,
    code: Option<Arc<code_control::Code>>,
    /// The API behind the gate.
    gated: OnceLock<Router>,
    apps: OnceLock<Arc<apps_control::Apps>>,
}

impl Door {
    pub fn new(auth: &Auth, accounts: Arc<roll_accounts::Accounts>, access: Arc<roll_access::Access>, code: Option<Arc<code_control::Code>>) -> Arc<Door> {
        Arc::new(Door { people: accounts.sessions(), accounts, access, gate: auth.rules(), code, gated: OnceLock::new(), apps: OnceLock::new() })
    }

    pub fn set_gated(&self, router: Router) {
        let _ = self.gated.set(router);
    }

    pub fn set_apps(&self, apps: Arc<apps_control::Apps>) {
        let _ = self.apps.set(apps);
    }

    async fn ask<'a>(&'a self, q: &'a Question) -> Result<Said<'a>, String> {
        let answer = |a| Ok(Said::Answer(a));
        if let (Who::Own(token), Some(path)) = (&q.who, q.path.as_deref()) {
            return self.code_opens(Opener::With(token), path, q.ip).await;
        }
        let (user, by_token) = match &q.who {
            Who::Token { id, person, secret } => {
                // A call asks only whether the token still is one: any of them may ask MCP.
                let path = q.path.as_deref().unwrap_or("/v1/mcp");
                match self.access.would_let_in(id, secret.as_ref(), q.on_a_yes, q.ip, path).await.map_err(|e| e.to_string())? {
                    roll_access::LetIn::Yes(_) => {}
                    roll_access::LetIn::RanOut(_) => return answer(LetIn::RanOut),
                    roll_access::LetIn::No => return answer(LetIn::No),
                }
                (person.as_deref(), true)
            }
            Who::Person { user, session } => {
                if !self.signed_in(user, session).await? || !self.people.network_ok(user, q.ip).await? {
                    return answer(LetIn::No);
                }
                (Some(user.as_str()), false)
            }
            Who::Own(_) => return answer(LetIn::Yes),
        };
        // What an admin opened shows more than what the same page shows them now: they open it again.
        if q.as_admin
            && let Some(user) = user
            && !self.people.person(user).await?.is_some_and(|p| p.admin)
        {
            return answer(LetIn::No);
        }
        let (Some(user), Some(path)) = (user, q.path.as_deref()) else { return answer(LetIn::Yes) };
        if q.route.starts_with("/v1/code/") {
            return self.code_opens(Opener::Person(user), path, q.ip).await;
        }
        let route = self.gate.access(&q.route);
        let admins = matches!(route, Route::Operator | Route::Credential(_));
        // A token was asked about above. An open daemon's own routes take anybody.
        if by_token || matches!(route, Route::Public(_) | Route::Product(_)) || (admins && !self.gate.enforcing()) {
            return answer(LetIn::Yes);
        }
        if admins && !self.people.person(user).await?.is_some_and(|p| p.admin) {
            return answer(LetIn::No);
        }
        answer(match self.access.would_let_in(user, None, q.on_a_yes, q.ip, path).await.map_err(|e| e.to_string())? {
            roll_access::LetIn::Yes(_) => LetIn::Yes,
            roll_access::LetIn::No | roll_access::LetIn::RanOut(_) => LetIn::No,
        })
    }

    /// Whether whoever made `r` would be let in with it now ([`roll_auth::stay::still`]).
    async fn ask_afterwards(&self, r: &LongRequest, at: i64) -> Result<Still, String> {
        // Roll code decides its own callers, and could be asked only by making the request again.
        if r.q.route.starts_with("/v1/code/") {
            tracing::error!(route = %r.q.route, "roll code can't be asked about a request that took a while");
            return Ok(Still::CantSay);
        }
        let req = roll_access::decide::GateRequest { method: r.method.as_str(), path: &r.path, headers: &r.headers, body: None, raw: None, agent: r.agent };
        let ask = async |acting: &str, secret| {
            Ok::<_, String>(match self.access.still_lets_in(acting, secret, r.q.on_a_yes, r.q.ip, req, at).await.map_err(|e| e.to_string())? {
                roll_access::Still::Yes(rules) => Still::Yes(rules.map(|r| Rules { scope: r.scope, within: r.within })),
                roll_access::Still::No => Still::NotThis,
                roll_access::Still::Gone => Still::Gone,
            })
        };
        let admin = async |user: &str| Ok::<_, String>(self.people.person(user).await?.is_some_and(|p| p.admin));
        match &r.q.who {
            Who::Token { id, person, secret } => {
                let said = ask(id, secret.as_ref()).await?;
                match person {
                    Some(user) if r.q.as_admin && matches!(said, Still::Yes(_)) && !admin(user).await? => Ok(Still::NotThis),
                    _ => Ok(said),
                }
            }
            Who::Person { user, session } => {
                if !self.signed_in(user, session).await? {
                    return Ok(Still::Gone);
                }
                let route = self.gate.access(&r.q.route);
                let admins = matches!(route, Route::Operator | Route::Credential(_));
                if !self.people.network_ok(user, r.q.ip).await? || ((r.q.as_admin || (admins && self.gate.enforcing())) && !admin(user).await?) {
                    return Ok(Still::NotThis);
                }
                match route {
                    Route::Public(_) | Route::Product(_) | Route::Operator | Route::Credential(_) => Ok(Still::Yes(None)),
                    _ => ask(user, None).await,
                }
            }
            // An open daemon takes anybody, whatever they send.
            Who::Own(_) if !self.gate.enforcing() => Ok(Still::Yes(None)),
            Who::Own(_) => Ok(Still::CantSay),
        }
    }

    /// Whether `user` still is somebody here, and `session` a sign-in of theirs that's enough.
    async fn signed_in(&self, user: &str, session: &str) -> Result<bool, String> {
        if session.is_empty() {
            return Ok(self.people.person(user).await?.is_some());
        }
        let (accounts, u, s) = (self.accounts.clone(), user.to_string(), session.to_string());
        let live = tokio::task::spawn_blocking(move || accounts.session_live(&u, &s)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        Ok(live && self.people.missing(user, session).await?.is_none())
    }

    /// What roll code says about `path`, here or on the node that has it.
    async fn code_opens<'a>(&'a self, who: Opener<'a>, path: &'a str, ip: Option<std::net::IpAddr>) -> Result<Said<'a>, String> {
        let bare = path.split_once('?').map_or(path, |(p, _)| p);
        let elsewhere = match &self.code {
            Some(code) => code.answered_on(bare).await,
            None => None,
        };
        match elsewhere {
            Some(node) => Ok(Said::Ask { node, rest: Box::pin(self.opens_again(who, path, ip)) }),
            None => self.opens_again(who, path, ip).await.map(Said::Answer),
        }
    }

    /// Whether roll code would open `path` for `who` now.
    async fn opens_again(&self, who: Opener<'_>, path: &str, ip: Option<std::net::IpAddr>) -> Result<LetIn, String> {
        let Some(api) = self.gated.get() else { return Err("the API isn't up yet".into()) };
        let mut req = axum::http::Request::get(path).header(header::ACCEPT, "text/event-stream").body(Body::empty()).map_err(|e| e.to_string())?;
        match who {
            Opener::Person(user) => {
                let who = ActAsPerson(user.into());
                req.extensions_mut().insert(roll_cluster::Acting(who.hop()));
                req.extensions_mut().insert(who);
            }
            Opener::With(token) => {
                req.headers_mut().insert(header::AUTHORIZATION, token.0.clone());
            }
        }
        if let Some(ip) = ip {
            req.extensions_mut().insert(ClientIp(ip));
        }
        let Ok(answer) = api.clone().oneshot(req).await;
        let status = answer.status();
        if status.is_server_error() {
            return Err(format!("roll code answered {status}"));
        }
        let no = match status {
            StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND => true,
            StatusCode::FORBIDDEN => !is_about_the_sign_in(answer).await,
            _ => false,
        };
        Ok(if no { LetIn::No } else { LetIn::Yes })
    }
}

/// Whom roll code is asked about.
#[derive(Clone, Copy)]
enum Opener<'a> {
    Person(&'a str),
    With(&'a OwnToken),
}

/// Whether the gate refused a call made for somebody for how they signed in: a passkey the company
/// wants used, its networks. This call has no sign-in of its own. The session that opened the
/// stream was asked about already, and a token isn't held to these.
async fn is_about_the_sign_in(refusal: axum::response::Response) -> bool {
    let Ok(body) = axum::body::to_bytes(refusal.into_body(), 64 << 10).await else { return false };
    serde_json::from_slice::<serde_json::Value>(&body).is_ok_and(|v| matches!(v["code"].as_str(), Some("passkey_required" | "second_factor_required" | "network")))
}

impl StillIn for Door {
    fn still_in<'a>(&'a self, q: &'a Question) -> BoxFuture<'a, Result<Said<'a>, String>> {
        Box::pin(self.ask(q))
    }

    fn still_lets_in<'a>(&'a self, r: &'a LongRequest, at: i64) -> BoxFuture<'a, Result<Still, String>> {
        Box::pin(self.ask_afterwards(r, at))
    }

    /// Roll apps' shells, commands, tunnels and followed logs.
    fn lasts(&self, q: &Question) -> bool {
        q.route.starts_with("/v1/apps/")
    }

    fn last_words(&self, q: &Question, why: &str) -> Option<String> {
        q.route.starts_with("/v1/apps/").then(|| apps_control::open::last_words(&q.route, why)).flatten()
    }

    fn cut(&self, q: &Question) {
        let (Some(apps), Some(path)) = (self.apps.get(), q.path.as_deref().filter(|_| q.route.starts_with("/v1/apps/"))) else { return };
        let (apps, access, route, path) = (apps.clone(), self.access.clone(), q.route.clone(), path.to_string());
        let who = q.who.clone();
        tokio::spawn(async move {
            // As roll apps names whoever does something there.
            let who = match who {
                Who::Token { id, .. } => {
                    let of = id.clone();
                    let found = tokio::task::spawn_blocking(move || access.store.get(&of)).await;
                    format!("token:{}", found.ok().and_then(Result::ok).map_or_else(|| id.to_string(), |g| g.name))
                }
                Who::Person { user, .. } => user,
                Who::Own(_) => return,
            };
            apps.access_ended(&route, &path, who).await;
        });
    }

    fn asks_about(&self, req: &Request, q: &mut Question) -> bool {
        // Another node may have asked for the yes, and sent the request on with it.
        q.on_a_yes |= roll_access::evaluate::on_a_yes(req.extensions());
        if ASKS_ITSELF.iter().any(|p| q.route.starts_with(p)) {
            return false;
        }
        // Only roll code's own tokens can be asked about this way.
        if matches!(q.who, Who::Own(_)) && !q.route.starts_with("/v1/code/") {
            return false;
        }
        // Sent on by another node: an event stream goes back through that one, which asks. A
        // WebSocket's handler is here, and so is its question.
        req.extensions().get::<roll_cluster::Forwarded>().is_none() || roll_auth::is_upgrade(req.headers())
    }
}
