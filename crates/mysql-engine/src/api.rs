//! What `mysql-server` codes against: a [`Session`](crate::Session) runs text or a prepared
//! statement and hands its answers to a [`Sink`], as the protocol sends them.

use async_trait::async_trait;
use budget::cores::For;
use mysql_types::{Error, Result, Type, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::sync::futures::Notified;

/// Who a connection is, once its password was checked.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub connection_id: u32,
    /// The name the client gave.
    pub user: String,
    /// Where the client connects from: an address, and its port (0: it has none).
    pub host: String,
    #[serde(default)]
    pub port: u16,
    /// TLS's version and cipher suite, as OpenSSL names them: SHOW STATUS LIKE 'Ssl_cipher'.
    #[serde(default)]
    pub tls: Option<(String, String)>,
    /// Read again at every login and waking: [`Engine::wake`](crate::Engine::wake) takes it anew.
    pub access: Access,
    pub database: Option<String>,
    /// The collation id of the handshake. An id the engine doesn't know is the default's.
    pub collation: u16,
    pub options: ClientOptions,
    /// `performance_schema.session_connect_attrs`, in the client's order.
    pub attributes: Vec<(String, String)>,
}

impl Login {
    /// The account it is of.
    pub(crate) fn who(&self) -> crate::access::account::Who {
        let host = match &self.access {
            Access::Account { host, .. } => host,
            _ => "%",
        };
        crate::access::account::Who::new(&self.user, host)
    }
}

/// The client's capabilities that change what a statement does or answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientOptions {
    /// `CLIENT_FOUND_ROWS`: an UPDATE's affected rows are those it matched.
    pub found_rows: bool,
    /// `CLIENT_MULTI_STATEMENTS`, which `COM_SET_OPTION` turns on and off.
    pub multi_statements: bool,
    /// `CLIENT_IGNORE_SPACE`.
    pub ignore_space: bool,
    /// `CLIENT_INTERACTIVE`: `wait_timeout` starts as `interactive_timeout`.
    pub interactive: bool,
    /// `CLIENT_LOCAL_FILES`.
    pub local_files: bool,
}

/// Whose privileges a session has (docs/databases/mysql-users.md). `mysql-server` checked the password
/// against the control plane's catalog already: no database wakes for a wrong one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Access {
    /// All that a customer may do, and nothing the database's accounts say: roll's own requests.
    Full,
    /// As `Full`, but nothing about accounts: a request of roll's for somebody who may write and may not
    /// decide who else gets in. Holds whatever the text runs, and whoever's rights a program has.
    Data,
    /// Reads every schema and writes none, whatever the accounts say.
    #[default]
    ReadOnly,
    /// An account's of the database: the login's user at this host. `id` is the
    /// [`LoginRecord`](crate::LoginRecord)'s, or for a user of the API when it was made
    /// ([`Managed::created_ms`](crate::Managed)): an account that has gone since lets nobody in.
    /// `owners`: one the API made. A little memory is kept for those ([`Room::beyond`](crate::Room::beyond)).
    Account {
        host: String,
        id: u64,
        #[serde(default)]
        owners: bool,
    },
}

/// A result's column, with everything a column definition packet has.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// Empty when the column isn't a table's.
    pub schema: String,
    /// The table's alias, and its name.
    pub table: String,
    pub org_table: String,
    /// The column's alias, and its name.
    pub name: String,
    pub org_name: String,
    /// What the row's [`Value`] is to be read with.
    pub ty: Type,
    /// Bytes at most in text form, in the character set the client gets.
    pub length: u32,
    /// The collation id on the wire: `character_set_results`' for text, 63 for all else.
    pub collation: u16,
    pub decimals: u8,
    pub flags: ColumnFlags,
}

/// A column definition's flags, with the protocol's bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColumnFlags(pub u16);

impl ColumnFlags {
    pub const NOT_NULL: u16 = 1;
    pub const PRI_KEY: u16 = 2;
    pub const UNIQUE_KEY: u16 = 4;
    pub const MULTIPLE_KEY: u16 = 8;
    pub const BLOB: u16 = 16;
    pub const UNSIGNED: u16 = 32;
    pub const ZEROFILL: u16 = 64;
    pub const BINARY: u16 = 128;
    pub const ENUM: u16 = 256;
    pub const AUTO_INCREMENT: u16 = 512;
    pub const TIMESTAMP: u16 = 1024;
    pub const SET: u16 = 2048;
    pub const NO_DEFAULT_VALUE: u16 = 4096;
    pub const ON_UPDATE_NOW: u16 = 8192;
    /// Of a key, wherever in it.
    pub const PART_KEY: u16 = 16384;
    pub const NUM: u16 = 32768;

    pub fn has(self, bit: u16) -> bool {
        self.0 & bit != 0
    }

    pub fn set(&mut self, bit: u16, on: bool) {
        if on { self.0 |= bit } else { self.0 &= !bit }
    }
}

/// The session as OK and EOF packets tell it. The server adds what only it knows (cursors).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub in_transaction: bool,
    pub read_only_transaction: bool,
    pub autocommit: bool,
    /// Another result of the same text or CALL follows.
    pub more_results: bool,
    pub no_backslash_escapes: bool,
    pub no_index_used: bool,
    pub no_good_index_used: bool,
    /// The rows were the OUT parameters of a prepared CALL.
    pub out_params: bool,
}

/// How a result ended: an OK packet's fields, and an EOF's after rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Done {
    pub affected_rows: u64,
    pub last_insert_id: u64,
    pub warnings: u16,
    pub status: Status,
    /// `Records: 3  Duplicates: 0  Warnings: 0`, or empty.
    pub info: String,
    /// What the statement changed of the session, for clients that track it. Empty otherwise.
    pub changes: Vec<Change>,
}

/// Session state a client may track (`session_track_*`).
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Schema(String),
    Variable(String, String),
}

/// Whether what a statement read is stored ([`Sink::rows_of`]).
#[derive(Clone, Copy)]
pub struct Sure<'a>(pub(crate) &'a kv_store::Tx);

impl Sure<'_> {
    /// Asks nobody: nearly always yes.
    pub fn is(&self) -> bool {
        self.0.is_certain()
    }

    /// 1053 if it will never be known.
    pub async fn wait(&self) -> Result<()> {
        self.0.certain().await.map_err(crate::error::from_store)
    }
}

/// Where a statement's answers go. For each result: `columns` then `rows` any number of times then
/// `done`, or `done` alone when the statement answers no rows. An error ends the text:
/// `execute` returns it, and nothing more is called.
///
/// Awaiting `rows` is the back-pressure: the engine makes no more rows until it returns.
/// An `Err` from any call stops the statement (the client is gone) and is returned as it is.
#[async_trait]
pub trait Sink: Send {
    async fn columns(&mut self, columns: &[Column]) -> Result<()>;

    /// Rows of the columns last given, each with a value for every column: `mysql_types::value::text`
    /// with [`Column::ty`] is its text. Strings are already in the character set
    /// [`Column::collation`] names, and a TIMESTAMP is a `Value::DateTime` in the session's zone.
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()>;

    /// The same of a statement that is a transaction by itself. Its locks may come from commits that storage doesn't have
    /// yet, and so may its rows: a sink that lets any of them go before the statement is over waits for
    /// [`Sure::wait`] first. (The default is for one that doesn't.)
    async fn rows_of(&mut self, rows: &[Vec<Value>], _sure: Sure<'_>) -> Result<()> {
        self.rows(rows).await
    }

    async fn done(&mut self, done: &Done) -> Result<()>;

    /// `LOAD DATA LOCAL INFILE 'name'`: ask the client for the file. [`Sink::file_chunk`] reads it
    /// to its end. The default refuses.
    async fn open_file(&mut self, _name: &[u8]) -> Result<()> {
        Err(Error::new(3948, "Loading local data is disabled; this must be enabled on both the client and server sides"))
    }

    /// The file's next bytes, or `None` at its end.
    async fn file_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// What `COM_STMT_PREPARE` answers.
#[derive(Clone, Debug)]
pub struct Prepared {
    pub id: u32,
    pub params: Vec<Column>,
    /// Empty when the statement answers no rows.
    pub columns: Vec<Column>,
    pub warnings: u16,
}

/// A parameter of `COM_STMT_EXECUTE`: the value and the type the client bound it with. Strings are
/// in `character_set_client`.
#[derive(Clone, Debug)]
pub struct Param {
    pub value: Value,
    pub ty: Type,
}

/// Ends another connection's statement or the connection (`KILL`, `COM_PROCESS_KILL`, a client
/// that went away). Outlives its session.
#[derive(Clone, Default)]
pub struct Killer(Arc<KillState>);

/// How often a statement that has the thread for itself asks whether its client is there.
const ASK: Duration = Duration::from_millis(20);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

#[derive(Default)]
struct KillState {
    /// The statement running now. Evaluation reads it between its bounded steps.
    query: AtomicBool,
    /// It was its time that ended it: `max_execution_time`.
    late: AtomicBool,
    /// When that is over, in microseconds since [`EPOCH`]; 0 without a limit.
    deadline: AtomicU64,
    connection: AtomicU8,
    wake: Notify,
    /// What the statement waits for, as the process list says it.
    waits_for: std::sync::Mutex<Option<&'static str>>,
    /// Its place in its database's memory.
    place: crate::exec::place::Place,
    /// What it needs no more and has still to let go of.
    left: crate::exec::many::Left,
    /// Whether its client has closed the connection ([`Killer::ask`]), and when that was last asked, in microseconds
    /// since [`EPOCH`].
    closed: std::sync::OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
    asked: AtomicU64,
    /// Its share of the node's cores, if somebody hands them out.
    runs: std::sync::OnceLock<Arc<budget::cores::Runs>>,
    /// Where its session's memory is counted, if there is more for it than for others of its database ([`Access::Account`]).
    room: std::sync::OnceLock<Arc<dyn crate::Room>>,
}

impl Killer {
    /// The running statement ends with 1317. Nothing happens when none runs.
    pub fn kill_query(&self) {
        // (First, and not after: the statement may end in between, and the next one isn't to go without a place.)
        if let Some(runs) = self.runs() {
            runs.end();
        }
        self.0.query.store(true, Ordering::Release);
        self.0.wake.notify_waiters();
    }

    /// The running statement ends with 1927, as one sent later would, and the server is to close the
    /// connection: its client hears nothing more.
    pub fn kill_connection(&self) {
        self.0.connection.store(1, Ordering::Release);
        self.kill_query();
    }

    /// `closed` says whether the client has closed the connection. Whoever serves it hears that, except while a statement
    /// has the thread for itself: then that asks, [`ASK`] after another.
    pub fn ask(&self, closed: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.0.closed.set(Box::new(closed));
    }

    /// Whoever polls the session's statements does it in a [`budget::cores::Timed`] of these.
    pub fn computes(&self, runs: Arc<budget::cores::Runs>) {
        // Its turn for long calls goes back whenever it waits for anything.
        let me = Arc::downgrade(&self.0);
        runs.with_its_place(move || if let Some(me) = me.upgrade() { me.place.rest() });
        let _ = self.0.runs.set(runs);
    }

    pub(crate) fn runs(&self) -> Option<&Arc<budget::cores::Runs>> {
        self.0.runs.get()
    }

    /// Before its session holds anything.
    pub(crate) fn counts_in(&self, room: Arc<dyn crate::Room>) {
        let _ = self.0.room.set(room);
    }

    /// Where what its session keeps and its statements take is counted.
    pub(crate) fn room(&self, engine: &crate::Engine) -> Option<Arc<dyn crate::Room>> {
        self.0.room.get().or(engine.room.as_ref()).cloned()
    }

    /// [`Killer::check`] in the middle of work that nobody can listen beside.
    pub(crate) fn listen(&self) -> Result<()> {
        if let Some(closed) = self.0.closed.get() {
            let now = EPOCH.elapsed().as_micros() as u64;
            let before = self.0.asked.load(Ordering::Relaxed);
            if now.saturating_sub(before) >= ASK.as_micros() as u64 {
                self.0.asked.store(now, Ordering::Relaxed);
                if closed() {
                    self.kill_connection();
                }
            }
        }
        self.check()
    }

    pub fn connection_killed(&self) -> bool {
        self.0.connection.load(Ordering::Acquire) != 0
    }

    /// Resolves once the connection was killed: the server waits for it beside the client's bytes.
    pub async fn until_connection_killed(&self) {
        loop {
            let wake = self.0.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            if self.connection_killed() {
                return;
            }
            wake.await;
        }
    }

    /// Resolves once the statement is to end, with what it ends with.
    pub(crate) async fn ended(&self) -> Error {
        loop {
            let mut wake = std::pin::pin!(self.0.wake.notified());
            wake.as_mut().enable();
            if let Err(e) = self.check() {
                return e;
            }
            wake.await;
        }
    }

    pub(crate) fn place(&self) -> &crate::exec::place::Place {
        &self.0.place
    }

    pub(crate) fn left(&self) -> &crate::exec::many::Left {
        &self.0.left
    }

    pub(crate) fn begin(&self) {
        self.0.late.store(false, Ordering::Release);
        if self.0.query.swap(false, Ordering::AcqRel)
            && let Some(runs) = self.runs()
        {
            runs.goes_on();
        }
    }

    /// The running statement ends with 3024 after so long, unless what this returns is dropped before.
    /// The timer is for one that waits. One that computes looks at the clock itself: the timer needs a
    /// thread, and it may have the last.
    pub(crate) fn limit(&self, time: Duration) -> TimeLimit {
        self.0.deadline.store(((EPOCH.elapsed() + time).as_micros() as u64).max(1), Ordering::Release);
        let killer = self.clone();
        TimeLimit(self.clone(), tokio::spawn(async move {
            tokio::time::sleep(time).await;
            killer.0.late.store(true, Ordering::Release);
            killer.kill_query();
        }))
    }

    pub(crate) fn check(&self) -> Result<()> {
        let deadline = self.0.deadline.load(Ordering::Acquire);
        if deadline > 0 && EPOCH.elapsed().as_micros() as u64 >= deadline {
            self.0.late.store(true, Ordering::Release);
            self.0.query.store(true, Ordering::Release);
        }
        match self.0.query.load(Ordering::Acquire) {
            true if self.connection_killed() => Err(Error::new(1927, "Connection was killed")),
            true if self.0.late.load(Ordering::Acquire) => Err(Error::new(3024, "Query execution was interrupted, maximum statement execution time exceeded")),
            true => Err(interrupted()),
            false => Ok(()),
        }
    }

    pub(crate) fn waits_for(&self) -> Option<&'static str> {
        *self.0.waits_for.lock().unwrap()
    }

    /// [`Killer::guard`], and the process list says what for.
    pub(crate) async fn wait<T>(&self, what: &'static str, f: Pin<&mut (dyn Future<Output = T> + Send + '_)>) -> Result<T> {
        struct Waits<'a>(&'a Killer);
        impl Drop for Waits<'_> {
            fn drop(&mut self) {
                *self.0.0.waits_for.lock().unwrap() = None;
            }
        }
        *self.0.waits_for.lock().unwrap() = Some(what);
        let _waits = Waits(self);
        let of_its_own = match what {
            crate::MEMORY => Some(For::Memory),
            crate::TURN => Some(For::Place),
            _ => None,
        };
        match self.runs().zip(of_its_own) {
            Some((runs, what)) => runs.waits_for(what, self.guard(f)).await,
            None => self.guard(f).await,
        }
    }

    /// `f`, or 1317 as soon as the statement is killed: for waits (locks, storage, the client).
    pub(crate) async fn guard<T>(&self, f: Pin<&mut (dyn Future<Output = T> + Send + '_)>) -> Result<T> {
        let mut f = f;
        loop {
            let mut wake = std::pin::pin!(self.0.wake.notified());
            wake.as_mut().enable();
            self.check()?;
            if let Some(out) = (Guarded { f: f.as_mut(), wake }).await {
                return Ok(out);
            }
        }
    }
}

pub(crate) struct TimeLimit(Killer, tokio::task::JoinHandle<()>);

impl Drop for TimeLimit {
    fn drop(&mut self) {
        self.1.abort();
        self.0.0.deadline.store(0, Ordering::Release);
        // The next statement of the same command has its own time.
        if self.0.0.late.load(Ordering::Acquire) {
            self.0.begin();
        }
    }
}

/// A future beside a wake-up: `None` when that came first. By hand, and of no type parameter but the
/// answer: with `select!` the compiler can't see that a session's future is `Send`.
struct Guarded<'a, 'f, T> {
    f: Pin<&'a mut (dyn Future<Output = T> + Send + 'f)>,
    wake: Pin<&'a mut Notified<'f>>,
}

impl<T> Future for Guarded<'_, '_, T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        if let Poll::Ready(out) = self.f.as_mut().poll(cx) {
            return Poll::Ready(Some(out));
        }
        self.wake.as_mut().poll(cx).map(|()| None)
    }
}

pub(crate) fn interrupted() -> Error {
    Error::new(1317, "Query execution was interrupted")
}

/// Why a session can't sleep: it holds something only the loaded database can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Awake {
    Transaction,
    TemporaryTable,
    UserLock,
    LockTables,
    /// What sleeps doesn't say of which type a user variable is: of one that was set to NULL, or that a prepared statement takes as what
    /// it was at PREPARE.
    VariableType,
}

/// A session with its database unloaded: everything the connection must find again. Small (what a
/// client set, and its prepared statements' texts), and `serde` makes it bytes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asleep {
    pub login: Login,
    /// The roles that were active.
    #[serde(default)]
    pub(crate) roles: std::collections::BTreeSet<crate::access::account::Who>,
    pub(crate) database: Option<String>,
    /// Session variables that differ from the global ones, as SQL text values.
    pub(crate) variables: BTreeMap<String, Option<String>>,
    pub(crate) user_variables: Vec<(String, StoredVariable)>,
    /// By id: the text, and the name `PREPARE` gave.
    pub(crate) prepared: Vec<(u32, Option<String>, String)>,
    pub(crate) next_statement: u32,
    /// BEGIN was said, and nothing since; and what SET TRANSACTION said of the next one.
    #[serde(default)]
    pub(crate) begun: bool,
    #[serde(default)]
    pub(crate) read_only: bool,
    #[serde(default)]
    pub(crate) next: (Option<String>, Option<bool>),
    #[serde(default)]
    pub(crate) lost: bool,
    #[serde(default)]
    pub(crate) counts: crate::status::Counts,
    pub(crate) last_insert_id: u64,
    pub(crate) found_rows: u64,
    pub(crate) row_count: i64,
}

/// A user variable's value as text, and what makes it that value again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum StoredVariable {
    Null,
    Int(i64),
    Unsigned(u64),
    Double(f64),
    Decimal(String),
    Text {
        #[serde(with = "compact")]
        bytes: Vec<u8>,
        collation: u16,
    },
    /// NULL in a variable that had a value like this one: it has its type still. (Version 2, which this release reads and doesn't write yet:
    /// [`Awake::VariableType`].)
    NullOf(Box<StoredVariable>),
}

/// Bytes in JSON, at most twice as long there: text as it is behind a `t`, anything else as base64
/// behind a `b`.
mod compact {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    use std::borrow::Cow;

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        // JSON writes six characters for most control characters.
        let plain = |b: &u8| *b >= b' ' || matches!(b, b'\n' | b'\r' | b'\t');
        match std::str::from_utf8(bytes) {
            Ok(text) if bytes.iter().all(plain) => s.serialize_str(&format!("t{text}")),
            _ => s.serialize_str(&format!("b{}", STANDARD.encode(bytes))),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = Cow::<str>::deserialize(d)?;
        match s.split_at_checked(1) {
            Some(("t", text)) => Ok(text.as_bytes().to_vec()),
            Some(("b", rest)) => STANDARD.decode(rest).map_err(D::Error::custom),
            _ => Err(D::Error::custom("a variable's bytes")),
        }
    }

    #[test]
    fn any_bytes_come_back() {
        for bytes in [&b""[..], b"text \"quoted\"\n", "é😀".as_bytes(), &[0, 1, 255], &[0; 1000]] {
            let v = super::StoredVariable::Text { bytes: bytes.to_vec(), collation: 255 };
            let json = serde_json::to_string(&v).unwrap();
            assert!(json.len() < 2 * bytes.len() + 60, "{json}");
            assert_eq!(serde_json::from_str::<super::StoredVariable>(&json).unwrap(), v);
        }
    }
}

impl Asleep {
    /// The database it was in, for [`Process::asleep`](crate::Process::asleep).
    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// An error if it can't go on here with all it had: a newer release may have put it to sleep, on another node. For
    /// whoever may still leave it there.
    pub fn fits(&self) -> Result<()> {
        crate::vars::Vars::from_stored(self.variables.clone()).map(drop)
    }

    /// About how much memory it takes: a server with a limit for sleepers reads it.
    pub fn size(&self) -> usize {
        let text = |s: &Option<String>| s.as_ref().map_or(0, |s| s.len());
        size_of::<Self>()
            + self.login.user.len() + self.login.host.len()
            + self.login.attributes.iter().map(|(k, v)| k.len() + v.len() + 64).sum::<usize>()
            + text(&self.database)
            + self.variables.iter().map(|(k, v)| k.len() + text(v) + 64).sum::<usize>()
            + self.user_variables.iter().map(|(k, v)| {
                k.len() + 64 + match v {
                    StoredVariable::Text { bytes, .. } => bytes.len(),
                    StoredVariable::Decimal(s) => s.len(),
                    StoredVariable::NullOf(_) => size_of::<StoredVariable>(),
                    _ => 0,
                }
            }).sum::<usize>()
            + self.prepared.iter().map(|(_, n, t)| text(n) + t.len() + 64).sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_kill_ends_a_wait_and_the_next_statement_runs() {
        let k = Killer::default();
        let k2 = k.clone();
        let waiting = tokio::spawn(async move { k2.guard(std::pin::pin!(std::future::pending::<()>())).await });
        tokio::task::yield_now().await;
        k.kill_query();
        assert_eq!(waiting.await.unwrap().unwrap_err().code, 1317);
        assert!(!k.connection_killed());
        k.begin();
        assert_eq!(k.guard(std::pin::pin!(async { 7 })).await.unwrap(), 7);
        k.kill_connection();
        k.until_connection_killed().await;
        assert_eq!(k.check().unwrap_err().code, 1927);
    }
}
