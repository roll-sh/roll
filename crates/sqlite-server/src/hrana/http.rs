//! Hrana over HTTP: a stream goes on from one request to the next by its baton, a random name that is good for one request.
//!
//! A stream that isn't there any more is an error if a new one would be any different: it had a transaction open, temporary tables,
//! settings (PRAGMA) or stored SQL ([`Stream::renews`]). Of one that had nothing of this its client gets another, as on a WebSocket:
//! some clients go on with the same baton for ever, and an agent that reads, thinks for a while and writes would only hear errors.
//!
//! No node remembers streams that are gone, so the baton says it itself ([`name`]), as the stream was when its last answer was
//! given. Every other one that isn't known is an error: after a pause, a restart, or on another node. (A client that makes one up
//! gets what it would without any.)

use super::{BatchIn, CURSOR, Encoding, Request, json, protobuf, serve};
use crate::out::{self, Out, PIECE};
use crate::stream::{Entry, Failure, Run, Stream, both};
use crate::{Door, Refused, S, Server};
use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use sqlite_worker::{Counts, Hold};
use std::sync::Arc;
use tokio::time::Instant;

pub async fn pipeline_json(State(s): S, door: Door, body: Body) -> Response {
    pipeline(&s, door, body, Encoding::Json).await.unwrap_or_else(|e| refuse(e, Encoding::Json))
}

pub async fn pipeline_protobuf(State(s): S, door: Door, body: Body) -> Response {
    pipeline(&s, door, body, Encoding::Protobuf).await.unwrap_or_else(|e| refuse(e, Encoding::Protobuf))
}

pub async fn cursor_json(State(s): S, door: Door, body: Body) -> Response {
    cursor(&s, door, body, Encoding::Json).await.unwrap_or_else(|e| refuse(e, Encoding::Json))
}

pub async fn cursor_protobuf(State(s): S, door: Door, body: Body) -> Response {
    cursor(&s, door, body, Encoding::Protobuf).await.unwrap_or_else(|e| refuse(e, Encoding::Protobuf))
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

async fn pipeline(s: &Arc<Server>, door: Door, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, place) = s.admit(&door).await?;
    let who = caller.who();
    let body = s.body(&door, &who, body).await?;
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
        let room = stream.room();
        let mut result = if closed {
            Err(Failure::new("STREAM_CLOSED", "the stream was closed by an earlier request"))
        } else if room == 0 && !matches!(r, Request::Close) {
            Err(Failure::new("SQLITE_TOOBIG", "the answer is full: this wasn't run"))
        } else {
            closed = matches!(r, Request::Close);
            serve(&mut stream, r, &s.cfg).await
        };
        let before = out.len();
        let put = |out: &mut Vec<u8>, result: &Result<super::Response, Failure>| match encoding {
            Encoding::Json => json::put_result(out, i == 0, result),
            Encoding::Protobuf => protobuf::put_result(out, result),
        };
        put(&mut out, &result);
        // What counted it goes on counting what it says, which is never more. Errors and the like are little, but a client can
        // ask for many.
        let its = result.as_mut().ok().and_then(super::Response::held);
        if result.is_err() {
            stream.restore(room);
        }
        drop(result);
        let (length, counted) = (out.len() - before, its.as_ref().map_or(0, Hold::size));
        if let Some(mut its) = its {
            its.shrink_to(length);
            held.join(its);
        }
        let more = length.saturating_sub(counted);
        stream.wrote(more);
        if held.grow(more).is_err() {
            out.truncate(before);
            put(&mut out, &Err(super::untold()));
        }
    }
    // Nothing is answered that could still be lost.
    stream.settle().await.map_err(|e| Refused::new(StatusCode::INTERNAL_SERVER_ERROR, e.code, e.message))?;
    let baton = if closed { None } else { s.park(stream) };
    match encoding {
        Encoding::Json => json::end_results(&mut out, baton.as_deref()),
        Encoding::Protobuf => protobuf::end_results(&mut out, baton.as_deref()),
    }
    Ok(out::whole(content(encoding), out, (held, place), s.cfg.read_time))
}

async fn cursor(s: &Arc<Server>, door: Door, body: Body, encoding: Encoding) -> Result<Response, Refused> {
    let (caller, place) = s.admit(&door).await?;
    let body = s.body(&door, &caller.who(), body).await?;
    let ((baton, batch), read) = s.read(body, |b| match encoding {
        Encoding::Json => json::cursor(b),
        Encoding::Protobuf => protobuf::cursor(b),
    })?;
    let mut stream = s.stream(baton, caller)?;
    let run = Run::new(BatchIn::resolve(batch, &stream.stored).map_err(|e| Refused::invalid(e.message))?);
    let (out, body) = Out::new(Instant::now() + s.cfg.request_time, s.cfg.read_time);
    let s = s.clone();
    tokio::spawn(async move {
        let _held = (place, read);
        stream.begin(CURSOR, &s.cfg);
        if let Some(baton) = pour(&s, &mut stream, run, encoding, &out).await {
            // (Before the body ends: the client goes on from there.)
            if let Some(baton) = baton {
                s.park_as(stream, baton);
            }
            out.finish().await;
        }
    });
    Ok((content(encoding), body).into_response())
}

/// Write a batch's entries to a client as they come, and the baton by which the stream can go on, if it can. `None`: the client is
/// gone, or too slow.
async fn pour(s: &Server, stream: &mut Stream, mut run: Run, encoding: Encoding, out: &Out) -> Option<Option<String>> {
    let (mut held, mut piece, mut baton): (Option<Hold>, _, _) = (None, vec![], None);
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
            held = both(held, e.held());
        }
        if over || piece.len() >= PIECE {
            // The stream's name comes first, before what it says.
            let mut head = vec![];
            if baton.is_none() {
                // (Before the batch is over its stream may still change, unless it only reads.)
                let name = name(stream, over || run.only_reads());
                head = match encoding {
                    Encoding::Json => json::cursor_head(Some(&name)),
                    Encoding::Protobuf => protobuf::cursor_head(Some(&name)),
                };
                baton = Some(name);
            }
            if let Err(e) = stream.settle().await {
                // What wasn't sent yet may be lost: it's left out.
                write(&mut head, &Entry::Error(e));
                return out.send(head).await.then_some(None);
            }
            piece.splice(..0, head);
            let _held = held.take();
            if !out.send(std::mem::take(&mut piece)).await {
                return None;
            }
        }
        if over {
            return Some(baton);
        }
    }
}

/// A new baton: random, and if the stream is as it says (`known`) and another would do as well, what that one goes on from.
fn name(stream: &Stream, known: bool) -> String {
    let random: String = roll_crypto::random_array::<32>().iter().map(|b| format!("{b:02x}")).collect();
    if !known || !stream.renews() {
        return random;
    }
    let c = stream.counts();
    format!("{random}.{}.{}.{}", c.last_insert_rowid, c.changes, c.total_changes)
}

/// What a stream goes on from whose own is gone; `None`: it can't, or no stream of ours came to that.
fn renewed(baton: &str) -> Option<Counts> {
    let mut parts = baton.split('.').skip(1).map(|n| n.parse().ok());
    let counts = Counts { last_insert_rowid: parts.next()??, changes: parts.next()??, total_changes: parts.next()?? };
    let real = 0 <= counts.changes && counts.changes <= counts.total_changes && counts.total_changes < 1 << 53;
    (parts.next().is_none() && real).then_some(counts)
}

impl Server {
    /// A new stream, or the one that waits under `baton`, which is its caller's alone.
    fn stream(&self, baton: Option<String>, caller: crate::Caller) -> Result<Stream, Refused> {
        let new = |caller: crate::Caller, counts| {
            // (Its place is taken now: one that has begun a transaction can always be kept.)
            let place = self.streams.take(&caller.who(), 1)?;
            Ok(Stream::new(caller, self.memory.clone(), Some(place)).go_on_from(counts))
        };
        let Some(baton) = baton else { return new(caller, Counts::default()) };
        let mut waiting = self.waiting.lock();
        let theirs = waiting.get(&baton).is_some_and(|w| w.0.caller.database.id() == caller.database.id() && w.0.caller.read_only == caller.read_only);
        if !theirs {
            drop(waiting);
            if let Some(counts) = renewed(&baton) {
                return new(caller, counts);
            }
            return Err(Refused::new(StatusCode::BAD_REQUEST, "STREAM_EXPIRED", "the stream isn't there any more: it was closed, not used for too long, or an answer of it wasn't read to its end"));
        }
        let (mut stream, timer) = waiting.remove(&baton).expect("just seen");
        drop(waiting);
        timer.abort();
        stream.caller = caller;
        Ok(stream)
    }

    /// Keep a stream for its client's next request; its baton. `None`: the stream is over.
    fn park(self: &Arc<Self>, stream: Stream) -> Option<String> {
        let baton = name(&stream, true);
        self.park_as(stream, baton.clone()).then_some(baton)
    }

    fn park_as(self: &Arc<Self>, mut stream: Stream, baton: String) -> bool {
        let empty = !stream.awake() && stream.stored.is_empty() && stream.counts() == Counts::default();
        if stream.dead() || empty {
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
