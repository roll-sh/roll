//! `/v1/workspace`: JSON in and out, errors as `{"error": "..."}` (docs/workspace.md).
//!
//! rolld's gate lets the operator and signed-in people in (`Access::User`) and decides a person's
//! request from their memberships' grant (docs/members.md); here a person who isn't an admin sees
//! only the projects they're a member of, and grants only what that grant covers.

use crate::{Actor, Error, Kind, Scope, Workspace};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::sync::Arc;

type S = State<Arc<Workspace>>;

/// Who is asking, from what rolld's gate put on the request: a person (their session's grant, or
/// their token's and the session it acts within), the operator's token, or the operator.
struct Caller {
    person: Option<roll_auth::SignedIn>,
    grant: Option<roll_auth::Grant>,
    session: Option<roll_auth::Grant>,
    ip: Option<String>,
    /// What a guardrail keeps where it is, from rolld's gate.
    fixed: roll_auth::Fixed,
}

impl<St: Send + Sync> FromRequestParts<St> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &St) -> Result<Self, Self::Rejection> {
        let ext = &parts.extensions;
        Ok(Caller {
            person: ext.get::<roll_auth::SignedIn>().cloned(),
            grant: roll_auth::Grant::on(ext).cloned(),
            session: roll_auth::SessionGrant::on(ext).cloned(),
            ip: ext.get::<roll_auth::ClientIp>().map(|c| c.0.to_string()),
            fixed: roll_auth::Fixed::on(ext),
        })
    }
}

impl Caller {
    /// The person, unless they act as the operator (an admin: D9).
    fn user(&self) -> Option<&str> {
        self.person.as_ref().filter(|p| !(p.admin && roll_auth::roles::decisions::ADMIN_IS_OPERATOR)).map(|p| p.user.as_str())
    }

    fn scope(&self) -> Scope<'_> {
        self.user().map_or(Scope::All, Scope::Member)
    }

    /// The namespace a new project gets: the person who makes it (an admin too), or the operator's.
    fn owner(&self) -> String {
        self.person.as_ref().map(|p| p.user.clone()).unwrap_or_default()
    }

    fn actor(&self) -> Actor {
        let id = match (self.user(), &self.grant) {
            (Some(u), _) => u.to_string(),
            (None, Some(g)) if g.kind != roll_auth::GrantKind::Session => format!("token:{}", g.id),
            (None, _) => self.person.as_ref().map_or_else(|| "operator".to_string(), |p| p.user.clone()),
        };
        // An admin's session acts as the operator, everything.
        let grant = self.grant.as_ref().filter(|g| self.user().is_some() || g.kind != roll_auth::GrantKind::Session).map(|g| (*g.scope).clone());
        Actor { id, user: self.user().map(str::to_string), grant, session: self.session.as_ref().map(|g| (*g.scope).clone()), ip: self.ip.clone(), fixed: self.fixed.clone() }
    }


    /// A person's own request, made with their session (never a token): accepting an invite.
    fn session_person(&self) -> crate::Result<&str> {
        let by_token = self.grant.as_ref().is_some_and(|g| g.kind != roll_auth::GrantKind::Session);
        match (&self.person, by_token) {
            (Some(p), false) => Ok(p.user.as_str()),
            _ => Err(Error::Forbidden("this is a signed-in person's own: sign in to roll and do it there, not with a token".into())),
        }
    }
}

pub fn router(ws: Arc<Workspace>) -> Router {
    Router::new()
        .route("/v1/workspace/projects", get(list).post(create))
        .route("/v1/workspace/projects/{id}", get(get_one).patch(update).delete(delete_project))
        .route("/v1/workspace/projects/{id}/resources/{kind}/{ref}", put(place).delete(remove))
        .route("/v1/workspace/projects/{id}/canvas", patch(arrange))
        .route("/v1/workspace/projects/{id}/members", get(members))
        .route("/v1/workspace/projects/{id}/events", get(events))
        .route("/v1/workspace/feed", get(feed))
        .route("/v1/workspace/projects/{id}/members/me", delete(leave))
        .route("/v1/workspace/projects/{id}/members/{user}", patch(set_role).delete(remove_member))
        .route("/v1/workspace/projects/{id}/invites", get(invites).post(invite))
        .route("/v1/workspace/projects/{id}/invites/{invite}", delete(revoke_invite))
        .route("/v1/workspace/projects/{id}/resources/{kind}/{ref}/shares/{with}", put(share_thing).delete(unshare_thing))
        .route("/v1/workspace/projects/{id}/homes", get(homes))
        .route("/v1/workspace/projects/{id}/homes/{kind}/{ref}", put(set_home))
        .route("/v1/workspace/projects/{id}/groups", get(project_groups))
        .route("/v1/workspace/projects/{id}/elevation-policy", get(elevation_policy).put(set_elevation_policy))
        .route("/v1/workspace/projects/{id}/groups/{group}", put(set_group_role).delete(remove_group_role))
        .route("/v1/workspace/projects/{id}/orgs/{org}", put(share_with_org).delete(unshare_with_org))
        .route("/v1/workspace/groups", get(groups).post(create_group))
        .route("/v1/workspace/groups/{group}", get(group).patch(update_group).delete(delete_group))
        .route("/v1/workspace/groups/{group}/members", get(group_members))
        .route("/v1/workspace/groups/{group}/members/{user}", put(add_group_member).delete(remove_group_member))
        .route("/v1/workspace/roles", get(roles))
        .route("/v1/workspace/invites", get(my_invites))
        .route("/v1/workspace/invites/{invite}/accept", post(accept))
        .route("/v1/workspace/invites/{invite}/decline", post(decline))
        .route("/v1/workspace/projects/{id}/transfer", post(transfer))
        .route("/v1/workspace/shortcuts", get(shortcuts))
        .route("/v1/workspace/shortcuts/{kind}/{ref}", put(add_shortcut).delete(remove_shortcut))
        // Orgs (docs/orgs.md).
        .route("/v1/orgs", get(orgs).post(create_org))
        .route("/v1/orgs/{org}", get(org).patch(update_org).delete(delete_org))
        .route("/v1/orgs/{org}/members", get(org_members))
        .route("/v1/orgs/{org}/members/me", patch(set_org_public).delete(leave_org))
        .route("/v1/orgs/{org}/members/{user}", patch(set_org_role).delete(remove_org_member))
        .route("/v1/orgs/{org}/invites", get(org_invites).post(org_invite))
        .route("/v1/orgs/{org}/invites/{invite}", delete(revoke_org_invite))
        .route("/v1/orgs/{org}/invites/{invite}/resend", post(resend_org_invite))
        .route("/v1/orgs/{org}/groups", get(org_groups))
        .route("/v1/orgs/{org}/groups/{group}", put(link_org_group).delete(unlink_org_group))
        .route("/v1/orgs/{org}/shared/{project}", delete(end_org_share))
        .route("/v1/orgs/{org}/affiliated", get(affiliated).post(create_affiliated))
        .route("/v1/orgs/{org}/affiliated/{other}", put(affiliate).delete(end_affiliation))
        .route("/v1/orgs/{org}/affiliated/asks/{ask}", delete(drop_affiliation_ask))
        .route("/v1/orgs/{org}/affiliated/asks/{ask}/accept", post(accept_affiliation))
        .route("/v1/org-names/{name}/proof", post(prove_name))
        .route("/v1/org-invites", get(my_org_invites))
        .route("/v1/org-invites/{invite}/accept", post(accept_org_invite))
        .route("/v1/org-invites/{invite}/decline", post(decline_org_invite))
        .with_state(ws)
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            Error::BadRequest(_) => (StatusCode::BAD_REQUEST, None),
            Error::NotFound(_) => (StatusCode::NOT_FOUND, None),
            Error::Conflict(_) => (StatusCode::CONFLICT, None),
            Error::Forbidden(_) => (StatusCode::FORBIDDEN, Some("forbidden")),
            Error::LastOwner(_) => (StatusCode::CONFLICT, Some("last_owner")),
            Error::Limit(_) => (StatusCode::CONFLICT, Some("limit")),
            Error::Managed(_) => (StatusCode::FORBIDDEN, Some("managed")),
            Error::TooMany(_) => (StatusCode::BAD_REQUEST, Some("limit")),
            Error::Refused(r) => {
                let status = StatusCode::from_u16(r.status).unwrap_or(StatusCode::CONFLICT);
                return (status, Json(json!({ "error": r.message, "code": r.code }))).into_response();
            }
            Error::Moved(name) => {
                let location = format!("/v1/orgs/{name}");
                let body = Json(json!({ "error": self.to_string(), "redirect": name }));
                return (StatusCode::MOVED_PERMANENTLY, [(axum::http::header::LOCATION, location)], body).into_response();
            }
            Error::Resync(next) => {
                let body = Json(json!({ "error": self.to_string(), "code": "resync", "next": next }));
                return (StatusCode::GONE, body).into_response();
            }
            Error::Db(e) if e.is_unavailable() => (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")),
            Error::Db(code_sql::Error::Unfit(why)) => return Error::BadRequest((*why).into()).into_response(),
            Error::Db(_) | Error::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, None),
        };
        let mut body = json!({ "error": self.to_string() });
        if let Some(c) = code {
            body["code"] = json!(c);
        }
        (status, Json(body)).into_response()
    }
}

/// Run `f` off the async runtime: the store blocks on its database.
async fn blocking<T: Send + 'static>(ws: Arc<Workspace>, f: impl FnOnce(&Workspace) -> crate::Result<T> + Send + 'static) -> crate::Result<T> {
    tokio::task::spawn_blocking(move || f(&ws)).await.map_err(|e| Error::Internal(e.to_string()))?
}

/// The body as JSON, a 400 in the API's shape if it isn't.
fn body<T: DeserializeOwned>(b: &Bytes) -> crate::Result<T> {
    serde_json::from_slice(b).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    /// An org (its id or name) to make the project in: its owners and admins.
    org: Option<String>,
    #[serde(default)]
    description: String,
    icon: Option<Value>,
}

#[derive(Deserialize)]
struct PlaceBody {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteBody {
    email: String,
    role: String,
    #[serde(default)]
    environments: Option<Vec<String>>,
}

async fn list(State(ws): S, me: Caller) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| told(ws, &me, ws.list(me.scope())?)).await?).into_response())
}

async fn create(State(ws): S, me: Caller, b: Bytes) -> crate::Result<Response> {
    let CreateBody { name, description, icon, org } = body(&b)?;
    let project = blocking(ws, move |ws| match org {
        None => ws.create(&me.owner(), &name, &description, icon.as_ref()),
        Some(org) => {
            let org = ws.org_for_new_project(&me.actor(), &org)?;
            let p = ws.create(&org, &name, &description, icon.as_ref())?;
            ws.get(me.scope(), &p.id)
        }
    })
    .await?;
    Ok((StatusCode::CREATED, Json(project)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferBody {
    #[serde(default)]
    org: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

/// `{org}`: the project moves into the org's namespace; `{"to": "me"}`: out of its org, to the
/// person asking (docs/orgs.md, "Transfer").
async fn transfer(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let TransferBody { org, to } = body(&b)?;
    let actor = me.actor();
    let p = match (org, to.as_deref()) {
        (Some(org), None) => blocking(ws, move |ws| ws.transfer_project(&actor, &id, &org)).await?,
        (None, Some("me")) => blocking(ws, move |ws| ws.transfer_project_out(&actor, &id)).await?,
        _ => return Err(Error::BadRequest(r#"a transfer names an org ({"org"}) or moves out of one ({"to": "me"})"#.into())),
    };
    Ok(Json(p).into_response())
}

async fn get_one(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| Ok(told(ws, &me, vec![ws.get(me.scope(), &id)?])?.remove(0))).await?).into_response())
}

/// `projects` as they're answered: each card with what this caller may know of where its resource
/// belongs ([`crate::belongs`]), and what's shared with them one by one ([`crate::thing_shares`]).
fn told(ws: &Workspace, me: &Caller, projects: Vec<crate::Project>) -> crate::Result<Vec<Value>> {
    let belongs = ws.belongs(&me.actor(), &projects);
    let shares = ws.shares_of(&me.actor(), &projects)?;
    let with = |(project, belongs): (crate::Project, Vec<crate::belongs::Belongs>)| {
        let mut project = json!(project);
        for (card, b) in project["resources"].as_array_mut().into_iter().flatten().zip(belongs) {
            if let (Some(card), Value::Object(b)) = (card.as_object_mut(), json!(b)) {
                card.extend(b);
            }
        }
        project
    };
    let all = projects.into_iter().zip(belongs).map(with).zip(shares.here.into_iter().zip(shares.out));
    Ok(all
        .map(|(mut project, (here, out))| {
            crate::thing_shares::told(&mut project, here, out);
            project
        })
        .collect())
}

/// What one thing is shared for, and where its card goes on the other canvas (left out: a free place).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShareBody {
    access: String,
    #[serde(default)]
    at: Option<crate::Spot>,
}

async fn share_thing(State(ws): S, me: Caller, Path((id, kind, r#ref, with)): Path<(String, String, String, String)>, b: Bytes) -> crate::Result<Response> {
    let kind = Kind::parse(&kind)?;
    let ShareBody { access, at } = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.share_thing(&actor, &id, (kind, &r#ref), &with, &access, at)).await?).into_response())
}

async fn unshare_thing(State(ws): S, me: Caller, Path((id, kind, r#ref, with)): Path<(String, String, String, String)>) -> crate::Result<StatusCode> {
    let kind = Kind::parse(&kind)?;
    let actor = me.actor();
    blocking(ws, move |ws| ws.unshare_thing(&actor, &id, kind, &r#ref, &with)).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn text(o: &mut Map<String, Value>, k: &str) -> crate::Result<Option<String>> {
    match o.remove(k) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(Error::BadRequest(format!("{k} is a string"))),
    }
}

/// `{name?, description?, icon?}`: what's there changes; `"icon": null` goes back to the default.
async fn update(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let mut o: Map<String, Value> = body(&b)?;
    let change = crate::Change {
        name: text(&mut o, "name")?,
        description: text(&mut o, "description")?,
        icon: o.remove("icon").map(|v| if v.is_null() { None } else { Some(v) }),
    };
    if let Some(k) = o.keys().next() {
        return Err(Error::BadRequest(format!("unknown field {k}")));
    }
    Ok(Json(blocking(ws, move |ws| Ok(told(ws, &me, vec![ws.update(me.scope(), &id, &change)?])?.remove(0))).await?).into_response())
}

/// A product may refuse (roll secrets: `409 project_holds_secrets` until a secrets admin passes
/// `?confirm=<the project's name or id>`); the request goes to it as it came.
async fn delete_project(State(ws): S, me: Caller, Path(id): Path<String>, request: axum::http::request::Parts) -> crate::Result<StatusCode> {
    blocking(ws, move |ws| ws.delete(me.scope(), &id, &request)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What the project is still home to, as its delete's refusal names it: for whoever may delete it.
async fn homes(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    let deletes = me.actor().allowed(&id, roll_auth::scope::Action::Delete);
    let homes = blocking(ws, move |ws| {
        let project = ws.get(me.scope(), &id)?;
        if !deletes {
            return Err(Error::Forbidden("what a project is still home to is for whoever may delete it".into()));
        }
        ws.still_home(&project)
    })
    .await?;
    Ok(Json(homes).into_response())
}

async fn place(State(ws): S, me: Caller, Path((id, kind, r#ref)): Path<(String, String, String)>, b: Bytes) -> crate::Result<Response> {
    let kind = Kind::parse(&kind)?;
    let PlaceBody { x, y } = body(&b)?;
    Ok(Json(blocking(ws, move |ws| ws.place_unless(me.scope(), &id, kind, &r#ref, x, y, &me.fixed)).await?).into_response())
}

/// Only where cards stand: whoever may do this may not add, take off, rename or connect anything.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArrangeBody {
    positions: std::collections::BTreeMap<String, crate::Spot>,
}

async fn arrange(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let ArrangeBody { positions } = body(&b)?;
    Ok(Json(blocking(ws, move |ws| ws.arrange(me.scope(), &id, &positions)).await?).into_response())
}

async fn remove(State(ws): S, me: Caller, Path((id, kind, r#ref)): Path<(String, String, String)>) -> crate::Result<StatusCode> {
    let kind = Kind::parse(&kind)?;
    blocking(ws, move |ws| ws.remove_unless(me.scope(), &id, kind, &r#ref, &me.fixed)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn members(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    let emails = me.actor().manages(&id);
    Ok(Json(blocking(ws, move |ws| ws.members(me.scope(), &id, emails)).await?).into_response())
}

/// `?after=&limit=&kinds=&latest=1` (docs/workspace.md, "Events"): whoever sees the members, with
/// an invite's address only for those who see it there.
async fn events(State(ws): S, me: Caller, Path(id): Path<String>, Query(q): Query<crate::EventsQuery>) -> crate::Result<Response> {
    let emails = me.actor().manages(&id);
    Ok(Json(blocking(ws, move |ws| ws.events(me.scope(), &id, q, emails)).await?).into_response())
}

/// How many live feed streams one credential holds open on one node (a tab each, a few devices):
/// counted per session or token, so a leaked token never holds the person's own tabs out.
pub(crate) const FEED_STREAMS: usize = 8;

/// A credential's place among the node's open streams, given back when the stream ends.
struct StreamPermit {
    streams: Arc<std::sync::Mutex<std::collections::HashMap<String, usize>>>,
    key: String,
}

impl Drop for StreamPermit {
    fn drop(&mut self) {
        let mut m = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

impl Caller {
    /// The live feed's reader: who's asking, and the credential it asks about again as it reads.
    fn viewer(&self) -> crate::Viewer {
        let credential = match (&self.person, &self.grant) {
            (_, Some(g)) if g.kind != roll_auth::GrantKind::Session => crate::Credential::Token { grant: g.id.to_string() },
            (Some(p), _) => crate::Credential::Session { user: p.user.clone(), session: p.session.clone(), admin: p.admin },
            (None, _) => crate::Credential::Operator,
        };
        crate::Viewer::new(self.actor(), credential)
    }
}

/// The live feed (docs/workspace.md, "The live feed"): a page after `?after=` as JSON, or with
/// `Accept: text/event-stream` every event from `Last-Event-ID` (or `?after=`, else now) as it's
/// stamped, from this node's reader. A cursor it can't follow is a 410 `resync` (a page) or an
/// `event: reset` (a stream), with the head to start again from.
async fn feed(State(ws): S, me: Caller, headers: axum::http::HeaderMap, Query(q): Query<crate::FeedQuery>) -> crate::Result<Response> {
    let mut viewer = me.viewer();
    let streaming = headers.get(axum::http::header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("text/event-stream"));
    if !streaming {
        return Ok(Json(blocking(ws, move |ws| ws.feed_page(&mut viewer, &q)).await?).into_response());
    }
    if q.latest.is_some() {
        return Err(Error::BadRequest("a stream starts from now unless it names a cursor: leave out latest".into()));
    }
    // A reconnecting EventSource sends Last-Event-ID; an empty one is no cursor.
    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let after = last.or(q.after);
    let key = viewer.credential().key();
    let permit = {
        let mut m = ws.streams.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(key.clone()).or_insert(0);
        if *n >= FEED_STREAMS {
            return Ok((StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": format!("at most {FEED_STREAMS} live feeds open at once with one session or token"), "code": "limit" }))).into_response());
        }
        *n += 1;
        StreamPermit { streams: ws.streams.clone(), key }
    };
    let w = ws.clone();
    let live = tokio::task::spawn_blocking(move || w.stream(viewer, after)).await.map_err(|e| Error::Internal(e.to_string()))??;
    let stream = futures::stream::unfold((live, permit), |(mut live, permit)| async move {
        use axum::response::sse::Event;
        let ev = match live.next().await? {
            crate::Out::Event(e) => Event::default().id(e.cursor.clone()).data(serde_json::to_string(&e).unwrap_or_default()),
            crate::Out::Reset { code, next } => Event::default().event("reset").id(next.clone()).data(json!({ "code": code, "next": next }).to_string()),
        };
        Some((Ok::<_, std::convert::Infallible>(ev), (live, permit)))
    });
    // Something at once: an engine that resolves `fetch` only on the first body bytes (WebKit).
    let opened = futures::stream::once(async { Ok::<_, std::convert::Infallible>(axum::response::sse::Event::default().comment("open")) });
    let sse = axum::response::sse::Sse::new(futures::StreamExt::chain(opened, stream)).keep_alive(axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(15)));
    // Never a shared cache's: it's this caller's.
    let mut resp = sse.into_response();
    resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("private, no-cache"));
    Ok(resp)
}

/// `{role?, environments?}`: a missing role keeps the current one, and `"environments": null`
/// goes back to the default.
async fn set_role(State(ws): S, me: Caller, Path((id, user)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let mut o: Map<String, Value> = body(&b)?;
    let role = text(&mut o, "role")?;
    let environments: Option<Option<Vec<String>>> = match o.remove("environments") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(serde_json::from_value(v).map_err(|_| Error::BadRequest("environments is a list of names".into()))?)),
    };
    if let Some(k) = o.keys().next() {
        return Err(Error::BadRequest(format!("unknown field {k}")));
    }
    let actor = me.actor();
    let scope_user = me.user().map(str::to_string);
    let m = blocking(ws, move |ws| {
        let current = ws.members(scope_user.as_deref().map_or(Scope::All, Scope::Member), &id, false)?.into_iter().find(|m| m.user == user).ok_or_else(|| Error::NotFound(format!("{user} isn't a member of {id}")))?;
        let role = role.unwrap_or_else(|| current.role.as_str().to_string());
        // Only a developer is narrowed: another role keeps no environments it wasn't given.
        let environments = match environments {
            Some(e) => e,
            None if role == "developer" => current.environments,
            None => None,
        };
        ws.set_role(&actor, &id, &user, &role, environments)
    })
    .await?;
    Ok(Json(m).into_response())
}

async fn remove_member(State(ws): S, me: Caller, Path((id, user)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_member(&actor, &id, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Leave a project: any member, as themselves.
async fn leave(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<StatusCode> {
    let Some(user) = me.user().map(str::to_string) else { return Err(Error::BadRequest("only a member leaves a project: the operator isn't one".into())) };
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_member(&actor, &id, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn invites(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    let actor = me.actor();
    let list = blocking(ws, move |ws| ws.invites(me.scope(), &id).and_then(|l| if actor.manages(&id) { Ok(l) } else { Err(Error::Forbidden("only the project's admins see its invites".into())) })).await?;
    Ok(Json(list).into_response())
}

async fn invite(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let InviteBody { email, role, environments } = body(&b)?;
    let actor = me.actor();
    let (invite, url) = blocking(ws, move |ws| ws.invite(&actor, &id, &email, &role, environments)).await?;
    let mut v = serde_json::to_value(invite).expect("JSON");
    v["url"] = json!(url);
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn revoke_invite(State(ws): S, me: Caller, Path((id, invite)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.revoke_invite(&actor, &id, &invite)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_home(State(ws): S, me: Caller, Path((id, kind, r#ref)): Path<(String, String, String)>) -> crate::Result<Response> {
    let kind = Kind::parse(&kind)?;
    let actor = me.actor();
    let r2 = r#ref.clone();
    let id2 = id.clone();
    blocking(ws, move |ws| ws.set_home(&actor, &id2, kind, &r2, false)).await?;
    Ok(Json(json!({ "kind": kind, "ref": r#ref, "project": id })).into_response())
}

/// The built-in roles and their rules (`{project}` stands for the project), for the members page
/// and the token builder.
async fn roles() -> Response {
    use roll_auth::roles::{DeveloperDefault, Membership, Role, decisions, rules};
    let roles: Vec<Value> = Role::ALL.iter().map(|r| json!({ "role": r, "rules": rules(&Membership { project: "{project}".into(), role: *r, environments: None }) })).collect();
    let default = match decisions::DEVELOPER_DEFAULT {
        DeveloperDefault::Unprotected => "unprotected",
        DeveloperDefault::All => "all",
        DeveloperDefault::None => "none",
    };
    Json(json!({ "roles": roles, "products": roll_auth::roles::MEMBER_PRODUCTS, "developer_default": default })).into_response()
}

async fn my_invites(State(ws): S, me: Caller) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    Ok(Json(blocking(ws, move |ws| ws.my_invites(&user)).await?).into_response())
}

/// `{invite}` is its id (`pin_…`) or the link's token (`rlv_…`).
async fn accept(State(ws): S, me: Caller, Path(invite): Path<String>) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    let ip = me.ip.clone();
    Ok(Json(blocking(ws, move |ws| ws.accept(&user, &invite, ip)).await?).into_response())
}

async fn decline(State(ws): S, me: Caller, Path(invite): Path<String>) -> crate::Result<StatusCode> {
    let user = me.session_person()?.to_string();
    let ip = me.ip.clone();
    blocking(ws, move |ws| ws.decline(&user, &invite, ip)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Shortcuts (docs/workspace.md, "Shortcuts"): a signed-in person's own, with their session. ──

async fn shortcuts(State(ws): S, me: Caller) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    Ok(Json(blocking(ws, move |ws| ws.shortcuts(&user)).await?).into_response())
}

async fn add_shortcut(State(ws): S, me: Caller, Path((kind, r#ref)): Path<(String, String)>) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    Ok(Json(blocking(ws, move |ws| ws.add_shortcut(&user, &kind, &r#ref)).await?).into_response())
}

async fn remove_shortcut(State(ws): S, me: Caller, Path((kind, r#ref)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let user = me.session_person()?.to_string();
    blocking(ws, move |ws| ws.remove_shortcut(&user, &kind, &r#ref)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Groups (docs/members-v1-1.md): server-wide groups are the operator's and roll's admins'
// (D12; no catalogue row, so rolld's gate lets only a person's session through to here, and a
// person acting as themselves is refused below); a group's roles on a project are the project's
// admins' (catalogue rows), given only by one who is in the group (D11). ──

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupBody {
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    after: String,
    limit: Option<i64>,
}

async fn groups(State(ws): S, me: Caller) -> crate::Result<Response> {
    let viewer = me.user().map(str::to_string);
    Ok(Json(blocking(ws, move |ws| ws.groups(viewer.as_deref())).await?).into_response())
}

async fn create_group(State(ws): S, me: Caller, b: Bytes) -> crate::Result<Response> {
    let GroupBody { name, description } = body(&b)?;
    let actor = me.actor();
    let g = blocking(ws, move |ws| ws.create_group(&actor, &name, &description)).await?;
    Ok((StatusCode::CREATED, Json(g)).into_response())
}

async fn group(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    let viewer = me.user().map(str::to_string);
    Ok(Json(blocking(ws, move |ws| ws.group(viewer.as_deref(), &id)).await?).into_response())
}

/// `{name?, description?}`.
async fn update_group(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let mut o: Map<String, Value> = body(&b)?;
    let (name, description) = (text(&mut o, "name")?, text(&mut o, "description")?);
    if let Some(k) = o.keys().next() {
        return Err(Error::BadRequest(format!("unknown field {k}")));
    }
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.update_group(&actor, &id, name.as_deref(), description.as_deref())).await?).into_response())
}

async fn delete_group(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.delete_group(&actor, &id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `?after=<usr_…>&limit=` (up to 500).
async fn group_members(State(ws): S, me: Caller, Path(id): Path<String>, Query(p): Query<Page>) -> crate::Result<Response> {
    let viewer = me.user().map(str::to_string);
    Ok(Json(blocking(ws, move |ws| ws.group_members(viewer.as_deref(), &id, &p.after, p.limit.unwrap_or(crate::groups::MEMBERS_PAGE_MAX))).await?).into_response())
}

async fn add_group_member(State(ws): S, me: Caller, Path((id, user)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.add_group_member(&actor, &id, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_group_member(State(ws): S, me: Caller, Path((id, user)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_group_member(&actor, &id, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn project_groups(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| ws.project_groups(me.scope(), &id)).await?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupRoleBody {
    role: String,
    #[serde(default)]
    environments: Option<Vec<String>>,
}

async fn set_group_role(State(ws): S, me: Caller, Path((id, group)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let GroupRoleBody { role, environments } = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.set_group_role(&actor, &id, &group, &role, environments)).await?).into_response())
}

async fn remove_group_role(State(ws): S, me: Caller, Path((id, group)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_group_role(&actor, &id, &group)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Share a project with an org (docs/orgs.md, "Sharing a project").
async fn share_with_org(State(ws): S, me: Caller, Path((id, org)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let GroupRoleBody { role, environments } = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.share_with_org(&actor, &id, &org, &role, environments)).await?).into_response())
}

async fn unshare_with_org(State(ws): S, me: Caller, Path((id, org)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.unshare_with_org(&actor, &id, &org)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The org's side of it: a project shared with it goes out of it.
async fn end_org_share(State(ws): S, me: Caller, Path((org, project)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.end_org_share(&actor, &org, &project)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn elevation_policy(State(ws): S, me: Caller, Path(id): Path<String>) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| ws.elevation_policy(me.scope(), &id)).await?).into_response())
}

async fn set_elevation_policy(State(ws): S, me: Caller, Path(id): Path<String>, b: Bytes) -> crate::Result<Response> {
    let policy: crate::ElevationPolicy = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.set_elevation_policy(&actor, &id, &policy)).await?).into_response())
}

// ── Orgs (docs/orgs.md): rolld's gate decides `/v1/orgs/{org}…` from the person's org role (its
// catalogue rows), lets a person make an org (a person's own), and lets only a person's session
// answer an invite (`/v1/org-invites`, no row) or prove a name (`/v1/org-names`); each write here checks the caller's rules again. ──

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgBody {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgPatch {
    name: Option<String>,
    display_name: Option<String>,
    base_repo_permission: Option<String>,
    base_project_role: Option<String>,
    member_machines: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgRoleBody {
    role: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgPublicBody {
    public: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrgInviteBody {
    handle: Option<String>,
    email: Option<String>,
    role: String,
}

async fn orgs(State(ws): S, me: Caller) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| ws.orgs(me.scope())).await?).into_response())
}

/// Anyone signed in makes an org and is its first owner (an admin account too); the operator's
/// has no members.
async fn create_org(State(ws): S, me: Caller, b: Bytes) -> crate::Result<Response> {
    let OrgBody { name, display_name } = body(&b)?;
    let actor = me.actor();
    let maker = me.person.as_ref().map(|p| p.user.clone());
    let org = blocking(ws, move |ws| ws.create_org(&actor, maker.as_deref(), &name, display_name.as_deref())).await?;
    Ok((StatusCode::CREATED, Json(org)).into_response())
}

/// The record that proves a well-known name is the caller's to take, looked for when it was asked
/// for before: a person's session's, as taking the name is theirs.
async fn prove_name(State(ws): S, me: Caller, Path(name): Path<String>) -> crate::Result<Response> {
    let person = me.session_person()?.to_string();
    let who = person.clone();
    let (mut proof, look) = blocking(ws.clone(), move |ws| ws.name_record(&who, &name)).await?;
    if look && let Some(txt) = ws.txt_lookup.get() && txt(proof.dns.name.clone()).await.iter().any(|v| v.trim() == proof.dns.value) {
        let name = proof.name.clone();
        blocking(ws, move |ws| ws.name_proved(&person, &name)).await?;
        proof.proved = true;
    }
    Ok(Json(proof).into_response())
}

async fn org(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<Response> {
    Ok(Json(blocking(ws, move |ws| ws.org(me.scope(), &org)).await?).into_response())
}

async fn update_org(State(ws): S, me: Caller, Path(org): Path<String>, b: Bytes) -> crate::Result<Response> {
    let OrgPatch { name, display_name, base_repo_permission, base_project_role, member_machines } = body(&b)?;
    let change = crate::OrgChange { name, display_name, base_repo_permission, base_project_role, member_machines };
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.update_org(&actor, &org, &change)).await?).into_response())
}

async fn delete_org(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.delete_org(&actor, &org)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn org_members(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<Response> {
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.org_members(&actor, &org)).await?).into_response())
}

async fn set_org_role(State(ws): S, me: Caller, Path((org, user)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let OrgRoleBody { role } = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.set_org_role(&actor, &org, &user, &role)).await?).into_response())
}

async fn remove_org_member(State(ws): S, me: Caller, Path((org, user)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_org_member(&actor, &org, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Show or hide the caller's own membership on their public profile: any member, as themselves.
async fn set_org_public(State(ws): S, me: Caller, Path(org): Path<String>, b: Bytes) -> crate::Result<Response> {
    let OrgPublicBody { public } = body(&b)?;
    let Some(user) = me.user().map(str::to_string) else { return Err(Error::BadRequest("only a member shows their membership: the operator isn't one".into())) };
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.set_org_public(&actor, &org, &user, public)).await?).into_response())
}

/// Leave an org: any member, as themselves.
async fn leave_org(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<StatusCode> {
    let Some(user) = me.user().map(str::to_string) else { return Err(Error::BadRequest("only a member leaves an org: the operator isn't one".into())) };
    let actor = me.actor();
    blocking(ws, move |ws| ws.remove_org_member(&actor, &org, &user)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn org_invites(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<Response> {
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.org_invites(&actor, &org)).await?).into_response())
}

async fn org_invite(State(ws): S, me: Caller, Path(org): Path<String>, b: Bytes) -> crate::Result<Response> {
    let OrgInviteBody { handle, email, role } = body(&b)?;
    let actor = me.actor();
    let (invite, url) = blocking(ws, move |ws| ws.org_invite(&actor, &org, handle.as_deref(), email.as_deref(), &role)).await?;
    let mut v = serde_json::to_value(invite).expect("JSON");
    v["url"] = json!(url);
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

/// A fresh link for a pending invite (the old one stops working), mailed again.
async fn resend_org_invite(State(ws): S, me: Caller, Path((org, invite)): Path<(String, String)>) -> crate::Result<Response> {
    let actor = me.actor();
    let (invite, url) = blocking(ws, move |ws| ws.resend_org_invite(&actor, &org, &invite)).await?;
    let mut v = serde_json::to_value(invite).expect("JSON");
    v["url"] = json!(url);
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn revoke_org_invite(State(ws): S, me: Caller, Path((org, invite)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.revoke_org_invite(&actor, &org, &invite)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn org_groups(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<Response> {
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.org_groups(&actor, &org)).await?).into_response())
}

/// Link a SCIM group to the org as `member` or `admin` (its owners): its people are members.
async fn link_org_group(State(ws): S, me: Caller, Path((org, group)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let OrgRoleBody { role } = body(&b)?;
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.link_org_group(&actor, &org, &group, &role)).await?).into_response())
}

async fn unlink_org_group(State(ws): S, me: Caller, Path((org, group)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.unlink_org_group(&actor, &org, &group)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Who the org is affiliated with, and which orgs with it (docs/orgs.md, "Affiliated
/// organisations").
async fn affiliated(State(ws): S, me: Caller, Path(org): Path<String>) -> crate::Result<Response> {
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.affiliated(&actor, &org)).await?).into_response())
}

/// A new org affiliated with this one. What it says nothing of is as a company making a name for
/// one of its projects wants it: paid for and open to its people, and not shown publicly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAffiliated {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    public: bool,
    #[serde(default = "yes")]
    pays: bool,
    #[serde(default = "everyone")]
    access: crate::AffiliateAccess,
}

fn yes() -> bool {
    true
}

fn everyone() -> crate::AffiliateAccess {
    crate::AffiliateAccess::Everyone
}

async fn create_affiliated(State(ws): S, me: Caller, Path(org): Path<String>, b: Bytes) -> crate::Result<Response> {
    let NewAffiliated { name, display_name, public, pays, access } = body(&b)?;
    let actor = me.actor();
    let maker = me.person.as_ref().map(|p| p.user.clone());
    let terms = crate::AffiliateTerms { public, pays, access };
    let made = blocking(ws, move |ws| ws.create_affiliated_org(&actor, &org, maker.as_deref(), &name, display_name.as_deref(), terms)).await?;
    Ok((StatusCode::CREATED, Json(made)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AffiliateBody {
    #[serde(rename = "as", default)]
    side: Option<crate::AffiliateSide>,
    #[serde(default)]
    public: Option<bool>,
    #[serde(default)]
    pays: Option<bool>,
    #[serde(default)]
    access: Option<crate::AffiliateAccess>,
}

/// Affiliate two orgs, or change what their link does; where it takes the other's owners, ask them.
async fn affiliate(State(ws): S, me: Caller, Path((org, other)): Path<(String, String)>, b: Bytes) -> crate::Result<Response> {
    let AffiliateBody { side, public, pays, access } = body(&b)?;
    let actor = me.actor();
    let change = crate::AffiliateChange { public, pays, access };
    Ok(Json(blocking(ws, move |ws| ws.affiliate(&actor, &org, &other, side, change)).await?).into_response())
}

async fn end_affiliation(State(ws): S, me: Caller, Path((org, other)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.end_affiliation(&actor, &org, &other)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn accept_affiliation(State(ws): S, me: Caller, Path((org, ask)): Path<(String, String)>) -> crate::Result<Response> {
    let actor = me.actor();
    Ok(Json(blocking(ws, move |ws| ws.accept_affiliation(&actor, &org, &ask)).await?).into_response())
}

async fn drop_affiliation_ask(State(ws): S, me: Caller, Path((org, ask)): Path<(String, String)>) -> crate::Result<StatusCode> {
    let actor = me.actor();
    blocking(ws, move |ws| ws.drop_affiliation_ask(&actor, &org, &ask)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn my_org_invites(State(ws): S, me: Caller) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    Ok(Json(blocking(ws, move |ws| ws.my_org_invites(&user)).await?).into_response())
}

/// `{invite}` is its id (`oin_…`) or the link's token (`rlv_…`).
async fn accept_org_invite(State(ws): S, me: Caller, Path(invite): Path<String>) -> crate::Result<Response> {
    let user = me.session_person()?.to_string();
    let ip = me.ip.clone();
    Ok(Json(blocking(ws, move |ws| ws.answer_org_invite(&user, &invite, true, ip)).await?).into_response())
}

async fn decline_org_invite(State(ws): S, me: Caller, Path(invite): Path<String>) -> crate::Result<StatusCode> {
    let user = me.session_person()?.to_string();
    let ip = me.ip.clone();
    blocking(ws, move |ws| ws.answer_org_invite(&user, &invite, false, ip)).await?;
    Ok(StatusCode::NO_CONTENT)
}
