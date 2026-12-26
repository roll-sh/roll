//! roll sqlite's pages on object storage: layers, snapshots, branches, the page cache
//! (docs/databases/README.md).
//!
//! One [`Store`] a node, over the node's [`tenant_log::Log`]; one [`Db`] for each database that is
//! in use here. A database is a file of 4 KiB pages, numbered from 1 as SQLite does:
//!
//! ```ignore
//! let db = store.open("sqlite/db_1").await?;
//! let snap = db.snapshot()?;                       // the newest acknowledged state; never waits
//! let images = snap.read(&[1, 7]).await?;
//!
//! let mut w = db.write(None, Duration::from_secs(5)).await?;   // the one writer: BEGIN IMMEDIATE
//! let page = w.read(&[7]).await?;                  // the newest state, with its own `put`s
//! w.put(vec![(7, changed)]).await?;                // any time before the commit; spills when big
//! let version = w.commit(vec![(1, header)], 7).await?.version;
//! db.durable(version).await?;                      // only now tell the client
//! ```
//!
//! **What an answer may say.** [`Writer::commit`] lets the next writer in at once, so a writer
//! may read a commit that isn't in object storage yet. Whatever was read or written at a version
//! is told to a client only after [`Db::durable`] of that version. A [`Snapshot`] from
//! [`Db::snapshot`] is always of a durable one.

mod db;

pub use db::{Commit, Db, Snapshot, Writer};
pub use tenant_log::At;

use bytes::Bytes;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;

/// Every database's page size (`PRAGMA page_size = 4096` before the first write).
pub const PAGE: usize = 4096;
/// The largest database: 100 GiB.
pub const MAX_PAGES: u32 = (100u64 * (1 << 30) / PAGE as u64) as u32;

/// A state of one database: the log position of the commit that made it. 0: nothing written.
/// Versions grow by one with each commit, and a branch goes on from its parent's.
pub type Version = tenant_log::Lsn;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another node owns the database now: drop it, answer nothing more from it.
    #[error("another node took the database over")]
    Fenced,
    #[error("the database doesn't exist")]
    NotFound,
    #[error("the database exists already")]
    Exists,
    #[error("{0}")]
    OutOfHistory(String),
    /// Another writer held the database until the deadline (SQLITE_BUSY).
    #[error("the database is busy: another write holds it")]
    Busy,
    /// There were commits after the version the write is based on (SQLITE_BUSY_SNAPSHOT).
    #[error("the database changed since the transaction read it")]
    Stale,
    /// The database was closed here.
    #[error("the database is closed")]
    Closed,
    /// The database would be larger than [`MAX_PAGES`].
    #[error("a database holds at most 100 GiB")]
    TooBig,
    /// What the caller handed in makes no sense (a page number, an image's size).
    #[error("{0}")]
    Invalid(String),
    /// Stored bytes aren't what was written.
    #[error("stored data is damaged: {0}")]
    Corrupt(String),
    /// After a failed write the database must be opened again: whether it is stored is unknown.
    #[error("object storage: {0:#}")]
    Storage(Arc<anyhow::Error>),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug)]
pub struct StoreConfig {
    /// Pages kept in memory, for all databases of the node together.
    pub memory_bytes: usize,
    /// The node's disk cache: a directory for this process alone, and how much it may hold.
    pub disk: Option<(PathBuf, u64)>,
    /// A transaction writes its pages to object storage once it holds this much in memory.
    pub spill_bytes: usize,
    /// Commits are gathered into a layer once the log holds this much of a database, or
    /// `flush_commits` of them: what a node that takes over must replay.
    pub flush_bytes: usize,
    pub flush_commits: u64,
    /// Merges at a time, for all databases of the node together.
    pub merges: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self { memory_bytes: 256 << 20, disk: None, spill_bytes: 4 << 20, flush_bytes: 4 << 20, flush_commits: 1024, merges: 2 }
    }
}

/// The node's databases. Holds nothing for one that isn't open.
pub struct Store {
    _log: Arc<Log>,
}

impl Store {
    pub fn start(_log: Arc<Log>, _cfg: StoreConfig) -> Result<Arc<Store>> {
        todo!()
    }

    /// Make an empty database. `id` is the tenant's name in the log, `sqlite/<database id>`.
    pub async fn create(&self, _id: &str, _retention: Duration) -> Result<()> {
        todo!()
    }

    /// Take the database over from whoever had it. Open it once: the caller keeps the [`Db`].
    pub async fn open(self: &Arc<Self>, _id: &str) -> Result<Db> {
        todo!()
    }

    /// A new database `to` that is `from` at a moment; no page is copied. `from` may be in use.
    /// A restore is this too: a branch that takes the old one's place in the catalog.
    pub async fn branch(&self, _from: &str, _to: &str, _at: At, _retention: Duration) -> Result<()> {
        todo!()
    }

    pub async fn delete(&self, _id: &str) -> Result<()> {
        todo!()
    }

    pub fn log(&self) -> &Arc<Log> {
        &self._log
    }
}

/// Pages to write: their numbers and their [`PAGE`] bytes each.
pub type Pages = Vec<(u32, Bytes)>;
