//! HTTP API: `/v1/code/...` (docs/code/http-api.md) and git smart HTTP under `/git/...`.

use crate::git::GitAdapter;
use crate::model::*;
use crate::places::{Asker, WAITS};
use crate::render;
use crate::service::{WriteFiles, short_ref};
use crate::{Caller, Code, Error, Result, cs_id};
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, RequestExt, Router};
use futures::StreamExt;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

type S = State<Arc<Code>>;

/// Largest JSON body the API takes (axum's default is 2 MB).
const MAX_BODY: usize = 64 << 20;
/// As much of a body as anybody may send. A longer one is read on only for a caller roll code knows.
const ANYBODYS: usize = 64 << 10;
/// The most that one body may take once it's decoded.
const DECODED: usize = 128 << 20;
/// Room for what a node decodes at a time, in KiB, with the bytes it's decoded from. Taken for as long as decoding takes and no
/// longer, so nobody who has some waits for more: a handler may call the API again.
static DECODING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new((256 << 20) >> 10);
/// So long a body waits for that.
const DECODING_WAIT: Duration = Duration::from_secs(5);

/// The token from `Authorization: Bearer …`, or the password of `Authorization: Basic …`.
fn token(parts: &Parts) -> Option<String> {
    use base64::Engine;
    let v = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = v.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        Some(value.trim().to_string())
    } else if scheme.eq_ignore_ascii_case("basic") {
        let decoded = base64::engine::general_purpose::STANDARD.decode(value.trim()).ok()?;
        let s = String::from_utf8(decoded).ok()?;
        s.split_once(':').map(|(_, p)| p.to_string())
    } else {
        None
    }
}

impl FromRequestParts<Arc<Code>> for Caller {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, code: &Arc<Code>) -> Result<Self, Self::Rejection> {
        Opener::of(parts).caller(code)
    }
}

/// What a request says about who sent it, kept by what stays open after its answer began (an event
/// stream) to ask again who that is now. No `Debug`: it holds the token.
pub(crate) struct Opener {
    granted: bool,
    user: Option<roll_auth::SignedIn>,
    token: Option<String>,
}

impl Opener {
    pub(crate) fn of(parts: &Parts) -> Opener {
        Opener { granted: roll_auth::Grant::on(&parts.extensions).is_some(), user: parts.extensions.get::<roll_auth::SignedIn>().cloned(), token: token(parts) }
    }

    /// Who that is now: a person's orgs, a token and a bot's rights are read each time.
    pub(crate) fn caller(&self, code: &Code) -> Result<Caller> {
        // A scoped roll token (docs/permissions.md): rolld's gate decided this request already and
        // sends it on as the operator's, narrowed to what the token allows; a user's own token as
        // that user (the gate signed them in).
        if self.granted {
            return match &self.user {
                Some(user) => code.session_caller(user),
                None => Ok(Caller::Admin),
            };
        }
        // A session rolld's gate signed in (docs/accounts.md): only without a token of its own.
        if self.token.is_none()
            && let Some(user) = &self.user
        {
            return code.session_caller(user);
        }
        code.caller(self.token.as_deref())
    }
}

/// How a request came, beside who it is ([`Caller`]): what a person decides for a bot or a goal
/// takes their signed-in session (docs/code/bots.md §4.2, [`Code::person_decides`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// A person's signed-in session (rolld's gate signed it in, with no token of its own).
    Session,
    /// A scoped or OAuth grant (`rlt_`, `rlo_`): a person's own token too, or the operator's.
    Grant,
    /// A bearer token roll code reads itself (an owner's `rlc_`, an agent's or a bot's, an
    /// automation's, a review app's, the operator's own), or none.
    Bearer,
    /// A call through roll's MCP server (`roll_auth::mcp::through_mcp_server`: `/v1/mcp`'s tool
    /// calls, `/v1/code/mcp`'s, and either's on the repo's owner after a fleet's forward), whatever
    /// it carries: an agent may be acting through a person's open session or the operator's token,
    /// so it's never the person themselves, as rolld's gate refuses it a `session_only` route.
    McpServer,
}

impl<St: Send + Sync> FromRequestParts<St> for Via {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &St) -> Result<Self, Self::Rejection> {
        if roll_auth::mcp::through_mcp_server(&parts.extensions) {
            return Ok(Via::McpServer);
        }
        Ok(match roll_auth::Grant::on(&parts.extensions) {
            Some(g) if g.kind == roll_auth::GrantKind::Session => Via::Session,
            Some(_) => Via::Grant,
            None if token(parts).is_none() && parts.extensions.get::<roll_auth::SignedIn>().is_some() => Via::Session,
            None => Via::Bearer,
        })
    }
}

/// The JSON body, or a 400 that says what's wrong with it.
pub(crate) struct Body(pub(crate) Value);

impl axum::extract::FromRequest<Arc<Code>> for Body {
    type Rejection = Error;

    async fn from_request(req: axum::extract::Request, code: &Arc<Code>) -> Result<Self, Self::Rejection> {
        let bytes = body_of(code, req).await?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Body(json!({})));
        }
        decoded(&bytes).await?.map(Body).map_err(|e| Error::Invalid(format!("invalid JSON: {e}")))
    }
}

/// A request's body, read as far as its caller may send one: past [`ANYBODYS`] only once it's known who that is.
async fn body_of(code: &Code, req: axum::extract::Request) -> Result<bytes::Bytes> {
    let (parts, mut body) = req.with_limited_body().into_parts();
    let (mut read, mut known) = (bytes::BytesMut::new(), false);
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame.map_err(|e| Error::Invalid(format!("reading the body: {e}")))?.into_data() else { continue };
        if !known && read.len() + data.len() > ANYBODYS {
            let refused = match Opener::of(&parts).caller(code) {
                Ok(Caller::Anonymous) => Some(Error::Unauthorized),
                Ok(_) => None,
                Err(e) => Some(e),
            };
            if let Some(e) = refused {
                // (Whoever is still sending it is to hear why.)
                roll_cluster::read_off(body);
                return Err(e);
            }
            known = true;
        }
        read.extend_from_slice(&data);
    }
    Ok(read.freeze())
}

/// `json` decoded, if that takes no more than one body may, and as soon as the node has room for it.
async fn decoded(json: &[u8]) -> Result<serde_json::Result<Value>> {
    let takes = budget::json::takes(json);
    if takes > DECODED {
        return Err(Error::Coded(413, "too_large", "the body has too many values for one request: send it in parts".into()));
    }
    let room = DECODING.acquire_many(((takes + json.len()) >> 10) as u32 + 1);
    let _room = tokio::time::timeout(DECODING_WAIT, room).await.ok().and_then(Result::ok).ok_or_else(|| Error::Unavailable("roll is reading as many large requests as it can just now: try again".into()))?;
    Ok(serde_json::from_slice(json))
}

/// The query string, or a JSON 400 (axum's own `Query` rejection is plain text).
pub(crate) struct Q<T>(pub(crate) T);

impl<T: serde::de::DeserializeOwned, St: Send + Sync> FromRequestParts<St> for Q<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &St) -> Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state).await.map(|Query(q)| Q(q)).map_err(|e| Error::Invalid(e.body_text()))
    }
}

pub fn router(code: Arc<Code>) -> Router {
    let repo = |p: &str| format!("/v1/code/repos/{{owner}}/{{repo}}{p}");
    let api = Router::new()
        .route("/v1/code", get(info))
        .route("/v1/code/names/{name}", get(check_name))
        .route("/v1/code/names/{owner}/{repo}", get(check_repo_name))
        .route("/v1/code/owners", get(list_owners).post(create_owner))
        .route("/v1/code/owners/{owner}", get(get_owner).patch(update_owner))
        .route("/v1/code/owners/{owner}/profile", get(crate::profile::profile))
        .route("/v1/code/owners/{owner}/follow", axum::routing::put(crate::profile::follow).delete(crate::profile::unfollow))
        .route("/v1/code/owners/{owner}/followers", get(crate::profile::followers))
        .route("/v1/code/owners/{owner}/following", get(crate::profile::following))
        .route("/v1/code/owners/{owner}/pins", axum::routing::put(crate::profile::set_pins))
        .route("/v1/code/owners/{owner}/starred", get(crate::stars::starred))
        .route("/v1/code/repos/{owner}/{repo}/star", axum::routing::put(crate::stars::star).delete(crate::stars::unstar))
        .route("/v1/code/repos/{owner}/{repo}/stargazers", get(crate::stars::stargazers))
        .route("/v1/code/owners/{owner}/tokens", post(create_token).get(list_tokens))
        .route("/v1/code/owners/{owner}/tokens/{id}", axum::routing::delete(revoke_token))
        .route("/v1/code/owners/{owner}/hosts", get(list_host_connections).post(create_host_connection))
        .route("/v1/code/owners/{owner}/hosts/{id}", axum::routing::delete(delete_host_connection).put(replace_host_token))
        .route("/v1/code/owners/{owner}/hosts/{id}/repos", get(host_connection_repos))
        .route("/v1/code/hosts", get(host_kinds))
        .route("/v1/code/hosts/hooks/{repo}", post(host_webhook))
        .route("/v1/code/repos", get(list_repos).post(create_repo))
        .route("/v1/code/search", get(search_documents))
        .route("/v1/code/review-requests", get(my_review_requests))
        .route("/v1/code/documents/{id}", get(get_document))
        .route(&repo(""), get(get_repo).patch(update_repo).delete(delete_repo))
        .route(&repo("/transfer"), post(transfer_repo))
        .route(&repo("/refs"), get(refs))
        .route(&repo("/clone-snapshot"), get(clone_snapshot))
        .route("/v1/code/clone-files/{owner}/{repo}/{generation}/{file}", get(clone_file))
        .route(&repo("/landings"), get(landings))
        .route(&repo("/tree/{rev}"), get(tree_root))
        .route(&repo("/tree/{rev}/"), get(tree_root))
        .route(&repo("/tree/{rev}/{*path}"), get(tree))
        .route(&repo("/blob/{rev}/{*path}"), get(blob))
        .route(&repo("/readme/{rev}"), get(readme))
        .route(&repo("/notebook/{rev}"), get(notebook))
        .route(&repo("/blame/{rev}/{*path}"), get(blame))
        .route(&repo("/leaks"), get(scan_leaks))
        .route(&repo("/webhooks"), get(list_webhooks).post(create_webhook))
        .route(&repo("/remote"), axum::routing::put(reconnect_repo))
        .route(&repo("/import"), post(retry_import))
        .route(&repo("/webhooks/{id}"), get(get_webhook).patch(update_webhook).delete(delete_webhook))
        .route(&repo("/webhooks/{id}/ping"), post(ping_webhook))
        .route(&repo("/webhooks/{id}/deliveries"), get(webhook_deliveries))
        .route(&repo("/webhooks/{id}/deliveries/{did}/redeliver"), post(redeliver_webhook))
        .route(&repo("/statuses/{rev}"), get(statuses).post(post_status))
        .route(&repo("/paths/{rev}"), get(paths))
        .route(&repo("/log"), get(log))
        .route(&repo("/changesets"), post(write_changeset))
        .route(&repo("/changesets/{id}"), get(changeset))
        .route(&repo("/compare/{spec}"), get(compare))
        .route(&repo("/land"), post(land))
        .route(&repo("/changes"), get(list_changes).post(create_change))
        .route(&repo("/changes/{number}"), get(change_by_number))
        .route(&repo("/work"), get(list_work).post(create_work))
        .route(&repo("/work/claim"), post(claim))
        .route(&repo("/work/{number}"), get(work_by_number))
        .route(&repo("/events"), get(events))
        .route(&repo("/queue"), get(queue))
        .route(&repo("/ci"), get(ci))
        .route(&repo("/ci/suggest"), post(ci_suggest))
        .route(&repo("/queue/pause"), post(pause_queue))
        .route(&repo("/queue/resume"), post(resume_queue))
        .route(&repo("/ci/reset"), post(reset_ci))
        .route(&repo("/audit"), get(audit))
        .route("/v1/code/changes/{id}", get(get_change).patch(update_change))
        .route("/v1/code/changes/{id}/enqueue", post(enqueue).delete(dequeue).patch(set_lane))
        .route("/v1/code/changes/{id}/approve-run", post(approve_run))
        .route("/v1/code/changes/{id}/revisions", get(change_revisions))
        .route("/v1/code/changes/{id}/events", get(change_events))
        .route("/v1/code/changes/{id}/revise", post(revise))
        .route("/v1/code/changes/{id}/land", post(land_change))
        .route("/v1/code/changes/{id}/close", post(close_change))
        .route("/v1/code/changes/{id}/revert", post(revert_change))
        .route("/v1/code/changes/{id}/reopen", post(reopen_change))
        .route("/v1/code/changes/{id}/update", post(update_branch))
        .route("/v1/code/changes/{id}/checks", post(report_check))
        .route("/v1/code/changes/{id}/preview", post(create_preview).delete(delete_preview))
        .route("/v1/code/changes/{id}/unstored/{fingerprint}", get(unstored_target))
        .route("/v1/code/changes/{id}/unstored/{fingerprint}/store", post(store_unstored))
        .route("/v1/code/work/{id}", get(get_work).patch(update_work))
        .route("/v1/code/work/{id}/heartbeat", post(heartbeat))
        .route("/v1/code/work/{id}/release", post(release))
        .route("/v1/code/work/{id}/complete", post(complete))
        .route("/v1/code/github", get(github))
        .route("/v1/code/github/installations", get(github_installations))
        .route("/v1/code/github/me", get(github_me).delete(github_disconnect))
        .route("/v1/code/github/me/authorize", post(github_authorize))
        .route("/v1/code/github/me/install", post(github_install))
        .route("/v1/code/github/me/repos", get(github_my_repos))
        .route("/v1/code/owners/{owner}/github", get(owner_github))
        .route("/v1/code/owners/{owner}/github/repos", get(owner_github_repos))
        .route("/v1/code/owners/{owner}/github/connect", post(owner_github_connect))
        .route("/v1/code/owners/{owner}/github/bind", post(owner_github_bind))
        .route("/v1/code/owners/{owner}/github/{installation}", axum::routing::delete(owner_github_unbind))
        .route("/v1/code/github/callback", get(github_callback))
        // GitHub sends payloads up to 25 MB (a push with many commits); axum's default is 2 MB.
        .route("/v1/code/github/webhook", post(github_webhook))
        .route("/v1/code/github/setup", get(github_setup))
        .merge(crate::review::api::routes())
        .merge(crate::ci::api::routes())
        .merge(crate::ci_runners::api::routes())
        .merge(crate::ci_runners::hosted::link::routes())
        .merge(crate::ci_runners::actions::api::routes(&code))
        .merge(crate::ai::api::routes())
        .merge(crate::agents::api::routes())
        .merge(crate::bots::api::routes())
        .merge(crate::chatops::api::routes())
        .merge(crate::inbox::routes())
        .merge(crate::milestones::routes())
        .merge(crate::collaborators::routes())
        .merge(crate::saved_replies::routes())
        .merge(crate::mine::routes())
        .merge(crate::feed::routes())
        .merge(crate::reactions::routes())
        .merge(crate::viewed::routes())
        .merge(crate::attachments::routes())
        .merge(crate::mail::routes())
        .merge(crate::auto_land::routes())
        .merge(crate::releases::routes())
        .merge(crate::archive::routes())
        // Writes carry file contents (base64 for binary): room for a file of MAX_WRITE_FILE.
        // The webhook route sets its own limit.
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
        .with_state(code.clone());
    let git_config = code_git::ServerConfig { memory_budget: Some(code.git_budget.clone()), ..code_git::ServerConfig::default() };
    let git = code_git::router(GitAdapter::new(code.clone()), git_config);
    // A scoped token's git request, decided by rolld's gate: roll code's git server takes the
    // gate's word for it (code_git::Vouched), named for the token. A user's own token reaches
    // only the repos that user can: checked here as them first.
    let git = git.layer(axum::middleware::from_fn_with_state(code.clone(), |State(code): S, mut req: axum::extract::Request, next: axum::middleware::Next| async move {
        // Whose profile a push counts on: the person a token of their own acts as (the git backend
        // sees only the token's name).
        let mut person = None;
        if let Some(g) = roll_auth::Grant::on(req.extensions()) {
            if let Some(user) = req.extensions().get::<roll_auth::SignedIn>().cloned() {
                if let Err(e) = code.user_may_git(&user, req.uri()) {
                    return e.into_response();
                }
                person = code.session_caller(&user).ok().and_then(|c| code.credit(&c));
            }
            let name = format!("token:{}", g.name);
            req.extensions_mut().insert(code_git::Vouched(name));
        }
        if req.uri().path().ends_with("/git-upload-pack")
            && let Some(who) = crate::git::whose(&code, &req)
        {
            req.extensions_mut().insert(who);
        }
        if req.uri().path().ends_with("/git-receive-pack") {
            let who = crate::git::pushes_for(&code, &req);
            req.extensions_mut().insert(who);
        }
        let reads = !req.uri().path().ends_with("/git-receive-pack");
        let answer = crate::profile::GIT_PERSON.scope(person, next.run(req)).await;
        match reads && answer.status() == StatusCode::SERVICE_UNAVAILABLE && code.git_budget.gate().is_closed() {
            true => crate::git::busy(&code),
            false => answer,
        }
    }));
    // Include cluster routing in the read worker: even looking up a repo's
    // owner can wait synchronously for a database connection. Pushes keep
    // their existing caller context and streaming unpacker.
    let routed = |router: Router| {
        if code.cluster().is_some() {
            router.layer(axum::middleware::from_fn_with_state(code.clone(), crate::cluster::route))
        } else {
            router
        }
    };
    // A bot's turn's token is served nothing but roll's own words before its turn is lowered
    // (crate::bots::lower::before_serving; docs/code/bots.md, "Its own sandbox"; with full access
    // on only). On git, after its admission (`serve_read`) and on the repo's owner.
    let lowering = || axum::middleware::from_fn_with_state(code.clone(), crate::bots::lower::before_serving);
    let git = routed(git.route_layer(lowering())).layer(axum::middleware::from_fn_with_state(code.clone(), crate::git::serve_read));
    // A write by a token the flow guard marked hands its marks to the bot turns and routines it
    // starts (crate::mcp_flow::handing), on the node that serves it.
    let api = api.route_layer(lowering()).layer(axum::middleware::from_fn_with_state(code.clone(), crate::mcp_flow::handing));
    let all = routed(api).merge(git);
    // The agents relay calls the rest of the API on a caller's behalf, like MCP tools. It's a
    // request extension on the outer router, so `all` itself never holds it (no cycle).
    let calls = crate::agents::ApiRouter(all.clone(), code.relay_api.clone());
    let all = all.layer(axum::Extension(calls));
    // MCP tools call the rest of the API on the caller's behalf (so they're routed the same way).
    let mcp = crate::mcp::routes(code.clone(), all.clone());
    let health = Router::new().route("/v1/code/health", get(health)).with_state(code.clone());
    let mut out = all.merge(mcp).merge(health);
    if let Some(cluster) = code.cluster() {
        out = out
            .merge(crate::cluster::internal_routes(code.clone(), cluster.clone()))
            .merge(cluster.router())
            // Requests from other nodes are verified (and their client address kept).
            .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
    }
    // Nothing roll code answers is a shared cache's unless its handler says so. A CDN in front
    // (Cloudflare on api.roll.sh) caches by the URL's extension and keeps no cookie in its key, so
    // a private repo's `…/archive/v1.zip`, `…/blame/main/app.js` or release file read with a
    // session would otherwise be served to anyone who asks the same URL.
    out.layer(axum::middleware::map_response(|mut res: Response| async move {
        res.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("private, no-cache"));
        res
    }))
}

/// `GET /v1/code/health`: 200 while this node can serve (for load balancers), else 503.
async fn health(State(code): S) -> Response {
    code.health().await
}

// ── info, names, owners ──

/// Server info, plus who the request is: the dashboard's sign-in checks a token against it.
async fn info(
    State(code): S,
    operator: Option<axum::Extension<roll_auth::Operator>>,
    user: Option<axum::Extension<roll_auth::SignedIn>>,
    ext: axum::http::Extensions,
    headers: axum::http::HeaderMap,
) -> Result<Json<Value>> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim().to_string());
    let resolved = match (&token, user) {
        (_, Some(axum::Extension(u))) if roll_auth::Grant::on(&ext).is_some() => code.session_caller(&u),
        _ if roll_auth::Grant::on(&ext).is_some() => Ok(Caller::Admin),
        (None, Some(axum::Extension(u))) => code.session_caller(&u),
        _ => code.caller(token.as_deref()),
    };
    // Who this caller reviews and comments as (so the UI knows which threads are theirs).
    let reviewer = resolved.as_ref().ok().and_then(|c| code.reviewer(c, &headers).ok()).map(|r| json!({ "kind": r.kind, "name": r.name }));
    // The reseal under the current deployment key (docs/secrets.md, "Key rotation"): whether the
    // previous key can go is the operator's question, never a scoped token's.
    let reseal = match &resolved {
        Ok(Caller::Admin) if roll_auth::Grant::on(&ext).is_none_or(|g| g.kind == roll_auth::GrantKind::Session) => {
            Some(code.resealed()?.map_or(json!({ "resealed": null }), |r| r.json()))
        }
        _ => None,
    };
    let mut caller = match resolved {
        Ok(Caller::Admin) => json!({ "kind": "admin", "owner": null }),
        Ok(Caller::Owner { name, orgs, .. }) => {
            // What a signed-in person reaches of their orgs' owners (docs/orgs.md), by the owner's
            // name, so pages show the actions the API will take from them.
            let mut reach = serde_json::Map::new();
            for (id, a) in orgs.0.iter() {
                if let Some(o) = code.db.owner_by_id(id)? {
                    let repos = a.repos.map(|p| match p {
                        crate::RepoPermission::Read => "read",
                        crate::RepoPermission::Write => "write",
                        crate::RepoPermission::Admin => "admin",
                    });
                    reach.insert(o.name, json!({ "repos": repos, "manages": a.manages }));
                }
            }
            json!({ "kind": "owner", "owner": name, "orgs": reach })
        }
        Ok(Caller::App { name, .. }) => json!({ "kind": "app", "owner": null, "app": name }),
        Ok(Caller::Anonymous) => json!({ "kind": "anonymous", "owner": null }),
        Err(_) => json!({ "kind": "invalid", "owner": null }),
    };
    caller["reviewer"] = reviewer.unwrap_or(Value::Null);
    let mut out = json!({
        "storage": code.config.storage,
        "git_url": code.config.git_url,
        "repos": code.db.count_repos()?,
        "stats": code.stats()?,
        "github": { "configured": code.github_hub().is_some() },
        // `operator`: rolld's gate found its operator token (ROLL_ADMIN_TOKEN) on this request.
        "auth": { "required": code.config.locked(), "operator": operator.is_some(), "caller": caller },
    });
    if let Some(r) = reseal {
        out["reseal"] = r;
    }
    Ok(Json(out))
}

/// Needs no caller: a name check runs before sign-in, often with a stale token in the browser, so a bad
/// token is an anonymous one here and never a 401. Only an admin learns that roll's own names are theirs.
async fn check_name(State(code): S, caller: std::result::Result<Caller, Error>, Path(name): Path<String>) -> Result<Json<Value>> {
    let caller = caller.unwrap_or(Caller::Anonymous);
    Ok(Json(code.check_name(&caller, &name)?))
}

async fn check_repo_name(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    Ok(Json(code.check_repo_name(&caller, &owner, &repo)?))
}

async fn list_owners(State(code): S, caller: Caller) -> Result<Json<Vec<Owner>>> {
    let mut owners = code.db.owners()?;
    if caller != Caller::Admin {
        // `repos_count` counts what this caller can see, as on `GET /owners/{owner}`.
        let repos = code.db.repos(None)?;
        for o in &mut owners {
            o.repos_count = repos.iter().filter(|r| r.owner_id == o.id && Code::can_read(&caller, r)).count() as u64;
        }
    }
    Ok(Json(owners))
}

async fn create_owner(State(code): S, caller: Caller, Body(b): Body) -> Result<(StatusCode, Json<Owner>)> {
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = match b.get("kind").and_then(Value::as_str) {
        None | Some("user") => OwnerKind::User,
        Some("org") => OwnerKind::Org,
        Some(k) => return Err(Error::Invalid(format!("kind must be user or org, not {k}"))),
    };
    let o = code.create_owner(&caller, name, kind, b.get("display_name").and_then(Value::as_str))?;
    Ok((StatusCode::CREATED, Json(o)))
}

/// How many days of landings an owner's page gets (`merges_yearly`).
const YEAR_DAYS: i64 = 365;

async fn get_owner(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    // A year of landings, a count a day, across the repos this caller reads: never a private
    // repo's activity to someone who can't see it.
    let mut yearly = vec![0u64; YEAR_DAYS as usize];
    let rows: Vec<RepoRow> = code.db.repos(Some(&o.id))?.into_iter().filter(|r| Code::can_read(&caller, r)).collect();
    for r in &rows {
        for (day, (_, n)) in yearly.iter_mut().zip(code.store.land_daily(&r.id, YEAR_DAYS)?) {
            *day += n;
        }
    }
    let repos = code.repo_views(&caller, &rows).await?;
    let mut v = serde_json::to_value(&o).map_err(|e| Error::Internal(e.into()))?;
    v["merges_yearly"] = json!(yearly);
    v["repos_count"] = json!(repos.len());
    v["repos"] = serde_json::to_value(repos).map_err(|e| Error::Internal(e.into()))?;
    Ok(Json(v))
}

async fn update_owner(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Owner>> {
    Ok(Json(code.update_owner(&caller, &owner, &b)?))
}

async fn create_token(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let name = b.get("name").and_then(Value::as_str).unwrap_or("token");
    Ok((StatusCode::CREATED, Json(code.create_token(&caller, &owner, name)?)))
}

async fn list_tokens(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Vec<Value>>> {
    Ok(Json(code.list_tokens(&caller, &owner)?))
}

async fn revoke_token(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<StatusCode> {
    code.revoke_token(&caller, &owner, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

// ── hosts (docs/code/hosts.md) ──

async fn host_kinds() -> Json<Value> {
    Json(crate::hosts::kinds())
}

async fn list_host_connections(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    Ok(Json(code.host_connections(&caller, &owner)?))
}

async fn create_host_connection(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<crate::hosts::connections::Connection>)> {
    Ok((StatusCode::CREATED, Json(code.create_host_connection(&caller, &owner, &b).await?)))
}

async fn delete_host_connection(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>) -> Result<StatusCode> {
    code.delete_host_connection(&caller, &owner, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn replace_host_token(State(code): S, caller: Caller, Path((owner, id)): Path<(String, String)>, Body(b): Body) -> Result<Json<crate::hosts::connections::Connection>> {
    Ok(Json(code.replace_host_token(&caller, &owner, &id, &b).await?))
}

async fn host_connection_repos(
    State(code): S,
    caller: Caller,
    Path((owner, id)): Path<(String, String)>,
    Q(q): Q<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>> {
    Ok(Json(code.host_connection_repos(&caller, &owner, &id, &q).await?))
}

/// A host's webhook for one connected repo: verified with that repo's secret, not a roll token
/// (Azure DevOps sends its own `Authorization`).
async fn host_webhook(State(code): S, Path(repo): Path<String>, req: axum::extract::Request) -> Result<StatusCode> {
    crate::hosts::inbox::webhook(code, repo, req).await
}

// ── repos ──

#[derive(Deserialize)]
struct OwnerQuery {
    owner: Option<String>,
    topic: Option<String>,
}

async fn list_repos(State(code): S, caller: Caller, Q(q): Q<OwnerQuery>) -> Result<Json<Vec<Repo>>> {
    let owner_id = match q.owner.as_deref().filter(|o| !o.is_empty()) {
        Some(o) => Some(code.owner_or_404(o)?.id),
        None => None,
    };
    let rows: Vec<RepoRow> = match q.topic.as_deref().filter(|t| !t.is_empty()) {
        None => code.db.repos(owner_id.as_deref())?,
        // Nothing is filed under a word that isn't a topic.
        Some(t) => match crate::stars::topic(t) {
            Some(t) => code.db.repos_about(owner_id.as_deref(), Some(&t))?,
            None => Vec::new(),
        },
    };
    let rows: Vec<RepoRow> = rows.into_iter().filter(|r| Code::can_read(&caller, r)).collect();
    Ok(Json(code.repo_views(&caller, &rows).await?))
}

async fn create_repo(State(code): S, caller: Caller, headers: axum::http::HeaderMap, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    // A bot's turn makes it where the turn works, or asks its person (docs/code/bots.md §4.5).
    if caller.bot().is_some() {
        return crate::bots::place::create_repo(&code, &caller, &headers, &b).await;
    }
    let r = code.create_repo(&caller, &b).await?;
    Ok((StatusCode::CREATED, Json(serde_json::to_value(code.repo_view(&caller, &r).await?).map_err(|e| Error::Internal(e.into()))?)))
}

async fn get_repo(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Repo>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.repo_view(&caller, &r).await?))
}

/// `{owner}`: move the repo to another owner the caller manages (an org, docs/orgs.md).
async fn transfer_repo(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<Json<Repo>> {
    // The caller is checked before the body, so a denial says nothing about the body.
    let to = b.get("owner").and_then(Value::as_str).unwrap_or_default();
    let r = code.transfer_repo(&caller, &owner, &repo, to)?;
    Ok(Json(code.repo_view(&caller, &r).await?))
}

async fn update_repo(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<Json<Repo>> {
    let r = code.update_repo(&caller, &owner, &repo, &b).await?;
    Ok(Json(code.repo_view(&caller, &r).await?))
}

/// Connect a repo to its host again: another of the owner's connections (a rotated token, another
/// account), or a plain remote's new login.
async fn reconnect_repo(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<Json<Repo>> {
    let r = code.reconnect_repo(&caller, &owner, &repo, &b).await?;
    Ok(Json(code.repo_view(&caller, &r).await?))
}

/// Import a connected repo's history again after its import failed.
async fn retry_import(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Repo>> {
    let r = code.retry_import(&caller, &owner, &repo).await?;
    Ok(Json(code.repo_view(&caller, &r).await?))
}

async fn delete_repo(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<StatusCode> {
    code.delete_repo(&caller, &owner, &repo).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── reading ──

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    kinds: Option<String>,
    limit: Option<usize>,
}

/// Changes and work items in the caller's own repos that mention `q`: the `search` tool's route
/// (ChatGPT's deep research), each result with its id for `GET /v1/code/documents/{id}`.
async fn search_documents(State(code): S, caller: Caller, parts: Parts, Q(q): Q<SearchQuery>) -> Result<Json<Value>> {
    // A scoped grant (the operator's caller here, narrowed by the gate) keeps only the repos it may
    // read before the page is cut.
    let reader = code.grant_reach.get().and_then(|r| r.reader(&parts.extensions));
    let reads = |repo: &str| reader.as_ref().is_none_or(|r| r(repo));
    Ok(Json(code.search_documents(&caller, &Asker::of(&caller, &parts), &q.q, q.kinds.as_deref(), q.limit.unwrap_or(20), &reads).await?))
}

/// One change (`chg_…`) or work item (`wi_…`) of the caller's own repos as a document: the
/// `fetch` tool's route.
async fn get_document(State(code): S, caller: Caller, parts: Parts, Path(id): Path<String>) -> Result<Json<Value>> {
    Ok(Json(code.document(&caller, &Asker::of(&caller, &parts), &id).await?))
}

#[derive(Deserialize)]
struct LandingsQuery {
    after: Option<i64>,
    limit: Option<usize>,
    /// `1`: no landings, only the newest place (a reader starting from now).
    latest: Option<u8>,
}

/// `GET /v1/code/repos/{owner}/{repo}/landings?after=&limit=&latest=1`: what landed on the repo
/// after a place in the land log, oldest first, each as its `landed` event's data (MCP Events'
/// `code.landed`); `next` is the place to ask from again.
async fn landings(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Q(q): Q<LandingsQuery>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    match (q.latest, q.after) {
        (Some(1), None) => return Ok(Json(json!({ "events": [], "next": code.store.land_log_head()? }))),
        (Some(1), Some(_)) => return Err(Error::Invalid("latest=1 starts from now: leave out after".into())),
        (Some(_), _) => return Err(Error::Invalid("latest is 1 or left out".into())),
        (None, _) => {}
    }
    let (events, next) = code.landings_after(&r.id, q.after.unwrap_or(0), q.limit.unwrap_or(100).clamp(1, 500))?;
    Ok(Json(json!({ "events": events, "next": next })))
}

async fn clone_reader(code: &Arc<Code>, owner: &str, repo: &str, parts: &mut Parts) -> Result<RepoRow> {
    // The same live, single-repo machine grant as git fetch. It opens no other API.
    if let Some(t) = token(parts).filter(|t| t.starts_with(crate::agents::GRANT_PREFIX)) {
        let grant = crate::agents::grant(code, &t)?.ok_or(Error::Unauthorized)?;
        let r = code.repo_by_id(&grant.repo_id)?;
        if !r.full_name().eq_ignore_ascii_case(&format!("{owner}/{repo}")) {
            return Err(Error::NotFound(format!("repository {owner}/{repo}")));
        }
        Ok(r)
    } else {
        let caller = Caller::from_request_parts(parts, code).await?;
        code.readable(&caller, owner, repo)
    }
}

async fn clone_file(
    State(code): S,
    Path((owner, repo, generation, file)): Path<(String, String, String, String)>,
    mut parts: Parts,
) -> Result<Response> {
    let r = clone_reader(&code, &owner, &repo, &mut parts).await?;
    code_git::server::offload(async move { code.clone_file(&r, &generation, &file, parts).await })
        .await.map_err(anyhow::Error::from)?
}

async fn clone_snapshot(State(code): S, Path((owner, repo)): Path<(String, String)>, mut parts: Parts) -> Result<Response> {
    let r = clone_reader(&code, &owner, &repo, &mut parts).await?;
    let snapshot = code_git::server::offload(async move { code.clone_snapshot(&r).await }).await
        .map_err(anyhow::Error::from)??;
    Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(snapshot)).into_response())
}

#[derive(Deserialize)]
struct RefsQuery {
    /// Only the refs at these changesets (comma-separated, 200 at most): a history page's marks.
    at: Option<String>,
    /// Only the refs whose name is this path or a prefix of it at a `/` (a pasted address's
    /// `feature/login/src/a.ts`: which branch or tag it starts with).
    within: Option<String>,
}

async fn refs(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Q(q): Q<RefsQuery>) -> Result<Json<Vec<Value>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let at: Option<std::collections::HashSet<&str>> = q.at.as_deref().map(|a| a.split(',').map(str::trim).filter(|s| !s.is_empty()).collect());
    if at.as_ref().is_some_and(|a| a.len() > 200) {
        return Err(Error::Invalid("at names 200 changesets at most".into()));
    }
    // A page's marks or a pasted address's branch: looked up, never every ref read.
    if at.is_some() || q.within.is_some() {
        let at: Vec<&str> = at.map(|a| a.into_iter().collect()).unwrap_or_default();
        let mut found = code.refs_view_matching(&r, &at, q.within.as_deref())?;
        found.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        return Ok(Json(found));
    }
    let all = code.refs_view(&r)?;
    Ok(Json(all))
}

#[derive(Deserialize)]
struct TreeQuery {
    /// `1`: each folder holding only a folder says the run past it (`fold`), as the file table shows it.
    fold: Option<String>,
}

async fn tree_root(State(code): S, caller: Caller, parts: Parts, Path((owner, repo, rev)): Path<(String, String, String)>, Q(q): Q<TreeQuery>) -> Result<Response> {
    tree_at(code, caller, parts, owner, repo, rev, String::new(), q).await
}

async fn tree(
    State(code): S,
    caller: Caller,
    parts: Parts,
    Path((owner, repo, rev, path)): Path<(String, String, String, String)>,
    Q(q): Q<TreeQuery>,
) -> Result<Response> {
    tree_at(code, caller, parts, owner, repo, rev, path, q).await
}

#[allow(clippy::too_many_arguments)]
async fn tree_at(code: Arc<Code>, caller: Caller, parts: Parts, owner: String, repo: String, rev: String, path: String, q: TreeQuery) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    // A long list has its room before it's made.
    let cs = code.resolve_rev(&r, &rev)?;
    let bytes = code.store.folder_bytes(&r.id, &cs, &path)?.unwrap_or(0);
    let room = code.files.folder(&caller, client_ip(&parts.extensions), bytes).await?;
    let mut v = code.tree_view(&Asker::of(&caller, &parts), &r, &rev, &path, matches!(q.fold.as_deref(), Some("1" | "true"))).await?;
    // A fork's tree names its own files (MCP's lockdown), the root's too.
    let cs = v["changeset"].as_str().map(str::to_string);
    let outside = code.mark_at(&Asker::of(&caller, &parts), &r, cs.as_deref(), &mut v, &["entries"]).await?;
    if room.is_none() {
        return Ok(Json(v).into_response());
    }
    let list = serde_json::to_vec(&v).map_err(|e| Error::Internal(e.into()))?;
    drop(v);
    let n = list.len();
    needs_no_repo(&parts.extensions);
    let mut resp = code.files.send(list.into(), room, within(&parts.extensions)).into_response();
    // (It's sent in pieces, which nobody looks into for the mark.)
    if outside {
        resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, HeaderValue::from_static("true"));
    }
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(n));
    Ok(resp)
}

/// Where a request is from, for what it takes of the node.
fn client_ip(ext: &axum::http::Extensions) -> Option<std::net::IpAddr> {
    roll_cluster::client_in(ext)?.parse().ok()
}

/// All that's still to do is to send it, which may take long: its repo may move to another node meanwhile.
fn needs_no_repo(ext: &axum::http::Extensions) {
    if let Some(code_git::Planned(done)) = ext.get() {
        done();
    }
}

/// A tool's request, on the node that it came to: it's answered within this process.
fn within(ext: &axum::http::Extensions) -> bool {
    ext.get::<roll_auth::mcp::McpCall>().is_some()
}

async fn blob(
    State(code): S,
    caller: Caller,
    method: axum::http::Method,
    headers: axum::http::HeaderMap,
    ext: axum::http::Extensions,
    Path((owner, repo, rev, path)): Path<(String, String, String, String)>,
) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    // A HEAD says what the file is (its size, its type by name, its changeset) without reading its
    // bytes: the dashboard asks before it downloads one too big to show.
    if method == axum::http::Method::HEAD {
        let cs = code.resolve_rev(&r, &rev)?;
        let e = code.store.entry(&r.id, &cs, &path)?.filter(|e| e.file_mode().is_some()).ok_or_else(|| Error::NotFound(format!("file {path}")))?;
        let size = code.store.blob_size(&r.id, &e.oid)?.unwrap_or(0);
        let mut resp = StatusCode::OK.into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(render::content_type(&path, &[])));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
        if let Ok(v) = HeaderValue::from_str(&cs_id(&cs)) {
            h.insert("x-roll-changeset", v);
        }
        if let Ok(v) = HeaderValue::from_str(&e.oid.hex()) {
            h.insert(header::ETAG, v);
        }
        h.insert(header::CACHE_CONTROL, blob_cache(&r, &rev));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(resp);
    }
    let (cs, file, room) = code.blob(&r, &rev, &path, &caller, client_ip(&ext)).await?;
    let outside = code.outside_at(&Asker::by(&caller, &ext, &headers), &r, &cs).await?;
    needs_no_repo(&ext);
    // A range of it (a video seeking, Safari's player asks for nothing else): RFC 9110's, the
    // whole file when an `If-Range` names another version.
    let size = file.data.len() as u64;
    let etag = file.oid.hex();
    let header_str = |n: header::HeaderName| headers.get(n).and_then(|v| v.to_str().ok());
    let range = match header_str(header::IF_RANGE) {
        Some(v) if v.trim().trim_matches('"') != etag => None,
        _ => crate::releases::byte_range(header_str(header::RANGE), size),
    };
    let mut resp = match &range {
        Some(Err(())) => {
            let mut res = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                res.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            res
        }
        Some(Ok(span)) => {
            let part = file.data.slice(span.start as usize..span.end as usize);
            // (A small part keeps no large file.)
            let part = if part.len() < file.data.len() / 2 { axum::body::Bytes::copy_from_slice(&part) } else { part };
            let n = part.len();
            let mut res = code.files.send(part, room, within(&ext)).into_response();
            res.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(n));
            *res.status_mut() = StatusCode::PARTIAL_CONTENT;
            if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{size}", span.start, span.end - 1)) {
                res.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            res
        }
        None => {
            let mut res = code.files.send(file.data.clone(), room, within(&ext)).into_response();
            res.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(size));
            res
        }
    };
    let h = resp.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    let content_type = render::content_type(&path, &file.data);
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Documents a browser would open as a page on api.roll.sh download instead (`<img>` still
    // shows an SVG); everything else is inert: text/plain, images, fonts, video.
    if render::opens_as_page(content_type) {
        h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
    }
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"));
    if let Ok(v) = HeaderValue::from_str(&cs_id(&cs)) {
        h.insert("x-roll-changeset", v);
    }
    // A file in a fork's change is its author's text (MCP's lockdown), which bytes can't say.
    if outside {
        h.insert(roll_auth::lockdown::OUTSIDE_HEADER, HeaderValue::from_static("true"));
    }
    if let Ok(v) = HeaderValue::from_str(&file.oid.hex()) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, blob_cache(&r, &rev));
    Ok(resp)
}

/// A file's `Cache-Control`: a full changeset id never changes what it points at, so a browser that
/// read it may keep it. Who may read it does change: a shared cache asks again after a minute, and
/// never answers with an older copy while roll doesn't answer it, so a repo made private is closed
/// there too. A private repo's bytes are only ever the reader's browser's to keep, never a shared
/// cache's (a CDN's key holds no cookie).
fn blob_cache(r: &RepoRow, rev: &str) -> HeaderValue {
    let immutable = rev.trim_start_matches("cs_").len() == 64;
    let public = r.visibility == crate::model::Visibility::Public;
    HeaderValue::from_static(match (public, immutable) {
        (true, true) => "public, max-age=31536000, s-maxage=60, proxy-revalidate, immutable",
        (true, false) => "no-cache",
        (false, true) => "private, max-age=31536000, immutable",
        (false, false) => "private, no-cache",
    })
}

async fn blame(
    State(code): S,
    caller: Caller,
    parts: Parts,
    Path((owner, repo, rev, path)): Path<(String, String, String, String)>,
) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let mut v = code.blame_view(&Asker::of(&caller, &parts), &r, &rev, &path).await?;
    // A fork's lines and its changesets' messages are its author's (MCP's lockdown).
    let cs = v["changeset"].as_str().map(str::to_string);
    if code.mark_at(&Asker::of(&caller, &parts), &r, cs.as_deref(), &mut v, &[]).await? {
        code.mark_listed(&Asker::of(&caller, &parts), &r, cs.as_deref(), &mut v, ("ranges", "changeset")).await?;
    }
    code.name_authors(&r, &mut v).await;
    Ok(Json(v))
}

// ── webhooks and commit statuses ──

/// Secrets' values in the default branch (docs/secrets.md, "Leaked secrets don't land"): where,
/// never what. For the repo's managers: it confirms which line holds which secret.
async fn scan_leaks(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Q(q): Q<LeakQuery>) -> Result<Json<crate::secret_leaks::LeakScan>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let history = q.history.unwrap_or(0);
    if history > crate::secret_leaks::SCAN_HISTORY_MAX {
        return Err(Error::Invalid(format!("history is a number of commits, at most {}", crate::secret_leaks::SCAN_HISTORY_MAX)));
    }
    Ok(Json(code.scan_leaks(&r, history).await?))
}

#[derive(serde::Deserialize)]
struct LeakQuery {
    /// Also walk this many first-parent commits of the default branch.
    history: Option<usize>,
}

async fn list_webhooks(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Vec<Value>>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.list_webhooks(&r)?))
}

async fn create_webhook(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok((StatusCode::CREATED, Json(code.create_webhook(&caller, &r, &b)?)))
}

async fn get_webhook(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.get_webhook(&r, &id)?))
}

async fn update_webhook(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.update_webhook(&caller, &r, &id, &b)?))
}

async fn delete_webhook(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<StatusCode> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    code.delete_webhook(&caller, &r, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn ping_webhook(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok((StatusCode::ACCEPTED, Json(code.ping_webhook(&caller, &r, &id)?)))
}

async fn webhook_deliveries(State(code): S, caller: Caller, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<Json<Vec<Value>>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.webhook_deliveries(&caller, &r, &id)?))
}

async fn redeliver_webhook(
    State(code): S,
    caller: Caller,
    Path((owner, repo, id, did)): Path<(String, String, String, String)>,
) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.redeliver_webhook(&caller, &r, &id, &did)?))
}

async fn statuses(State(code): S, caller: Caller, parts: Parts, Path((owner, repo, rev)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let mut v = code.get_statuses(&r, &rev)?;
    // At a fork's revision, CI running its code (or its own workflow on GitHub) wrote these
    // statuses' descriptions (MCP's lockdown).
    let cs = v["changeset"].as_str().map(str::to_string);
    code.mark_at(&Asker::of(&caller, &parts), &r, cs.as_deref(), &mut v, &["statuses"]).await?;
    Ok(Json(v))
}

async fn post_status(State(code): S, caller: Caller, Path((owner, repo, rev)): Path<(String, String, String)>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    Ok((StatusCode::CREATED, Json(code.post_status(&caller, &r, &rev, &b)?)))
}

#[derive(Deserialize)]
struct PathQuery {
    path: Option<String>,
}

async fn readme(
    State(code): S,
    caller: Caller,
    Path((owner, repo, rev)): Path<(String, String, String)>,
    Q(q): Q<PathQuery>,
) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.readme(&r, &rev, q.path.as_deref()).await?))
}

async fn notebook(
    State(code): S,
    caller: Caller,
    Path((owner, repo, rev)): Path<(String, String, String)>,
    Q(q): Q<PathQuery>,
) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let path = q.path.filter(|p| !p.trim_matches('/').is_empty()).ok_or_else(|| Error::Invalid("path names the notebook".into()))?;
    Ok(Json(code.notebook(&r, &rev, &path).await?))
}

async fn paths(State(code): S, caller: Caller, parts: Parts, Path((owner, repo, rev)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.paths(&Asker::of(&caller, &parts), WAITS, &r, &rev).await?))
}

#[derive(Deserialize)]
struct LogQuery {
    rev: Option<String>,
    path: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    /// The author's name or email holds it (any case).
    author: Option<String>,
    /// The message holds it (any case).
    q: Option<String>,
    /// Authored at or after / before (unix seconds).
    since: Option<i64>,
    until: Option<i64>,
    /// `1`: a file's history goes on past its renames (with edits too: half its lines shared).
    follow: Option<String>,
}

async fn log(State(code): S, caller: Caller, parts: Parts, Path((owner, repo)): Path<(String, String)>, Q(q): Q<LogQuery>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let follow = matches!(q.follow.as_deref(), Some("1" | "true"));
    let author_emails = match q.author.as_deref() {
        Some(a) => code.addresses_in(&r, a).await,
        None => Vec::new(),
    };
    let filter = code_store::LogQuery { author: q.author.clone(), author_emails, text: q.q.clone(), since: q.since, until: q.until, follow, ..Default::default() };
    // (Once for all of it, wherever a branch is by the end.)
    let at = |rev: Option<&str>| rev.filter(|rev| !rev.trim().is_empty()).map(|rev| code.resolve_rev(&r, rev)).transpose().map(|cs| cs.as_ref().map(cs_id));
    let (rev, cursor) = (at(q.rev.as_deref())?, at(q.cursor.as_deref())?);
    let mut v = code.log_view(&Asker::of(&caller, &parts), &r, rev.as_deref(), q.path.as_deref(), q.limit.unwrap_or(0), cursor.as_deref(), filter).await?;
    // A fork's own changesets' messages are its author's (MCP's lockdown); landed ones aren't.
    let asker = Asker::of(&caller, &parts);
    let mut outside = code.mark_at(&asker, &r, rev.as_deref(), &mut v, &[]).await?;
    // A page that goes on is what lies before its cursor, whichever history that's in.
    let mut tip = rev.as_deref();
    if let Some(c) = &cursor
        && !(outside && code.is_of(&asker, &r, rev.as_deref().unwrap_or_default(), c).await?)
    {
        tip = Some(c);
        outside |= code.mark_at(&asker, &r, tip, &mut v, &[]).await?;
    }
    if outside || cursor.is_some() {
        code.mark_listed(&asker, &r, tip, &mut v, ("items", "id")).await?;
    }
    code.name_authors(&r, &mut v).await;
    Ok(Json(v))
}

async fn changeset(State(code): S, caller: Caller, parts: Parts, Path((owner, repo, id)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let mut v = code.changeset_view(&r, &id).await?;
    // A fork's changeset: its message and its patches are its author's (MCP's lockdown).
    let cs = v["id"].as_str().map(str::to_string);
    code.mark_at(&Asker::of(&caller, &parts), &r, cs.as_deref(), &mut v, &["files"]).await?;
    code.name_authors(&r, &mut v).await;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct FormatQuery {
    format: Option<String>,
}

/// `?format=diff`: the files' unified diffs as one text/plain body (what review bots read).
async fn compare(
    State(code): S,
    caller: Caller,
    parts: Parts,
    Path((owner, repo, spec)): Path<(String, String, String)>,
    Q(q): Q<FormatQuery>,
) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    // `base...head`: from where head left base (git diff's and GitHub's); `base..head`: tree to tree.
    let (base, head, three) = match spec.split_once("...") {
        Some((b, h)) => (b, h, true),
        None => spec.split_once("..").map(|(b, h)| (b, h, false)).ok_or_else(|| Error::Invalid("compare takes base...head or base..head".into()))?,
    };
    let mut v = code.compare_view(&Asker::of(&caller, &parts), &r, base, head, three).await?;
    // A fork's head: its patches and its own changesets' messages are its author's (MCP's lockdown).
    // Either side: a fork's head, or a fork's revision as the base (its lines come back removed).
    let (to, from) = (v["head"].as_str().map(str::to_string), v["base"].as_str().map(str::to_string));
    let asker = Asker::of(&caller, &parts);
    let outside = code.mark_at(&asker, &r, to.as_deref(), &mut v, &["files"]).await? || code.mark_at(&asker, &r, from.as_deref(), &mut v, &["files"]).await?;
    if outside {
        code.mark_listed(&asker, &r, to.as_deref(), &mut v, ("changesets", "id")).await?;
    }
    match q.format.as_deref() {
        None | Some("json") => {
            code.name_authors(&r, &mut v).await;
            Ok(Json(v).into_response())
        }
        Some("diff" | "patch") => {
            let mut out = String::new();
            for f in v["files"].as_array().into_iter().flatten() {
                let path = f["path"].as_str().unwrap_or("");
                match f["old_path"].as_str() {
                    Some(old) if f["change"] == "renamed" => {
                        out.push_str(&format!("diff --git a/{old} b/{path}\n"));
                        if let (Some(was), Some(now)) = (f["old_mode"].as_str(), f["mode"].as_str())
                            && was != now
                        {
                            out.push_str(&format!("old mode {was}\nnew mode {now}\n"));
                        }
                        out.push_str(&format!("similarity index 100%\nrename from {old}\nrename to {path}\n"));
                    }
                    _ => out.push_str(&format!("diff --git a/{path} b/{path}\n")),
                }
                match f["patch"].as_str() {
                    Some(p) => out.push_str(p),
                    None if f["binary"] == true => out.push_str("Binary files differ\n"),
                    None => out.push_str("(diff too large to show)\n"),
                }
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            // Never cut silently: what the compare left out is named at the end and in a header.
            let total = v["files_total"].as_u64().unwrap_or(0);
            let shown = v["files"].as_array().map_or(0, |f| f.len() as u64);
            if total > shown {
                out.push_str(&format!("# roll: {} more changed files aren't in this diff (a compare holds the first {shown})\n", total - shown));
            }
            let mut resp = ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], out).into_response();
            resp.headers_mut().insert("x-roll-files-total", HeaderValue::from(total));
            if outside {
                resp.headers_mut().insert(roll_auth::lockdown::OUTSIDE_HEADER, HeaderValue::from_static("true"));
            }
            Ok(resp)
        }
        Some(f) => Err(Error::Invalid(format!("format is json or diff, not {f}"))),
    }
}

// ── writing and landing ──

fn write_files(b: &Value) -> Result<WriteFiles> {
    serde_json::from_value(b.clone()).map_err(|e| Error::Invalid(e.to_string()))
}

async fn write_changeset(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Body(b): Body,
) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let mut w = write_files(&b)?;
    w.changeset = None;
    let cs = code.write(&r, &caller, &w).await?;
    // The content is stored: not held while the answer is made.
    drop((b, w));
    // It's written, so its answer never fails for want of room (a retry would write it again): its
    // patches are null then.
    Ok((StatusCode::CREATED, Json(code.changeset_json(&r, &cs, crate::diff_room::WRITTEN).await?)))
}

/// 200 for a landing, 202 when it was queued.
fn landed_or_queued(body: Value) -> (StatusCode, Json<Value>) {
    let status = if body.get("status").and_then(Value::as_str) == Some("queued") { StatusCode::ACCEPTED } else { StatusCode::OK };
    (status, Json(body))
}

fn bypass(b: &Value) -> Result<bool> {
    match b.get("bypass") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(Error::Invalid("bypass must be true or false".into())),
    }
}

fn lane(b: &Value) -> Result<Lane> {
    match b.get("lane").and_then(Value::as_str) {
        None => Ok(Lane::Normal),
        Some(l) => Lane::parse(l).ok_or_else(|| Error::Invalid("lane is urgent or normal".into())),
    }
}

async fn land(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Body(b): Body,
) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    Code::refuse_bot_land(&caller)?;
    let w = write_files(&b)?;
    let ref_name = b.get("ref").and_then(Value::as_str).map(|s| short_ref(s.trim()));
    Ok(landed_or_queued(code.land_api(&r, &caller, &w, ref_name.as_deref(), bypass(&b)?).await?))
}

// ── changes ──

#[derive(Deserialize)]
struct ChangesQuery {
    /// One state or several, comma-separated (`open,queued,conflict`: what's in flight).
    state: Option<String>,
    /// Only changes numbered below this: the next page after one ending at it.
    before: Option<i64>,
    /// Only changes whose title holds these words (any case).
    q: Option<String>,
    /// 1–200 (default 200).
    limit: Option<usize>,
    /// By this author (`@me`: the caller), any case.
    author: Option<String>,
    /// With this label, any case.
    label: Option<String>,
    /// Waiting on this person's review at its head (`@me`: the caller, a bot's token as its bot).
    review_requested: Option<String>,
    /// `true`: only drafts; `false`: none.
    draft: Option<bool>,
    /// Assigned to this person (`@me`: the caller), any case; `none`: to nobody.
    assignee: Option<String>,
    /// In this milestone (its number); `none`: in none; `*`: in any.
    milestone: Option<String>,
    /// `created` (its number), `updated` or `comments`; `direction` `desc` (the default) or `asc`.
    sort: Option<String>,
    direction: Option<String>,
    /// A sorted list's page, from 1 (`limit` rows each); `before` pages only the default order.
    page: Option<usize>,
}

fn is_me(v: Option<&str>) -> bool {
    v.is_some_and(|v| v.trim().eq_ignore_ascii_case("@me"))
}

/// A list's filter on a name (a label, a person): trimmed, none when empty, at most 100 bytes.
fn name_filter(v: Option<&str>) -> Result<Option<&str>> {
    let v = v.map(str::trim).filter(|v| !v.is_empty());
    if v.is_some_and(|v| v.len() > 100) {
        return Err(Error::Invalid("a filter's name is at most 100 bytes".into()));
    }
    Ok(v)
}

/// A list's filter on a person: `name_filter`'s, with `@me` the caller (a person, or a bot's
/// token by its owner's name).
fn person_filter<'a>(caller: &'a Caller, v: Option<&'a str>) -> Result<Option<&'a str>> {
    match name_filter(v)? {
        Some(v) if is_me(Some(v)) => match caller {
            Caller::Owner { name, .. } => Ok(Some(name.as_str())),
            _ => Err(Error::Invalid("@me needs a person's or a bot's token".into())),
        },
        v => Ok(v),
    }
}

/// The open changes waiting on the caller's review, across the repos they read.
async fn my_review_requests(State(code): S, caller: Caller) -> Result<Json<Vec<serde_json::Value>>> {
    Ok(Json(code.review_requests_for(&caller)?))
}

/// A list's order and how many rows its page skips: `sort` and `direction` (GitHub's), `page` from
/// 1. `before` (a number) pages only the default order, newest first.
fn list_order(sort: Option<&str>, direction: Option<&str>, page: Option<usize>, before: Option<i64>, limit: usize) -> Result<(Option<crate::db::ListSort>, usize)> {
    let sort = crate::db::ListSort::parse(sort, direction).map_err(Error::Invalid)?;
    if before.is_some() && sort.is_some_and(|s| s != crate::db::ListSort { by: crate::db::SortBy::Created, asc: false }) {
        return Err(Error::Invalid("before pages only the newest-first order: use page".into()));
    }
    let page = page.unwrap_or(1);
    if !(1..=1000).contains(&page) {
        return Err(Error::Invalid("page is 1-1000".into()));
    }
    Ok((sort, (page - 1) * limit))
}

async fn list_changes(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Q(q): Q<ChangesQuery>,
) -> Result<Json<Vec<Change>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let states = q
        .state
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| ChangeState::parse(s).ok_or_else(|| Error::Invalid(format!("unknown state {s}"))))
        .collect::<Result<Vec<_>>>()?;
    if q.q.as_deref().is_some_and(|t| t.len() > 200) {
        return Err(Error::Invalid("q is at most 200 bytes".into()));
    }
    let limit = q.limit.unwrap_or(200);
    if !(1..=200).contains(&limit) {
        return Err(Error::Invalid("limit is 1–200".into()));
    }
    let author = person_filter(&caller, q.author.as_deref())?;
    let label = name_filter(q.label.as_deref())?;
    // A bot's token is asked for as its bot.
    let review_requested = match (caller.agent(), person_filter(&caller, q.review_requested.as_deref())?) {
        (Some(agent), Some(_)) if is_me(q.review_requested.as_deref()) => Some((crate::review::ReviewerKind::Agent.as_str(), agent)),
        (_, name) => name.map(|name| (crate::review::ReviewerKind::User.as_str(), name)),
    };
    let (assignee, unassigned) = match person_filter(&caller, q.assignee.as_deref())? {
        Some(a) if a.eq_ignore_ascii_case("none") => (None, true),
        a => (a, false),
    };
    let milestone = crate::milestones::Narrow::parse(q.milestone.as_deref())?;
    let (sort, offset) = list_order(q.sort.as_deref(), q.direction.as_deref(), q.page, q.before, limit)?;
    let filter = crate::db::ChangeFilter { states: &states, before: q.before, q: q.q.as_deref(), author, label, review_requested, draft: q.draft, assignee, unassigned, milestone, sort, offset };
    code.settings(&r).await;
    let list = code.db.change_page(&r.id, &filter, limit)?;
    let list = code.changes_view(&r, list).await?;
    Ok(Json(list.into_iter().map(|c| code.seen_by(&caller, &r, c)).collect()))
}

async fn create_change(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Body(b): Body,
) -> Result<(StatusCode, Json<Change>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let c = code.create_change(&r, &caller, &b, None).await?;
    code.contributed(&caller, &r.id, crate::profile::Contribution::Change, 1);
    Ok((StatusCode::CREATED, Json(c)))
}

async fn change_by_number(
    State(code): S,
    caller: Caller,
    Path((owner, repo, number)): Path<(String, String, String)>,
) -> Result<Json<Change>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let c = if number.starts_with("chg_") {
        code.db.change(&number)?.filter(|c| c.repo_id == r.id)
    } else {
        let n: u64 = number.trim_start_matches('#').parse().map_err(|_| Error::NotFound(format!("change {number}")))?;
        code.db.change_by_number(&r.id, n)?
    };
    let c = c.ok_or_else(|| Error::NotFound(format!("change {number}")))?;
    code.settings(&r).await;
    code.prepare_review(&r, &c).await;
    code.prepare_leaks(&r, &c).await;
    Ok(Json(code.seen_by(&caller, &r, code.change_view(c)?)))
}

async fn get_change(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    code.settings(&r).await;
    code.prepare_review(&r, &c).await;
    code.prepare_leaks(&r, &c).await;
    Ok(Json(code.seen_by(&caller, &r, code.change_or_404(&id)?)))
}

#[derive(Deserialize)]
struct RevisionsQuery {
    /// Only revisions numbered below this: the next page after one ending at it.
    before: Option<i64>,
}

/// A change's revisions, newest first, 100 a page: what each push made its head and base, and
/// its head's first line.
async fn change_revisions(State(code): S, caller: Caller, Path(id): Path<String>, Q(q): Q<RevisionsQuery>) -> Result<Json<Vec<ChangeRevision>>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    let mut revs = code.db.change_revisions(&c.id, q.before, 100)?;
    // A hundred changesets' metadata: the store's synchronous reads, off the async threads.
    let code = code.clone();
    let revs = tokio::task::spawn_blocking(move || {
        for v in &mut revs {
            let read = code.resolve_rev(&r, &v.head).ok().and_then(|id| code.store.info(&r.id, &id).ok().flatten());
            v.summary = read.map(|i| i.summary).unwrap_or_default();
            v.outside = c.outside;
            // Who pushed it, by their name now (a credit names an owner by id).
            v.by = v.pushed_by.as_deref().and_then(crate::profile::Credit::parse).and_then(|p| {
                let o = code.db.owner_by_id(&p.owner_id).ok().flatten()?;
                Some(RevisionBy { name: o.name, agent: p.agent })
            });
        }
        revs
    })
    .await
    .map_err(|e| Error::Internal(e.into()))?;
    Ok(Json(revs))
}

async fn update_change(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    // A person gives a pull request to someone, never a bot (as an issue's assignee).
    if b.get("assignee").is_some() && caller.bot().is_some() {
        return Err(Error::Coded(403, "cannot_summon", "A bot doesn't assign pull requests: a person does.".into()));
    }
    let by = crate::inbox::person(&code, &caller)?;
    // The other fields first: one that's refused leaves the milestone as it was.
    let updated = code.update_change_by(&r, &c, &b, by.as_deref())?;
    if let Some(m) = b.get("milestone")
        && crate::milestones::set_on(&code, &r, crate::milestones::Subject::Change(&c.id), m, by.as_deref())?
    {
        return Ok(Json(code.change_view(code.change_or_404(&c.id)?)?));
    }
    Ok(Json(updated))
}

async fn approve_run(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_bot_approve(&caller)?;
    Ok(Json(code.approve_run(&r, &caller, &c)?))
}

/// A land or enqueue request's `method`: how the change lands from now on (`squash`, or `rebase`:
/// its commits as they are). The change as it reads after.
fn land_method(code: &Code, r: &crate::model::RepoRow, c: Change, b: &Value) -> Result<Change> {
    let Some(m) = b.get("method") else { return Ok(c) };
    code.set_land_method(r, &c, m.as_str().ok_or_else(|| Error::Invalid("method is rebase or squash".into()))?)?;
    code.change_or_404(&c.id)
}

async fn enqueue(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_bot_land(&caller)?;
    let c = land_method(&code, &r, c, &b)?;
    let lane = lane(&b)?;
    let v = code.enqueue(&r, &c, lane, &caller).await?;
    Ok(landed_or_queued(v))
}

async fn set_lane(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_bot_land(&caller)?;
    if b.get("lane").is_none() {
        return Err(Error::Invalid("lane is required: urgent or normal".into()));
    }
    Ok(Json(code.set_lane(&r, &c, lane(&b)?, &caller)?))
}

async fn dequeue(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    let out = code.dequeue(&r, &c)?;
    let by = crate::inbox::person(&code, &caller)?;
    code.db.add_change_events(&c.id, &[("dequeued", json!({}))], by.as_deref())?;
    Ok(Json(out))
}

async fn revise(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Ok(Json(code.revise_change(&r, &caller, &c, &b).await?))
}

async fn land_change(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_bot_land(&caller)?;
    let c = land_method(&code, &r, c, &b)?;
    Ok(landed_or_queued(code.land_change(&r, &caller, &c, bypass(&b)?, lane(&b)?).await?))
}

/// "Store in roll" for a `secret_unstored` notice (crate::unstored): roll secrets decides with
/// the request's own grant, session or operator token.
async fn unstored_target(State(code): S, caller: Caller, ext: axum::http::Extensions, Path((id, fp)): Path<(String, String)>) -> Result<Json<Value>> {
    Ok(Json(code.unstored_target(&caller, &crate::SecretsAsker::of(&ext), &id, &fp).await?))
}

async fn store_unstored(State(code): S, caller: Caller, ext: axum::http::Extensions, Path((id, fp)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    Ok(Json(code.store_unstored(&caller, &crate::SecretsAsker::of(&ext), &id, &fp, &b).await?))
}

/// `POST /changes/{id}/revert`: a new pull request undoing a landed one (GitHub's Revert button).
async fn revert_change(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<(StatusCode, Json<Change>)> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_agent_revert(&caller)?;
    let made = code.revert_change(&r, &caller, &c).await?;
    code.contributed(&caller, &r.id, crate::profile::Contribution::Change, 1);
    Ok((StatusCode::CREATED, Json(made)))
}

async fn close_change(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (_, c) = code.writable_change(&caller, &id)?;
    let by = crate::inbox::person(&code, &caller)?;
    Ok(Json(code.close_change(&c, by.as_deref())?))
}

async fn reopen_change(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (_, c) = code.writable_change(&caller, &id)?;
    Code::refuse_agent_reopen(&caller)?;
    let by = crate::inbox::person(&code, &caller)?;
    Ok(Json(code.reopen_change(&c, by.as_deref())?))
}

async fn update_branch(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_agent_update(&caller)?;
    Ok(Json(code.update_branch(&r, &caller, &c).await?))
}

#[derive(Deserialize)]
struct EventsQuery {
    /// Only events after this one (its `seq`): the next page.
    after: Option<i64>,
}

/// What happened to a change besides its pushes and comments, oldest first, 200 a page.
async fn change_events(State(code): S, caller: Caller, Path(id): Path<String>, Q(q): Q<EventsQuery>) -> Result<Json<Vec<ChangeEvent>>> {
    let (_, c) = code.readable_change(&caller, &id)?;
    let mut events = code.db.change_events(&c.id, q.after, 200)?;
    // An outsider's change (a fork's pull request): MCP's lockdown withholds its events' text.
    for e in &mut events {
        e.outside = c.outside;
    }
    Ok(Json(events))
}

async fn report_check(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<Change>> {
    let (_, c) = code.writable_change(&caller, &id)?;
    Ok(Json(code.report_check(&c, &b)?))
}

async fn create_preview(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Ok(Json(code.create_preview(&r, &c).await?))
}

async fn delete_preview(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Ok(Json(code.delete_preview(&r, &c).await?))
}

// ── work ──

#[derive(Deserialize)]
struct WorkQuery {
    /// One state or several, comma-separated (`done,closed`: finished, newest first).
    state: Option<String>,
    /// With this label, any case.
    label: Option<String>,
    /// Only items numbered below this: the next page after one ending at it.
    before: Option<i64>,
    /// Only items whose title holds these words (any case).
    q: Option<String>,
    /// 1–500 (default 500).
    limit: Option<usize>,
    /// Opened by this person (`@me`: the caller), any case.
    author: Option<String>,
    /// Assigned to this person (`@me`: the caller), any case; `none`: to nobody.
    assignee: Option<String>,
    /// In this milestone (its number); `none`: in none; `*`: in any.
    milestone: Option<String>,
    /// `created` (its number), `updated` or `comments`; `direction` `desc` (the default) or `asc`.
    sort: Option<String>,
    direction: Option<String>,
    /// A sorted list's page, from 1 (`limit` rows each); `before` pages only the default order.
    page: Option<usize>,
}

async fn list_work(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Q(q): Q<WorkQuery>,
) -> Result<Json<Vec<WorkItem>>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let states = q
        .state
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| WorkState::parse(s).ok_or_else(|| Error::Invalid(format!("unknown state {s}"))))
        .collect::<Result<Vec<_>>>()?;
    if q.q.as_deref().is_some_and(|t| t.len() > 200) {
        return Err(Error::Invalid("q is at most 200 bytes".into()));
    }
    let limit = q.limit.unwrap_or(500);
    if !(1..=500).contains(&limit) {
        return Err(Error::Invalid("limit is 1–500".into()));
    }
    let author = person_filter(&caller, q.author.as_deref())?;
    let (assignee, unassigned) = match person_filter(&caller, q.assignee.as_deref())? {
        Some(a) if a.eq_ignore_ascii_case("none") => (None, true),
        a => (a, false),
    };
    let label = name_filter(q.label.as_deref())?;
    let milestone = crate::milestones::Narrow::parse(q.milestone.as_deref())?;
    let (sort, offset) = list_order(q.sort.as_deref(), q.direction.as_deref(), q.page, q.before, limit)?;
    let filter = crate::db::WorkFilter { states: &states, label, author, assignee, unassigned, milestone, sort, offset, before: q.before, q: q.q.as_deref() };
    let list = code.db.work_page(&r.id, &filter, limit)?;
    Ok(Json(list.into_iter().map(|mut w| {
        w.repo = r.full_name();
        w
    }).collect()))
}

async fn create_work(
    State(code): S,
    caller: Caller,
    Path((owner, repo)): Path<(String, String)>,
    Body(b): Body,
) -> Result<(StatusCode, Json<WorkItem>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let w = if b.get("parent_id").is_some() || b.get("acceptance").is_some() { code.create_child(&caller, &r, &b)? } else { code.create_work(&r, &b)? };
    // A person's issue names them (its author); a token without one leaves it unnamed.
    let w = match crate::inbox::person(&code, &caller)? {
        Some(me) => {
            code.db.set_work_opened_by(&w.id, &me)?;
            code.work_or_404(&w.id)?
        }
        None => w,
    };
    Ok((StatusCode::CREATED, Json(w)))
}

async fn claim(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Body(b): Body) -> Result<Response> {
    let r = code.writable(&caller, &owner, &repo)?;
    Ok(match code.claim(&r, &b)? {
        Some(w) => Json(w).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn work_by_number(
    State(code): S,
    caller: Caller,
    Path((owner, repo, number)): Path<(String, String, String)>,
) -> Result<Json<WorkItem>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let w = if number.starts_with("wi_") {
        code.db.work(&number)?.filter(|w| w.repo_id == r.id)
    } else {
        let n: u64 = number.trim_start_matches('#').parse().map_err(|_| Error::NotFound(format!("work item {number}")))?;
        code.db.work_by_number(&r.id, n)?
    };
    let w = w.ok_or_else(|| Error::NotFound(format!("work item {number}")))?;
    Ok(Json(code.work_view(w)?))
}

async fn get_work(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<WorkItem>> {
    Ok(Json(code.readable_work(&caller, &id)?.1))
}

async fn update_work(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<WorkItem>> {
    let (r, w) = code.writable_work(&caller, &id)?;
    // A milestone that isn't the repo's is refused before anything else is written.
    if let Some(m) = b.get("milestone") {
        crate::milestones::check(&code, &r, m)?;
    }
    if b.get("parent_id").is_some() || b.get("acceptance").is_some() {
        code.set_child(&caller, &r, &w, &b)?;
    }
    if b.get("assignee").is_some() || b.get("delegate").is_some() {
        code.assign_work(&caller, &r, &w, &b).await?;
    }
    let updated = code.update_work(&w, &b)?;
    if let Some(m) = b.get("milestone")
        && crate::milestones::set_on(&code, &r, crate::milestones::Subject::Work(&w.id), m, None)?
    {
        return Ok(Json(code.work_or_404(&w.id)?));
    }
    Ok(Json(updated))
}

async fn heartbeat(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<WorkItem>> {
    let (_, w) = code.writable_work(&caller, &id)?;
    Ok(Json(code.heartbeat(&w, &b)?))
}

async fn release(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<WorkItem>> {
    let (_, w) = code.writable_work(&caller, &id)?;
    Ok(Json(code.release(&w, &b)?))
}

async fn complete(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<Json<WorkItem>> {
    let (_, w) = code.writable_work(&caller, &id)?;
    Ok(Json(code.complete(&w, &b)?))
}

// ── merge queue ──

async fn queue(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    code.settings(&r).await;
    Ok(Json(code.queue_view(&r)?))
}

/// roll CI's decisions in a repo: what they saved, each check's history, the rules in force.
async fn ci(State(code): S, caller: Caller, parts: Parts, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let settings = code.settings(&r).await;
    let mut view = code.ci_view(&r, &settings)?;
    let unmatched = code.ci_unmatched(&Asker::of(&caller, &parts), &r, &settings).await?;
    if let Some(p) = view["problems"].as_array_mut() {
        p.extend(unmatched.into_iter().map(Value::String));
    }
    Ok(Json(view))
}

/// `paths` rules a model suggests for the default branch's checks, as a `roll.toml` to open as a
/// change: writers only (it spends the owner's model budget); nothing is applied.
async fn ci_suggest(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    Ok(Json(code.ci_suggest(&r).await?))
}

async fn pause_queue(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.set_queue_paused(&r, &caller, true)?))
}

async fn resume_queue(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    Ok(Json(code.set_queue_paused(&r, &caller, false)?))
}

/// Throw away what roll CI keeps for the repo (its blessed states: build outputs and caches of
/// landed runs). Whoever manages the repo; on a cluster it runs on the repo's owner, where they
/// are kept.
async fn reset_ci(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    code.reset_ci(&r, &caller).await?;
    Ok(Json(json!({ "repo": r.full_name(), "reset": true })))
}

/// Queue bypasses, pauses and approved runs: writers only.
async fn audit(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Vec<Value>>> {
    let r = code.writable(&caller, &owner, &repo)?;
    Ok(Json(code.db.audit_log(&r.id, 200)?))
}

// ── events ──

async fn events(State(code): S, caller: Caller, parts: Parts, Path((owner, repo)): Path<(String, String)>) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let permit = match code.stream_permit(stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Ok(*resp),
    };
    let repo_id = r.id.clone();
    // A draft release is its writers' until it's published: a reader's stream never carries one, nor
    // what of a preview is its writers' (`Code::seen_by`).
    let writer = code.check_write(&caller, &r).is_ok();
    let public = r.visibility == crate::model::Visibility::Public;
    let landed = futures::stream::unfold((code.store.subscribe(&r.id), code.clone()), |(mut rx, code)| async move {
        loop {
            match rx.recv().await {
                Ok(l) if l.already => continue,
                Ok(l) => {
                    let data = code.landed_json(&l);
                    return Some((("landed", data), (rx, code)));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    let control = futures::stream::unfold((code.subscribe(), repo_id), move |(mut rx, repo_id)| async move {
        loop {
            match rx.recv().await {
                Ok(mut e) if e.repo_id == repo_id && (writer || !(e.kind == "release" && e.data["release"]["draft"] == true)) => {
                    if !writer && matches!(e.kind, "change" | "preview") {
                        crate::preview_readers::hide_in_event(&mut e.data, public);
                    }
                    return Some(((e.kind, e.data), (rx, repo_id)));
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    // The permit lives as long as the stream: the slot frees when the client goes away.
    let stream = futures::stream::select(landed, control).map(move |(kind, data)| {
        let _held = &permit;
        Ok::<_, std::convert::Infallible>(SseEvent::default().event(kind).data(data.to_string()))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

impl Code {
    /// Send the agents relay's calls on a caller's behalf through `router` (rolld's whole API
    /// behind its gate), once, before serving.
    pub fn relay_through(&self, router: axum::Router) {
        let _ = self.relay_api.set(router);
    }
}

impl Code {
    /// A landing as the `landed` event (SSE and webhooks).
    pub(crate) fn landed_json(&self, l: &code_store::Landed) -> Value {
        let change = self.landing_changes.get(&(l.repo.clone(), l.source));
        json!({
            "changeset": cs_id(&l.changeset),
            "git_commit": l.git_commit.hex(),
            "ref": short_ref(&l.ref_name),
            "generation": l.generation,
            "message": l.summary,
            "author": l.author,
            "change": change,
            "files": l.files,
            "at": l.at_ms / 1000,
            "count": l.count,
        })
    }
}

/// Who an event stream counts against ([`crate::streams::key`]). A stream forwarded by another
/// node counts against the client that node saw (verified).
pub(crate) fn stream_key(code: &Code, caller: &Caller, parts: &Parts) -> String {
    let peer = match parts.extensions.get::<roll_cluster::Forwarded>() {
        Some(f) => f.client.as_deref().and_then(|c| c.parse::<std::net::IpAddr>().ok()).map(|ip| std::net::SocketAddr::new(ip, 0)),
        None => parts.extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0),
    };
    crate::streams::key(caller, token(parts).as_deref(), &parts.headers, peer, code.config.trust_forwarded_for)
}

// ── GitHub (phase 2) ──

async fn github(State(code): S) -> Json<Value> {
    Json(crate::github::info(&code))
}

async fn github_installations(State(code): S, caller: Caller) -> Result<Json<Vec<Value>>> {
    // The App's installations belong to every tenant: an owner token must not list (or
    // connect) another account's repositories. Installations aren't bound to roll owners yet.
    match caller {
        Caller::Admin => {}
        Caller::Anonymous => return Err(Error::Unauthorized),
        Caller::Owner { .. } | Caller::App { .. } => {
            return Err(Error::Forbidden("listing GitHub installations needs the admin token".into()));
        }
    }
    Ok(Json(crate::github::installations(&code).await?))
}

#[derive(Deserialize)]
struct GitHubMeQuery {
    owner: Option<String>,
    q: Option<String>,
}

/// A person's own GitHub authorization (`github::people`).
async fn github_me(State(code): S, caller: Caller, Q(q): Q<GitHubMeQuery>) -> Result<Json<Value>> {
    Ok(Json(crate::github::people::me(&code, &caller, q.owner.as_deref()).await?))
}

async fn github_authorize(State(code): S, caller: Caller, Body(b): Body) -> Result<Response> {
    crate::github::people::authorize(&code, &caller, &b).await
}

async fn github_install(State(code): S, caller: Caller, Body(b): Body) -> Result<Response> {
    crate::github::people::install(&code, &caller, &b).await
}

/// An owner's one GitHub connection (`github::bindings`).
async fn owner_github(State(code): S, caller: Caller, Path(owner): Path<String>) -> Result<Json<Value>> {
    Ok(Json(crate::github::bindings::show(&code, &caller, &owner).await?))
}

#[derive(Deserialize)]
struct OwnerGitHubQuery {
    q: Option<String>,
}

async fn owner_github_repos(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<OwnerGitHubQuery>) -> Result<Json<Value>> {
    Ok(Json(crate::github::bindings::repos(&code, &caller, &owner, q.q.as_deref()).await?))
}

async fn owner_github_connect(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Response> {
    crate::github::bindings::connect(&code, &caller, &owner, &b).await
}

async fn owner_github_bind(State(code): S, caller: Caller, Path(owner): Path<String>, Body(b): Body) -> Result<Json<Value>> {
    Ok(Json(crate::github::bindings::bind_route(&code, &caller, &owner, &b).await?))
}

async fn owner_github_unbind(State(code): S, caller: Caller, Path((owner, installation)): Path<(String, u64)>) -> Result<StatusCode> {
    crate::github::bindings::unbind(&code, &caller, &owner, installation).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn github_disconnect(State(code): S, caller: Caller, Q(q): Q<GitHubMeQuery>) -> Result<StatusCode> {
    crate::github::people::disconnect(&code, &caller, q.owner.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn github_my_repos(State(code): S, caller: Caller, Q(q): Q<GitHubMeQuery>) -> Result<Json<Value>> {
    Ok(Json(crate::github::people::repos(&code, &caller, q.owner.as_deref(), q.q.as_deref()).await?))
}

/// GitHub's redirect after a person authorized the App: no caller (the state and the browser's
/// cookie are the credential).
async fn github_callback(State(code): S, Q(q): Q<crate::github::people::Callback>, headers: axum::http::HeaderMap) -> Result<Response> {
    crate::github::people::callback(&code, q, &headers).await
}

async fn github_webhook(State(code): S, req: axum::extract::Request) -> Result<StatusCode> {
    crate::github::webhook(code, req).await
}

/// The App's setup URL: back to the dashboard after installing it on GitHub, where the trip
/// started. No caller (the state and the browser's cookie say where).
async fn github_setup(State(code): S, Q(q): Q<crate::github::people::Setup>, headers: axum::http::HeaderMap) -> Result<Response> {
    crate::github::people::setup(&code, q, &headers).await
}
