//! SQLite in a confined process of its own, its files served by sqlite-store (docs/databases/README.md).
//!
//! A tenant's SQL is hostile and SQLite is C, so it never runs in rolld's address space. Each database in use has a **worker**: a
//! process with no files, network or environment, that has only sockets to rolld (`worker/confine.rs`). Its SQLite reads pages
//! through them and hands over the pages of a commit (`worker/vfs.rs`). Workers are forked by a **nursery** ([`worker_main`]):
//! rolld, started once more, which does nothing else.
//!
//! rolld's side is [`Pool`] (the processes), [`Db`] (a database in use) and [`Conn`] (one of its connections). It believes
//! nothing a worker says beyond what the worker's own tenant may do: lengths are bounded, a commit is checked against what the
//! connection may write, and a worker that doesn't answer in time is killed. Nothing exists for a database that isn't used: the
//! worker goes with its [`Db`], and the nursery a few seconds after the last start.

mod codes;
#[cfg(unix)]
mod control;
#[cfg(unix)]
mod db;
#[cfg(unix)]
mod process;
#[cfg(unix)]
mod turns;
mod wire;
#[cfg(unix)]
mod worker;

/// Where the pages are.
pub use sqlite_store as store;

pub use budget::{Budget, Full, Hold, Share, Who, cores::Cores};
pub use codes::{code_name, primary_code_name};
#[cfg(unix)]
pub use db::{Answer, Awake, Conn, Db, Error, Event, Rewrite, Told, Used};
#[cfg(unix)]
pub use process::{Config, Pool, Program};
pub use wire::{Bounds, Column, Counts, Description, Done, PAGE, Ran, SqlError, State, Statement, Value, Version, columns_size, row_size};
#[cfg(unix)]
pub use worker::{Probe, allocations_left, is_worker, pages_left, worker_main, worker_main_with};

/// The version of the SQLite that tenants have.
pub fn sqlite_version() -> &'static str {
    libsqlite3_sys::SQLITE_VERSION.to_str().unwrap_or_default()
}

/// What it has beyond SQLite's defaults.
pub const EXTENSIONS: &[&str] = &["fts3", "fts5", "geopoly", "json", "math", "rtree", "vec"];

/// The variable that makes a process a worker. Its value is the worker's [`Limits`].
const MARK: &str = "ROLL_SQLITE_WORKER";

/// What a worker holds without asking, and is counted as from its start: what one of a small database takes.
pub const FIRST: usize = 8 << 20;

/// What one database's worker may use, all its connections together unless said otherwise.
#[derive(Clone, Debug, PartialEq)]
pub struct Limits {
    /// Connections at a time.
    pub connections: u32,
    /// SQLite's own memory: sorting, temporary tables, its page caches.
    pub heap_bytes: u64,
    /// The pages that connections share.
    pub cache_bytes: u64,
    /// SQLite's page cache of each connection.
    pub connection_cache_bytes: u64,
    /// A transaction hands its pages over once it holds this much.
    pub stage_bytes: u64,
    /// All of it together, with what large requests bring and large rows take. A worker asks rolld for what it takes of it beyond
    /// [`FIRST`], and may be told that there isn't so much now. ([`Pool::new`] makes it less on a small node.)
    pub memory_bytes: u64,
    /// The most a transaction may change.
    pub transaction_bytes: u64,
    /// The longest text or BLOB.
    pub value_bytes: u64,
    /// The largest answer that is gathered before it's told, and the largest row, as JSON. ([`Pool::new`] makes it less on a small
    /// node.)
    pub answer_bytes: u64,
    /// The longest statement.
    pub sql_bytes: u64,
    /// The largest database.
    pub max_pages: u32,
    /// How long a write waits for the one before it, at most.
    pub lock_wait_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connections: 32,
            heap_bytes: 128 << 20,
            cache_bytes: 32 << 20,
            connection_cache_bytes: 2 << 20,
            stage_bytes: 8 << 20,
            memory_bytes: 264 << 20,
            transaction_bytes: 4 << 30,
            value_bytes: 16 << 20,
            answer_bytes: wire::MAX_ROW as u64,
            sql_bytes: 4 << 20,
            max_pages: store::MAX_PAGES,
            lock_wait_ms: 5000,
        }
    }
}

impl Limits {
    /// The threads that serve connections: a few more than those, for the ones whose last connection is just closing.
    fn servers(&self) -> usize {
        self.connections as usize + 4
    }

    /// What a worker counts as wherever tasks are counted: those, and the one that takes rolld's orders.
    fn tasks(&self) -> usize {
        self.servers() + 1
    }

    fn format(&self) -> String {
        let l = self;
        [l.connections as u64, l.heap_bytes, l.cache_bytes, l.connection_cache_bytes, l.stage_bytes, l.memory_bytes, l.transaction_bytes, l.value_bytes, l.answer_bytes, l.sql_bytes, l.max_pages as u64, l.lock_wait_ms].map(|n| n.to_string()).join(",")
    }

    fn parse(s: &str) -> Option<Self> {
        let n: Vec<u64> = s.split(',').map(|n| n.parse().ok()).collect::<Option<_>>()?;
        let [connections, heap_bytes, cache_bytes, connection_cache_bytes, stage_bytes, memory_bytes, transaction_bytes, value_bytes, answer_bytes, sql_bytes, max_pages, lock_wait_ms] = n[..] else { return None };
        Some(Limits { connections: connections.try_into().ok()?, heap_bytes, cache_bytes, connection_cache_bytes, stage_bytes, memory_bytes, transaction_bytes, value_bytes, answer_bytes, sql_bytes, max_pages: max_pages.try_into().ok()?, lock_wait_ms })
    }
}

/// Makes a test binary its own worker: put it in the test file, and start workers with [`Program::test`].
#[macro_export]
macro_rules! test_worker {
    () => {
        $crate::test_worker!($crate::worker_main());
    };
    ($main:expr) => {
        #[test]
        fn sqlite_worker_process() {
            if $crate::is_worker() {
                $main;
            }
        }
    };
}
