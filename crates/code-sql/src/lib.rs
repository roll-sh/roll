//! roll code's metadata database: one API over SQLite (a single node) and Postgres (a cluster).
//!
//! SQL is written in SQLite's dialect and translated for Postgres ([`translate`]); schemas too,
//! so both backends come from one definition.
//!
//! - [`Db::read`] runs statements in autocommit mode, each seeing the latest commit, like
//!   SQLite's readers.
//! - [`Db::write`] runs a closure in one transaction. On SQLite it holds the single writer;
//!   on Postgres it's `SERIALIZABLE` and **re-run** when Postgres reports a serialization
//!   failure or a deadlock, or the connection drops before the commit. So the closure must
//!   only touch the database (no side effects outside it), and code keeps the guarantees it had
//!   with one writer: read-then-write inside a closure is atomic.
//! - A hot row many writers update (a counter, a chain's head) can starve a serializable write
//!   that keeps losing to them: [`Conn::claim`] queues them on a lock instead, and a write that
//!   lost once runs its next attempt holding it.
//! - A write is durable when `write` returns: Postgres commits synchronously, and SQLite group-
//!   commits an fsync of the WAL after the transaction, outside the writer's lock
//!   (`durable.rs`). If the connection drops during `COMMIT`, the pool asks Postgres on another
//!   connection what became of the transaction (`pg_xact_status`; its id comes back with
//!   `BEGIN`): committed is success, aborted is re-run. Only if Postgres can't be reached to
//!   find out (about 15 s) is it [`Error::CommitUnknown`], and the caller must look before
//!   retrying.
//! - Connections that die (a Postgres restart or failover, a killed backend) are replaced, and
//!   reads and uncommitted writes re-run, backing off for up to about 10 s. Idle connections
//!   opened before one was found dead are dropped rather than reused.
//!
//! - A read-only handle ([`Db::connect_read_only`], a read region's replica) refuses every write
//!   with [`Error::ReadOnly`] before it touches the database; schema changes are the home's.
//!
//! The API is synchronous and callable from any thread, async tasks included (as rusqlite
//! was). Postgres connections are driven by a runtime of their own, so a caller blocking on one
//! never stalls the runtime that called it.

pub mod batch;
mod durable;
pub mod group;
mod pg;
mod sqlite;
pub mod translate;
mod away;
mod value;

pub use away::{Patience, away_so_far, set_patience};
pub use pg::{ConnectionLimit, Ended, Opened, Turns, blocking, ended_so_far, ends_alone, in_recovery, in_turn, limit_connections, lock, longest_waits, opened_so_far, pg_config, read_only_server, set_each, started, starting};
pub use sqlite::uncounted_allocations;
pub use value::{FromValue, Params, ToValue, Value, ValueRef};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("query returned no rows")]
    NoRows,
    /// A value couldn't be converted to or from a column or parameter.
    #[error("{0}")]
    Conversion(String),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("{}", pg::describe(.0))]
    Postgres(#[from] tokio_postgres::Error),
    /// The connection was lost while committing: the transaction may or may not have happened.
    #[error("the database connection was lost while committing; the write may or may not have happened: {0}")]
    CommitUnknown(String),
    #[error("timed out after {0:?} waiting for a database connection")]
    PoolTimeout(Duration),
    /// The database doesn't answer just now, or too many wait for it: nothing of this call was written ([`Patience`]).
    #[error("{0}")]
    Unavailable(String),
    /// A write on a read-only handle (a read region's replica): nothing ran. What's written goes
    /// to the home.
    #[error("this database is a read-only replica: {0}")]
    ReadOnly(String),
    /// A value that the database can't hold, whoever sends it: what's wrong with it, in words for whoever did. Nothing was
    /// written, and trying again changes nothing ([`Error::callers_mistake`]).
    #[error("{0}")]
    Unfit(&'static str),
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// The database couldn't be asked: whoever asked may try again in a few seconds, and nothing else is wrong. (After
    /// [`Error::CommitUnknown`] they look first.)
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Error::Unavailable(_) | Error::PoolTimeout(_))
    }

    /// The caller sent something that can't be stored, nor looked for: a 400 with these words. (Only Postgres
    /// refuses it: SQLite's text can hold a NUL.) A lookup by what a caller sent may take it for unknown ([`OptionalExtension::known`]).
    pub fn callers_mistake(&self) -> Option<&'static str> {
        if let Error::Unfit(why) = self { Some(why) } else { None }
    }

    /// The SQLSTATE (Postgres) of a database error.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Postgres(e) => e.code().map(|c| c.code()),
            _ => None,
        }
    }

    /// A unique or primary-key constraint was violated.
    pub fn is_unique_violation(&self) -> bool {
        match self {
            Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => {
                e.code == rusqlite::ErrorCode::ConstraintViolation
                    && matches!(e.extended_code, rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY)
            }
            Error::Postgres(_) => self.code() == Some("23505"),
            _ => false,
        }
    }

    /// Any constraint (unique, not null, check, foreign key) was violated.
    pub fn is_constraint_violation(&self) -> bool {
        match self {
            Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => e.code == rusqlite::ErrorCode::ConstraintViolation,
            Error::Postgres(_) => self.code().is_some_and(|c| c.starts_with("23")),
            _ => false,
        }
    }
}

impl Error {
    /// The database answered, and refused a statement or a value: nothing was written, and the
    /// same write without it may go through. Not a lost connection, a wait that ran out, or a
    /// conflict that outlasted its retries.
    pub(crate) fn is_statement(&self) -> bool {
        match self {
            Error::Postgres(_) => self.code().is_some_and(|c| !["08", "40", "53", "57", "58"].iter().any(|class| c.starts_with(class))),
            Error::Sqlite(rusqlite::Error::SqliteFailure(e, _)) => e.code == rusqlite::ErrorCode::ConstraintViolation || e.code == rusqlite::ErrorCode::Unknown,
            Error::Sqlite(_) | Error::NoRows | Error::Conversion(_) | Error::Unfit(_) | Error::Other(_) => true,
            Error::CommitUnknown(_) | Error::PoolTimeout(_) | Error::Unavailable(_) | Error::ReadOnly(_) => false,
        }
    }

    /// The same error, for another caller of the write it ended.
    pub(crate) fn again(&self) -> Error {
        match self {
            Error::CommitUnknown(s) => Error::CommitUnknown(s.clone()),
            Error::PoolTimeout(d) => Error::PoolTimeout(*d),
            Error::Unavailable(s) => Error::Unavailable(s.clone()),
            Error::ReadOnly(s) => Error::ReadOnly(s.clone()),
            Error::Unfit(why) => Error::Unfit(why),
            e => Error::Other(e.to_string()),
        }
    }
}

/// Whether that is why `e` came to be ([`Error::is_unavailable`]).
pub fn unavailable(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<Error>().is_some_and(Error::is_unavailable))
}

/// The same of [`Error::callers_mistake`].
pub fn callers_mistake(e: &anyhow::Error) -> Option<&'static str> {
    e.chain().find_map(|c| c.downcast_ref::<Error>()?.callers_mistake())
}

/// `query_row(…).optional()`: no row is `None`, not an error.
pub trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>>;
    /// The same of a lookup by an id that somebody without a credential sent: one that no id can be is unknown like any other,
    /// and gets the same answer. Not inside a [`Db::write`], which has failed by then: of its answer.
    fn known(self) -> Result<Option<T>>;
}

impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(Error::NoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn known(self) -> Result<Option<T>> {
        match self.optional() {
            Err(Error::Unfit(_)) => Ok(None),
            r => r,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Sqlite,
    Postgres,
}

/// Isolation of a write on Postgres. SQLite always has one writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// The default: as if writes ran one at a time, re-run on conflicts.
    Serializable,
    /// For writes whose correctness rests on their own compare-and-swap (the lander's ref
    /// update), so unrelated readers can't make them retry.
    ReadCommitted,
}

/// Where a database lives.
#[derive(Clone, Debug)]
pub enum Target {
    Sqlite(PathBuf),
    /// A Postgres URL and the schema (namespace) the tables go in.
    Postgres { url: String, schema: String },
}

#[derive(Clone, Debug)]
pub struct SqliteOptions {
    /// Reader connections; reads don't queue behind the writer.
    pub readers: usize,
    /// Page cache of the writer, in KiB.
    pub cache_kib: i64,
}

impl Default for SqliteOptions {
    fn default() -> Self {
        SqliteOptions { readers: 4, cache_kib: 16 << 10 }
    }
}

#[derive(Clone, Debug)]
pub struct PgOptions {
    /// Connections this pool opens at most.
    pub max_connections: usize,
    /// CA certificates (PEM) to trust besides the system's, e.g. RDS's bundle.
    pub ca: Option<PathBuf>,
    /// Longest a statement may run before Postgres cancels it.
    pub statement_timeout: Duration,
    /// Longest a write may do something else between two of its statements before Postgres ends its session. (Some ask others
    /// meanwhile, who may have to wait for a connection and then for an answer.)
    pub silent_within: Duration,
    /// Longest a caller waits for a free connection.
    pub acquire_timeout: Duration,
    /// How long one waits for a server that says nothing.
    pub patience: Patience,
    /// For so long after it was opened a connection goes from one pool to another ([`limit_connections`]). What Postgres keeps for it
    /// grows with each schema that it has seen.
    pub hands_on_for: Duration,
}

impl Default for PgOptions {
    fn default() -> Self {
        PgOptions { max_connections: 16, ca: None, statement_timeout: Duration::from_secs(60), silent_within: Duration::from_secs(120), acquire_timeout: Duration::from_secs(30), patience: away::patience(), hands_on_for: Duration::from_secs(20 * 60) }
    }
}

/// A database: a pool of connections. Cheap to clone.
#[derive(Clone)]
pub struct Db(Arc<Inner>, Option<Arc<ReadOnly>>);

/// A read-only handle's own state: wake-ups that never fire (a replica takes no `LISTEN`, and
/// nothing is written here to wake anyone).
struct ReadOnly {
    quiet: tokio::sync::watch::Sender<u64>,
}

impl ReadOnly {
    fn new() -> Option<Arc<ReadOnly>> {
        Some(Arc::new(ReadOnly { quiet: tokio::sync::watch::channel(0).0 }))
    }
}

enum Inner {
    Sqlite(Arc<sqlite::Sqlite>),
    Pg(pg::Pool),
}

/// The environment variable that points tests at Postgres instead of SQLite (see
/// [`Db::open_or_test`]). Never set in production: there the URL is configured explicitly.
pub const TEST_DATABASE_ENV: &str = "ROLL_CODE_TEST_DATABASE";

impl Db {
    pub fn open(target: &Target) -> Result<Db> {
        match target {
            Target::Sqlite(path) => Db::open_sqlite(path, SqliteOptions::default()),
            Target::Postgres { url, schema } => Db::connect(url, schema, PgOptions::default()),
        }
    }

    pub fn open_sqlite(path: &Path, opts: SqliteOptions) -> Result<Db> {
        Ok(Db(Arc::new(Inner::Sqlite(sqlite::Sqlite::open(path, &opts)?)), None))
    }

    /// A SQLite file opened read-only: a frozen replica in tests (a copy taken with SQLite's
    /// backup API). Writes refuse as [`Db::connect_read_only`]'s do.
    pub fn open_sqlite_read_only(path: &Path, opts: SqliteOptions) -> Result<Db> {
        Ok(Db(Arc::new(Inner::Sqlite(sqlite::Sqlite::open(path, &opts)?)), ReadOnly::new()))
    }

    /// Connect to Postgres (`postgres://user:pass@host:5432/db?sslmode=require`) and create
    /// `schema` if it doesn't exist. Connections are opened as they're needed. Read-only when
    /// the process said so of this server ([`read_only_server`]).
    pub fn connect(url: &str, schema: &str, opts: PgOptions) -> Result<Db> {
        match pg::is_read_only_server(url) {
            true => Db::connect_read_only(url, schema, opts),
            false => Ok(Db(Arc::new(Inner::Pg(pg::Pool::connect(url, schema, opts, false, false)?)), None)),
        }
    }

    /// A read region's handle on its replica (docs/secrets/multi-region.md, 4.1): every session
    /// is `default_transaction_read_only`, the schema is neither created nor migrated here, and
    /// [`Db::write`] refuses before it takes a connection ([`Error::ReadOnly`]).
    pub fn connect_read_only(url: &str, schema: &str, opts: PgOptions) -> Result<Db> {
        Ok(Db(Arc::new(Inner::Pg(pg::Pool::connect(url, schema, opts, false, true)?)), ReadOnly::new()))
    }

    /// The cluster's membership and lease pool. When this server has a
    /// connection limit, reserve one session inside it for this pool alone.
    pub fn connect_membership(url: &str, schema: &str, opts: PgOptions) -> Result<Db> {
        Ok(Db(Arc::new(Inner::Pg(pg::Pool::connect(url, schema, opts, true, false)?)), None))
    }

    /// Whether writes refuse here (a read region's replica).
    pub fn is_read_only(&self) -> bool {
        self.1.is_some()
    }

    /// [`Error::ReadOnly`] on a read-only handle, before anything runs.
    fn writable(&self, what: &str) -> Result<()> {
        match &self.1 {
            Some(_) => Err(Error::ReadOnly(format!("{what} goes to the home region"))),
            None => Ok(()),
        }
    }

    /// `target` unless [`TEST_DATABASE_ENV`] names a Postgres URL and `target` is SQLite: then
    /// a fresh schema there, named after `name` and a random suffix. This is how the test suites
    /// run against Postgres unchanged. The schema's name is kept next to the SQLite path
    /// (`<path>.pg-schema`), so opening the same path again (a restart in a test) finds the
    /// same data.
    pub fn open_or_test(target: &Target, name: &str) -> Result<Db> {
        let opts = || PgOptions { max_connections: 8, ..PgOptions::default() };
        match (target, std::env::var(TEST_DATABASE_ENV)) {
            (Target::Sqlite(path), Ok(url)) if !url.is_empty() => {
                let mut marker = path.as_os_str().to_owned();
                marker.push(".pg-schema");
                let marker = PathBuf::from(marker);
                if let Ok(schema) = std::fs::read_to_string(&marker) {
                    return Db::connect(&url, schema.trim(), opts());
                }
                let schema = format!("t_{}_{name}", random_suffix());
                let db = Db::connect(&url, &schema, opts())?;
                if let Some(dir) = marker.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| Error::Other(format!("{}: {e}", dir.display())))?;
                }
                std::fs::write(&marker, &schema).map_err(|e| Error::Other(format!("{}: {e}", marker.display())))?;
                Ok(db)
            }
            _ => Db::open(target),
        }
    }

    pub fn backend(&self) -> Backend {
        match &*self.0 {
            Inner::Sqlite(_) => Backend::Sqlite,
            Inner::Pg(_) => Backend::Postgres,
        }
    }

    /// Run reads. Each statement sees the latest commit (no snapshot across statements).
    /// Re-run on Postgres if the connection drops.
    pub fn read<T, E: From<Error>>(&self, mut f: impl FnMut(&Conn<'_>) -> Result<T, E>) -> Result<T, E> {
        match &*self.0 {
            Inner::Sqlite(s) => s.read(|c| f(&Conn(ConnRef::Sqlite(c), None))),
            Inner::Pg(p) => p.read(|c| f(&Conn(ConnRef::Pg(c), None))),
        }
    }

    /// Run `f` in one serializable write transaction; durable when this returns. `f` may run
    /// more than once on Postgres (see the module docs), so it must only touch the database.
    pub fn write<T, E: From<Error>>(&self, f: impl FnMut(&Conn<'_>) -> Result<T, E>) -> Result<T, E> {
        self.write_with(Isolation::Serializable, f)
    }

    pub fn write_with<T, E: From<Error>>(&self, iso: Isolation, mut f: impl FnMut(&Conn<'_>) -> Result<T, E>) -> Result<T, E> {
        self.writable("a write")?;
        match &*self.0 {
            Inner::Sqlite(s) => s.with_wakes(|wakes| s.write(true, |c| f(&Conn(ConnRef::Sqlite(c), Some(wakes))))),
            Inner::Pg(p) => p.write(iso, |c| f(&Conn(ConnRef::Pg(c), Some(&c.wakes)))),
        }
    }

    /// [`Db::write`] without waiting for durability on SQLite (bulk work that calls
    /// [`Db::sync`] at the end). The same as `write` on Postgres.
    /// [`Db::write`], then what it overwrote erased from the file (SQLite: `secure_delete` during
    /// it, the WAL checkpointed and truncated after). For rewriting values that must not linger;
    /// on Postgres an ordinary write: the old row versions stay as dead tuples until (auto)vacuum
    /// reuses their pages.
    pub fn write_erasing<T, E: From<Error>>(&self, mut f: impl FnMut(&Conn<'_>) -> Result<T, E>) -> Result<T, E> {
        self.writable("a write")?;
        match &*self.0 {
            Inner::Sqlite(s) => s.with_wakes(|wakes| s.write_erasing(|c| f(&Conn(ConnRef::Sqlite(c), Some(wakes))))),
            Inner::Pg(p) => p.write(Isolation::Serializable, |c| f(&Conn(ConnRef::Pg(c), Some(&c.wakes)))),
        }
    }

    pub fn write_unsynced<T, E: From<Error>>(&self, mut f: impl FnMut(&Conn<'_>) -> Result<T, E>) -> Result<T, E> {
        self.writable("a write")?;
        match &*self.0 {
            Inner::Sqlite(s) => s.with_wakes(|wakes| s.write(false, |c| f(&Conn(ConnRef::Sqlite(c), Some(wakes))))),
            Inner::Pg(p) => p.write(Isolation::Serializable, |c| f(&Conn(ConnRef::Pg(c), Some(&c.wakes)))),
        }
    }

    /// Make every write committed so far durable (a no-op on Postgres).
    pub fn sync(&self) -> Result<()> {
        match &*self.0 {
            Inner::Sqlite(s) => s.sync(),
            Inner::Pg(_) => Ok(()),
        }
    }

    /// WAL syncs that reached the disk so far (SQLite; tests).
    pub fn syncs(&self) -> u64 {
        match &*self.0 {
            Inner::Sqlite(s) => s.wal.synced(),
            Inner::Pg(_) => 0,
        }
    }

    /// Reads ([`Db::read`]) so far (SQLite; tests).
    pub fn reads(&self) -> u64 {
        match &*self.0 {
            Inner::Sqlite(s) => s.reads.load(std::sync::atomic::Ordering::Relaxed),
            Inner::Pg(_) => 0,
        }
    }

    /// As [`Db::execute`], waking listeners only when the statement changed rows.
    pub fn execute_waking(&self, channel: &'static str, sql: &str, params: impl Params) -> Result<usize> {
        self.write(|c| {
            let n = c.execute(sql, &params)?;
            if n > 0 {
                c.wake(channel);
            }
            Ok(n)
        })
    }

    /// One statement in its own write transaction.
    pub fn execute(&self, sql: &str, params: impl Params) -> Result<usize> {
        let values: Vec<Value> = params.values()?.iter().map(|v| v.to_owned()).collect();
        self.write(|c| c.execute(sql, values.as_slice()))
    }

    pub fn query_row<T>(&self, sql: &str, params: impl Params, mut f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<T> {
        self.read(|c| c.query_row(sql, &params, &mut f))
    }

    pub fn query<T>(&self, sql: &str, params: impl Params, mut f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<Vec<T>> {
        self.read(|c| c.query(sql, &params, &mut f))
    }

    /// Create the tables and indexes of a SQLite schema (translated for Postgres) if they
    /// don't exist. On Postgres, every node may run this at once: it runs in one transaction
    /// under an advisory lock. Nothing on a read-only handle: a replica's schema is the home's,
    /// and its DDL arrives with the rest (a home not yet migrated shows in [`Db::migrate`] and
    /// [`Db::add_column`], which check).
    pub fn ensure_schema(&self, ddl: &str) -> Result<()> {
        if self.is_read_only() {
            return Ok(());
        }
        match &*self.0 {
            Inner::Sqlite(s) => s.write(true, |c| c.execute_batch(ddl).map_err(Error::from)),
            Inner::Pg(p) => p.ensure_schema(&translate::pg_ddl(ddl)?),
        }
    }

    /// Run `f` once per database for `name` (a migration), recording that it ran. Postgres runs
    /// it under the same lock as [`Db::ensure_schema`].
    pub fn migrate(&self, name: &str, mut f: impl FnMut(&Conn<'_>) -> Result<()>) -> Result<()> {
        const TABLE: &str = "CREATE TABLE IF NOT EXISTS code_migrations (name TEXT PRIMARY KEY, at INTEGER NOT NULL)";
        // A replica only checks the home ran it: a node newer than its home doesn't serve.
        if self.is_read_only() {
            let ran = self.read(|c| c.query_row("SELECT 1 FROM code_migrations WHERE name = ?", [name], |_| Ok(())).optional())?;
            return ran.map(drop).ok_or_else(|| Error::ReadOnly(format!("the home hasn't run the migration {name} yet")));
        }
        self.ensure_schema(TABLE)?;
        let mut run = |c: &Conn<'_>| -> Result<()> {
            if c.query_row("SELECT 1 FROM code_migrations WHERE name = ?", [name], |_| Ok(())).optional()?.is_some() {
                return Ok(());
            }
            f(c)?;
            c.execute("INSERT INTO code_migrations (name, at) VALUES (?, ?)", params![name, now_ms()])?;
            Ok(())
        };
        match &*self.0 {
            Inner::Sqlite(s) => s.with_wakes(|wakes| s.write(true, |c| run(&Conn(ConnRef::Sqlite(c), Some(wakes))))),
            Inner::Pg(p) => p.locked(|c| run(&Conn(ConnRef::Pg(c), Some(&c.wakes)))),
        }
    }

    /// Whether `table` has `column`.
    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        self.read(|c| c.has_column(table, column))
    }

    /// Add `column` (declared as in SQLite, e.g. `INTEGER NOT NULL DEFAULT 0`) to `table` unless
    /// it's there.
    pub fn add_column(&self, table: &str, column: &str, decl: &str) -> Result<()> {
        if self.has_column(table, column)? {
            return Ok(());
        }
        self.writable(&format!("adding {table}.{column} (the home hasn't yet)"))?;
        match &*self.0 {
            // Checked again under the writer's lock: another thread may have just added it.
            Inner::Sqlite(s) => s.write(true, |c| {
                let conn = Conn(ConnRef::Sqlite(c), None);
                if !conn.has_column(table, column)? {
                    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
                }
                Ok(())
            }),
            Inner::Pg(p) => {
                // A SQLite column can be a Postgres keyword (apps' `freeze`).
                let column = pg::quote_ident(column);
                let decl = translate::pg_ddl(&format!("CREATE TABLE x ({column} {decl}) WITHOUT ROWID"))?.remove(0);
                let decl = decl.trim_start_matches("CREATE TABLE x (").trim_end_matches(')');
                p.ensure_schema(&[format!("ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {decl}")])
            }
        }
    }

    /// The database's clock, in milliseconds since the epoch: one clock for every node.
    pub fn now_ms(&self) -> Result<i64> {
        match &*self.0 {
            Inner::Sqlite(_) => Ok(now_ms()),
            Inner::Pg(p) => p.read(|c| {
                Conn(ConnRef::Pg(c), None).query_row("SELECT CAST(EXTRACT(EPOCH FROM clock_timestamp()) * 1000 AS BIGINT)", (), |r| r.get(0))
            }),
        }
    }

    /// The Postgres schema, if this is Postgres.
    pub fn pg_schema(&self) -> Option<&str> {
        match &*self.0 {
            Inner::Pg(p) => Some(p.schema()),
            Inner::Sqlite(_) => None,
        }
    }

    /// A wake-up for notifications on `channel`: notified on each one. On Postgres, for
    /// `NOTIFY channel` from any connection (and after the listening connection is
    /// re-established: anything may have been missed meanwhile). On SQLite, for
    /// [`Db::notify_after_commit`] on this file in this process. Wake-ups are
    /// hints: readers must also poll.
    pub fn listen(&self, channel: &str) -> Option<tokio::sync::watch::Receiver<u64>> {
        if let Some(r) = &self.1 {
            return Some(r.quiet.subscribe());
        }
        match &*self.0 {
            Inner::Pg(p) => Some(p.listen(channel)),
            Inner::Sqlite(s) => Some(s.listen(channel)),
        }
    }

    /// Subscribe before reading the queue, so a change during the read stays pending.
    pub fn worker(&self, channel: &str) -> Worker {
        if let Some(r) = &self.1 {
            return Worker(r.quiet.subscribe());
        }
        Worker(match &*self.0 {
            Inner::Pg(p) => p.worker(channel),
            Inner::Sqlite(s) => s.listen(channel),
        })
    }

    /// After a write committed: wake SQLite listeners of `channel` in this process. Postgres
    /// needs no call (send `SELECT pg_notify(channel, '')` inside the transaction: it's delivered
    /// at the commit); this does nothing there.
    pub fn notify_after_commit(&self, channel: &str) {
        if let Inner::Sqlite(s) = &*self.0 {
            s.notify(channel);
        }
    }
}

/// Wall-clock milliseconds since the epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn random_suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

type Wakes = std::cell::RefCell<Vec<&'static str>>;

/// A connection, inside [`Db::read`] or a [`Db::write`] transaction.
pub struct Conn<'a>(ConnRef<'a>, Option<&'a Wakes>);

enum ConnRef<'a> {
    Sqlite(&'a rusqlite::Connection),
    Pg(&'a pg::PgConn),
}

impl Conn<'_> {
    /// Queue a hint for [`Db::worker`] on this schema. Rollback and serialization retries discard it.
    /// The listener must always re-read durable work, including on its safety timer.
    pub fn wake(&self, channel: &'static str) {
        let mut channels = self.1.expect("wake requires a write transaction").borrow_mut();
        if !channels.contains(&channel) {
            channels.push(channel);
        }
    }

    /// Serialize this write with every other write that claims `key` (on Postgres; SQLite has
    /// one writer). A read-committed write takes the key's lock at once: claim first, before
    /// the rows it guards. A serializable write runs optimistically, and if it loses a conflict,
    /// its next attempt holds the lock from before its snapshot, so claimers can't commit under
    /// it and it gets a clean run. For one hot row many writers update: they queue rather than
    /// re-run over and over.
    pub fn claim(&self, key: &str) -> Result<()> {
        match self.0 {
            ConnRef::Sqlite(_) => Ok(()),
            ConnRef::Pg(c) => c.claim(key),
        }
    }

    pub fn backend(&self) -> Backend {
        match self.0 {
            ConnRef::Sqlite(_) => Backend::Sqlite,
            ConnRef::Pg(_) => Backend::Postgres,
        }
    }

    pub fn execute(&self, sql: &str, params: impl Params) -> Result<usize> {
        let values = params.values()?;
        match self.0 {
            ConnRef::Sqlite(c) => sqlite::execute(c, sql, &values),
            ConnRef::Pg(c) => c.execute(sql, &values).map(|n| n as usize),
        }
    }

    /// The same statement once per parameter list. Pipelined on Postgres (one round trip for
    /// the lot); returns the rows changed in total.
    pub fn execute_many<P: Params>(&self, sql: &str, rows: impl IntoIterator<Item = P>) -> Result<usize> {
        let rows: Vec<P> = rows.into_iter().collect();
        let values: Vec<Vec<ValueRef<'_>>> = rows.iter().map(|p| p.values()).collect::<Result<_>>()?;
        match self.0 {
            ConnRef::Sqlite(c) => {
                let mut n = 0;
                for v in &values {
                    n += sqlite::execute(c, sql, v)?;
                }
                Ok(n)
            }
            ConnRef::Pg(c) => c.execute_many(sql, &values).map(|n| n as usize),
        }
    }

    /// Several statements, each run once per parameter list, in order: [`Conn::execute_many`]
    /// across statements, one round trip for the lot on Postgres. Returns the rows each
    /// statement changed. Meant for the inserts of a [`Db::write`] (a stale cached plan re-runs
    /// the transaction, as for any statement there).
    pub fn execute_pipeline(&self, steps: &[(&str, Vec<Vec<ValueRef<'_>>>)]) -> Result<Vec<usize>> {
        match self.0 {
            ConnRef::Sqlite(c) => steps
                .iter()
                .map(|(sql, rows)| {
                    let mut n = 0;
                    for v in rows {
                        n += sqlite::execute(c, sql, v)?;
                    }
                    Ok(n)
                })
                .collect(),
            ConnRef::Pg(c) => c.execute_pipeline(steps).map(|v| v.into_iter().map(|n| n as usize).collect()),
        }
    }

    /// Statements without parameters, `;`-separated (schema changes).
    pub fn execute_batch(&self, sql: &str) -> Result<()> {
        match self.0 {
            ConnRef::Sqlite(c) => Ok(c.execute_batch(sql)?),
            ConnRef::Pg(c) => c.batch(&translate::pg_sql(sql)?),
        }
    }

    /// The first row, mapped; [`Error::NoRows`] if there is none (see [`OptionalExtension`]).
    pub fn query_row<T>(&self, sql: &str, params: impl Params, mut f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<T> {
        let values = params.values()?;
        match self.0 {
            ConnRef::Sqlite(c) => sqlite::query_row(c, sql, &values, &mut f),
            ConnRef::Pg(c) => {
                let rows = c.query(sql, &values)?;
                match rows.first() {
                    Some(r) => f(&Row(RowRef::Pg(r))),
                    None => Err(Error::NoRows),
                }
            }
        }
    }

    /// Every row, mapped.
    pub fn query<T>(&self, sql: &str, params: impl Params, mut f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<Vec<T>> {
        let values = params.values()?;
        match self.0 {
            ConnRef::Sqlite(c) => sqlite::query(c, sql, &values, &mut f),
            ConnRef::Pg(c) => c.query(sql, &values)?.iter().map(|r| f(&Row(RowRef::Pg(r)))).collect(),
        }
    }

    /// A statement to run several times. Both backends cache prepared statements, so this is
    /// just a handle.
    pub fn prepare<'s>(&'s self, sql: &'s str) -> Result<Stmt<'s>> {
        Ok(Stmt { conn: self, sql })
    }

    pub fn prepare_cached<'s>(&'s self, sql: &'s str) -> Result<Stmt<'s>> {
        self.prepare(sql)
    }

    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let sql = match self.0 {
            ConnRef::Sqlite(_) => "SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?",
            ConnRef::Pg(_) => {
                "SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = ? AND column_name = ?"
            }
        };
        Ok(self.query_row(sql, [table, column], |r| r.get::<_, i64>(0))? > 0)
    }
}

/// A prepared statement (see [`Conn::prepare`]).
pub struct Stmt<'s> {
    conn: &'s Conn<'s>,
    sql: &'s str,
}

impl Stmt<'_> {
    pub fn execute(&mut self, params: impl Params) -> Result<usize> {
        self.conn.execute(self.sql, params)
    }

    pub fn query_row<T>(&mut self, params: impl Params, f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<T> {
        self.conn.query_row(self.sql, params, f)
    }

    /// Every row, mapped (collected eagerly).
    pub fn query_map<T>(&mut self, params: impl Params, mut f: impl FnMut(&Row<'_>) -> Result<T>) -> Result<std::vec::IntoIter<Result<T>>> {
        let mut out = Vec::new();
        self.conn.query(self.sql, params, |r| {
            out.push(f(r));
            Ok(())
        })?;
        Ok(out.into_iter())
    }

    pub fn exists(&mut self, params: impl Params) -> Result<bool> {
        self.conn.query_row(self.sql, params, |_| Ok(())).optional().map(|r| r.is_some())
    }
}

/// A result row.
pub struct Row<'a>(RowRef<'a>);

enum RowRef<'a> {
    Sqlite(&'a rusqlite::Row<'a>),
    Pg(&'a tokio_postgres::Row),
}

/// A column index (rusqlite's `get::<_, T>(i)` shape).
pub trait RowIndex {
    fn index(&self) -> usize;
}

impl RowIndex for usize {
    fn index(&self) -> usize {
        *self
    }
}

impl Row<'_> {
    pub fn get<I: RowIndex, T: FromValue>(&self, idx: I) -> Result<T> {
        let i = idx.index();
        let r = match &self.0 {
            RowRef::Sqlite(r) => sqlite::column(r, i, T::from_value),
            RowRef::Pg(r) => pg::column(r, i, T::from_value),
        };
        r.map_err(|e| match e {
            Error::Conversion(m) => Error::Conversion(format!("column {i}: {m}")),
            e => e,
        })
    }
}

/// A durable queue's wake-up hint, coalescing any burst of writes into one read.
pub struct Worker(tokio::sync::watch::Receiver<u64>);

impl Worker {
    pub const SAFETY: std::time::Duration = std::time::Duration::from_secs(45);

    pub async fn wait(&mut self, delay: std::time::Duration) {
        let delay = delay.min(Self::SAFETY);
        if let Ok(Err(_)) = tokio::time::timeout(delay, self.0.changed()).await {
            tokio::time::sleep(delay).await;
        }
    }

    /// Bound retries for work that's already due but couldn't be claimed.
    pub fn delay(next: Option<i64>, now: i64) -> std::time::Duration {
        let Some(at) = next else { return Self::SAFETY };
        let millis = at.saturating_sub(now).max(250) as u64;
        std::time::Duration::from_millis(millis).min(Self::SAFETY)
    }
}

#[cfg(test)]
mod read_only_tests {
    use super::*;

    /// A read region's handle refuses every kind of write before it touches the database: the
    /// closure never runs, and on SQLite no writer is even waited for (another connection holds
    /// the file's write lock throughout). Reads still work. On Postgres
    /// (`ROLL_CODE_TEST_DATABASE`) the session is read-only too, so a write slipped into a read
    /// is refused by Postgres itself.
    #[test]
    fn a_read_only_db_refuses_write_before_touching_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let home = Db::open_or_test(&Target::Sqlite(dir.path().join("home.db")), "readonly").unwrap();
        home.ensure_schema("CREATE TABLE t (x INTEGER NOT NULL)").unwrap();
        home.execute("INSERT INTO t (x) VALUES (1)", ()).unwrap();
        home.migrate("first", |_| Ok(())).unwrap();
        let replica = match home.pg_schema() {
            Some(schema) => Db::connect_read_only(&std::env::var(TEST_DATABASE_ENV).unwrap(), schema, PgOptions { max_connections: 2, ..PgOptions::default() }).unwrap(),
            None => Db::open_sqlite_read_only(&dir.path().join("home.db"), SqliteOptions::default()).unwrap(),
        };
        assert!(replica.is_read_only() && !home.is_read_only());
        // Hold SQLite's write lock: a write that went near the file would wait, then fail busy.
        let lock = (home.backend() == Backend::Sqlite).then(|| {
            let c = rusqlite::Connection::open(dir.path().join("home.db")).unwrap();
            c.execute_batch("BEGIN IMMEDIATE").unwrap();
            c
        });
        let ran = std::cell::Cell::new(false);
        let refused = |r: Result<()>| matches!(r, Err(Error::ReadOnly(_)));
        let started = std::time::Instant::now();
        assert!(refused(replica.write(|c| {
            ran.set(true);
            c.execute("INSERT INTO t (x) VALUES (2)", ()).map(drop)
        })));
        assert!(refused(replica.write_with(Isolation::ReadCommitted, |_| {
            ran.set(true);
            Ok::<_, Error>(())
        })));
        assert!(refused(replica.write_unsynced(|_| {
            ran.set(true);
            Ok::<_, Error>(())
        })));
        assert!(refused(replica.write_erasing(|_| {
            ran.set(true);
            Ok::<_, Error>(())
        })));
        assert!(refused(replica.execute("DELETE FROM t", ()).map(drop)));
        assert!(refused(replica.add_column("t", "y", "INTEGER")));
        assert!(refused(replica.migrate("second", |_| {
            ran.set(true);
            Ok(())
        })), "a migration the home hasn't run");
        assert!(!ran.get(), "no write closure ran");
        // (Postgres has no such lock, and a login to it may take as long.)
        assert!(lock.is_none() || started.elapsed() < std::time::Duration::from_secs(1), "nothing waited for the writer");
        drop(lock);
        // What the home already did passes; schema changes are the home's, so nothing is made.
        replica.migrate("first", |_| {
            ran.set(true);
            Ok(())
        }).unwrap();
        replica.ensure_schema("CREATE TABLE made_here (x INTEGER)").unwrap();
        assert!(!ran.get());
        assert_eq!(replica.query_row("SELECT COUNT(*) FROM t", (), |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert!(home.query_row("SELECT COUNT(*) FROM made_here", (), |r| r.get::<_, i64>(0)).is_err(), "ensure_schema made nothing");
        if replica.backend() == Backend::Postgres {
            let e = replica.read(|c| c.execute("INSERT INTO t (x) VALUES (3)", ())).unwrap_err();
            assert_eq!(e.code(), Some("25006"), "Postgres refuses a write on a read-only session: {e}");
        }
    }
}
