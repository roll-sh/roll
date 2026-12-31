//! A `%00` in an API request's path or query is the caller's mistake: no id, name or filter of roll's has a NUL in it, and
//! Postgres refuses to look for one. So it's a 400 here, before the gate, which looks up what a path names too. What a body
//! carries, each product answers itself ([`code_sql::Error::callers_mistake`]).

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// Where this holds. Not where a customer's own data is in the address (S3's keys in `/v1/storage`, where a task is sent to;
/// `/kafka` and `/t`, wire protocols of streams and tasks), and not between nodes (`/internal`), where it comes on as its client
/// sent it.
const HERE: &[&str] = &["/v1", "/v2", "/git", "/.well-known"];
const NOT_HERE: &[&str] = &["/v1/storage", "/v1/kafka", "/v1/tasks/publish"];
/// Here a query may have one: a record's key.
const NOT_IN_QUERY: &[&str] = &["/v1/streams"];

fn under(path: &str, of: &[&str]) -> bool {
    of.iter().any(|p| path.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// (`%2500` is the text `%00`, and stays that.)
fn refuses(path: &str, query: Option<&str>) -> bool {
    let has = path.contains("%00") || query.is_some_and(|q| q.contains("%00")) && !under(path, NOT_IN_QUERY);
    has && under(path, HERE) && !under(path, NOT_HERE)
}

pub async fn front(req: Request, next: Next) -> Response {
    if refuses(req.uri().path(), req.uri().query()) {
        let said = "the address can't contain a NUL character (%00)";
        return (StatusCode::BAD_REQUEST, axum::Json(serde_json::json!({ "error": said }))).into_response();
    }
    next.run(req).await
}
