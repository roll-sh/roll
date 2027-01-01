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
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use sqlite_worker::{Awake, Budget, Full, Hold, Pool, Share, Who};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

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
    ///
    /// Among several nodes this one has the database's lease then, taken now if nobody had it; or this is refused.
    async fn open(&self) -> Result<Awake, Refused>;
    /// The number of the lease under which this node serves it (its epoch), as far as the node knows without asking anybody. `None`:
    /// it has none any more. Another node may have newer commits then, so nothing that was read here may be told. Asked just before
    /// every answer of a stream goes out, on a WebSocket or over HTTP, and every piece of a cursor's.
    fn lease(&self) -> Option<i64> {
        Some(0)
    }
}

/// Why a request isn't served: an HTTP status, a code for programs and a sentence for people.
///
/// **The rule for every error, here and in Hrana's answers:** a client may do again what it's told wasn't done. So `busy` and
/// `unavailable` are only said of what didn't run and left nothing. Once something of a request was committed, an error is about
/// one statement and says what became of the others (`Stream::failed`), or it's `uncertain`; and what is told after a commit comes
/// from the commit, never from something that can still fail.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct Refused {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    /// Another node has the database: here it stays refused, so a WebSocket is closed, for its client to connect there.
    pub elsewhere: bool,
}

impl Refused {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Refused { status, code, message: message.into(), elsewhere: false }
    }

    /// Nothing ran: another node has the database.
    pub fn elsewhere() -> Self {
        Refused { elsewhere: true, ..Self::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "the database is on another node now: connect again") }
    }

    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "a token of the database is needed: Authorization: Bearer …")
    }

    /// What was asked for may have been done or not. (No status and no code that a client takes for "try again".)
    fn uncertain(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "uncertain", message)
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
            Unsure => Self::uncertain(e.to_string()),
            Start(_) | Storage(_) => Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.to_string()),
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

/// The way in, the same for every request of these databases, whichever route it arrives on: it has a place among those served at
/// a time, and its body is counted as it comes and has to be here in time.
///
/// The routes of [`Server::router`] go through it by themselves. Whatever reads a request's body before them, or serves these
/// databases beside them, does it inside [`Intake::enter`].
pub struct Intake {
    memory: Arc<Budget>,
    requests: Arc<Budget>,
    body_time: Duration,
    read_time: Duration,
    answer_time: Duration,
}

/// Bytes, counted for as long as anything has them.
struct Held(Bytes, #[allow(dead_code)] Hold);

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// What a route takes of a request's body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// All of it, before the route runs: at most so many bytes. A longer one is refused, at once if it says so.
    Whole(usize),
    /// An import's, as it comes: it may be as large as a database, and take as long.
    Stream,
}

/// Goes with a request that came through [`Intake::enter`]. (It's never sent to another node, which counts its own.)
#[derive(Clone, Copy)]
struct Entered {
    /// Its body is here, and counted.
    whole: bool,
}

impl Intake {
    /// `run` a request for `who`'s database, with as much of its body as it `takes`. The request keeps its place until its client has the
    /// answer, or doesn't read on. One that came through here already just runs.
    pub async fn enter<F: Future<Output = Response>>(&self, who: &Who, takes: Takes, req: Request, run: impl FnOnce(Request) -> F) -> Response {
        if req.extensions().get::<Entered>().is_some() {
            return run(req).await;
        }
        let place = match self.requests.take(who, 1) {
            Ok(place) => place,
            Err(full) => return Refused::from(full).into_response(),
        };
        let (mut parts, body) = req.into_parts();
        let whole = takes != Takes::Stream;
        let body = match takes {
            Takes::Stream => self.stream(who, body),
            Takes::Whole(most) => match self.body(who, body, most).await {
                Ok((bytes, hold)) => {
                    // (It may be sent on, as what it is now.)
                    if parts.headers.remove(header::TRANSFER_ENCODING).is_some() {
                        parts.headers.insert(header::CONTENT_LENGTH, bytes.len().into());
                    }
                    Bytes::from_owner(Held(bytes, hold)).into()
                }
                Err(e) => return e.into_response(),
            },
        };
        parts.extensions.insert(Entered { whole });
        let answer = run(Request::from_parts(parts, body)).await;
        out::relayed(answer, place, Instant::now() + self.answer_time, self.read_time)
    }

    /// A body that goes on as it comes: each piece is counted for as long as anything has it.
    fn stream(&self, who: &Who, body: Body) -> Body {
        use http_body_util::BodyExt;
        let (memory, who, wait, until) = (self.memory.clone(), who.clone(), self.body_time, Instant::now() + self.answer_time);
        Body::from_stream(futures::stream::unfold(Some(body), move |body| {
            let (memory, who) = (memory.clone(), who.clone());
            async move {
                let mut body = body?;
                loop {
                    let data = match tokio::time::timeout_at(until, body.frame()).await {
                        Ok(None) => return None,
                        Ok(Some(Ok(frame))) => frame.into_data(),
                        Ok(Some(Err(e))) => return Some((Err(std::io::Error::other(e)), None)),
                        Err(_) => return Some((Err(std::io::Error::other("the body took too long to arrive")), None)),
                    };
                    let Ok(data) = data else { continue };
                    return match memory.wait(&who, data.len(), until.min(Instant::now() + wait)).await {
                        Ok(hold) => Some((Ok(Bytes::from_owner(Held(data, hold))), Some(body))),
                        Err(full) => Some((Err(std::io::Error::other(full)), None)),
                    };
                }
            }
        }))
    }

    /// A body of at most `most` bytes.
    async fn body(&self, who: &Who, mut body: Body, most: usize) -> Result<(Bytes, Hold), Refused> {
        use http_body_util::BodyExt;
        let until = Instant::now() + self.body_time;
        let says = body.size_hint().exact().map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        if says.is_some_and(|n| n > most) {
            return Err(Refused::too_large("the request", most));
        }
        let (mut all, mut held) = (Vec::new(), self.memory.take(who, 0)?);
        loop {
            let frame = tokio::time::timeout_at(until, body.frame()).await.map_err(|_| Refused::late("the request's body took too long to arrive"))?;
            let Some(frame) = frame else { break };
            let Ok(frame) = frame else { return Err(Refused::invalid("the request's body didn't arrive whole")) };
            let Ok(data) = frame.into_data() else { continue };
            let length = all.len() + data.len();
            if length > most {
                return Err(Refused::too_large("the request", most));
            }
            if length > held.size() {
                // (The buffer grows by half each time, up to what was announced: never by that alone.)
                let size = length.max((held.size() / 2 * 3).min(says.unwrap_or(most)));
                held.grow(size - held.size())?;
                all.reserve_exact(size - all.len());
            }
            all.extend_from_slice(&data);
        }
        all.shrink_to_fit();
        held.shrink_to(all.len());
        Ok((all.into(), held))
    }
}

/// What a route needs of a request besides its body.
struct Door {
    headers: HeaderMap,
    entered: Option<Entered>,
}

impl<T: Sync> FromRequestParts<T> for Door {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &T) -> Result<Self, Self::Rejection> {
        Ok(Door { headers: parts.headers.clone(), entered: parts.extensions.get().copied() })
    }
}

/// The bounds of what clients can ask of a node (docs/databases/README.md, "What a node gives away").
#[derive(Clone, Debug)]
pub struct Config {
    /// The largest body of a request, and message of a WebSocket. Not of an import, whose size only the database's bounds.
    pub body_bytes: usize,
    /// The most that one answer takes. (Less on a small node: see [`Server::new`].)
    pub answer_bytes: usize,

    /// Until when a request's body has to be here.
    pub body_time: Duration,
    /// How long a client may leave a piece of its answer unread. All of it has a second more for each megabyte.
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
    /// A WebSocket that has SQL stored, but asks for nothing for this long, is closed: its client makes a new one. (The others may
    /// say nothing for as long as they like.)
    pub store_idle: Duration,
    /// A stream that isn't used for this long while it holds the database's write lock, which others wait for, is closed.
    pub writer_idle: Duration,
    /// How long an interactive transaction may hold the write lock altogether.
    pub writer_time: Duration,

    /// Requests at a time.
    pub requests: Share,
    /// Streams of Hrana over HTTP at a time, also those that wait for their client's next request.
    pub streams: Share,
    /// WebSockets at a time. Idle ones cost memory only.
    pub sockets: Share,
    /// WebSockets at a time that haven't said who they are. One more than these takes the place of the oldest of them.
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
            store_idle: s(60),
            writer_idle: s(5),
            writer_time: s(30),
            requests: Share { node: 4096, owner: 256, database: 128 },
            streams: Share { node: 8192, owner: 1024, database: 1024 },
            sockets: Share { node: 50_000, owner: 5000, database: 5000 },
            strangers: 2000,
        }
    }
}

pub struct Server {
    databases: Arc<dyn Databases>,
    cfg: Config,
    /// The pool's: one budget of bytes for all that these databases' clients sent.
    memory: Arc<Budget>,
    intake: Arc<Intake>,
    streams: Arc<Budget>,
    sockets: Arc<Budget>,
    strangers: Arc<hrana::ws::Strangers>,
    /// Whether it stops. Each WebSocket has a receiver for as long as it's there.
    stopping: tokio::sync::watch::Sender<bool>,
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
    /// `pool`: where the databases' workers are from. An answer is never larger than it has room for.
    pub fn new(databases: Arc<dyn Databases>, pool: &Pool, mut cfg: Config) -> Arc<Self> {
        cfg.answer_bytes = cfg.answer_bytes.min(pool.limits().answer_bytes as usize);
        Arc::new(Server {
            databases,
            memory: pool.memory().clone(),
            intake: Arc::new(Intake { memory: pool.memory().clone(), requests: Budget::new(cfg.requests), body_time: cfg.body_time, read_time: cfg.read_time, answer_time: cfg.copy_time }),
            streams: Budget::new(cfg.streams),
            sockets: Budget::of_parts(cfg.sockets, budget::counts::FEW),
            strangers: hrana::ws::Strangers::new(cfg.strangers),
            stopping: Default::default(),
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

    /// End every WebSocket, before the program that this is in does: what runs is answered first, and no new one is taken. Returns when
    /// the last is gone, which takes no longer than a request may. (A client that hears nothing can't know what was done, and some
    /// do it again.)
    pub async fn close_sockets(&self) {
        self.stopping.send_replace(true);
        self.stopping.closed().await;
    }

    /// The way in for requests that arrive elsewhere on this node.
    pub fn intake(&self) -> &Arc<Intake> {
        &self.intake
    }

    /// Whose request it is, and its place among those served at a time.
    async fn admit(&self, door: &Door) -> Result<(Caller, Option<Hold>), Refused> {
        let caller = self.databases.find(host(&door.headers), bearer(&door.headers)).await?;
        let place = match door.entered {
            Some(_) => None,
            None => Some(self.intake.requests.take(&caller.who(), 1)?),
        };
        Ok((caller, place))
    }

    /// A request's body, counted as it comes.
    async fn body(&self, door: &Door, who: &Who, body: Body) -> Result<(Bytes, Hold), Refused> {
        let most = self.cfg.body_bytes;
        if !door.entered.is_some_and(|e| e.whole) {
            return self.intake.body(who, body, most).await;
        }
        // (It's here. What it becomes is counted when the bytes, which are counted by themselves, are gone.)
        let body = axum::body::to_bytes(body, most).await.map_err(|_| Refused::too_large("the request", most))?;
        let held = self.memory.take(who, body.len())?;
        Ok((body, held))
    }

    /// Read what was sent, counted as what it becomes.
    fn read<T>(&self, (body, held): (Bytes, Hold), read: impl FnOnce(&[u8]) -> Result<T, String>) -> Result<(T, Option<Hold>), Refused> {
        // (Its texts take what they took in the body, which goes.)
        room::within(Some(held), || read(&body))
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
