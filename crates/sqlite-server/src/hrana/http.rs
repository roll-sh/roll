//! Hrana over HTTP: a stream goes on from one request to the next by its baton, a random name that is good for one request.

use super::{BatchIn, CURSOR, Encoding, Request, json, protobuf, serve};
use crate::out::{self, Out, PIECE};
use crate::stream::{Entry, Failure, Run, Stream};
use crate::{Refused, S, Server};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;
use tokio::time::Instant;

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

async fn pipeline(s: &Arc<Server>, headers: HeaderMap, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, _place) = s.admit(&headers).await?;
    let who = caller.who();
    let body = s.body(&who, body).await?;
    let ((baton, requests), _read) = s.read(body, |b| match encoding {
        Encoding::Json => json::pipeline(b),
        Encoding::Protobuf => protobuf::pipeline(b),
    })?;
    let mut stream = s.stream(baton, caller)?;
    stream.begin(s.cfg.answer_bytes, &s.cfg);
    // Each result is written as soon as it's there, so that an answer is only held once.
    let (mut out, mut held) = (vec![], s.memory.take(&who, 0)?);
    if encoding == Encoding::Json {
        json::begin_results(&mut out);
    }
    let mut closed = false;
    for (i, r) in requests.into_iter().enumerate() {
        let result = if closed {
            Err(Failure::new("STREAM_CLOSED", "the stream was closed by an earlier request"))
        } else if out.len() >= s.cfg.answer_bytes {
            Err(Failure::new("SQLITE_TOOBIG", "the answer is full: this wasn't run"))
        } else {
            closed = matches!(r, Request::Close);
            stream.begin_next(s.cfg.answer_bytes - out.len());
            serve(&mut stream, r, &s.cfg).await
        };
        let before = out.len();
        let put = |out: &mut Vec<u8>, result| match encoding {
            Encoding::Json => json::put_result(out, i == 0, result),
            Encoding::Protobuf => protobuf::put_result(out, result),
        };
        put(&mut out, &result);
        // (A buffer that grows is up to twice as large as what is in it.)
        if held.grow(2 * (out.len() - before)).is_err() {
            out.truncate(before);
            put(&mut out, &Err(super::untold()));
        }
    }
    // Nothing is answered that could still be lost.
    stream.settle().await.map_err(|e| Refused::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", e.message))?;
    let baton = if closed { None } else { s.park(stream) };
    match encoding {
        Encoding::Json => json::end_results(&mut out, baton.as_deref()),
        Encoding::Protobuf => protobuf::end_results(&mut out, baton.as_deref()),
    }
    Ok(out::whole(content(encoding), out, Some(held), s.cfg.read_time))
}

async fn cursor(s: &Arc<Server>, headers: HeaderMap, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, place) = s.admit(&headers).await?;
    let body = s.body(&caller.who(), body).await?;
    let ((baton, batch), read) = s.read(body, |b| match encoding {
        Encoding::Json => json::cursor(b),
        Encoding::Protobuf => protobuf::cursor(b),
    })?;
    let mut stream = s.stream(baton, caller)?;
    let run = Run::new(BatchIn::resolve(batch, &stream.stored).map_err(|e| Refused::invalid(e.message))?);
    // Its name comes first, before what it says.
    let baton = new_baton();
    let head = match encoding {
        Encoding::Json => json::cursor_head(Some(&baton)),
        Encoding::Protobuf => protobuf::cursor_head(Some(&baton)),
    };
    let (out, body) = Out::new(Instant::now() + s.cfg.request_time, s.cfg.read_time);
    let s = s.clone();
    tokio::spawn(async move {
        let _held = (place, read);
        stream.begin(CURSOR, &s.cfg);
        if pour(&s, &mut stream, run, head, encoding, &out).await {
            // (Before the body ends: the client goes on from there.)
            s.park_as(stream, baton);
        }
    });
    Ok((content(encoding), body).into_response())
}

/// Write a batch's entries to a client as they come. False: it's gone.
async fn pour(s: &Server, stream: &mut Stream, mut run: Run, mut piece: Vec<u8>, encoding: Encoding, out: &Out) -> bool {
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
                out.send(piece).await;
                return false;
            }
            if !out.send(std::mem::take(&mut piece)).await {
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
        let Some(baton) = baton else {
            // (Its place is taken now: one that has begun a transaction can always be kept.)
            let place = self.streams.take(&caller.who(), 1)?;
            return Ok(Stream::new(caller, self.memory.clone(), Some(place)));
        };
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
        stream.last_used = Instant::now();
        let until = stream.expires(&self.cfg);
        let mut waiting = self.waiting.lock();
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
