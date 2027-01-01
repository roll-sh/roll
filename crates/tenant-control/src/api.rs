//! The routes both products have, with the same answers (docs/sqlite/http-api.md,
//! docs/mysql/http-api.md), and what their own routes share.

pub use crate::error::ChangedNothing;
use crate::{Control, Database, Error, Page, Result, Settings, run_on_owner};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{FromRequest, FromRequestParts, Path, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderName, HeaderValue, StatusCode, request::Parts};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// What a product adds to the shared answers.
pub trait Product: Send + Sync + 'static {
    fn control(&self) -> &Arc<Control>;
    /// How to connect to `d`: fields of its answer.
    fn connection(&self, d: &Database) -> Value;
    /// What one database's own answer has besides (its tokens, its users).
    fn detail(&self, d: &Database) -> Result<Value>;
}

/// `d` as every route answers it.
pub fn view(p: &dyn Product, d: &Database) -> Value {
    with(json!(d), p.connection(d))
}

/// `a` with the fields of `b`.
pub fn with(mut a: Value, b: Value) -> Value {
    if let (Some(a), Value::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}

/// How long a request's body may take to arrive.
const ARRIVES: Duration = Duration::from_secs(30);

pub(crate) async fn in_time<T>(body: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ARRIVES, body).await.map_err(|_| Error::Late("the request's body took too long to arrive".into()))
}

/// A body as it came, of at most the route's limit.
pub struct Raw(pub Bytes);

impl<S: Send + Sync> FromRequest<S> for Raw {
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        in_time(Bytes::from_request(req, state)).await?.map(Raw).map_err(|e| match e {
            BytesRejection::FailedToBufferBody(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => Error::TooLarge("the request's body is too large".into()),
            e => Error::Invalid(format!("reading the request's body: {e}")),
        })
    }
}

/// A JSON body, whatever its `Content-Type`: a mistake in it answers the contract's error.
pub struct Body<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        let Raw(bytes) = Raw::from_request(req, state).await?;
        let body: &[u8] = if bytes.is_empty() { b"{}" } else { &bytes };
        serde_json::from_slice(body).map(Body).map_err(|e| Error::Invalid(format!("the request's body: {e}")))
    }
}

/// The query string.
pub struct Params<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Params<T> {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        axum::extract::Query::try_from_uri(&parts.uri).map(|q| Params(q.0)).map_err(|e| Error::Invalid(e.body_text()))
    }
}

/// Run `f` to its end, also when the client that asked for it leaves.
pub async fn whole<T: Send + 'static>(f: impl Future<Output = Result<T>> + Send + 'static) -> Result<T> {
    tokio::spawn(f).await.map_err(|e| Error::Internal(e.into()))?
}

/// The workspace project that a new database goes in: its account pays for it.
pub fn project_of(headers: &HeaderMap) -> Option<String> {
    headers.get("x-roll-project")?.to_str().ok().map(|p| p.trim().to_string()).filter(|p| !p.is_empty())
}

/// Middleware: a route with `{id}` in its path runs on that database's owner.
pub async fn on_owner(State(control): State<Arc<Control>>, req: Request, next: Next) -> Response {
    let prefix = format!("/v1/{}/databases/", control.product().name);
    let id = req.uri().path().strip_prefix(&prefix).and_then(|rest| rest.split('/').next()).unwrap_or_default().to_string();
    // One that doesn't exist takes no lease.
    match control.catalog.find(&id) {
        Ok(Some(_)) => run_on_owner(&control, &id, req, move |req| next.run(req)).await,
        Ok(None) => crate::catalog::no_such(&id).into_response(),
        Err(e) => e.into_response(),
    }
}

/// The list, one database, changing, deleting and undeleting it, its branches, restore and usage.
pub fn routes<P: Product>(p: Arc<P>) -> Router {
    let name = p.control().product().name;
    let one = format!("/v1/{name}/databases/{{id}}");
    let owner = axum::middleware::from_fn_with_state(p.control().clone(), on_owner);
    let owned = Router::new()
        .route(&one, patch(update::<P>).delete(remove::<P>))
        .route(&format!("{one}/restore"), post(restore::<P>))
        .route(&format!("{one}/trash"), delete(remove_for_good::<P>))
        .route_layer(owner);
    Router::new()
        .route(&format!("/v1/{name}/databases"), get(list::<P>))
        .route(&one, get(show::<P>))
        .route(&format!("{one}/undelete"), post(undelete::<P>))
        .route(&format!("{one}/branches"), get(branches::<P>))
        .route(&format!("{one}/usage"), get(usage::<P>))
        .merge(owned)
        .with_state(p)
}

#[derive(Deserialize)]
struct ListQuery {
    q: Option<String>,
    project: Option<String>,
    #[serde(default)]
    deleted: bool,
    limit: Option<usize>,
    after: Option<String>,
}

/// Whether the caller may read database `id`, as the gate decided for a person (docs/members.md).
/// The operator, and a token's request, whose answer the gate narrows itself, see every one here.
fn reads(ext: &Extensions, id: &str) -> bool {
    roll_auth::Reach::on(ext).is_none_or(|r| r.allows(id, roll_auth::scope::Action::Read))
}

async fn list<P: Product>(State(p): State<Arc<P>>, Params(q): Params<ListQuery>, ext: Extensions) -> Result<Response> {
    let limit = q.limit.unwrap_or(100).clamp(1, 200);
    let page = Page { q: q.q, deleted: q.deleted, parent: None, after: q.after };
    let c = p.control();
    let (found, next) = match &q.project {
        Some(project) => c.catalog.list_of(&c.project_databases(project)?, &page, limit, |d| reads(&ext, &d.id))?,
        None => c.catalog.list(&page, limit, |d| reads(&ext, &d.id))?,
    };
    let views: Vec<Value> = found.iter().map(|d| view(&*p, d)).collect();
    let mut r = Json(views).into_response();
    if let Some(next) = next.and_then(|n| HeaderValue::from_str(&n).ok()) {
        r.headers_mut().insert(HeaderName::from_static("x-roll-next-after"), next);
    }
    Ok(r)
}

async fn show<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>) -> Result<Json<Value>> {
    let c = p.control();
    let d = c.catalog.find(&id)?.ok_or_else(|| crate::catalog::no_such(&id))?;
    let from = c.restorable_from_ms(&d).await.inspect_err(|e| tracing::warn!(id, error = %e, "reading how far back a database goes failed")).ok();
    let v = with(view(&*p, &d), json!({ "restorable_from_ms": from, "branches": c.catalog.branches(&id)?, "shorter": c.shorter_soon(&d)? }));
    Ok(Json(with(v, p.detail(&d)?)))
}

async fn update<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>, Body(s): Body<Settings>) -> Result<Json<Value>> {
    Ok(Json(view(&*p, &p.control().update(&id, s).await?)))
}

async fn remove<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>) -> Result<Json<Value>> {
    let c = p.control().clone();
    let d = whole(async move { c.delete(&id).await }).await?;
    Ok(Json(view(&*p, &d)))
}

async fn remove_for_good<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>) -> Result<StatusCode> {
    let c = p.control().clone();
    whole(async move { c.delete_for_good(&id).await }).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn undelete<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>) -> Result<Json<Value>> {
    Ok(Json(view(&*p, &p.control().undelete(&id)?)))
}

async fn branches<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>) -> Result<Json<Vec<Value>>> {
    Ok(Json(p.control().branches(&id)?.iter().map(|d| view(&*p, d)).collect()))
}

#[derive(Deserialize)]
struct RestoreBody {
    at_ms: i64,
}

async fn restore<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>, Body(b): Body<RestoreBody>) -> Result<Json<Value>> {
    let c = p.control().clone();
    let (d, previous) = whole(async move { c.restore(&id, b.at_ms).await }).await?;
    Ok(Json(json!({ "database": view(&*p, &d), "restored_to_ms": b.at_ms, "previous": previous })))
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

async fn usage<P: Product>(State(p): State<Arc<P>>, Path(id): Path<String>, Params(q): Params<UsageQuery>) -> Result<Json<Value>> {
    let c = p.control();
    c.catalog.find(&id)?.ok_or_else(|| crate::catalog::no_such(&id))?;
    let totals = c.usage.totals(&id, q.days.unwrap_or(30).clamp(1, 366))?;
    Ok(Json(with(json!(totals), json!({ "account": c.standing(&id)? }))))
}
