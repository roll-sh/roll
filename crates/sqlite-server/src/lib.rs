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
mod out;
mod query;
mod room;
mod split;
mod stream;

pub use copy::{DumpFormat, dump, import};
pub use query::{Query, QueryAnswer, QueryError, Statement, query};

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use sqlite_worker::{Awake, Budget, Full, Hold, Pool, Share, Who};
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
    /// Whoever pays for it, the same for all their databases: together they have a share of the node ([`Config`]). [`sqlite_worker::Db::open_of`]
    /// is given the same owner and id.
    fn owner(&self) -> &str {
        self.id()
    }
    /// How much of what one owner may have is theirs, in percent ([`Who::percent`]).
    fn percent(&self) -> u8 {
        100
    }
    /// The database, woken if it's asleep. What is done with it is counted there ([`sqlite_worker::Db::open`]'s `meter`). It stays open while this or a connection of it is held.
    async fn open(&self) -> Result<Awake, Refused>;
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

    fn late(what: &str) -> Self {
        Self::new(StatusCode::REQUEST_TIMEOUT, "timeout", what)
    }

    fn too_large(what: &str, limit: usize) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", format!("{what} is over the limit of {} MB", limit >> 20))
    }
}

impl From<Full> for Refused {
    fn from(e: Full) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy", e.to_string())
    }
}

/// Everything but an error of SQLite, which each API says in its own way.
impl From<sqlite_worker::Error> for Refused {
    fn from(e: sqlite_worker::Error) -> Self {
        use sqlite_worker::Error::*;
        if let Start(why) = &e {
            tracing::error!(error = %why, "a worker didn't start");
        }
        match &e {
            Sql(_) => Self::new(StatusCode::BAD_REQUEST, "sql", e.to_string()),
            Busy(_) | Full(_) | Closed => Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy", e.to_string()),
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
        // (Only what says that nothing ran: to try the rest again might do it twice.)
        if self.code == "busy" {
            r.headers_mut().insert(header::RETRY_AFTER, "1".parse().unwrap());
        }
        r
    }
}

/// The bounds of what clients can ask of a node (docs/databases/README.md, "What a node gives away").
#[derive(Clone, Debug)]
pub struct Config {
    /// The largest body of a request, and message of a WebSocket. Not of an import, whose size only the database's bounds.
    pub body_bytes: usize,
    /// The most that one answer takes.
    pub answer_bytes: usize,

    /// Until when a request's body has to be here.
    pub body_time: Duration,
    /// How long a client may leave a piece of its answer unread.
    pub read_time: Duration,
    pub statement_time: Duration,
    /// How long the statements of one request may run together.
    pub request_time: Duration,
    /// How long a dump, or the import of a SQLite file, may take.
    pub copy_time: Duration,
    /// How long an import of SQL may take. It holds the database's write lock.
    pub load_time: Duration,
    /// Until when a new WebSocket has to say who it is.
    pub hello_time: Duration,
    /// A stream that isn't used for this long is closed, and with it the database can go to sleep.
    pub stream_idle: Duration,
    /// The same while it holds the database's write lock, which others wait for.
    pub writer_idle: Duration,
    /// How long an interactive transaction may hold the write lock altogether.
    pub writer_time: Duration,

    /// Requests at a time.
    pub requests: Share,
    /// Streams of Hrana over HTTP at a time, also those that wait for their client's next request.
    pub streams: Share,
    /// WebSockets at a time. Idle ones cost memory only.
    pub sockets: Share,
    /// WebSockets at a time that haven't said who they are.
    pub strangers: usize,
}

impl Default for Config {
    fn default() -> Self {
        let s = Duration::from_secs;
        Config {
            body_bytes: 32 << 20,
            answer_bytes: 32 << 20,
            body_time: s(30),
            read_time: s(30),
            statement_time: s(30),
            request_time: s(120),
            copy_time: s(3600),
            load_time: s(300),
            hello_time: s(10),
            stream_idle: s(10),
            writer_idle: s(5),
            writer_time: s(30),
            requests: Share { node: 1024, owner: 256, database: 128 },
            streams: Share { node: 8192, owner: 2048, database: 1024 },
            sockets: Share { node: 50_000, owner: 10_000, database: 5000 },
            strangers: 2000,
        }
    }
}

pub struct Server {
    databases: Arc<dyn Databases>,
    cfg: Config,
    /// The pool's: one budget of bytes for all that rolld holds for these databases.
    memory: Arc<Budget>,
    requests: Arc<Budget>,
    streams: Arc<Budget>,
    sockets: Arc<Budget>,
    strangers: Arc<tokio::sync::Semaphore>,
    /// Streams of Hrana over HTTP between two requests, by their baton.
    waiting: parking_lot::Mutex<std::collections::HashMap<String, (stream::Stream, tokio::task::AbortHandle)>>,
}

type S = axum::extract::State<Arc<Server>>;

impl Caller {
    fn who(&self) -> Who {
        Who::new(self.database.owner(), self.database.id()).with_percent(self.database.percent())
    }
}

impl Server {
    /// `pool`: where the databases' workers are from.
    pub fn new(databases: Arc<dyn Databases>, pool: &Pool, cfg: Config) -> Arc<Self> {
        Arc::new(Server {
            databases,
            memory: pool.memory().clone(),
            requests: Budget::new(cfg.requests),
            streams: Budget::new(cfg.streams),
            sockets: Budget::new(cfg.sockets),
            strangers: Arc::new(tokio::sync::Semaphore::new(cfg.strangers)),
            cfg,
            waiting: Default::default(),
        })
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
    async fn admit(&self, headers: &HeaderMap) -> Result<(Caller, Hold), Refused> {
        let caller = self.databases.find(host(headers), bearer(headers)).await?;
        let place = self.requests.take(&caller.who(), 1)?;
        Ok((caller, place))
    }

    /// A request's body, counted as it comes.
    async fn body(&self, who: &Who, body: axum::body::Body) -> Result<(bytes::Bytes, Hold), Refused> {
        use http_body_util::BodyExt;
        let until = tokio::time::Instant::now() + self.cfg.body_time;
        let (mut body, mut all, mut held) = (body, Vec::new(), self.memory.take(who, 0)?);
        loop {
            let frame = tokio::time::timeout_at(until, body.frame()).await.map_err(|_| Refused::late("the request's body took too long to arrive"))?;
            let Some(frame) = frame else { break };
            let Ok(frame) = frame else { return Err(Refused::invalid("the request's body didn't arrive whole")) };
            let Ok(data) = frame.into_data() else { continue };
            if all.len() + data.len() > self.cfg.body_bytes {
                return Err(Refused::too_large("the request", self.cfg.body_bytes));
            }
            // (A buffer that grows is up to twice as large as what is in it.)
            held.grow(2 * data.len())?;
            all.extend_from_slice(&data);
        }
        held.shrink_to(all.len());
        Ok((all.into(), held))
    }

    /// Read what was sent, counted as what it becomes.
    fn read<T>(&self, (body, mut held): (bytes::Bytes, Hold), read: impl FnOnce(&[u8]) -> Result<T, String>) -> Result<(T, Hold), Refused> {
        let room = 2 * self.cfg.body_bytes;
        // (No byte becomes more than this: an empty request of a pipeline is three.)
        held.grow(room.min(body.len().saturating_mul(300)))?;
        let (t, took) = room::within(room, || read(&body)).map_err(|e| match e {
            room::Bad::TooLarge => Refused::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "the request holds too many values or statements: send it in parts"),
            room::Bad::Invalid(e) => Refused::invalid(format!("the request can't be read: {e}")),
        })?;
        // (Texts take what they took in the body.)
        held.shrink_to(took + body.len());
        Ok((t, held))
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
