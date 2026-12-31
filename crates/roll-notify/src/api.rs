//! `/v1/notifications/me` (a person's own account) and `/v1/orgs/{org}/notifications`
//! (docs/notifications.md, "API"). rolld's gate and roll-access decide who calls what: an org's
//! members read, its owners and admins change where things go, and each person their own email.

use crate::{Error, Notify};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Extension, Json, Router};
use bytes::Bytes;
use serde_json::{Map, Value, json};
use std::sync::Arc;

type S = State<Arc<Notify>>;
type Me = Option<Extension<roll_auth::SignedIn>>;
type R = Result<Response, Error>;

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, said) = match &self {
            Error::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
            Error::NotFound(m) => (StatusCode::NOT_FOUND, m.clone()),
            Error::Conflict(m) => (StatusCode::CONFLICT, m.clone()),
            Error::Internal(e) => {
                tracing::warn!(error = %e, "notify");
                (StatusCode::INTERNAL_SERVER_ERROR, "that didn't work; try again".into())
            }
            Error::Db(code_sql::Error::Unfit(why)) => (StatusCode::BAD_REQUEST, (*why).into()),
            Error::Db(e) => {
                tracing::warn!(error = %e, "notify: database");
                (if e.is_unavailable() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::INTERNAL_SERVER_ERROR }, "roll's database failed; try again".into())
            }
        };
        (status, Json(json!({ "error": said }))).into_response()
    }
}

pub fn router(n: Arc<Notify>) -> Router {
    Router::new()
        .route("/v1/notifications/unsubscribe", get(unsubscribe_page).post(unsubscribe))
        .route("/v1/notifications/me", get(my_view))
        .route("/v1/notifications/me/problems", get(my_problems))
        .route("/v1/notifications/me/email", put(my_email))
        .route("/v1/notifications/me/places", post(my_add))
        .route("/v1/notifications/me/places/{place}", patch(my_change).delete(my_remove))
        .route("/v1/notifications/me/places/{place}/test", post(my_test))
        .route("/v1/notifications/me/places/{place}/deliveries", get(my_deliveries))
        .route("/v1/orgs/{org}/notifications", get(org_view))
        .route("/v1/orgs/{org}/notifications/email", put(org_email))
        .route("/v1/orgs/{org}/notifications/places", post(org_add))
        .route("/v1/orgs/{org}/notifications/places/{place}", patch(org_change).delete(org_remove))
        .route("/v1/orgs/{org}/notifications/places/{place}/test", post(org_test))
        .route("/v1/orgs/{org}/notifications/places/{place}/deliveries", get(org_deliveries))
        .with_state(n)
}

fn body(raw: &Bytes) -> Result<Map<String, Value>, Error> {
    match serde_json::from_slice(raw) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(Error::BadRequest("the body isn't a JSON object".into())),
    }
}

fn person(p: &Me) -> Result<String, Error> {
    p.as_ref().map(|Extension(p)| p.user.clone()).ok_or_else(|| Error::BadRequest("only a signed-in person has notifications of their own".into()))
}

fn ok(v: impl serde::Serialize) -> R {
    Ok(Json(v).into_response())
}

fn view(n: &Notify, account: &str, p: &Me) -> R {
    ok(n.view(account, p.as_ref().map(|Extension(p)| p.user.as_str()))?)
}

fn email(n: &Notify, account: &str, p: &Me, raw: &Bytes) -> R {
    let on = body(raw)?.get("on").and_then(Value::as_bool).ok_or_else(|| Error::BadRequest("give on: true or false".into()))?;
    n.set_my_email(account, &person(p)?, on)?;
    ok(json!({ "my_email": on }))
}

fn add(n: &Notify, account: &str, raw: &Bytes) -> R {
    Ok((StatusCode::CREATED, Json(n.add(account, &body(raw)?)?)).into_response())
}

fn remove(n: &Notify, account: &str, place: &str) -> R {
    n.remove(account, place)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn test(n: &Notify, account: &str, place: &str, p: &Me) -> R {
    ok(n.test(account, place, p.as_ref().map(|Extension(p)| p.user.as_str())).await?)
}

async fn my_view(State(n): S, p: Me) -> R {
    view(&n, &person(&p)?, &p)
}
async fn my_problems(State(n): S, p: Me) -> R {
    ok(n.waiting(&person(&p)?)?)
}
async fn my_email(State(n): S, p: Me, raw: Bytes) -> R {
    email(&n, &person(&p)?, &p, &raw)
}
async fn my_add(State(n): S, p: Me, raw: Bytes) -> R {
    add(&n, &person(&p)?, &raw)
}
async fn my_change(State(n): S, p: Me, Path(place): Path<String>, raw: Bytes) -> R {
    ok(n.change(&person(&p)?, &place, &body(&raw)?)?)
}
async fn my_remove(State(n): S, p: Me, Path(place): Path<String>) -> R {
    remove(&n, &person(&p)?, &place)
}
async fn my_test(State(n): S, p: Me, Path(place): Path<String>) -> R {
    test(&n, &person(&p)?, &place, &p).await
}
async fn my_deliveries(State(n): S, p: Me, Path(place): Path<String>) -> R {
    ok(n.deliveries(&person(&p)?, &place)?)
}

async fn org_view(State(n): S, p: Me, Path(org): Path<String>) -> R {
    view(&n, &n.org(&org)?, &p)
}
async fn org_email(State(n): S, p: Me, Path(org): Path<String>, raw: Bytes) -> R {
    email(&n, &n.org(&org)?, &p, &raw)
}
async fn org_add(State(n): S, Path(org): Path<String>, raw: Bytes) -> R {
    add(&n, &n.org(&org)?, &raw)
}
async fn org_change(State(n): S, Path((org, place)): Path<(String, String)>, raw: Bytes) -> R {
    ok(n.change(&n.org(&org)?, &place, &body(&raw)?)?)
}
async fn org_remove(State(n): S, Path((org, place)): Path<(String, String)>) -> R {
    remove(&n, &n.org(&org)?, &place)
}
async fn org_test(State(n): S, p: Me, Path((org, place)): Path<(String, String)>) -> R {
    test(&n, &n.org(&org)?, &place, &p).await
}
async fn org_deliveries(State(n): S, Path((org, place)): Path<(String, String)>) -> R {
    ok(n.deliveries(&n.org(&org)?, &place)?)
}

// ── one-click unsubscribe ──

#[derive(serde::Deserialize)]
struct Link {
    #[serde(default)]
    t: String,
}

/// A small page of its own: no dashboard, no session.
fn page(status: StatusCode, heading: &str, lead: &str, button: Option<&str>) -> Response {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let form = button.map(|t| format!("<form method=\"post\" action=\"?t={}\"><button>Stop these emails</button></form>", esc(t))).unwrap_or_default();
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"robots\" content=\"noindex\"><title>roll</title>\
         <style>body{{margin:0;font:14px/1.6 system-ui,sans-serif;background:#000;color:#ededed}}main{{max-width:420px;margin:12vh auto;padding:0 16px}}h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:#a1a1a1;margin:0 0 20px}}button{{font:inherit;background:#ededed;color:#000;border:0;border-radius:8px;padding:9px 16px;cursor:pointer}}\
         @media (prefers-color-scheme:light){{body{{background:#fff;color:#0a0a0a}}p{{color:#525252}}button{{background:#0a0a0a;color:#fff}}}}</style></head>\
         <body><main><h1>{}</h1><p>{}</p>{form}</main></body></html>",
        esc(heading),
        esc(lead)
    );
    (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], html).into_response()
}

fn bad_link() -> Response {
    page(StatusCode::BAD_REQUEST, "This link doesn't work any more", "You can turn emails off on the Notifications page in roll.", None)
}

/// A GET never acts: mail scanners open links.
async fn unsubscribe_page(State(n): S, Query(q): Query<Link>) -> Response {
    match n.unsubscribe_token(&q.t) {
        Some(_) => page(StatusCode::OK, "Stop these emails?", "roll won't email you any more when something goes wrong here. Nobody else's emails change.", Some(&q.t)),
        None => bad_link(),
    }
}

/// The token is the credential, so the body isn't read.
async fn unsubscribe(State(n): S, Query(q): Query<Link>) -> Response {
    match n.unsubscribe(&q.t) {
        Ok(()) => page(StatusCode::OK, "You won't get these emails any more", "You can turn them on again on the Notifications page in roll.", None),
        Err(Error::BadRequest(_)) => bad_link(),
        Err(e) => e.into_response(),
    }
}
