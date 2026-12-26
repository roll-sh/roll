//! What rolld and a worker say to each other, over a socket for each of the worker's connections. It alternates strictly: rolld
//! sends one request, the worker answers with frames up to its `End`, and in between asks for pages or hands over a commit, each
//! of which rolld answers before the worker goes on.
//!
//! A frame is two lengths (`u32`, little-endian), a message (postcard) and raw bytes: pages, one after the other, or rows.
//!
//! Decoding takes many times a message's size (an empty text is a byte on the wire). So a worker's messages are small, and its
//! rows, which are not, are decoded here by hand, counting ([`rows`]).

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// SQLite's page size here, always.
pub const PAGE: usize = 4096;
/// The largest message to a worker: a statement and its values.
const MAX_REQUEST: usize = 48 << 20;
/// The largest message of a worker, without its pages or rows.
const MAX_REPLY: usize = 512 << 10;
/// The longest names of an answer's columns together, and the longest error message: they fit in `MAX_REPLY`.
pub(crate) const MAX_NAMES: usize = 384 << 10;
pub(crate) const MAX_ERROR: usize = 4 << 10;
/// The largest row, and frame of rows: one more row than fills a frame.
pub(crate) const MAX_ROW: usize = 48 << 20;
pub(crate) const MAX_ROWS: usize = MAX_ROW + (64 << 10);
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

impl Value {
    /// What it takes in an answer: in memory, and at least what it takes as JSON.
    pub fn size(&self) -> usize {
        size_of::<Value>() + 8 + match self {
            Value::Text(s) => json_size(s),
            Value::Blob(b) => b.len() / 3 * 4 + 4,
            _ => 0,
        }
    }
}

/// How long a text is as a JSON string.
fn json_size(s: &str) -> usize {
    s.bytes().map(|b| if b < 0x20 { 6 } else { 1 + (b == b'"' || b == b'\\') as usize }).sum()
}

/// What a row takes in an answer.
pub fn row_size(row: &[Value]) -> usize {
    size_of::<Vec<Value>>() + row.iter().map(Value::size).sum::<usize>()
}

/// What the names of an answer's columns take in it.
pub fn columns_size(columns: &[Column]) -> usize {
    columns.iter().map(|c| 2 * size_of::<Column>() + json_size(&c.name) + c.decltype.as_deref().map_or(0, json_size)).sum()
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
    /// `fresh`: the connection has a new user, who mustn't see the last one's `last_insert_rowid()`.
    Execute { statement: Statement, bounds: Bounds, fresh: bool },
    /// Every statement of a text; their rows are left out.
    Sequence { sql: String, bounds: Bounds, fresh: bool },
    Describe { sql: String },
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

/// How a request left its connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// No transaction is open.
    pub autocommit: bool,
    /// It holds the database's write lock.
    pub writing: bool,
    /// It has temporary tables or settings that the next user of the connection mustn't get.
    pub session: bool,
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

/// The rows of a frame. What they take is taken from `room` before it's allocated; `None`: there isn't so much, or they're broken.
pub(crate) fn rows(mut raw: &[u8], room: &mut usize) -> Option<Vec<Vec<Value>>> {
    fn take<'a>(raw: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = raw.split_at_checked(n)?;
        *raw = rest;
        Some(taken)
    }
    fn length(raw: &mut &[u8]) -> Option<usize> {
        Some(u32::from_le_bytes(take(raw, 4)?.try_into().ok()?) as usize)
    }
    fn bytes<'a>(raw: &mut &'a [u8]) -> Option<&'a [u8]> {
        let n = length(raw)?;
        take(raw, n)
    }
    let mut all = vec![];
    while !raw.is_empty() {
        let n = length(&mut raw)?;
        // (A value has a byte at least, and SQLite no row without one.)
        if n == 0 || n > raw.len() {
            return None;
        }
        *room = room.checked_sub(size_of::<Vec<Value>>() + n * (size_of::<Value>() + 8))?;
        let mut row = Vec::with_capacity(n);
        for _ in 0..n {
            let v = match take(&mut raw, 1)?[0] {
                0 => Value::Null,
                1 => Value::Integer(i64::from_le_bytes(take(&mut raw, 8)?.try_into().ok()?)),
                2 => Value::Real(f64::from_le_bytes(take(&mut raw, 8)?.try_into().ok()?)),
                3 => Value::Text(std::str::from_utf8(bytes(&mut raw)?).ok()?.to_string()),
                4 => Value::Blob(bytes(&mut raw)?.to_vec()),
                _ => return None,
            };
            *room = room.checked_sub(v.size() - size_of::<Value>() - 8)?;
            row.push(v);
        }
        all.push(row);
    }
    Some(all)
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
    let mut head = [0; 8];
    from.read_exact(&mut head)?;
    let (message, raw) = lengths(head, MAX_REQUEST, MAX_READ * PAGE)?;
    let mut buf = vec![0; message];
    from.read_exact(&mut buf)?;
    let mut pages = vec![0; raw];
    from.read_exact(&mut pages)?;
    Ok((decode(&buf)?, pages))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_come_whole_and_never_take_more_than_there_is() {
        let row = vec![Value::Null, Value::Integer(-5), Value::Real(0.1), Value::Text("é\u{1}\"".into()), Value::Blob(vec![0, 255])];
        let mut raw = vec![];
        put_row(&mut raw, &row);
        put_row(&mut raw, &row);
        let size = 2 * row_size(&row);
        let mut room = size;
        assert_eq!(rows(&raw, &mut room).unwrap(), [row.clone(), row.clone()]);
        assert_eq!(room, 0);
        assert!(rows(&raw, &mut (size - 1)).is_none());
        for cut in (1..raw.len()).filter(|n| *n != raw.len() / 2) {
            assert!(rows(&raw[..cut], &mut (1 << 20)).is_none(), "{cut}");
        }
        // A row without values, and one that promises more than there is.
        assert!(rows(&[0; 4], &mut (1 << 20)).is_none() && rows(&[255, 255, 255, 255, 0], &mut usize::MAX.clone()).is_none());
    }
}
