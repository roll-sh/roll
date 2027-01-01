//! What rolld and a worker say to each other, over a socket for each of the worker's connections. It alternates strictly: rolld
//! sends one request, the worker answers with frames up to its `End`, and in between asks for pages or hands over a commit, each
//! of which rolld answers before the worker goes on.
//!
//! A frame is two lengths (`u32`, little-endian), a message (postcard) and raw bytes: pages, one after the other, or rows.
//!
//! Decoding takes many times a message's size (an empty text is a byte on the wire). So a worker's messages are small, and its
//! rows, which are not, are decoded here by hand, counting ([`Rows`]). They are bytes one after the other, cut into frames
//! anywhere, so that rolld never has a large row twice.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// SQLite's page size here, always.
pub const PAGE: usize = 4096;
/// The largest message to a worker: a statement and its values.
const MAX_REQUEST: usize = 48 << 20;
/// The largest message of a worker, without its pages or rows.
const MAX_REPLY: usize = 128 << 10;
/// The longest names of an answer's columns together, and the longest error message: they fit in `MAX_REPLY`.
pub(crate) const MAX_NAMES: usize = 96 << 10;
pub(crate) const MAX_ERROR: usize = 4 << 10;
/// Rows come in frames of up to this size.
pub(crate) const FRAME: usize = 64 << 10;
/// The largest row, and the largest answer that is gathered before it's told, on a node with room for that.
pub(crate) const MAX_ROW: usize = 32 << 20;
/// The most columns that SQLite can be built with.
const MAX_COLUMNS: usize = 32767;
/// The most pages asked for at once.
pub(crate) const MAX_READ: usize = 64;

/// A state of the database: a commit makes a new one.
pub type Version = u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(#[serde(with = "raw")] Vec<u8>),
}

/// What a value takes in an answer besides its text or BLOB: more than in memory, and than its longest form in Hrana's JSON,
/// `{"type":"integer","value":"-9223372036854775808"},`.
const VALUE: usize = 52;

impl Value {
    /// How long its text or BLOB is.
    pub fn bytes(&self) -> usize {
        match self {
            Value::Text(s) => s.len(),
            Value::Blob(b) => b.len(),
            _ => 0,
        }
    }

    /// What it takes in an answer: in memory, and at least what it takes as JSON.
    pub fn size(&self) -> usize {
        VALUE + match self {
            Value::Text(s) => json_size(s.as_bytes()),
            Value::Blob(b) => base64_size(b.len()),
            _ => 0,
        }
    }
}

/// How long a text is as a JSON string.
fn json_size(s: &[u8]) -> usize {
    s.iter().map(|b| if *b < 0x20 { 6 } else { 1 + (*b == b'"' || *b == b'\\') as usize }).sum()
}

fn base64_size(n: usize) -> usize {
    n / 3 * 4 + 4
}

/// What a row takes in an answer.
pub fn row_size(row: &[Value]) -> usize {
    size_of::<Vec<Value>>() + row.iter().map(Value::size).sum::<usize>()
}

/// What the names of an answer's columns take in it.
pub fn columns_size(columns: &[Column]) -> usize {
    columns.iter().map(|c| 2 * size_of::<Column>() + json_size(c.name.as_bytes()) + c.decltype.as_deref().map_or(0, |t| json_size(t.as_bytes()))).sum()
}

/// Bytes as bytes, not as a list of numbers.
mod raw {
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(b)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        struct Bytes;
        impl de::Visitor<'_> for Bytes {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bytes")
            }
            fn visit_bytes<E>(self, b: &[u8]) -> Result<Vec<u8>, E> {
                Ok(b.to_vec())
            }
        }
        d.deserialize_bytes(Bytes)
    }
}

/// One SQL statement and what's bound to its parameters.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Statement {
    pub sql: String,
    /// By position.
    pub args: Vec<Value>,
    /// By name, with or without its `:`, `@` or `$`. They win over `args`.
    pub named: Vec<(String, Value)>,
    pub want_rows: bool,
}

impl Statement {
    pub fn new(sql: impl Into<String>, args: Vec<Value>) -> Self {
        Statement { sql: sql.into(), args, named: vec![], want_rows: true }
    }
}

/// The bounds of one request.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Bounds {
    /// SQLite refuses to write, and so does rolld.
    pub read_only: bool,
    pub time_ms: u64,
    /// The most bytes of rows in the answer.
    pub answer_bytes: u64,
    /// Over `answer_bytes`: end the answer there and say so, instead of failing.
    pub truncate: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ToWorker {
    /// `fresh`: the connection has a new user, whose counts these are, not the last one's. `most`: the most pages that the database may
    /// have now, or what it has, if that's more. `write`: a write transaction may begin. (One that has goes on.)
    Execute { statement: Statement, bounds: Bounds, fresh: Option<Counts>, most: u32, write: bool },
    /// Every statement of a text; their rows are left out.
    Sequence { sql: String, bounds: Bounds, fresh: Option<Counts>, most: u32, write: bool },
    Describe { sql: String, fresh: Option<Counts> },
    /// The pages asked for follow; none, if the worker handed some over.
    Pages,
    Committed { version: Version },
    /// Neither read nor written: why.
    Refused { message: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum FromWorker {
    /// Pages of a version; `staged`: of the transaction, which handed them over before.
    Need { version: Version, staged: bool, pages: Vec<u32> },
    /// Changed pages of a transaction that isn't over follow: it's getting large.
    Stage { base: Version, pages: Vec<u32> },
    /// The transaction that staged pages was rolled back. Not answered.
    Abandon,
    /// The changed pages follow, in this order. `in_use`: the versions that other connections still read.
    Commit { base: Version, count: u32, pages: Vec<u32>, in_use: Vec<Version> },
    Columns(Vec<Column>),
    /// The rows follow, as [`put_row`] writes them.
    Rows { version: Version },
    /// `cost`: of all that ran, also of what failed.
    End { result: Result<Done, SqlError>, state: State, cost: Cost },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    /// The type as the table declares it; none for an expression.
    pub decltype: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Done {
    Ran(Ran),
    Described(Description),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ran {
    /// Rows the last statement inserted, updated or deleted.
    pub changes: u64,
    pub last_insert_rowid: i64,
    /// Rows SQLite looked at.
    pub rows_read: u64,
    /// Rows inserted, updated or deleted, by triggers and foreign keys too, and their entries in indexes.
    pub rows_written: u64,
    /// There were more rows than `answer_bytes` hold.
    pub truncated: bool,
}

/// What a request made SQLite do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cost {
    pub rows_read: u64,
    pub rows_written: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    /// The parameters' names, from the first; none for a `?`.
    pub params: Vec<Option<String>>,
    pub columns: Vec<Column>,
    pub is_explain: bool,
    pub is_readonly: bool,
}

/// What `last_insert_rowid()`, `changes()` and `total_changes()` say on a connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub last_insert_rowid: i64,
    pub changes: i64,
    pub total_changes: i64,
}

pub(crate) const FULL: &str = "the database may not grow any further: what is there can be read, deleted and dropped";

/// Its writes wait for storage longer than a transaction may. Nothing of it is there, and SQLite calls it busy.
pub(crate) const BUSY: &str = "the database has more writes than it can store at the moment";

pub(crate) const NO_WRITES: &str = "this account's databases store too much with their history, so nothing can be written for now: keep a shorter history, or delete a database for good";

/// How a request left its connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// No transaction is open.
    pub autocommit: bool,
    /// It holds the database's write lock.
    pub writing: bool,
    /// It has temporary tables or settings that the next user of the connection mustn't get.
    pub session: bool,
    /// The request wasn't even begun, for want of memory: what came along with it is to come again.
    pub not_begun: bool,
    pub counts: Counts,
    /// The newest version it read or wrote.
    pub version: Version,
}

/// SQLite refused.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct SqlError {
    /// SQLite's extended result code.
    pub code: i32,
    pub message: String,
}

pub(crate) fn header(message: &impl Serialize, raw: usize) -> io::Result<Vec<u8>> {
    let mut out = postcard::to_extend(message, vec![0; 8]).map_err(io::Error::other)?;
    let len = out.len() - 8;
    if len > MAX_REQUEST {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too large"));
    }
    out[..4].copy_from_slice(&(len as u32).to_le_bytes());
    out[4..8].copy_from_slice(&u32::try_from(raw).map_err(io::Error::other)?.to_le_bytes());
    Ok(out)
}

/// The two lengths of a worker's frame, if they're within bounds.
pub(crate) fn reply_lengths(head: [u8; 8], max_raw: usize) -> io::Result<(usize, usize)> {
    lengths(head, MAX_REPLY, max_raw)
}

fn lengths(head: [u8; 8], max_message: usize, max_raw: usize) -> io::Result<(usize, usize)> {
    let at = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]) as usize;
    let (message, raw) = (at(0), at(4));
    if message > max_message || raw > max_raw {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a frame over its limit"));
    }
    Ok((message, raw))
}

pub(crate) fn decode<'a, T: Deserialize<'a>>(message: &'a [u8]) -> io::Result<T> {
    postcard::from_bytes(message).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Append a row: how many values it has, and each with its kind before it.
pub(crate) fn put_row(out: &mut Vec<u8>, row: &[Value]) {
    out.extend((row.len() as u32).to_le_bytes());
    let bytes = |out: &mut Vec<u8>, kind, b: &[u8]| {
        out.push(kind);
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(b);
    };
    for v in row {
        match v {
            Value::Null => out.push(0),
            Value::Integer(n) => {
                out.push(1);
                out.extend(n.to_le_bytes());
            }
            Value::Real(n) => {
                out.push(2);
                out.extend(n.to_le_bytes());
            }
            Value::Text(s) => bytes(out, 3, s.as_bytes()),
            Value::Blob(b) => bytes(out, 4, b),
        }
    }
}

/// Reads rows as [`put_row`] writes them, from frames that end anywhere.
#[derive(Default)]
pub(crate) struct Rows {
    row: Vec<Value>,
    /// How many values of `row` are still to come, and what it has taken so far.
    missing: usize,
    cost: usize,
    /// What came in part: a number, or the length before a text.
    head: Vec<u8>,
    long: Option<Long>,
}

/// A text or BLOB that came in part.
struct Long {
    text: bool,
    bytes: Vec<u8>,
    missing: usize,
}

/// These aren't rows.
#[derive(Debug)]
pub(crate) struct Broken;

impl Rows {
    /// Nothing has begun that isn't whole.
    pub fn whole(&self) -> bool {
        self.missing == 0 && self.head.is_empty()
    }

    /// What the row that isn't whole yet took of the room.
    pub fn cost(&self) -> usize {
        self.cost
    }

    /// The rows that are whole with `raw`, which is used up. What they take ([`row_size`]) is taken from `room` before it's
    /// allocated. False: there isn't enough for the next of them, and `raw` has what is left.
    pub fn read(&mut self, raw: &mut &[u8], room: &mut usize) -> Result<(Vec<Vec<Value>>, bool), Broken> {
        let mut all = vec![];
        loop {
            let value = if let Some(long) = &mut self.long {
                let (piece, rest) = raw.split_at(long.missing.min(raw.len()));
                if piece.is_empty() && long.missing > 0 {
                    return Ok((all, true));
                }
                // (The rest of it was taken when it began.)
                let escapes = if long.text { json_size(piece) - piece.len() } else { 0 };
                if !pay(room, &mut self.cost, escapes) {
                    return Ok((all, false));
                }
                *raw = rest;
                long.bytes.extend_from_slice(piece);
                long.missing -= piece.len();
                if long.missing > 0 {
                    return Ok((all, true));
                }
                let Some(Long { text, bytes, .. }) = self.long.take() else { return Err(Broken) };
                if text { Value::Text(String::from_utf8(bytes).map_err(|_| Broken)?) } else { Value::Blob(bytes) }
            } else if self.missing == 0 {
                if !self.fill(raw, 4) {
                    return Ok((all, true));
                }
                let n = self.length(0);
                // (SQLite has no row without a value.)
                if n == 0 || n > MAX_COLUMNS {
                    return Err(Broken);
                }
                if !pay(room, &mut self.cost, size_of::<Vec<Value>>() + n * VALUE) {
                    return Ok((all, false));
                }
                self.head.clear();
                (self.row, self.missing) = (Vec::with_capacity(n), n);
                continue;
            } else {
                if !self.fill(raw, 1) {
                    return Ok((all, true));
                }
                let kind = self.head[0];
                let size = match kind {
                    0 => 1,
                    1 | 2 => 9,
                    3 | 4 => 5,
                    _ => return Err(Broken),
                };
                if !self.fill(raw, size) {
                    return Ok((all, true));
                }
                if size == 5 {
                    let n = self.length(1);
                    if !pay(room, &mut self.cost, if kind == 3 { n } else { base64_size(n) }) {
                        return Ok((all, false));
                    }
                    self.head.clear();
                    self.long = Some(Long { text: kind == 3, bytes: Vec::with_capacity(n), missing: n });
                    continue;
                }
                let bits = self.head[1..].try_into().map_or(0, u64::from_le_bytes);
                self.head.clear();
                match kind {
                    0 => Value::Null,
                    1 => Value::Integer(bits as i64),
                    _ => Value::Real(f64::from_bits(bits)),
                }
            };
            self.row.push(value);
            self.missing -= 1;
            if self.missing == 0 {
                self.cost = 0;
                all.push(std::mem::take(&mut self.row));
            }
        }
    }

    /// Whether the first `n` bytes of the next thing are in `head` now.
    fn fill(&mut self, raw: &mut &[u8], n: usize) -> bool {
        let (more, rest) = raw.split_at(n.saturating_sub(self.head.len()).min(raw.len()));
        self.head.extend_from_slice(more);
        *raw = rest;
        self.head.len() >= n
    }

    fn length(&self, at: usize) -> usize {
        self.head[at..].first_chunk().map_or(0, |n| u32::from_le_bytes(*n)) as usize
    }
}

fn pay(room: &mut usize, cost: &mut usize, n: usize) -> bool {
    let left = room.checked_sub(n);
    if let Some(left) = left {
        *room = left;
        *cost += n;
    }
    left.is_some()
}

/// The worker's side: blocking.
pub(crate) fn send_raw(to: &mut impl Write, message: &impl Serialize, raw: &[u8]) -> io::Result<()> {
    to.write_all(&header(message, raw.len())?)?;
    to.write_all(raw)
}

/// The worker's side: blocking.
pub(crate) fn send(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    to.write_all(&header(message, 0)?)
}

/// The worker's side: blocking.
pub(crate) fn receive(from: &mut impl Read) -> io::Result<(ToWorker, Vec<u8>)> {
    head(from)?.receive(from)
}

/// How long a message is that comes next.
pub(crate) fn head(from: &mut impl Read) -> io::Result<Head> {
    let mut head = [0; 8];
    from.read_exact(&mut head)?;
    let (message, raw) = lengths(head, MAX_REQUEST, MAX_READ * PAGE)?;
    Ok(Head { message, raw })
}

pub(crate) struct Head {
    message: usize,
    raw: usize,
}

impl Head {
    pub fn message(&self) -> usize {
        self.message
    }

    pub fn receive(self, from: &mut impl Read) -> io::Result<(ToWorker, Vec<u8>)> {
        let mut buf = vec![0; self.message];
        from.read_exact(&mut buf)?;
        let mut pages = vec![0; self.raw];
        from.read_exact(&mut pages)?;
        Ok((decode(&buf)?, pages))
    }

    /// Read it away.
    pub fn skip(self, from: &mut impl Read) -> io::Result<()> {
        let all = (self.message + self.raw) as u64;
        if io::copy(&mut from.take(all), &mut io::sink())? == all { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_come_whole_and_never_take_more_than_there_is() {
        let row = vec![Value::Null, Value::Integer(-5), Value::Text(String::new()), Value::Real(0.1), Value::Text("é\u{1}\"".into()), Value::Blob(vec![0, 255])];
        let mut raw = vec![];
        put_row(&mut raw, &row);
        put_row(&mut raw, &row);
        let size = 2 * row_size(&row);
        // Cut anywhere, and with room that comes a little at a time.
        for cut in 1..=raw.len() {
            let (mut rows, mut got, mut room, mut took) = (Rows::default(), vec![], 0, 0);
            for piece in raw.chunks(cut) {
                let mut piece = piece;
                loop {
                    let (more, enough) = rows.read(&mut piece, &mut room).unwrap();
                    got.extend(more);
                    if enough {
                        break;
                    }
                    (room, took) = (room + 1, took + 1);
                }
                assert!(piece.is_empty());
            }
            assert!(rows.whole() && rows.cost() == 0);
            assert_eq!((got, took, room), (vec![row.clone(), row.clone()], size, 0), "{cut}");
        }
        let mut rows = Rows::default();
        assert_eq!(rows.read(&mut &raw[..raw.len() - 1], &mut (1 << 20)).unwrap().0.len(), 1);
        assert!(!rows.whole());
        // A row without values, one that promises more than SQLite has, a kind that isn't one, and text that isn't.
        for broken in [&[0, 0, 0, 0][..], &[255, 255, 255, 255], &[1, 0, 0, 0, 9], &[1, 0, 0, 0, 3, 1, 0, 0, 0, 0xff]] {
            assert!(Rows::default().read(&mut &broken[..], &mut usize::MAX.clone()).is_err(), "{broken:?}");
        }
        // Nothing is allocated for what was only announced.
        assert!(!Rows::default().read(&mut &[1u8, 0, 0, 0, 4, 255, 255, 255, 255][..], &mut (1 << 20)).unwrap().1);
    }
}
