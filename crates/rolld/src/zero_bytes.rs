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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nul_in_an_api_address_is_refused_and_nowhere_else() {
        for refused in ["/v1/secrets/shares/a%00b", "/v1/code/repos/a/b/work?label=%00", "/v2/%00/manifests/x", "/git/%00/x", "/.well-known/est/%00/cacerts", "/v1?a=%00", "/v1/storages/%00", "/v1/streams/%00/topics", "/v1/tasks/queues/%00"] {
            let (path, query) = refused.split_once('?').map_or((refused, None), |(p, q)| (p, Some(q)));
            assert!(refuses(path, query), "{refused}");
        }
        for passes in ["/v1/secrets/shares/a%2500b", "/v1/secrets/shares/a", "/v1/tasks/publish/https://a.example/%00", "/v1/storage/buckets/b/objects/a%00b", "/v1/storage", "/internal/storage/s3", "/internal/x/%00", "/kafka/v3/%00", "/t/a/%00", "/v10/%00"] {
            assert!(!refuses(passes, None), "{passes}");
        }
        for path in ["/v1/storage/x", "/v1/streams/s/topics/t/records"] {
            assert!(!refuses(path, Some("key=%00")), "{path}");
        }
    }

    /// As its API answers it (`stream_broker::http`): on Kafka's wire it's a code.
    fn said_by_streams(e: stream_broker::error::KafkaError) -> Response {
        (StatusCode::from_u16(e.http_status()).unwrap(), axum::Json(serde_json::json!({ "error": e.message() }))).into_response()
    }

    /// What a body carries, each product says itself, in plain words.
    #[tokio::test]
    async fn what_the_database_cant_hold_is_the_callers_mistake() {
        let unfit = || code_sql::Error::Unfit("text can't contain NUL characters");
        let wrapped = || anyhow::Error::from(unfit()).context("reading");
        for (product, r) in [
            ("secrets", roll_secrets::Error::from(unfit()).into_response()),
            ("access", roll_access::Error::from(unfit()).into_response()),
            ("accounts", roll_accounts::Error::from(unfit()).into_response()),
            ("code", code_control::Error::from(unfit()).into_response()),
            ("code, wrapped", code_control::Error::from(anyhow::Error::from(unfit()).context("reading")).into_response()),
            ("apps", apps_control::Error::from(unfit()).into_response()),
            ("billing", roll_billing::Error::from(unfit()).into_response()),
            ("databases", tenant_control::Error::from(unfit()).into_response()),
            ("nosql", nosql_control::ControlError::from(wrapped()).into_response()),
            ("notify", roll_notify::Error::from(unfit()).into_response()),
            ("postgres", pg_control::control::ControlError::from(wrapped()).into_response()),
            ("previews", roll_previews::Error::from(unfit()).into_response()),
            ("redis", redis_control::ControlError::from(wrapped()).into_response()),
            ("search", search_control::ControlError::from(wrapped()).into_response()),
            ("streams", said_by_streams(stream_broker::error::KafkaError::stored(wrapped()))),
            ("tasks", tasks::TaskError::from(wrapped()).into_response()),
            ("workspace", roll_workspace::Error::from(unfit()).into_response()),
        ] {
            let status = r.status();
            let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some("text can't contain NUL characters")), "{product}: {body}");
        }
    }
}
