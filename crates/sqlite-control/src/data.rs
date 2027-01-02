//! The way to the data API: which database a request is for, and its owner. What it says there is
//! `sqlite_server`'s, which asks [`crate::engine`] for the database its token opens.
//!
//! Behind the edge a request is refused before it takes a lease or wakes anything unless it carries
//! a live token of the database its host names. The one exception is a WebSocket's opening handshake: libSQL
//! sends the token as its first message, so the owner checks it then. Until then it takes nothing of the
//! database's or its account's: a place among the node's sockets that haven't said who they are
//! (`sqlite_server::Config::strangers`), and the database's lease, which goes back once it's idle.

use crate::Sqlite;
use axum::Router;
use axum::body::HttpBody;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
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
    let api = s.server.router();
    Router::new().fallback(serve).with_state((s, api))
}

/// The internal API's part, for requests signed by a node of the cluster.
/// rolld adds it after the API's gate, on purpose: what it nests has no route names, and those are the operator's alone at the gate.
pub fn internal_router(s: Arc<Sqlite>) -> Router {
    let r = Router::new().nest_service(FORWARDED, router(s.clone()));
    match s.control.cluster() {
        Some(c) => r.layer(axum::middleware::from_fn_with_state(c.clone(), roll_cluster::require_signed)),
        None => r,
    }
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

/// Whether it's a WebSocket's opening handshake, and nothing else: it has no body that anybody would wait for.
fn opens_a_socket(req: &Request) -> bool {
    req.method() == Method::GET && req.uri().path() == "/" && roll_cluster::is_upgrade(req.headers()) && req.body().is_end_stream()
}

async fn serve(State((s, api)): State<Front>, mut req: Request) -> Response {
    let host = req.uri().host().or_else(|| req.headers().get(header::HOST)?.to_str().ok());
    let named = s.address.names(host);
    let token = roll_auth::bearer(req.headers());
    let stranger = token.is_none();
    let id = match (token, named) {
        // One address on a node of its own: the server finds the database by the token.
        (_, None) if s.control.cluster().is_none() => return run(api, req).await,
        (Some(token), named) => match s.tokens().check(token) {
            // Another database's token says no more than a wrong one.
            Ok(Some((d, _))) if named.as_ref().is_none_or(|n| *n == d.id) => d.id,
            Ok(_) => return refused(StatusCode::UNAUTHORIZED, "unauthorized", "this token doesn't open this database: it is wrong, revoked or expired"),
            Err(e) => return e.into_response(),
        },
        (None, Some(id)) if opens_a_socket(&req) => match s.control.catalog.live(&id) {
            Ok(_) => id,
            Err(e @ tenant_control::Error::Busy(_)) => return e.into_response(),
            Err(_) => return refused(StatusCode::NOT_FOUND, "not_found", "no such database"),
        },
        (None, _) => return refused(StatusCode::UNAUTHORIZED, "unauthorized", "a token of the database is needed: Authorization: Bearer rlsq_…"),
    };
    // Sent on, it lands under FORWARDED on the owner's internal API.
    let own = req.uri().clone();
    let path = own.path_and_query().map_or("/", |p| p.as_str());
    let Ok(forwarded) = format!("{FORWARDED}{path}").parse::<Uri>() else { return refused(StatusCode::BAD_REQUEST, "invalid", "a path roll can't read") };
    req.extensions_mut().insert(OriginalUri(forwarded));
    req.extensions_mut().insert(roll_cluster::Door(FORWARDED));
    let here = move |mut req: Request| async move {
        req.extensions_mut().insert(OriginalUri(own));
        run(api, req).await
    };
    if stranger {
        return run_on_owner(&s.control, &id, req, here).await;
    }
    s.counted(&id, s.engine.cfg.body_bytes, req, |req| run_on_owner(&s.control, &id, req, here)).await
}
