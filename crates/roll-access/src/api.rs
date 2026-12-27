//! `/v1/access` (docs/permissions.md, "HTTP API"): grants, approvals, the audit log and OAuth
//! clients, for the dashboard and `roll token`. The gate has already decided each request (the
//! catalogue's `access` rows); handlers only tell the operator from a grant.

use crate::store::{AuditQuery, GrantChange, NewGrant};
use crate::{USER_REACH, Access, Error, catalog};
use axum::extract::{Path, Query, State};
use axum::http::{Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use roll_auth::GrantKind;
use roll_auth::scope::{Action, Outcome, PRODUCTS, Scope, Target};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Access>>;

pub fn router(access: Arc<Access>) -> Router {
    Router::new()
        .route("/v1/access", get(me))
        .route("/v1/access/catalog", get(catalog_view))
        .route("/v1/access/check", post(check))
        .route("/v1/workspace/projects/{id}/can", get(crate::can::route))
        .route("/v1/access/simulate", post(crate::simulate::route))
        .route("/v1/access/tokens", get(list).post(create))
        .route("/v1/access/tokens/revoke", post(revoke_many))
        .route("/v1/access/people/{user}/revoke", post(revoke_person))
        .route("/v1/access/tokens/{id}", get(get_one).patch(update).delete(revoke))
        .route("/v1/access/tokens/{id}/rotate", post(rotate))
        .route("/v1/access/tokens/{id}/suspend", post(crate::sponsors::suspend))
        .route("/v1/access/tokens/{id}/resume", post(crate::sponsors::resume))
        .route("/v1/access/tokens/{id}/sponsor", axum::routing::put(crate::sponsors::set_sponsor))
        .route("/v1/access/tokens/{id}/confirm", post(crate::sponsors::confirm))
        .route("/v1/access/tokens/{id}/approve", post(approve_token))
        .route("/v1/access/tokens/{id}/deny", post(deny_token))
        .route("/v1/access/tokens/{id}/tighten", get(tighten).post(apply_tighten))
        .route("/v1/access/tokens/{id}/networks", get(networks))
        .route("/v1/access/checkup", get(checkup))
        .route("/v1/access/reach", get(crate::reach::route))
        .route("/v1/access/tokens/{id}/temporary/{approval}", axum::routing::delete(forget))
        .route("/v1/access/requests", post(request_access))
        .route("/v1/access/approvals", get(approvals))
        .route("/v1/access/approvals/decided", get(decided))
        .route("/v1/access/approvals/{id}", get(approval))
        .route("/v1/access/approvals/{id}/approve", post(approve))
        .route("/v1/access/approvals/{id}/factor", post(start_factor))
        .route("/v1/access/approvals/{id}/deny", post(deny))
        .route("/v1/access/elevations", get(crate::elevation::list).post(crate::elevation::ask))
        .route("/v1/access/elevations/{id}", get(crate::elevation::get_one).delete(crate::elevation::end))
        .route("/v1/access/elevations/{id}/confirm", post(crate::elevation::confirm))
        .route("/v1/access/audit", get(audit))
        .route("/v1/access/audit/digests", get(audit_digests))
        .route("/v1/access/activity", get(activity))
        .route("/v1/access/alerts", get(alerts))
        .route("/v1/access/feedback", post(feedback))
        .route("/v1/access/audit/sinks", get(sinks).post(create_sink))
        .route("/v1/access/audit/sinks/{id}", axum::routing::delete(delete_sink))
        .route("/v1/access/audit/sinks/{id}/retry", post(retry_sink))
        .route("/v1/access/audit/sinks/{id}/skip", post(skip_sink))
        .route("/v1/access/notify", get(notify).put(set_notify))
        .route("/v1/access/policy", get(policy).put(set_policy))
        .route("/v1/access/enterprise", get(crate::enterprise::get_config))
        .route("/v1/access/enterprise/idps", axum::routing::put(crate::enterprise::put_idps))
        .route("/v1/access/enterprise/apps", post(crate::enterprise::add_app))
        .route("/v1/access/enterprise/apps/{id}", axum::routing::delete(crate::enterprise::remove_app).patch(crate::enterprise::update_app))
        .route("/v1/access/enterprise/apps/{id}/rotate", post(crate::enterprise::rotate_app))
        .route("/v1/access/clients", get(crate::clients_api::list).post(crate::clients_api::create))
        .route("/v1/access/clients/{id}", axum::routing::delete(crate::clients_api::revoke))
        .route("/v1/access/clients/{id}/rotate", post(crate::clients_api::rotate))
        .route("/v1/access/oauth/clients", get(clients))
        .route("/v1/access/oauth/clients/{id}", get(client))
        .route("/v1/access/oauth/authorize", post(crate::oauth::authorize))
        .route("/v1/access/oauth/step-ups/{id}", get(crate::oauth::step_up_view))
        .route("/v1/access/oauth/devices/{code}", get(crate::oauth::device_view).post(crate::oauth::device_approve).delete(crate::oauth::device_deny))
        .route_layer(axum::middleware::from_fn_with_state(access.clone(), audit_changes))
        .with_state(access)
}

/// The grant a change made or touched, for its audit row, when the path doesn't name it (a new
/// token, a client connected): set on the answer by the handler.
#[derive(Clone)]
pub(crate) struct Changed(pub String);

/// The fresh second factor an approval was approved with (`passkey`, `totp`): the audit row says
/// which, never a code.
#[derive(Clone, Copy)]
pub(crate) struct ProvedFactor(pub roll_auth::Factor);

/// What a change is called in the audit log (`decision`), by its route and method: GitHub's
/// `personal_access_token.create`, `oauth_authorization.create` and the like.
fn change_name(method: &axum::http::Method, route: &str) -> String {
    use axum::http::Method;
    let last = route.rsplit('/').next().unwrap_or_default();
    match (method, route) {
        (&Method::POST, "/v1/access/tokens") => "create".into(),
        (&Method::PATCH, "/v1/access/tokens/{id}") => "change".into(),
        (&Method::DELETE, "/v1/access/tokens/{id}") => "revoke".into(),
        (&Method::POST, "/v1/access/tokens/revoke") => "revoke_many".into(),
        (&Method::DELETE, "/v1/access/tokens/{id}/temporary/{approval}") => "forget".into(),
        (&Method::POST, "/v1/access/oauth/authorize") => "connect".into(),
        (&Method::POST, "/v1/access/oauth/devices/{code}") => "connect".into(),
        (&Method::DELETE, "/v1/access/oauth/devices/{code}") => "refuse".into(),
        (&Method::PUT, "/v1/access/policy") => "policy".into(),
        (&Method::PUT, "/v1/access/notify") => "notify".into(),
        (&Method::POST, "/v1/access/audit/sinks") => "add_sink".into(),
        (&Method::DELETE, "/v1/access/audit/sinks/{id}") => "remove_sink".into(),
        (&Method::POST, "/v1/access/audit/sinks/{id}/skip") => "skip_sink_batch".into(),
        (&Method::POST, "/v1/access/clients") => "create_client".into(),
        (&Method::DELETE, "/v1/access/clients/{id}") => "revoke_client".into(),
        (&Method::POST, "/v1/access/clients/{id}/rotate") => "rotate_client".into(),
        // …/rotate, …/approve, …/deny, …/tighten, …/retry.
        _ => last.trim_matches(|c| c == '{' || c == '}').to_string(),
    }
}

/// Every change made from a session or with the operator's token, in the audit log (source
/// `access`): who made, changed, rotated, revoked or approved a token, connected a client, or set
/// the policy, from where. A grant's own requests are the gate's rows already, and reads aren't
/// changes. The row's `grant_id` is the token the change is about (so a token's log tells its
/// story), `resource` what else it names, `args.by` who.
async fn audit_changes(State(a): S, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let method = req.method().clone();
    let route = req.extensions().get::<axum::extract::MatchedPath>().map(|m| m.as_str().to_string()).unwrap_or_default();
    if method == axum::http::Method::GET || route == "/v1/access/check" || route == "/v1/access/simulate" {
        return next.run(req).await;
    }
    // A token's requests are the gate's rows, but for an org admin's stop, which names the org.
    let by_token = req.extensions().get::<roll_auth::Grant>().is_some();
    // The path's own ids, where the route names them: `{id}` (a token, an approval, a sink) and
    // `{approval}`. A device's code isn't kept: it's a short secret, and the grant is in the answer.
    let named: Vec<(String, String)> = route.split('/').zip(req.uri().path().split('/')).filter(|(p, _)| p.starts_with('{') && *p != "{code}").map(|(p, v)| (p.to_string(), v.to_string())).collect();
    let (by, ip) = (actor(req.extensions()), req.extensions().get::<roll_auth::ClientIp>().map(|c| c.0.to_string()));
    let res = next.run(req).await;
    let org = res.extensions().get::<crate::org_admins::OrgStop>().cloned();
    if !res.status().is_success() || (by_token && org.is_none()) {
        return res;
    }
    let by = org.as_ref().map_or(by, |o| o.by.clone());
    let id = named.iter().find(|(p, _)| p == "{id}").map(|(_, v)| v.clone());
    let about_token = route.starts_with("/v1/access/tokens/");
    let grant_id = res.extensions().get::<Changed>().map(|c| c.0.clone()).or_else(|| id.clone().filter(|_| about_token));
    let resource = if about_token { named.iter().find(|(p, _)| p == "{approval}").map(|(_, v)| v.clone()) } else { id };
    let status = res.status().as_u16();
    let factor = res.extensions().get::<ProvedFactor>().map(|f| f.0);
    let a2 = a.clone();
    tokio::spawn(async move {
        let name = match grant_id.clone() {
            Some(g) => blocking(a2.clone(), move |a| a.store.get(&g)).await.ok().map(|g| g.name),
            None => None,
        };
        let e = crate::store::AuditEvent {
            id: crate::new_id("aud"),
            at: code_sql::now_ms(),
            grant_id,
            grant_name: name,
            source: "access".into(),
            tool: None,
            method: method.to_string(),
            decision: change_name(&method, &route),
            route,
            product: Some("access".into()),
            action: Some("admin".into()),
            resource,
            approval: None,
            status,
            user: Some(by.clone()).filter(|b| b.starts_with("usr_")),
            connection: None,
            rule: None,
            outcome: None,
            args: Some(match (factor, &org) {
                (Some(f), _) => json!({ "by": by, "fresh_factor": f.as_str() }),
                (None, Some(o)) => json!({ "by": by, "org": o.org }),
                (None, None) => json!({ "by": by }),
            }),
            ip,
            duration_ms: 0,
            client: None,
        };
        if let Some(e) = a2.store.queue_audit(e) {
            let _ = blocking(a2, move |a| {
                a.store.audit(&e);
                Ok(())
            })
            .await;
        }
    });
    res
}

pub(crate) async fn blocking<T: Send + 'static>(a: Arc<Access>, f: impl FnOnce(&Access) -> crate::Result<T> + Send + 'static) -> crate::Result<T> {
    tokio::task::spawn_blocking(move || f(&a)).await.map_err(|e| Error::Internal(e.to_string()))?
}

/// Who's calling: the operator (or an admin), a grant, or a signed-in user who isn't an admin
/// (docs/permissions.md, "Users' own tokens": they manage only their own).
pub(crate) enum Who {
    Operator,
    Grant(roll_auth::Grant),
    User(roll_auth::SignedIn),
}

impl Who {
    /// Whose tokens this caller sees and manages: a user's own (theirs, or their token's), or
    /// every token (`None`).
    pub(crate) fn mine(&self) -> Option<&str> {
        match self {
            Who::Operator => None,
            Who::Grant(g) => g.user.as_deref(),
            Who::User(u) => Some(&u.user),
        }
    }
}

pub(crate) fn who(access: &Access, ext: &Extensions) -> crate::Result<Who> {
    if let Some(g) = roll_auth::Grant::on(ext) {
        return Ok(Who::Grant(g.clone()));
    }
    if roll_auth::Operator::on(ext) {
        return Ok(Who::Operator);
    }
    if let Some(u) = ext.get::<roll_auth::SignedIn>().filter(|u| !u.admin) {
        return Ok(Who::User(u.clone()));
    }
    if !access.config.locked {
        return Ok(Who::Operator);
    }
    Err(Error::Unauthorized("this API needs a token".into()))
}

/// A token `who` may see: every one for the operator, else only the user's own.
fn visible(who: &Who, g: &crate::store::Grant) -> bool {
    who.mine().is_none_or(|u| g.user.as_deref() == Some(u))
}

/// A token `who` may look at: one they may see ([`visible`]), or one they sponsor (docs/permissions.md,
/// "Sponsors"): they answer for it, so they see it, its checkup findings and its review.
/// Changing it stays [`visible`]'s.
fn sees(who: &Who, g: &crate::store::Grant) -> bool {
    visible(who, g) || who.mine().is_some_and(|u| g.sponsor.as_deref() == Some(u))
}

/// The token `id`, when `who` may see it (else 404, as if it weren't there).
async fn visible_grant(a: &Arc<Access>, who: &Who, id: &str) -> crate::Result<crate::store::Grant> {
    let id2 = id.to_string();
    let g = blocking(a.clone(), move |a| a.store.get(&id2)).await?;
    if visible(who, &g) { Ok(g) } else { Err(Error::NotFound(format!("no token {id}"))) }
}

/// The grant `id` and the org `who` stops it as, when they don't see it otherwise: one they own
/// or admin that it stays inside (docs/permissions.md, "Org admins"). The operator sees it anyway.
pub(crate) async fn org_stopper(a: &Arc<Access>, who: &Who, id: &str) -> crate::Result<Option<(crate::store::Grant, crate::org_admins::OrgStop)>> {
    let user = match who {
        Who::User(u) => u.user.clone(),
        Who::Grant(g) => match &g.user {
            Some(u) => u.to_string(),
            None => return Ok(None),
        },
        Who::Operator => return Ok(None),
    };
    let id2 = id.to_string();
    let g = match blocking(a.clone(), move |a| a.store.get(&id2)).await {
        Ok(g) => g,
        Err(Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(a.stops_as(&user, &g).await?.map(|org| (g, crate::org_admins::OrgStop { org, by: user })))
}

/// Who acted, for the record: the signed-in admin (`usr_…`, docs/accounts.md), else the operator's
/// token ("operator").
pub(crate) fn actor(ext: &Extensions) -> String {
    ext.get::<roll_auth::SignedIn>().map_or_else(|| "operator".to_string(), |u| u.user.clone())
}

pub(crate) fn operator_only(access: &Access, ext: &Extensions, what: &str) -> crate::Result<()> {
    match who(access, ext)? {
        Who::Operator => Ok(()),
        Who::Grant(_) | Who::User(_) => Err(Error::Forbidden(format!("only the operator can {what}"))),
    }
}

/// [`operator_only`] for a change to who gets in, what decides about tokens or where the record
/// goes: an admin's session makes it only while it proved who it is lately ([`lately`]).
pub(crate) fn operator_lately(access: &Access, ext: &Extensions, what: &str) -> crate::Result<()> {
    operator_only(access, ext, what)?;
    lately(ext, what)
}

/// Sudo mode (docs/accounts.md) for a session: 403 `reauth_required` unless it proved who it is in
/// the last two hours (`SignedIn::fresh_until`, read by the gate together with the session). The
/// operator's token has no session and passes.
pub(crate) fn lately(ext: &Extensions, what: &str) -> crate::Result<()> {
    match ext.get::<roll_auth::SignedIn>() {
        Some(u) if !u.fresh_at(code_sql::now_ms()) => {
            Err(Error::ReauthRequired(format!("confirm it's you first (on your account page, or GET /v1/accounts/me/reauth): to {what}, sign in or confirm it's you in the last two hours")))
        }
        _ => Ok(()),
    }
}

async fn me(State(a): S, ext: Extensions) -> crate::Result<Json<Value>> {
    Ok(Json(match who(&a, &ext)? {
        // A signed-in admin acts as the operator, and is still who they are (what they approved).
        Who::Operator => match ext.get::<roll_auth::SignedIn>() {
            Some(u) => json!({ "kind": "operator", "user": { "id": u.user, "handle": u.handle }, "locked": a.config.locked }),
            None => json!({ "kind": "operator", "locked": a.config.locked }),
        },
        Who::Grant(g) => {
            let id = g.id.to_string();
            let grant = blocking(a.clone(), move |a| a.store.get(&id)).await?;
            let mut out = json!({ "kind": if g.kind == GrantKind::Oauth { "oauth" } else { "token" }, "grant": grant, "locked": a.config.locked });
            // A person's own token reaches what they do, as the gate decides it: say so.
            if let (Some(user), Some(people)) = (g.user.as_deref(), a.people.get())
                && let Ok(Some(p)) = people.person(user).await
                && !p.admin
            {
                out["as_user"] = json!(p.handle);
                out["reach"] = json!(USER_REACH);
            }
            out
        }
        // What a user's tokens can reach: what their session can (docs/accounts.md).
        // `approve_people`: what in their tokens waits for an admin (the builder and consent say so first).
        Who::User(u) => json!({ "kind": "user", "user": { "id": u.user, "handle": u.handle }, "reach": USER_REACH, "approve_people": a.policy_now()?.approve_people, "locked": a.config.locked }),
    }))
}

/// Products, actions, presets and every classified route: what the builder offers.
async fn catalog_view(State(a): S) -> Json<Value> {
    let rows: Vec<_> = catalog::rows().iter().map(catalog::view).collect();
    Json(json!({
        // What this node runs: a rule on a product that's off grants nothing here. Rules may still
        // name any of `PRODUCTS` (another node, a product turned on later).
        "products": PRODUCTS.iter().filter(|p| a.config.products.is_empty() || matches!(**p, "workspace" | "access" | "mcp") || a.config.products.iter().any(|o| o == **p)).collect::<Vec<_>>(),
        "actions": Action::ALL,
        "presets": presets(),
        "routes": rows,
        "operator_only": catalog::OPERATOR_ONLY.iter().map(|(r, why)| json!({ "route": r, "why": why })).collect::<Vec<_>>(),
        "api_url": a.config.api_url,
        // Products whose own policy caps the grants that reach them (roll secrets'
        // `max_token_days`): a connection with such a rule ends within it.
        "lifetime_caps": a.lifetime_caps().into_iter().map(|(product, days, why)| json!({ "product": product, "days": days, "why": why })).collect::<Vec<_>>(),
    }))
}

/// The builder's starting points (docs/permissions.md, "Presets"). `project` in a rule's
/// resources means "the project the user picks" (every resource when none is picked).
pub fn presets() -> Value {
    let all = |actions: Value| json!({ "product": "*", "resources": "*", "actions": actions });
    json!([
        { "id": "read-only", "name": "Read only", "description": "See everything; change nothing.", "rules": [all(json!({ "read": "allow" }))] },
        {
            "id": "agent", "name": "Agent, asks before destructive",
            "description": "Read and write everywhere. Deleting, revealing credentials and shipping to production wait for your approval.",
            "rules": [all(json!({ "read": "allow", "write": "allow", "delete": "ask", "reveal": "ask", "deploy": "ask" }))],
        },
        {
            "id": "project", "name": "This project only",
            "description": "Read and write one workspace project's resources; destructive actions ask.",
            "rules": [{ "product": "*", "resources": "project", "actions": { "read": "allow", "write": "allow", "delete": "ask", "reveal": "ask", "deploy": "ask" } }],
        },
        {
            "id": "development", "name": "Dev environment only",
            "description": "Everything in development environments; revealing secrets asks. Production is out of reach.",
            "rules": [{ "product": "*", "resources": "project", "environments": ["development"], "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "ask" } }],
        },
        // `roll login`'s (its `--scope` default): a developer's role (docs/members.md, D3) on their
        // own machine. It reveals without asking, so it's roll's CLI's only (`cli_only`; the
        // consent refuses its rules for any other client, `oauth::consented`; #354).
        {
            "id": "developer", "name": "Developer's CLI", "cli_only": true,
            "description": "What roll run needs: read everything; write and reveal in environments that aren't protected (never production). Protected environments, deleting and deploying ask.",
            "rules": [
                { "product": "*", "resources": "project", "actions": { "read": "allow", "write": "ask", "delete": "ask", "reveal": "ask", "deploy": "ask" } },
                { "product": "*", "resources": "project", "unprotected": true, "actions": { "read": "allow", "write": "allow", "delete": "ask", "reveal": "allow" } },
            ],
        },
        {
            "id": "previews", "name": "Previews only",
            "description": "Preview environments only: create, change and tear them down. Nothing they were branched from.",
            "rules": [{ "product": "*", "resources": "*", "environments": ["preview"], "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "ask" } }],
        },
        { "id": "full", "name": "Full access", "description": "Everything the operator can do, until it expires.", "rules": [all(json!({ "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow", "deploy": "allow", "admin": "allow" }))] },
    ])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    method: String,
    /// The path with its query, as a request would send it (`/v1/projects/prj_x?days=7`).
    path: String,
    #[serde(default)]
    body: Option<Value>,
    /// Request headers that decide it, as the gate reads them (apps' `x-roll-override`).
    #[serde(default)]
    headers: std::collections::BTreeMap<String, String>,
    /// Whose decision (the operator only; a grant checks itself).
    #[serde(default)]
    token: Option<String>,
    /// Rules nobody holds yet, decided as a token made with them would be: the operator's, a
    /// person's (held within their session, as their token is), or a grant's that covers them.
    /// Never stored.
    #[serde(default)]
    rules: Option<Scope>,
    /// With `rules`: what they don't allow asks instead of being refused, as the token would.
    #[serde(default)]
    ask_otherwise: bool,
    /// Decided as a call through roll's MCP server: the policy's guardrails for agents only
    /// (`never` entries with `agents_only`) hold it too. A check made through MCP is one.
    #[serde(default)]
    agent: bool,
    /// Decided at this time (RFC 3339) instead of now: the rules' time windows (docs/permissions.md,
    /// "Time windows"). What the token holds (its expiry, rules allowed for a while) is as now.
    #[serde(default)]
    at: Option<String>,
}

/// What the evaluator would decide for a request, without running it: the builder's "test this
/// token", and an agent asking before it tries. Same catalogue and resolvers as a real request;
/// a nested or catch-all route is matched by its path, as the gate matches it.
async fn check(State(a): S, ext: Extensions, Json(c): Json<Check>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    if c.rules.is_none() && c.ask_otherwise {
        return Err(Error::BadRequest("ask_otherwise goes with rules: a token's own is the token's".into()));
    }
    let now = code_sql::now_ms();
    let at = crate::parse_at(c.at.as_deref(), now)?;
    let policy = a.policy_now()?;
    let with = crate::decide::With { policy: &policy, quotas: true, unusual: true, rules_of: None };
    use crate::decide::Subject;
    let subject = match (&who, &c.token, c.rules.clone()) {
        (_, Some(_), Some(_)) => return Err(Error::BadRequest("token or rules, not both: rules are checked as a token nobody made yet".into())),
        (_, None, Some(rules)) => {
            let user = match &who {
                Who::Operator => None,
                // A person's token is theirs: decided within their session.
                Who::User(u) => Some(u.user.clone()),
                // What a grant could make: rules within its own, asking for the rest only if it
                // does (`check_within`'s rules), so a check answers nothing its own doesn't.
                Who::Grant(g) => {
                    crate::store::check_rules(&rules)?;
                    let id = g.id.to_string();
                    let maker = blocking(a.clone(), move |a| a.store.get(&id)).await?;
                    if !maker.rules.covers(&rules) {
                        return Err(Error::Forbidden("a token can only check rules it covers: every rule must be within one of its own".into()));
                    }
                    if c.ask_otherwise && !maker.ask_otherwise {
                        return Err(Error::Forbidden("only a token that asks for anything else can check rules that do".into()));
                    }
                    g.user.as_deref().map(str::to_string)
                }
            };
            Subject::Rules { rules, ask_otherwise: c.ask_otherwise, user }
        }
        (Who::Grant(g), None, None) => {
            // Decided by the rules the gate decided this request by; named by the stored grant
            // they're made of (narrowed to reading, when its secret is read-only).
            let id = g.id.to_string();
            let stored = blocking(a.clone(), move |a| a.store.get(&id)).await.ok();
            let named = stored.and_then(|mut s| {
                let (eff, temps) = s.effective(now, |r| policy.asks_again(r));
                if eff == *g.scope {
                    return Some((s, temps));
                }
                s.read_only();
                let (eff, temps) = s.effective(now, |r| policy.asks_again(r));
                (eff == *g.scope).then_some((s, temps))
            });
            let user = g.user.as_deref().map(str::to_string);
            let held = crate::decide::Held { scope: g.scope.as_ref().clone(), ask_otherwise: g.ask_otherwise, user: user.clone(), named, person: false, admin: false, session: None };
            // Whose person: as a token of theirs is decided (an admin's is the operator's, narrowed).
            let held = match a.person_of(held).await? {
                Ok(h) => h,
                Err(d) => return Ok(Json(d.json())),
            };
            return check_held(&a, &ext, &c, &held, at, &with).await;
        }
        (Who::Grant(_), Some(_), None) => return Err(Error::Forbidden("a token checks only itself".into())),
        (Who::Operator | Who::User(_), Some(id), None) => {
            let g = visible_grant(&a, &who, id).await?;
            Subject::Grant(g.id)
        }
        (Who::Operator, None, None) => Subject::Operator { admin: ext.get::<roll_auth::SignedIn>().is_some_and(|u| u.admin) },
        (Who::User(_), None, None) => return Err(Error::BadRequest("name the token to check (token), or the rules one would have (rules)".into())),
    };
    let held = match a.held(subject, now, &with).await? {
        Ok(h) => h,
        Err(d) => return Ok(Json(d.json())),
    };
    check_held(&a, &ext, &c, &held, at, &with).await
}

/// [`check`]'s request, decided for `held` ([`Access::decide_held`]).
async fn check_held(a: &Arc<Access>, ext: &Extensions, c: &Check, held: &crate::decide::Held, at: i64, with: &crate::decide::With<'_>) -> crate::Result<Json<Value>> {
    let mut headers = axum::http::HeaderMap::new();
    for (k, v) in &c.headers {
        if let (Ok(k), Ok(v)) = (axum::http::HeaderName::try_from(k.as_str()), axum::http::HeaderValue::from_str(v)) {
            headers.insert(k, v);
        }
    }
    // Decided as a call through roll's MCP server when it's one, or says it is.
    let agent = c.agent || ext.get::<crate::evaluate::McpCall>().is_some();
    let req = crate::decide::GateRequest { method: &c.method, path: &c.path, headers: &headers, body: c.body.as_ref(), raw: None, agent };
    Ok(Json(a.decide_held(held, req, at, with).await?.json()))
}

/// `GET /v1/access/tokens`: a page of grants, newest first (docs/permissions.md, "Listing tokens").
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFilter {
    /// Only the tokens made for one product (and with `resource`, one of its resources).
    product: Option<String>,
    resource: Option<String>,
    /// `workload`: the workload tokens instead.
    kind: Option<String>,
    /// Rows in the page (500 when absent, at most [`crate::store::LIST_LIMIT_MAX`]).
    limit: Option<usize>,
    /// The previous page's `next`.
    after: Option<String>,
    /// A substring of the name, id or hint.
    q: Option<String>,
    /// Only this person's (`usr_…`): People's "Tokens and connections".
    user: Option<String>,
    /// `live`, `suspended`, `revoked` or `expired`, or several joined by commas.
    status: Option<String>,
    /// Exactly this hint (`rlt_…a1b2`): a pasted token's, never the token.
    hint: Option<String>,
    /// Only the tokens inside this org (its id or name): every rule names the org or its projects.
    /// Its owners and admins see these whoever made them (docs/permissions.md, "Org admins").
    org: Option<String>,
}

impl ListFilter {
    fn query(&self, viewer: Option<String>) -> crate::Result<crate::store::ListQuery> {
        use crate::store::{Cursor, LIST_LIMIT, LIST_LIMIT_MAX, Status};
        if self.resource.is_some() && self.product.is_none() {
            return Err(Error::BadRequest("resource needs product".into()));
        }
        let workloads = match self.kind.as_deref() {
            None => false,
            Some("workload") => true,
            Some(k) => return Err(Error::BadRequest(format!("kind {k:?}: only workload"))),
        };
        let limit = self.limit.unwrap_or(LIST_LIMIT);
        if !(1..=LIST_LIMIT_MAX).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1 to {LIST_LIMIT_MAX}")));
        }
        let after = match self.after.as_deref() {
            None => None,
            Some(a) => Some(Cursor::decode(a).ok_or_else(|| Error::BadRequest("after: not a cursor this list gave".into()))?),
        };
        let statuses = match self.status.as_deref() {
            None => Vec::new(),
            Some(s) => s
                .split(',')
                .map(|w| Status::parse(w.trim()).ok_or_else(|| Error::BadRequest(format!("status {w:?}: live, suspended, revoked or expired"))))
                .collect::<crate::Result<Vec<_>>>()?,
        };
        // A pasted secret is never sent here: the caller turns it into its hint first.
        // A cut-off paste, or one whose checksum fails, is still most of a secret: refuse any run of 12
        // or more key characters after a prefix (a hint is `rlt_…a1b2`, so never matches).
        if [&self.hint, &self.q].into_iter().flatten().any(|t| !crate::find_secrets(t).is_empty() || secret_fragment(t)) {
            return Err(Error::BadRequest("send a token's hint (rlt_…a1b2), never the token".into()));
        }
        Ok(crate::store::ListQuery {
            workloads,
            viewer,
            user: self.user.clone(),
            q: self.q.clone(),
            hint: self.hint.clone(),
            statuses,
            product: self.product.clone(),
            resource: self.resource.clone(),
            names: Vec::new(),
            after,
            limit,
        })
    }
}

/// Whether a rule of `g`'s is about `product` (by name, not `*`) and, with `resource`, names it
/// (`{id}` or `{project}`): the tokens a product's page lists as its own (roll secrets' project
/// tokens), not every token that happens to reach it.
fn made_for(g: &crate::store::Grant, product: &str, resource: Option<&str>) -> bool {
    use roll_auth::scope::{Resources, Selector};
    g.rules.0.iter().any(|r| {
        r.product == product
            && match (resource, &r.resources) {
                (None, _) => true,
                (Some(_), Resources::All) => false,
                (Some(want), Resources::Some(sel)) => sel.iter().any(|s| match s {
                    Selector::Project { project } => project == want,
                    Selector::Id { id, .. } => id == want,
                }),
            }
    })
}

/// A page of the grants `who` sees, each with its last 24 hours' requests (`activity`: allowed,
/// denied, asked): `{tokens, next}`. A user sees their own and those they sponsor.
///
/// With `org`, the tokens inside it, whoever's (docs/permissions.md, "Org admins"): its owners'
/// and admins' view, and the operator's; anyone else gets 404, as for an org they aren't in.
async fn list(State(a): S, ext: Extensions, Query(f): Query<ListFilter>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let reach = match &f.org {
        None => None,
        Some(_) if f.kind.is_some() => return Err(Error::BadRequest("org lists tokens and connections, not workload logins".into())),
        Some(org) => {
            let runner = match &who {
                Who::Operator => None,
                Who::Grant(g) => g.user.as_deref().map(str::to_string),
                Who::User(u) => Some(u.user.clone()),
            };
            Some(a.org_reach(runner, org).await?.1)
        }
    };
    let mut q = f.query(if reach.is_some() { None } else { who.mine().map(str::to_string) })?;
    q.names = reach.clone().unwrap_or_default();
    let now = code_sql::now_ms();
    let (grants, more, activity) = blocking(a, move |a| {
        let (grants, more) = a.store.grants_page(&q, now)?;
        let ids: Vec<String> = grants.iter().map(|g| g.id.clone()).collect();
        Ok((grants, more, a.store.activity(&ids, now)?))
    })
    .await?;
    let next = more.then(|| grants.last().map(|g| crate::store::Cursor::of(g).encode())).flatten();
    let out: Vec<Value> = grants
        .into_iter()
        .filter(|g| match &reach {
            Some(r) => crate::org_admins::inside(g, r),
            None => sees(&who, g),
        })
        // `grant_names` narrowed it; a rule's own resources decide (an approval's rule doesn't).
        .filter(|g| f.product.as_deref().is_none_or(|p| made_for(g, p, f.resource.as_deref())))
        .map(|g| {
            let (allowed, denied, asked) = activity.get(&g.id).copied().unwrap_or_default();
            let mut v = json!(g);
            v["activity"] = json!({ "allowed": allowed, "denied": denied, "asked": asked });
            v
        })
        .collect();
    Ok(Json(json!({ "tokens": out, "next": next })))
}

async fn get_one(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let id2 = id.clone();
    let g = blocking(a.clone(), move |a| a.store.get(&id2)).await?;
    if !sees(&who, &g) {
        return Err(Error::NotFound(format!("no token {id}")));
    }
    let mut v = json!(g);
    // Today's use of each daily quota (docs/permissions.md, "Quotas").
    if let Some(q) = blocking(a, move |a| a.store.quota_use(&g, code_sql::now_ms())).await? {
        v["quota_use"] = q;
    }
    Ok(Json(v))
}

/// The access checkup: the live tokens that need attention, each with its findings and fixes, and
/// when the stored ones were worked out (`computed_at`).
async fn checkup(State(a): S, ext: Extensions) -> crate::Result<Json<Value>> {
    // A person's checkup is of their own tokens.
    let who = who(&a, &ext)?;
    // Whoever sees every token also sees the reseal after a deployment-key rotation (`reseal.rs`):
    // whether what roll-access keeps sealed still needs the previous key. `null` without a key.
    // And the policy's entries that don't do what they say.
    let whole = who.mine().is_none();
    let policy = a.policy_now()?;
    let (found, reseal) = blocking(a.clone(), move |a| {
        let reseal = if whole {
            a.resealed()?.map(|r| {
                let mut v = r.json();
                // Several regions: the read regions whose spools hold "all" back, and why.
                if let Ok(pending) = a.spool_pending()
                    && !pending.is_empty()
                {
                    v["spool"] = json!(pending);
                }
                v
            })
        } else {
            None
        };
        Ok((checkup_rows(a, &who)?, reseal))
    })
    .await?;
    // No scan has run yet (the first answer after an upgrade): one node works the stored findings
    // out in the background (claimed for ten minutes), and until then the answer is the live ones.
    if !found.scanned {
        tokio::task::spawn_blocking(move || {
            let first = a.store.claim_alert("checkup_first", code_sql::now_ms(), 10 * 60_000).and_then(|claimed| if claimed { a.checkup_scan() } else { Ok(()) });
            if let Err(e) = first {
                tracing::warn!(error = %e, "working out the checkup's first findings");
            }
        });
    }
    let mut out = json!({ "computed_at": found.computed_at, "tokens": found.rows });
    if whole {
        out["reseal"] = json!(reseal);
        out["policy"] = json!(crate::never_match::policy(&policy));
    }
    Ok(Json(out))
}

/// The checkup as someone sees it ([`checkup_rows`]).
pub(crate) struct CheckupRows {
    /// The live tokens that need attention, each with its findings.
    pub rows: Vec<Value>,
    /// The oldest stored check of the tokens `who` sees (listed or not: a token left out was
    /// checked too); `None` when none of them has been checked yet.
    pub computed_at: Option<i64>,
    /// A scan has run (on any node).
    pub scanned: bool,
}

/// The checkup's rows as `who` sees them (the route's, and the hourly scan's as the operator).
/// Everything but `narrower` is read live from the grants and two counts; `narrower` (an audit
/// query per token) is the token's last stored check ([`Access::checkup_scan`]), when it's still
/// live with the rules it was checked with.
pub(crate) fn checkup_rows(a: &Access, who: &Who) -> crate::Result<CheckupRows> {
    let policy = a.policy_now()?;
    let now = code_sql::now_ms();
    let counts = a.store.network_counts()?;
    let machines: std::collections::HashMap<String, crate::store::ListedClient> = a.store.machine_clients()?.into_iter().map(|c| (c.grant_id.clone(), c)).collect();
    let (last_scan, stored) = a.store.checkup_findings()?;
    let all = a.store.list()?;
    // Past the policy's `max_tokens_per_person`: each such person's least recently used live
    // tokens, as many as they're over by (never a decoy: unused is what it's for).
    let mut over_count: std::collections::HashMap<String, (u32, i64)> = Default::default();
    if let Some(cap) = policy.max_tokens_per_person {
        for (user, n) in a.store.counted_per_person()?.into_iter().filter(|(_, n)| *n > i64::from(cap)) {
            let mut theirs: Vec<_> = all.iter().filter(|g| g.user.as_deref() == Some(user.as_str()) && g.live(now) && !g.decoy).collect();
            theirs.sort_by_key(|g| (g.last_used_at.unwrap_or(g.created_at), g.created_at, g.id.as_str()));
            let by = usize::try_from(n - i64::from(cap)).unwrap_or(0);
            over_count.extend(theirs.into_iter().take(by).map(|g| (g.id.clone(), (cap, n))));
        }
    }
    let mut computed_at: Option<i64> = None;
    let mut out = Vec::new();
    // A disabled or deleted person's tokens are dead already (the gate refuses them), so nothing
    // on them needs fixing. Only a sure "gone" skips one: a lookup that failed keeps it.
    let mut gone: std::collections::HashMap<String, bool> = Default::default();
    let people = a.people.get().cloned();
    for g in all.into_iter().filter(|g| g.live(now) && sees(who, g)) {
        if let (Some(user), Some(people)) = (&g.user, &people)
            && *gone.entry(user.clone()).or_insert_with(|| matches!(people.person_now(user), Ok(None)))
        {
            continue;
        }
        let check = stored.get(&g.id).filter(|c| c.stamp == crate::store::rules_stamp(&g.rules));
        if let Some(c) = check {
            computed_at = Some(computed_at.map_or(c.computed_at, |t| t.min(c.computed_at)));
        }
        let narrower = check.is_some_and(|c| c.narrower);
        let machine = machines.get(&g.id).map(|c| crate::checkup::Machine {
            secret: !c.signs_with_key && c.trusts.is_none(),
            last_sign_in: c.last_sign_in,
            // The rule a sign-in meets (client_credentials.rs), never a copy of it.
            refused: c.trusts.as_ref().and_then(|i| roll_oidc::check_identity(&i.issuer, &i.subject, &i.claims).err()),
        });
        // A sponsored grant past its review's due date (the policy's `reviews`).
        let review_due = policy.reviews.as_ref().is_some_and(|r| g.sponsor.is_some() && g.sponsorable() && now >= crate::store::review_due_at(&g, r.every_ms(), r.since.unwrap_or(0)));
        let over = crate::checkup::Over {
            rate: policy.max_rate_per_minute.filter(|cap| !g.decoy && g.rate_per_minute.is_none_or(|r| r > *cap)),
            count: over_count.get(&g.id).copied(),
        };
        let seen = crate::checkup::Seen { networks: counts.get(&g.id).copied().unwrap_or(0), narrower, machine, review_due, over };
        let mut findings = crate::checkup::findings(&g, &seen, now);
        // A person sees that their own waits elsewhere; deciding it isn't theirs.
        if matches!(who, Who::User(_)) {
            findings.retain(|f| f.kind != "pending");
        } else if g.user.is_some() && !g.pending && g.approved_at.is_none() && g.live(now) && policy.needs_approval(&g.rules, g.ask_otherwise) {
            // A person's token made before the policy asked: it works, unapproved, until an
            // admin decides it.
            findings.insert(0, crate::checkup::Finding { kind: "unapproved", why: "a person's token that reaches what the policy has an admin approve, made before the policy asked: approve it or deny it".into(), fix: "approve" });
        }
        if !findings.is_empty() {
            out.push(json!({
                "grant": { "id": g.id, "name": g.name, "kind": g.kind, "last_used_at": g.last_used_at, "expires_at": g.expires_at, "created_at": g.created_at, "sponsor": g.sponsor, "suspended": g.suspended },
                "findings": findings,
            }));
        }
    }
    Ok(CheckupRows { rows: out, computed_at, scanned: last_scan.is_some() })
}

/// The networks a token has been used from (its /24 or /48), with when first and last.
async fn networks(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    // A person sees only their own tokens'.
    let who = who(&a, &ext)?;
    visible_grant(&a, &who, &id).await?;
    let list = blocking(a, move |a| a.store.networks(&id)).await?;
    Ok(Json(json!(list.into_iter().map(|(network, first_at, last_at)| json!({ "network": network, "first_at": first_at, "last_at": last_at })).collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct TightenQuery {
    /// The days of activity it's narrowed to (1-90; default 30).
    days: Option<i64>,
}

/// Its rules narrowed to what its requests used ([`crate::tighten`]): a proposal, never wider,
/// with the rules it was made `from` (what applying it checks).
async fn tighten(State(a): S, ext: Extensions, Path(id): Path<String>, Query(q): Query<TightenQuery>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let (grant, days, since, used, rules) = proposal(&a, &who, id, q.days).await?;
    Ok(Json(json!({ "since": since, "days": days, "used": used, "rules": rules, "from": grant.rules, "narrower": rules != grant.rules })))
}

/// A person sees only their own tokens' activity.
async fn proposal(a: &Arc<Access>, who: &Who, id: String, days: Option<i64>) -> crate::Result<(crate::store::Grant, i64, i64, Vec<crate::tighten::Used>, roll_auth::scope::Scope)> {
    let days = days.unwrap_or(30).clamp(1, 90);
    let since = code_sql::now_ms() - days * 86_400_000;
    let grant = visible_grant(a, who, &id).await?;
    let used = blocking(a.clone(), move |a| a.store.used(&id, since)).await?;
    let rules = crate::tighten::tighten(&grant.rules, &used);
    // A proposal the rules' own checks would refuse (too many rules, too long) isn't one.
    let rules = if rules.problems().is_empty() { rules } else { grant.rules.clone() };
    Ok((grant, days, since, used, rules))
}

#[derive(Deserialize)]
struct ApplyTighten {
    days: Option<i64>,
    /// The rules the proposal was made from: applied only if they're still the token's.
    from: roll_auth::scope::Scope,
}

/// Apply the proposal, made again now, if the token's rules are still the ones it was shown from
/// (another change in between: 409). The operator's, like editing rules.
async fn apply_tighten(State(a): S, ext: Extensions, Path(id): Path<String>, Json(b): Json<ApplyTighten>) -> crate::Result<Json<Value>> {
    // The operator, or a person for their own token (narrowing never widens). A token never.
    let who = who(&a, &ext)?;
    if matches!(who, Who::Grant(_)) {
        return Err(Error::Forbidden("a token doesn't tighten tokens: the operator or its owner does".into()));
    }
    let (grant, _, _, _, rules) = proposal(&a, &who, id.clone(), b.days).await?;
    if rules == grant.rules {
        return Ok(Json(json!(grant)));
    }
    Ok(Json(json!(blocking(a, move |a| a.store.swap_rules(&id, &b.from, &rules)).await?)))
}

async fn create(State(a): S, ext: Extensions, body: axum::body::Bytes) -> crate::Result<Response> {
    let new: NewGrant = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let (grant, token) = a.create_for(&ext, new).await?;
    let id = grant.id.clone();
    let mut res = (StatusCode::CREATED, Json(json!({ "grant": grant, "token": token }))).into_response();
    res.extensions_mut().insert(Changed(id));
    Ok(res)
}

impl Access {
    /// Make a token for the request `ext` belongs to, as `POST /v1/access/tokens` does (it's this
    /// function): its owner is the caller, a grant makes only what it covers, then the token
    /// policy and the caps. For a product making one of its own tokens for its caller (roll
    /// secrets' project tokens), never for someone else, so `ext` must name one (the operator, a
    /// signed-in person or a grant): extensions without a caller are refused, even on an open
    /// daemon, where the route itself treats them as the operator. The secret is returned once.
    pub async fn create_grant(self: &Arc<Self>, ext: &Extensions, new: NewGrant) -> crate::Result<(crate::store::Grant, String)> {
        let named = roll_auth::Operator::on(ext) || ext.get::<roll_auth::SignedIn>().is_some() || ext.get::<roll_auth::Grant>().is_some();
        if !named {
            return Err(Error::Forbidden("create_grant needs the caller's request: these extensions name no one".into()));
        }
        // A product's own token for its caller names no rate: the policy's cap is set on it.
        let mut new = new;
        new.rate_per_minute = self.within_rate(new.rate_per_minute)?;
        self.create_for(ext, new).await
    }

    async fn create_for(self: &Arc<Self>, ext: &Extensions, mut new: NewGrant) -> crate::Result<(crate::store::Grant, String)> {
        crate::never_match::check(&new.rules, &Scope::default())?;
        // Sudo mode (docs/accounts.md): a token made from a person's session (theirs, or an
        // admin's acting as the operator) needs a recent proof, so a stolen cookie can't mint a
        // long-lived token. One a token makes is within that token; the operator's has no session.
        if let (Some(u), None) = (ext.get::<roll_auth::SignedIn>(), ext.get::<roll_auth::Grant>())
            && let Some(people) = self.people.get()
            && !people.fresh(&u.user, &u.session).await.map_err(Error::Internal)?
        {
            return Err(Error::ReauthRequired("confirm it's you first (on your account page, or GET /v1/accounts/me/reauth): making a token needs a sign-in in the last two hours".into()));
        }
        // A user's token is theirs, and so is one their token makes: it acts as them.
        let who = who(self, ext)?;
        // A person's own token past what the policy has an admin approve waits for one (one their
        // token makes is within that token, which was approved).
        // A decoy allows nothing, so nothing about it waits for an admin.
        let asker = match &who {
            Who::User(u) if !new.decoy && self.policy_now()?.needs_approval(&new.rules, new.ask_otherwise) => Some(u.handle.clone()),
            _ => None,
        };
        new.pending = asker.is_some();
        let (by, user) = match who {
            // An admin's token is theirs too: it acts as the operator while they're an admin, and
            // stops (or narrows to their own reach) when they aren't.
            Who::Operator => (actor(ext), ext.get::<roll_auth::SignedIn>().map(|u| u.user.clone())),
            Who::User(u) => (u.user.clone(), Some(u.user)),
            Who::Grant(g) => {
                check_within(self, &g, &Shape { rules: &new.rules, expires_at: new.expires_at, ip_allow: &new.ip_allow, rate: new.rate_per_minute, ask_otherwise: new.ask_otherwise }).await?;
                // One a grant of no person's makes answers to the same sponsor (docs/permissions.md,
                // "Sponsors"): nothing it makes runs with nobody answering for it.
                if g.user.is_none() {
                    let id = g.id.to_string();
                    new.sponsor = blocking(self.clone(), move |a| a.store.get(&id)).await?.sponsor;
                }
                (g.id.to_string(), g.user.as_deref().map(str::to_string))
            }
        };
        // Made by a person for no person (an admin's call with `roll_auth::SignedIn` but no owner):
        // they sponsor it. Today a person's call always owns what it makes, so this is the rule for
        // any path that doesn't.
        if user.is_none() && new.sponsor.is_none() {
            new.sponsor = ext.get::<roll_auth::SignedIn>().map(|u| u.user.clone());
        }
        // A decoy allows nothing, so it isn't asked for a rate: it gets the cap.
        if new.decoy {
            new.rate_per_minute = self.within_rate(new.rate_per_minute)?;
        }
        self.meets_policy(&new.rules, new.expires_at, new.rate_per_minute)?;
        let made = blocking(self.clone(), move |a| a.store.create(&new, GrantKind::Token, &by, None, user.as_deref())).await?;
        self.tell_added(&made.0, Added::Token, ext);
        if let Some(handle) = asker {
            self.tell_admins_waiting(&made.0, &handle);
        }
        Ok(made)
    }

    /// Admins hear that a person's token waits for one of them (GitHub mails organization owners):
    /// who asked, what it reaches, and where to decide. Never its secret.
    pub(crate) fn tell_admins_waiting(self: &Arc<Self>, g: &crate::store::Grant, handle: &str) {
        let (name, handle) = (crate::mail_name(&g.name), crate::mail_name(handle));
        let text = format!("{handle} made the token \"{name}\", which waits for an admin's approval. It may:\n{}\n\nApprove or deny it: {}/dashboard/access/tokens/{}\n", may(g), self.web_url(), g.id);
        self.tell_admins(&format!("pending:{}", g.id), format!("A roll token waits for your approval: \"{name}\" ({handle})"), text);
    }

    /// A person hears at once that a token, client or device was added to their account (GitHub
    /// mails "a new personal access token was added", "a third-party OAuth application has been
    /// added"): what, what it may do, the network it came from, and where to revoke it. A phished
    /// device code or a stolen session then reaches its victim. In roll's words only (`mail_name`).
    pub(crate) fn tell_added(self: &Arc<Self>, g: &crate::store::Grant, added: Added<'_>, ext: &Extensions) {
        let Some(user) = g.user.as_deref() else { return };
        let name = crate::mail_name(&g.name);
        let from = ext.get::<roll_auth::ClientIp>().and_then(|c| crate::store::network_of(&c.0.to_string())).map(|n| format!(" from {n}")).unwrap_or_default();
        let (subject, what) = match added {
            Added::Token => (format!("A token was added to your roll account: \"{name}\""), format!("The token \"{name}\" ({}) was made on your roll account{from}", g.id)),
            Added::Client(client) => {
                let client = crate::mail_name(client);
                (format!("{client} was connected to your roll account"), format!("{client} was connected to your roll account{from}, as \"{name}\" ({})", g.id))
            }
            Added::Machine => (
                format!("A machine client was added to your roll account: \"{name}\""),
                format!("The machine client \"{name}\" ({}) was made on your roll account{from}: automation that signs in with its key or secret acts as you", g.id),
            ),
            Added::Device { client, asked_from } => {
                let client = crate::mail_name(client);
                let asked = asked_from.map(|n| format!(", asked from {n}")).unwrap_or_default();
                let allowed = if from.is_empty() { String::new() } else { format!(" (the code was entered{from})") };
                ("A device was signed in to your roll account".to_string(), format!("A device was signed in to your roll account with a code: {client}{asked}{allowed}, as \"{name}\" ({})", g.id))
            }
        };
        let text = format!("{what}. It may:\n{}\n\nNot you? Revoke it: {}/dashboard/access/tokens/{}\n", may(g), self.web_url(), g.id);
        self.tell(Some(user), None, subject, text);
    }
}

/// What a token was added to a person's account as, for their mail.
pub(crate) enum Added<'a> {
    Token,
    /// An MCP client, by its name, through the consent screen.
    Client(&'a str),
    /// A device, by its client's name, with a code, and the network the device asked from (the
    /// request's network is the approver's own browser: a phished victim's).
    Device { client: &'a str, asked_from: Option<&'a str> },
    /// A machine client (automation's OAuth client credentials).
    Machine,
}

/// What a grant may do, a line a product, for mail: products and actions, never a resource (a
/// resource can be anyone's text).
fn may(g: &crate::store::Grant) -> String {
    let mut lines: Vec<String> = g.rules.0.iter().map(|r| format!("  {}: {}", r.product, r.actions.keys().map(|a| a.as_str()).collect::<Vec<_>>().join(", "))).collect();
    if g.ask_otherwise {
        lines.push("  and ask for anything else".into());
    }
    lines.join("\n")
}

/// What a grant would be: what a maker must cover.
struct Shape<'a> {
    rules: &'a Scope,
    expires_at: Option<i64>,
    ip_allow: &'a [String],
    rate: Option<u32>,
    ask_otherwise: bool,
}

impl<'a> Shape<'a> {
    fn of(g: &'a crate::store::Grant) -> Shape<'a> {
        Shape { rules: &g.rules, expires_at: g.expires_at, ip_allow: &g.ip_allow, rate: g.rate_per_minute, ask_otherwise: g.ask_otherwise }
    }
}

/// A grant may hand out only what it has: rules it covers, for no longer than it lives, from no
/// more addresses than it may be used from, at no more requests a minute than it may make.
async fn check_within(a: &Arc<Access>, g: &roll_auth::Grant, shape: &Shape<'_>) -> crate::Result<()> {
    let Shape { rules, expires_at, ip_allow, rate, ask_otherwise } = *shape;
    let id = g.id.to_string();
    let maker = blocking(a.clone(), move |a| a.store.get(&id)).await?;
    // A workload's token is a job's for minutes: what it makes would be a credential nobody set
    // up, so it makes and changes none.
    if maker.kind == "workload" {
        return Err(Error::Forbidden("a workload token can't make or change tokens".into()));
    }
    // Its own rules, not what it's allowed for a while: a while never becomes for good.
    if !maker.rules.covers(rules) {
        return Err(Error::Forbidden("a token can only make tokens it covers: every rule must be within one of its own".into()));
    }
    if let Some(end) = maker.expires_at
        && expires_at.is_none_or(|e| e > end)
    {
        return Err(Error::Forbidden("a token can't make one that outlives it: set expires_at on or before its own".into()));
    }
    if !maker.ip_allow.is_empty() {
        let mine = crate::store::parse_ip_allow(&maker.ip_allow)?;
        let theirs = crate::store::parse_ip_allow(ip_allow)?;
        let inside = !theirs.is_empty() && theirs.iter().all(|t| mine.iter().any(|m| m.contains(t)));
        if !inside {
            return Err(Error::Forbidden(format!("a token limited to {} can only make tokens limited within those addresses", maker.ip_allow.join(", "))));
        }
    }
    if ask_otherwise && !maker.ask_otherwise {
        return Err(Error::Forbidden("only a token that asks for anything else can make one that does".into()));
    }
    if let Some(mine) = maker.rate_per_minute
        && rate.is_none_or(|r| r > mine)
    {
        return Err(Error::Forbidden(format!("a token limited to {mine} requests a minute can only make tokens limited to that or less")));
    }
    Ok(())
}

/// The target as `g` may touch it: itself (not its addresses), or a token it covers entirely.
pub(crate) async fn may_touch(a: &Arc<Access>, g: &roll_auth::Grant, target: &crate::store::Grant) -> crate::Result<()> {
    if *g.id == *target.id {
        return Ok(());
    }
    check_within(a, g, &Shape::of(target)).await
}

async fn update(State(a): S, ext: Extensions, Path(id): Path<String>, body: axum::body::Bytes) -> crate::Result<Json<Value>> {
    let change: GrantChange = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let who = who(&a, &ext)?;
    let target = visible_grant(&a, &who, &id).await?;
    // What an admin is deciding doesn't change under them: a waiting token's reach is fixed until
    // they do (an approval would otherwise take rules they never saw).
    if target.pending && (change.rules.is_some() || change.ask_otherwise.is_some()) {
        return Err(Error::Conflict("it waits for an admin's approval: its rules can't change until they decide (revoke it and make another)".into()));
    }
    if let Some(rules) = &change.rules {
        crate::never_match::check(rules, &target.rules)?;
    }
    let person = matches!(who, Who::User(_));
    let who_handle = match &who {
        Who::User(u) => Some(u.handle.clone()),
        _ => None,
    };
    if let Who::Grant(g) = who {
        // What the token is now, and what it would become, must both be within the caller's; a
        // token never widens its own addresses.
        may_touch(&a, &g, &target).await?;
        if *g.id == *target.id && change.ip_allow.as_ref().is_some_and(|ip| *ip != target.ip_allow) {
            return Err(Error::Forbidden("a token can't change the addresses it may be used from".into()));
        }
        let rules = change.rules.clone().unwrap_or(target.rules.clone());
        let expires = change.expires_at.unwrap_or(target.expires_at);
        let ips = change.ip_allow.clone().unwrap_or(target.ip_allow.clone());
        let rate = change.rate_per_minute.unwrap_or(target.rate_per_minute);
        let ask_otherwise = change.ask_otherwise.unwrap_or(target.ask_otherwise);
        check_within(&a, &g, &Shape { rules: &rules, expires_at: expires, ip_allow: &ips, rate, ask_otherwise }).await?;
    }
    // A token whose rules, lifetime, addresses or rate change meets the policy as it is now.
    if change.rules.is_some() || change.expires_at.is_some() || change.ip_allow.is_some() || change.rate_per_minute.is_some() {
        a.meets_policy(change.rules.as_ref().unwrap_or(&target.rules), change.expires_at.unwrap_or(target.expires_at), change.rate_per_minute.unwrap_or(target.rate_per_minute))?;
    }
    // A change that gives it (new rules, a longer life, asking instead of refusing) where a
    // product asks for a recent sign-in takes one from a session.
    if change.rules.is_some() || change.expires_at.is_some() || change.ask_otherwise.is_some() {
        a.step_up_for(&ext, change.rules.as_ref().unwrap_or(&target.rules))?;
    }
    // A person widening their own token past what the policy has an admin approve: it waits again.
    let asker = match &who_handle {
        Some(h) => h.clone(),
        None => String::new(),
    };
    let again = person
        && (change.rules.is_some() || change.ask_otherwise.is_some())
        && a.policy_now()?.needs_approval(change.rules.as_ref().unwrap_or(&target.rules), change.ask_otherwise.unwrap_or(target.ask_otherwise));
    let mut change = change;
    if again {
        change.pending = Some(true);
    }
    let updated = blocking(a.clone(), move |a| a.store.update(&id, &change)).await?;
    if again {
        a.tell_admins_waiting(&updated, &asker);
    }
    Ok(Json(json!(updated)))
}

/// `POST /v1/access/tokens/{id}/approve`: an admin lets a person's pending token work (GitHub's
/// organization approval of fine-grained tokens). An admin's call, never a token's.
async fn approve_token(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    decide_token(a, &ext, id, true).await
}

/// `POST /v1/access/tokens/{id}/deny`: it's revoked, saying an admin denied it.
async fn deny_token(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    decide_token(a, &ext, id, false).await
}

async fn decide_token(a: Arc<Access>, ext: &Extensions, id: String, approve: bool) -> crate::Result<Json<Value>> {
    if !matches!(who(&a, ext)?, Who::Operator) {
        return Err(Error::Forbidden("only an admin approves people's tokens".into()));
    }
    // An approval gives the token its rules: an admin's session that does it is asked as one
    // that makes them (step-up), denying never.
    if approve {
        let id2 = id.clone();
        let waiting = blocking(a.clone(), move |a| a.store.get(&id2)).await?;
        a.step_up_for(ext, &waiting.rules)?;
    }
    let by = actor(ext);
    let (by2, id2) = (by.clone(), id.clone());
    let g = blocking(a.clone(), move |a| a.store.decide_pending(&id2, approve, &by2)).await?;
    // Its audit row (who decided, as GitHub's organizations log a token request approved or
    // denied) is `audit_changes`'s, as every change's is.
    if let Some(user) = g.user.as_deref() {
        let name = crate::mail_name(&g.name);
        let (subject, text) = if approve {
            (format!("Your roll token \"{name}\" was approved"), "An admin approved it: it works now.\n".to_string())
        } else {
            (format!("Your roll token \"{name}\" was denied"), "An admin denied it, so it's revoked. Make one that reaches less, or ask them.\n".to_string())
        };
        a.tell(Some(user), None, subject, text);
    }
    Ok(Json(json!(g)))
}

async fn revoke(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Response> {
    let who = who(&a, &ext)?;
    // One of the orgs they run, for a token inside it they don't otherwise see.
    let (target, org) = match visible_grant(&a, &who, &id).await {
        Ok(g) => (g, None),
        Err(Error::NotFound(m)) => match org_stopper(&a, &who, &id).await? {
            Some((g, o)) => (g, Some(o)),
            None => return Err(Error::NotFound(m)),
        },
        Err(e) => return Err(e),
    };
    if let (Who::Grant(g), None) = (&who, &org) {
        // A grant revokes itself, or tokens it covers.
        may_touch(&a, g, &target).await?;
    }
    let g = blocking(a.clone(), move |a| a.store.revoke(&id)).await?;
    a.ended_cards(&g);
    let mut res = Json(json!(g)).into_response();
    if let Some(o) = org {
        res.extensions_mut().insert(o);
    }
    Ok(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeMany {
    ids: Vec<String>,
    why: String,
}

/// An incident's cut-off (docs/permissions.md, "Revoking at once"): every listed token at once,
/// all or none. The operator's.
async fn revoke_many(State(a): S, ext: Extensions, axum::Json(b): axum::Json<RevokeMany>) -> crate::Result<Json<Value>> {
    operator_only(&a, &ext, "revoke tokens in bulk")?;
    let by = actor(&ext);
    let revoked = a.revoke_many(b.ids, &b.why, &by).await?;
    Ok(Json(json!({ "revoked": revoked })))
}

impl Access {
    /// Revoke every grant in `ids` at once (roll secrets' incident cut-off calls this in process,
    /// its reach choosing the ids): all or none, an audit row per grant with why and who.
    pub async fn revoke_many(self: &Arc<Self>, ids: Vec<String>, why: &str, by: &str) -> crate::Result<Vec<crate::store::Grant>> {
        let why = why.trim().to_string();
        if why.is_empty() {
            return Err(Error::BadRequest("say why (the incident): it's on every revoked token".into()));
        }
        let (w, a2) = (why.clone(), self.clone());
        let revoked = tokio::task::spawn_blocking(move || {
            let revoked = a2.store.revoke_many(&ids, &w)?;
            revoked.iter().for_each(|g| a2.ended_cards(g));
            Ok::<_, Error>(revoked)
        })
        .await
        .map_err(|e| Error::Internal(e.to_string()))??;
        for g in &revoked {
            self.audit_revoked(g, "/v1/access/tokens/revoke", by, &why);
        }
        Ok(revoked)
    }

    /// A grant revoked in bulk (an incident's cut-off, a person's), in the audit log: who and why.
    fn audit_revoked(&self, g: &crate::store::Grant, route: &str, by: &str, why: &str) {
        self.store.audit(&crate::store::AuditEvent {
            id: crate::new_id("aud"),
            at: code_sql::now_ms(),
            grant_id: Some(g.id.clone()),
            grant_name: Some(g.name.clone()),
            source: "access".into(),
            tool: None,
            method: "POST".into(),
            route: route.into(),
            product: Some("access".into()),
            action: Some("admin".into()),
            resource: Some(format!("revoked by {by}: {why}").chars().take(300).collect()),
            decision: "revoke".into(),
            approval: None,
            status: 200,
            args: None,
            ip: None,
            duration_ms: 0,
            client: None,
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokePerson {
    why: String,
    /// Their sessions end too (the default); `false` leaves them signed in.
    #[serde(default = "yes")]
    sessions: bool,
}

fn yes() -> bool {
    true
}

/// `POST /v1/access/people/{user}/revoke {why, sessions?}`: cut a person off at once
/// (docs/permissions.md, "Cutting a person off"), as Okta's `DELETE /users/{id}/sessions?oauthTokens=true`
/// does, without disabling them. The operator's (a roll admin is). One write revokes every live
/// token, connection and machine client they own and closes their pending approvals; then their
/// sessions end, and their own sign-ins to the gateway's upstreams. A second call ends nothing
/// more and still answers 200; one that failed part way is called again.
async fn revoke_person(State(a): S, ext: Extensions, Path(user): Path<String>, axum::Json(b): axum::Json<RevokePerson>) -> crate::Result<Json<Value>> {
    operator_only(&a, &ext, "cut a person off")?;
    let why = b.why.trim().to_string();
    if why.is_empty() {
        return Err(Error::BadRequest("say why: it's on every revoked token".into()));
    }
    if user.is_empty() || user.len() > 64 || !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(Error::BadRequest("user is a person's id (usr_…)".into()));
    }
    let by = actor(&ext);
    let (u, w) = (user.clone(), why.clone());
    let out = blocking(a.clone(), move |a| a.store.revoke_person(&u, &w)).await?;
    let route = format!("/v1/access/people/{user}/revoke");
    for g in &out.revoked {
        a.ended_cards(g);
        a.audit_revoked(g, &route, &by, &why);
    }
    let mut ended = json!({ "tokens": out.tokens, "connections": out.connections, "machine_clients": out.machine_clients, "approvals": out.approvals });
    let mut failed = Vec::new();
    for name in a.person_hook_names() {
        if name == "sessions" && !b.sessions {
            continue;
        }
        let Some(run) = a.person_hook(name, &user, &by) else { continue };
        match run.await {
            Ok(n) => ended[name] = json!(n),
            Err(e) => {
                tracing::warn!(user = %user, hook = name, error = %e, "cutting a person off");
                failed.push(name);
            }
        }
    }
    if !failed.is_empty() {
        let n = out.revoked.len();
        return Err(Error::Code(502, "incomplete", format!("{n} of their tokens and connections were revoked, but ending their {} failed: call again (nothing is revoked twice)", failed.join(" and ").replace('_', " "))));
    }
    Ok(Json(json!({ "user": user, "ended": ended, "revoked": out.revoked })))
}

/// Take back what an approval allowed a token for a while. The operator decides approvals, so
/// the operator takes them back.
async fn forget(State(a): S, ext: Extensions, Path((id, approval)): Path<(String, String)>) -> crate::Result<Json<Value>> {
    // Whoever may decide the approval takes it back: the operator, or a person for their own token.
    may_decide(&a, &ext, &approval).await?;
    // The approval is this token's, and the token is one the caller sees.
    let who = who(&a, &ext)?;
    visible_grant(&a, &who, &id).await?;
    let (a2, apr) = (a.clone(), approval.clone());
    if blocking(a2, move |a| a.store.approval(&apr)).await?.grant_id != id {
        return Err(Error::NotFound(format!("{approval} isn't this token's")));
    }
    Ok(Json(json!(blocking(a, move |a| a.store.forget(&id, &approval)).await?)))
}

/// A new secret, the same rules: shown once. A grant may rotate itself, or tokens it covers.
/// `POST /v1/access/tokens/{id}/rotate`, `{keep_old_for_s?}`: the old secret stops now, or works
/// that much longer (at most a week) while deployments move to the new one.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RotateBody {
    keep_old_for_s: Option<i64>,
}

async fn rotate(State(a): S, ext: Extensions, Path(id): Path<String>, body: axum::body::Bytes) -> crate::Result<Json<Value>> {
    let body: RotateBody = if body.iter().all(u8::is_ascii_whitespace) { RotateBody::default() } else { serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))? };
    if body.keep_old_for_s.is_some_and(|s| s < 0 || s * 1000 > crate::store::MAX_KEEP_OLD_MS) {
        return Err(Error::BadRequest("keep_old_for_s is 0 to 604800 (a week)".into()));
    }
    let who = who(&a, &ext)?;
    let target = visible_grant(&a, &who, &id).await?;
    if let Who::Grant(g) = who {
        may_touch(&a, &g, &target).await?;
    }
    // A new secret is a new token: it meets the policy (set an expiry first if it must expire),
    // and a session hands out one whose rules reveal only while it's fresh, as making one does.
    a.meets_policy(&target.rules, target.expires_at, target.rate_per_minute)?;
    a.step_up_for(&ext, &target.rules)?;
    let keep = body.keep_old_for_s.map(|s| s * 1000);
    let (grant, token) = blocking(a, move |a| a.store.rotate(&id, keep)).await?;
    Ok(Json(json!({ "grant": grant, "token": token })))
}

#[derive(Deserialize)]
struct ApprovalsQuery {
    state: Option<String>,
    /// One token's approvals (its page).
    grant: Option<String>,
    limit: Option<usize>,
}

/// The ids of the grants `user` owns.
async fn grants_of(a: &Arc<Access>, user: &str) -> crate::Result<std::collections::HashSet<String>> {
    let user = user.to_string();
    blocking(a.clone(), move |a| a.store.grant_ids_of(&user)).await
}

/// A person sees their own tokens' approvals only: filtered in the query, so the limit counts theirs.
async fn approvals(State(a): S, ext: Extensions, Query(q): Query<ApprovalsQuery>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let filtered = q.grant.is_some();
    let grants: Option<Vec<String>> = match (who.mine(), q.grant) {
        (None, g) => g.map(|g| vec![g]),
        (Some(user), g) => {
            let mut mine = grants_of(&a, user).await?;
            // Their own elevations' asks are filed under them (docs/members-v1-1.md).
            mine.insert(crate::store::session_of(user));
            Some(match g {
                Some(g) => mine.contains(&g).then_some(g).into_iter().collect(),
                None => mine.into_iter().collect(),
            })
        }
    };
    // A signed-in person (never a token of theirs) also sees what roll's policy names them to
    // approve, unless they asked for one token's.
    let me = match &who {
        Who::User(u) if !filtered => Some(u.user.clone()),
        _ => None,
    };
    let (state, limit) = (q.state.clone(), q.limit.unwrap_or(100));
    if let Some(s) = state.as_deref().filter(|s| !crate::store::APPROVAL_STATES.contains(s)) {
        return Err(Error::BadRequest(format!("state is one of {}, not {s}", crate::store::APPROVAL_STATES.join(", "))));
    }
    let list = blocking(a, move |a| {
        let mut list: Vec<_> = a.store.approvals(state.as_deref(), grants.as_deref(), limit)?.into_iter().map(|x| a.gated(x)).collect();
        // A person also sees what roll's policy names them to approve.
        if let Some(user) = me.filter(|_| state.as_deref().is_none_or(|s| s == "pending")) {
            for x in a.store.approvals(Some("pending"), None, 200)? {
                if a.names_approver(&x, &user)? && !list.iter().any(|l| l.id == x.id) {
                    list.push(a.gated(x));
                }
            }
            list.sort_by_key(|x| std::cmp::Reverse(x.created_at));
            list.truncate(limit);
        }
        Ok(list)
    })
    .await?;
    Ok(Json(json!(list)))
}

#[derive(Deserialize)]
struct DecidedQuery {
    after: Option<i64>,
    limit: Option<usize>,
    /// `1`: no decisions, only the newest place (a reader starting from now).
    latest: Option<u8>,
}

/// `GET /v1/access/approvals/decided?after=&limit=&latest=1`: approvals decided after a place, in
/// the order they were decided (MCP Events' `access.approval`): a connection's own, a person's
/// tokens', or (the operator) everyone's. `next` is the place for the following call.
async fn decided(State(a): S, ext: Extensions, Query(q): Query<DecidedQuery>) -> crate::Result<Json<Value>> {
    let grants: Option<Vec<String>> = match who(&a, &ext)? {
        Who::Operator => None,
        Who::Grant(g) => Some(vec![g.id.to_string()]),
        Who::User(u) => Some(grants_of(&a, &u.user).await?.into_iter().collect()),
    };
    match (q.latest, q.after) {
        (Some(1), None) => {
            let next = blocking(a, |a| a.store.latest_decided()).await?;
            return Ok(Json(json!({ "events": [], "next": next })));
        }
        (Some(1), Some(_)) => return Err(Error::BadRequest("latest=1 starts from now: leave out after".into())),
        (Some(_), _) => return Err(Error::BadRequest("latest is 1 or left out".into())),
        (None, _) => {}
    }
    let (after, limit) = (q.after.unwrap_or(0), q.limit.unwrap_or(100));
    let rows = blocking(a, move |a| a.store.decided_after(after, limit, grants.as_deref())).await?;
    let next = rows.last().map_or(after, |(seq, _)| *seq);
    // What a decision says, and nothing a request carried (its arguments stay on the approval).
    let events: Vec<Value> = rows
        .into_iter()
        .map(|(seq, x)| {
            json!({ "seq": seq, "at": x.decided_at, "id": x.id, "state": x.state, "grant_id": x.grant_id, "product": x.product, "action": x.action, "resource": x.resource, "tool": x.tool, "summary": x.summary, "decided_by": x.decided_by, "reason": x.reason })
        })
        .collect();
    Ok(Json(json!({ "events": events, "next": next })))
}

/// Who may decide an approval: the operator (or an admin), and a user for their own tokens'. A
/// token never decides one, not even its own.
async fn may_decide(a: &Arc<Access>, ext: &Extensions, id: &str) -> crate::Result<String> {
    match who(a, ext)? {
        Who::Operator => Ok(actor(ext)),
        Who::Grant(_) => Err(Error::Forbidden("a token never decides a request".into())),
        Who::User(u) => {
            let id2 = id.to_string();
            let found = blocking(a.clone(), move |a| a.store.approval(&id2)).await?;
            // Their own tokens', those roll's policy names them to approve, and their own
            // elevation (which someone else approves: decided, it says so).
            let own_elevation = found.grant_id == crate::store::session_of(&u.user);
            if own_elevation || grants_of(a, &u.user).await?.contains(&found.grant_id) || a.names_approver(&found, &u.user)? { Ok(u.user) } else { Err(Error::NotFound(format!("no approval {id}"))) }
        }
    }
}

#[derive(Deserialize)]
struct WaitQuery {
    /// Seconds to wait for a decision (at most 55).
    wait: Option<u64>,
}

async fn approval(State(a): S, ext: Extensions, Path(id): Path<String>, Query(q): Query<WaitQuery>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let (a2, id2) = (a.clone(), id.clone());
    let found = blocking(a2, move |a| a.store.approval(&id2)).await?;
    let hidden = match &who {
        Who::Operator => false,
        Who::Grant(g) => *g.id != *found.grant_id && g.scope.outcome(&Target::Product { product: "access".into() }, Action::Read) != Outcome::Allow,
        Who::User(_) => false,
    };
    let not_mine = match who.mine() {
        Some(user) => found.grant_id != crate::store::session_of(user) && !grants_of(&a, user).await?.contains(&found.grant_id) && !a.names_approver(&found, user)?,
        None => false,
    };
    if hidden || not_mine {
        return Err(Error::NotFound(format!("no approval {id}")));
    }
    let found = match q.wait.filter(|w| *w > 0) {
        Some(w) => crate::evaluate::wait(&a, &id, std::time::Duration::from_secs(w.min(55))).await?,
        None => found,
    };
    Ok(Json(json!(a.gated(found))))
}

#[derive(Deserialize, Default)]
struct Decision {
    reason: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Approve {
    /// Also allow the same action on the same resource from now on: `1h`, `8h`, `1d`, `7d`, `30d`
    /// or `always`.
    remember: Option<String>,
    /// A fresh second factor bound to this approval, when approving it takes one
    /// (docs/permissions.md, "A fresh second factor"): `{"passkey": {"id", "credential"}}` from
    /// `…/factor`'s challenge, or `{"totp": "123456"}`.
    proof: Option<roll_auth::FactorProof>,
}

/// Approve a request, once, or also for what's asked again (docs/permissions.md, "Remembered
/// approvals"): the same action on the same resource for a while, or for good.
async fn approve(State(a): S, ext: Extensions, Path(id): Path<String>, body: axum::body::Bytes) -> crate::Result<Response> {
    let by = may_decide(&a, &ext, &id).await?;
    // Never the parser's words: they could quote a code.
    let ap: Approve = if body.iter().all(u8::is_ascii_whitespace) {
        Approve::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| Error::BadRequest("invalid body: expected {\"remember\"?: \"1h\"|…, \"proof\"?: {\"passkey\": {\"id\", \"credential\"}} | {\"totp\": \"123456\"}}".into()))?
    };
    let remembered = remembered(&a, &id, ap.remember.as_deref()).await?;
    // Remembering it, an access request and an elevation widen the grant for a while: given only
    // as a token's rules are (step-up). Denying never asks.
    let widened = match &remembered {
        Some((_, rules, _)) => Some(roll_auth::scope::Scope(rules.clone())),
        None => {
            let id2 = id.clone();
            blocking(a.clone(), move |a| a.widens(&a.store.approval(&id2)?)).await?
        }
    };
    if let Some(rules) = &widened {
        a.step_up_for(&ext, rules)?;
    }
    let factor = proved_factor(&a, &ext, &id, ap.proof.as_ref()).await?;
    let decided = blocking(a.clone(), move |a| a.decide(&id, true, &by, None, factor)).await?;
    a.changed(&decided);
    // Checked again now it's decided: a gate added meanwhile, or a policy that can't be read now,
    // means it was approved once. A
    // remembered rule was set by this approval, the one with the proof; the requests it lets
    // through later ask nobody.
    if let Some((grant, rules, until)) = remembered.filter(|_| decided.state == "approved" && a.policy_stored().is_ok_and(|p| p.gates(&decided).is_empty())) {
        let apr = decided.id.clone();
        blocking(a.clone(), move |a| a.store.remember(&grant, &rules, until, &apr)).await?;
    }
    let mut res = Json(json!(decided)).into_response();
    if let Some(f) = factor {
        res.extensions_mut().insert(ProvedFactor(f));
    }
    Ok(res)
}

/// The person who proves a fresh factor for approval `id`: the one signed in (an admin too: being
/// the operator doesn't skip it). The operator's token never: it has no person to prove one.
fn factor_person(a: &Access, ext: &Extensions, id: &str) -> crate::Result<String> {
    match ext.get::<roll_auth::SignedIn>() {
        Some(u) if roll_auth::Grant::on(ext).is_none() => Ok(u.user.clone()),
        _ => Err(Error::Code(
            403,
            "fresh_factor_required",
            format!("the operator's token never approves this: it takes a fresh passkey or authenticator code from a person. Sign in and approve it at {}", a.approval_url(id)),
        )),
    }
}

/// The fresh factor the caller proved for approval `id`, checked and used up, when approving it
/// takes one (`None` when it doesn't).
async fn proved_factor(a: &Arc<Access>, ext: &Extensions, id: &str, proof: Option<&roll_auth::FactorProof>) -> crate::Result<Option<roll_auth::Factor>> {
    let id2 = id.to_string();
    let found = blocking(a.clone(), move |a| a.store.approval(&id2)).await?;
    if found.state != "pending" || !a.needs_fresh_factor(&found) {
        return Ok(None);
    }
    let user = factor_person(a, ext, id)?;
    let Some(proof) = proof else {
        return Err(Error::Code(403, "fresh_factor_required", format!("approving this takes a fresh passkey or authenticator code (POST /v1/access/approvals/{id}/factor starts one): approve it at {}", a.approval_url(id))));
    };
    let Some(people) = a.people.get() else {
        return Err(no_second_factor());
    };
    match people.check_fresh_factor(&user, &Access::fresh_binding(&found), proof).await.map_err(Error::Internal)? {
        Ok(f) => Ok(Some(f)),
        Err(why) => Err(Error::Code(403, "fresh_factor_refused", why)),
    }
}

fn no_second_factor() -> Error {
    Error::Code(403, "no_second_factor", "approving this takes a fresh passkey or authenticator code, and your account has neither: add one (your account's security page), then approve it".into())
}

/// Start a fresh second factor for approving `id` (docs/permissions.md, "A fresh second factor"):
/// `{"factor": "passkey", "passkey": {id, publicKey}}` with a challenge bound to this approval
/// (good for a few minutes, once), `{"factor": "totp"}` for someone with no passkey, or 403
/// `no_second_factor`.
async fn start_factor(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    may_decide(&a, &ext, &id).await?;
    let id2 = id.clone();
    let found = blocking(a.clone(), move |a| a.store.approval(&id2)).await?;
    if found.state != "pending" {
        return Err(Error::Conflict(format!("the approval is {}", found.state)));
    }
    if !a.needs_fresh_factor(&found) {
        return Err(Error::BadRequest("approving this takes no second factor: approve it".into()));
    }
    let user = factor_person(&a, &ext, &id)?;
    let Some(people) = a.people.get() else { return Err(no_second_factor()) };
    match people.fresh_factor(&user, &Access::fresh_binding(&found)).await.map_err(Error::Internal)? {
        roll_auth::FreshFactor::Passkey(o) => Ok(Json(json!({ "factor": "passkey", "passkey": o }))),
        roll_auth::FreshFactor::Totp => Ok(Json(json!({ "factor": "totp" }))),
        roll_auth::FreshFactor::None => Err(no_second_factor()),
    }
}

/// What approving `id` with `remember` would also allow: the grant, the rule (the request's action
/// on its one resource) and until when (`None`: for good). Checked before anything is decided.
async fn remembered(a: &Arc<Access>, id: &str, remember: Option<&str>) -> crate::Result<Option<(String, Vec<roll_auth::scope::Rule>, Option<i64>)>> {
    let hours = |h: i64| Some(Some(code_sql::now_ms() + h * 3_600_000));
    let until: Option<Option<i64>> = match remember {
        None | Some("once") => None,
        Some("1h") => hours(1),
        Some("8h") => hours(8),
        Some("1d") => hours(24),
        // A developer's own CLI on their machine (`roll run` in development) wants longer than a day.
        Some("7d") => hours(7 * 24),
        Some("30d") => hours(30 * 24),
        Some("always") => Some(None),
        Some(other) => return Err(Error::BadRequest(format!("remember is 1h, 8h, 1d, 7d, 30d or always, not {other}"))),
    };
    let Some(until) = until else { return Ok(None) };
    let id2 = id.to_string();
    let found = blocking(a.clone(), move |a| a.store.approval(&id2)).await?;
    if found.method == crate::store::ELEVATE {
        return Err(Error::BadRequest("an elevation lasts the time it asked for: approve it as it is".into()));
    }
    if found.method == crate::client_change::CLIENT_CHANGED {
        return Err(Error::BadRequest("a client's change is approved as it is: it holds again when the client changes again".into()));
    }
    if asked_for(&found).is_some() {
        return Err(Error::BadRequest("an access request is for the time it asked: approve it as it is".into()));
    }
    // The token's rules allow it already: the yes lets this destination through for the flow
    // guard's hour by itself (docs/mcp.md, "Flow guard"), and a rule would add nothing.
    if found.flow.is_some() {
        return Err(Error::BadRequest("the flow guard asked this (the token's rules allow it): approving it lets this destination through for an hour; approve it once".into()));
    }
    // Unusual for its token (crate::unusual), and allowed by its rules: the yes lets it through for
    // the rest of the day, and the run it approved joins the token's month.
    if found.unusual.is_some() {
        return Err(Error::BadRequest("roll asked this because it's unusual for the token (its rules allow it): approving it lets it through for the rest of the day; approve it once".into()));
    }
    // What needs several people is approved once each time: a rule for a while would let the next
    // ones through with fewer.
    if let Some(g) = a.policy_stored()?.gates(&found).first() {
        return Err(Error::BadRequest(format!("roll's policy asks {} people to approve this: approve it once", g.approvals)));
    }
    // About one resource, as a rule would name it: not something new, not several links at once.
    if !found.resource.as_deref().is_some_and(|r| !r.starts_with("new in ") && !r.contains(", ")) {
        return Err(Error::BadRequest("this request isn't about one resource: approve it once".into()));
    }
    // A route whose product filters per environment answers about no environment: a rule from it
    // would drop the environments the token is limited to.
    if catalog::find(&found.method, &found.route, &found.path).is_some_and(|f| f.row.filters_itself) {
        return Err(Error::BadRequest("this route spans every environment: approve it once".into()));
    }
    // A route whose product reads only the indices the grant reaches names no index of its own:
    // a rule from it would reach every index of the resource (search's ES|QL).
    if catalog::find(&found.method, &found.route, &found.path).is_some_and(|f| f.row.filters_index && !matches!(f.row.target, catalog::Tgt::List { .. })) {
        return Err(Error::BadRequest("this route reads whatever indices its request names: approve it once".into()));
    }
    // The indices it was about stay part of it (`cl_1/logs-a` is cluster `cl_1`, index `logs-a`);
    // a secrets request names one key, and a name that isn't one would remember as a pattern; a
    // search request that excluded indices would remember as a rule reaching them.
    if found.scope_index.as_deref().is_some_and(|ix| !roll_auth::scope::rememberable_part(&found.product, ix)) {
        let why = match found.product.as_str() {
            "secrets" => "this request names no single encryption key",
            "mcp" => "this request names no single tool, or a value of its resource argument a rule can't name exactly (it holds a comma, ends in *, or is long)",
            _ => "this request excludes indices, which a rule can't",
        };
        return Err(Error::BadRequest(format!("{why}: approve it once")));
    }
    // A call of a tool the operator gave argument constraints: a rule from it would name the
    // tool, so it would reach every argument, past every constraint set the token's rules keep
    // to (docs/mcp.md, "Argument constraints"). Approved once.
    if catalog::find(&found.method, &found.route, &found.path).is_some_and(|f| matches!(f.row.act, catalog::Act::Pinned(_)))
        && let Some((upstream, part)) = found.resource.as_deref().and_then(|r| r.split_once('/'))
    {
        let (upstream, tool) = (upstream.to_string(), part.split(roll_auth::scope::VALUE_SEPARATOR).next().unwrap_or(part).to_string());
        let constrained = blocking(a.clone(), move |a| a.pinned_tool(&upstream, &tool)).await?.is_some_and(|p| !p.curation.constraints.is_empty());
        if constrained {
            return Err(Error::BadRequest("the operator constrains this tool's arguments, and a rule remembered from one call would reach every argument: approve it once".into()));
        }
    }
    // A secret lent to another product's route (apps' DNS token, search's rotated password) at an
    // environment's root, naming no key: remembered, every later call would reveal every key
    // there, so it's approved once; one naming its key is remembered for that key (`keys`, 8 hours
    // at most at the root, below), and one in a folder of its own for that folder.
    if found.product == "secrets"
        && found.scope_key.is_none()
        && found.scope_path.as_deref().is_none_or(roll_auth::scope::is_root)
        && catalog::find(&found.method, &found.route, &found.path).is_some_and(|f| f.row.product != "secrets" && f.row.lends.is_some())
    {
        return Err(Error::BadRequest("this lends a whole environment's secrets: approve it once, or keep the token in a folder of its own".into()));
    }
    // A folder's rule reaches every folder under it, so one at a secrets environment's root (or with
    // no folder) is the whole environment, or more: remembered for 8 hours at most.
    if found.product == "secrets" && found.scope_path.as_deref().is_none_or(roll_auth::scope::is_root) && until.is_none_or(|u| u > code_sql::now_ms() + 8 * 3_600_000) {
        return Err(Error::BadRequest("this reaches every folder of the environment: remember it for an hour or 8 hours at most, or approve it once".into()));
    }
    let rule = rule_of(&found)?;
    // What the request named becomes a rule: it meets the rules' own checks (one line, sizes).
    if let Some(p) = roll_auth::scope::Scope(vec![rule.clone()]).problems().first() {
        return Err(Error::BadRequest(format!("this request can't be remembered ({p}): approve it once")));
    }
    let g = found.grant_id.clone();
    let grant = blocking(a.clone(), move |a| a.store.get(&g)).await?;
    // What the request needed besides (its other actions, a linked resource) is remembered with
    // it, so the next call doesn't ask about half of it.
    let mut rules = vec![rule];
    let lends = catalog::find(&found.method, &found.route, &found.path).is_some_and(|f| f.row.product != "secrets");
    for own in other_rules(a, &found, &grant)? {
        if let Some(why) = never_kept(&own, lends, until) {
            return Err(Error::BadRequest(why.into()));
        }
        if let Some(p) = roll_auth::scope::Scope(vec![own.clone()]).problems().first() {
            return Err(Error::BadRequest(format!("this request can't be remembered ({p}): approve it once")));
        }
        // What roll's policy asks several people for (or asks again) is approved once each time.
        if a.policy_stored()?.asks_again(&own) {
            return Err(Error::BadRequest(format!("roll's policy asks again for {} on {}: approve it once", own.actions.keys().map(|a| a.as_str()).collect::<Vec<_>>().join(", "), own.product)));
        }
        rules.push(own);
    }
    // A rule a product caps (roll secrets' `max_token_days`) is remembered for that long at most:
    // for good becomes until then.
    let all = roll_auth::scope::Scope(rules.clone());
    let until = match a.within_cap(&all, until) {
        capped @ Some(_) => capped,
        None => {
            // For good is a change to the token: it meets the policy as it is now, with the rules.
            let mut with = grant.rules.clone();
            with.0.extend(rules.iter().cloned());
            a.meets_policy(&with, grant.expires_at, grant.rate_per_minute)?;
            None
        }
    };
    Ok(Some((found.grant_id, rules, until)))
}

/// The rules for what an approval covers besides, as the gate recorded them when it asked (never
/// worked out again from the token as it is now): none for what the token allows already, its
/// temporary rules included, nor for what names no resource of its own (something new), which as a
/// rule would reach every one.
fn other_rules(a: &Access, found: &crate::store::Approval, grant: &crate::store::Grant) -> crate::Result<Vec<roll_auth::scope::Rule>> {
    let policy = a.policy_now()?;
    let now = grant.effective_rules(code_sql::now_ms(), |r| policy.asks_again(r));
    Ok(found
        .others()
        .filter(|r| matches!(r.resources, roll_auth::scope::Resources::Some(_)))
        .filter(|r| !now.covers(&roll_auth::scope::Scope(vec![(*r).clone()])))
        .cloned()
        .collect())
}

/// Why `rule`, something an approval covers besides what it's about, isn't remembered until then:
/// the limits what it's about has itself. A whole environment's secrets for 8 hours at most, and
/// only for a named key when another product's route reads them (`lends`); and no part a rule can't name.
fn never_kept(rule: &roll_auth::scope::Rule, lends: bool, until: Option<i64>) -> Option<&'static str> {
    use roll_auth::scope::{Resources, Selector};
    if let Resources::Some(l) = &rule.resources
        && l.iter().any(|s| matches!(s, Selector::Id { index: Some(ix), .. } if !roll_auth::scope::rememberable_part(&rule.product, ix)))
    {
        return Some("this request names a part of a resource that a rule can't: approve it once");
    }
    let root = rule.product == "secrets" && rule.paths.as_ref().is_none_or(|p| p.iter().any(|p| roll_auth::scope::is_root(p)));
    match root {
        true if lends && rule.keys.is_none() => Some("this reaches a whole environment's secrets: approve it once"),
        true if until.is_none_or(|u| u > code_sql::now_ms() + 8 * 3_600_000) => Some("this reaches every folder of the environment: remember it for an hour or 8 hours at most, or approve it once"),
        _ => None,
    }
}

/// The rule an approval is about: its action on its one resource (or the product's every resource
/// when it named none), only where it was (environment, folder, indices).
pub(crate) fn rule_of(found: &crate::store::Approval) -> crate::Result<roll_auth::scope::Rule> {
    let action: Action = serde_json::from_value(json!(found.action)).map_err(|_| Error::Internal(format!("approval {} has action {}", found.id, found.action)))?;
    let resources = match (found.resource.clone(), found.scope_index.clone()) {
        (None, _) => roll_auth::scope::Resources::All,
        (Some(r), Some(ix)) => roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::Id { id: r.strip_suffix(&format!("/{ix}")).unwrap_or(&r).to_string(), index: Some(ix) }]),
        (Some(r), None) => roll_auth::scope::Resources::Some(vec![roll_auth::scope::Selector::id(r)]),
    };
    Ok(roll_auth::scope::Rule {
        product: found.product.clone(),
        resources,
        // Only where the request was: an approval in development never reaches production.
        environments: found.environment.clone().map(|e| vec![e]),
        paths: found.scope_path.clone().map(|p| vec![p]),
        unprotected: false,
        // A request about one secret key remembers that key alone (a rule limited to it).
        // The one key it was about: a lend's (it's another product's route), or the path's.
        keys: (found.product == "secrets").then(|| found.scope_key.clone().or_else(|| catalog::secret_key_in(&found.path))).flatten().map(|k| vec![k]),
        hours: None,
        quota: None,
        within: None,
        actions: [(action, roll_auth::scope::Effect::Allow)].into_iter().collect(),
    })
}

/// How long an access request asked for (ms), or `None` for an approval of a request.
pub(crate) fn asked_for(a: &crate::store::Approval) -> Option<i64> {
    (a.method == ACCESS_REQUEST_METHOD).then(|| a.args["for"].as_str().and_then(request_duration)).flatten()
}

/// An access request is an approval with this method on `/v1/access/requests`.
pub const ACCESS_REQUEST_METHOD: &str = "GRANT";

fn request_duration(s: &str) -> Option<i64> {
    Some(match s {
        "15m" => 15 * 60_000,
        "1h" => 3_600_000,
        "8h" => 8 * 3_600_000,
        "1d" => 24 * 3_600_000,
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessRequest {
    product: String,
    action: Action,
    /// One resource (the product's own id); the product's every resource when left out.
    resource: Option<String>,
    environment: Option<String>,
    path: Option<String>,
    /// Indices or keys within the resource (search's indices, a transit key).
    index: Option<String>,
    /// `15m`, `1h`, `8h` or `1d`.
    #[serde(rename = "for")]
    for_: String,
    /// Why: the person deciding reads it.
    reason: String,
}

/// A token asks for one more rule for a while, saying why (docs/permissions.md, "Access
/// requests"), as Teleport's access requests and Entra's PIM do: a person approves it (the
/// policy's approval rules apply) and it becomes a rule for that long. Only a token asks for
/// itself; the operator and people change tokens directly.
async fn request_access(State(a): S, ext: Extensions, Json(r): Json<AccessRequest>) -> crate::Result<(StatusCode, Json<Value>)> {
    let Who::Grant(g) = who(&a, &ext)? else {
        return Err(Error::BadRequest("only a token asks for access; change a token's rules instead".into()));
    };
    let id = g.id.to_string();
    let grant = blocking(a.clone(), move |a| a.store.get(&id)).await?;
    if grant.kind == "workload" {
        return Err(Error::Forbidden("a workload's token is fixed: it asks for nothing".into()));
    }
    // Only a token made to involve people asks them (as only a token that asks may make one that
    // does): one with "ask for anything else", or a rule that asks.
    let asks = grant.ask_otherwise || grant.rules.0.iter().any(|r| r.actions.values().any(|e| *e == roll_auth::scope::Effect::Ask));
    if !asks {
        // A person's token acts within their roles: its rules can't reach past them, so the way on
        // is a role, not the token.
        if grant.user.is_some() {
            return Err(Error::Forbidden("a person's token never asks for more: it acts within your roles, so a project admin gives a role that may".into()));
        }
        return Err(Error::Forbidden("this token was made never to ask a person: its owner changes its rules instead".into()));
    }
    let Some(lasts) = request_duration(&r.for_) else {
        return Err(Error::BadRequest("for: 15m, 1h, 8h or 1d".into()));
    };
    // A folder's rule reaches every folder under it: one at a secrets environment's root (or with
    // no folder) is all of it, or every environment's, so it lasts 8 hours at most, as a
    // remembered approval of one does.
    if r.product == "secrets" && r.path.as_deref().is_none_or(roll_auth::scope::is_root) && lasts > 8 * 3_600_000 {
        return Err(Error::BadRequest("this reaches every folder of the environment (name a folder in path for longer): for 15m, 1h or 8h".into()));
    }
    // Tokens and approvals are changed by people, never asked for: a token that could manage
    // tokens could widen itself past any approval.
    if r.product == "access" {
        return Err(Error::Forbidden("a token never asks for access to tokens and approvals: a person changes those".into()));
    }
    let reason = r.reason.trim().to_string();
    if reason.is_empty() || reason.chars().count() > 500 || reason.contains(|c: char| c.is_control() && c != '\n') {
        return Err(Error::BadRequest("reason: why, in up to 500 characters (the person deciding reads it)".into()));
    }
    let short = |v: &Option<String>| v.as_ref().is_some_and(|s| s.is_empty() || s.len() > 200 || s.contains(char::is_control) || s == "*");
    if !PRODUCTS.contains(&r.product.as_str()) || short(&r.resource) || short(&r.environment) || short(&r.path) || short(&r.index) || (r.index.is_some() && r.resource.is_none()) {
        return Err(Error::BadRequest("one product (not *), and a resource, environment, path or index of 1 to 200 characters (index only with a resource)".into()));
    }
    let resource = match (&r.resource, &r.index) {
        (Some(res), Some(ix)) => Some(format!("{res}/{ix}")),
        (res, _) => res.clone(),
    };
    let draft = crate::store::Approval { product: r.product.clone(), action: r.action.as_str().into(), resource: resource.clone(), environment: r.environment.clone(), scope_path: r.path.clone(), scope_index: r.index.clone(), ..Default::default() };
    let rule = rule_of(&draft)?;
    if let Some(p) = roll_auth::scope::Scope(vec![rule.clone()]).problems().first() {
        return Err(Error::BadRequest(format!("this can't be a rule: {p}")));
    }
    crate::never_match::check(&Scope(vec![rule.clone()]), &grant.rules)?;
    let request_hash = crate::hash(&format!("access request\n{}\n{}", serde_json::to_string(&rule).unwrap_or_default(), r.for_));
    // The same request again is the one already waiting.
    let (a2, gid, h2) = (a.clone(), grant.id.clone(), request_hash.clone());
    if let Some(open) = blocking(a2, move |a| a.store.open_approval(&gid, &h2)).await? {
        return Ok((StatusCode::ACCEPTED, Json(json!(a.gated(open)))));
    }
    // What the person approves, in full: every resource and every environment when none is named.
    let what = resource.as_deref().map_or_else(|| format!("every {} resource", r.product), |res| format!("{} {res}", r.product));
    let env = r.environment.as_deref().map_or_else(|| "every environment".to_string(), |e| format!("environment {e}"));
    let folder = r.path.as_deref().map(|p| format!(", folder {p}")).unwrap_or_default();
    let summary = format!("asks to {} {what} in {env}{folder} for {}: {reason}", r.action.as_str(), r.for_);
    let args = json!({ "for": r.for_, "reason": reason });
    let (env, path, index) = (r.environment.clone(), r.path.clone(), r.index.clone());
    let (product, action, g2) = (r.product.clone(), r.action.as_str().to_string(), grant.clone());
    let wait_ms = a.policy_now()?.approval_wait_ms(&product, &action, env.as_deref());
    let asked = blocking(a.clone(), move |a| {
        a.store.ask(crate::store::Ask {
            grant: &g2,
            product: &product,
            action: &action,
            resource: resource.as_deref(),
            method: ACCESS_REQUEST_METHOD,
            route: "/v1/access/requests",
            path: "/v1/access/requests",
            query: None,
            summary: crate::one_line(&summary),
            args,
            tool: None,
            request_hash,
            environment: env.as_deref(),
            scope_path: path.as_deref(),
            scope_index: index.as_deref(),
            scope_key: None,
            wait_ms,
            also: &[],
            flow: None,
            flow_pass: None,
            asked_because: crate::decided::AskedBecause::only(crate::decided::AskKind::AccessRequest),
            unusual: None,
            carries: &[],
        })
    })
    .await?;
    a.announce(&asked, grant.user.as_deref());
    Ok((StatusCode::ACCEPTED, Json(json!(a.gated(asked)))))
}

async fn deny(State(a): S, ext: Extensions, Path(id): Path<String>, body: axum::body::Bytes) -> crate::Result<Json<Value>> {
    let by = may_decide(&a, &ext, &id).await?;
    let d: Decision = if body.iter().all(u8::is_ascii_whitespace) { Decision::default() } else { serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))? };
    let reason = d.reason.map(|r| r.chars().take(500).collect::<String>());
    let decided = blocking(a.clone(), move |a| a.decide(&id, false, &by, reason.as_deref(), None)).await?;
    a.changed(&decided);
    Ok(Json(json!(decided)))
}

/// Where approvals are posted: `{chat: {install, channel, approvers} | null}` (docs/permissions.md,
/// "Approvals in chat"). `approvers` are the chat user ids (Slack `U…`, Discord snowflakes) who
/// may decide there: the operator names them, whoever else sees the channel.
async fn notify(State(a): S, ext: Extensions) -> crate::Result<Json<Value>> {
    operator_only(&a, &ext, "see where approvals go")?;
    let v = blocking(a, |a| a.store.setting("notify")).await?;
    Ok(Json(v.unwrap_or_else(|| json!({ "chat": null }))))
}

async fn set_notify(State(a): S, ext: Extensions, Json(v): Json<Value>) -> crate::Result<Json<Value>> {
    operator_lately(&a, &ext, "choose where approvals go")?;
    let chat = &v["chat"];
    let short = |v: &Value| v.as_str().is_some_and(|i| i.len() <= 64 && !i.is_empty());
    let id = |v: &Value| short(v) && v.as_str().is_some_and(|i| i.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)));
    let approvers = chat["approvers"].as_array().filter(|a| !a.is_empty() && a.len() <= 50 && a.iter().all(id));
    // `people`: an approver's roll account (`{"U1": "usr_…"}`), so a press there decides as that
    // person: it counts toward the policy's approval rules, never for their own token's request.
    let people_ok = match &chat["people"] {
        Value::Null => true,
        Value::Object(m) => m.iter().all(|(k, v)| approvers.is_some_and(|a| a.iter().any(|x| x == k)) && id(v) && v.as_str().is_some_and(|u| u.starts_with("usr_"))),
        _ => false,
    };
    let ok = chat.is_null()
        || (short(&chat["install"])
            && short(&chat["channel"])
            && approvers.is_some()
            && people_ok
            && chat.as_object().is_some_and(|o| o.keys().all(|k| ["install", "channel", "approvers", "people"].contains(&k.as_str()))));
    if !ok || v.as_object().is_none_or(|o| o.keys().any(|k| k != "chat")) {
        return Err(Error::BadRequest(
            "expected {\"chat\": {\"install\": \"chi_…\", \"channel\": \"C…\", \"approvers\": [\"U…\"], \"people\"?: {\"U…\": \"usr_…\"}}} (1-50 chat user ids who may decide, and the roll accounts of those who have one) or {\"chat\": null}".into(),
        ));
    }
    let v2 = json!({ "chat": chat });
    blocking(a, move |a| a.store.set_setting("notify", &v2)).await?;
    Ok(Json(json!({ "chat": chat })))
}

#[derive(Deserialize)]
struct DigestsQuery {
    limit: Option<i64>,
}

/// `GET /v1/access/audit/digests?limit=`: the audit chain's head, the digest JWKS and the newest
/// digests (docs/permissions.md, "Tamper evidence"): what `roll mcp audit verify` checks an export
/// with. The whole log's, so not a person's who isn't an admin.
async fn audit_digests(State(a): S, ext: Extensions, Query(q): Query<DigestsQuery>) -> crate::Result<Json<Value>> {
    if let Who::User(_) = who(&a, &ext)? {
        return Err(Error::NotFound("the audit log's digests are the whole log's, an admin's: there's none of a person's own".into()));
    }
    Ok(Json(blocking(a, move |a| a.store.audit_digests(q.limit.unwrap_or(100))).await?))
}

/// Where the audit log streams to (docs/permissions.md, "Audit sinks").
async fn sinks(State(a): S, ext: Extensions) -> crate::Result<Json<Value>> {
    operator_only(&a, &ext, "see where the audit log goes")?;
    Ok(Json(json!(blocking(a, |a| a.list_sinks()).await?)))
}

async fn create_sink(State(a): S, ext: Extensions, body: axum::body::Bytes) -> crate::Result<Response> {
    operator_lately(&a, &ext, "send the audit log somewhere")?;
    let n: crate::sinks::NewSink = serde_json::from_slice(&body).map_err(|e| Error::BadRequest(format!("invalid body: {e}")))?;
    let by = actor(&ext);
    let (sink, secret) = blocking(a, move |a| a.create_sink(n, &by)).await?;
    Ok((StatusCode::CREATED, Json(json!({ "sink": sink, "secret": secret }))).into_response())
}

async fn retry_sink(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<StatusCode> {
    operator_only(&a, &ext, "retry an audit sink")?;
    blocking(a, move |a| a.retry_sink(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// An admin skips the batch a failed sink holds (a receiver that refuses it for good): it never
/// gets those rows. The operator's alone, and audited as a change (`skip_sink_batch`).
async fn skip_sink(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    operator_lately(&a, &ext, "skip an audit sink's batch")?;
    let skipped = blocking(a, move |a| a.skip_sink(&id)).await?;
    Ok(Json(json!({ "skipped": skipped })))
}

async fn delete_sink(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<StatusCode> {
    operator_lately(&a, &ext, "stop sending the audit log")?;
    blocking(a, move |a| a.delete_sink(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The operator's rules for every grant: `{max_days, require_expiry}`.
async fn policy(State(a): S) -> crate::Result<Json<Value>> {
    Ok(Json(json!(blocking(a, |a| a.policy_followed()).await?)))
}

async fn set_policy(State(a): S, ext: Extensions, Json(mut p): Json<crate::Policy>) -> crate::Result<Json<Value>> {
    operator_lately(&a, &ext, "set roll's token policy")?;
    if let Some(problem) = p.problems() {
        return Err(Error::BadRequest(problem));
    }
    let break_glass = roll_auth::Operator::on(&ext) && ext.get::<roll_auth::SignedIn>().is_none() && roll_auth::Grant::on(&ext).is_none();
    // What's stored now, never what this server read before: without it nobody can tell whether a
    // guardrail goes. One no server understands is replaced with the operator's own token.
    let was = match blocking(a.clone(), |a| a.policy_followed()).await {
        Err(Error::Code(_, crate::POLICY_UNREADABLE, _)) if break_glass => crate::Policy::default(),
        r => r?,
    };
    // A repo it names is that repo from here on, whatever it's called later (follow.rs).
    let before = was.repos.clone();
    let mut p = blocking(a.clone(), move |a| {
        a.follow_new(&mut p, &before);
        Ok(p)
    })
    .await?;
    if let Some(problem) = p.untold_guardrail(&was) {
        return Err(Error::BadRequest(problem));
    }
    crate::never_match::check_policy(&p, &was)?;
    // When reviews were turned on is roll's to say: kept while they stay on, now when they start.
    if let Some(r) = p.reviews.as_mut() {
        r.since = was.reviews.as_ref().and_then(|w| w.since).or(Some(code_sql::now_ms()));
    }
    // Guardrails bind admins, so an admin (or whoever holds their session) only adds them: taking
    // one away, changing one, or exempting admins is the operator's own token's, as break-glass.
    // Read again: looking up a repo may have taken seconds, and one may have been added meanwhile.
    if !break_glass && p.loosens_guardrails(&blocking(a.clone(), |a| a.policy_stored()).await?) {
        return Err(Error::Forbidden("only the operator's own token (ROLL_ADMIN_TOKEN) removes or changes a guardrail, or exempts admins from them: an admin can add guardrails".into()));
    }
    // With no accounts, only the operator's token decides: a rule must name it.
    if a.people.get().is_none() && p.approval_rules.iter().any(|r| r.approvers.is_none()) {
        return Err(Error::BadRequest("roll has no accounts here, so only the operator's token decides: an approval rule names its approvers (\"operator\")".into()));
    }
    let v = p.clone();
    blocking(a.clone(), move |a| a.store.set_policy(&v, None)).await?;
    // This node sees it at once; the others within seconds.
    a.keep_policy(p.clone());
    Ok(Json(json!(p)))
}

/// The audit log; `?format=jsonl`: one event per line, as a download (what a SIEM or `jq` reads).
#[derive(Deserialize)]
struct ActivityQuery {
    days: Option<i64>,
}

/// `GET /v1/access/activity?days=`: how agents used roll's MCP server lately (1-30 days, default 7):
/// per tool, per connection and per day, from the audit log. A person sees only their own
/// connections', as with the audit log.
async fn activity(State(a): S, ext: Extensions, Query(q): Query<ActivityQuery>) -> crate::Result<Json<Value>> {
    let days = q.days.unwrap_or(7);
    if !(1..=30).contains(&days) {
        return Err(Error::BadRequest("days is 1-30".into()));
    }
    let since = code_sql::now_ms() - days * 86_400_000;
    let grants = match who(&a, &ext)?.mine().map(str::to_string) {
        Some(user) => Some(grants_of(&a, &user).await?.into_iter().collect::<Vec<_>>()),
        None => None,
    };
    let mut v = blocking(a.clone(), move |a| a.store.tool_activity(since, grants.as_deref())).await?;
    v["days_asked"] = json!(days);
    Ok(Json(v))
}

/// `GET /v1/access/alerts?after=&limit=&latest=1`: what roll alerted about, oldest first after a
/// place; MCP Events' `access.alert`. The operator (and tokens the operator made) see every alert; a
/// person's own connections see the ones about their tokens (a decoy of theirs used, one revoked
/// for a leak, the checkup's news about one).
async fn alerts(State(a): S, ext: Extensions, Query(q): Query<AlertsQuery>) -> crate::Result<Json<Value>> {
    let theirs = who(&a, &ext)?.mine().map(str::to_string);
    // The newest few (the Connections page): oldest first, the caller's own.
    if let Some(n) = q.last {
        if q.after.is_some() || q.latest.is_some() || !(1..=100).contains(&n) {
            return Err(Error::BadRequest("last is 1-100, alone".into()));
        }
        let events = blocking(a, move |a| a.store.alerts_last(n, theirs.as_deref())).await?;
        let next = events.last().and_then(|e| e["seq"].as_i64()).unwrap_or(0);
        return Ok(Json(json!({ "events": events, "next": next })));
    }
    match (q.latest, q.after) {
        (Some(1), Some(_)) => return Err(Error::BadRequest("latest=1 starts from now: leave out after".into())),
        (Some(1), None) => {}
        (Some(_), _) => return Err(Error::BadRequest("latest is 1 or left out".into())),
        (None, after) => {
            let (after, limit) = (after.unwrap_or(0), q.limit.unwrap_or(100));
            let events = blocking(a, move |a| a.store.alerts_after(after, limit, theirs.as_deref())).await?;
            let next = events.last().and_then(|e| e["seq"].as_i64()).unwrap_or(after);
            return Ok(Json(json!({ "events": events, "next": next })));
        }
    }
    // A person starts from their own newest: it says nothing about others' alerts.
    let next = blocking(a, move |a| a.store.alerts_head(theirs.as_deref())).await?;
    Ok(Json(json!({ "events": [], "next": next })))
}

#[derive(Deserialize)]
struct Feedback {
    task: String,
    actual: String,
    expected: Option<String>,
    tool: Option<String>,
}

/// Feedback a connection sends a step at a time (MCP's `access_send_feedback`, as Vercel's
/// `submit_feedback`): what it was doing, what happened, what it expected. Kept on the alert feed
/// (`agent_feedback`): the operator sees all of it, a person their own connections'. The words are
/// a model's, maybe steered by what it read, so they're marked `outside` (lockdown withholds them),
/// under the text fields lockdown knows (`title`: the task, `text`: what happened, `description`:
/// what it expected). `tool` is only a tool's name (letters, digits, `_`), so no model text rides
/// past lockdown in it. 20 an hour per token (the operator's connections share one count).
async fn feedback(State(a): S, ext: Extensions, Json(f): Json<Feedback>) -> crate::Result<Json<Value>> {
    let who = who(&a, &ext)?;
    let (key, grant, name, user) = match &who {
        Who::Operator => ("operator".to_string(), None, None, None),
        Who::Grant(g) => (g.id.to_string(), Some(g.id.to_string()), Some(g.name.to_string()), g.user.as_deref().map(str::to_string)),
        Who::User(u) => (u.user.clone(), None, Some(u.handle.clone()), Some(u.user.clone())),
    };
    let fits = |v: &str, max: usize| !v.trim().is_empty() && v.chars().count() <= max;
    let a_name = |t: &str| (1..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !fits(&f.task, 500) || !fits(&f.actual, 2000) || f.expected.as_deref().is_some_and(|e| e.chars().count() > 2000) || f.tool.as_deref().is_some_and(|t| !a_name(t)) {
        return Err(Error::BadRequest("task (1-500 characters) and actual (1-2,000) are required; expected up to 2,000; tool is a tool's name (a-z, 0-9, _; up to 64)".into()));
    }
    let data = json!({
        // `connection`, not `name`: the token's name is a person's, and lockdown withholds an
        // outside record's `name` (a fork's route and span names).
        "grant": grant, "connection": name, "tool": f.tool, "title": f.task.trim(), "text": f.actual.trim(),
        "description": f.expected.as_deref().map(str::trim), "outside": true,
    });
    let seq = blocking(a, move |a| {
        if !a.store.bump_hourly(&format!("feedback:{key}"), code_sql::now_ms() / 3_600_000, 20)? {
            return Err(Error::TooMany("20 feedback notes an hour per token: thanks, the operator has plenty to go on".into()));
        }
        a.store.record_alert("agent_feedback", &data, user.as_deref())
    })
    .await?;
    Ok(Json(json!({ "kept": true, "seq": seq })))
}

#[derive(Deserialize)]
struct AlertsQuery {
    after: Option<i64>,
    limit: Option<usize>,
    latest: Option<u8>,
    /// The newest this many (1-100), alone.
    last: Option<usize>,
}

async fn audit(State(a): S, ext: Extensions, Query(mut q): Query<AuditQuery>) -> crate::Result<Response> {
    let format = q.format.clone();
    if format.as_deref().is_some_and(|f| f != "jsonl" && f != "csv") {
        return Err(Error::BadRequest("format: jsonl or csv".into()));
    }
    let jsonl = format.as_deref() == Some("jsonl");
    // A user reads their own tokens' rows; a change someone else made to one (an admin's) says who,
    // but not from where.
    let me = who(&a, &ext)?.mine().map(str::to_string);
    if let Some(user) = &me {
        q.grants = Some(grants_of(&a, user).await?.into_iter().collect());
        // And what they did themselves, signed in.
        q.mine = Some(user.clone());
    }
    let mut chained = blocking(a.clone(), move |a| a.store.audit_log_chained(&q)).await?;
    if let Some(user) = &me {
        for e in chained.iter_mut().map(|r| &mut r.event).filter(|e| e.source == "access" && e.args.as_ref().and_then(|v| v["by"].as_str()) != Some(user.as_str())) {
            e.ip = None;
        }
    }
    let events: Vec<crate::store::AuditEvent> = chained.iter().map(|r| r.event.clone()).collect();
    let names = people_named(&a, &events).await;
    if format.as_deref() == Some("csv") {
        let headers = [(axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"), (axum::http::header::CONTENT_DISPOSITION, "attachment; filename=\"roll-audit.csv\"")];
        return Ok((headers, audit_csv(&events, &names)).into_response());
    }
    // An export's rows with their place in the chain (docs/permissions.md, "Tamper evidence"); a
    // page's without it (an agent reading the log has no use for hashes).
    let rows = chained.iter().map(|r| {
        let (e, mut v) = (&r.event, if jsonl { r.to_json() } else { json!(r.event) });
        for (field, id) in [("actor_handle", actor_of(e)), ("resource_handle", e.resource.as_deref())] {
            if let Some(h) = id.and_then(|id| names.get(id)) {
                v[field] = json!(h);
            }
        }
        v
    });
    if jsonl {
        let mut out = String::new();
        for v in rows {
            out.push_str(&v.to_string());
            out.push('\n');
        }
        let headers = [(axum::http::header::CONTENT_TYPE, "application/x-ndjson"), (axum::http::header::CONTENT_DISPOSITION, "attachment; filename=\"roll-audit.jsonl\"")];
        return Ok((headers, out).into_response());
    }
    Ok(Json(Value::Array(rows.collect())).into_response())
}

/// Who acted in a row, when it's a person: an account event's actor, the person behind a change
/// to tokens and access, or the person whose session a request or a product's event was (a
/// token's row, a person's own too, is shown by the token's name).
fn actor_of(e: &crate::store::AuditEvent) -> Option<&str> {
    let key = match e.source.as_str() {
        "accounts" => "actor",
        "access" => "by",
        "session" => return e.user.as_deref(),
        "product" if e.grant_id.is_none() => return e.user.as_deref(),
        _ => return None,
    };
    e.args.as_ref().and_then(|v| v[key].as_str())
}

/// The handles of the people a page of the audit log names (`usr_` ids: who acted, who it was
/// about), disabled and deleted people too, so a sign-in report reads as people. Looked up for
/// each answer, never kept; without accounts, or on a failed lookup, the ids stay.
async fn people_named(a: &Arc<Access>, events: &[crate::store::AuditEvent]) -> std::collections::HashMap<String, String> {
    let Some(people) = a.people.get().cloned() else { return Default::default() };
    let ids: std::collections::BTreeSet<String> = events.iter().flat_map(|e| [actor_of(e), e.resource.as_deref()]).flatten().filter(|id| id.starts_with("usr_")).map(str::to_string).collect();
    if ids.is_empty() {
        return Default::default();
    }
    let ids: Vec<String> = ids.into_iter().collect();
    match tokio::task::spawn_blocking(move || people.handles(&ids)).await {
        Ok(Ok(found)) => found.into_iter().collect(),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "access: naming the audit log's people");
            Default::default()
        }
        Err(_) => Default::default(),
    }
}

/// The audit log as CSV, for a spreadsheet: one event a row, the time in UTC. Token and client
/// names and resources are anyone's text, so a cell that would start a formula (`=`, `+`, `-`, `@`,
/// a tab or a carriage return) is prefixed with `'`, as OWASP's CSV injection advice says.
///
/// The last columns name the people a row is about by handle (`names`: who acted, and the
/// resource when it's a person), then the person who did it by id (`user`), then the MCP
/// connection that made it (`connection`), then the rule that allowed or asked (`rule`, as
/// JSON), each after every older column so a spreadsheet's positions hold.
pub fn audit_csv(events: &[crate::store::AuditEvent], names: &std::collections::HashMap<String, String>) -> String {
    // Every cell quoted; a formula character is defused at the start and after anything a
    // spreadsheet may split a cell on (`;` in many locales, a tab, `|`), past any spaces.
    fn cell(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        let mut at_start = true;
        for c in s.chars() {
            if at_start && matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r') {
                out.push('\'');
            }
            out.push(c);
            if matches!(c, ';' | '\t' | '|') {
                at_start = true;
            } else if c != ' ' {
                at_start = false;
            }
        }
        format!("\"{}\"", out.replace('"', "\"\""))
    }
    let mut out = String::from("at,token,token_name,source,tool,method,route,product,action,resource,decision,approval,status,ip,duration_ms,client,actor_handle,resource_handle,user,connection,rule,outcome\n");
    let name = |id: Option<&str>| id.and_then(|id| names.get(id)).cloned().unwrap_or_default();
    for e in events {
        let at = chrono::DateTime::from_timestamp_millis(e.at).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_default();
        let row = [
            at,
            e.grant_id.clone().unwrap_or_default(),
            e.grant_name.clone().unwrap_or_default(),
            e.source.clone(),
            e.tool.clone().unwrap_or_default(),
            e.method.clone(),
            e.route.clone(),
            e.product.clone().unwrap_or_default(),
            e.action.clone().unwrap_or_default(),
            e.resource.clone().unwrap_or_default(),
            e.decision.clone(),
            e.approval.clone().unwrap_or_default(),
            e.status.to_string(),
            e.ip.clone().unwrap_or_default(),
            e.duration_ms.to_string(),
            e.client.clone().unwrap_or_default(),
            name(actor_of(e)),
            name(e.resource.as_deref()),
            e.user.clone().unwrap_or_default(),
            e.connection.clone().unwrap_or_default(),
            e.rule.as_ref().and_then(|r| serde_json::to_string(r).ok()).unwrap_or_default(),
            e.outcome.clone().unwrap_or_default(),
        ];
        out.push_str(&row.iter().map(|c| cell(c)).collect::<Vec<_>>().join(","));
        out.push('\n');
    }
    out
}

async fn clients(State(a): S, ext: Extensions) -> crate::Result<Json<Value>> {
    // Clients with a live connection, from the grants that name them (a user's own): one row per
    // client, read as such, never every grant.
    let mine = who(&a, &ext)?.mine().map(str::to_string);
    let clients = blocking(a, move |a| a.store.connected_clients(mine.as_deref())).await?;
    Ok(Json(json!(clients)))
}

/// A client: registered here, or (an https URL) known by its metadata document. A token sees only
/// the clients roll knows: it never makes roll fetch a document.
async fn client(State(a): S, ext: Extensions, Path(id): Path<String>) -> crate::Result<Json<Value>> {
    let c = match who(&a, &ext)? {
        // People on the consent screen (the operator, a signed-in user) may have a document fetched.
        Who::Operator | Who::User(_) => crate::oauth::known_client(&a, &id).await?,
        Who::Grant(_) => {
            let id = id.clone();
            blocking(a.clone(), move |a| a.store.client(&id)).await?
        }
    };
    let c = c.ok_or_else(|| Error::NotFound("no such client".into()))?;
    let mut out = json!(c);
    // roll's own CLI: the consent screen offers it the `developer` preset, and nobody else.
    out["first_party"] = json!(crate::store::first_party(&c));
    // A site answers for itself: it's sent back to on its own address, by `site::redirect_ok`.
    out["site"] = json!(crate::site::origin(&c.id).is_some());
    let id = c.id.clone();
    if let Some(logo) = blocking(a.clone(), move |a| a.store.client_logo(&id)).await? {
        out["logo"] = json!(logo);
    }
    // The consent screen says so before a person fills it in.
    if !a.policy_now()?.allows_client(&c) {
        out["not_allowed"] = json!(crate::evaluate::CLIENT_NOT_ALLOWED);
    }
    Ok(Json(out))
}

/// Whether `text` holds a prefix of roll's secrets followed by 12 or more key characters: most of a
/// secret even when it's cut off or its checksum fails, so never sent as a search.
fn secret_fragment(text: &str) -> bool {
    crate::SECRET_PREFIXES.iter().any(|p| {
        text.match_indices(p).any(|(i, _)| text[i + p.len()..].chars().take_while(|c| c.is_ascii_alphanumeric()).count() >= 12)
    })
}

#[cfg(test)]
mod csv_tests {
    /// A spreadsheet opens it safely: a name that would be a formula is text, and commas and quotes
    /// stay in their cell.
    #[test]
    fn the_audit_csv_never_starts_a_formula() {
        let e = crate::store::AuditEvent {
            id: "aud_1".into(),
            at: 0,
            grant_id: Some("tok_1".into()),
            grant_name: Some("=HYPERLINK(\"https://x.example\",\"click\")".into()),
            source: "mcp".into(),
            tool: None,
            method: "GET".into(),
            route: "/v1/projects".into(),
            product: Some("postgres".into()),
            action: Some("read".into()),
            resource: Some("a,b".into()),
            decision: "allow".into(),
            approval: None,
            status: 200,
            args: None,
            ip: None,
            duration_ms: 3,
            client: Some("@evil".into()),
            user: None,
            connection: None,
            rule: None,
            outcome: None,
        };
        let csv = super::audit_csv(std::slice::from_ref(&e), &Default::default());
        let row = csv.lines().nth(1).unwrap();
        assert!(row.starts_with("\"1970-01-01T00:00:00Z\",\"tok_1\",\"'=HYPERLINK(\"\"https://x.example\"\",\"\"click\"\")\""), "{row}");
        assert!(row.contains(",\"a,b\",") && row.ends_with(",\"'@evil\",\"\",\"\",\"\",\"\",\"\",\"\""), "{row}");
        // A separator inside a cell starts another cell in some spreadsheets: defused there too.
        let e2 = crate::store::AuditEvent { grant_name: Some("x; =HYPERLINK(1)|@a".into()), ..e };
        let row2 = super::audit_csv(&[e2], &Default::default());
        assert!(row2.lines().nth(1).unwrap().contains("\"x; '=HYPERLINK(1)|'@a\""), "{row2}");
    }
}

