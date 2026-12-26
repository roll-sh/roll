//! The way to the data API: which database a request is for, and its owner. What it says there is
//! `sqlite_server`'s, which asks [`crate::engine`] for the database its token opens.
//!
//! Behind the edge a request is refused before it takes a lease or wakes anything unless it carries
//! a live token of the database its host names. The one exception is a WebSocket: libSQL sends the
//! token as its first message, so the owner checks it then.

use crate::{Address, Sqlite};
use axum::Router;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::Arc;
use tenant_control::run_on_owner;
use tower::ServiceExt;

/// Where another node's requests for a database served here arrive on the internal API; the
/// client's own path follows.
const FORWARDED: &str = "/internal/sqlite/data";

type Front = (Arc<Sqlite>, Router);

/// The data API of every database, for rolld's own port and the edge's hosts.
pub fn router(s: Arc<Sqlite>) -> Router {
    let api = s.engine.router();
    Router::new().fallback(serve).with_state((s, api))
}

/// The internal API's part, for requests signed by a node of the cluster.
pub fn internal_router(s: Arc<Sqlite>) -> Router {
    let r = Router::new().nest_service(FORWARDED, router(s.clone()));
    match s.control.cluster() {
        Some(c) => r.layer(axum::middleware::from_fn_with_state(c.clone(), roll_cluster::require_signed)),
        None => r,
    }
}

/// The database a request's host names, behind the edge.
fn named(address: &Address, uri: &Uri, headers: &HeaderMap) -> Option<String> {
    let Address::Domain(domain) = address else { return None };
    let host = uri.host().or_else(|| headers.get(header::HOST)?.to_str().ok())?;
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h).to_ascii_lowercase();
    host.strip_suffix(domain.as_str())?.strip_suffix('.').filter(|id| !id.contains('.')).map(str::to_string)
}

fn refused(status: StatusCode, code: &str, why: &str) -> Response {
    // (`message` is where libSQL's clients look for it.)
    let mut r = (status, axum::Json(json!({ "error": why, "message": why, "code": code }))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    r
}

async fn run(api: Router, req: Request) -> Response {
    match api.oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

async fn serve(State((s, api)): State<Front>, mut req: Request) -> Response {
    let named = named(&s.address, req.uri(), req.headers());
    let id = match (roll_auth::bearer(req.headers()), named) {
        // One address on a node of its own: the server finds the database by the token.
        (_, None) if s.control.cluster().is_none() => return run(api, req).await,
        (Some(token), named) => match s.tokens().check(token) {
            // Another database's token says no more than a wrong one.
            Ok(Some((d, _))) if named.as_ref().is_none_or(|n| *n == d.id) => d.id,
            Ok(_) => return refused(StatusCode::UNAUTHORIZED, "unauthorized", "this token doesn't open this database: it is wrong, revoked or expired"),
            Err(e) => return e.into_response(),
        },
        (None, Some(id)) if roll_cluster::is_upgrade(req.headers()) => match s.control.catalog.live(&id) {
            Ok(_) => id,
            Err(_) => return refused(StatusCode::NOT_FOUND, "not_found", "no such database"),
        },
        (None, _) => return refused(StatusCode::UNAUTHORIZED, "unauthorized", "a token of the database is needed: Authorization: Bearer rlsq_…"),
    };
    // Sent on, it lands under FORWARDED on the owner's internal API.
    let own = req.uri().clone();
    let path = own.path_and_query().map_or("/", |p| p.as_str());
    let Ok(forwarded) = format!("{FORWARDED}{path}").parse::<Uri>() else { return refused(StatusCode::BAD_REQUEST, "invalid", "a path roll can't read") };
    req.extensions_mut().insert(OriginalUri(forwarded));
    run_on_owner(&s.control, &id, req, move |mut req: Request| async move {
        req.extensions_mut().insert(OriginalUri(own));
        run(api, req).await
    })
    .await
}
