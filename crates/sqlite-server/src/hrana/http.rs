//! Hrana over HTTP: a stream goes on from one request to the next by its baton, a random name that is good for one request.

use super::{BatchIn, Encoding, Request, json, protobuf, serve};
use crate::stream::{Entry, Failure, Run, Stream};
use crate::{Refused, S, Server};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use std::time::Duration;

/// Streams that wait for their client's next request, of all databases together.
const WAITING: usize = 8192;
/// A cursor's body goes out in pieces of about this size.
const PIECE: usize = 32 << 10;
/// How long a client may take to read a piece.
const READ: Duration = Duration::from_secs(30);

pub async fn pipeline_json(State(s): S, headers: HeaderMap, body: Body) -> Response {
    pipeline(&s, headers, body, Encoding::Json).await.unwrap_or_else(|e| refuse(e, Encoding::Json))
}

pub async fn pipeline_protobuf(State(s): S, headers: HeaderMap, body: Body) -> Response {
    pipeline(&s, headers, body, Encoding::Protobuf).await.unwrap_or_else(|e| refuse(e, Encoding::Protobuf))
}

pub async fn cursor_json(State(s): S, headers: HeaderMap, body: Body) -> Response {
    cursor(&s, headers, body, Encoding::Json).await.unwrap_or_else(|e| refuse(e, Encoding::Json))
}

pub async fn cursor_protobuf(State(s): S, headers: HeaderMap, body: Body) -> Response {
    cursor(&s, headers, body, Encoding::Protobuf).await.unwrap_or_else(|e| refuse(e, Encoding::Protobuf))
}

fn refuse(e: Refused, encoding: Encoding) -> Response {
    match encoding {
        Encoding::Json => e.into_response(),
        Encoding::Protobuf => (e.status, content(encoding), protobuf::error(&e.into())).into_response(),
    }
}

fn content(encoding: Encoding) -> [(header::HeaderName, &'static str); 2] {
    let kind = match encoding {
        Encoding::Json => "application/json",
        Encoding::Protobuf => "application/x-protobuf",
    };
    [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-store")]
}

fn bad(e: String) -> Refused {
    Refused::invalid(format!("the request can't be read: {e}"))
}

async fn pipeline(s: &Arc<Server>, headers: HeaderMap, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, _place) = s.admit(&headers).await?;
    let body = s.body(body).await?;
    let (baton, requests) = match encoding {
        Encoding::Json => json::pipeline(&body),
        Encoding::Protobuf => protobuf::pipeline(&body),
    }
    .map_err(bad)?;
    drop(body);
    let mut stream = s.stream(baton, caller)?;
    stream.begin(&s.cfg);
    let mut results = Vec::with_capacity(requests.len());
    let mut closed = false;
    for r in requests {
        if closed {
            results.push(Err(Failure::new("STREAM_CLOSED", "the stream was closed by an earlier request")));
            continue;
        }
        closed = matches!(r, Request::Close);
        results.push(serve(&mut stream, r, &s.cfg).await);
    }
    // Nothing is answered that could still be lost.
    stream.settle().await.map_err(|e| Refused::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.message))?;
    let baton = if closed { None } else { s.park(stream) };
    let body = match encoding {
        Encoding::Json => json::pipeline_answer(baton.as_deref(), &results),
        Encoding::Protobuf => protobuf::pipeline_answer(baton.as_deref(), &results),
    };
    Ok((content(encoding), body).into_response())
}

async fn cursor(s: &Arc<Server>, headers: HeaderMap, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, place) = s.admit(&headers).await?;
    let body = s.body(body).await?;
    let (baton, batch) = match encoding {
        Encoding::Json => json::cursor(&body),
        Encoding::Protobuf => protobuf::cursor(&body),
    }
    .map_err(bad)?;
    let mut stream = s.stream(baton, caller)?;
    let run = Run::new(BatchIn::resolve(batch, &stream.stored).map_err(|e| Refused::invalid(e.message))?);
    // Its name comes first, before what it says.
    let baton = new_baton();
    let head = match encoding {
        Encoding::Json => json::cursor_head(Some(&baton)),
        Encoding::Protobuf => protobuf::cursor_head(Some(&baton)),
    };
    let (send, receive) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    let s = s.clone();
    tokio::spawn(async move {
        let _place = place;
        stream.begin_cursor();
        if pour(&s, &mut stream, run, head, encoding, &send).await {
            // (Before the body ends: the client goes on from there.)
            s.park_as(stream, baton);
        }
    });
    let body = futures::stream::unfold(receive, async |mut r| r.recv().await.map(|piece| (piece, r)));
    Ok((content(encoding), Body::from_stream(body)).into_response())
}

/// Write a batch's entries to a client as they come. False: it's gone.
async fn pour(s: &Server, stream: &mut Stream, mut run: Run, mut piece: Vec<u8>, encoding: Encoding, to: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>) -> bool {
    loop {
        let entry = run.next(stream, &s.cfg).await;
        let over = entry.is_none();
        let write = |piece: &mut Vec<u8>, e: &Entry| match encoding {
            Encoding::Json => {
                json::entry(piece, e);
                piece.push(b'\n');
            }
            Encoding::Protobuf => protobuf::entry(piece, e),
        };
        if let Some(e) = entry {
            write(&mut piece, &e);
        }
        if over || piece.len() >= PIECE {
            if let Err(e) = stream.settle().await {
                // What wasn't sent yet may be lost: it's left out.
                piece.clear();
                write(&mut piece, &Entry::Error(e));
                let _ = tokio::time::timeout(READ, to.send(Ok(piece.into()))).await;
                return false;
            }
            if !matches!(tokio::time::timeout(READ, to.send(Ok(std::mem::take(&mut piece).into()))).await, Ok(Ok(()))) {
                return false;
            }
        }
        if over {
            return true;
        }
    }
}

fn new_baton() -> String {
    roll_crypto::random_array::<32>().iter().map(|b| format!("{b:02x}")).collect()
}

impl Server {
    /// A new stream, or the one that waits under `baton`, which is its caller's alone.
    fn stream(&self, baton: Option<String>, caller: crate::Caller) -> Result<Stream, Refused> {
        let Some(baton) = baton else { return Ok(Stream::new(caller)) };
        let mut waiting = self.waiting.lock();
        let theirs = waiting.get(&baton).is_some_and(|w| w.0.caller.database.id() == caller.database.id() && w.0.caller.read_only == caller.read_only);
        if !theirs {
            return Err(Refused::new(StatusCode::BAD_REQUEST, "STREAM_EXPIRED", "the stream isn't there any more: it was closed, or not used for too long"));
        }
        let (mut stream, timer) = waiting.remove(&baton).expect("just seen");
        drop(waiting);
        timer.abort();
        stream.caller = caller;
        Ok(stream)
    }

    /// Keep a stream for its client's next request; its baton. `None`: the stream is over.
    fn park(self: &Arc<Self>, stream: Stream) -> Option<String> {
        let baton = new_baton();
        self.park_as(stream, baton.clone()).then_some(baton)
    }

    fn park_as(self: &Arc<Self>, mut stream: Stream, baton: String) -> bool {
        if stream.dead() || (!stream.awake() && stream.stored.is_empty()) {
            return false;
        }
        stream.last_used = tokio::time::Instant::now();
        let until = stream.expires(&self.cfg);
        let mut waiting = self.waiting.lock();
        if waiting.len() >= WAITING {
            return false;
        }
        let (server, name) = (Arc::downgrade(self), baton.clone());
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(until).await;
            if let Some(s) = server.upgrade() {
                let gone = s.waiting.lock().remove(&name);
                drop(gone);
            }
        });
        waiting.insert(baton, (stream, timer.abort_handle()));
        true
    }
}
