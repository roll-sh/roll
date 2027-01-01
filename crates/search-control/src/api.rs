//! Control-plane HTTP API for roll search (`/v1/search/...`), merged into rolld's API.
//!
//! Errors are `{"error": "..."}` with 400 (invalid), 404 (no such cluster), 409 (name taken,
//! busy, past a person's cap), 413 (a console request over the cluster's body limit) or 500, like the other control
//! planes. A cluster's password appears only in the
//! responses that create it (create, branch) or change it (rotate). Creating a cluster answers
//! in the shape `search-yaml run --cluster-hook` expects (`url`, `username`, `password`, `id`).
//!
//! rolld's gate (roll-auth) lets the operator and signed-in people in (`Access::User`), and
//! search scopes them ([`Caller`]): the operator and admins see every cluster. search is a member
//! product (docs/members.md): roll-access decides a person's request (their session, or a token
//! of theirs) by their role in the cluster's project, and hands search the decision
//! ([`roll_auth::Reach`]), so a person sees their own clusters (`SearchCluster::owner`) and those
//! of their projects as their role allows. Every `/v1/search/clusters/{id}/…` call about any other
//! answers 404, as for a cluster that doesn't exist, and a person's view of a cluster doesn't say
//! which node of the fleet holds it. A create that names a project (`X-Roll-Project`) is homed
//! there by the gate; one that doesn't is the person's own. A person's creates, branches and
//! switches to always-on are held to the node's per-person caps (`SearchConfig::person_caps`),
//! counted toward the cluster's owner in the write's own transaction. On a fleet, calls about one cluster run on its owner
//! (`crate::cluster::on_owner`), and so does creating a branch (on its parent's owner); the
//! check is made from the catalog before the call is forwarded and again on the owner, behind
//! its own gate.

use crate::control::{ClusterOptions, ConsoleAnswer, ConsoleRequest, Control, ControlError, Usage};
use crate::store::{Caps, SearchCluster};
use axum::body::Body;
use axum::extract::{FromRequestParts, MatchedPath, Path, Query, Request, State};
use axum::http::{Extensions, HeaderMap, Method, StatusCode, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use search_server::limits::{ByteBudget, Full, Reservation};
use std::sync::Arc;
use tower_http::cors::CorsLayer;

type AppState = Arc<Control>;
type ApiResult<T> = Result<Json<T>, ControlError>;

impl IntoResponse for ControlError {
    fn into_response(self) -> Response {
        if let ControlError::Internal(e) = &self
            && let Some(why) = code_sql::callers_mistake(e)
        {
            return ControlError::Invalid(why.into()).into_response();
        }
        let status = match &self {
            ControlError::NotFound(_) => StatusCode::NOT_FOUND,
            ControlError::Invalid(_) => StatusCode::BAD_REQUEST,
            ControlError::Conflict(_) => StatusCode::CONFLICT,
            ControlError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            ControlError::Forbidden(_) => StatusCode::FORBIDDEN,
            ControlError::ApprovalRequired(a) => return (StatusCode::FORBIDDEN, Json(a.body())).into_response(),
            ControlError::Busy(_) => StatusCode::TOO_MANY_REQUESTS,
            ControlError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            ControlError::NotReset { pending, .. } => {
                let status = if *pending { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::CONFLICT };
                let reset = if *pending { "pending" } else { "dropped" };
                return (status, Json(json!({ "error": self.to_string(), "reset": reset }))).into_response();
            }
            ControlError::Internal(e) if code_sql::unavailable(e) => StatusCode::SERVICE_UNAVAILABLE,
            ControlError::Internal(e) => {
                tracing::warn!(error = %e, "search control error");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (status, Json(json!({ "error": self.to_string() }))).into_response()
    }
}

pub fn router(control: Arc<Control>) -> Router {
    Router::new()
        .route("/v1/search", get(info))
        .route("/v1/search/clusters", get(list).post(create))
        .route("/v1/search/usage", get(usage_across))
        .route("/v1/search/held-names/{name}", axum::routing::delete(free_name))
        .route("/v1/search/clusters/{id}", get(show).patch(update).delete(remove))
        .route("/v1/search/clusters/{id}/branches", get(branches).post(branch))
        .route("/v1/search/clusters/{id}/password", post(rotate))
        .route("/v1/search/clusters/{id}/unload", post(unload))
        .route("/v1/search/clusters/{id}/restore", post(restore))
        .route("/v1/search/clusters/{id}/reset", post(reset))
        .route("/v1/search/clusters/{id}/indices", get(indices))
        .route("/v1/search/clusters/{id}/request", post(request))
        .route("/v1/search/clusters/{id}/usage", get(usage))
        .route("/v1/search/clusters/{id}/metrics", get(metrics))
        .route("/v1/search/clusters/{id}/metrics/prometheus", get(metrics_prometheus))
        .route("/v1/search/clusters/{id}/slowlog", get(slowlog))
        .route("/v1/search/clusters/{id}/audit", get(audit))
        .route("/v1/search/clusters/{id}/analytics", get(analytics))
        .route("/v1/search/clusters/{id}/keys", post(create_key))
        .route("/v1/search/clusters/{id}/repositories/{name}", axum::routing::put(put_repository))
        .route("/v1/search/clusters/{id}/keys/{key}", axum::routing::delete(delete_key))
        .route("/v1/search/clusters/{id}/migrate/inspect", post(migrate_inspect))
        .route("/v1/search/clusters/{id}/migrate", post(migrate))
        .route("/v1/search/clusters/{id}/browser-keys", get(browser_keys).post(create_browser_key))
        .route("/v1/search/clusters/{id}/browser-keys/{key}", axum::routing::delete(revoke_browser_key))
        .route("/v1/search/clusters/{id}/browser-keys/{key}/rotate", post(rotate_browser_key_secret))
        .route("/v1/search/clusters/{id}/browser-keys/from-parent", post(copy_parent_browser_keys))
        .route("/v1/search/clusters/{id}/browser-keys/from-parent/prune", post(prune_parent_browser_keys))
        .route("/v1/search/clusters/{id}/browser-keys/{key}/usage", get(browser_key_usage))
        .route("/v1/search/clusters/{id}/remotes", get(remotes))
        .route("/v1/search/clusters/{id}/alerts", get(alerts).post(create_alert))
        .route("/v1/search/clusters/{id}/alerts/{rule}", get(alert).delete(delete_alert))
        .route("/v1/search/clusters/{id}/alerts/{rule}/test", post(test_alert))
        .route("/v1/search/clusters/{id}/alerts/{rule}/deliveries", get(alert_deliveries))
        .route("/v1/search/clusters/{id}/connectors/roll-stream", post(link_stream))
        .route("/v1/search/clusters/{id}/connectors/roll-postgres", get(postgres_links).post(link_postgres))
        .route("/v1/search/clusters/{id}/connectors/roll-postgres/{connector}", get(postgres_link).delete(delete_postgres_link))
        .route("/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/pause", post(pause_postgres_link))
        .route("/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/resume", post(resume_postgres_link))
        .route("/v1/search/clusters/{id}/export", get(export).put(set_export).delete(delete_export))
        .route("/v1/search/clusters/{id}/export/test", post(test_export))
        .route("/v1/search/clusters/{id}/export/streams/{stream}/skip", post(skip_export))
        .route("/v1/search/clusters/{id}/remotes/{alias}", axum::routing::put(link_remote).delete(unlink_remote))
        .route("/v1/search/clusters/{id}/indices/{index}", get(index_get).put(index_create).delete(index_delete))
        .route("/v1/search/clusters/{id}/indices/{index}/mapping", axum::routing::put(index_mapping).get(index_mapping_get))
        .route("/v1/search/clusters/{id}/indices/{index}/settings", get(index_settings).put(index_settings_put))
        .route("/v1/search/clusters/{id}/indices/{index}/explain/{doc}", post(doc_explain))
        .route("/v1/search/clusters/{id}/synonyms", get(synonyms_list))
        .route("/v1/search/clusters/{id}/synonyms/{set}", get(synonyms_get).put(synonyms_put).delete(synonyms_delete))
        .route("/v1/search/clusters/{id}/synonyms/{set}/{rule}", get(synonym_rule_get).put(synonym_rule_put).delete(synonym_rule_delete))
        .route("/v1/search/clusters/{id}/judgments", get(judgment_lists))
        .route("/v1/search/clusters/{id}/judgments/{name}", get(judgment_list_get).put(judgment_list_put).delete(judgment_list_delete))
        .route("/v1/search/clusters/{id}/judgments/{name}/_from_clicks", post(judgment_list_from_clicks))
        .route("/v1/search/clusters/{id}/query_rules", get(rulesets_list))
        .route("/v1/search/clusters/{id}/query_rules/{ruleset}", get(ruleset_get).put(ruleset_put).delete(ruleset_delete))
        .route("/v1/search/clusters/{id}/query_rules/{ruleset}/test", post(ruleset_test))
        .route("/v1/search/clusters/{id}/indices/{index}/refresh", post(index_refresh))
        .route("/v1/search/clusters/{id}/indices/{index}/analyze", post(index_analyze))
        .route("/v1/search/clusters/{id}/indices/{index}/search", post(index_search))
        .route("/v1/search/clusters/{id}/esql", post(esql))
        .route("/v1/search/clusters/{id}/indices/{index}/esql", post(index_esql))
        .route("/v1/search/clusters/{id}/indices/{index}/docs", post(doc_create))
        .route("/v1/search/clusters/{id}/indices/{index}/docs/{doc}", get(doc_get).put(doc_put).delete(doc_delete))
        .route("/v1/search/clusters/{id}/indices/{index}/bulk", post(index_bulk))
        .route("/v1/search/clusters/{id}/indices/{index}/delete_by_query", post(index_delete_by_query))
        .route("/v1/search/clusters/{id}/indices/{index}/update_by_query", post(index_update_by_query))
        .route("/v1/search/clusters/{id}/indices/{index}/evaluate", post(index_evaluate))
        .route("/v1/search/clusters/{id}/tasks/{task}", get(cluster_task))
        .route("/v1/search/clusters/{id}/indices/{index}/suggestions", get(suggestions))
        .route("/v1/search/clusters/{id}/indices/{index}/suggestions/rebuild", post(rebuild_suggestions))
        .route("/v1/search/clusters/{id}/indices/{index}/preset", post(index_preset))
        .route("/v1/search/clusters/{id}/saved-searches", get(saved_searches).post(save_search))
        .route("/v1/search/clusters/{id}/saved-searches/{search}", get(saved_search).put(update_saved_search).delete(delete_saved_search))
        .route("/v1/search/clusters/{id}/site-verifications", get(site_verifications).post(start_site_verification))
        .route("/v1/search/clusters/{id}/site-verifications/{site}", axum::routing::delete(delete_site_verification))
        .route("/v1/search/clusters/{id}/site-verifications/{site}/check", post(check_site_verification))
        .route("/v1/search/clusters/{id}/crawl-test", post(crawl_test))
        .route("/v1/search/clusters/{id}/chat/{profile}", post(chat_answer))
        // Calls about one cluster: the caller's own, then on its owner.
        .layer(axum::middleware::from_fn_with_state(control.clone(), per_cluster))
        // The dashboard calls it from the browser, like the other control planes.
        .layer(CorsLayer::permissive())
        .with_state(control)
}

/// Who is asking. The gate lets the operator, admins and signed-in people through; a request with
/// neither `Operator` nor `SignedIn` comes from an open daemon (no `ROLL_ADMIN_TOKEN`, loopback
/// only) or from rolld's own in-process calls, and sees everything, as before owners.
#[derive(Clone, Debug)]
pub enum Caller {
    /// The operator, an admin, or an open daemon: every cluster; what it creates has no owner.
    All,
    /// A signed-in person who isn't an admin, without a decision of the gate beside them (a create
    /// naming no project, an in-process call on their behalf): their own clusters only.
    Person(String),
    /// A signed-in person (`usr_…`) whose request the gate decided by their grant (their session,
    /// or a token of theirs): their own clusters, and whatever the same decision reaches (their
    /// projects' clusters, as their role there allows).
    Member(String, roll_auth::Reach),
}

impl Caller {
    pub fn of(ext: &Extensions) -> Caller {
        if ext.get::<roll_auth::Operator>().is_some() {
            return Caller::All;
        }
        match ext.get::<roll_auth::SignedIn>() {
            Some(s) if !s.admin => match roll_auth::Reach::on(ext) {
                Some(r) => Caller::Member(s.user.clone(), r.clone()),
                None => Caller::Person(s.user.clone()),
            },
            _ => Caller::All,
        }
    }

    /// The operator, an admin or an open daemon.
    pub fn is_all(&self) -> bool {
        matches!(self, Caller::All)
    }

    fn user(&self) -> Option<&str> {
        match self {
            Caller::All => None,
            Caller::Person(u) | Caller::Member(u, _) => Some(u),
        }
    }

    /// Whether the caller may `action` cluster `c`: everything for the operator, their own for a
    /// person, and for a member what the gate's decision allows (roll-access: their role in the
    /// cluster's project, and their own clusters).
    pub async fn may(&self, c: &SearchCluster, action: roll_auth::scope::Action) -> bool {
        match self {
            Caller::All => true,
            Caller::Person(u) => c.owner.as_deref() == Some(u.as_str()),
            // Their own clusters too, as far as the grant reaches them (a token of theirs may be
            // confined to one project): the gate gives their grant their own (`owned_fn`).
            Caller::Member(_, reach) => {
                let (reach, id) = (reach.clone(), c.id.clone());
                tokio::task::spawn_blocking(move || reach.allows(&id, action)).await.unwrap_or(false)
            }
        }
    }

    /// Whether `c` is one the caller may see (anyone else's answers 404).
    pub async fn sees(&self, c: &SearchCluster) -> bool {
        self.may(c, roll_auth::scope::Action::Read).await
    }

    /// The clusters of `list` the caller sees, in order: a list is narrowed before its answer is
    /// built (the gate filters the answer too).
    async fn keep<T: Send + 'static>(&self, list: Vec<T>, cluster: fn(&T) -> &SearchCluster) -> Vec<T> {
        match self {
            Caller::All => list,
            Caller::Person(u) => list.into_iter().filter(|t| cluster(t).owner.as_deref() == Some(u.as_str())).collect(),
            Caller::Member(_, reach) => {
                let reach = reach.clone();
                let keep = move |c: &SearchCluster| reach.allows(&c.id, roll_auth::scope::Action::Read);
                tokio::task::spawn_blocking(move || list.into_iter().filter(|t| keep(cluster(t))).collect::<Vec<T>>()).await.unwrap_or_default()
            }
        }
    }

    /// The caps the caller's creates, branches and settings are held to: the node's per-person
    /// ones for a person (counted toward the cluster's owner), none for the operator and admins.
    fn caps(&self, c: &Control) -> Caps {
        match self {
            Caller::All => Caps::NONE,
            Caller::Person(_) | Caller::Member(..) => c.cfg.person_caps,
        }
    }

    /// `id_or_name`, if the caller may see it: another's is "no such cluster".
    async fn get(&self, c: &Control, id_or_name: &str) -> Result<SearchCluster, ControlError> {
        self.get_to(c, id_or_name, roll_auth::scope::Action::Read).await
    }

    /// `id_or_name`, if the caller may `action` it: any other answers as missing.
    async fn get_to(&self, c: &Control, id_or_name: &str, action: roll_auth::scope::Action) -> Result<SearchCluster, ControlError> {
        let d = c.get(id_or_name).await?;
        if self.may(&d, action).await { Ok(d) } else { Err(no_such(id_or_name)) }
    }
}

fn no_deleted(id: &str) -> ControlError {
    ControlError::NotFound(format!("no deleted search cluster {id}"))
}

fn no_such(id_or_name: &str) -> ControlError {
    ControlError::NotFound(format!("no search cluster {id_or_name}"))
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Caller::of(&parts.extensions))
    }
}

/// Every `/v1/search/clusters/{id}/…` call: the cluster is resolved from the catalog and must be
/// the caller's (else 404), then the call runs on the cluster's owner. Each node a call reaches
/// checks it, so the check holds wherever it lands.
async fn per_cluster(State(c): State<AppState>, req: Request, next: Next) -> Response {
    let rest = req.uri().path().strip_prefix("/v1/search/clusters/").map(|r| r.split_once('/').unwrap_or((r, "")));
    let id = rest.map(|(id, _)| id).filter(|s| !s.is_empty());
    let Some(id) = id.and_then(|id| urlencoding::decode(id).ok().map(|s| s.into_owned())) else { return next.run(req).await };
    // A deleted cluster has no owner node: its restore runs where it lands, once the caller
    // may see it (theirs, or the operator's and admins').
    if rest.is_some_and(|(_, r)| r == "restore") {
        let d = match c.get_deleted(&id).await {
            Ok(d) => d,
            Err(e) => return e.into_response(),
        };
        let sees = Caller::of(req.extensions()).sees(&d.cluster).await;
        return if sees { audited(&c, &d.cluster, req, next).await } else { no_deleted(&id).into_response() };
    }
    let d = match Caller::of(req.extensions()).get(&c, &id).await {
        Ok(d) => d,
        // A key revoked while its cluster is deleted is kept for the restore
        // (`Control::delete_key`): it too runs where it lands, for whoever may see the cluster.
        Err(ControlError::NotFound(_)) if req.method() == Method::DELETE && rest.is_some_and(|(_, r)| r.starts_with("keys/") || r.starts_with("browser-keys/")) => {
            let deleted = match c.get_deleted(&id).await {
                Ok(d) if Caller::of(req.extensions()).sees(&d.cluster).await => d,
                _ => return no_such(&id).into_response(),
            };
            return audited(&c, &deleted.cluster, req, next).await;
        }
        Err(e) => return e.into_response(),
    };
    crate::cluster::on_owner(&c, &d.name, req, |req| audited(&c, &d, req, next)).await
}

/// Runs a call about cluster `d` (as the catalog had it before the call) where it lands, the
/// cluster's owner: as its caller's request ([`crate::audit`]), refused first when it goes on to
/// the cluster's own API and the cluster's IP allowlist doesn't admit the caller's address, and
/// written to the cluster's audit log once it has answered when it changes something.
async fn audited(c: &Control, d: &SearchCluster, req: Request, next: Next) -> Response {
    use crate::audit::{Does, Finished, Kept, Via};
    use search_es::xpack::security::audit::Outcome;
    // No route matched: axum's 404, nothing done.
    let Some(route) = req.extensions().get::<MatchedPath>().map(|m| m.as_str().to_string()) else { return next.run(req).await };
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let listed = crate::audit::does(&method, &route);
    let unlisted = listed.is_none() && !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS);
    let mut action = match listed {
        Some(Does::Action(a)) => Some(a),
        Some(Does::Reads) | None => None,
    };
    let via = Arc::new(Via::of(req.extensions(), crate::audit::relayed(&route)));
    if !via.admitted(d) {
        let resp = filtered(&via, d).into_response();
        let finished = Finished { method: method.as_str(), route: &route, path: &path, action, outcome: Outcome::Refused, status: resp.status().as_u16() };
        crate::audit::record(c, &via, Kept::Live(d), finished).await;
        return resp;
    }
    let resp = crate::audit::scope(via.clone(), next.run(req)).await;
    // A method nobody listed: on a path that doesn't take it, axum's 405 and nothing done;
    // otherwise a route that changes something and has no row, recorded anyway by its pattern.
    if unlisted && resp.status() != StatusCode::METHOD_NOT_ALLOWED {
        debug_assert!(false, "{method} {route} has no row in search_control::audit::ROUTES");
        action = Some(crate::audit::UNKNOWN);
    }
    if action.is_none() {
        return resp;
    }
    let finished = |outcome, status| Finished { method: method.as_str(), route: &route, path: &path, action, outcome, status };
    let status = resp.status().as_u16();
    let outcome = if status < 400 { Outcome::Success } else { Outcome::Failure };
    // Where its entries are kept now: a delete moved them with its storage, a restore back (a
    // key revoked on a deleted cluster finds them there too).
    if !matches!(action, Some("cluster.delete" | "cluster.restore" | "cluster.key.delete" | "cluster.browser_key.revoke")) {
        crate::audit::record(c, &via, Kept::Live(d), finished(outcome, status)).await;
        return resp;
    }
    match c.get(&d.id).await {
        Ok(live) => crate::audit::record(c, &via, Kept::Live(&live), finished(outcome, status)).await,
        Err(_) => match c.get_deleted(&d.id).await {
            Ok(gone) => crate::audit::record(c, &via, Kept::Deleted(&gone.cluster, &gone.stored_as), finished(outcome, status)).await,
            Err(_) => crate::audit::record(c, &via, Kept::Gone(d), finished(outcome, status)).await,
        },
    }
    resp
}

/// The answer to a request cluster `d`'s IP allowlist doesn't admit.
fn filtered(via: &crate::audit::Via, d: &SearchCluster) -> ControlError {
    let from = via.address.map(|a| a.to_string()).unwrap_or_default();
    ControlError::Forbidden(format!(
        "Forbidden due to traffic filtering: {from} isn't in cluster {}'s IP allowlist, which decides requests to the cluster through roll as it decides those to its endpoint (its settings, the allowlist among them, stay reachable)",
        d.name
    ))
}

/// A branch of `parent` with these options: a copy of its data, so its IP allowlist is the
/// parent's unless the caller may change the parent's (`admin` there, as `PATCH` needs). One
/// that differs (wider, narrower, or none) from somebody who may only write is refused with the
/// 403 the gate gives such a `PATCH`; the parent's own, given by them, counts as none given, so
/// one narrowed while the branch is copied is narrowed on the branch too.
async fn branch_allowlist(caller: &Caller, ext: &Extensions, parent: &SearchCluster, o: &mut ClusterOptions) -> Result<(), ControlError> {
    let Some(given) = o.ip_allowlist.clone() else { return Ok(()) };
    let same = cidrs(&crate::control::ip_rules(given)?) == cidrs(&parent.ip_allowlist);
    if may_admin(caller, ext, parent).await {
        Ok(())
    } else if same {
        o.ip_allowlist = None;
        Ok(())
    } else {
        Err(ControlError::Forbidden(format!(
            "a branch's ip_allowlist other than its parent's needs admin on {} (as changing the parent's does): leave it out to keep the parent's",
            parent.name
        )))
    }
}

/// The sorted, distinct CIDRs of an IP allowlist.
fn cidrs(rules: &[crate::store::IpRule]) -> Vec<String> {
    let mut v: Vec<String> = rules.iter().map(|r| r.cidr.clone()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Whether the caller may change cluster `c`'s settings, its IP allowlist among them (`admin`
/// there, as `PATCH` needs).
async fn may_admin(caller: &Caller, ext: &Extensions, c: &SearchCluster) -> bool {
    let admin = roll_auth::scope::Action::Admin;
    match (caller, roll_auth::Grant::on(ext)) {
        // A person: their grant, resolved by the gate (their projects), or their own cluster.
        (Caller::Member(..) | Caller::Person(_), _) => caller.may(c, admin).await,
        // The operator's scoped token: its rules, on the cluster by id (a rule naming a project
        // isn't resolved here, so it doesn't count: refused, never widened).
        (Caller::All, Some(g)) => g.allows(&roll_auth::scope::Resource { product: "search".into(), id: Some(c.id.clone()), ..Default::default() }, admin) == roll_auth::scope::Outcome::Allow,
        (Caller::All, None) => true,
    }
}

/// A reset puts copy `from`'s data in cluster `b`, so `from`'s IP allowlist decides the request
/// too, as a read of `from` from the caller's address (403, refused in `from`'s own log; `b`'s
/// list already admitted it), and a copy whose list differs from `b`'s needs admin on it, as
/// giving a branch a list of its own does: its data would otherwise reach `b`'s wider list.
async fn reset_source(c: &Control, caller: &Caller, ext: &Extensions, b: &SearchCluster, from: &SearchCluster) -> Result<(), ControlError> {
    use crate::audit::{Finished, Kept, Via};
    use search_es::xpack::security::audit::Outcome;
    let via = Via::of(ext, true);
    if !via.admitted(from) {
        let refused = filtered(&via, from);
        let route = "/v1/search/clusters/{id}/reset";
        crate::audit::record(c, &via, Kept::Live(from), Finished { method: "POST", route, path: route, action: None, outcome: Outcome::Refused, status: 403 }).await;
        return Err(refused);
    }
    if cidrs(&from.ip_allowlist) != cidrs(&b.ip_allowlist) && !may_admin(caller, ext, from).await {
        return Err(ControlError::Forbidden(format!(
            "{} has an IP allowlist other than {}'s: resetting {} to it needs admin on {} (as giving a branch a list of its own does)",
            from.name, b.name, b.name, from.name
        )));
    }
    Ok(())
}

/// `POST …/reset`'s action ([`crate::audit::ROUTES`]).
const RESET: &str = "cluster.reset";

/// A reset that didn't apply says how in its entry: pending (it applies at the next load) or
/// dropped.
fn reset_noted(e: ControlError) -> ControlError {
    if let ControlError::NotReset { pending, .. } = &e {
        crate::audit::note(RESET, Some(json!({ "reset": if *pending { "pending" } else { "dropped" } })));
    }
    e
}

/// A new cluster's first entry in its own log (naming the `parent` it is a branch of): who
/// made it, from where. With `in_parent`, the branch is an entry in its parent's log too:
/// `POST /v1/search/clusters` names no cluster in its path, so no [`audited`] call sees it.
async fn made(c: &Control, ext: &Extensions, route: &'static str, d: &SearchCluster, parent: Option<&SearchCluster>, in_parent: bool) {
    use crate::audit::{Finished, Kept, Via};
    use search_es::xpack::security::audit::Outcome;
    let finished = |action| Finished { method: "POST", route, path: route, action: Some(action), outcome: Outcome::Success, status: 200 };
    let via = Via::of(ext, false);
    via.note(crate::audit::CREATE, parent.map(|p| json!({ "parent": p.id })));
    crate::audit::record(c, &via, Kept::Live(d), finished(crate::audit::CREATE)).await;
    if let Some(p) = parent.filter(|_| in_parent) {
        let via = Via::of(ext, false);
        via.note(BRANCHED, Some(json!({ "branch": d.id, "branch_name": d.name })));
        crate::audit::record(c, &via, Kept::Live(p), finished(BRANCHED)).await;
    }
}

/// `POST …/branches`' action ([`crate::audit::ROUTES`]).
const BRANCHED: &str = "cluster.branch.create";

/// Forwards an API call to the owner of cluster `name` when that is another node of the fleet
/// (`None`: run it here).
async fn forward(c: &Control, name: &str, method: Method, path: &str, headers: &HeaderMap, body: bytes::Bytes) -> Option<Response> {
    let cluster = c.cluster_leases()?.cluster().clone();
    let node = match cluster.route_async(&crate::cluster::key(name)).await {
        Ok(roll_cluster::Route::Forward(n)) => n,
        _ => return None,
    };
    let mut r = axum::http::Request::builder().method(method).uri(path);
    for (k, v) in headers {
        r = r.header(k, v);
    }
    let mut req = r.body(Body::from(body)).ok()?;
    // What `Cluster::forward` carries for the request this node took: the owner takes the gate's
    // decision here (an MCP-only grant's tool call isn't refused there, nor a person asked twice)
    // and keeps it a call through roll's MCP server.
    if let Some(carried) = crate::audit::carried() {
        req.extensions_mut().extend(carried);
    }
    // The owner records it as this caller's, from the address they came from.
    if let Some(ip) = crate::audit::address() {
        req.extensions_mut().insert(roll_cluster::ClientAddr(ip.to_string()));
    }
    crate::audit::ran_elsewhere();
    Some(cluster.forward(&node, req, 0).await)
}

/// The node's versions, endpoint, defaults and pricing, and for the operator where its data is
/// and its node-wide figures (clusters loaded, the cache), which a person doesn't get.
async fn info(State(c): State<AppState>, caller: Caller) -> Json<Value> {
    let mut v = json!({
        "version": search_es::version::ES_VERSION,
        "opensearch_version": search_es::version::OPENSEARCH_VERSION,
        "lucene_version": search_es::version::LUCENE_VERSION,
        "region": c.cfg.region,
        "http": format!("{}:{}", c.cfg.public_host, c.cfg.http_port),
        "tls": c.cfg.tls,
        "domain": c.cfg.domain,
        "history_retention_s": c.cfg.history_retention.as_secs(),
        "history_max_s": c.history_max_s(),
        "backup_days": if c.cfg.default_repository.is_some() { c.cfg.default_backup_days } else { 0 },
        "deleted_retention_s": c.cfg.deleted_retention.as_secs(),
        "defaults": c.cfg.defaults,
        "pricing": c.cfg.pricing,
    });
    let caps = caller.caps(&c);
    if caps != Caps::NONE {
        // What the person may own (0: no cap), for "3 of 50 clusters".
        v["caps"] = json!({ "clusters": caps.clusters, "always_on": caps.always_on });
    }
    if caller.is_all() {
        let stats = c.data.stats();
        v["storage"] = json!(c.objects().description);
        v["loaded"] = json!(c.node.loaded().len());
        v["cache"] = json!({ "used_bytes": stats.cache.used, "budget_bytes": stats.cache.budget });
        // The reseal after a deployment-key rotation (docs/secrets.md, "Key rotation").
        match c.resealed() {
            Ok(r) => v["reseal"] = r,
            Err(e) => tracing::warn!(error = %e, "reading roll search's reseal failed"),
        }
    }
    Json(v)
}

#[derive(Serialize)]
struct BranchRef {
    id: String,
    name: String,
    parent_at: Option<i64>,
    created_at: i64,
}

#[derive(Serialize)]
struct ClusterView {
    #[serde(flatten)]
    cluster: SearchCluster,
    #[serde(flatten)]
    connection: Value,
    status: Value,
    /// Name of the parent (`parent_id` stays when the parent is deleted; this doesn't).
    parent_name: Option<String>,
    branches: Vec<BranchRef>,
    /// Its point-in-time window in effect, seconds (`history_s`, else the node's default).
    history_window_s: i64,
    /// The earliest moment it can be reset or branched to now (Unix seconds; `null`: it keeps no
    /// history).
    restorable_from: Option<i64>,
    /// Only when created or rotated.
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<String>,
}

async fn view(c: &Control, caller: &Caller, mut d: SearchCluster, with_password: bool) -> Result<ClusterView, ControlError> {
    // The catalog's figures are metering's (refreshed every `stats_interval` while loaded); a
    // cluster loaded here shows its live index and document counts. Stored bytes stay the
    // billed object-store figure.
    if let Some(l) = c.node.get_loaded(&d.name) {
        let f = crate::meter::engine_figures(&l.cluster);
        d.indices = f.indices as i64;
        if f.complete_for_display() {
            d.docs = f.docs as i64;
        }
    }
    // Only the branches and the parent the caller may see themselves.
    let branches = caller
        .keep(c.store.children(&d.id).await?, |c| c)
        .await
        .into_iter()
        .map(|b| BranchRef { id: b.id, name: b.name, parent_at: b.parent_at, created_at: b.created_at })
        .collect();
    let parent_name = match &d.parent_id {
        Some(p) => match c.store.get(p).await? {
            Some(p) if caller.sees(&p).await => Some(p.name),
            _ => None,
        },
        None => None,
    };
    // A parent the caller may not see (or one gone, for anyone but the operator) isn't named.
    if parent_name.is_none() && !caller.is_all() {
        d.parent_id = None;
    }
    let mut status = c.status(&d).await;
    // Which node of the fleet holds it is the operator's (and admins') to know.
    if !caller.is_all()
        && let Some(o) = status.as_object_mut()
    {
        o.remove("node");
    }
    Ok(ClusterView {
        connection: c.connection(&d),
        status,
        parent_name,
        branches,
        history_window_s: c.window_s(&d),
        restorable_from: c.restorable_from(&d, crate::control::now()),
        password: with_password.then(|| d.password.clone()),
        cluster: d,
    })
}

async fn views(c: &Control, caller: &Caller, list: Vec<SearchCluster>) -> Result<Vec<ClusterView>, ControlError> {
    let mut out = Vec::with_capacity(list.len());
    for d in list {
        out.push(view(c, caller, d, false).await?);
    }
    Ok(out)
}

#[derive(Deserialize)]
struct ListQuery {
    /// Recently deleted clusters instead, kept for restoring.
    #[serde(default)]
    deleted: bool,
}

async fn list(State(c): State<AppState>, caller: Caller, Query(q): Query<ListQuery>) -> Result<Response, ControlError> {
    if q.deleted {
        let mut deleted = match &caller {
            Caller::Person(u) => c.list_deleted(Some(u.as_str())).await?,
            _ => caller.keep(c.list_deleted(None).await?, |d| &d.cluster).await,
        };
        // A parent the caller may not see isn't named, as in a cluster's view.
        if !caller.is_all() {
            for d in &mut deleted {
                let Some(p) = d.cluster.parent_id.clone() else { continue };
                let seen = match c.store.get(&p).await? {
                    Some(p) => caller.sees(&p).await,
                    None => false,
                };
                if !seen {
                    d.cluster.parent_id = None;
                }
            }
        }
        return Ok(Json(deleted).into_response());
    }
    let list = match &caller {
        Caller::All => c.list().await?,
        Caller::Person(u) => c.store.list_owned(u).await?,
        Caller::Member(..) => caller.keep(c.list().await?, |c| c).await,
    };
    Ok(Json(views(&c, &caller, list).await?).into_response())
}

#[derive(Deserialize, Default)]
struct RestoreReq {
    /// Restore under this name instead of the one it had (that one is taken).
    name: Option<String>,
}

/// `POST /v1/search/clusters/{id}/restore`: a deleted cluster back as it was, within its window.
async fn restore(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, body: bytes::Bytes) -> ApiResult<ClusterView> {
    let r: RestoreReq = if body.iter().all(u8::is_ascii_whitespace) {
        RestoreReq::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))?
    };
    let d = c.restore(&id, r.name.as_deref(), caller.caps(&c)).await?;
    Ok(Json(view(&c, &caller, d, false).await?))
}

#[derive(Deserialize)]
struct CreateReq {
    name: String,
    /// Branch of this cluster (id or name)…
    parent: Option<String>,
    /// …as of this Unix second (default now).
    at: Option<i64>,
    #[serde(flatten)]
    opts: ClusterOptions,
}

async fn create(State(c): State<AppState>, caller: Caller, method: Method, headers: HeaderMap, ext: Extensions, body: bytes::Bytes) -> Result<Response, ControlError> {
    let mut r: CreateReq = serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))?;
    // A person's cluster is theirs as it's made. Made in a workspace project (`X-Roll-Project`),
    // the gate then makes the project its home, which hands it to the project (rolld's
    // `on_homed`: no owner, its maker counted for caps); were that to fail, it stays theirs,
    // never no one's.
    let d = match &r.parent {
        Some(p) => {
            // A branch is cut on the node holding the parent, which commits it first. It is the
            // parent owner's. Branching copies the parent's indices: it takes write there.
            let parent = caller.get_to(&c, p, roll_auth::scope::Action::Write).await?;
            // A copy of the parent's data: its IP allowlist decides who may make one, here and
            // again on the parent's owner, and a branch keeps the list unless they may change it.
            let via = crate::audit::Via::of(&ext, true);
            if !via.admitted(&parent) {
                let finished = crate::audit::Finished { method: "POST", route: "/v1/search/clusters", path: "/v1/search/clusters", action: Some(BRANCHED), outcome: search_es::xpack::security::audit::Outcome::Refused, status: 403 };
                crate::audit::record(&c, &via, crate::audit::Kept::Live(&parent), finished).await;
                return Err(filtered(&via, &parent));
            }
            branch_allowlist(&caller, &ext, &parent, &mut r.opts).await?;
            // A branch goes only in its parent's project (rolld puts it there): a project the
            // request names (the gate puts a create there too) must be that one, or another
            // project's members would reach a copy of this one's data.
            if let Some(roll_auth::InProject(named)) = ext.get::<roll_auth::InProject>()
                && c.home_of(&parent.id)?.as_deref() != Some(named.as_str())
            {
                return Err(ControlError::Invalid(format!("a branch of {} is made only in its parent's project: name that project in X-Roll-Project, or none", parent.name)));
            }
            // The owner gets the parent checked here by its id: a cluster that took its name in
            // between is never branched in its place.
            let mut forwarded: Value = serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))?;
            forwarded["parent"] = json!(parent.id);
            let forwarded = bytes::Bytes::from(serde_json::to_vec(&forwarded).map_err(|e| ControlError::Internal(e.into()))?);
            let mut headers = headers;
            headers.remove(axum::http::header::CONTENT_LENGTH);
            // The parent's owner hears who asks from where, as a call about one cluster does.
            let via = Arc::new(crate::audit::Via::of(&ext, false));
            if let Some(resp) = crate::audit::scope(via, forward(&c, &parent.name, method, "/v1/search/clusters", &headers, forwarded)).await {
                return Ok(resp);
            }
            let d = c.branch(&parent, &r.name, r.at, r.opts, caller.user(), caller.caps(&c)).await?;
            if !caller.is_all() {
                c.branched(&parent, &d).await?;
            }
            made(&c, &ext, "/v1/search/clusters", &d, Some(&parent), true).await;
            d
        }
        None if r.at.is_some() => return Err(ControlError::Invalid("at needs a parent".into())),
        None => {
            // The project the gate decided it by; the operator's request may name any.
            let project = match ext.get::<roll_auth::InProject>() {
                Some(roll_auth::InProject(p)) => Some(p.as_str()),
                None => headers.get("x-roll-project").filter(|_| caller.is_all()).and_then(|v| v.to_str().ok()),
            };
            let d = c.create_in(&r.name, r.opts, caller.user(), project, caller.caps(&c)).await?;
            made(&c, &ext, "/v1/search/clusters", &d, None, false).await;
            d
        }
    };
    Ok(Json(view(&c, &caller, d, true).await?).into_response())
}

/// `DELETE /v1/search/held-names/{name}`: a deleted cluster's name let go before its time. The
/// operator's: whoever takes it next gets what's still sent to it.
async fn free_name(State(c): State<AppState>, caller: Caller, Path(name): Path<String>) -> Result<StatusCode, ControlError> {
    if !caller.is_all() {
        return Err(ControlError::Forbidden("letting a deleted cluster's name go is the operator's".into()));
    }
    c.free_name(&name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn show(State(c): State<AppState>, caller: Caller, Path(id): Path<String>) -> ApiResult<ClusterView> {
    let d = c.get(&id).await?;
    Ok(Json(view(&c, &caller, d, false).await?))
}

async fn update(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, Json(o): Json<ClusterOptions>) -> ApiResult<ClusterView> {
    // What it sets, by name, for the audit log: the allowlist is an entry of its own, with the
    // list as it is kept (networks aren't secrets, and "to what?" is the next question). Every
    // field is named here: a new setting doesn't compile until it is.
    let ClusterOptions { flavor, idle_timeout_s, max_in_flight, max_body_mb, destructive_requires_name, ip_allowlist, cors, browser_per_minute, reindex_whitelist, protected, history_s, expires_at, backups, spend_cap_usd } = &o;
    let set: Vec<&str> = [
        ("flavor", flavor.is_some()),
        ("idle_timeout_s", idle_timeout_s.is_some()),
        ("max_in_flight", max_in_flight.is_some()),
        ("max_body_mb", max_body_mb.is_some()),
        ("destructive_requires_name", destructive_requires_name.is_some()),
        ("cors", cors.is_some()),
        ("browser_per_minute", browser_per_minute.is_some()),
        ("reindex_whitelist", reindex_whitelist.is_some()),
        ("protected", protected.is_some()),
        ("history_s", history_s.is_some()),
        ("expires_at", expires_at.is_some()),
        ("spend_cap_usd", spend_cap_usd.is_some()),
        // Refused on an update (create only); named so the entry says what was asked.
        ("backups", backups.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, given)| given.then_some(name))
    .collect();
    let allowlist = ip_allowlist.is_some();
    // The spend cap is money: from what to what goes in the entry of its own.
    let cap_was = match spend_cap_usd {
        Some(_) => Some(c.get(&id).await?.spend_cap_usd),
        None => None,
    };
    let d = c.update(&id, o, caller.caps(&c)).await?;
    if let Some(from) = cap_was {
        crate::audit::note(crate::audit::SPEND_CAP_SET, Some(json!({ "from": from, "to": d.spend_cap_usd, "reached": d.spend_capped_at.is_some() })));
    }
    if allowlist {
        crate::audit::note(crate::audit::ALLOWLIST_SET, Some(json!({ "ip_allowlist": d.ip_allowlist.iter().map(|r| r.cidr.as_str()).collect::<Vec<_>>() })));
    }
    if !set.is_empty() || !allowlist {
        crate::audit::note("cluster.settings.set", Some(json!({ "settings": set })));
    }
    Ok(Json(view(&c, &caller, d, false).await?))
}

async fn remove(State(c): State<AppState>, Path(id): Path<String>) -> Result<Response, ControlError> {
    let d = c.get(&id).await?;
    c.delete(&d.id).await?;
    Ok(Json(json!({ "deleted": d.id, "name": d.name })).into_response())
}

#[derive(Deserialize)]
struct BranchReq {
    name: String,
    /// Unix seconds; default now.
    at: Option<i64>,
    #[serde(flatten)]
    opts: ClusterOptions,
}

async fn branch(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, method: Method, headers: HeaderMap, ext: Extensions, body: bytes::Bytes) -> Result<Response, ControlError> {
    let mut r: BranchReq = serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))?;
    let parent = c.get(&id).await?;
    // The parent's IP allowlist already admitted the caller (`audited`).
    branch_allowlist(&caller, &ext, &parent, &mut r.opts).await?;
    if let Some(resp) = forward(&c, &parent.name, method, &format!("/v1/search/clusters/{id}/branches"), &headers, body.clone()).await {
        return Ok(resp);
    }
    let d = c.branch(&parent, &r.name, r.at, r.opts, caller.user(), caller.caps(&c)).await?;
    if !caller.is_all() {
        c.branched(&parent, &d).await?;
    }
    // The parent's entry is the route's (`audited`); the branch's own log starts with who made it.
    crate::audit::note(BRANCHED, Some(json!({ "branch": d.id, "branch_name": d.name })));
    made(&c, &ext, "/v1/search/clusters/{id}/branches", &d, Some(&parent), false).await;
    Ok(Json(view(&c, &caller, d, true).await?).into_response())
}

/// `POST …/reset`'s body: what the cluster is reset to, one of a copy of it (or another
/// branch), by id or name, and a moment (Unix seconds) inside its window.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetReq {
    from: Option<String>,
    at: Option<i64>,
}

/// Resets a cluster in place to a copy of it ([`Control::reset`]) or to a moment
/// ([`Control::reset_at`]). Its entry is the route's (`audited`), with what it was reset to and the
/// undo copy; the undo copy's own log starts with who made it.
async fn reset(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, body: bytes::Bytes) -> Result<Response, ControlError> {
    let r: ResetReq = serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid request: {e}")))?;
    let b = c.get(&id).await?;
    // On the cluster's owner already: `per_cluster` sends every per-cluster route there, and
    // `audited` asked the cluster's IP allowlist.
    let (d, undo) = match (r.from, r.at) {
        (Some(from), None) => {
            // The copy is one the caller may write, as branching it needs (the cluster's check
            // is the gate's); one it can't see is a 404.
            let from = match c.get(&from).await {
                Ok(f) if caller.may(&f, roll_auth::scope::Action::Write).await => f,
                Ok(f) if caller.sees(&f).await => return Err(ControlError::Forbidden(format!("resetting from {} needs write on it", f.name))),
                Ok(_) | Err(ControlError::NotFound(_)) => return Err(ControlError::NotFound(format!("no search cluster {from}"))),
                Err(e) => return Err(e),
            };
            reset_source(&c, &caller, &ext, &b, &from).await?;
            crate::audit::note(RESET, Some(json!({ "from": from.id, "from_name": from.name })));
            (c.reset(&b, &from).await.map_err(reset_noted)?, None)
        }
        // Its own data as it was: its own list, which already admitted the caller.
        (None, Some(at)) => {
            crate::audit::note(RESET, Some(json!({ "at": at })));
            let (d, undo) = c.reset_at(&b, at, caller.user(), caller.caps(&c)).await.map_err(reset_noted)?;
            crate::audit::note(RESET, Some(json!({ "undo": undo.id, "undo_name": undo.name })));
            made(&c, &ext, "/v1/search/clusters/{id}/reset", &undo, Some(&b), false).await;
            // A person's undo copy goes where any branch of theirs goes; one the hook can't place
            // there is deleted again (restorable), and the answer says so.
            let placed = match caller.is_all() {
                true => true,
                false => match c.branched(&b, &undo).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(cluster = b.name, error = %e, "a reset's undo copy couldn't be put in its cluster's project");
                        false
                    }
                },
            };
            (d, Some((undo, placed)))
        }
        _ => return Err(ControlError::Invalid("give one of from (a copy of the cluster) and at (Unix seconds inside its history window)".into())),
    };
    let mut v = serde_json::to_value(view(&c, &caller, d, false).await?).map_err(|e| ControlError::Internal(e.into()))?;
    v["reset"] = json!("applied");
    if let Some((u, placed)) = undo {
        v["undo"] = json!({ "id": u.id, "name": u.name, "expires_at": u.expires_at });
        if !placed {
            v["undo"]["deleted"] = json!(true);
            v["undo"]["note"] = json!("it couldn't be put in the cluster's project, so it was deleted: restore it by its id within the deleted-cluster window");
        }
    }
    Ok(Json(v).into_response())
}

async fn branches(State(c): State<AppState>, caller: Caller, Path(id): Path<String>) -> ApiResult<Vec<ClusterView>> {
    let p = c.get(&id).await?;
    let list = caller.keep(c.store.children(&p.id).await?, |c| c).await;
    Ok(Json(views(&c, &caller, list).await?))
}

/// `POST …/password`'s body (none: rotate and answer the new password).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasswordBody {
    /// Keep the password in roll secrets, as the caller writes it there, and answer without it.
    secret: Option<crate::secret_refs::StoreTo>,
    /// With `secret`: `false` stores the current password without rotating (the retry of a store
    /// that failed after its rotation). Default `true`.
    rotate: Option<bool>,
}

async fn rotate(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, body: bytes::Bytes) -> Result<Response, ControlError> {
    let body: PasswordBody = if body.iter().all(u8::is_ascii_whitespace) {
        PasswordBody { secret: None, rotate: None }
    } else {
        serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("invalid body: {e}")))?
    };
    let Some(to) = body.secret else {
        if body.rotate.is_some() {
            return Err(ControlError::Invalid("rotate is only for a password kept in roll secrets (with secret)".into()));
        }
        answers_credential(&ext, || format!("a new admin password of cluster {id}"))?;
        let d = c.rotate_password(&id).await?;
        return Ok(Json(view(&c, &caller, d, true).await?).into_response());
    };
    // Keeping it where the caller may reveal it is answering it: the same check as the plain
    // rotation, whether it rotates or stores the current one.
    answers_credential(&ext, || format!("the admin password of cluster {id}, kept in roll secrets"))?;
    let who = crate::secret_refs::Who::of(&ext);
    let (d, version) = c.store_password(&id, &who, &to, body.rotate.unwrap_or(true)).await?;
    let cluster = view(&c, &caller, d, false).await?;
    Ok(Json(json!({ "cluster": cluster, "stored": { "environment": to.environment, "path": to.path, "key": to.key, "version": version } })).into_response())
}

async fn unload(State(c): State<AppState>, Path(id): Path<String>, method: Method, headers: HeaderMap) -> Result<Response, ControlError> {
    let d = c.get(&id).await?;
    if let Some(resp) = forward(&c, &d.name, method, &format!("/v1/search/clusters/{id}/unload"), &headers, bytes::Bytes::new()).await {
        return Ok(resp);
    }
    Ok(Json(json!({ "unloaded": c.unload(&id).await? })).into_response())
}

async fn indices(State(c): State<AppState>, Path(id): Path<String>, method: Method, headers: HeaderMap) -> Result<Response, ControlError> {
    let d = c.get(&id).await?;
    if let Some(resp) = forward(&c, &d.name, method, &format!("/v1/search/clusters/{id}/indices"), &headers, bytes::Bytes::new()).await {
        return Ok(resp);
    }
    Ok(Json(c.indices(&id).await?).into_response())
}

/// The console request is read up to the cluster's own body limit (`max_body_mb`, like a
/// client talking to it directly) plus room for its JSON envelope, instead of axum's 2 MB
/// default: a body sent as a JSON string grows by its escapes. The cluster then enforces its
/// limit exactly, with Elasticsearch's 413.
async fn request(State(c): State<AppState>, Path(id): Path<String>, method: Method, headers: HeaderMap, ext: Extensions, body: Body) -> Result<Response, ControlError> {
    let cluster = c.get(&id).await?;
    // Charged to the node's body budget while it's read and handed on.
    let mut held = Reservation::none();
    let bytes = read_limited(body, console_limit(cluster.max_body_mb), declared(&headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    let r = ConsoleRequest::parse(&bytes)?;
    console_reveal(&cluster, &r, &ext)?;
    if let Some(resp) = forward(&c, &cluster.name, method, &format!("/v1/search/clusters/{id}/request"), &headers, bytes.clone()).await {
        return Ok(resp);
    }
    let send = r.body_in(&bytes)?;
    // A string body (NDJSON) was decoded into a copy of its own: charged before the read bytes go.
    if !bytes.as_ptr_range().contains(&send.as_ptr()) {
        c.node.body_budget().grow(&mut held, send.len()).map_err(|f| read_error(&cluster, ReadError::Busy(f)))?;
    }
    let (m, p, h) = (r.method.clone(), r.path.clone(), r.headers.clone());
    drop(r);
    drop(bytes);
    // The node charges what it runs from here.
    drop(held);
    // What the request was, for the audit log: its method and path, as the cluster's own
    // entries name a request (never its query string or body), then how the cluster answered.
    let named: String = p.trim().split('?').next().unwrap_or_default().chars().take(512).collect();
    crate::audit::note(CONSOLE, Some(json!({ "method": roll_net::said::method_name(&m.trim().to_ascii_uppercase()), "path": named })));
    match c.request(&cluster.id, &m, &p, h, send).await? {
        ConsoleAnswer::Whole(out) => {
            crate::audit::note(CONSOLE, Some(json!({ "answered": out.status })));
            Ok(Json(out).into_response())
        }
        // A streamed answer (server-sent events) goes on as the cluster sends it, with its status
        // and content type: the console's envelope would have to wait for its end.
        ConsoleAnswer::Stream { status, headers, body } => {
            crate::audit::note(CONSOLE, Some(json!({ "answered": status })));
            use futures::StreamExt;
            let body = body.take().map_or_else(Body::empty, |s| Body::from_stream(s.map(Ok::<_, std::convert::Infallible>)));
            let mut resp = Response::new(body);
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            if let Some(v) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).and_then(|(_, v)| axum::http::HeaderValue::from_str(v).ok()) {
                resp.headers_mut().insert(axum::http::header::CONTENT_TYPE, v);
            }
            resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            Ok(resp)
        }
    }
}

/// `POST …/request`'s action ([`crate::audit::ROUTES`]).
const CONSOLE: &str = "cluster.console.request";

/// The most a chat question's body may hold (the cluster bounds the question and its history).
const CHAT_MAX_BODY: usize = 1 << 20;

/// `POST /v1/search/clusters/{id}/chat/{profile}`: the cluster's `/_roll/chat/{profile}/_answer`
/// (docs/search/rag.md) as its owner, its JSON answer or, with `"stream": true`, its server-sent
/// events as they come. `roll search chat` and the `search_chat` MCP tool call it.
async fn chat_answer(State(c): State<AppState>, Path((id, profile)): Path<(String, String)>, method: Method, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
    if profile.is_empty() || profile.len() > 128 || !profile.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')) {
        return Err(ControlError::Invalid(format!("invalid chat profile name [{profile}]")));
    }
    let cluster = c.get(&id).await?;
    let mut held = Reservation::none();
    let bytes = read_limited(body, CHAT_MAX_BODY, declared(&headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    if serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_err() {
        return Err(ControlError::Invalid("the body isn't JSON: {\"question\": …}".into()));
    }
    if let Some(resp) = forward(&c, &cluster.name, method, &format!("/v1/search/clusters/{id}/chat/{profile}"), &headers, bytes.clone()).await {
        return Ok(resp);
    }
    drop(held);
    match c.request(&cluster.id, "POST", &format!("/_roll/chat/{profile}/_answer"), Vec::new(), bytes).await? {
        ConsoleAnswer::Whole(out) => {
            let status = StatusCode::from_u16(out.status).unwrap_or(StatusCode::BAD_GATEWAY);
            Ok((status, [(axum::http::header::CONTENT_TYPE, "application/json")], out.body).into_response())
        }
        ConsoleAnswer::Stream { status, body, .. } => {
            use futures::StreamExt;
            let body = body.take().map_or_else(Body::empty, |s| Body::from_stream(s.map(Ok::<_, std::convert::Infallible>)));
            let mut resp = Response::new(body);
            *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            resp.headers_mut().insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/event-stream"));
            resp.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            Ok(resp)
        }
    }
}

/// A grant's console request whose routed API answers or sets a credential (a new API key, a
/// connector's secrets, a user's password) needs `reveal` on the cluster too, as `POST …/keys`
/// does: the gate says whether the grant has it on this cluster (the catalogue row's `capable`,
/// `roll_auth::Capable`; docs/permissions.md). The operator and people on their own clusters
/// carry no grant.
fn console_reveal(cluster: &SearchCluster, r: &ConsoleRequest, ext: &Extensions) -> Result<(), ControlError> {
    if roll_auth::Grant::on(ext).is_none() || !r.handles_credentials(cluster) {
        return Ok(());
    }
    match ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Reveal)) {
        true => Ok(()),
        // An approval is the gate's to ask for, before the request reaches a product: a rule
        // that would ask for reveal isn't asked here (docs/permissions.md).
        false => Err(ControlError::Forbidden(format!(
            "{} {} answers or sets a credential: it needs reveal allowed on cluster {} (a rule that asks for reveal isn't asked here; use POST …/keys, or a token that may reveal)",
            r.method.trim(),
            r.path.trim(),
            cluster.name
        ))),
    }
}

/// A grant's request whose answer is a credential: it needs `reveal` on the cluster, which the gate
/// says through `Capable` when the row asks something else first (an `admin` key, a new admin
/// password: `admin`). The operator and people on their own clusters by session carry their grant
/// with every action; the operator's own requests carry none.
fn answers_credential(ext: &Extensions, what: impl FnOnce() -> String) -> Result<(), ControlError> {
    if roll_auth::Grant::on(ext).is_none() || ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Reveal)) {
        return Ok(());
    }
    Err(ControlError::Forbidden(format!("{} is a credential: it needs reveal allowed on the cluster too (a rule that asks for reveal isn't asked here)", what())))
}

/// Why a body wasn't read ([`read_limited`]).
#[derive(Debug, PartialEq)]
enum ReadError {
    Failed(String),
    /// Longer than the limit.
    TooLarge,
    /// The node's body budget is full.
    Busy(Full),
}

/// The request's `Content-Length`, when it gives one.
fn declared(headers: &HeaderMap) -> Option<usize> {
    headers.get(axum::http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok())
}

fn read_error(cluster: &SearchCluster, e: ReadError) -> ControlError {
    match e {
        ReadError::Failed(e) => ControlError::Invalid(format!("reading the request failed: {e}")),
        ReadError::TooLarge => ControlError::TooLarge(format!("the request is larger than cluster {}'s body limit allows ({} MiB, max_body_mb)", cluster.name, cluster.max_body_mb)),
        ReadError::Busy(f) => ControlError::Busy(format!("request bodies in flight on this node are at its limit ({} of {} bytes): retry", f.used, f.limit)),
    }
}

/// Bytes past the limit read (and dropped) before answering 413, and for how long.
const DRAIN_BYTES: usize = 64 << 20;
const DRAIN_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// Reads `body` up to `limit` bytes, charging the buffer it keeps (its capacity, not just its
/// length) to `budget` in `held` as it grows; `TooLarge` when it is longer. A `declared` length
/// within the limit sizes the buffer exactly up front. An oversized body is still read to its end (dropping
/// the rest, within [`DRAIN_BYTES`] and [`DRAIN_FOR`]) before the 413 goes out: answering while
/// the client is still uploading closes the connection under it, and the client then sees a
/// reset instead of the reason.
async fn read_limited(body: Body, limit: usize, declared: Option<usize>, budget: &Arc<ByteBudget>, held: &mut Reservation) -> Result<bytes::Bytes, ReadError> {
    use http_body_util::BodyExt;
    let mut body = body;
    let mut buf = bytes::BytesMut::new();
    if let Some(n) = declared.filter(|n| *n <= limit) {
        budget.grow(held, n).map_err(ReadError::Busy)?;
        buf.reserve(n);
    }
    let mut over = 0usize;
    let deadline = tokio::time::Instant::now() + DRAIN_FOR;
    loop {
        let frame = if over == 0 {
            body.frame().await
        } else {
            match tokio::time::timeout_at(deadline, body.frame()).await {
                Ok(f) => f,
                Err(_) => return Err(ReadError::TooLarge),
            }
        };
        let Some(frame) = frame else { break };
        let frame = frame.map_err(|e| ReadError::Failed(e.to_string()))?;
        let Ok(data) = frame.into_data() else { continue };
        if over == 0 && buf.len() + data.len() <= limit {
            if buf.capacity() - buf.len() < data.len() {
                buf.reserve(data.len());
                // `held` is what the buffer held before: its growth is charged.
                budget.grow(held, buf.capacity().saturating_sub(held.bytes())).map_err(ReadError::Busy)?;
            }
            buf.extend_from_slice(&data);
            continue;
        }
        if over == 0 {
            buf = bytes::BytesMut::new();
            *held = Reservation::none();
        }
        over += data.len();
        if over > DRAIN_BYTES {
            return Err(ReadError::TooLarge);
        }
    }
    if over > 0 { Err(ReadError::TooLarge) } else { Ok(buf.freeze()) }
}

/// Bytes of a console request for a cluster whose bodies may be `max_body_mb` MiB: twice that
/// (escaped quotes and newlines double in a JSON string) plus 1 MiB for the rest.
pub fn console_limit(max_body_mb: i64) -> usize {
    ((max_body_mb.max(1) as usize) << 21).saturating_add(1 << 20)
}

// --- per index: one route per Elasticsearch operation, so the cluster and index are in the
// path (roll's permission catalogue classifies requests by route and method). Each answers
// with Elasticsearch's own status and body; query strings (`refresh`, `routing`, `size`, …)
// pass through.

/// What a per-index route sends: Elasticsearch's method and path under the index, and the
/// kind of body it takes.
#[derive(Clone, Copy, PartialEq)]
enum EsBody {
    None,
    Json,
    Ndjson,
}

/// An index (or, for reads, an index expression: `logs-*`, `a,b`) as a path segment.
fn index_segment(index: &str, read: bool) -> Result<String, ControlError> {
    let bad = index.is_empty() || index.starts_with('_') || index.contains('/') || (!read && (index.contains(',') || index.contains('*')));
    if bad {
        return Err(ControlError::Invalid(format!("invalid index name [{index}]")));
    }
    Ok(urlencoding::encode(index).into_owned())
}

#[allow(clippy::too_many_arguments)]
async fn es_route(c: &Control, id: &str, method: Method, api_path: String, es_method: &str, es_path: String, scope: Option<&str>, query: Option<&str>, headers: &HeaderMap, body: Body, kind: EsBody) -> Result<Response, ControlError> {
    let cluster = c.get(id).await?;
    let mut held = Reservation::none();
    let bytes = match kind {
        EsBody::None => bytes::Bytes::new(),
        _ => read_limited(body, (cluster.max_body_mb.max(1) as usize) << 20, declared(headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?,
    };
    if kind == EsBody::Json && !bytes.is_empty() && serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_err() {
        return Err(ControlError::Invalid("the body isn't JSON".into()));
    }
    let q = query.map(|q| format!("?{q}")).unwrap_or_default();
    if let Some(resp) = forward(c, &cluster.name, method, &format!("{api_path}{q}"), headers, bytes.clone()).await {
        return Ok(resp);
    }
    let ct = match kind {
        EsBody::Ndjson => Some("application/x-ndjson"),
        _ => Some("application/json"),
    };
    // The node charges what it runs from here.
    drop(held);
    let (status, ct, body) = c.es(&cluster.id, es_method, &format!("{es_path}{q}"), scope, ct, bytes).await?;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    Ok((status, [(axum::http::header::CONTENT_TYPE, ct)], body).into_response())
}

fn api_index_path(id: &str, index: &str, rest: &str) -> String {
    format!("/v1/search/clusters/{}/indices/{}{rest}", urlencoding::encode(id), urlencoding::encode(index))
}

macro_rules! index_route {
    ($name:ident, $es_method:literal, $rest:literal, $es_rest:literal, $read:expr, $kind:expr) => {
        async fn $name(State(c): State<AppState>, Path((id, index)): Path<(String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
            let seg = index_segment(&index, $read)?;
            es_route(&c, &id, method, api_index_path(&id, &index, $rest), $es_method, format!("/{seg}{}", $es_rest), Some(index.as_str()), uri.query(), &headers, body, $kind).await
        }
    };
}

index_route!(index_get, "GET", "", "", true, EsBody::None);
index_route!(index_create, "PUT", "", "", false, EsBody::Json);
index_route!(index_delete, "DELETE", "", "", false, EsBody::None);
index_route!(index_mapping, "PUT", "/mapping", "/_mapping", false, EsBody::Json);
index_route!(index_mapping_get, "GET", "/mapping", "/_mapping", true, EsBody::None);
index_route!(index_settings, "GET", "/settings", "/_settings", true, EsBody::None);
// The engine refuses what nobody may set through `_settings` (private, internal and managed
// settings) to this route as to any client; the index scope keeps it to the one index.
index_route!(index_settings_put, "PUT", "/settings", "/_settings", false, EsBody::Json);
index_route!(index_refresh, "POST", "/refresh", "/_refresh", true, EsBody::None);
index_route!(index_analyze, "POST", "/analyze", "/_analyze", false, EsBody::Json);
index_route!(index_search, "POST", "/search", "/_search", true, EsBody::Json);
index_route!(doc_create, "POST", "/docs", "/_doc", false, EsBody::Json);
index_route!(index_bulk, "POST", "/bulk", "/_bulk", false, EsBody::Ndjson);
index_route!(index_delete_by_query, "POST", "/delete_by_query", "/_delete_by_query", true, EsBody::Json);

// --- ES|QL, read-only: Elasticsearch's synchronous `POST /_query`, its body's query fields only.
// Nothing is kept (no async query, no stored result), and ES|QL has no command that writes. A
// query names its own indices, so the route bounds nothing by a path: the engine checks every
// index the query reads (`FROM` and its `METADATA`, `LOOKUP JOIN`, an `ENRICH` policy's sources)
// against the principal it runs as, scoped to the indices the caller's grant reaches.

/// What an ES|QL route's body may say: a synchronous query's fields.
const ESQL_FIELDS: &[&str] = &["query", "params", "columnar", "filter", "locale"];

/// The query parameters it passes on: how the answer is written.
const ESQL_PARAMS: &[&str] = &["format", "delimiter", "drop_null_columns"];

/// `POST /v1/search/clusters/{id}/esql`: as the indices the gate's decision reaches
/// (`roll_auth::IndexScope`: the token's index patterns, or every index for one reaching the whole
/// cluster). The operator's, with no grant, runs as the cluster's own.
async fn esql(State(c): State<AppState>, Path(id): Path<String>, method: Method, uri: axum::http::Uri, headers: HeaderMap, ext: Extensions, body: Body) -> Result<Response, ControlError> {
    let scope = index_scope(&ext, "*")?;
    let api_path = format!("/v1/search/clusters/{}/esql", urlencoding::encode(&id));
    esql_route(&c, &id, method, api_path, scope, uri.query(), &headers, body).await
}

/// The indices a `filters_index` route reaches (`roll_auth::IndexScope`): the grant's index
/// patterns, `whole` for one reaching the whole cluster, `None` for the operator's request with no
/// grant (the cluster's own). A grant or a person without the gate's decision is refused.
fn index_scope(ext: &Extensions, whole: &str) -> Result<Option<String>, ControlError> {
    match roll_auth::IndexScope::on(ext) {
        None if matches!(Caller::of(ext), Caller::All) && roll_auth::Grant::on(ext).is_none() => Ok(None),
        None => Err(ControlError::Forbidden("this route runs only for the operator or a grant the gate decided".into())),
        Some(roll_auth::IndexScope(None)) => Ok(Some(whole.to_string())),
        Some(roll_auth::IndexScope(Some(p))) if p.is_empty() => Err(ControlError::Forbidden("the grant reaches no index of this cluster".into())),
        Some(roll_auth::IndexScope(Some(p))) => Ok(Some(p.join(","))),
    }
}

/// `POST /v1/search/clusters/{id}/indices/{index}/esql`: as the path's indices (the gate decided
/// the grant reaches them), whatever the query names.
async fn index_esql(State(c): State<AppState>, Path((id, index)): Path<(String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
    index_segment(&index, true)?;
    let api_path = api_index_path(&id, &index, "/esql");
    esql_route(&c, &id, method, api_path, Some(index), uri.query(), &headers, body).await
}

#[allow(clippy::too_many_arguments)]
async fn esql_route(c: &Control, id: &str, method: Method, api_path: String, scope: Option<String>, query: Option<&str>, headers: &HeaderMap, body: Body) -> Result<Response, ControlError> {
    let cluster = c.get(id).await?;
    if cluster.flavor == "opensearch" {
        return Err(ControlError::Invalid("ES|QL is Elasticsearch's: an OpenSearch-flavor cluster has no `_query` (use PPL through the console)".into()));
    }
    let mut held = Reservation::none();
    let bytes = read_limited(body, (cluster.max_body_mb.max(1) as usize) << 20, declared(headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    let Ok(serde_json::Value::Object(mut given)) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Err(ControlError::Invalid("the body must be a JSON object with `query`".into()));
    };
    if let Some(k) = given.keys().find(|k| !ESQL_FIELDS.contains(&k.as_str())) {
        return Err(ControlError::Invalid(format!("unknown field [{k}]: an ES|QL query takes {}", ESQL_FIELDS.join(", "))));
    }
    if !given.get("query").is_some_and(serde_json::Value::is_string) {
        return Err(ControlError::Invalid("`query` (a string) is required".into()));
    }
    let q = match query.filter(|q| !q.is_empty()) {
        Some(qs) => {
            for pair in qs.split('&').filter(|p| !p.is_empty()) {
                let raw = pair.split('=').next().unwrap_or_default();
                let k = urlencoding::decode(raw).map(|k| k.into_owned()).unwrap_or_else(|_| raw.to_string());
                if !ESQL_PARAMS.contains(&k.as_str()) {
                    return Err(ControlError::Invalid(format!("unknown parameter [{k}]: an ES|QL query takes {}", ESQL_PARAMS.join(", "))));
                }
            }
            format!("?{qs}")
        }
        None => String::new(),
    };
    if let Some(resp) = forward(c, &cluster.name, method, &format!("{api_path}{q}"), headers, bytes.clone()).await {
        return Ok(resp);
    }
    given.retain(|k, _| ESQL_FIELDS.contains(&k.as_str()));
    let body = bytes::Bytes::from(serde_json::to_vec(&serde_json::Value::Object(given)).unwrap_or_default());
    // The node charges what it runs from here.
    drop(held);
    let (status, ct, body) = c.es(&cluster.id, "POST", &format!("/_query{q}"), scope.as_deref(), Some("application/json"), body).await?;
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    Ok((status, [(axum::http::header::CONTENT_TYPE, ct)], body).into_response())
}

/// `POST …/indices/{index}/evaluate`: one or two search configurations scored against a judgment
/// list by the cluster's `_rank_eval` on that index, run as the index's routes run (the owner
/// narrowed to the index), and compared query by query ([`crate::evaluate`]). A configuration the
/// cluster refuses answers the cluster's own error.
///
/// A stored list (`judgments_list`) is read from its own index, so the caller's decision must
/// reach that index too ([`roll_auth::OtherIndex`]): a token limited to some indices passes its
/// judgments inline or is granted the list's index as well.
async fn index_evaluate(State(c): State<AppState>, Path((id, index)): Path<(String, String)>, headers: HeaderMap, ext: Extensions, body: Body) -> Result<Response, ControlError> {
    let seg = index_segment(&index, true)?;
    let cluster = c.get(&id).await?;
    let mut held = Reservation::none();
    let bytes = read_limited(body, (cluster.max_body_mb.max(1) as usize) << 20, declared(&headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    let mut spec = crate::evaluate::parse(&bytes).map_err(ControlError::Invalid)?;
    drop(held);
    if let Some(name) = spec.list.clone() {
        let list_index = crate::judgments::index_name(&name).map_err(ControlError::Invalid)?;
        if !roll_auth::OtherIndex::reaches(&ext, &list_index, roll_auth::scope::Action::Read) {
            return Err(ControlError::Forbidden(format!("this grant doesn't read [{list_index}], the judgment list's index: pass the judgments inline, or allow read on it too (a rule that asks doesn't ask here: it refuses)")));
        }
        spec.judgments = c.judgment_list(&id, &name).await?.1;
        if spec.judgments.is_empty() {
            return Err(ControlError::Invalid(format!("judgment list [{name}] judges no queries")));
        }
    }
    // A Workbench list lives in the plugin's store: the caller's decision must reach it too.
    if let Some(jid) = spec.workbench.clone() {
        let store = crate::judgments::WORKBENCH_INDEX;
        if !roll_auth::OtherIndex::reaches(&ext, store, roll_auth::scope::Action::Read) {
            return Err(ControlError::Forbidden(format!("this grant doesn't read [{store}], where the Workbench keeps judgment lists: pass the judgments inline, or grant read on it too")));
        }
        (spec.judgments, spec.skipped) = c.workbench_list(&id, &jid).await?;
        if spec.judgments.is_empty() {
            return Err(ControlError::Invalid(format!("Workbench judgment list [{jid}] judges no queries")));
        }
    }
    crate::evaluate::check_ratings_name(&spec, &index).map_err(ControlError::Invalid)?;
    let mut answers = Vec::with_capacity(spec.configurations.len());
    for conf in &spec.configurations {
        let body = match &conf.application {
            None => crate::evaluate::rank_eval_body(&spec, conf, &index),
            Some(app) => match evaluate_application(&c, &id, &index, &spec, conf, &app.name).await? {
                Ok(body) => body,
                Err(refused) => return Ok(refused),
            },
        };
        let req = serde_json::to_vec(&body).unwrap_or_default();
        let (status, ct, out) = c.es(&id, "POST", &format!("/{seg}/_rank_eval"), Some(index.as_str()), Some("application/json"), bytes::Bytes::from(req)).await?;
        if status != 200 {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            return Ok((code, [(axum::http::header::CONTENT_TYPE, ct)], out).into_response());
        }
        answers.push(serde_json::from_slice::<Value>(&out).map_err(|e| ControlError::Internal(anyhow::anyhow!("rank_eval answered no JSON: {e}")))?);
    }
    Ok(Json(crate::evaluate::answer(&spec, &answers)).into_response())
}

/// `GET …/judgments`: the cluster's judgment lists ([`crate::judgments`]), those whose index the
/// grant reaches (`roll_auth::IndexScope`).
async fn judgment_lists(State(c): State<AppState>, Path(id): Path<String>, ext: Extensions) -> ApiResult<Value> {
    let scope = index_scope(&ext, &crate::judgments::all_lists())?;
    Ok(Json(c.judgment_lists(&id, scope.as_deref()).await?))
}

/// `GET …/judgments/{name}`: how the list was built and its judged queries, in `evaluate`'s shape.
async fn judgment_list_get(State(c): State<AppState>, Path((id, name)): Path<(String, String)>) -> ApiResult<Value> {
    let (meta, judgments) = c.judgment_list(&id, &name).await?;
    Ok(Json(json!({ "name": name, "index": crate::judgments::index_name(&name).unwrap_or_default(), "meta": meta, "judgments": crate::judgments::judgments_json(&judgments) })))
}

/// `PUT …/judgments/{name}`: makes or replaces list `name` with the judged queries given
/// (`{judgments, source?}`, `evaluate`'s shape).
async fn judgment_list_put(State(c): State<AppState>, Path((id, name)): Path<(String, String)>, headers: HeaderMap, body: Body) -> ApiResult<Value> {
    crate::judgments::index_name(&name).map_err(ControlError::Invalid)?;
    let cluster = c.get(&id).await?;
    let mut held = Reservation::none();
    let bytes = read_limited(body, (cluster.max_body_mb.max(1) as usize) << 20, declared(&headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    let (judgments, source) = crate::judgments::parse_put(&bytes).map_err(ControlError::Invalid)?;
    drop(held);
    let ratings = crate::judgments::flatten(&judgments);
    Ok(Json(c.put_judgment_list(&id, &name, &ratings, &source, serde_json::Map::new()).await?))
}

/// `POST …/judgments/{name}/_from_clicks`: makes or replaces list `name` from an index's click
/// analytics (`{index, min_searches?, max_rank?, days?}`, [`crate::judgments::coec`]).
///
/// The gate decided the list's index; the clicks are the body's index's, so the caller's decision
/// must read that index too ([`roll_auth::OtherIndex`]).
async fn judgment_list_from_clicks(State(c): State<AppState>, Path((id, name)): Path<(String, String)>, ext: Extensions, body: bytes::Bytes) -> ApiResult<Value> {
    let p = crate::judgments::parse_from_clicks(&body).map_err(ControlError::Invalid)?;
    if !roll_auth::OtherIndex::reaches(&ext, &p.index, roll_auth::scope::Action::Read) {
        return Err(ControlError::Forbidden(format!("this grant doesn't read [{}], whose clicks the list is built from: allow read on it too (a rule that asks doesn't ask here: it refuses)", p.index)));
    }
    Ok(Json(c.judgments_from_clicks(&id, &name, &p).await?))
}

/// `DELETE …/judgments/{name}`: the list's index goes.
async fn judgment_list_delete(State(c): State<AppState>, Path((id, name)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.delete_judgment_list(&id, &name).await?))
}

/// An application's configuration as `_rank_eval` takes it: each judged query rendered by the
/// application's own `_render_query` (its dictionary and defaults, a variant's params over them),
/// at most 8 at a time. It evaluates on the application's own name (its alias), so the caller's
/// read of that name is what covers it. A rendering the cluster refuses is the answer (`Err`).
async fn evaluate_application(c: &Control, id: &str, index: &str, spec: &crate::evaluate::Spec, conf: &crate::evaluate::Configuration, app: &str) -> Result<Result<Value, Response>, ControlError> {
    use futures::StreamExt;
    if index != app {
        return Err(ControlError::Invalid(format!("an application's configuration evaluates on the application's own name: …/indices/{app}/evaluate")));
    }
    let base = format!("/_application/search_application/{}", urlencoding::encode(app));
    let passthrough = |status: u16, ct: String, out: bytes::Bytes| (StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), [(axum::http::header::CONTENT_TYPE, ct)], out).into_response();
    let (status, ct, out) = c.es(id, "GET", &base, None, None, bytes::Bytes::new()).await?;
    if status != 200 {
        return Ok(Err(passthrough(status, ct, out)));
    }
    let stored: Value = serde_json::from_slice(&out).map_err(|e| ControlError::Internal(anyhow::anyhow!("the application answered no JSON: {e}")))?;
    // Hits come back under the application's indices' own names: a rating without an `_index` is
    // about its one index, and needs one when it searches several.
    let indices: Vec<&str> = stored["indices"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let unnamed = spec.judgments.iter().any(|j| j.ratings.iter().any(|r| r.0.is_empty()));
    let default_index = match indices.as_slice() {
        [one] => one.to_string(),
        _ if unnamed => return Err(ControlError::Invalid(format!("[{app}] searches {} indices: each rating names its document's [_index]", indices.len()))),
        _ => String::new(),
    };
    let params: Vec<_> = spec.judgments.iter().map(|j| crate::evaluate::application_params(conf, &stored, &j.query)).collect::<Result<_, _>>().map_err(ControlError::Invalid)?;
    let render = format!("{base}/_render_query");
    let rendered: Vec<_> = futures::stream::iter(params)
        .map(|p| {
            let body = bytes::Bytes::from(serde_json::to_vec(&json!({ "params": p })).unwrap_or_default());
            c.es(id, "POST", &render, None, Some("application/json"), body)
        })
        .buffered(8)
        .collect()
        .await;
    let mut bodies = Vec::with_capacity(rendered.len());
    for r in rendered {
        let (status, ct, out) = r?;
        if status != 200 {
            return Ok(Err(passthrough(status, ct, out)));
        }
        bodies.push(serde_json::from_slice::<Value>(&out).map_err(|e| ControlError::Internal(anyhow::anyhow!("_render_query answered no JSON: {e}")))?);
    }
    Ok(Ok(crate::evaluate::rank_eval_rendered(spec, bodies, &default_index)))
}

/// What `…/update_by_query`'s body may hold: `_update_by_query`'s own, plus `slices` (Elasticsearch
/// takes it in the URL; it's moved there).
const UPDATE_BY_QUERY_FIELDS: &[&str] = &["query", "script", "max_docs", "conflicts", "slices"];
/// And its query string's: running it in the background, and pacing it.
const UPDATE_BY_QUERY_PARAMS: &[&str] = &["wait_for_completion", "refresh", "requests_per_second", "scroll_size", "timeout", "slices"];

/// A query string's pairs, decoded (`+` a space).
fn query_pairs(q: Option<&str>) -> Vec<(String, String)> {
    let decode = |t: &str| urlencoding::decode(&t.replace('+', " ")).map(|c| c.into_owned()).unwrap_or_else(|_| t.to_string());
    q.unwrap_or_default().split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (decode(k), decode(v))).collect()
}

/// `…/update_by_query`'s body and query string as the cluster's `_update_by_query` takes them:
/// the body's fields checked (an unknown one is a 400) and `slices` moved to the query string;
/// the query string's parameters checked too. `slices` is a positive number or `auto`; how many
/// an index allows (`index.max_slices_per_scroll`) is the engine's to refuse, as for any client.
fn update_by_query_request(body: &[u8], query: Option<&str>) -> Result<(bytes::Bytes, String), ControlError> {
    let mut params = query_pairs(query);
    if let Some((k, _)) = params.iter().find(|(k, _)| !UPDATE_BY_QUERY_PARAMS.contains(&k.as_str())) {
        return Err(ControlError::Invalid(format!("update_by_query takes no parameter [{k}] (it takes {})", UPDATE_BY_QUERY_PARAMS.join(", "))));
    }
    let mut doc = match body.iter().all(u8::is_ascii_whitespace) {
        true => serde_json::Map::new(),
        false => match serde_json::from_slice::<Value>(body) {
            Ok(Value::Object(m)) => m,
            _ => return Err(ControlError::Invalid("the body is a JSON object: query, script, max_docs, conflicts and slices, each optional".into())),
        },
    };
    if let Some(k) = doc.keys().find(|k| !UPDATE_BY_QUERY_FIELDS.contains(&k.as_str())) {
        return Err(ControlError::Invalid(format!("update_by_query's body has no field [{k}] (it takes {})", UPDATE_BY_QUERY_FIELDS.join(", "))));
    }
    if let Some(s) = doc.remove("slices") {
        if params.iter().any(|(k, _)| k == "slices") {
            return Err(ControlError::Invalid("[slices] is given twice: in the body and in the query string".into()));
        }
        let s = match &s {
            Value::Number(n) if n.as_u64().is_some_and(|n| n >= 1) => n.to_string(),
            Value::String(a) if a == "auto" => a.clone(),
            other => return Err(ControlError::Invalid(format!("[slices] is a positive number or \"auto\", not {other}"))),
        };
        params.push(("slices".into(), s));
    }
    let query = params.iter().map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))).collect::<Vec<_>>().join("&");
    let body = if doc.is_empty() { bytes::Bytes::new() } else { bytes::Bytes::from(serde_json::to_vec(&Value::Object(doc)).unwrap_or_default()) };
    Ok((body, query))
}

/// `POST …/indices/{index}/update_by_query`: the cluster's `_update_by_query` on that one index, a
/// literal name (no wildcard, list or date math), run as the index's routes run (the owner
/// narrowed to the index). With no script each document is indexed again as it is, so a field
/// added since (a `semantic_text` fed by `copy_to`) is filled and embedded, through the cluster's
/// pipelines, inference and limits as any write. `wait_for_completion=false` answers 202 with the
/// task, which `GET …/tasks/{task}` follows.
async fn index_update_by_query(State(c): State<AppState>, Path((id, index)): Path<(String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
    if index.contains(['<', '>']) || index.starts_with(['-', '+']) {
        return Err(ControlError::Invalid(format!("invalid index name [{index}]: update_by_query takes one index by its name")));
    }
    let seg = index_segment(&index, false)?;
    let cluster = c.get(&id).await?;
    let mut held = Reservation::none();
    let bytes = read_limited(body, (cluster.max_body_mb.max(1) as usize) << 20, declared(&headers), c.node.body_budget(), &mut held).await.map_err(|e| read_error(&cluster, e))?;
    let (bytes, query) = update_by_query_request(&bytes, uri.query())?;
    drop(held);
    let background = query_pairs(Some(&query)).iter().any(|(k, v)| k == "wait_for_completion" && v == "false");
    let mut headers = headers;
    headers.remove(axum::http::header::CONTENT_LENGTH);
    let q = (!query.is_empty()).then_some(query.as_str());
    let mut resp = es_route(&c, &id, method, api_index_path(&id, &index, "/update_by_query"), "POST", format!("/{seg}/_update_by_query"), Some(index.as_str()), q, &headers, Body::from(bytes), EsBody::Json).await?;
    // Started in the background: accepted, its task to follow.
    if background && resp.status() == StatusCode::OK {
        *resp.status_mut() = StatusCode::ACCEPTED;
    }
    Ok(resp)
}

/// `GET /v1/search/clusters/{id}/tasks/{task}`: `_tasks/{task}`, a task's status, and its result
/// once it's done (`completed`, `response` or `error`). Its query string takes
/// `wait_for_completion` and `timeout`.
async fn cluster_task(State(c): State<AppState>, Path((id, task)): Path<(String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap) -> Result<Response, ControlError> {
    let valid = task.split_once(':').is_some_and(|(node, n)| !node.is_empty() && node.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if !valid {
        return Err(ControlError::Invalid(format!("invalid task id [{task}]: it is <node>:<number>")));
    }
    for (k, _) in query_pairs(uri.query()) {
        if !["wait_for_completion", "timeout"].contains(&k.as_str()) {
            return Err(ControlError::Invalid(format!("a task's route takes no parameter [{k}] (it takes wait_for_completion and timeout)")));
        }
    }
    let api_path = format!("/v1/search/clusters/{}/tasks/{}", urlencoding::encode(&id), urlencoding::encode(&task));
    es_route(&c, &id, method, api_path, "GET", format!("/_tasks/{}", urlencoding::encode(&task)), None, uri.query(), &headers, Body::empty(), EsBody::None).await
}

/// One document's route: `…/indices/{index}/<rest>/{doc}` to `/{index}/<es_rest>/{doc}`.
macro_rules! doc_route {
    ($name:ident, $es_method:literal, $rest:literal, $es_rest:literal, $kind:expr) => {
        async fn $name(State(c): State<AppState>, Path((id, index, doc)): Path<(String, String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
            let seg = index_segment(&index, false)?;
            let d = urlencoding::encode(&doc).into_owned();
            es_route(&c, &id, method, api_index_path(&id, &index, &format!("/{}/{d}", $rest)), $es_method, format!("/{seg}/{}/{d}", $es_rest), Some(index.as_str()), uri.query(), &headers, body, $kind).await
        }
    };
}

doc_route!(doc_get, "GET", "docs", "_doc", EsBody::None);
doc_route!(doc_put, "PUT", "docs", "_doc", EsBody::Json);
doc_route!(doc_delete, "DELETE", "docs", "_doc", EsBody::None);
doc_route!(doc_explain, "POST", "explain", "_explain", EsBody::Json);

// --- synonyms sets and query rulesets: cluster-wide objects (an index's analyzer names a set by
// `synonyms_set`; a `rule` query or retriever names rulesets), so they run as the cluster's
// owner, on paths these routes build: `/_synonyms/…` and `/_query_rules/…` only.

/// A route under `/v1/search/clusters/{id}/` for Elasticsearch's `es_api` (`_synonyms`,
/// `_query_rules`) with up to two names after it (`/{set}/{rule}`, `/{ruleset}`) and an
/// optional last segment (`_test`).
macro_rules! cluster_route {
    ($name:ident, $es_method:literal, $api:literal, $es_api:literal, 0, $kind:expr) => {
        async fn $name(State(c): State<AppState>, Path(id): Path<String>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
            let api_path = format!("/v1/search/clusters/{}/{}", urlencoding::encode(&id), $api);
            es_route(&c, &id, method, api_path, $es_method, format!("/{}", $es_api), None, uri.query(), &headers, body, $kind).await
        }
    };
    ($name:ident, $es_method:literal, $api:literal, $es_api:literal, 1, $suffix:literal, $es_suffix:literal, $kind:expr) => {
        async fn $name(State(c): State<AppState>, Path((id, a)): Path<(String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
            let a = name_segment(&a)?;
            let api_path = format!("/v1/search/clusters/{}/{}/{a}{}", urlencoding::encode(&id), $api, $suffix);
            es_route(&c, &id, method, api_path, $es_method, format!("/{}/{a}{}", $es_api, $es_suffix), None, uri.query(), &headers, body, $kind).await
        }
    };
    ($name:ident, $es_method:literal, $api:literal, $es_api:literal, 2, $kind:expr) => {
        async fn $name(State(c): State<AppState>, Path((id, a, b)): Path<(String, String, String)>, method: Method, uri: axum::http::Uri, headers: HeaderMap, body: Body) -> Result<Response, ControlError> {
            let (a, b) = (name_segment(&a)?, name_segment(&b)?);
            let api_path = format!("/v1/search/clusters/{}/{}/{a}/{b}", urlencoding::encode(&id), $api);
            es_route(&c, &id, method, api_path, $es_method, format!("/{}/{a}/{b}", $es_api), None, uri.query(), &headers, body, $kind).await
        }
    };
}

/// A synonyms set's, rule's or ruleset's id as a path segment: never empty, never one of
/// Elasticsearch's own names (`_…`), which would reach another API, and never `.` or `..`, which
/// a path normalized anywhere on the way would read as a dot segment (`/_synonyms/../books`).
fn name_segment(name: &str) -> Result<String, ControlError> {
    if name.is_empty() || name.starts_with('_') || name == "." || name == ".." {
        return Err(ControlError::Invalid(format!("invalid id [{name}]")));
    }
    Ok(urlencoding::encode(name).into_owned())
}

cluster_route!(synonyms_list, "GET", "synonyms", "_synonyms", 0, EsBody::None);
cluster_route!(synonyms_get, "GET", "synonyms", "_synonyms", 1, "", "", EsBody::None);
cluster_route!(synonyms_put, "PUT", "synonyms", "_synonyms", 1, "", "", EsBody::Json);
cluster_route!(synonyms_delete, "DELETE", "synonyms", "_synonyms", 1, "", "", EsBody::None);
cluster_route!(synonym_rule_get, "GET", "synonyms", "_synonyms", 2, EsBody::None);
cluster_route!(synonym_rule_put, "PUT", "synonyms", "_synonyms", 2, EsBody::Json);
cluster_route!(synonym_rule_delete, "DELETE", "synonyms", "_synonyms", 2, EsBody::None);
cluster_route!(rulesets_list, "GET", "query_rules", "_query_rules", 0, EsBody::None);
cluster_route!(ruleset_get, "GET", "query_rules", "_query_rules", 1, "", "", EsBody::None);
cluster_route!(ruleset_put, "PUT", "query_rules", "_query_rules", 1, "", "", EsBody::Json);
cluster_route!(ruleset_delete, "DELETE", "query_rules", "_query_rules", 1, "", "", EsBody::None);
cluster_route!(ruleset_test, "POST", "query_rules", "_query_rules", 1, "/test", "/_test", EsBody::Json);

/// `PUT /v1/search/clusters/{id}/repositories/{name}`: `PUT _snapshot/{name}` (Elasticsearch's
/// body and query), the only way a repository's credentials can be roll secrets references: the
/// caller must be able to reveal each, and is kept as their maker ([`crate::secret_refs`]). The
/// cluster's answer, unchanged.
async fn put_repository(State(c): State<AppState>, Path((id, name)): Path<(String, String)>, uri: axum::http::Uri, ext: Extensions, body: bytes::Bytes) -> Result<Response, ControlError> {
    let who = crate::secret_refs::Who::of(&ext);
    let (status, ct, body) = c.put_repository(&id, &name, uri.query(), body, &who).await?;
    let mut r = Response::new(Body::from(body));
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    if let Ok(v) = axum::http::HeaderValue::from_str(&ct) {
        r.headers_mut().insert(axum::http::header::CONTENT_TYPE, v);
    }
    Ok(r)
}

#[derive(Deserialize)]
struct NewKey {
    name: String,
    expires_in_s: Option<i64>,
    /// `admin` (default), `data`, `read`, `append` or `otel` ([`crate::control::KeyAccess`]).
    access: Option<String>,
    /// Index names or patterns the key reaches (default every index; not with `admin`).
    indices: Option<Vec<String>>,
}

async fn create_key(State(c): State<AppState>, Path(id): Path<String>, ext: Extensions, Json(k): Json<NewKey>) -> ApiResult<Value> {
    answers_credential(&ext, || format!("an API key of cluster {id}"))?;
    Ok(Json(c.create_key(&id, &k.name, k.expires_in_s, k.access.as_deref(), k.indices).await?))
}

async fn delete_key(State(c): State<AppState>, Path((id, key)): Path<(String, String)>) -> Result<StatusCode, ControlError> {
    c.delete_key(&id, &key).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists an Elasticsearch or OpenSearch cluster's indices for a migration into cluster `id`
/// (`crate::migrate`): fetched by roll, never by the browser; the credentials aren't kept.
async fn migrate_inspect(State(c): State<AppState>, Path(id): Path<String>, Json(b): Json<crate::migrate::InspectRequest>) -> Result<Response, ControlError> {
    // The answer goes out in chunks, charged until it's sent (or the connection closes).
    let answer = c.migrate_inspect(&id, &b.source).await?;
    Ok(([(axum::http::header::CONTENT_TYPE, "application/json")], Body::from_stream(answer.into_stream())).into_response())
}

/// Copies the picked indices' definitions into cluster `id` and starts a reindex from remote
/// for each (`wait_for_completion=false`: the answer lists the tasks).
async fn migrate(State(c): State<AppState>, Path(id): Path<String>, Json(b): Json<crate::migrate::MigrateRequest>) -> ApiResult<Value> {
    Ok(Json(c.migrate(&id, &b).await?))
}

/// `GET /v1/search/clusters/{id}/browser-keys`: the keys web pages ship, without their secrets.
async fn browser_keys(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(json!({ "keys": c.browser_keys_with_usage(&id).await? })))
}

#[derive(Deserialize)]
struct BrowserUsageQuery {
    window: Option<String>,
}

/// `GET /v1/search/clusters/{id}/browser-keys/{key}/usage?window=1h|24h|14d`: the key's requests,
/// 429s and other refusals by reason over time, its top users and refused origins.
async fn browser_key_usage(State(c): State<AppState>, Path((id, key)): Path<(String, String)>, Query(q): Query<BrowserUsageQuery>) -> ApiResult<Value> {
    Ok(Json(c.browser_key_usage(&id, &key, q.window.as_deref().unwrap_or("24h")).await?))
}

/// `POST /v1/search/clusters/{id}/browser-keys`: a key a web page can ship (read-only, one
/// application or named indices, an optional filter, expiry and rate limit); shown once.
async fn create_browser_key(State(c): State<AppState>, Path(id): Path<String>, Json(k): Json<crate::control::NewBrowserKey>) -> ApiResult<Value> {
    Ok(Json(c.create_browser_key(&id, k).await?))
}

/// `POST /v1/search/clusters/{id}/browser-keys/from-parent`: a branch's own browser keys, one for
/// each of its parent's (same reach, filter and limits; a derivable one with a secret of the
/// branch's own), in this answer only; the ones it made before are revoked. roll previews asks
/// for its search branches. It revokes as well as answers credentials: `admin`, and `reveal` too.
async fn copy_parent_browser_keys(State(c): State<AppState>, Path(id): Path<String>, ext: Extensions) -> ApiResult<Value> {
    answers_credential(&ext, || format!("browser keys of cluster {id}"))?;
    Ok(Json(c.copy_parent_browser_keys(&id).await?))
}

/// `POST /v1/search/clusters/{id}/browser-keys/from-parent/prune`: revokes a branch's copies of
/// its parent's browser keys that stand for none any longer (revoked, expired, or a rotated
/// secret): the ids revoked. roll previews asks as it serves a preview.
async fn prune_parent_browser_keys(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(c.prune_parent_browser_keys(&id).await?))
}

/// `POST /v1/search/clusters/{id}/browser-keys/{key}/rotate`: a derivable browser key's new
/// signing secret, in this answer only; keys derived under the old one stop working at once:
/// `admin` (the catalogue's row), and `reveal` too for the answer.
async fn rotate_browser_key_secret(State(c): State<AppState>, Path((id, key)): Path<(String, String)>, ext: Extensions) -> ApiResult<Value> {
    answers_credential(&ext, || format!("a new signing secret of browser key {key} of cluster {id}"))?;
    Ok(Json(c.rotate_browser_key_secret(&id, &key).await?))
}

/// `GET /v1/search/clusters/{id}/saved-searches`: Discover's saved searches of the cluster
/// (`crate::saved`), by name.
async fn saved_searches(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.saved_searches(&d).await?))
}

async fn saved_search(State(c): State<AppState>, Path((id, search)): Path<(String, String)>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.saved_search(&d, &search).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveSearch {
    name: String,
    search: Value,
}

/// `POST /v1/search/clusters/{id}/saved-searches` `{name, search}`: 201 with the saved search.
async fn save_search(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, Json(b): Json<SaveSearch>) -> Result<Response, ControlError> {
    let d = c.get(&id).await?;
    let made_by = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    let saved = c.save_search(&d, &b.name, &b.search, made_by).await?;
    Ok((StatusCode::CREATED, Json(saved)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSearch {
    name: Option<String>,
    search: Option<Value>,
}

/// `PUT /v1/search/clusters/{id}/saved-searches/{search}` `{name?, search?}`: rename, replace, or
/// both, recording who did (`updated_by`).
async fn update_saved_search(State(c): State<AppState>, caller: Caller, Path((id, search)): Path<(String, String)>, ext: Extensions, Json(b): Json<UpdateSearch>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    let by = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    Ok(Json(c.update_saved_search(&d, &search, b.name.as_deref(), b.search.as_ref(), by).await?))
}

async fn delete_saved_search(State(c): State<AppState>, Path((id, search)): Path<(String, String)>) -> Result<Response, ControlError> {
    let d = c.get(&id).await?;
    c.delete_saved_search(&d, &search).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `GET /v1/search/clusters/{id}/site-verifications`: the domains and origins the cluster's owner
/// verified, or started verifying, for the web crawler (every cluster of one owner shares them).
async fn site_verifications(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.site_verifications(&d).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewVerification {
    domain: Option<String>,
    origin: Option<String>,
}

/// `POST /v1/search/clusters/{id}/site-verifications` `{domain}` or `{origin}`: a domain (proven
/// by a DNS TXT record, covering every origin on it) or one origin (proven by the file it serves,
/// covering it alone), and the token to publish.
async fn start_site_verification(State(c): State<AppState>, Path(id): Path<String>, Json(b): Json<NewVerification>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    let (text, origin) = match (b.domain, b.origin) {
        (Some(t), None) => (t, false),
        (None, Some(t)) => (t, true),
        _ => return Err(ControlError::Invalid("give domain (verified by DNS) or origin (verified by its file), not both".into())),
    };
    Ok(Json(c.start_site_verification(&d, &text, origin).await?))
}

/// `POST /v1/search/clusters/{id}/site-verifications/{site}/check`: checks for the token now.
async fn check_site_verification(State(c): State<AppState>, Path((id, site)): Path<(String, String)>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.check_site_verification(&d, &site).await?))
}

async fn delete_site_verification(State(c): State<AppState>, Path((id, site)): Path<(String, String)>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.delete_site_verification(&d, &site).await?))
}

#[derive(Deserialize)]
struct CrawlTest {
    url: String,
    connector: Option<String>,
}

/// `POST /v1/search/clusters/{id}/crawl-test` `{url, connector?}`: one URL through the crawler's
/// path (robots.txt, rules, fetch, extraction), what would be indexed and why anything would be
/// skipped; writes nothing.
async fn crawl_test(State(c): State<AppState>, Path(id): Path<String>, Json(b): Json<CrawlTest>) -> ApiResult<Value> {
    let d = c.get(&id).await?;
    Ok(Json(c.crawl_test(&d, &b.url, b.connector.as_deref()).await?))
}

/// `DELETE /v1/search/clusters/{id}/browser-keys/{key}`: 204, or 202 on a deleted cluster (the
/// restore revokes it).
async fn revoke_browser_key(State(c): State<AppState>, Path((id, key)): Path<(String, String)>) -> Result<Response, ControlError> {
    Ok(match c.revoke_browser_key(&id, &key).await? {
        crate::control::Revoked::Now => StatusCode::NO_CONTENT.into_response(),
        crate::control::Revoked::AtRestore => {
            (StatusCode::ACCEPTED, Json(json!({ "revoked": "at restore", "note": "the cluster is deleted: restoring it revokes the key before it answers" }))).into_response()
        }
    })
}

/// The remote clusters a cluster holds credentials for (never the credentials). A target the
/// caller may not see is listed without its name or id.
async fn remotes(State(c): State<AppState>, caller: Caller, Path(id): Path<String>) -> ApiResult<Value> {
    let mut list = c.remotes(&id).await?;
    if !caller.is_all() {
        for r in &mut list {
            let seen = match r["cluster_id"].as_str() {
                Some(t) => match c.get(t).await {
                    Ok(t) => caller.sees(&t).await,
                    Err(_) => false,
                },
                None => false,
            };
            if !seen {
                r["cluster"] = Value::Null;
                r["cluster_id"] = Value::Null;
            }
        }
    }
    Ok(Json(json!({ "remotes": list })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkRemote {
    /// The remote cluster (id or name): another the caller may administer.
    cluster: String,
    skip_unavailable: Option<bool>,
    /// What the cross-cluster API key roll makes may search (Elasticsearch's `access`).
    access: Option<Value>,
    /// A cross-cluster API key the caller made on the remote instead (its `encoded` value).
    api_key: Option<String>,
}

/// Links a cluster to another as its remote `alias` (cross-cluster search): one the caller may
/// administer too, as they may this one (the gate asked admin on both; a member's role decides it
/// in each cluster's project, and their own clusters are theirs). Any other answers 404 as a
/// missing one does.
async fn link_remote(State(c): State<AppState>, caller: Caller, Path((id, alias)): Path<(String, String)>, ext: Extensions, Json(b): Json<LinkRemote>) -> ApiResult<Value> {
    if b.access.is_some() && b.api_key.is_some() {
        return Err(ControlError::Invalid("give access (roll makes the key) or api_key (yours), not both".into()));
    }
    let target = c.get(&b.cluster).await.ok();
    let admin = match &target {
        Some(t) => caller.may(t, roll_auth::scope::Action::Admin).await,
        None => false,
    };
    let may_admin = |t: &SearchCluster| admin && target.as_ref().is_some_and(|x| x.id == t.id);
    // The link holds by its maker's rights from now on (`Control::link_holds`): an admin account's
    // too, by their own `usr_…` (it stops once they're no longer one, or a member who may).
    let made_by = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str())).unwrap_or(crate::remotes::OPERATOR);
    Ok(Json(c.link_remote(&id, &alias, &b.cluster, b.skip_unavailable, b.access, b.api_key.as_deref(), may_admin, made_by).await?))
}

async fn unlink_remote(State(c): State<AppState>, Path((id, alias)): Path<(String, String)>) -> Result<StatusCode, ControlError> {
    c.unlink_remote(&id, &alias).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A cluster's health alert rules (`crate::alerts`), with their state.
async fn alerts(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(c.alerts(&id).await?))
}

/// Adds a rule. It sends as far as its maker may, asked again on every send: a person by
/// roll-access now (and their own roll code chat installs only), the operator always, an
/// operator's scoped token (no person behind it) while roll-access would honour it and it reads
/// the cluster (and no one's chat install).
async fn create_alert(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, Json(b): Json<crate::alerts::NewRule>) -> Result<(StatusCode, Json<Value>), ControlError> {
    let person = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    let made_by = match (person, ext.get::<roll_auth::Grant>()) {
        (Some(u), _) => u.to_string(),
        (None, Some(g)) => format!("{}{}", crate::alerts::OPERATOR_TOKEN, g.id),
        (None, None) => crate::remotes::OPERATOR.to_string(),
    };
    Ok((StatusCode::CREATED, Json(c.create_alert(&id, &made_by, b).await?)))
}

async fn alert(State(c): State<AppState>, Path((id, rule)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.alert(&id, &rule).await?))
}

async fn delete_alert(State(c): State<AppState>, Path((id, rule)): Path<(String, String)>) -> Result<StatusCode, ControlError> {
    c.delete_alert(&id, &rule).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Queues a test delivery to each of the rule's targets; the worker sends them at once.
async fn test_alert(State(c): State<AppState>, Path((id, rule)): Path<(String, String)>) -> Result<(StatusCode, Json<Value>), ControlError> {
    Ok((StatusCode::ACCEPTED, Json(c.test_alert(&id, &rule).await?)))
}

async fn alert_deliveries(State(c): State<AppState>, Path((id, rule)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.alert_deliveries(&id, &rule).await?))
}

/// Links a roll stream's topic to a new `roll_stream` connector (`crate::streams`): `write` on the
/// cluster at the gate, `read` on the stream here, kept as the connector's maker and asked again on
/// every read.
async fn link_stream(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, Json(b): Json<crate::streams::NewLink>) -> Result<(StatusCode, Json<Value>), ControlError> {
    let person = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    let grant = ext.get::<roll_auth::Grant>();
    let maker = match (person, grant) {
        (Some(u), _) => u.to_string(),
        (None, Some(g)) => format!("{}{}", crate::alerts::OPERATOR_TOKEN, g.id),
        (None, None) => crate::remotes::OPERATOR.to_string(),
    };
    // Who roll-access decides the stream's read for, as the gate decided this request: the token
    // (a person's own included), else the person's session, else the operator's own.
    let agent = ext.get::<roll_auth::AgentCall>().is_some();
    let acting = match (grant, person) {
        (Some(g), _) if g.kind != roll_auth::GrantKind::Session => Some((g.id.to_string(), agent)),
        (_, Some(u)) => Some((u.to_string(), agent)),
        _ => None,
    };
    Ok((StatusCode::CREATED, Json(c.link_stream(&id, crate::streams::Linker { maker, acting }, b).await?)))
}

/// Links a roll Postgres table or query to a new `roll_postgres` connector (`crate::roll_postgres`):
/// `write` on the cluster and `reveal` on the database at the gate, the maker kept and asked again
/// on every sync.
async fn link_postgres(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, ext: Extensions, Json(b): Json<crate::roll_postgres::NewLink>) -> Result<(StatusCode, Json<Value>), ControlError> {
    let person = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    let maker = match (person, ext.get::<roll_auth::Grant>()) {
        (Some(u), _) => u.to_string(),
        (None, Some(g)) => format!("{}{}", crate::alerts::OPERATOR_TOKEN, g.id),
        (None, None) => crate::remotes::OPERATOR.to_string(),
    };
    Ok((StatusCode::CREATED, Json(c.link_postgres(&id, crate::roll_postgres::Linker { maker }, b).await?)))
}

async fn postgres_links(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(c.postgres_links(&id).await?))
}

async fn postgres_link(State(c): State<AppState>, Path((id, connector)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.postgres_link(&id, &connector).await?))
}

async fn pause_postgres_link(State(c): State<AppState>, Path((id, connector)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.pause_postgres_link(&id, &connector, true).await?))
}

async fn resume_postgres_link(State(c): State<AppState>, Path((id, connector)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.pause_postgres_link(&id, &connector, false).await?))
}

async fn delete_postgres_link(State(c): State<AppState>, Path((id, connector)): Path<(String, String)>) -> ApiResult<Value> {
    Ok(Json(c.delete_postgres_link(&id, &connector).await?))
}

/// Which export target a call is about (`crate::exports`; `default` when none is named). Any
/// other parameter is refused, so a misspelt `target` never acts on `default`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetQuery {
    target: Option<String>,
}

impl TargetQuery {
    fn name(&self) -> Result<String, ControlError> {
        crate::exports::target_name(self.target.as_deref())
    }
}

/// The cluster's push export over OTLP (`crate::exports`): every target with each stream's
/// state, and the one `?target=` names as `export`; never its headers' values or its URL's query.
async fn export(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<TargetQuery>) -> ApiResult<Value> {
    Ok(Json(c.export(&id, &q.name()?).await?))
}

/// Sets the export (the gate asks admin: it sends the cluster's slow log and audit out of roll).
/// Whoever sets it must still administer the cluster when it sends. Without `headers`, the ones
/// it has stay only on the same collector (scheme, host, port; a new path keeps them, so a
/// gateway that tells tenants apart by path needs them given again); another collector needs its
/// own.
async fn set_export(State(c): State<AppState>, caller: Caller, Path(id): Path<String>, Query(q): Query<TargetQuery>, ext: Extensions, Json(b): Json<crate::exports::NewExport>) -> ApiResult<Value> {
    let target = q.name()?;
    let person = caller.user().or_else(|| ext.get::<roll_auth::SignedIn>().map(|s| s.user.as_str()));
    let made_by = match (person, ext.get::<roll_auth::Grant>()) {
        (Some(u), _) => u.to_string(),
        (None, Some(g)) => format!("{}{}", crate::alerts::OPERATOR_TOKEN, g.id),
        (None, None) => crate::remotes::OPERATOR.to_string(),
    };
    Ok(Json(c.set_export(&id, &target, &made_by, b).await?))
}

async fn delete_export(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<TargetQuery>) -> Result<StatusCode, ControlError> {
    c.delete_export(&id, &q.name()?).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The cluster admin's call: one stream of a target past the batch it holds, which the collector
/// never gets.
async fn skip_export(State(c): State<AppState>, Path((id, stream)): Path<(String, String)>, Query(q): Query<TargetQuery>) -> ApiResult<Value> {
    Ok(Json(c.skip_export(&id, &q.name()?, &stream).await?))
}

/// Queues a test record to a target's collector; the export's worker sends it at once.
async fn test_export(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<TargetQuery>) -> Result<(StatusCode, Json<Value>), ControlError> {
    Ok((StatusCode::ACCEPTED, Json(c.test_export(&id, &q.name()?).await?)))
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

/// `GET /v1/search/usage?days=N`: usage and cost summed over the clusters the caller sees (a
/// person's own, and their projects' as roll-access decides; every cluster for the operator),
/// with each cluster's own and its spend cap.
///
/// Deleted clusters count too, kept for restoring or purged, for as long as their usage is in
/// the window. A scoped token's answer has no `total`: the gate narrows `clusters` to what it
/// reaches after this, and sums of the rest would tell what it may not see.
async fn usage_across(State(c): State<AppState>, caller: Caller, ext: Extensions, Query(q): Query<UsageQuery>) -> ApiResult<crate::spend::UsageAcross> {
    use crate::spend::Counted;
    let days = q.days.unwrap_or(30).clamp(1, 366);
    // A cluster purged before the window, and before this month, costs nothing in it.
    let now = crate::control::now();
    let since = (now - days * 86_400).min(crate::store::month_start(now));
    let counted = match &caller {
        Caller::All => Counted { live: c.list().await?, deleted: c.store.list_deleted(None).await?, purged: c.store.purged(None, since).await? },
        Caller::Person(u) => Counted { live: c.store.list_owned(u).await?, deleted: c.store.list_deleted(Some(u)).await?, purged: c.store.purged(Some(u), since).await? },
        Caller::Member(u, _) => Counted {
            live: caller.keep(c.list().await?, |c| c).await,
            deleted: caller.keep(c.store.list_deleted(None).await?, |d| &d.cluster).await,
            // Gone from every project: a person's own only.
            purged: c.store.purged(Some(u), since).await?,
        },
    };
    // Any grant's answer is narrowed by the gate after this (a token's, or a person's session or
    // token), so its sums would count rows it doesn't get.
    let narrowed = roll_auth::Grant::on(&ext).is_some() || roll_auth::SessionGrant::on(&ext).is_some();
    Ok(Json(c.usage_across(counted, days, narrowed).await?))
}

async fn usage(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<UsageQuery>) -> ApiResult<Usage> {
    Ok(Json(c.usage(&id, q.days.unwrap_or(30).clamp(1, 366)).await?))
}

#[derive(Deserialize)]
struct MetricsQuery {
    range: Option<String>,
}

/// Request rate, latency percentiles, errors and rejections by kind (`?range=1h|24h|14d`). Runs
/// on the cluster's owner (`per_cluster`), which adds what it recorded since the last pass.
async fn metrics(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<MetricsQuery>) -> ApiResult<Value> {
    Ok(Json(c.metrics(&id, q.range.as_deref().unwrap_or("1h")).await?))
}

/// The cluster's metrics as a Prometheus scrape target, in the OpenMetrics text format
/// ([`crate::openmetrics`]).
async fn metrics_prometheus(State(c): State<AppState>, Path(id): Path<String>) -> Result<Response, ControlError> {
    let text = c.openmetrics(&id).await?;
    Ok(([(axum::http::header::CONTENT_TYPE, crate::openmetrics::CONTENT_TYPE)], text).into_response())
}

/// The search and indexing slow logs, newest first, as Elasticsearch's JSON lines.
async fn slowlog(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(c.slowlog(&id).await?))
}

#[derive(Deserialize)]
struct AuditParams {
    /// Unix milliseconds, inclusive.
    from: Option<i64>,
    /// Unix milliseconds, exclusive.
    to: Option<i64>,
    /// Event names or categories, comma-separated.
    event: Option<String>,
    /// Who did it through roll, comma-separated: roll's ids (`usr_…`, `tok_…`), `operator`, `roll`.
    actor: Option<String>,
    size: Option<usize>,
}

/// The cluster's security audit log, newest first (the caller's own cluster: `per_cluster`).
async fn audit(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<AuditParams>) -> ApiResult<Value> {
    let list = |v: &Option<String>| v.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|e| !e.is_empty()).map(str::to_string).collect();
    let query = search_server::audit::AuditQuery { from_ms: q.from, to_ms: q.to, events: list(&q.event), actors: list(&q.actor), size: q.size.unwrap_or(100) };
    Ok(Json(c.audit(&id, &query).await?))
}

#[derive(Deserialize)]
struct AnalyticsQuery {
    index: Option<String>,
    range: Option<String>,
}

/// Search analytics (`?index=&range=24h|7d|30d`): top queries, queries with no results and
/// click-through. Runs on the cluster's owner (`per_cluster`), which adds what it recorded since
/// the last pass.
async fn analytics(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<AnalyticsQuery>) -> ApiResult<Value> {
    let index = q.index.as_deref().filter(|i| !i.is_empty());
    Ok(Json(c.analytics(&id, index, q.range.as_deref().unwrap_or("24h")).await?))
}

/// An index's query suggestions: settings, last build, heaviest suggestions (`crate::suggestions`).
async fn suggestions(State(c): State<AppState>, Path((id, index)): Path<(String, String)>) -> ApiResult<Value> {
    index_segment(&index, false)?;
    Ok(Json(c.suggestions(&id, &index).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetBody {
    preset: String,
}

/// `POST …/indices/{index}/preset` (`{"preset": "app"}`): the index made with a preset's mappings
/// and its search application ([`crate::control::app_preset`]).
async fn index_preset(State(c): State<AppState>, Path((id, index)): Path<(String, String)>, Json(b): Json<PresetBody>) -> ApiResult<Value> {
    index_segment(&index, false)?;
    Ok(Json(c.create_preset_index(&id, &index, &b.preset).await?))
}

/// Rebuilds an index's suggestions index now.
async fn rebuild_suggestions(State(c): State<AppState>, Path((id, index)): Path<(String, String)>) -> ApiResult<Value> {
    index_segment(&index, false)?;
    Ok(Json(Box::pin(c.rebuild_suggestions(&id, &index)).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A streamed body of `n` chunks of `size` bytes; `sent` counts the chunks taken from it.
    fn chunks(n: usize, size: usize, sent: Arc<AtomicUsize>) -> Body {
        let s = futures_util::stream::iter((0..n).map(move |_| {
            sent.fetch_add(1, Ordering::SeqCst);
            Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; size]))
        }));
        Body::from_stream(s)
    }

    async fn read(body: Body, limit: usize, budget: &Arc<ByteBudget>) -> Result<bytes::Bytes, ReadError> {
        read_limited(body, limit, None, budget, &mut Reservation::none()).await
    }

    #[tokio::test]
    async fn bodies_within_the_limit_are_read_whole() {
        let (sent, budget) = (Arc::new(AtomicUsize::new(0)), ByteBudget::new(usize::MAX));
        let b = read(chunks(4, 1000, sent.clone()), 4000, &budget).await.unwrap();
        assert_eq!(b.len(), 4000);
        assert_eq!(read(Body::empty(), 0, &budget).await.unwrap().len(), 0);
        assert_eq!(budget.used(), 0, "given back");
        // Charged while it's read: a body past what the node has left is refused as it arrives.
        let node = ByteBudget::new(1500);
        let mut other = node.reserve(1000).unwrap();
        assert!(matches!(read(chunks(4, 1000, sent.clone()), 4000, &node).await, Err(ReadError::Busy(_))));
        other.shrink(1000);
        assert_eq!(node.used(), 0);
    }

    #[tokio::test]
    async fn an_oversized_body_is_read_to_its_end_before_the_refusal() {
        let (sent, budget) = (Arc::new(AtomicUsize::new(0)), ByteBudget::new(usize::MAX));
        assert_eq!(read(chunks(10, 1000, sent.clone()), 4500, &budget).await.unwrap_err(), ReadError::TooLarge);
        assert_eq!(sent.load(Ordering::SeqCst), 10, "the rest was drained, so the client sees the 413");
        // Past the drain allowance it stops reading (the connection then closes).
        let sent = Arc::new(AtomicUsize::new(0));
        let n = (DRAIN_BYTES >> 20) + 50;
        assert_eq!(read(chunks(n, 1 << 20, sent.clone()), 1 << 20, &budget).await.unwrap_err(), ReadError::TooLarge);
        assert!(sent.load(Ordering::SeqCst) < n);
    }

}
