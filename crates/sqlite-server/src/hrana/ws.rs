//! Hrana over a WebSocket: many streams on one connection, each with a task of its own. A socket that says nothing keeps
//! nothing but itself: its streams give their connections back after a while (`Config::stream_idle`), and the database sleeps.
//!
//! Every byte of a socket is counted as it's read ([`Counted`]), for its database, from the moment its client has said who it is.
//! Before that it gets a few KB and a few seconds, and less if many others come who don't say it either.
//!
//! **A socket that we end, for whatever reason, answers first what was asked for on it.** A client that hears nothing can't know what
//! was done, and some do it again by themselves (Go's `database/sql`). So every way out is an [`End`], and there is one place that
//! ends sockets ([`upgrade`]).

use super::{BatchIn, CURSOR, Encoding, Request, Response, Sql, Stored, json, protobuf, serve};
use crate::room::Counted as Listed;
use crate::stream::{Entry, Failure, Run, Stream, both};
use crate::{Caller, Config, Refused, S, Server, out};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response as HttpResponse};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use sqlite_worker::{Counts, Hold};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error as Broken, Message as Frame};

/// Streams of one socket.
const STREAMS: usize = 128;
/// Requests of a stream that wait for the ones before them; then the socket isn't read any further.
const QUEUE: usize = 64;
/// The most entries, and about the most bytes, that one fetch from a cursor answers.
const FETCH: (usize, usize) = (4096, 1 << 20);
/// How much a socket may send before its client has said who it is.
const GREETING: usize = 16 << 10;
/// A socket is read in pieces of this size.
const READ: usize = 4 << 10;

pub enum Message {
    Hello { token: Option<String> },
    Request { request_id: i32, job: Job },
}

pub enum Job {
    OpenStream { stream_id: i32 },
    CloseStream { stream_id: i32 },
    Stream { stream_id: i32, request: Request },
    OpenCursor { stream_id: i32, cursor_id: i32, batch: BatchIn },
    CloseCursor { cursor_id: i32 },
    FetchCursor { cursor_id: i32, max_count: u32 },
    StoreSql { sql_id: i32, sql: Sql },
    CloseSql { sql_id: i32 },
}

pub enum Answer {
    Hello(Result<(), Failure>),
    Response(i32, Result<Reply, Failure>),
}

pub enum Reply {
    OpenStream,
    OpenCursor,
    CloseCursor,
    FetchCursor { entries: Vec<Entry>, done: bool },
    Stream(Response),
}

impl Answer {
    fn held(self) -> Option<Hold> {
        match self {
            Answer::Response(_, Ok(Reply::FetchCursor { entries, .. })) => entries.into_iter().map(Entry::held).fold(None, both),
            Answer::Response(_, Ok(Reply::Stream(mut r))) => r.held(),
            _ => None,
        }
    }
}

/// A stream's request, its SQL filled in.
enum Task {
    Request(Request),
    OpenCursor { id: i32, run: Box<Run> },
    CloseCursor { id: i32 },
    FetchCursor { id: i32, max: usize },
}

/// One that waits for its stream, and what it holds meanwhile: its part of the node's memory, and of its socket's queue.
struct Todo {
    id: i32,
    task: Task,
    held: Hold,
    _queued: OwnedSemaphorePermit,
}

/// What a client is told, and what counts it until it's written.
type Told = (Frame, Option<Hold>);

/// Whose socket it is.
struct Who {
    host: Option<String>,
    token: Mutex<Option<String>>,
    /// We end it. What runs is answered; what hasn't begun doesn't any more.
    ending: AtomicBool,
}

/// The sockets whose clients haven't said who they are. Another one always has a place: if there are too many, the oldest gives
/// up its own. So whoever says hello at once is heard, however many others only wait.
pub struct Strangers {
    most: usize,
    /// By their number, which goes up.
    all: Mutex<(u64, BTreeMap<u64, oneshot::Sender<()>>)>,
}

struct Stranger {
    of: Arc<Strangers>,
    number: u64,
    /// Ends when its place is another's.
    place: oneshot::Receiver<()>,
}

impl Strangers {
    pub fn new(most: usize) -> Arc<Self> {
        Arc::new(Strangers { most: most.max(1), all: Mutex::default() })
    }

    fn come(self: &Arc<Self>) -> Stranger {
        let (theirs, place) = oneshot::channel();
        let (next, all) = &mut *self.all.lock();
        *next += 1;
        all.insert(*next, theirs);
        while all.len() > self.most {
            all.pop_first();
        }
        Stranger { of: self.clone(), number: *next, place }
    }
}

impl Drop for Stranger {
    fn drop(&mut self) {
        self.of.all.lock().1.remove(&self.number);
    }
}

/// What a socket has sent that isn't a message yet, and since when.
struct Reading {
    unread: Mutex<(Unread, Option<Instant>)>,
    /// It sent more than there was room for.
    over: AtomicBool,
}

enum Unread {
    /// Before hello: how much may still come.
    Greeting(usize),
    Counted(Hold),
}

impl Reading {
    /// Something was read. False: it's more than there is room for.
    fn more(&self, n: usize) -> bool {
        let (unread, began) = &mut *self.unread.lock();
        began.get_or_insert_with(Instant::now);
        let fits = match unread {
            Unread::Greeting(left) => left.checked_sub(n).map(|l| *left = l).is_some(),
            Unread::Counted(held) => held.grow(n).is_ok(),
        };
        self.over.fetch_or(!fits, Relaxed);
        fits
    }

    /// The client said who it is: what comes from now on is counted there.
    fn count(&self, held: Hold) {
        *self.unread.lock() = (Unread::Counted(held), None);
    }

    /// `n` of it was a message; what counts it goes with it. (A ping between two parts of one isn't: `whole` is false.)
    fn message(&self, n: usize, whole: bool) -> Option<Hold> {
        let (unread, began) = &mut *self.unread.lock();
        match unread {
            Unread::Greeting(_) => None,
            Unread::Counted(held) => {
                let its = held.split(n);
                if whole {
                    // (At most this is left of the next one. What is over was the frames' headers.)
                    held.shrink_to(READ);
                }
                if held.size() <= READ {
                    *began = None;
                }
                Some(its)
            }
        }
    }
}

impl Reading {
    /// Since when the message is coming that isn't whole yet, if there is one.
    fn began(&self) -> Option<Instant> {
        self.unread.lock().1
    }
}

/// A connection whose bytes are counted as they come in.
struct Counted {
    io: TokioIo<Upgraded>,
    reading: Arc<Reading>,
}

impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.io).poll_read(cx, buf))?;
        let n = buf.filled().len() - before;
        Poll::Ready(if self.reading.more(n) { Ok(()) } else { Err(io::Error::other("too much at once")) })
    }
}

impl AsyncWrite for Counted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, b)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

type Socket = WebSocketStream<Counted>;

pub async fn upgrade(State(s): S, mut request: axum::extract::Request) -> HttpResponse {
    let says = |headers: &HeaderMap, name, what: &str| headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).any(|v| v.trim().eq_ignore_ascii_case(what));
    let headers = request.headers();
    if !(says(headers, header::CONNECTION, "upgrade") && says(headers, header::UPGRADE, "websocket")) {
        return "roll sqlite: connect with a libSQL client, or POST {\"sql\": \"SELECT 1\"} to /query, with Authorization: Bearer <token>\n".into_response();
    }
    let protocol = ["hrana3-protobuf", "hrana3", "hrana2", "hrana1"].into_iter().find(|p| says(headers, header::SEC_WEBSOCKET_PROTOCOL, p));
    let key = headers.get(header::SEC_WEBSOCKET_KEY).filter(|_| says(headers, header::SEC_WEBSOCKET_VERSION, "13")).map(|k| derive_accept_key(k.as_bytes()));
    let who = Arc::new(Who { host: crate::host(headers).map(String::from), token: Mutex::new(crate::bearer(headers).map(String::from)), ending: AtomicBool::new(false) });
    let (Some(accept), Some(upgrade)) = (key.and_then(|k| HeaderValue::from_str(&k).ok()), request.extensions_mut().remove::<OnUpgrade>()) else {
        return Refused::invalid("that isn't a WebSocket's opening handshake (version 13)").into_response();
    };
    let stopping = s.stopping.subscribe();
    if *stopping.borrow() {
        return Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "this server is stopping: connect again").into_response();
    }
    let mut stranger = s.strangers.come();
    let encoding = if protocol == Some("hrana3-protobuf") { Encoding::Protobuf } else { Encoding::Json };
    tokio::spawn(async move {
        // (It gets as long as for hello altogether.)
        let until = Instant::now() + s.cfg.hello_time;
        let Ok(Ok(io)) = (tokio::select! {
            io = tokio::time::timeout_at(until, upgrade) => io,
            _ = &mut stranger.place => return,
        }) else {
            return;
        };
        let reading = Arc::new(Reading { unread: Mutex::new((Unread::Greeting(GREETING), None)), over: AtomicBool::new(false) });
        // (Small buffers: most sockets wait most of the time.)
        let config = WebSocketConfig::default().read_buffer_size(READ).write_buffer_size(0).max_message_size(Some(s.cfg.body_bytes)).max_frame_size(Some(s.cfg.body_bytes));
        let socket = Socket::from_raw_socket(Counted { io: TokioIo::new(io), reading: reading.clone() }, Role::Server, Some(config)).await;
        let (to, from) = socket.split();
        let (answers, told) = mpsc::channel(QUEUE);
        let writing = tokio::spawn(write(to, told, s.cfg.read_time));
        let mut client = Client { s, from, reading, who, encoding, answers, stopping };
        let mut running = JoinSet::new();
        let end = match client.listen(until, stranger, &mut running).await {
            End::Ours(end) => {
                // (Each has its own deadlines. If the client doesn't read what it's told, that ends them too.)
                client.who.ending.store(true, Relaxed);
                while running.join_next().await.is_some() {}
                end
            }
            End::Gone => {
                running.shutdown().await;
                close(1000, "")
            }
        };
        let _ = client.answers.send((end, None)).await;
        let Client { stopping, answers, .. } = client;
        drop(answers);
        let _ = writing.await;
        drop(stopping);
    });
    let mut r = StatusCode::SWITCHING_PROTOCOLS.into_response();
    r.headers_mut().extend([(header::CONNECTION, HeaderValue::from_static("upgrade")), (header::UPGRADE, HeaderValue::from_static("websocket")), (header::SEC_WEBSOCKET_ACCEPT, accept)]);
    if let Some(p) = protocol {
        r.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(p));
    }
    r
}

/// Send what the streams answer, until the socket ends or the client doesn't read on.
async fn write(mut to: SplitSink<Socket, Frame>, mut told: mpsc::Receiver<Told>, pause: Duration) {
    while let Some((f, _held)) = told.recv().await {
        let (last, time) = (f.is_close(), out::time(f.len(), pause));
        if !matches!(tokio::time::timeout(time, to.send(f)).await, Ok(Ok(()))) || last {
            return;
        }
    }
}

fn close(code: u16, why: impl Into<String>) -> Frame {
    // (A close frame holds 123 bytes of reason.)
    let mut why: String = why.into();
    while why.len() > 120 {
        why.pop();
    }
    Frame::Close(Some(CloseFrame { code: CloseCode::from(code), reason: why.into() }))
}

fn frame(a: &Answer, encoding: Encoding) -> Frame {
    match encoding {
        Encoding::Json => Frame::text(String::from_utf8(json::server(a)).expect("JSON is UTF-8")),
        Encoding::Protobuf => Frame::binary(protobuf::server(a)),
    }
}

async fn find(s: &Server, who: &Who) -> Result<Caller, Refused> {
    let token = who.token.lock().clone();
    s.databases.find(who.host.as_deref(), token.as_deref()).await
}

/// The reading end of a socket.
struct Client {
    s: Arc<Server>,
    from: SplitStream<Socket>,
    reading: Arc<Reading>,
    who: Arc<Who>,
    encoding: Encoding,
    answers: mpsc::Sender<Told>,
    /// Becomes true when the server stops, which waits until this is gone.
    stopping: watch::Receiver<bool>,
}

/// Returns when the server stops.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // (One whose server is gone has nobody to stop for.)
    if stopping.wait_for(|s| *s).await.is_err() {
        std::future::pending().await
    }
}

/// How a socket ends.
enum End {
    /// Its client left, or doesn't read what it's told: nobody is there for an answer.
    Gone,
    /// We end it, with this frame.
    Ours(Frame),
}

fn end(code: u16, why: impl Into<String>) -> End {
    End::Ours(close(code, why))
}

/// Why the first stream that ends the socket does, if one does.
async fn ended(running: &mut JoinSet<Option<Frame>>) -> Frame {
    loop {
        match running.join_next().await {
            Some(Ok(Some(why))) => return why,
            Some(_) => {}
            None => std::future::pending().await,
        }
    }
}

/// A socket's place among those of its database, and which that is.
type Place = (Hold, sqlite_worker::Who);

impl Client {
    async fn tell(&self, a: Answer) -> Result<(), End> {
        self.answers.send((frame(&a, self.encoding), None)).await.map_err(|_| End::Gone)
    }

    /// The next message, whole; pings are answered on the way. `None`: none had begun by `quiet`.
    async fn message(&mut self, quiet: Option<Instant>) -> Result<Option<(Bytes, Option<Hold>)>, End> {
        loop {
            // One that has begun has to be here as soon as a request's body. (A socket that may say nothing needs no timer.)
            let (mut timer, reading, time) = (None, &self.reading, self.s.cfg.body_time);
            let next = std::future::poll_fn(|cx| {
                if let Poll::Ready(m) = self.from.poll_next_unpin(cx) {
                    return Poll::Ready(Some(m));
                }
                let Some(end) = reading.began().map(|began| began + time).or(quiet) else { return Poll::Pending };
                let timer = timer.get_or_insert_with(|| Box::pin(tokio::time::sleep_until(end)));
                if timer.deadline() != end {
                    timer.as_mut().reset(end);
                }
                timer.as_mut().poll(cx).map(|()| None)
            });
            let next = match next.await {
                Some(next) => next,
                None if self.reading.began().is_none() => return Ok(None),
                None => return Err(end(1008, "a message took too long to arrive")),
            };
            let b: Bytes = match next {
                Some(Ok(Frame::Text(t))) if self.encoding == Encoding::Json => t.into(),
                Some(Ok(Frame::Binary(b))) if self.encoding == Encoding::Protobuf => b,
                Some(Ok(Frame::Ping(b) | Frame::Pong(b))) => {
                    self.reading.message(b.len() + 6, false);
                    continue;
                }
                Some(Ok(Frame::Text(_) | Frame::Binary(_))) => return Err(end(1003, "that kind of message isn't the chosen encoding's")),
                Some(Ok(Frame::Close(_) | Frame::Frame(_))) | None => return Err(End::Gone),
                Some(Err(Broken::Io(_) | Broken::ConnectionClosed | Broken::AlreadyClosed)) if !self.reading.over.load(Relaxed) => return Err(End::Gone),
                Some(Err(_)) => return Err(end(1009, "a message is too large, or too much is in progress: it wasn't read. What came before it is answered")),
            };
            let held = self.reading.message(b.len(), true);
            return Ok(Some((b, held)));
        }
    }

    /// The client says who it is. What the socket takes is counted for that database from now on.
    async fn hello(&mut self, token: Option<String>) -> Result<Place, End> {
        if token.is_some() {
            *self.who.token.lock() = token;
        }
        let place = async {
            let who = find(&self.s, &self.who).await?.who();
            let place = self.s.sockets.take(&who, 1)?;
            self.reading.count(self.s.memory.take(&who, READ)?);
            Ok::<_, Refused>((place, who))
        };
        let place = place.await;
        let told = place.as_ref().map(|_| ()).map_err(|e| Failure::from(e.clone()));
        self.tell(Answer::Hello(told)).await?;
        place.map_err(|_| end(1008, "not authorized"))
    }

    /// Read the socket and hand its requests to their streams, which are `running`; how to end it.
    async fn listen(&mut self, until: Instant, mut stranger: Stranger, running: &mut JoinSet<Option<Frame>>) -> End {
        let mut stopping = self.stopping.clone();
        let hello = async {
            let b = self.message(None).await?.map(|(b, _)| b).unwrap_or_default();
            let m = match self.encoding {
                Encoding::Json => crate::room::within(None, || json::message(&b)),
                Encoding::Protobuf => crate::room::within(None, || protobuf::message(&b)),
            };
            match m {
                Ok((Message::Hello { token }, _)) => self.hello(token).await,
                _ => Err(end(1002, "the first message must be hello")),
            }
        };
        let said = tokio::select! {
            said = tokio::time::timeout_at(until, hello) => said,
            () = stopped(&mut stopping) => return end(1001, "this server is stopping: connect again"),
            _ = &mut stranger.place => return end(1013, "too many connections at once: try again in a moment"),
        };
        let place = match said {
            Ok(Ok(place)) => place,
            Ok(Err(end)) => return end,
            Err(_) => return end(1008, "nobody said hello in time"),
        };
        drop(stranger);
        self.serve(place, running).await.unwrap_or_else(|end| end)
    }

    async fn serve(&mut self, (mut _place, mut of): Place, running: &mut JoinSet<Option<Frame>>) -> Result<End, End> {
        let mut streams: HashMap<i32, mpsc::Sender<Todo>> = HashMap::new();
        let mut cursors: HashMap<i32, i32> = HashMap::new();
        let mut stored = Stored::default();
        // How much of this socket's may wait for its streams. (In KB.) Beyond it nothing more is read.
        let whole = (self.s.cfg.body_bytes >> 10).max(1) as u32;
        let queue = Arc::new(Semaphore::new(whole as usize));
        loop {
            // SQL that's stored isn't kept for a socket that nobody uses.
            let quiet = (!stored.is_empty()).then(|| Instant::now() + self.s.cfg.store_idle);
            let answers = self.answers.clone();
            let mut stopping = self.stopping.clone();
            let next = tokio::select! {
                next = self.message(quiet) => next?,
                () = stopped(&mut stopping) => return Err(end(1001, "this server is stopping: connect again")),
                // (Nothing is written any more.)
                _ = answers.closed() => return Err(End::Gone),
                why = ended(running) => return Err(End::Ours(why)),
            };
            let Some((b, held)) = next else {
                if queue.available_permits() < whole as usize {
                    // (Its client waits for an answer.)
                    continue;
                }
                return Err(end(1001, "nothing was asked for in a while: connect again"));
            };
            let Some(held) = held else { return Err(end(1002, "the first message must be hello")) };
            let size = ((b.len() >> 10) as u32 + 1).min(whole);
            let queued = queue.clone().acquire_many_owned(size).await.map_err(|_| End::Gone)?;
            let encoding = self.encoding;
            let read = self.s.read((b.clone(), held), |b| match encoding {
                Encoding::Json => json::message(b),
                Encoding::Protobuf => protobuf::message(b),
            });
            let (message, held) = match read {
                Ok((message, Some(held))) => (message, held),
                Ok((_, None)) => return Err(end(1011, "")),
                Err(e) => {
                    // (There is no room for it now, or it's too much: only that request fails.)
                    let id = match encoding {
                        Encoding::Json => json::request_id(&b),
                        Encoding::Protobuf => protobuf::request_id(&b),
                    };
                    match id.filter(|_| e.status != StatusCode::BAD_REQUEST) {
                        Some(id) => self.tell(Answer::Response(id, Err(e.into()))).await?,
                        None => return Err(end(if e.status == StatusCode::BAD_REQUEST { 1002 } else { 1009 }, e.message)),
                    }
                    continue;
                }
            };
            let (request_id, job) = match message {
                Message::Hello { token } => {
                    (_place, of) = self.hello(token).await?;
                    continue;
                }
                Message::Request { request_id, job } => (request_id, job),
            };
            // A request goes to its stream; what needs none is answered here.
            let (stream_id, task) = match job {
                Job::OpenStream { stream_id } => {
                    if streams.contains_key(&stream_id) {
                        return Err(end(1002, format!("the stream {stream_id} is open already")));
                    }
                    let answer = if streams.len() >= STREAMS {
                        Err(Failure::new("TOO_MANY_STREAMS", format!("a connection has at most {STREAMS} streams")))
                    } else {
                        let (tasks, todo) = mpsc::channel(QUEUE);
                        running.spawn(run(self.s.clone(), self.who.clone(), todo, self.answers.clone(), self.encoding));
                        streams.insert(stream_id, tasks);
                        Ok(Reply::OpenStream)
                    };
                    self.tell(Answer::Response(request_id, answer)).await?;
                    continue;
                }
                Job::StoreSql { sql_id, sql } => {
                    let answer = stored.put(sql_id, sql, &self.s.memory, &of).map(|()| Reply::Stream(Response::StoreSql));
                    self.tell(Answer::Response(request_id, answer)).await?;
                    continue;
                }
                Job::CloseSql { sql_id } => {
                    stored.remove(sql_id);
                    self.tell(Answer::Response(request_id, Ok(Reply::Stream(Response::CloseSql)))).await?;
                    continue;
                }
                Job::CloseStream { stream_id } => (stream_id, Ok(Task::Request(Request::Close))),
                Job::Stream { stream_id, request } => (stream_id, with_sql(request, &stored).map(Task::Request)),
                Job::OpenCursor { stream_id, cursor_id, batch } => {
                    if cursors.contains_key(&cursor_id) {
                        return Err(end(1002, format!("the cursor {cursor_id} is open already")));
                    }
                    if cursors.len() < STREAMS {
                        cursors.insert(cursor_id, stream_id);
                    }
                    (stream_id, batch.resolve(&stored).map(|b| Task::OpenCursor { id: cursor_id, run: Box::new(Run::new(b)) }))
                }
                Job::FetchCursor { cursor_id, max_count } => match cursors.get(&cursor_id) {
                    Some(stream) => (*stream, Ok(Task::FetchCursor { id: cursor_id, max: max_count as usize })),
                    None => return Err(end(1002, format!("there is no cursor {cursor_id}"))),
                },
                Job::CloseCursor { cursor_id } => match cursors.remove(&cursor_id) {
                    Some(stream) => (stream, Ok(Task::CloseCursor { id: cursor_id })),
                    None => return Err(end(1002, format!("there is no cursor {cursor_id}"))),
                },
            };
            let closes = matches!(task, Ok(Task::Request(Request::Close)));
            let failed = match (streams.get(&stream_id), task) {
                (_, Err(e)) => e,
                (Some(stream), Ok(task)) => match stream.send(Todo { id: request_id, task, held, _queued: queued }).await {
                    Ok(()) => {
                        if closes {
                            streams.remove(&stream_id);
                            cursors.retain(|_, s| *s != stream_id);
                        }
                        continue;
                    }
                    Err(_) => Failure::new("STREAM_CLOSED", "the stream was closed"),
                },
                // (One that couldn't be opened is closed all the same.)
                (None, Ok(_)) if closes => {
                    self.tell(Answer::Response(request_id, Ok(Reply::Stream(Response::Close)))).await?;
                    continue;
                }
                (None, Ok(_)) => Failure::new("STREAM_NOT_FOUND", format!("there is no stream {stream_id}")),
            };
            self.tell(Answer::Response(request_id, Err(failed))).await?;
        }
    }
}

/// A request with the SQL that the socket has stored in the place of its id.
fn with_sql(r: Request, stored: &Stored) -> Result<Request, Failure> {
    let text = |sql, sql_id| super::text(sql, sql_id, stored).map(Some);
    let fill = |s: super::Stmt| Ok::<_, Failure>(super::Stmt { sql: text(s.sql, s.sql_id)?, sql_id: None, ..s });
    Ok(match r {
        Request::Execute(s) => Request::Execute(fill(s)?),
        Request::Batch(b) => Request::Batch(BatchIn { steps: b.steps.into_iter().map(|Listed(s)| Ok(Listed(super::StepIn { condition: s.condition, stmt: fill(s.stmt)? }))).collect::<Result<_, Failure>>()? }),
        Request::Sequence { sql, sql_id } => Request::Sequence { sql: text(sql, sql_id)?, sql_id: None },
        Request::Describe { sql, sql_id } => Request::Describe { sql: text(sql, sql_id)?, sql_id: None },
        other => other,
    })
}

/// A stream's cursors, and what counts the batch of each.
type Cursors = HashMap<i32, (Run, Hold)>;

/// One stream's life. Answers wait until what they tell is stored, all that came together at once. If the socket has to end with it,
/// the frame that says why.
async fn run(s: Arc<Server>, socket: Arc<Who>, mut todo: mpsc::Receiver<Todo>, answers: mpsc::Sender<Told>, encoding: Encoding) -> Option<Frame> {
    let mut stream: Option<Stream> = None;
    let mut cursors: Cursors = HashMap::new();
    loop {
        let expires = stream.as_ref().filter(|s| s.awake()).map(|st| st.expires(&s.cfg));
        let next = match expires {
            Some(at) => match tokio::time::timeout_at(at, todo.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    if let Some(st) = &mut stream {
                        st.expire();
                    }
                    // One that has nothing to go on from is as good as new, and needs no memory until then.
                    stream = stream.filter(|s| s.dead() || s.counts() != Counts::default());
                    cursors.clear();
                    continue;
                }
            },
            None => todo.recv().await,
        };
        let mut next = next?;
        // What was answered so far, written already: it's told once it's stored.
        let mut done: Vec<(i32, Told)> = vec![];
        let mut closed = false;
        let small = |id, e: Failure| (id, (frame(&Answer::Response(id, Err(e)), encoding), None));
        let found = async {
            let caller = find(&s, &socket).await?;
            let place = s.intake.requests.wait(&caller.who(), 1, Instant::now() + s.cfg.body_time).await?;
            Ok::<_, Refused>((caller, place))
        };
        match found.await {
            Err(e) => {
                // (A transaction ends here: what the client sends next must not run outside of it.)
                if let Some(st) = &mut stream {
                    st.expire();
                }
                cursors.clear();
                done.push(small(next.id, e.into()));
            }
            Ok((caller, _place)) => {
                let who = caller.who();
                let st = match &mut stream {
                    // (Another token may have come since, even one of another database.)
                    Some(st) if st.caller.database.id() == caller.database.id() => {
                        st.caller = caller;
                        st
                    }
                    Some(st) if !st.renews() => {
                        cursors.clear();
                        st.expire();
                        st
                    }
                    other => {
                        cursors.clear();
                        other.insert(Stream::new(caller, s.memory.clone(), None))
                    }
                };
                let mut written = 0;
                loop {
                    let Todo { id, task, held, _queued } = next;
                    closed = matches!(task, Task::Request(Request::Close));
                    // (While a cursor is open everything is a part of what that began, also what is refused because of it.)
                    if cursors.is_empty() {
                        st.begin(s.cfg.answer_bytes, &s.cfg);
                    } else {
                        st.go_on(s.cfg.answer_bytes, &s.cfg);
                    }
                    let answer = async {
                        if socket.ending.load(Relaxed) {
                            return Err(Failure::new("CONNECTION_CLOSED", "the connection was being closed, and this wasn't run"));
                        }
                        one(st, &mut cursors, task, held, &s.cfg).await
                    };
                    let answer = tokio::select! {
                        // (The client is gone: so is what it asked for.)
                        _ = answers.closed() => return None,
                        answer = answer => answer,
                    };
                    let answer = Answer::Response(id, answer);
                    let told = frame(&answer, encoding);
                    written += told.len();
                    // What counted it goes on counting what it says.
                    done.push(match answer.held() {
                        Some(mut held) => {
                            held.shrink_to(told.len());
                            (id, (told, Some(held)))
                        }
                        None => match s.memory.take(&who, told.len()) {
                            Ok(held) => (id, (told, Some(held))),
                            Err(_) => small(id, super::untold()),
                        },
                    });
                    if closed || done.len() >= QUEUE || written > FETCH.1 {
                        break;
                    }
                    match todo.try_recv() {
                        Ok(more) => next = more,
                        Err(_) => break,
                    }
                }
                if let Err(e) = st.settle().await {
                    done.iter_mut().for_each(|d| *d = small(d.0, e.clone()));
                }
            }
        }
        for (_, told) in done {
            if answers.send(told).await.is_err() {
                return None;
            }
        }
        if stream.as_ref().is_some_and(Stream::moved) {
            // (Where the next socket goes is for whoever takes it to find out: here is no way to the other node.)
            return Some(close(1012, "the database moved to another node: connect again"));
        }
        if closed {
            return None;
        }
    }
}

async fn one(st: &mut Stream, cursors: &mut Cursors, task: Task, held: Hold, cfg: &Config) -> Result<Reply, Failure> {
    match task {
        Task::Request(Request::Close) => Ok(Reply::Stream(Response::Close)),
        Task::Request(r) => {
            // (A client mustn't, and what a cursor still has to say would be mixed up with this.)
            if !cursors.is_empty() {
                return Err(Failure::new("CURSOR_OPEN", "the stream has an open cursor: close it first"));
            }
            serve(st, r, cfg).await.map(Reply::Stream)
        }
        Task::OpenCursor { id, run } => {
            if !cursors.is_empty() {
                return Err(Failure::new("CURSOR_OPEN", "the stream has an open cursor: close it first"));
            }
            cursors.insert(id, (*run, held));
            Ok(Reply::OpenCursor)
        }
        Task::CloseCursor { id } => {
            if let Some((run, _)) = cursors.remove(&id) {
                run.close(st).await;
            }
            Ok(Reply::CloseCursor)
        }
        Task::FetchCursor { id, max } => {
            let (run, _) = cursors.get_mut(&id).ok_or_else(|| Failure::new("CURSOR_NOT_FOUND", "the cursor didn't open, or was closed because nobody read it"))?;
            st.go_on(CURSOR, cfg);
            let (mut entries, mut bytes, mut done) = (vec![], 0, false);
            while entries.len() < max.clamp(1, FETCH.0) && bytes < FETCH.1 {
                match run.next(st, cfg).await {
                    Some(e) => {
                        if let Entry::Row(row, _) = &e {
                            bytes += row.iter().map(|v| v.size()).sum::<usize>();
                        }
                        entries.push(e);
                    }
                    None => {
                        done = true;
                        break;
                    }
                }
            }
            Ok(Reply::FetchCursor { entries, done })
        }
    }
}
