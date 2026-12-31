//! HTTP API for the dashboard and CLI, plus the internal WAL endpoint computes restore from.

use crate::control::{Control, ControlError, ProxyRouter};
use crate::history::Target;
use crate::ids::now;
use crate::store::{Branch, Endpoint, Project};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use anyhow::Context;
use axum::{Json, Router};
use pg_storage::Lsn;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

type AppState = Arc<Control>;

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
            ControlError::Conflict(_) | ControlError::Asleep(_) => StatusCode::CONFLICT,
            ControlError::Forbidden(_) => StatusCode::FORBIDDEN,
            ControlError::Elsewhere(_) | ControlError::Busy(_) => StatusCode::SERVICE_UNAVAILABLE,
            ControlError::Internal(e) if code_sql::unavailable(e) => StatusCode::SERVICE_UNAVAILABLE,
            ControlError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut body = json!({ "error": self.to_string() });
        // What the dashboard tells from any other 409 or 503.
        match &self {
            ControlError::Asleep(_) => body["code"] = json!("asleep"),
            ControlError::Busy(_) => body["code"] = json!("busy"),
            _ => {}
        }
        (status, Json(body)).into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ControlError>;

pub fn router(control: Arc<Control>) -> Router {
    let public = Router::new()
        .route("/v1/health", get(health))
        .route("/v1/projects", get(list_projects).post(create_project))
        .route("/v1/projects/quote", post(quote))
        .route("/v1/projects/{id}", get(get_project).delete(delete_project).patch(update_project))
        .route("/v1/projects/{id}/branches", post(create_branch))
        .route("/v1/projects/{id}/branches/{branch}", axum::routing::delete(delete_branch))
        .route("/v1/projects/{id}/branches/{branch}/history", get(branch_history))
        .route("/v1/projects/{id}/branches/{branch}/restore", post(restore_branch))
        .route("/v1/projects/{id}/branches/{branch}/reset", post(reset_branch))
        .route("/v1/projects/{id}/branches/{branch}/app-role", post(app_role))
        .route("/v1/projects/{id}/branches/{branch}/backup", post(backup_branch))
        .route("/v1/projects/{id}/branches/{branch}/evict", post(evict_branch))
        .route("/v1/projects/{id}/branches/{branch}/replicas", post(create_replica))
        .route("/v1/projects/{id}/decoy-roles", post(create_decoy_role))
        .route("/v1/projects/{id}/decoy-roles/{role}", axum::routing::delete(drop_decoy_role))
        .route("/v1/projects/{id}/usage", get(usage))
        .route("/v1/endpoints/{id}", get(get_endpoint).patch(update_endpoint).delete(delete_endpoint))
        .route("/v1/endpoints/{id}/start", post(start_endpoint))
        .route("/v1/endpoints/{id}/suspend", post(suspend_endpoint))
        .route("/v1/endpoints/{id}/query", post(query))
        .route("/v1/endpoints/{id}/schema", get(schema))
        .route("/v1/endpoints/{id}/schema/{table}", get(schema_table))
        .route("/v1/endpoints/{id}/extensions", post(create_extension))
        .route("/v1/endpoints/{id}/advice", get(advice))
        .route("/v1/endpoints/{id}/slow-queries", get(slow_queries))
        .route("/v1/endpoints/{id}/activity", get(activity))
        .layer(axum::middleware::from_fn_with_state(control.clone(), crate::cluster::route))
        .layer(axum::middleware::from_fn_with_state(control.clone(), trial));
    public.route("/internal/wal/{branch}/{file}", get(internal_wal)).with_state(control)
}

/// [`crate::Config::trial`]: a 404 as rolld answers for a product that's off.
async fn trial(State(c): State<AppState>, req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    match c.config.trial && person(req.extensions()) {
        true => (StatusCode::NOT_FOUND, Json(json!({ "error": "roll postgres isn't available here yet", "product": "postgres" }))).into_response(),
        false => next.run(req).await,
    }
}

/// The proxy router for this control plane.
pub fn proxy_router(control: Arc<Control>) -> Arc<ProxyRouter> {
    Arc::new(ProxyRouter(control))
}

async fn health(State(c): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "pg_versions": c.versions(),
        "default_pg_version": c.config.default_pg_version,
        "host_cpus": c.driver.host_cpus(),
        "pricing": c.config.pricing,
        "proxy": format!("{}:{}", c.config.public_host, c.config.public_port),
        "storage": c.objects.description,
        "evict_after_s": c.config.evict_after_s,
    }))
}

#[derive(Serialize)]
struct EndpointView {
    #[serde(flatten)]
    endpoint: Endpoint,
    connections: usize,
    connection_uri: String,
}

#[derive(Serialize)]
struct BranchView {
    #[serde(flatten)]
    branch: Branch,
    endpoint: Option<EndpointView>,
    replicas: Vec<EndpointView>,
    connection_uri: Option<String>,
    /// Signed in as the branch's own role (not a superuser), when it has one.
    app_connection_uri: Option<String>,
    /// Local data on this host (0 when evicted).
    storage_bytes: Option<i64>,
    /// Durable history in object storage (WAL + base images).
    object_bytes: Option<i64>,
}

#[derive(Serialize)]
struct ProjectView {
    #[serde(flatten)]
    project: Project,
    branches: Vec<BranchView>,
    /// Whether the project's superuser signs in from outside (`Config::tenant_superuser`); `false`
    /// on roll's hosted fleet, where `connection_uri` names no role or password and code
    /// connects with a branch's `app_connection_uri`.
    tenant_superuser: bool,
}

/// Whether this caller may hold the project's superuser (`Config::tenant_superuser`): never a
/// person who isn't roll's admin (docs/members.md, "Postgres"), whatever their role or token
/// allows; the operator, an admin, an open daemon and the operator's tokens as the config says.
/// A person's request reaches here with their `SignedIn` and without `Operator`.
fn superuser(c: &Control, ext: &axum::http::Extensions) -> bool {
    c.config.tenant_superuser && !person(ext)
}

/// A person who isn't roll's admin (their session, or a token of theirs): their `SignedIn` without
/// `Operator` beside it. The operator, an admin and an open daemon aren't.
fn person(ext: &axum::http::Extensions) -> bool {
    ext.get::<roll_auth::SignedIn>().is_some() && !roll_auth::Operator::on(ext)
}

fn endpoint_view(c: &Control, project: &Project, e: Endpoint, su: bool) -> EndpointView {
    EndpointView { connections: c.connections(&e.id), connection_uri: c.connection_uri_as(project, &e.id, su), endpoint: e }
}

fn project_view(c: &Control, project: Project, su: bool) -> Result<ProjectView, ControlError> {
    let mut endpoints: HashMap<String, Vec<Endpoint>> = HashMap::new();
    for e in c.store.endpoints(&project.id)? {
        endpoints.entry(e.branch_id.clone()).or_default().push(e);
    }
    let storage = latest_storage(c, &project.id)?;
    let branches = c
        .store
        .branches(&project.id)?
        .into_iter()
        .map(|b| {
            let eps = endpoints.remove(&b.id).unwrap_or_default();
            let (primary, replicas): (Vec<_>, Vec<_>) = eps.into_iter().partition(|e| e.is_primary());
            let primary = primary.into_iter().next();
            BranchView {
                connection_uri: primary.as_ref().map(|e| c.connection_uri_as(&project, &e.id, su)),
                app_connection_uri: primary.as_ref().and_then(|e| c.app_connection_uri(&b, &e.id)),
                endpoint: primary.map(|e| endpoint_view(c, &project, e, su)),
                replicas: replicas.into_iter().map(|e| endpoint_view(c, &project, e, su)).collect(),
                storage_bytes: storage.get(&(b.id.clone(), "local".into())).copied(),
                object_bytes: storage.get(&(b.id.clone(), "s3".into())).copied(),
                branch: b,
            }
        })
        .collect();
    Ok(ProjectView { project, branches, tenant_superuser: su })
}

fn latest_storage(c: &Control, project_id: &str) -> Result<HashMap<(String, String), i64>, ControlError> {
    let mut out = HashMap::new();
    for s in c.store.storage_since(project_id, now() - 86_400 * 31)? {
        out.insert((s.branch_id, s.tier), s.bytes); // ordered by time, so the last one wins
    }
    Ok(out)
}

async fn list_projects(State(c): State<AppState>, ext: axum::http::Extensions) -> ApiResult<Vec<ProjectView>> {
    let projects = c.store.projects()?;
    let su = superuser(&c, &ext);
    Ok(Json(projects.into_iter().map(|p| project_view(&c, p, su)).collect::<Result<_, _>>()?))
}

#[derive(Deserialize)]
struct CreateProject {
    name: String,
    pg_version: Option<u32>,
}

async fn create_project(State(c): State<AppState>, ext: axum::http::Extensions, Json(body): Json<CreateProject>) -> Result<Response, ControlError> {
    let project = c.create_project(&body.name, body.pg_version).await?;
    let password = project.password.clone();
    let su = superuser(&c, &ext);
    let mut view = serde_json::to_value(project_view(&c, project, su)?).map_err(anyhow::Error::from)?;
    // Shown once on creation, like a managed database would; never where tenants don't hold the
    // superuser, nor to a person who isn't roll's admin.
    if su {
        view["password"] = json!(password);
    }
    Ok((StatusCode::CREATED, Json(view)).into_response())
}

async fn get_project(State(c): State<AppState>, Path(id): Path<String>, ext: axum::http::Extensions) -> ApiResult<ProjectView> {
    let project = c.store.project(&id)?.ok_or_else(|| ControlError::NotFound(format!("project {id}")))?;
    Ok(Json(project_view(&c, project, superuser(&c, &ext))?))
}

#[derive(Deserialize)]
struct UpdateProject {
    history_retention_s: Option<i64>,
}

async fn update_project(
    State(c): State<AppState>,
    Path(id): Path<String>,
    ext: axum::http::Extensions,
    Json(body): Json<UpdateProject>,
) -> ApiResult<ProjectView> {
    if let Some(s) = body.history_retention_s {
        c.set_history_retention(&id, s).await?;
    }
    get_project(State(c), Path(id), ext).await
}

async fn delete_project(State(c): State<AppState>, Path(id): Path<String>) -> Result<StatusCode, ControlError> {
    c.delete_project(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A point in history: `at` (unix seconds or RFC 3339) or `lsn` (`"0/16B3748"`).
#[derive(Deserialize, Default)]
struct PointInTime {
    at: Option<Value>,
    lsn: Option<String>,
    timeline: Option<u32>,
}

impl PointInTime {
    fn target(&self) -> Result<Option<Target>, ControlError> {
        if let Some(lsn) = &self.lsn {
            let lsn: Lsn = lsn.parse().map_err(|_| ControlError::Invalid(format!("bad LSN {lsn:?}")))?;
            return Ok(Some(Target::Lsn { timeline: self.timeline, lsn }));
        }
        match &self.at {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(n)) => {
                Ok(Some(Target::Time(n.as_i64().ok_or_else(|| ControlError::Invalid("bad timestamp".into()))?)))
            }
            Some(Value::String(s)) => {
                let t = humantime::parse_rfc3339_weak(s)
                    .map_err(|e| ControlError::Invalid(format!("bad timestamp {s:?}: {e}")))?;
                let secs = t.duration_since(std::time::UNIX_EPOCH).map_err(anyhow::Error::from)?.as_secs();
                Ok(Some(Target::Time(secs as i64)))
            }
            Some(_) => Err(ControlError::Invalid("`at` must be unix seconds or an RFC 3339 string".into())),
        }
    }
}

#[derive(Deserialize)]
struct CreateBranch {
    name: String,
    /// Parent branch id or name; defaults to `main`.
    parent: Option<String>,
    /// The parent's structure without its rows: every user table emptied after branching.
    #[serde(default)]
    schema_only: bool,
    /// Also a role of the branch's own (`app_connection_uri`), for code that mustn't be the
    /// superuser.
    #[serde(default)]
    app_role: bool,
    #[serde(flatten)]
    point: PointInTime,
}

async fn create_branch(
    State(c): State<AppState>,
    Path(id): Path<String>,
    ext: axum::http::Extensions,
    Json(body): Json<CreateBranch>,
) -> Result<Response, ControlError> {
    let started = std::time::Instant::now();
    let mut branch = c.create_branch_with(&id, &body.name, body.parent.as_deref(), body.point.target()?, body.schema_only).await?;
    if body.app_role {
        branch = match c.ensure_app_role(&id, &branch.id).await {
            Ok(b) => b,
            Err(e) => {
                let _ = c.delete_branch(&id, &branch.id).await;
                return Err(e);
            }
        };
    }
    let project = c.store.project(&id)?.ok_or_else(|| ControlError::NotFound(id.clone()))?;
    let ep = c.store.endpoint_for_branch(&branch.id)?;
    let body = json!({
        "branch": branch,
        "endpoint": ep,
        "connection_uri": ep.as_ref().map(|e| c.connection_uri_as(&project, &e.id, superuser(&c, &ext))),
        "app_connection_uri": ep.as_ref().and_then(|e| c.app_connection_uri(&branch, &e.id)),
        "took_ms": started.elapsed().as_millis() as u64,
    });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

async fn delete_branch(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
) -> Result<StatusCode, ControlError> {
    c.delete_branch(&id, &branch).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn branch_history(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
) -> ApiResult<crate::history::History> {
    let branch = c.branch_in(&id, &branch)?;
    Ok(Json(c.history(&branch.id).await?))
}

/// A restore's point, and optionally the name of the branch that keeps what it held.
#[derive(Deserialize)]
struct RestoreBody {
    #[serde(flatten)]
    point: PointInTime,
    backup_name: Option<String>,
}

async fn restore_branch(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
    Json(body): Json<RestoreBody>,
) -> ApiResult<Value> {
    let started = std::time::Instant::now();
    let target = body.point.target()?.ok_or_else(|| ControlError::Invalid("give `at` or `lsn`".into()))?;
    let branch = c.branch_in(&id, &branch)?;
    let backup = c.restore_branch(&id, &branch.id, target, body.backup_name.as_deref()).await?;
    Ok(Json(json!({ "backup_branch": backup, "took_ms": started.elapsed().as_millis() as u64 })))
}

#[derive(Deserialize, Default)]
struct ResetBody {
    /// Empty every user table after the reset (a structure-only branch).
    #[serde(default)]
    schema_only: bool,
    /// Another branch of the project (id or name) to copy instead of the parent.
    #[serde(default)]
    from: Option<String>,
}

/// Back to the parent's current state (or `from`'s), same endpoint and connection string.
async fn reset_branch(State(c): State<AppState>, Path((id, branch)): Path<(String, String)>, body: Option<Json<ResetBody>>) -> ApiResult<Value> {
    let started = std::time::Instant::now();
    let branch = c.branch_in(&id, &branch)?;
    let Json(body) = body.unwrap_or_default();
    let branch = c.reset_branch(&id, &branch.id, body.schema_only, body.from.as_deref()).await?;
    Ok(Json(json!({ "branch": branch, "took_ms": started.elapsed().as_millis() as u64 })))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AppRoleBody {
    /// A new password for the role it has (its URL leaked): the old one logs in no more, and the
    /// sessions it opened stay until they end.
    #[serde(default)]
    rotate: bool,
}

/// Give a branch a role of its own (idempotent), or `{"rotate": true}` a new password for it: its
/// `app_connection_uri`.
/// The answer is the role's password: `reveal` on the project, which the gate asks itself unless the
/// body rotates it (`admin`, it cuts the apps that hold it), and then says through `Capable`
/// whether the grant may reveal it too. Checked before anything changes; the operator carries no
/// grant.
async fn app_role(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    capable: Option<axum::Extension<roll_auth::Capable>>,
    body: Option<Json<AppRoleBody>>,
) -> ApiResult<Value> {
    if grant.is_some() && !capable.is_some_and(|axum::Extension(c)| c.has(roll_auth::scope::Action::Reveal)) {
        return Err(ControlError::Forbidden(format!("a new password for {branch}'s app role is a credential: it needs reveal allowed on the project as well as admin")));
    }
    let branch = c.branch_in(&id, &branch)?;
    let branch = match body.map(|Json(b)| b).unwrap_or_default().rotate {
        true => c.rotate_app_role(&id, &branch.id).await?.0,
        false => c.ensure_app_role(&id, &branch.id).await?,
    };
    let ep = c.store.endpoint_for_branch(&branch.id)?.ok_or_else(|| ControlError::NotFound("primary endpoint".into()))?;
    Ok(Json(json!({ "branch": branch, "app_connection_uri": c.app_connection_uri(&branch, &ep.id) })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDecoyRole {
    role: String,
}

/// A decoy role (roll secrets' Postgres decoys): refused by the proxy on every endpoint.
async fn create_decoy_role(State(c): State<AppState>, Path(id): Path<String>, Json(b): Json<NewDecoyRole>) -> Result<Response, ControlError> {
    Ok((StatusCode::CREATED, Json(c.create_decoy_role(&id, &b.role).await?)).into_response())
}

async fn drop_decoy_role(State(c): State<AppState>, Path((id, role)): Path<(String, String)>) -> Result<StatusCode, ControlError> {
    c.drop_decoy_role(&id, &role).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn backup_branch(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
) -> ApiResult<crate::store::BaseImage> {
    let branch = c.branch_in(&id, &branch)?;
    // A base backup reads the branch's running primary: wake it first, as a query does. A branch at
    // rest (scaled to zero) has no compute running, and the backup failed with Docker's error as a 500.
    if let Some(ep) = c.store.endpoint_for_branch(&branch.id)? {
        c.ensure_running(&ep.id).await?;
    }
    Ok(Json(c.take_base_backup(&branch.id).await?))
}

async fn evict_branch(State(c): State<AppState>, Path((id, branch)): Path<(String, String)>) -> ApiResult<Value> {
    let started = std::time::Instant::now();
    let branch = c.branch_in(&id, &branch)?;
    if let Some(ep) = c.store.endpoint_for_branch(&branch.id)? {
        c.suspend(&ep.id).await?;
    }
    c.evict_branch(&branch.id).await?;
    Ok(Json(json!({ "evicted": branch.id, "took_ms": started.elapsed().as_millis() as u64 })))
}

async fn create_replica(
    State(c): State<AppState>,
    Path((id, branch)): Path<(String, String)>,
    ext: axum::http::Extensions,
) -> Result<Response, ControlError> {
    let ep = c.create_replica(&id, &branch).await?;
    let project = c.store.project(&id)?.ok_or_else(|| ControlError::NotFound(id.clone()))?;
    Ok((StatusCode::CREATED, Json(endpoint_view(&c, &project, ep, superuser(&c, &ext)))).into_response())
}

async fn get_endpoint(State(c): State<AppState>, Path(id): Path<String>, ext: axum::http::Extensions) -> ApiResult<EndpointView> {
    let endpoint = c.endpoint_or_404(&id)?;
    let project = c.store.project(&endpoint.project_id)?.ok_or_else(|| ControlError::NotFound(id.clone()))?;
    Ok(Json(endpoint_view(&c, &project, endpoint, superuser(&c, &ext))))
}

async fn delete_endpoint(State(c): State<AppState>, Path(id): Path<String>) -> Result<StatusCode, ControlError> {
    c.delete_endpoint(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UpdateEndpoint {
    min_cu: Option<f64>,
    max_cu: Option<f64>,
    suspend_timeout_s: Option<i64>,
}

async fn update_endpoint(
    State(c): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UpdateEndpoint>,
) -> ApiResult<Endpoint> {
    Ok(Json(c.update_endpoint(&id, body.min_cu, body.max_cu, body.suspend_timeout_s).await?))
}

async fn start_endpoint(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let started = std::time::Instant::now();
    c.ensure_running(&id).await?;
    Ok(Json(json!({ "endpoint": c.endpoint_or_404(&id)?, "took_ms": started.elapsed().as_millis() as u64 })))
}

async fn suspend_endpoint(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Endpoint> {
    c.suspend(&id).await?;
    Ok(Json(c.endpoint_or_404(&id)?))
}

#[derive(Deserialize)]
struct QueryBody {
    sql: String,
    /// Run as a role that can only read, one statement in a read-only transaction
    /// (docs/permissions.md): Postgres refuses writes.
    #[serde(default)]
    read_only: bool,
    /// Run as the endpoint's branch's own role (`app_connection_uri`'s), logged in as it: what
    /// the branch's code runs as, never the superuser (roll previews reads a branch this way).
    /// Only for a caller whose SQL may run as the superuser; not with `read_only`.
    #[serde(default)]
    app_role: bool,
    /// At most `rows` rows and `bytes` bytes of cells kept of the answer (`cut` says some were
    /// left out), and cancelled past `ms`: roll previews' SQL on a preview's branch.
    #[serde(default)]
    bound: Option<crate::control::Bound>,
}

async fn query(
    State(c): State<AppState>,
    Path(id): Path<String>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    capable: Option<axum::Extension<roll_auth::Capable>>,
    ext: axum::http::Extensions,
    Json(body): Json<QueryBody>,
) -> ApiResult<Value> {
    let started = std::time::Instant::now();
    // The superuser only for the operator (no grant) or a grant the gate found may `admin` the
    // endpoint, and only where tenants may hold it; any other grant's SQL runs as the writer role
    // (docs/mcp.md, decision 6). On roll's hosted fleet the operator's and an `admin` grant's
    // run as the branch's own role instead, and so does a person's who isn't roll's admin (a
    // project admin's, docs/members.md) everywhere, and anyone's on a project at home in a
    // workspace project (`Control::is_homed`): its owner role is a member's to hold, and the
    // superuser's session would run what they planted there (a `search_path`, a view's function,
    // an `ENABLE ALWAYS` trigger).
    use roll_auth::scope::Action;
    let may = |a: Action| grant.is_none() || capable.as_ref().is_some_and(|axum::Extension(c)| c.has(a));
    if body.read_only && person(&ext) && !roll_auth::roles::decisions::MEMBERS_READ_ONLY_SQL {
        return Err(ControlError::Forbidden(
            "read-only SQL isn't open to project members yet: its role can read other roles' secrets (subscription and foreign-server passwords, password verifiers, others' SQL), so it waits on that fix; a project admin's SQL runs as the branch's own role".into(),
        ));
    }
    let as_ = if body.app_role {
        if body.read_only {
            return Err(ControlError::Invalid("read_only runs as a role that can only read, app_role as the branch's own role: send one".into()));
        }
        // Less than the superuser, but more than a writer without `delete` (the role owns its objects).
        if !may(Action::Admin) {
            return Err(ControlError::Invalid("SQL as the branch's own role needs admin on the endpoint".into()));
        }
        crate::control::SqlAs::App
    } else if body.read_only {
        crate::control::SqlAs::ReadOnly
    } else if may(Action::Admin) {
        let homed = c.endpoint_or_404(&id).is_ok_and(|e| c.is_homed(&e.project_id));
        if superuser(&c, &ext) && !homed { crate::control::SqlAs::Owner } else { crate::control::SqlAs::AppOwner }
    } else {
        // Dropping objects needs `delete` on the endpoint (an event trigger refuses it otherwise).
        crate::control::SqlAs::Writer { may_drop: may(Action::Delete) }
    };
    // Its session names who sent it (`postgres_activity`'s `app`): a token's or a person's id,
    // never a name someone chose.
    let app = match grant.as_ref().map(|axum::Extension(g)| g) {
        Some(g) if g.kind == roll_auth::GrantKind::Session => format!("roll {}", g.user.as_deref().unwrap_or(&g.id)),
        Some(g) => format!("roll {}", g.id),
        None => "roll-console".into(),
    };
    let out = match body.bound {
        Some(b) => c.query_bounded(&id, &body.sql, as_, &app, b).await?,
        None => c.query_tagged(&id, &body.sql, as_, &app).await?,
    };
    let mut answer = json!({ "results": out.results, "took_ms": started.elapsed().as_millis() as u64 });
    // What roll did to the database before the SQL ran (a trigger it disabled): rare, so
    // the field is only there when there's something to say.
    if !out.notices.is_empty() {
        answer["notices"] = json!(out.notices);
    }
    // Where the superuser isn't the tenants': the role it ran as (the branch's own).
    if let Some(role) = out.ran_as {
        answer["ran_as"] = json!(role);
    }
    if out.cut {
        answer["cut"] = json!(true);
    }
    Ok(Json(answer))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct SchemaQuery {
    /// Only tables with this in their name.
    #[serde(default)]
    name: Option<String>,
    /// `false`: a compute that sleeps isn't woken. What was kept when it fell asleep is answered
    /// (`as_of`), or a 409 with `code: "asleep"` when nothing was.
    #[serde(default = "yes")]
    wake: bool,
}

/// The database's tables, their columns and sizes (`Control::schema`): `read`, never a row.
async fn schema(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<SchemaQuery>) -> ApiResult<Value> {
    Ok(Json(c.schema(&id, q.name.as_deref().filter(|n| !n.is_empty()), q.wake).await?))
}

#[derive(Deserialize)]
struct SchemaTableQuery {
    #[serde(default = "yes")]
    wake: bool,
    /// With defaults, enum words, comments and index definitions. They can hold a value, so
    /// they're left out (`definitions_hidden`) for a caller who may not `reveal`.
    #[serde(default)]
    definitions: bool,
}

/// What one table is made of (`Control::schema_table`), by its id in the schema.
async fn schema_table(
    State(c): State<AppState>,
    Path((id, table)): Path<(String, String)>,
    Query(q): Query<SchemaTableQuery>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    capable: Option<axum::Extension<roll_auth::Capable>>,
) -> ApiResult<Value> {
    let reveals = grant.is_none() || capable.is_some_and(|axum::Extension(c)| c.has(roll_auth::scope::Action::Reveal));
    Ok(Json(c.schema_table(&id, &table, q.definitions && reveals, q.wake).await?))
}

#[derive(Deserialize)]
struct ExtensionBody {
    name: String,
}

/// Make an extension only a superuser may make, from roll's short list (`roles::ROLL_MADE_EXTENSIONS`).
async fn create_extension(State(c): State<AppState>, Path(id): Path<String>, Json(body): Json<ExtensionBody>) -> ApiResult<Value> {
    let created = c.create_extension(&id, &body.name).await?;
    Ok(Json(json!({ "extension": body.name, "created": created })))
}

#[derive(Deserialize)]
struct WakeQuery {
    /// As [`SchemaQuery::wake`].
    #[serde(default = "yes")]
    wake: bool,
}

/// What Advice is judged from (`Control::advice`): `read`, names, sizes and counts, never a value.
async fn advice(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<WakeQuery>) -> ApiResult<Value> {
    Ok(Json(c.advice(&id, q.wake).await?))
}

#[derive(Deserialize)]
struct StatementsQuery {
    /// As [`SchemaQuery::wake`].
    #[serde(default = "yes")]
    wake: bool,
    /// `false`: only the numbers, `query` null in each row (`text_hidden`).
    #[serde(default = "yes")]
    text: bool,
}

/// The slowest statements the database's own roles ran (`Control::slow_queries`): `read`, with
/// their text, which read-only SQL's role can't see in `pg_stat_statements`.
async fn slow_queries(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<StatementsQuery>) -> ApiResult<Value> {
    let (r, as_of) = c.slow_queries(&id, q.text, q.wake).await?;
    Ok(Json(json!({ "columns": r.columns, "rows": r.rows, "text_hidden": !q.text, "as_of": as_of })))
}

/// The database's sessions and health checks (`Control::activity`): `read`, every session's
/// state and waits, and the text of what the database's own roles run.
async fn activity(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<StatementsQuery>) -> ApiResult<Value> {
    let (sessions, checks, as_of) = c.activity(&id, q.text, q.wake).await?;
    Ok(Json(json!({
        "columns": sessions.columns, "rows": sessions.rows, "text_hidden": !q.text, "as_of": as_of,
        "checks": { "columns": checks.columns, "rows": checks.rows },
    })))
}

#[derive(Deserialize)]
struct TokenQuery {
    token: String,
}

/// The WAL route alone on a unix socket ([`crate::compute::WalRoute::Socket`]): what a
/// compute's front forwards `roll-wal` to. Only the daemon's user can connect (0600).
pub(crate) fn serve_wal(control: Arc<Control>, path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path); // a previous process's
    let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let app = Router::new().route("/internal/wal/{branch}/{file}", get(internal_wal)).with_state(control);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::warn!(error = %e, "the WAL socket stopped serving");
        }
    });
    Ok(())
}

/// `restore_command` target for computes: WAL files of a branch.
async fn internal_wal(
    State(c): State<AppState>,
    Path((branch, file)): Path<(String, String)>,
    Query(q): Query<TokenQuery>,
) -> Response {
    if !c.wal_token_ok(&branch, &q.token) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match c.wal_file(&branch, &file).await {
        Ok(Some(data)) => ([(header::CONTENT_TYPE, "application/octet-stream")], data).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(ControlError::Internal(e)) if e.to_string().contains("not a WAL file") => StatusCode::NOT_FOUND.into_response(),
        Err(e) => e.into_response(),
    }
}

// ── usage ──

#[derive(Deserialize)]
struct UsageQuery {
    /// Days to look back (default 30).
    days: Option<i64>,
}

const DAY: i64 = 86_400;
const MONTH_HOURS: f64 = 730.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

async fn usage(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<UsageQuery>) -> ApiResult<Value> {
    let project = c.store.project(&id)?.ok_or_else(|| ControlError::NotFound(format!("project {id}")))?;
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let end = now();
    let since = (end / DAY - days + 1) * DAY;
    let pricing = &c.config.pricing;

    // Compute: CU-seconds per UTC day.
    let mut daily: BTreeMap<i64, f64> = (0..days).map(|d| (since + d * DAY, 0.0)).collect();
    for seg in c.store.segments_since(&id, since)? {
        let mut t = seg.started_at.max(since);
        let stop = seg.ended_at.unwrap_or(end).min(end);
        while t < stop {
            let day = t / DAY * DAY;
            let next = (day + DAY).min(stop);
            *daily.entry(day).or_default() += seg.cu * (next - t) as f64;
            t = next;
        }
    }
    let cu_hours: f64 = daily.values().sum::<f64>() / 3600.0;

    // Storage: integrate samples per (branch, tier) over time → GiB-months.
    let samples = c.store.storage_since(&id, since)?;
    let mut series: HashMap<(&str, &str), Vec<(i64, i64)>> = HashMap::new();
    for s in &samples {
        series.entry((&s.branch_id, &s.tier)).or_default().push((s.at, s.bytes));
    }
    let mut tiers: HashMap<&str, (f64, i64)> = HashMap::new(); // tier → (GiB-seconds, current bytes)
    for ((_, tier), points) in &series {
        let t = tiers.entry(tier).or_default();
        for w in points.windows(2) {
            t.0 += w[0].1 as f64 / GIB * (w[1].0 - w[0].0) as f64;
        }
        if let Some(&(at, bytes)) = points.last() {
            t.0 += bytes as f64 / GIB * (end - at) as f64;
            t.1 += bytes;
        }
    }
    let month_s = MONTH_HOURS * 3600.0;
    let (local_gib_s, local_bytes) = tiers.get("local").copied().unwrap_or_default();
    let (s3_gib_s, s3_bytes) = tiers.get("s3").copied().unwrap_or_default();
    let local_usd = local_gib_s / month_s * pricing.usd_per_gb_month;
    let s3_usd = s3_gib_s / month_s * pricing.usd_per_gb_month_s3;

    let compute_usd = cu_hours * pricing.usd_per_cu_hour;
    let storage_usd = local_usd + s3_usd;

    // Monthly projection from the time the project has actually existed in this window.
    let observed_hours = (end - since.max(project.created_at)) as f64 / 3600.0;
    let scale = MONTH_HOURS / observed_hours.max(1.0);
    let storage_month_usd = local_bytes as f64 / GIB * pricing.usd_per_gb_month
        + s3_bytes as f64 / GIB * pricing.usd_per_gb_month_s3;

    // The same peak sizes provisioned 24/7 with all data on block storage, as on a classic
    // managed database.
    let endpoints = c.store.endpoints(&id)?;
    let always_on_cu: f64 = endpoints.iter().map(|e| e.max_cu).sum();
    let always_on_usd = always_on_cu * MONTH_HOURS * pricing.usd_per_cu_hour
        + (local_bytes + s3_bytes) as f64 / GIB * pricing.usd_per_gb_month;

    Ok(Json(json!({
        "period": { "start": since, "end": end, "days": days },
        "compute": {
            "cu_hours": cu_hours,
            "usd": compute_usd,
            "active_hours": daily.values().filter(|v| **v > 0.0).count(),
        },
        "storage": {
            "current_bytes": local_bytes + s3_bytes,
            "local_bytes": local_bytes,
            "object_bytes": s3_bytes,
            "gib_months": (local_gib_s + s3_gib_s) / month_s,
            "usd": storage_usd,
        },
        "total_usd": compute_usd + storage_usd,
        "projected_month_usd": compute_usd * scale + storage_month_usd,
        "always_on_month_usd": always_on_usd,
        "pricing": pricing,
        "daily": daily.iter().map(|(day, cu_s)| json!({ "day": day, "cu_hours": cu_s / 3600.0 })).collect::<Vec<_>>(),
        "endpoints": endpoints.iter().map(|e| json!({
            "id": e.id, "branch_id": e.branch_id, "kind": e.kind, "state": e.state, "cu": e.cu,
            "min_cu": e.min_cu, "max_cu": e.max_cu, "connections": c.connections(&e.id),
        })).collect::<Vec<_>>(),
    })))
}

/// What a project would cost, asked before it's made (`POST /v1/projects/quote`; Supabase's
/// get_cost): `{min_cu?, max_cu?, suspend_timeout_s?, storage_gb?}`, each defaulting to what a new
/// project's endpoint gets.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct QuoteBody {
    min_cu: Option<f64>,
    max_cu: Option<f64>,
    suspend_timeout_s: Option<i64>,
    storage_gb: Option<f64>,
}

/// Makes nothing: this control plane's own prices, applied to the endpoint a project would run.
async fn quote(State(c): State<AppState>, body: axum::body::Bytes) -> ApiResult<Value> {
    let b: QuoteBody = if body.iter().all(u8::is_ascii_whitespace) {
        QuoteBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ControlError::Invalid(format!("quote: {e}")))?
    };
    Ok(Json(quote_of(&c.config, &b)?))
}

/// Compute is billed per CU-hour only while the endpoint runs, and it suspends after
/// `suspend_timeout_s` idle (0: never), so an idle project pays its storage alone. Storage is its
/// data where it's active and its durable copy in object storage, as `usage` counts them.
fn quote_of(config: &crate::config::Config, b: &QuoteBody) -> Result<Value, ControlError> {
    let d = &config.defaults;
    let min = b.min_cu.unwrap_or(d.min_cu);
    let max = b.max_cu.unwrap_or_else(|| d.max_cu.max(min));
    if !(0.25..=64.0).contains(&min) || max < min || max > 64.0 {
        return Err(ControlError::Invalid("need 0.25 <= min_cu <= max_cu <= 64".into()));
    }
    let timeout = b.suspend_timeout_s.unwrap_or(d.suspend_timeout_s);
    if timeout < 0 {
        return Err(ControlError::Invalid("suspend_timeout_s must be >= 0 (0 = never)".into()));
    }
    let gb = b.storage_gb.unwrap_or(1.0);
    if !(0.0..=100_000.0).contains(&gb) {
        return Err(ControlError::Invalid("storage_gb is 0 to 100000".into()));
    }
    let p = &config.pricing;
    let storage = gb * (p.usd_per_gb_month + p.usd_per_gb_month_s3);
    let running = |cu: f64| cu * MONTH_HOURS * p.usd_per_cu_hour + storage;
    Ok(json!({
        "prices": { "usd_per_cu_hour": p.usd_per_cu_hour, "usd_per_gb_month": p.usd_per_gb_month, "usd_per_gb_month_s3": p.usd_per_gb_month_s3 },
        "endpoint": { "min_cu": min, "max_cu": max, "suspend_timeout_s": timeout },
        "storage_gb": gb,
        "month_usd": {
            "storage": storage,
            // Suspended whenever nobody's connected; one that never suspends runs at least at min.
            "idle": if timeout == 0 { running(min) } else { storage },
            "always_on_min": running(min),
            "always_on_max": running(max),
        },
        "per_hour_running_usd": { "min": min * p.usd_per_cu_hour, "max": max * p.usd_per_cu_hour },
    }))
}

#[cfg(test)]
mod quote_tests {
    /// A quote prices compute only while the endpoint runs (an idle project pays its storage, one
    /// that never suspends its minimum), at this control plane's prices, and refuses what an
    /// endpoint can't be.
    #[test]
    fn a_quote_prices_compute_only_while_it_runs() {
        let config = crate::config::Config::local(std::path::PathBuf::from("/tmp"));
        let p = &config.pricing;
        let q = super::quote_of(&config, &super::QuoteBody::default()).unwrap();
        let storage = p.usd_per_gb_month + p.usd_per_gb_month_s3;
        assert_eq!(q["endpoint"]["min_cu"], config.defaults.min_cu);
        assert_eq!(q["month_usd"]["idle"], storage);
        assert_eq!(q["month_usd"]["always_on_max"], config.defaults.max_cu * 730.0 * p.usd_per_cu_hour + storage);
        let never = super::quote_of(&config, &super::QuoteBody { suspend_timeout_s: Some(0), min_cu: Some(1.0), ..Default::default() }).unwrap();
        assert_eq!(never["month_usd"]["idle"], never["month_usd"]["always_on_min"]);
        assert_eq!(never["endpoint"]["max_cu"], config.defaults.max_cu.max(1.0));
        for bad in [super::QuoteBody { min_cu: Some(4.0), max_cu: Some(2.0), ..Default::default() }, super::QuoteBody { min_cu: Some(0.1), ..Default::default() }, super::QuoteBody { storage_gb: Some(-1.0), ..Default::default() }] {
            assert!(super::quote_of(&config, &bad).is_err(), "{bad:?}");
        }
    }
}
