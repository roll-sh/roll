//! What rolld and a worker say to each other, over a socket for each of the worker's connections. It alternates strictly: rolld
//! sends one request, the worker answers with frames up to its `End`, and in between asks for pages or hands over a commit, each
//! of which rolld answers before the worker goes on.
//!
//! A frame is two lengths (`u32`, little-endian), a message (postcard) and raw bytes: pages, one after the other.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// SQLite's page size here, always.
pub const PAGE: usize = 4096;
/// The largest message without its pages.
pub(crate) const MAX_MESSAGE: usize = 48 << 20;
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
    /// About what it takes in an answer.
    pub fn size(&self) -> usize {
        8 + match self {
            Value::Text(s) => s.len(),
            Value::Blob(b) => b.len(),
            _ => 0,
        }
    }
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
    Rows { rows: Vec<Vec<Value>>, version: Version },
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
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too large"));
    }
    out[..4].copy_from_slice(&(len as u32).to_le_bytes());
    out[4..8].copy_from_slice(&u32::try_from(raw).map_err(io::Error::other)?.to_le_bytes());
    Ok(out)
}

/// The two lengths of a frame's header, if they're within bounds.
pub(crate) fn lengths(head: [u8; 8], max_raw: usize) -> io::Result<(usize, usize)> {
    let at = |i: usize| u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]) as usize;
    let (message, raw) = (at(0), at(4));
    if message > MAX_MESSAGE || raw > max_raw {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a frame over its limit"));
    }
    Ok((message, raw))
}

pub(crate) fn decode<'a, T: Deserialize<'a>>(message: &'a [u8]) -> io::Result<T> {
    postcard::from_bytes(message).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// The worker's side: blocking.
pub(crate) fn send(to: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    to.write_all(&header(message, 0)?)
}

/// The worker's side: blocking.
pub(crate) fn receive(from: &mut impl Read) -> io::Result<(ToWorker, Vec<u8>)> {
    let mut head = [0; 8];
    from.read_exact(&mut head)?;
    let (message, raw) = lengths(head, MAX_READ * PAGE)?;
    let mut buf = vec![0; message];
    from.read_exact(&mut buf)?;
    let mut pages = vec![0; raw];
    from.read_exact(&mut pages)?;
    Ok((decode(&buf)?, pages))
}
