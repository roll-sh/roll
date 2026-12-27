//! A person's own connections (docs/mcp.md, "A person's own connections"): Linear, Notion or any
//! MCP server that takes a person's own sign-in, connected by the person alone, for themselves and
//! their own bots, without an operator registering anything first.
//!
//! - **One step.** `POST /v1/mcp/me/connections {service | url}` in the person's session: the
//!   deployment's upstream for that server when it has one (an operator's choice, kept), else the
//!   person's own upstream, made now ([`Upstream::person`]), and its sign-in started. When they
//!   come back signed in, what it lists to them is pinned for them ([`Gateway::pin_own`]): the
//!   tools whose definitions the scan finds nothing in, as a review pins them.
//! - **Theirs alone.** A person's own upstream is shown to nobody else (not the operator), named
//!   apart from everyone else's, reached through their session's own rule
//!   (`Access::own_rule`), and its connection is sealed to them as every connection is. It goes
//!   with their connection to it, and with them (offboarding).
//! - **Their own bots, as them.** A bot's turn's grant reaches it only when roll code gave the
//!   turn a rule for it (a personal bot's turn as its own person, holding no outside text as it
//!   starts), and every request a turn makes of an upstream that takes a person's sign-in asks
//!   roll code again whether the bot is that person's own ([`TurnBots`], never cached).

use super::{Failure, G, Gateway, TurnBots, blocking, connect};
use axum::extract::State;
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use roll_access::Error;
use roll_access::upstreams::{self, Auth, Upstream};
use serde_json::{Value, json};
use std::sync::Arc;

/// The MCP servers roll knows by name (docs/mcp.md, "Known servers"): `(id, name, url)`, as the
/// dashboard's `mcp-catalogue.ts` and roll-cli's `mcp_catalogue.rs` list them (a test holds them
/// to the dashboard's).
pub const KNOWN: &[(&str, &str, &str)] = &[
    ("github", "GitHub", "https://api.githubcopilot.com/mcp/"),
    ("linear", "Linear", "https://mcp.linear.app/mcp"),
    ("sentry", "Sentry", "https://mcp.sentry.dev/mcp"),
    ("atlassian", "Atlassian", "https://mcp.atlassian.com/v2/mcp"),
    ("notion", "Notion", "https://mcp.notion.com/mcp"),
    ("stripe", "Stripe", "https://mcp.stripe.com"),
    ("cloudflare", "Cloudflare", "https://mcp.cloudflare.com/mcp"),
    ("supabase", "Supabase", "https://mcp.supabase.com/mcp"),
];

pub(super) fn routes() -> Router<Arc<Gateway>> {
    Router::new().route("/v1/mcp/me/connections", post(start).get(list))
}

/// What a person's own connection is named, from its URL when they gave none: the host's first
/// label that isn't `mcp` or `www` (`mcp.linear.app` → `linear`), made a name.
fn name_of(url: &str) -> Option<String> {
    let host = url::Url::parse(url).ok()?.host_str()?.to_ascii_lowercase();
    let label = host.split('.').find(|l| !matches!(*l, "mcp" | "www" | "api"))?.to_string();
    let mut name: String = label.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(32).collect();
    while name.ends_with('-') {
        name.pop();
    }
    let name = name.trim_start_matches(|c: char| !c.is_ascii_lowercase()).to_string();
    upstreams::name_problem(&name).is_none().then_some(name)
}

/// `POST /v1/mcp/me/connections {service?, url?, name?, return_to?}` → `{upstream, name, personal,
/// authorize_url, expires_in}`: the person, in their session, connects their own account at a
/// server roll knows (`service`, by its id) or at any MCP server's URL (`url`, an https URL on a
/// public address). The deployment's upstream for it is used when there is one; else their own is
/// made (named `name`, or after the service or the URL's host). Already connected: `connected:
/// true` and no `authorize_url`.
async fn start(State(g): G, ext: Extensions, body: axum::body::Bytes) -> Result<Response, Error> {
    let who = match connect::in_session(&ext) {
        Ok(p) => p,
        Err(r) => return Ok(*r),
    };
    let body: Value = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let fields = body.as_object().ok_or_else(|| Error::BadRequest("the body is {service} or {url, name?}".into()))?;
    if let Some(k) = fields.keys().find(|k| !matches!(k.as_str(), "service" | "url" | "name" | "return_to")) {
        return Err(Error::BadRequest(format!("unknown field {k:?}: a connection is service, or url with name, and return_to")));
    }
    let text = |k: &str| fields.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (url, name) = match (text("service"), text("url")) {
        (Some(s), None) => {
            let s = s.to_ascii_lowercase();
            let Some((id, _, url)) = KNOWN.iter().find(|(id, name, _)| *id == s || name.eq_ignore_ascii_case(&s)) else {
                let known: Vec<&str> = KNOWN.iter().map(|(id, ..)| *id).collect();
                return Err(Error::BadRequest(format!("roll doesn't know {s:?} by name ({}): give its MCP server's URL (url)", known.join(", "))));
            };
            (url.to_string(), Some(text("name").unwrap_or_else(|| id.to_string())))
        }
        (None, Some(u)) => {
            g.check_url(&u).map_err(Error::BadRequest)?;
            let name = text("name").or_else(|| name_of(&u));
            (u, name)
        }
        _ => return Err(Error::BadRequest("a connection names a service roll knows (service) or an MCP server's URL (url), one of the two".into())),
    };
    // (A new one's name is asked more of where it's made; this may be one they have.)
    if let Some(why) = name.as_deref().and_then(upstreams::name_shape) {
        return Err(Error::BadRequest(why));
    }
    let return_to = connect::return_to(fields)?;
    if g.settings.seal.is_none() {
        return Err(Error::BadRequest("people's connections aren't on this server (they need ROLL_SECRET_KEY)".into()));
    }
    // The deployment's for this server, when an operator registered one (its client, its pins and
    // its curation are theirs); else the person's own, made once.
    let (a, user, u, n) = (g.access.clone(), who.user.clone(), url.clone(), name.clone());
    let up = blocking(move || {
        let ups = a.upstreams()?;
        if let Some(up) = ups.iter().find(|x| x.auth == Auth::Oauth && x.deployment_wide() && (x.url == u || Some(&x.name) == n.as_ref())) {
            return Ok(up.clone());
        }
        if let Some(up) = ups.iter().find(|x| x.personal_to(&user) && (x.url == u || Some(&x.name) == n.as_ref())) {
            if up.url != u {
                return Err(Error::Conflict(format!("you have a connection named {} already, to another server: name this one (name)", up.name)));
            }
            return Ok(up.clone());
        }
        let n = n.ok_or_else(|| Error::BadRequest("name it (name): lowercase letters, digits and -".into()))?;
        let oauth = upstreams::NewOauth { issuer: None, client_id: None, secret: None, scopes: None };
        let up = a.create_upstream(&n, &u, None, Some(oauth), upstreams::Limits::default(), upstreams::Registration { project: None, person: Some(&user), by: &user })?;
        a.connection_event("personal", &up.id, &user, &user, json!({}));
        Ok(up)
    })
    .await?;
    let connected = g.connection(&up, &who.user).await.ok().flatten().is_some_and(|c| c.connected());
    let mut out = json!({ "upstream": up.id, "name": up.name, "personal": up.person.is_some(), "connected": connected });
    if connected {
        return Ok(Json(out).into_response());
    }
    let begun = g.begin(&up, &who, return_to).await?;
    if !begun.status().is_success() {
        return Ok(begun);
    }
    let bytes = axum::body::to_bytes(begun.into_body(), 64 << 10).await.map_err(|e| Error::Internal(e.to_string()))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| Error::Internal(e.to_string()))?;
    out["authorize_url"] = v["authorize_url"].clone();
    out["expires_in"] = v["expires_in"].clone();
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

/// `GET /v1/mcp/me/connections` → `[{upstream, name, origin, personal, connection, tools}]`: the
/// person's own connections (to their own upstreams and to the deployment's), each with its state
/// and how many tools it offers them. Never a token. Their session's alone: their profile's
/// "Your connections".
async fn list(State(g): G, ext: Extensions) -> Result<Response, Error> {
    let who = match connect::in_session(&ext) {
        Ok(p) => p,
        Err(r) => return Ok(*r),
    };
    let (a, user) = (g.access.clone(), who.user.clone());
    let rows = blocking(move || {
        let mine = a.connections_of(&user)?;
        let mut out = Vec::new();
        for up in a.upstreams()?.into_iter().filter(|u| u.auth == Auth::Oauth && (u.personal_to(&user) || u.deployment_wide())) {
            let conn = mine.iter().find(|c| c.upstream == up.id);
            // The deployment's are listed only once connected; their own always (it's there to connect).
            if conn.is_none() && up.person.is_none() {
                continue;
            }
            let tools = a.pinned(&up.id)?.iter().filter(|p| !p.curation.hidden).count();
            let origin = url::Url::parse(&up.url).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
            out.push(json!({ "upstream": up.id, "name": up.name, "origin": origin, "personal": up.person.is_some(), "connection": conn.map(connect::own_view), "tools": tools }));
        }
        Ok(out)
    })
    .await?;
    Ok(Json(json!(rows)).into_response())
}

impl Gateway {
    /// Where roll code's bots are asked about ([`TurnBots`]). Once.
    pub fn set_bots(&self, bots: Arc<dyn TurnBots>) {
        let _ = self.bots.set(bots);
    }

    /// Whether the request acts for the person whose own `up` is.
    pub(super) fn own_upstream(&self, ext: &Extensions, up: &Upstream) -> bool {
        connect::person(ext).is_some_and(|p| up.personal_to(&p.user))
    }

    /// The bot whose turn grant `grant` is (`bot:<id>`), when it's a turn's: read now.
    async fn turn_bot(&self, grant: &str) -> Option<String> {
        let (a, id) = (self.access.clone(), grant.to_string());
        let g = blocking(move || a.store.get(&id)).await.ok()?;
        roll_access::turns::is_turn(&g.created_by).then(|| g.created_by[roll_access::turns::CREATED_BY.len()..].to_string())
    }

    /// Whether a bot's turn may use `user`'s sign-in: only their own bot's ([`TurnBots`], asked
    /// now), and never without roll code to ask. Any other grant is decided by its rules alone.
    pub(super) async fn turn_may_use(&self, up: &Upstream, ext: &Extensions, user: &str) -> Result<(), Failure> {
        let Some(g) = roll_auth::Grant::on(ext).filter(|g| g.kind != roll_auth::GrantKind::Session) else { return Ok(()) };
        let Some(bot) = self.turn_bot(&g.id).await else { return Ok(()) };
        if self.personal_bot(&bot, user).await {
            return Ok(());
        }
        Err(Failure::Person { code: "not_personal", message: format!("{} runs with a person's own sign-in, which only that person's own bots use as them: this bot isn't theirs", up.name) })
    }

    async fn personal_bot(&self, bot: &str, user: &str) -> bool {
        let Some(bots) = self.bots.get().cloned() else { return false };
        let (bot, user) = (bot.to_string(), user.to_string());
        tokio::task::spawn_blocking(move || bots.personal_bot_of(&bot, &user)).await.unwrap_or(false)
    }

    /// The person `/v1/mcp` offers people's sign-ins' upstreams to for a request: the person it
    /// acts for, unless it's a bot's turn that isn't theirs ([`Gateway::turn_may_use`]), which is
    /// offered none.
    pub async fn offer_person(&self, grant: Option<&roll_auth::Grant>, person: Option<&str>) -> Option<String> {
        let person = person?;
        if let Some(g) = grant.filter(|g| g.kind != roll_auth::GrantKind::Session)
            && let Some(bot) = self.turn_bot(&g.id).await
            && !self.personal_bot(&bot, person).await
        {
            return None;
        }
        Some(person.to_string())
    }

    /// `user`'s own `up`, read as them now that they connected: its tools pinned for them, the
    /// ones whose definitions the scan finds nothing in (as a review pins everything it lists,
    /// leaving those out), and its prompts and resources.
    pub(super) async fn pin_own(&self, up: &Upstream, user: &str) -> Result<usize, String> {
        let lane = super::Lane::of(up, user);
        self.forget(&up.id);
        let fresh = Upstream { protocol: None, ..up.clone() };
        let listed = self.list_live(&fresh, &lane).await.map_err(|f| f.words())?;
        let others = self.others(up).await.map_err(|e| e.to_string())?;
        let keep: Vec<Value> = listed.tools.iter().filter(|d| super::scan::scan(d, &others).is_empty()).cloned().collect();
        let protocol = self.session(&lane.key).map_or_else(|| super::LEGACY[0].to_string(), |s| s.protocol);
        let (a, id, by, n) = (self.access.clone(), up.id.clone(), user.to_string(), keep.len());
        let items = listed.items.clone();
        blocking(move || a.pin(&id, &protocol, &keep, &items, None, &by)).await.map_err(|e| e.to_string())?;
        self.live.lock().unwrap_or_else(|e| e.into_inner()).remove(&lane.key);
        tracing::info!(upstream = %up.id, tools = n, "a person's own upstream was pinned as they connected");
        Ok(n)
    }

    /// `user`'s own `up` removed, with their connection to it (`what`: `disconnect`, `drop` or
    /// `offboarding`, audited as the person's or roll's): the authorization server is told its
    /// tokens are done with, where it takes that.
    pub(super) async fn forget_own(self: &Arc<Self>, up: &Upstream, user: &str, what: &'static str) -> Result<(), Error> {
        let by = if what == "disconnect" { user.to_string() } else { "roll".to_string() };
        match self.end(up, user, what, &by).await {
            Ok(()) | Err(Error::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        let (a, id) = (self.access.clone(), up.id.clone());
        blocking(move || a.delete_upstream(&id).map(|_| ())).await?;
        self.forget(&up.id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_is_named_after_its_server() {
        assert_eq!(name_of("https://mcp.linear.app/mcp").as_deref(), Some("linear"));
        assert_eq!(name_of("https://www.notion.so/mcp").as_deref(), Some("notion"));
        assert_eq!(name_of("https://tracker.example.com/mcp").as_deref(), Some("tracker"));
        // One of roll's own prefixes is no name.
        assert_eq!(name_of("https://redis.example.com/mcp"), None);
    }

    /// The dashboard's known servers (apps/dashboard/src/lib/mcp-catalogue.ts) and these agree.
    #[test]
    fn known_servers_match_the_dashboard() {
        let ts = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/dashboard/src/lib/mcp-catalogue.ts")).expect("mcp-catalogue.ts");
        let list = &ts[ts.find("KNOWN_SERVERS: readonly KnownServer[] = [").expect("KNOWN_SERVERS")..];
        let field = |key: &str| -> Vec<String> {
            list.lines()
                .filter_map(|l| {
                    let (k, v) = l.trim().split_once(": ")?;
                    (k == key).then(|| v.trim_end_matches(',').trim_matches('"').to_string())
                })
                .collect()
        };
        let theirs: Vec<(String, String, String)> = field("id").into_iter().zip(field("name")).zip(field("url")).map(|((i, n), u)| (i, n, u)).collect();
        let ours: Vec<(String, String, String)> = KNOWN.iter().map(|(i, n, u)| (i.to_string(), n.to_string(), u.to_string())).collect();
        assert_eq!(ours, theirs);
    }
}
