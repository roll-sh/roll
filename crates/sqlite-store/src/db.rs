use crate::{Pages, Result, Version};
use bytes::Bytes;
use std::time::Duration;

/// An open database. Clones are the same one. Dropping the last without [`Db::close`] is a crash:
/// nothing acknowledged is lost, the next open replays the log.
#[derive(Clone)]
pub struct Db {
    _private: (),
}

impl Db {
    pub fn id(&self) -> &str {
        todo!()
    }

    /// The newest durable state. Never waits, and holds nobody up while it lives.
    pub fn snapshot(&self) -> Result<Snapshot> {
        todo!()
    }

    /// Become the one writer, after those who asked earlier. `base`: the version the transaction
    /// has read already ([`crate::Error::Stale`] if there is a newer one), `None` to start from
    /// the newest. [`crate::Error::Busy`] after `wait`.
    pub async fn write(&self, _base: Option<Version>, _wait: Duration) -> Result<Writer> {
        todo!()
    }

    /// Returns once `version` and all before it are in object storage: the acknowledgement.
    pub async fn durable(&self, _version: Version) -> Result<()> {
        todo!()
    }

    /// Resolves when the database can't go on here (taken over, or a write of unknown fate):
    /// drop it and tell its clients to try again.
    pub async fn lost(&self) {
        todo!()
    }

    /// Store what the log holds of it and forget it. Waits for the writer; snapshots stay good.
    pub async fn close(&self) -> Result<()> {
        todo!()
    }
}

/// A database at one version. Cheap to make and to clone; drop it when the transaction ends (it
/// keeps the version's pages).
#[derive(Clone)]
pub struct Snapshot {
    _private: (),
}

impl Snapshot {
    pub fn version(&self) -> Version {
        todo!()
    }

    /// The database's size in pages at this version.
    pub fn pages(&self) -> u32 {
        todo!()
    }

    /// The images of `pages`, in that order. A number past [`Snapshot::pages`] is
    /// [`crate::Error::Invalid`]. Ask for all you know you need at once: they are fetched together.
    pub async fn read(&self, _pages: &[u32]) -> Result<Vec<Bytes>> {
        todo!()
    }

    /// The page if it is in memory: answers without a task switch.
    pub fn cached(&self, _page: u32) -> Option<Bytes> {
        todo!()
    }
}

/// The one write transaction. Dropping it is the rollback.
pub struct Writer {
    _private: (),
}

impl Writer {
    /// What the transaction started from (without its own writes).
    pub fn snapshot(&self) -> &Snapshot {
        todo!()
    }

    /// As [`Snapshot::read`], with what was [`Writer::put`] so far. Pages the transaction added
    /// can be read once put.
    pub async fn read(&self, _pages: &[u32]) -> Result<Vec<Bytes>> {
        todo!()
    }

    /// Hand in changed pages before the commit, so that a transaction may be larger than memory.
    /// A page put again replaces the earlier one.
    pub async fn put(&mut self, _pages: Pages) -> Result<()> {
        todo!()
    }

    /// The transaction's last pages and the database's new size in pages. When this returns the
    /// next writer goes on from [`Commit::version`]; the client hears of it after [`Db::durable`].
    pub async fn commit(self, _pages: Pages, _count: u32) -> Result<Commit> {
        todo!()
    }
}

/// A commit in the log, not yet necessarily in object storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Commit {
    pub version: Version,
    /// Bytes it added to the log.
    pub bytes: usize,
}
