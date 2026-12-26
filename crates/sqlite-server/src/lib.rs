//! roll sqlite over HTTP: libSQL's Hrana and a plain query API (docs/databases/README.md, docs/sqlite/http-api.md).
//!
//! [`Server::router`] serves every database of the node. Which one a request is for, and what its sender may do, is
//! [`Databases::find`]'s to say, on every request: a token that's revoked opens nothing from then on.
//!
//! - `GET /v2`, `/v3`, `/v3-protobuf`; `POST …/pipeline` and `…/cursor`: Hrana over HTTP (`hrana/http.rs`)
//! - a WebSocket at `/`: Hrana 1 to 3 (`hrana/ws.rs`)
//! - `POST /query`, `POST /batch`: plain JSON, what an agent with curl uses (`query.rs`)
//! - `GET /dump`, `POST /import`: the whole database, streamed (`copy.rs`)
//!
//! Hrana is implemented from its published specification (<https://github.com/tursodatabase/libsql>, `docs/HRANA_3_SPEC.md`, MIT).

mod copy;
mod hrana;
mod query;
mod split;
mod stream;

pub use copy::{DumpFormat, dump, import};
pub use query::{Query, QueryAnswer, QueryError, Statement, query};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use sqlite_worker::{Db, Ran};
use std::sync::Arc;
use std::time::Duration;

/// The databases of a node: sqlite-control's side.
#[async_trait::async_trait]
pub trait Databases: Send + Sync + 'static {
    /// The database that a request is for, by its `Host` or by its token, and what the token allows there. Asked on every request.
    async fn find(&self, host: Option<&str>, token: Option<&str>) -> Result<Caller, Refused>;
}

/// Who asks for what.
#[derive(Clone)]
pub struct Caller {
    pub database: Arc<dyn Database>,
    pub read_only: bool,
}

#[async_trait::async_trait]
pub trait Database: Send + Sync + 'static {
    /// The same for every caller of the same database.
    fn id(&self) -> &str;
    /// The database, woken if it's asleep. It stays open while a connection of it is held, not while this is.
    async fn open(&self) -> Result<Arc<Db>, Refused>;
    /// A statement ran: what to bill for it.
    fn used(&self, usage: Usage);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub queries: u64,
    pub rows_read: u64,
    pub rows_written: u64,
}

impl From<&Ran> for Usage {
    fn from(r: &Ran) -> Self {
        Usage { queries: 1, rows_read: r.rows_read, rows_written: r.rows_written }
    }
}

/// Why a request isn't served: an HTTP status, a code for programs and a sentence for people.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct Refused {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl Refused {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Refused { status, code, message: message.into() }
    }

    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "a token of the database is needed: Authorization: Bearer …")
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }

    fn too_large(what: &str, limit: usize) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("{what} is over the limit of {} MB", limit >> 20))
    }
}

/// Everything but an error of SQLite, which each API says in its own way.
impl From<sqlite_worker::Error> for Refused {
    fn from(e: sqlite_worker::Error) -> Self {
        use sqlite_worker::Error::*;
        match &e {
            Sql(_) => Self::new(StatusCode::BAD_REQUEST, "sql", e.to_string()),
            Busy(_) | Closed => Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy", e.to_string()),
            Lost(_) => Self::new(StatusCode::INTERNAL_SERVER_ERROR, "connection_lost", e.to_string()),
            Start(_) | Storage(_) | Unsure => Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.to_string()),
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        // (`message` is where Hrana's clients look for it.)
        let body = axum::Json(json!({ "error": self.message, "message": self.message, "code": self.code }));
        let mut r = (self.status, body).into_response();
        if self.status == StatusCode::SERVICE_UNAVAILABLE {
            r.headers_mut().insert(header::RETRY_AFTER, "1".parse().unwrap());
        }
        r
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// The largest body of a request, and message of a WebSocket. Not of an import, whose size only the database's bounds.
    pub body_bytes: usize,
    /// The most rows in one answer.
    pub answer_bytes: usize,
    pub statement_time: Duration,
    /// Requests at a time, for all databases and for one of them.
    pub requests: usize,
    pub database_requests: usize,
    /// WebSockets at a time, for all databases and for one of them. Idle ones cost memory only.
    pub sockets: usize,
    pub database_sockets: usize,
    /// A stream that isn't used for this long is closed, and with it the database can go to sleep.
    pub stream_idle: Duration,
    /// The same while it holds the database's write lock, which others wait for.
    pub writer_idle: Duration,
    /// How long an interactive transaction may hold the write lock altogether.
    pub writer_time: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            body_bytes: 32 << 20,
            answer_bytes: 32 << 20,
            statement_time: Duration::from_secs(30),
            requests: 1024,
            database_requests: 128,
            sockets: 50_000,
            database_sockets: 5000,
            stream_idle: Duration::from_secs(10),
            writer_idle: Duration::from_secs(5),
            writer_time: Duration::from_secs(30),
        }
    }
}

pub struct Server {
    databases: Arc<dyn Databases>,
    cfg: Config,
    requests: Arc<tokio::sync::Semaphore>,
    sockets: Arc<tokio::sync::Semaphore>,
    /// What each database has of them now; nothing for one that has none.
    shares: Arc<parking_lot::Mutex<std::collections::HashMap<(Kind, String), usize>>>,
    /// Streams of Hrana over HTTP between two requests, by their baton.
    waiting: parking_lot::Mutex<std::collections::HashMap<String, (stream::Stream, tokio::task::AbortHandle)>>,
}

type S = axum::extract::State<Arc<Server>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Request,
    Socket,
}

/// One of a database's share, until it's dropped.
struct Share {
    of: Arc<parking_lot::Mutex<std::collections::HashMap<(Kind, String), usize>>>,
    key: (Kind, String),
}

impl Drop for Share {
    fn drop(&mut self) {
        let mut of = self.of.lock();
        if let Some(n) = of.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                of.remove(&self.key);
            }
        }
    }
}

impl Server {
    pub fn new(databases: Arc<dyn Databases>, cfg: Config) -> Arc<Self> {
        let limit = |n| Arc::new(tokio::sync::Semaphore::new(n));
        Arc::new(Server { databases, requests: limit(cfg.requests), sockets: limit(cfg.sockets), shares: Default::default(), cfg, waiting: Default::default() })
    }

    pub fn router(self: &Arc<Self>) -> Router {
        use hrana::{http, ws};
        Router::new()
            .route("/", get(ws::upgrade))
            .route("/health", get(async || "ok"))
            .route("/v2", get(async || "Hrana over HTTP 2: JSON"))
            .route("/v3", get(async || "Hrana over HTTP 3: JSON"))
            .route("/v3-protobuf", get(async || "Hrana over HTTP 3: protobuf"))
            .route("/v2/pipeline", post(http::pipeline_json))
            .route("/v3/pipeline", post(http::pipeline_json))
            .route("/v3-protobuf/pipeline", post(http::pipeline_protobuf))
            .route("/v3/cursor", post(http::cursor_json))
            .route("/v3-protobuf/cursor", post(http::cursor_protobuf))
            .route("/query", post(query::route))
            .route("/batch", post(query::route))
            .route("/dump", get(copy::dump_route))
            .route("/import", post(copy::import_route))
            .with_state(self.clone())
    }

    /// Whose request it is, and its place among those served at a time.
    async fn admit(&self, headers: &HeaderMap) -> Result<(Caller, (tokio::sync::OwnedSemaphorePermit, Share)), Refused> {
        let place = self.requests.clone().try_acquire_owned().map_err(|_| Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "too many requests at once"))?;
        let caller = self.databases.find(host(headers), bearer(headers)).await?;
        let share = self.share(Kind::Request, &caller)?;
        Ok((caller, (place, share)))
    }

    /// One database's clients can't take what the others need.
    fn share(&self, kind: Kind, caller: &Caller) -> Result<Share, Refused> {
        let most = match kind {
            Kind::Request => self.cfg.database_requests,
            Kind::Socket => self.cfg.database_sockets,
        };
        let key = (kind, caller.database.id().to_string());
        let mut of = self.shares.lock();
        let n = of.entry(key.clone()).or_default();
        if *n >= most {
            return Err(Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "too many requests or connections of this database at once"));
        }
        *n += 1;
        drop(of);
        Ok(Share { of: self.shares.clone(), key })
    }

    async fn body(&self, body: axum::body::Body) -> Result<bytes::Bytes, Refused> {
        use http_body_util::BodyExt;
        let limited = http_body_util::Limited::new(body, self.cfg.body_bytes);
        match limited.collect().await {
            Ok(b) => Ok(b.to_bytes()),
            Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(Refused::too_large("the request", self.cfg.body_bytes)),
            Err(_) => Err(Refused::invalid("the request's body didn't arrive whole")),
        }
    }
}

fn host(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::HOST)?.to_str().ok()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// BLOBs in JSON: read with or without padding.
const BASE64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    base64::engine::GeneralPurposeConfig::new().with_encode_padding(true).with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);
