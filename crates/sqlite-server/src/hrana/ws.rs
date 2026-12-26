//! Hrana over a WebSocket: many streams on one connection, each with a task of its own. A socket that says nothing keeps
//! nothing but itself: its streams give their connections back after a while (`Config::stream_idle`), and the database sleeps.

use super::{BatchIn, Encoding, Request, Response, json, protobuf, serve, store};
use crate::stream::{Entry, Failure, Run, Stream};
use crate::{Caller, Config, Kind, Refused, S, Server};
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message as Frame, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as HttpResponse};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// Streams of one socket.
const STREAMS: usize = 128;
/// Requests of a stream that wait for the ones before them; then the socket isn't read any further.
const QUEUE: usize = 64;
/// The most entries, and about the most bytes, that one fetch from a cursor answers.
const FETCH: (usize, usize) = (4096, 1 << 20);
/// How long a client may take to say hello, and to read what it's told.
const PATIENCE: Duration = Duration::from_secs(30);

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
    StoreSql { sql_id: i32, sql: String },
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

/// A stream's request, its SQL filled in.
enum Task {
    Request(Request),
    OpenCursor { id: i32, run: Box<Run> },
    CloseCursor { id: i32 },
    FetchCursor { id: i32, max: usize },
}

/// Whose socket it is.
struct Who {
    host: Option<String>,
    token: Mutex<Option<String>>,
}

pub async fn upgrade(State(s): S, headers: HeaderMap, ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>) -> HttpResponse {
    let Ok(ws) = ws else {
        return "roll sqlite: connect with a libSQL client, or POST {\"sql\": \"SELECT 1\"} to /query, with Authorization: Bearer <token>\n".into_response();
    };
    let Ok(place) = s.sockets.clone().try_acquire_owned() else {
        return Refused::new(StatusCode::SERVICE_UNAVAILABLE, "busy", "too many connections").into_response();
    };
    // (Small buffers: most sockets wait most of the time.)
    let ws = ws.protocols(["hrana3-protobuf", "hrana3", "hrana2", "hrana1"]).max_message_size(s.cfg.body_bytes).max_frame_size(s.cfg.body_bytes).read_buffer_size(4 << 10).write_buffer_size(0);
    let encoding = if ws.selected_protocol().is_some_and(|p| p == "hrana3-protobuf") { Encoding::Protobuf } else { Encoding::Json };
    let who = Arc::new(Who { host: crate::host(&headers).map(String::from), token: Mutex::new(crate::bearer(&headers).map(String::from)) });
    ws.on_upgrade(async move |socket| {
        let _place = place;
        let (to, from) = socket.split();
        let (answers, told) = mpsc::channel(QUEUE);
        let writing = tokio::spawn(write(to, told));
        let end = listen(&s, from, &who, encoding, &answers).await;
        let _ = answers.send(end).await;
        drop(answers);
        let _ = writing.await;
    })
}

/// Send what the streams answer, until the last of them is gone or the client is.
async fn write(mut to: SplitSink<WebSocket, Frame>, mut told: mpsc::Receiver<Frame>) {
    while let Some(f) = told.recv().await {
        if !matches!(tokio::time::timeout(PATIENCE, to.send(f)).await, Ok(Ok(()))) {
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
    Frame::Close(Some(CloseFrame { code, reason: why.into() }))
}

fn frame(a: &Answer, encoding: Encoding) -> Frame {
    match encoding {
        Encoding::Json => Frame::Text(String::from_utf8(json::server(a)).expect("JSON is UTF-8").into()),
        Encoding::Protobuf => Frame::Binary(protobuf::server(a).into()),
    }
}

async fn find(s: &Server, who: &Who) -> Result<Caller, Refused> {
    let token = who.token.lock().clone();
    s.databases.find(who.host.as_deref(), token.as_deref()).await
}

/// Read the socket and hand its requests to their streams; how to end it.
async fn listen(s: &Arc<Server>, mut from: SplitStream<WebSocket>, who: &Arc<Who>, encoding: Encoding, answers: &mpsc::Sender<Frame>) -> Frame {
    let mut streams: HashMap<i32, mpsc::Sender<(i32, Task)>> = HashMap::new();
    let mut cursors: HashMap<i32, i32> = HashMap::new();
    let mut stored: HashMap<i32, String> = HashMap::new();
    let (mut greeted, mut _share) = (false, None);
    loop {
        let next = if greeted { from.next().await } else { tokio::time::timeout(PATIENCE, from.next()).await.unwrap_or(None) };
        let message = match next {
            Some(Ok(Frame::Text(t))) if encoding == Encoding::Json => json::message(t.as_bytes()),
            Some(Ok(Frame::Binary(b))) if encoding == Encoding::Protobuf => protobuf::message(&b),
            Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => continue,
            Some(Ok(Frame::Text(_) | Frame::Binary(_))) => return close(1003, "that kind of message isn't the chosen encoding's"),
            Some(Ok(Frame::Close(_))) | Some(Err(_)) | None => return close(1000, ""),
        };
        let (request_id, job) = match message {
            Err(e) => return close(1002, format!("the message can't be read: {e}")),
            Ok(Message::Hello { token }) => {
                if token.is_some() {
                    *who.token.lock() = token;
                }
                let found = find(s, who).await;
                // (The old share goes first: a client that greets again has one socket, not two.)
                _share = None;
                let found = found.and_then(|caller| {
                    _share = Some(s.share(Kind::Socket, &caller)?);
                    Ok(())
                });
                greeted = found.is_ok();
                let told = found.map(|_| ()).map_err(Failure::from);
                if answers.send(frame(&Answer::Hello(told), encoding)).await.is_err() || !greeted {
                    return close(1008, "not authorized");
                }
                continue;
            }
            Ok(Message::Request { .. }) if !greeted => return close(1002, "the first message must be hello"),
            Ok(Message::Request { request_id, job }) => (request_id, job),
        };
        let resolved = |r: Result<Request, Failure>| r.map(Task::Request);
        // A request goes to its stream; what needs none is answered here.
        let (stream_id, task) = match job {
            Job::OpenStream { stream_id } => {
                if streams.contains_key(&stream_id) {
                    return close(1002, format!("the stream {stream_id} is open already"));
                }
                let answer = if streams.len() >= STREAMS {
                    Err(Failure::new("TOO_MANY_STREAMS", format!("a connection has at most {STREAMS} streams")))
                } else {
                    let (tasks, todo) = mpsc::channel(QUEUE);
                    tokio::spawn(run(s.clone(), who.clone(), todo, answers.clone(), encoding));
                    streams.insert(stream_id, tasks);
                    Ok(Reply::OpenStream)
                };
                if answers.send(frame(&Answer::Response(request_id, answer), encoding)).await.is_err() {
                    return close(1000, "");
                }
                continue;
            }
            Job::StoreSql { sql_id, sql } => {
                let answer = store(&mut stored, sql_id, sql).map(|()| Reply::Stream(Response::StoreSql));
                if answers.send(frame(&Answer::Response(request_id, answer), encoding)).await.is_err() {
                    return close(1000, "");
                }
                continue;
            }
            Job::CloseSql { sql_id } => {
                stored.remove(&sql_id);
                if answers.send(frame(&Answer::Response(request_id, Ok(Reply::Stream(Response::CloseSql))), encoding)).await.is_err() {
                    return close(1000, "");
                }
                continue;
            }
            Job::CloseStream { stream_id } => (stream_id, Ok(Task::Request(Request::Close))),
            Job::Stream { stream_id, request } => (stream_id, resolved(with_sql(request, &stored))),
            Job::OpenCursor { stream_id, cursor_id, batch } => {
                if cursors.contains_key(&cursor_id) {
                    return close(1002, format!("the cursor {cursor_id} is open already"));
                }
                if cursors.len() < STREAMS {
                    cursors.insert(cursor_id, stream_id);
                }
                (stream_id, batch.resolve(&stored).map(|b| Task::OpenCursor { id: cursor_id, run: Box::new(Run::new(b)) }))
            }
            Job::FetchCursor { cursor_id, max_count } => match cursors.get(&cursor_id) {
                Some(stream) => (*stream, Ok(Task::FetchCursor { id: cursor_id, max: max_count as usize })),
                None => return close(1002, format!("there is no cursor {cursor_id}")),
            },
            Job::CloseCursor { cursor_id } => match cursors.remove(&cursor_id) {
                Some(stream) => (stream, Ok(Task::CloseCursor { id: cursor_id })),
                None => return close(1002, format!("there is no cursor {cursor_id}")),
            },
        };
        let closes = matches!(task, Ok(Task::Request(Request::Close)));
        let failed = match (streams.get(&stream_id), task) {
            (_, Err(e)) => e,
            (Some(stream), Ok(task)) => match stream.send((request_id, task)).await {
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
                if answers.send(frame(&Answer::Response(request_id, Ok(Reply::Stream(Response::Close))), encoding)).await.is_err() {
                    return close(1000, "");
                }
                continue;
            }
            (None, Ok(_)) => Failure::new("STREAM_NOT_FOUND", format!("there is no stream {stream_id}")),
        };
        if answers.send(frame(&Answer::Response(request_id, Err(failed)), encoding)).await.is_err() {
            return close(1000, "");
        }
    }
}

/// A request with the SQL that the socket has stored in the place of its id.
fn with_sql(r: Request, stored: &HashMap<i32, String>) -> Result<Request, Failure> {
    let text = |sql, sql_id| super::text(sql, sql_id, stored).map(Some);
    let fill = |s: super::Stmt| Ok::<_, Failure>(super::Stmt { sql: text(s.sql, s.sql_id)?, sql_id: None, ..s });
    Ok(match r {
        Request::Execute(s) => Request::Execute(fill(s)?),
        Request::Batch(b) => Request::Batch(BatchIn { steps: b.steps.into_iter().map(|s| Ok(super::StepIn { condition: s.condition, stmt: fill(s.stmt)? })).collect::<Result<_, Failure>>()? }),
        Request::Sequence { sql, sql_id } => Request::Sequence { sql: text(sql, sql_id)?, sql_id: None },
        Request::Describe { sql, sql_id } => Request::Describe { sql: text(sql, sql_id)?, sql_id: None },
        other => other,
    })
}

/// One stream's life. Answers wait until what they tell is stored, all that came together at once.
async fn run(s: Arc<Server>, who: Arc<Who>, mut todo: mpsc::Receiver<(i32, Task)>, answers: mpsc::Sender<Frame>, encoding: Encoding) {
    let mut stream: Option<Stream> = None;
    let mut cursors: HashMap<i32, Run> = HashMap::new();
    loop {
        let expires = stream.as_ref().filter(|s| s.awake()).map(|st| st.expires(&s.cfg));
        let next = match expires {
            Some(at) => match tokio::time::timeout_at(at, todo.recv()).await {
                Ok(next) => next,
                Err(_) => {
                    if let Some(st) = &mut stream {
                        st.expire();
                    }
                    // One that lost nothing is as good as new, and needs no memory until then.
                    stream = stream.filter(|s| s.dead());
                    cursors.clear();
                    continue;
                }
            },
            None => todo.recv().await,
        };
        let Some(mut next) = next else { return };
        let Ok(_place) = s.requests.acquire().await else { return };
        let mut done: Vec<(i32, Result<Reply, Failure>)> = vec![];
        let mut closed = false;
        match find(&s, &who).await.and_then(|caller| Ok((s.share(Kind::Request, &caller)?, caller))) {
            Err(e) => {
                // (A transaction ends here: what the client sends next must not run outside of it.)
                if let Some(st) = &mut stream {
                    st.expire();
                }
                cursors.clear();
                done.push((next.0, Err(e.into())));
            }
            Ok((_share, caller)) => {
                let st = match &mut stream {
                    // (Another token may have come since, even one of another database.)
                    Some(st) if st.caller.database.id() == caller.database.id() => {
                        st.caller = caller;
                        st
                    }
                    Some(st) if st.dead() || !st.autocommit() => {
                        cursors.clear();
                        st.expire();
                        st
                    }
                    other => {
                        cursors.clear();
                        other.insert(Stream::new(caller))
                    }
                };
                st.begin(&s.cfg);
                loop {
                    let (id, task) = next;
                    closed = matches!(task, Task::Request(Request::Close));
                    let answer = tokio::select! {
                        // (The client is gone: so is what it asked for.)
                        _ = answers.closed() => return,
                        answer = one(st, &mut cursors, task, &s.cfg) => answer,
                    };
                    done.push((id, answer));
                    if closed || done.len() >= QUEUE {
                        break;
                    }
                    match todo.try_recv() {
                        Ok(more) => next = more,
                        Err(_) => break,
                    }
                }
                if let Err(e) = st.settle().await {
                    done.iter_mut().for_each(|(_, r)| *r = Err(e.clone()));
                }
            }
        }
        drop(_place);
        for (id, r) in done {
            if answers.send(frame(&Answer::Response(id, r), encoding)).await.is_err() {
                return;
            }
        }
        if closed {
            return;
        }
    }
}

async fn one(st: &mut Stream, cursors: &mut HashMap<i32, Run>, task: Task, cfg: &Config) -> Result<Reply, Failure> {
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
            cursors.insert(id, *run);
            Ok(Reply::OpenCursor)
        }
        Task::CloseCursor { id } => {
            if let Some(run) = cursors.remove(&id) {
                run.close(st).await;
            }
            Ok(Reply::CloseCursor)
        }
        Task::FetchCursor { id, max } => {
            let run = cursors.get_mut(&id).ok_or_else(|| Failure::new("CURSOR_NOT_FOUND", "the cursor didn't open, or was closed because nobody read it"))?;
            st.begin_cursor();
            let (mut entries, mut bytes, mut done) = (vec![], 0, false);
            while entries.len() < max.clamp(1, FETCH.0) && bytes < FETCH.1 {
                match run.next(st, cfg).await {
                    Some(e) => {
                        if let Entry::Row(row) = &e {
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
