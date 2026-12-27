//! Who sets what sends a bucket's contents into another bucket (`s3_server::sends` decides), and
//! `GET /v1/storage/sends`: the settings a destination refuses, and the ones from before roll
//! asked. The operator's: it names every account's buckets.

use crate::api::Params;
use crate::control::{Control, ControlError};
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::routing::get;
use axum::{Json, Router};
use s3_server::sends::{By, Caller, Refused, listed};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type AppState = Arc<Control>;

/// Who a request acts as, for the buckets it names besides its own.
pub(crate) struct Sender(pub By);

impl FromRequestParts<AppState> for Sender {
    type Rejection = ControlError;

    async fn from_request_parts(parts: &mut Parts, c: &AppState) -> Result<Self, Self::Rejection> {
        let ext = &parts.extensions;
        if let Some(crate::console::Caller(signed)) = ext.get::<crate::console::Caller>() {
            let server = c.server.get().cloned().ok_or_else(|| ControlError::Unavailable("the S3 API isn't connected to the control plane".into()))?;
            return Ok(Self(By::Session { server, signed: signed.clone(), peer: crate::console::peer(ext), user_agent: crate::console::user_agent(&parts.headers).map(str::to_string) }));
        }
        Ok(Self(By::Gate(Caller {
            person: ext.get::<roll_auth::SignedIn>().map(|s| s.user.clone()),
            grants: [roll_auth::Grant::on(ext), roll_auth::SessionGrant::on(ext)].into_iter().flatten().cloned().collect(),
            reach: roll_auth::Reach::on(ext).cloned().or_else(|| roll_auth::Unheld::on(ext).then(|| roll_auth::Reach(Arc::new(|_: &str, _| true)))),
        })))
    }
}

impl From<Refused> for ControlError {
    fn from(e: Refused) -> Self {
        match e {
            Refused::No(why) => Self::Invalid(why),
            Refused::Store(e) => e.into(),
        }
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route("/v1/storage/sends", get(list))
}

#[derive(Deserialize)]
struct After {
    /// The last answer's `next`.
    after: Option<String>,
}

async fn list(State(c): State<AppState>, Params(q): Params<After>) -> Result<Json<Value>, ControlError> {
    let (sends, next) = listed(&c.store, q.after.as_deref())?;
    Ok(Json(json!({ "sends": sends, "next": next })))
}
