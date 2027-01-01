//! What a connection needs of the engine behind it.

use crate::peers::Connections;
use crate::results::Results;
use crate::socket::Link;
use budget::cores::Runs;
use futures::future::BoxFuture;
use bytes::Bytes;
use mysql_proto::Value;
use mysql_proto::response::{Change, Column};
use std::borrow::Cow;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// MySQL's way of saying no: a number, an SQLSTATE and a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlError {
    pub code: u16,
    pub state: Cow<'static, str>,
    pub message: String,
    /// The client's own doing, whatever its number says of the node: SIGNAL raised it, or what was sent is longer than it may be.
    /// Whoever runs the node doesn't hear of it ([`crate::Told`]).
    pub own: bool,
}

impl SqlError {
    pub fn new(code: u16, state: &'static str, message: impl Into<String>) -> SqlError {
        SqlError { code, state: state.into(), message: message.into(), own: false }
    }
}

impl std::fmt::Display for SqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ERROR {} ({}): {}", self.code, self.state, self.message)
    }
}

impl std::error::Error for SqlError {}

/// Opens databases.
pub trait Engine: Send + Sync + 'static {
    type Database: Database;

    /// Load the database `id`. `connections` are those of it this node serves: whose sessions sleep,
    /// the engine can't know otherwise.
    fn open(&self, id: &str, connections: Arc<Connections>) -> impl Future<Output = anyhow::Result<Self::Database>> + Send;

    /// Whether `db` still is the database `id`. A restore puts other data in its place, or it is deleted, and
    /// a node that only reads what it has open isn't told.
    fn is_current(&self, id: &str, db: &Self::Database) -> impl Future<Output = bool> + Send;

    /// Whether a session that another node put to sleep ([`Session::sleep`]) can go on here with all it had; why not, if it
    /// can't. That node may run a newer release.
    fn fits(&self, state: &[u8]) -> Result<(), String>;

    /// Whether `id` takes long to open because it's being restored: its client is told so, and doesn't wait for its own patience to end.
    fn is_restoring(&self, _id: &str) -> impl Future<Output = bool> + Send {
        async { false }
    }
}

/// A loaded database.
pub trait Database: Send + Sync + 'static {
    type Session: Session;

    fn start(&self, start: Start<'_>) -> impl Future<Output = Result<Self::Session, SqlError>> + Send;

    /// The session [`Session::sleep`] made `state` of, on this node or another.
    fn wake(&self, start: Start<'_>, state: &[u8]) -> impl Future<Output = Result<Self::Session, SqlError>> + Send;

    /// How many bytes [`Database::close`] would have to write out, about.
    fn unwritten(&self) -> usize {
        0
    }

    /// Write what isn't written yet and give the database up. Every session is gone by now.
    fn close(&self) -> impl Future<Output = anyhow::Result<()>> + Send;

    /// It does something for its clients that it can't do while it's closed: if nobody uses it any more it isn't closed just yet.
    fn is_at_work(&self) -> bool {
        false
    }

    /// Resolves when storage says another node has taken the database over: nothing more can be
    /// committed here.
    fn lost(&self) -> impl Future<Output = ()> + Send;
}

/// Who a session is for.
#[derive(Clone, Copy)]
pub struct Start<'a> {
    pub connection_id: u32,
    pub user: &'a str,
    /// The account of the database's that they are: its host and id.
    pub host: &'a str,
    pub account: u64,
    /// It is one that the API made.
    pub owners: bool,
    pub peer: SocketAddr,
    /// TLS's version and cipher suite, as OpenSSL names them.
    pub tls: Option<&'a (String, String)>,
    /// What the client says of itself. Not when waking.
    pub attributes: &'a [(String, String)],
    /// Of [`mysql_proto::cap`]: FOUND_ROWS, IGNORE_SPACE, INTERACTIVE and LOCAL_FILES change what a
    /// session does.
    pub capabilities: u32,
    /// To its client: a statement that computes for long without a pause has to ask it ([`Link::has_closed`]), as
    /// nobody listens meanwhile. If it has closed that is the same as [`Session::interrupt`].
    pub link: &'a Link,
    /// Its share of the node's cores: whatever its statements compute off their task takes a place there too.
    pub runs: &'a Arc<Runs>,
    /// The collation's id the client starts with. Not when waking.
    pub charset: u16,
    /// The current database to start in. Not when waking.
    pub schema: Option<&'a str>,
}

/// The buffers that a command came in: its packet, and the parameters that were sent ahead of it. They are
/// counted until its statement is over, so that whoever has a part of one for no longer needs no copy.
#[derive(Default)]
pub struct Sent(Vec<Bytes>);

impl Sent {
    /// A smaller buffer isn't counted: what is taken of it is a copy, and the buffer can go.
    const SMALL: usize = 64 << 10;

    /// (There may be a buffer for each of 65,535 parameters, and each is asked for: the few large ones are kept,
    /// by address.)
    pub fn new(buffers: impl Iterator<Item = Bytes>) -> Sent {
        let mut large: Vec<Bytes> = buffers.filter(|b| b.len() > Self::SMALL).collect();
        large.sort_unstable_by_key(|b| b.as_ptr());
        Sent(large)
    }

    /// `part` for the engine to have until the statement is over.
    pub fn part(&self, part: &[u8]) -> Bytes {
        let before = self.0.partition_point(|b| b.as_ptr() <= part.as_ptr());
        match before.checked_sub(1).map(|n| &self.0[n]) {
            Some(b) if !part.is_empty() && part.as_ptr_range().end <= b.as_ptr_range().end => b.slice_ref(part),
            _ => Bytes::copy_from_slice(part),
        }
    }
}

/// Ends the statement that runs now with error 1317 or 1927, from any thread, and all that is still to
/// come of it: the connection is over, or its client gone.
pub type Interrupt = Arc<dyn Fn() + Send + Sync>;

/// The session variables a connection obeys, and the state it reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub wait_timeout: Duration,
    pub net_read_timeout: Duration,
    pub net_write_timeout: Duration,
    pub max_allowed_packet: usize,
    /// Of [`mysql_proto::status`].
    pub status: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub id: u32,
    pub params: Vec<Column>,
    pub columns: Vec<Column>,
    pub warnings: u16,
}

/// A table's column, and its default as text.
pub type Field = (Column, Option<Vec<u8>>);

/// One client's session, over with [`Session::end`] or [`Session::sleep`].
pub trait Session: Send + Sized + 'static {
    fn settings(&self) -> Settings;

    fn interrupt(&self) -> Interrupt;

    /// Resolves once a KILL of the engine's own ended this connection. A statement that ran then fails
    /// with 1927, except the KILL itself if it was the connection's own (1317).
    fn killed(&self) -> BoxFuture<'static, ()>;

    /// Run `sql` (in the client's character set): with `multi`, every statement of it until one
    /// fails. Each result says in its status whether another follows
    /// ([`mysql_proto::status::MORE_RESULTS`]). `sql` is a part of `sent`.
    fn query(&mut self, sql: &[u8], sent: &Sent, multi: bool, out: &mut Results<'_>) -> impl Future<Output = Result<(), SqlError>> + Send;

    fn prepare(&mut self, sql: &[u8]) -> impl Future<Output = Result<Prepared, SqlError>> + Send;

    /// `statement` is one [`Session::prepare`] made and `params` as many as it has, whose bytes are parts of
    /// `sent`.
    fn execute(&mut self, statement: u32, params: &[Value<'_>], sent: &Sent, out: &mut Results<'_>) -> impl Future<Output = Result<(), SqlError>> + Send;

    /// What checks the user's password from now on, if the session has changed it since this was asked last.
    fn new_password(&mut self) -> Option<[u8; 32]>;

    /// So many bytes more came from the client, and went to it.
    fn traffic(&mut self, received: u64, sent: u64);

    /// Forget a prepared statement.
    fn close(&mut self, statement: u32);

    fn use_schema(&mut self, name: &[u8]) -> impl Future<Output = Result<Vec<Change>, SqlError>> + Send;

    /// `COM_FIELD_LIST`: a table's columns whose names are LIKE `pattern` (all, if empty), with
    /// their defaults as text.
    fn columns(&mut self, table: &[u8], pattern: &[u8]) -> impl Future<Output = Result<Vec<Field>, SqlError>> + Send;

    /// `COM_RESET_CONNECTION`: as a new session, the current database aside.
    fn reset(&mut self) -> impl Future<Output = Result<(), SqlError>> + Send;

    /// Everything the session is, as a small value: its variables, the current database, prepared
    /// statements (their ids stay). The session itself comes back when something is open that
    /// can't be put away: a transaction, a temporary table, a lock.
    fn sleep(self) -> impl Future<Output = Result<Vec<u8>, Self>> + Send;

    /// The client is gone, or somebody else now: roll back, let locks and temporary tables go.
    fn end(self) -> impl Future<Output = ()> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_counted_is_shared() {
        let (packet, ahead, small) = (Bytes::from(vec![1; 100_000]), Bytes::from(vec![2; 70_000]), Bytes::from(vec![3; 1000]));
        let sent = Sent::new([packet.clone(), ahead.clone(), small.clone()].into_iter());
        let is_in = |b: &Bytes, of: &Bytes| of.as_ptr_range().contains(&b.as_ptr());
        assert!(is_in(&sent.part(&packet[10..20]), &packet) && is_in(&sent.part(&ahead), &ahead));
        assert!(!is_in(&sent.part(&small[..]), &small));
        let other = vec![4; 100_000];
        assert_eq!(sent.part(&other), other);
        assert!(sent.part(&packet[5..5]).is_empty());
    }
}
