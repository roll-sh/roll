//! What a query over HTTP holds of the node's memory, counted for its database like what clients' connections hold: its body as it
//! comes, what is read of it, its rows, and its answer until the client has it.

use crate::sql::{Answer, Column, Params, Query, Value};
use axum::body::{Body, Bytes};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use budget::{Full, Hold};
use futures::StreamExt;
use mysql_engine::Param;
use mysql_types::Type;
use std::io;
use std::time::Duration;
use tenant_control::{Error, Result};
use tokio::time::{Instant, timeout_at};

/// How long a body may take to arrive, and each piece of an answer to be read.
const PAUSE: Duration = Duration::from_secs(30);
/// An answer goes out in pieces of this size.
const PIECE: usize = 64 << 10;
/// What the allocator adds to something of its own.
const EACH: usize = 16;

pub struct Room {
    hold: Hold,
    used: usize,
}

fn busy(full: Full) -> Error {
    Error::Busy(format!("{full}; try again, or send less at once"))
}

impl Room {
    /// `hold`: nothing yet.
    pub fn new(hold: Hold) -> Self {
        Self { hold, used: 0 }
    }

    pub fn take(&mut self, n: usize) -> Result<(), Full> {
        let lacks = (self.used + n).saturating_sub(self.hold.size());
        // (A little more each time, so that the budget isn't asked for each row.)
        if lacks > 0 && self.hold.grow(lacks.max(self.used / 8).max(PIECE / 4)).is_err() {
            self.hold.grow(lacks)?;
        }
        self.used += n;
        Ok(())
    }

    /// The same for what can't be refused any more: whoever asks next is.
    fn must_take(&mut self, n: usize) {
        self.used += n;
        self.hold.must_grow(self.used.saturating_sub(self.hold.size()));
    }

    /// All that is left are `n`.
    fn only(&mut self, n: usize) {
        self.used = n;
        self.hold.shrink_to(n);
    }

    /// A body of at most `most` bytes, and what it asks for.
    pub async fn query(&mut self, mut body: Body, most: usize) -> Result<Query> {
        use axum::body::HttpBody as _;
        let too_large = || Error::TooLarge("the request's body is too large".into());
        let until = Instant::now() + PAUSE;
        let says = body.size_hint().exact().map(|n| usize::try_from(n).unwrap_or(usize::MAX));
        if says.is_some_and(|n| n > most) {
            return Err(too_large());
        }
        let mut all = Vec::new();
        loop {
            let frame = std::future::poll_fn(|cx| std::pin::Pin::new(&mut body).poll_frame(cx));
            let Some(frame) = timeout_at(until, frame).await.map_err(|_| Error::Late("the request's body took too long to arrive".into()))? else { break };
            let Ok(data) = frame.map_err(|e| Error::Invalid(format!("reading the request's body: {e}")))?.into_data() else { continue };
            let length = all.len() + data.len();
            if length > most {
                return Err(too_large());
            }
            if length > all.capacity() {
                // (It grows by half each time, up to what was announced: never by that alone.)
                let size = length.max((all.capacity() / 2 * 3).min(says.unwrap_or(most)));
                self.take(size - all.capacity()).map_err(busy)?;
                all.reserve_exact(size - all.len());
            }
            all.extend_from_slice(&data);
        }
        drop(body);
        let body = Bytes::from(all);
        self.take(Query::reading_takes(&body).saturating_sub(self.used)).map_err(busy)?;
        let q = Query::read(&body)?;
        // What stays: the statements, and the body for their values, which are there for one statement at a time.
        let values = q.statements.iter().map(|s| if let Params::Sent(v) = &s.params { values(v.count, v.texts) } else { 0 }).max().unwrap_or(0);
        let texts: usize = q.statements.iter().map(|s| s.sql.capacity() + size_of_val(s)).sum();
        let stays = texts + values + if values > 0 { body.len() } else { 0 };
        self.take(stays.saturating_sub(self.used)).map_err(busy)?;
        self.only(stays);
        Ok(q)
    }

    /// (An ENUM's type names all of its members.)
    pub fn column(&mut self, c: &Column) -> Result<(), Full> {
        self.take(2 * size_of::<Column>() + size_of::<Type>() + c.name.capacity() + c.kind.capacity() + 2 * EACH)
    }

    pub fn row(&mut self, row: &[Value]) -> Result<(), Full> {
        // (The list of them is copied to one of twice its length when it's full.)
        self.take(2 * size_of::<Vec<Value>>() + EACH + row.iter().map(value).sum::<usize>())
    }

    /// The answer as it goes to the client (about as long as an answer may be, so what is taken here is bounded), who has it for as long as this is counted, or doesn't read it in time.
    pub fn answer(mut self, answer: Answer) -> Response {
        let mut json = Json { text: Vec::new(), room: &mut self };
        serde_json::to_writer(&mut json, &answer).expect("into memory");
        let mut text = json.text;
        drop(answer);
        text.shrink_to_fit();
        self.only(text.capacity());
        let kind = (header::CONTENT_TYPE, "application/json");
        if text.len() <= PIECE {
            return ([kind], text).into_response();
        }
        let length = (header::CONTENT_LENGTH, text.len().to_string());
        ([kind], [length], self.sent(text)).into_response()
    }

    fn sent(self, text: Vec<u8>) -> Body {
        let (to, from) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(1);
        // (At least 256 kB a second go on from there.)
        let until = Instant::now() + PAUSE + Duration::from_millis((text.len() >> 8) as u64);
        // Not with the body: once a client stops reading, nobody asks the body for anything.
        tokio::spawn(async move {
            let _counted = self;
            for piece in text.chunks(PIECE) {
                let until = until.min(Instant::now() + PAUSE);
                // (Dropped before the last of them, `to` breaks the answer off: it's shorter than its length says.)
                if !matches!(timeout_at(until, to.send(Ok(Bytes::copy_from_slice(piece)))).await, Ok(Ok(()))) {
                    return;
                }
            }
        });
        Body::from_stream(futures::stream::unfold(from, async |mut from| Some((from.recv().await?, from))).fuse())
    }
}

/// What so many values of a statement take, with texts of `texts` bytes together.
fn values(count: usize, texts: usize) -> usize {
    count * (size_of::<Param>() + 4 * EACH) + texts
}

/// What a value of an answer takes.
fn value(v: &Value) -> usize {
    size_of::<Value>()
        + match v {
            Value::Text(t) => t.capacity() + EACH,
            Value::Blob(b) => b.capacity() + EACH,
            _ => 0,
        }
}

/// JSON, counted as it grows.
struct Json<'a> {
    text: Vec<u8>,
    room: &'a mut Room,
}

impl io::Write for Json<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let (length, has) = (self.text.len() + bytes.len(), self.text.capacity());
        if length > has {
            let size = length.max(2 * has).max(256);
            // (What it answers is stored by now.)
            self.room.must_take(size - has);
            self.text.reserve_exact(size - self.text.len());
        }
        self.text.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
