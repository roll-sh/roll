use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// What a control request answers when it fails: the codes of docs/sqlite/http-api.md and
/// docs/mysql/http-api.md.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    OutOfHistory(String),
    /// The database refused the SQL: `extra` is the product's own code for it.
    #[error("{message}")]
    Sql { message: String, extra: Value },
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    /// `409` with this code.
    #[error("{message}")]
    Conflict { code: &'static str, message: String },
    #[error("{0}")]
    TooLarge(String),
    /// The request itself took too long to arrive.
    #[error("{0}")]
    Late(String),
    #[error("{0}")]
    Busy(String),
    #[error("the account's spend cap is reached: raise it, or wait for the month to end")]
    SpendCap,
    /// Nothing ran: the database is another node's.
    #[error("the database is on another node now; try again")]
    Elsewhere,
    /// The same of one that is on its way to another node; or what ran was undone, and left nothing. [`crate::run_on_owner`] asks its next
    /// owner then, so a client only hears this if that takes too long. **Only where that is known**: the request is done again.
    #[error("the database is moving to another node; try again")]
    Moving,
    /// It may have been done. Never with a word of trying again.
    #[error("{0}")]
    Uncertain(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// [`Error::Busy`] of a database that couldn't be opened because storage failed: nothing of what was asked for has begun.
pub const UNOPENED: &str = "the database can't be opened just now, and nothing was done; try again";

/// Database `id` couldn't be opened because of `why`. A client only hears [`UNOPENED`]. The log tells an outage from damage, which no
/// trying again repairs; and from what a newer release wrote, which nobody has to look at.
pub fn unopened(id: &str, why: &anyhow::Error) -> Error {
    let error = tenant_log::for_the_log(why);
    match tenant_log::is_damage(why) {
        false if tenant_log::is_newer(why) => tracing::warn!(id, error, "a database isn't opened on this node: a newer release wrote what is stored of it"),
        true => tracing::error!(id, error, "a database can't be opened, and it isn't that storage is away: what is stored of it is damaged"),
        false => tracing::warn!(id, error, "a database can't be opened: storage failed"),
    }
    Error::Busy(UNOPENED.into())
}

/// Something was asked of a database that a newer release wrote, on a node that doesn't know it. That passes: with the deploy, or with
/// the next one.
pub fn newer(why: &anyhow::Error) -> Error {
    tracing::warn!(error = tenant_log::for_the_log(why), "a request isn't done on this node: a newer release wrote what is stored of its database");
    Error::Busy("a newer release of roll wrote this database, and the node that was asked doesn't know it yet; try again later".into())
}

impl Error {
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Error::Conflict { code, message: message.into() }
    }

    fn status(&self) -> (StatusCode, &'static str) {
        match self {
            Error::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid"),
            Error::OutOfHistory(_) => (StatusCode::BAD_REQUEST, "out_of_history"),
            Error::Sql { .. } => (StatusCode::BAD_REQUEST, "sql"),
            Error::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            Error::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Error::Conflict { code, .. } => (StatusCode::CONFLICT, code),
            Error::SpendCap => (StatusCode::PAYMENT_REQUIRED, "spend_cap_reached"),
            Error::TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
            Error::Late(_) => (StatusCode::REQUEST_TIMEOUT, "timeout"),
            Error::Busy(_) | Error::Elsewhere | Error::Moving => (StatusCode::SERVICE_UNAVAILABLE, "busy"),
            Error::Uncertain(_) => (StatusCode::INTERNAL_SERVER_ERROR, "uncertain"),
            Error::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }
}

impl From<code_sql::Error> for Error {
    fn from(e: code_sql::Error) -> Self {
        // (Nothing was done then, or what was begun goes on by itself: [`Error::Internal`] says "done or not".)
        if let Some(why) = e.callers_mistake() {
            return Error::Invalid(why.into());
        }
        if e.is_unavailable() { Error::Busy("roll can't look this up just now; try again".into()) } else { Error::Internal(e.into()) }
    }
}

impl From<tenant_log::Error> for Error {
    fn from(e: tenant_log::Error) -> Self {
        match e {
            tenant_log::Error::OutOfHistory(m) => Error::OutOfHistory(m),
            e @ tenant_log::Error::Unknown(_) => Error::Uncertain(e.to_string()),
            // (Not [`Error::Moving`]: how far the request had come isn't known here.)
            tenant_log::Error::Fenced(_) => Error::Busy("the database is moving to another node; try again".into()),
            tenant_log::Error::Storage(why) if tenant_log::is_newer(&why) => newer(&why),
            e => Error::Internal(e.into()),
        }
    }
}

/// On an answer: whoever runs the request may send it to the database's next owner, as it has done nothing here.
#[derive(Clone, Copy)]
pub(crate) struct NothingDone;

/// On an answer of something that only read: should its database have gone to another node while it ran, that one is asked instead.
#[derive(Clone, Copy)]
pub struct ChangedNothing;

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = self.status();
        let message = match &self {
            // Its text can name keys and hosts of the deployment: the log has it.
            Error::Internal(e) => {
                tracing::error!(error = format!("{e:#}"), "a database's control request failed");
                "something went wrong inside roll, and what was asked for may have been done or not: look before you ask again".to_string()
            }
            e => e.to_string(),
        };
        let mut body = json!({ "error": message, "code": code });
        if let Error::Sql { extra: Value::Object(extra), .. } = &self {
            body.as_object_mut().expect("an object").extend(extra.clone());
        }
        let mut r = (status, Json(body)).into_response();
        if matches!(self, Error::Elsewhere | Error::Moving) {
            r.extensions_mut().insert(NothingDone);
        }
        if status == StatusCode::SERVICE_UNAVAILABLE {
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        r
    }
}
