//! `/v1/billing` and `/v1/orgs/{org}/billing` (docs/billing.md, "API"): JSON in and out, errors
//! as `{"error", "code"?}`.
//!
//! rolld's gate and roll-access decide who calls what: an org's routes by the caller's org role
//! (members read the summary; owners and admins see statements, set the cap and open Checkout and
//! the portal, with their signed-in session), `/v1/billing/me` is a signed-in person's own, and
//! `/v1/billing/accounts` is the operator's. Stripe's webhook is public: its signature is the
//! credential.

use crate::{Billing, Error, period_of};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post, put};
use axum::{Extension, Json, Router};
use bytes::Bytes;
use serde_json::{Value, json};
use std::sync::Arc;

type S = State<Arc<Billing>>;

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = match &self {
            Error::BadRequest(_) => (StatusCode::BAD_REQUEST, None),
            Error::NotFound(_) => (StatusCode::NOT_FOUND, None),
            Error::Conflict(_) => (StatusCode::CONFLICT, Some("conflict")),
            Error::Forbidden(_) => (StatusCode::FORBIDDEN, Some("forbidden")),
            Error::SpendCap(_) => (StatusCode::PAYMENT_REQUIRED, Some("spend_cap_reached")),
            Error::CiMinutes(_) => (StatusCode::PAYMENT_REQUIRED, Some("ci_minutes_used")),
            Error::Off => (StatusCode::SERVICE_UNAVAILABLE, Some("billing_off")),
            Error::Upstream(_) => (StatusCode::BAD_GATEWAY, Some("upstream")),
            Error::Db(code_sql::Error::Unfit(why)) => return Error::BadRequest((*why).into()).into_response(),
            Error::Db(e) => {
                tracing::warn!(error = %e, "billing: database");
                return (
                    if e.is_unavailable() { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::INTERNAL_SERVER_ERROR },
                    Json(json!({ "error": "billing's database failed; try again" })),
                )
                    .into_response();
            }
        };
        let mut body = json!({ "error": self.to_string() });
        if let Some(c) = code {
            body["code"] = json!(c);
        }
        (status, Json(body)).into_response()
    }
}

type R = Result<Json<Value>, Error>;

/// Every route billing serves (the router and the 503s without Stripe share it).
pub const ROUTES: &[&str] = &[
    "/v1/billing/plans",
    "/v1/billing/stripe/webhook",
    "/v1/billing/me",
    "/v1/billing/me/days",
    "/v1/billing/me/statements/{period}",
    "/v1/billing/me/cap",
    "/v1/billing/me/checkout",
    "/v1/billing/me/portal",
    "/v1/billing/accounts",
    "/v1/billing/accounts/{account}",
    "/v1/billing/accounts/{account}/statements/{period}",
    "/v1/orgs/{org}/billing",
    "/v1/orgs/{org}/billing/days",
    "/v1/orgs/{org}/billing/statements/{period}",
    "/v1/orgs/{org}/billing/cap",
    "/v1/orgs/{org}/billing/checkout",
    "/v1/orgs/{org}/billing/portal",
];

pub fn router(b: Arc<Billing>) -> Router {
    Router::new()
        .route("/v1/billing/plans", get(plans))
        .route("/v1/billing/stripe/webhook", post(webhook))
        .route("/v1/billing/me", get(me))
        .route("/v1/billing/me/days", get(me_days))
        .route("/v1/billing/me/statements/{period}", get(me_statement))
        .route("/v1/billing/me/cap", put(me_cap))
        .route("/v1/billing/me/checkout", post(me_checkout))
        .route("/v1/billing/me/portal", post(me_portal))
        .route("/v1/billing/accounts", get(accounts))
        .route(
            "/v1/billing/accounts/{account}",
            get(account).patch(set_account),
        )
        .route(
            "/v1/billing/accounts/{account}/statements/{period}",
            get(account_statement),
        )
        .route("/v1/orgs/{org}/billing", get(org))
        .route("/v1/orgs/{org}/billing/days", get(org_days))
        .route(
            "/v1/orgs/{org}/billing/statements/{period}",
            get(org_statement),
        )
        .route("/v1/orgs/{org}/billing/cap", put(org_cap))
        .route("/v1/orgs/{org}/billing/checkout", post(org_checkout))
        .route("/v1/orgs/{org}/billing/portal", post(org_portal))
        .with_state(b)
}

/// Without Stripe every billing route answers 503 `billing_off`.
pub fn off_router() -> Router {
    ROUTES.iter().fold(Router::new(), |r, p| {
        r.route(p, any(|| async { Error::Off.into_response() }))
    })
}

fn period(b: &Billing, p: &str) -> String {
    match p {
        "current" => period_of(b.now()),
        "last" => crate::last_period(b.now()),
        p => p.to_string(),
    }
}

fn body(raw: &Bytes) -> Result<Value, Error> {
    if raw.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(raw).map_err(|_| Error::BadRequest("the body isn't JSON".into()))
}

/// `{"cap_usd": "50"}` (or a number), or `null` for the plan's default.
fn cap_of(raw: &Bytes) -> Result<Option<i64>, Error> {
    let v = body(raw)?;
    match v.get("cap_usd") {
        Some(Value::Null) => Ok(None),
        Some(c) => crate::money::usd_from_json(c)
            .map(Some)
            .map_err(Error::BadRequest),
        None => Err(Error::BadRequest(
            "give cap_usd: an amount, or null for the plan's default".into(),
        )),
    }
}

fn plan_of(raw: &Bytes) -> Result<String, Error> {
    body(raw)?
        .get("plan")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| Error::BadRequest("give plan: pro, team or scale".into()))
}

async fn plans(State(b): S) -> R {
    let p = b.prices();
    let rates = |r: crate::machines::TierRates| json!({ "vcpu_usd": crate::money::usd(r.vcpu), "memory_gb_usd": crate::money::usd(r.memory_gb), "disk_gb_usd": crate::money::usd(r.disk_gb) });
    Ok(Json(json!({
        // roll's own plan isn't one to buy or pick: it's never listed.
        "plans": b.plans().0.iter().filter(|p| !p.internal).map(|p| json!({
            "id": p.id, "name": p.name, "price_usd": crate::money::usd(p.price_nanos), "included_usd": crate::money::usd(p.included_nanos),
            "asleep_free_gb": p.asleep_free_gb, "cap": p.cap, "checkout": p.checkout, "quotas": p.quotas, "ci": p.ci, "affiliated_orgs": p.affiliated_orgs,
        })).collect::<Vec<_>>(),
        "machines": {
            "per": "hour, billed per millisecond",
            "shared": rates(p.shared),
            "vm": rates(p.vm),
            "premium": [{ "up_to_memory_gb": 32, "factor": "1.00" }, { "up_to_memory_gb": 64, "factor": "1.05" }],
            "minimum_per_start_minutes": 10,
            "minimum_from_memory_gb": 64,
        },
        "ci": {
            "per": "minute, billed per millisecond",
            "vcpu_usd": crate::money::usd(crate::ci::price(1000, 60_000)),
            "memory_gb_per_vcpu": crate::ci::MB_PER_VCPU / 1024,
        },
    })))
}

async fn webhook(State(b): S, headers: HeaderMap, raw: Bytes) -> R {
    let sig = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok());
    b.webhook(sig, &raw).await?;
    Ok(Json(json!({ "received": true })))
}

fn person(p: Option<Extension<roll_auth::SignedIn>>) -> Result<String, Error> {
    p.map(|Extension(p)| p.user).ok_or_else(|| {
        Error::BadRequest(
            "the operator has no account of their own: use /v1/billing/accounts/{account}".into(),
        )
    })
}

type Me = Option<Extension<roll_auth::SignedIn>>;

async fn me(State(b): S, p: Me) -> R {
    Ok(Json(b.summary(&person(p)?)?))
}

async fn me_days(State(b): S, p: Me) -> R {
    Ok(Json(b.days(&person(p)?)?))
}

async fn me_statement(State(b): S, p: Me, Path(pe): Path<String>) -> R {
    Ok(Json(b.statement(&person(p)?, &period(&b, &pe))?))
}

async fn me_cap(State(b): S, p: Me, raw: Bytes) -> R {
    let a = person(p)?;
    Ok(Json(b.set_cap(&a, cap_of(&raw)?).await?))
}

async fn me_checkout(State(b): S, p: Me, raw: Bytes) -> R {
    let a = person(p)?;
    let page = b.page(&a, None);
    Ok(Json(b.checkout(&a, &plan_of(&raw)?, &page).await?))
}

async fn me_portal(State(b): S, p: Me) -> R {
    let a = person(p)?;
    let page = b.page(&a, None);
    Ok(Json(b.portal(&a, &page).await?))
}

async fn org(State(b): S, p: Me, g: Option<Extension<roll_auth::Grant>>, Path(org): Path<String>) -> R {
    // A token's person, as in their session; the operator's reads everything.
    let viewer = p.map(|Extension(p)| p.user).or_else(|| g.and_then(|Extension(g)| g.user.map(|u| u.to_string())));
    Ok(Json(b.summary_for(&b.org_account(&org)?, viewer.as_deref())?))
}

async fn org_days(State(b): S, Path(org): Path<String>) -> R {
    Ok(Json(b.days(&b.org_account(&org)?)?))
}

async fn org_statement(State(b): S, Path((org, pe)): Path<(String, String)>) -> R {
    Ok(Json(b.statement(&b.org_account(&org)?, &period(&b, &pe))?))
}

async fn org_cap(State(b): S, Path(org): Path<String>, raw: Bytes) -> R {
    let a = b.org_account(&org)?;
    Ok(Json(b.set_cap(&a, cap_of(&raw)?).await?))
}

async fn org_checkout(State(b): S, Path(org): Path<String>, raw: Bytes) -> R {
    let a = b.org_account(&org)?;
    let page = b.page(&a, Some(&org));
    Ok(Json(b.checkout(&a, &plan_of(&raw)?, &page).await?))
}

async fn org_portal(State(b): S, Path(org): Path<String>) -> R {
    let a = b.org_account(&org)?;
    let page = b.page(&a, Some(&org));
    Ok(Json(b.portal(&a, &page).await?))
}

async fn accounts(State(b): S) -> R {
    Ok(Json(b.list()?))
}

async fn account(State(b): S, Path(a): Path<String>) -> R {
    Ok(Json(b.summary(&a)?))
}

async fn set_account(State(b): S, Path(a): Path<String>, raw: Bytes) -> R {
    Ok(Json(b.set_terms(&a, &body(&raw)?).await?))
}

async fn account_statement(State(b): S, Path((a, pe)): Path<(String, String)>) -> R {
    Ok(Json(b.statement(&a, &period(&b, &pe))?))
}
