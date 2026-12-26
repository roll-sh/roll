//! A database's pages in memory, with exactly the interface of `sqlite_store`, which takes this module's place as soon as it
//! does more than declare it (`pub use sqlite_store as store`).

use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

pub const PAGE: usize = 4096;
pub const MAX_PAGES: u32 = (100u64 * (1 << 30) / PAGE as u64) as u32;
pub type Version = u64;
pub type Pages = Vec<(u32, Bytes)>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the database is busy: another write holds it")]
    Busy,
    #[error("the database changed since the transaction read it")]
    Stale,
    #[error("{0}")]
    Invalid(String),
    #[error("object storage: {0:#}")]
    Storage(Arc<anyhow::Error>),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone)]
pub struct Db(Arc<Inner>);

struct Inner {
    newest: Mutex<Snapshot>,
    writer: Arc<tokio::sync::Mutex<()>>,
    /// How long object storage takes to acknowledge.
    slow: Duration,
    durable: AtomicU64,
    broken: AtomicBool,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    version: Version,
    count: u32,
    pages: Arc<HashMap<u32, Bytes>>,
}

pub struct Writer {
    db: Db,
    base: Snapshot,
    put: HashMap<u32, Bytes>,
    _one: tokio::sync::OwnedMutexGuard<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commit {
    pub version: Version,
    pub bytes: usize,
}

impl Db {
    pub fn memory(slow: Duration) -> Db {
        Db(Arc::new(Inner { newest: Mutex::default(), writer: Arc::default(), slow, durable: AtomicU64::new(0), broken: AtomicBool::new(false) }))
    }

    /// Object storage fails from now on, or works again.
    pub fn break_storage(&self, broken: bool) {
        self.0.broken.store(broken, Relaxed);
    }

    /// The newest version that was acknowledged.
    pub fn acknowledged(&self) -> Version {
        self.0.durable.load(Relaxed)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        Ok(self.0.newest.lock().clone())
    }

    pub async fn write(&self, base: Option<Version>, wait: Duration) -> Result<Writer> {
        let one = tokio::time::timeout(wait, self.0.writer.clone().lock_owned()).await.map_err(|_| Error::Busy)?;
        let newest = self.0.newest.lock().clone();
        if base.is_some_and(|b| b != newest.version) {
            return Err(Error::Stale);
        }
        Ok(Writer { db: self.clone(), base: newest, put: HashMap::new(), _one: one })
    }

    pub async fn durable(&self, version: Version) -> Result<()> {
        if self.0.durable.load(Relaxed) < version {
            tokio::time::sleep(self.0.slow).await;
            self.check()?;
            self.0.durable.fetch_max(version, Relaxed);
        }
        Ok(())
    }

    pub async fn close(&self) -> Result<()> {
        Ok(())
    }

    fn check(&self) -> Result<()> {
        if self.0.broken.load(Relaxed) { Err(Error::Storage(Arc::new(anyhow::anyhow!("it doesn't answer")))) } else { Ok(()) }
    }
}

impl Snapshot {
    pub fn version(&self) -> Version {
        self.version
    }

    pub fn pages(&self) -> u32 {
        self.count
    }

    pub async fn read(&self, pages: &[u32]) -> Result<Vec<Bytes>> {
        pages.iter().map(|n| self.page(*n)).collect()
    }

    fn page(&self, n: u32) -> Result<Bytes> {
        if n == 0 || n > self.count {
            return Err(Error::Invalid(format!("page {n} of {}", self.count)));
        }
        Ok(self.pages.get(&n).cloned().unwrap_or_else(|| Bytes::from_static(&[0; PAGE])))
    }
}

impl Writer {
    pub fn snapshot(&self) -> &Snapshot {
        &self.base
    }

    pub async fn read(&self, pages: &[u32]) -> Result<Vec<Bytes>> {
        pages.iter().map(|n| self.put.get(n).cloned().map_or_else(|| self.base.page(*n), Ok)).collect()
    }

    pub async fn put(&mut self, pages: Pages) -> Result<()> {
        self.put.extend(pages);
        Ok(())
    }

    pub async fn commit(mut self, pages: Pages, count: u32) -> Result<Commit> {
        self.db.check()?;
        self.put.extend(pages);
        let mut all = (*self.base.pages).clone();
        all.extend(self.put);
        all.retain(|n, _| *n <= count);
        let version = self.base.version + 1;
        *self.db.0.newest.lock() = Snapshot { version, count, pages: Arc::new(all) };
        Ok(Commit { version, bytes: 0 })
    }
}
