//! roll sqlite's pages on object storage: layers, snapshots, branches, the page cache
//! (docs/databases/README.md; what it costs and what callers must know: docs/databases/sqlite-pages.md).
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

//! # How it is stored
//!
//! A commit is one frame in the node's log: the changed pages, mostly as the few bytes that
//! changed ([`frame`]). Commits are gathered into a **layer**, an immutable object with an exact
//! index ([`layer`]). The database is a short stack of sparse layers over the parts that hold all its
//! pages ([`stack`]); merging keeps the stack short, and writes new objects only ([`merge`]). Small
//! layers are in the manifest itself: a database of a few pages is one object, read with one
//! request.
//!
//! A read goes to the memory cache ([`cache`]), then finds the one block that has the page, and gets
//! it from the disk cache ([`disk`]) or with one ranged request ([`fetch`]). What a wake-up needs is
//! fetched together: the layers' indexes, with the b-trees' inner pages beside them, and the blocks
//! that the last wake-up read first.
//!
//! Nothing here runs on a timer. Merging happens after commits and at a close, and a closed database
//! has nothing in memory.

mod cache;
mod db;
mod disk;
mod fetch;
#[cfg(test)]
mod formats;
mod frame;
mod layer;
mod merge;
mod room;
mod stack;

pub use db::{Commit, Db, Snapshot, Writer};
pub use tenant_log::At;

pub use budget::Who;
use bytes::Bytes;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tenant_log::Log;
use tokio::sync::Semaphore;

/// Every database's page size (`PRAGMA page_size = 4096` before the first write).
pub const PAGE: usize = 4096;
/// The largest database: 100 GiB.
pub const MAX_PAGES: u32 = (100u64 * (1 << 30) / PAGE as u64) as u32;

/// A state of one database: the log position of the commit that made it. 0: nothing written.
/// Versions grow by one with each commit, and a branch goes on from its parent's.
pub type Version = tenant_log::Lsn;

#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    /// Another node owns the database now: drop it, answer nothing more from it.
    #[error("another node took the database over")]
    Fenced,
    /// As [`Error::Fenced`], but nobody here can tell whether the commit it was asked about is stored.
    #[error("another node took the database over, and the commit may be stored or not")]
    Unknown,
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

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Storage(Arc::new(e))
    }
}

impl From<tenant_log::Error> for Error {
    fn from(e: tenant_log::Error) -> Self {
        match e {
            tenant_log::Error::Fenced(_) => Error::Fenced,
            tenant_log::Error::Unknown(_) => Error::Unknown,
            tenant_log::Error::NotFound(_) => Error::NotFound,
            tenant_log::Error::Exists(_) => Error::Exists,
            tenant_log::Error::OutOfHistory(why) => Error::OutOfHistory(why),
            tenant_log::Error::Storage(e) => e.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct StoreConfig {
    /// Pages kept in memory, for all databases of the node together. Up to a quarter as much is on
    /// its way ahead of scans, and a quarter of that for one database.
    pub memory_bytes: usize,
    /// The node's disk cache: a directory for this process alone, and how much it may hold.
    pub disk: Option<(PathBuf, u64)>,
    /// A transaction writes its pages to object storage once it holds this much in memory.
    pub spill_bytes: usize,
    /// Commits are gathered into a layer once the log holds this much of a database, or
    /// `flush_commits` of them: what a node that takes over must replay. (Or up to a quarter less: each has its own bounds.)
    pub flush_bytes: usize,
    pub flush_commits: u64,
    /// What all databases of the node together may hold of commits that aren't in layers yet: one owner half of it, one database
    /// 16 times `flush_bytes` or that (`room.rs`).
    pub unflushed_bytes: usize,
    /// Merges at a time, for all databases of the node together.
    pub merges: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self { memory_bytes: 256 << 20, disk: None, spill_bytes: 4 << 20, flush_bytes: 4 << 20, flush_commits: 1024, unflushed_bytes: 256 << 20, merges: 2 }
    }
}

/// The node's databases. Holds nothing for one that isn't open.
pub struct Store {
    log: Arc<Log>,
    cfg: StoreConfig,
    pages: cache::Pages,
    fetch: fetch::Fetcher,
    merges: Semaphore,
    /// Pages that may be on their way ahead of scans, all databases together.
    ahead: Arc<Semaphore>,
    ahead_pages: usize,
    /// The next open database's number in the caches.
    next: AtomicU64,
    unflushed: Arc<budget::Budget>,
    /// The open databases, by that number: those that are written out when others need room.
    open: parking_lot::Mutex<std::collections::HashMap<u64, std::sync::Weak<db::Core>>>,
    short: parking_lot::Mutex<room::Short>,
}

impl Store {
    pub fn start(log: Arc<Log>, cfg: StoreConfig) -> Result<Arc<Store>> {
        let disk = match &cfg.disk {
            Some((dir, bytes)) => Some(Arc::new(disk::Disk::open(dir, *bytes).map_err(anyhow::Error::from)?)),
            None => None,
        };
        let fetch = fetch::Fetcher::new(log.objects().clone(), disk);
        let ahead_pages = cfg.memory_bytes / 4 / PAGE;
        Ok(Arc::new(Store {
            pages: cache::Pages::new(cfg.memory_bytes),
            fetch,
            merges: Semaphore::new(cfg.merges.max(1)),
            ahead: Arc::new(Semaphore::new(ahead_pages)),
            ahead_pages,
            next: AtomicU64::new(1),
            unflushed: room::budget(&cfg),
            open: Default::default(),
            short: Default::default(),
            log,
            cfg,
        }))
    }

    /// Make an empty database. `id` is the tenant's name in the log, `sqlite/<database id>`.
    pub async fn create(&self, id: &str, retention: Duration) -> Result<()> {
        let state = stack::State { v: stack::FORMAT, ..Default::default() };
        let state = tenant_log::State { state: serde_json::to_value(state).expect("plain data"), covered: 0, refs: Vec::new() };
        Ok(self.log.create(id, state, retention).await?)
    }

    /// Take the database over from whoever had it. Open it once: the caller keeps the [`Db`].
    pub async fn open(self: &Arc<Self>, id: &str) -> Result<Db> {
        self.open_claiming(id, false).await
    }

    /// The same. `claim`: whoever had it may still have it open ([`Log::open_claiming`]).
    pub async fn open_claiming(self: &Arc<Self>, id: &str, claim: bool) -> Result<Db> {
        Db::open(self.clone(), id, claim).await
    }

    /// A new database `to` that is `from` at a moment; no page is copied. `from` may be in use.
    /// A restore is this too: a branch that takes the old one's place in the catalog.
    pub async fn branch(&self, from: &str, to: &str, at: At, retention: Duration) -> Result<()> {
        Ok(self.log.branch(from, to, at, retention).await?)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        Ok(self.log.delete(id).await?)
    }

    /// What its pages in memory take ([`StoreConfig::memory_bytes`] is the most).
    pub fn cached(&self) -> usize {
        self.pages.bytes()
    }

    /// What commits take that aren't in layers yet, and the most they may.
    pub fn unflushed(&self) -> (usize, usize) {
        (self.unflushed.held(), self.unflushed.share().node)
    }

    pub fn log(&self) -> &Arc<Log> {
        &self.log
    }
}

/// Pages to write: their numbers and their [`PAGE`] bytes each.
pub type Pages = Vec<(u32, Bytes)>;
