//! Control-plane HTTP API for Redis (`/v1/redis/...`), merged into rolld's API.

use crate::control::{Control, ControlError, DbOptions};
use crate::store::{RedisDb, Replica};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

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
            ControlError::Conflict(_) | ControlError::Moved => StatusCode::CONFLICT,
            ControlError::Forbidden(_) => StatusCode::FORBIDDEN,
            ControlError::Internal(e) if code_sql::unavailable(e) => StatusCode::SERVICE_UNAVAILABLE,
            ControlError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut r = (status, Json(json!({ "error": self.to_string() }))).into_response();
        if matches!(self, ControlError::Moved) {
            r.extensions_mut().insert(redis_server::NotOpened);
        }
        r
    }
}

pub fn router(control: Arc<Control>) -> Router {
    Router::new()
        .route("/v1/redis", get(info))
        .route("/v1/redis/databases", get(list).post(create))
        .route("/v1/redis/databases/{id}", get(show).patch(update).delete(remove))
        .route("/v1/redis/databases/{id}/branches", post(branch))
        .route("/v1/redis/databases/{id}/restore", post(restore))
        .route("/v1/redis/databases/{id}/password", post(rotate))
        .route("/v1/redis/databases/{id}/replicas", get(replicas).post(create_replica))
        .route("/v1/redis/databases/{id}/usage", get(usage))
        .route("/v1/redis/databases/{id}/unload", post(unload))
        .route("/v1/redis/databases/{id}/command", post(command))
        .route("/v1/redis/replicas/{id}", delete(delete_replica))
        .route("/v1/redis/replicas/{id}/unload", post(unload_replica))
        // In a cluster, a database's routes run on its owner.
        .layer(axum::middleware::from_fn_with_state(control.clone(), crate::cluster::owner_routes))
        .with_state(control)
}

/// What roll Redis offers here. A person who isn't roll's admin (a project's member: their
/// `SignedIn` without `Operator`) gets what's theirs to know: not the deployment's storage or how
/// many databases (every tenant's) are loaded.
async fn info(State(c): State<AppState>, ext: axum::http::Extensions) -> Json<Value> {
    let mut v = json!({
        "valkey_version": redis_engine::commands::server::VALKEY_VERSION,
        "region": c.cfg.region,
        "resp": format!("{}:{}", c.cfg.public_host, c.cfg.resp_port),
        "http": format!("{}:{}", c.cfg.public_host, c.cfg.http_port),
        "tls": c.cfg.tls,
        "storage": c.objects().description,
        "defaults": c.cfg.defaults,
        "pricing": c.cfg.pricing,
        "loaded": c.node.loaded().len(),
    });
    if ext.get::<roll_auth::SignedIn>().is_some() && !roll_auth::Operator::on(&ext)
        && let Some(o) = v.as_object_mut()
    {
        o.remove("storage");
        o.remove("loaded");
    }
    Json(v)
}

#[derive(Serialize)]
struct DbView {
    #[serde(flatten)]
    db: RedisDb,
    #[serde(flatten)]
    connection: Value,
    status: Value,
    replicas: Vec<ReplicaView>,
    /// The oldest moment it can go back to (Unix seconds), when one database is asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    restorable_from: Option<i64>,
}

#[derive(Serialize)]
struct ReplicaView {
    #[serde(flatten)]
    replica: Replica,
    #[serde(flatten)]
    connection: Value,
    status: Value,
}

fn replica_view(c: &Control, r: Replica) -> ReplicaView {
    ReplicaView { connection: c.connection(&r.id, &r.password), status: c.replica_status(&r), replica: r }
}

fn view(c: &Control, d: RedisDb) -> Result<DbView, ControlError> {
    let replicas = c.store.replicas(&d.id)?.into_iter().map(|r| replica_view(c, r)).collect();
    Ok(DbView { connection: c.connection(&d.id, &d.password), status: c.status(&d.id)?, replicas, restorable_from: None, db: d })
}

async fn list(State(c): State<AppState>) -> ApiResult<Vec<DbView>> {
    Ok(Json(c.list()?.into_iter().map(|d| view(&c, d)).collect::<Result<_, _>>()?))
}

#[derive(Deserialize)]
struct CreateReq {
    name: String,
    #[serde(flatten)]
    opts: DbOptions,
}

async fn create(State(c): State<AppState>, Json(r): Json<CreateReq>) -> ApiResult<DbView> {
    let d = c.create(&r.name, r.opts)?;
    Ok(Json(view(&c, d)?))
}

async fn show(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<DbView> {
    let d = c.get(&id)?;
    // Reading an idle database's history goes to object storage: without it, the rest still answers.
    let restorable_from = c.restorable_from(&d).await.inspect_err(|e| tracing::warn!(db = d.id, error = %e, "reading how far back it goes failed")).ok();
    Ok(Json(DbView { restorable_from, ..view(&c, d)? }))
}

async fn update(State(c): State<AppState>, Path(id): Path<String>, Json(o): Json<DbOptions>) -> ApiResult<DbView> {
    let d = c.update(&id, o)?;
    Ok(Json(view(&c, d)?))
}

async fn remove(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    c.delete(&id).await?;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Deserialize)]
struct BranchReq {
    name: String,
    /// Unix seconds; default now.
    at: Option<i64>,
}

async fn branch(State(c): State<AppState>, Path(id): Path<String>, Json(r): Json<BranchReq>) -> ApiResult<DbView> {
    let d = c.branch(&id, &r.name, r.at).await?;
    Ok(Json(view(&c, d)?))
}

#[derive(Deserialize)]
struct RestoreReq {
    at: i64,
    /// The archive's suffix (`<id>.<archive>`), chosen by the caller; default the time.
    archive: Option<String>,
}

async fn restore(State(c): State<AppState>, Path(id): Path<String>, Json(r): Json<RestoreReq>) -> ApiResult<Value> {
    let archive = c.restore(&id, r.at, r.archive.as_deref()).await?;
    Ok(Json(json!({ "restored_to": r.at, "previous_state": archive })))
}

/// A new password is a credential, and it cuts every client still using the old one: the gate
/// asks `admin` on the database (the catalogue's row), and a grant needs `reveal` there too, which
/// the gate says through `Capable` (a rule that would ask for reveal isn't asked here). The
/// operator carries no grant. Checked before anything changes.
async fn rotate(
    State(c): State<AppState>,
    Path(id): Path<String>,
    grant: Option<axum::Extension<roll_auth::Grant>>,
    capable: Option<axum::Extension<roll_auth::Capable>>,
) -> ApiResult<DbView> {
    if grant.is_some() && !capable.is_some_and(|axum::Extension(c)| c.has(roll_auth::scope::Action::Reveal)) {
        return Err(ControlError::Forbidden(format!("a new password for {id} is a credential: it needs reveal allowed on the database as well as admin")));
    }
    let d = c.rotate_password(&id)?;
    Ok(Json(view(&c, d)?))
}

async fn replicas(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Vec<ReplicaView>> {
    Ok(Json(c.replicas(&id)?.into_iter().map(|r| replica_view(&c, r)).collect()))
}

async fn create_replica(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<ReplicaView> {
    let r = c.create_replica(&id)?;
    Ok(Json(replica_view(&c, r)))
}

async fn delete_replica(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    c.delete_replica(&id).await?;
    Ok(Json(json!({ "deleted": id })))
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

async fn usage(State(c): State<AppState>, Path(id): Path<String>, Query(q): Query<UsageQuery>) -> ApiResult<crate::control::Usage> {
    Ok(Json(c.usage(&id, q.days.unwrap_or(30).clamp(1, 366))?))
}

async fn unload(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    Ok(Json(json!({ "unloaded": c.unload(&id).await? })))
}

/// A replica reloads from its primary's history on its next connection (after a restore; in a
/// cluster this runs on the node that serves it).
async fn unload_replica(State(c): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    c.store.replica(&id)?.ok_or_else(|| ControlError::NotFound(format!("no replica {id}")))?;
    Ok(Json(json!({ "unloaded": c.node.evict(&id).await? })))
}

#[derive(Deserialize)]
struct CommandReq {
    command: Vec<Value>,
}

/// Run a command (dashboard console). Replies use the same JSON shape as the REST API.
async fn command(State(c): State<AppState>, Path(id): Path<String>, Json(r): Json<CommandReq>) -> ApiResult<Value> {
    let args = r
        .command
        .iter()
        .map(|v| match v {
            Value::String(s) => Ok(bytes::Bytes::copy_from_slice(s.as_bytes())),
            Value::Number(n) => Ok(bytes::Bytes::from(n.to_string())),
            _ => Err(ControlError::Invalid("command arguments must be strings or numbers".into())),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let reply = c.command(&id, args).await?;
    Ok(Json(match &reply {
        redis_engine::Reply::Error(e) => json!({ "error": e }),
        r => json!({ "result": redis_server::http::to_json(r, false) }),
    }))
}
