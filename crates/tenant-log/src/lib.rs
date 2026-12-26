//! One log a node for many tenants, with object storage as the source of truth
//! (docs/databases/README.md, "tenant-log").
//!
//! This is the contract the products are written against. The bodies come from the crate's
//! owner; a change of a signature is told to the coordinator first.

use bytes::Bytes;
use pg_storage::Objects;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// A position in a tenant's own stream of frames: 1 for its first, no gaps. 0: before any.
pub type Lsn = u64;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Another node opened the tenant since: drop it here at once, acknowledge nothing more.
    #[error("another node took {0} over")]
    Fenced(String),
    #[error("{0} doesn't exist")]
    NotFound(String),
    #[error("{0} exists already")]
    Exists(String),
    /// The moment asked for is older than the history kept, or in the future.
    #[error("{0}")]
    OutOfHistory(String),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Clone, Debug)]
pub struct LogConfig {
    /// The least time between the starts of two uploads while commits keep coming.
    pub min_gap: Duration,
    /// Upload before the gap is over once this much waits.
    pub flush_bytes: usize,
    /// Appends wait while more than this isn't stored (object storage is slow).
    pub max_pending_bytes: usize,
    /// How long an object nobody references is kept before it's deleted.
    pub quarantine: Duration,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { min_gap: Duration::from_millis(50), flush_bytes: 4 << 20, max_pending_bytes: 64 << 20, quarantine: Duration::from_secs(86_400) }
    }
}

/// A tenant's state as its product last stored it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The product's own description (its layers or SSTs, format version, …).
    pub state: serde_json::Value,
    /// Every frame up to here is in `state`.
    pub covered: Lsn,
    /// The keys of all objects `state` needs, a parent's included.
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub lsn: Lsn,
    /// When it was appended (Unix ms): what a restore to a moment goes by.
    pub at_ms: i64,
    pub payload: Bytes,
}

/// A moment in a tenant's history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum At {
    Now,
    Lsn(Lsn),
    /// The last frame at or before this (Unix ms).
    Ms(i64),
}

/// Requests made to object storage, for metering and the budget's tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub puts: u64,
    pub gets: u64,
    pub deletes: u64,
    pub lists: u64,
    pub bytes_put: u64,
    pub bytes_got: u64,
}

/// The node's log. One a process, shared by the products. Does nothing while nothing is appended.
pub struct Log {
    _private: (),
}

/// What [`Log::open`] found: the stored state, and the frames after it, in order.
pub struct Opened {
    pub tenant: Tenant,
    pub state: State,
    pub replay: futures::stream::BoxStream<'static, Result<Frame>>,
}

impl Log {
    /// `node` names this node's logs; each process writes a new one (`<node>.<random>`).
    pub async fn start(_node: &str, _objects: Objects, _cfg: LogConfig) -> Result<Arc<Log>> {
        todo!()
    }

    pub fn objects(&self) -> &Objects {
        todo!()
    }

    /// Make a tenant. `id` is `<product>/<database id>`. [`Error::Exists`] if there is one.
    pub async fn create(&self, _id: &str, _state: State, _retention: Duration) -> Result<()> {
        todo!()
    }

    /// Take the tenant over: every other node's writes to it fail from here on.
    pub async fn open(self: &Arc<Self>, _id: &str) -> Result<Opened> {
        todo!()
    }

    /// A new tenant with `from`'s state at `at`: only a manifest is written. `from` may be open,
    /// here or elsewhere; what it has acknowledged before the call is in the branch ([`At::Now`]).
    pub async fn branch(&self, _from: &str, _to: &str, _at: At, _retention: Duration) -> Result<()> {
        todo!()
    }

    /// The oldest moment [`Log::branch`] can go back to (Unix ms).
    pub async fn oldest_ms(&self, _id: &str) -> Result<i64> {
        todo!()
    }

    pub async fn set_retention(&self, _id: &str, _retention: Duration) -> Result<()> {
        todo!()
    }

    /// Bytes stored for the tenant that no other tenant's manifest shares, and all it needs.
    pub async fn stored_bytes(&self, _id: &str) -> Result<(u64, u64)> {
        todo!()
    }

    /// Its objects go with a later [`Log::collect_garbage`], those a branch needs stay.
    pub async fn delete(&self, _id: &str) -> Result<()> {
        todo!()
    }

    /// Delete what no manifest references. One node at a time; the products call it only after
    /// writes, never on a timer over idle tenants. Returns how many objects went.
    pub async fn collect_garbage(&self) -> Result<u64> {
        todo!()
    }

    /// Everything appended so far is stored when this returns (shutdown).
    pub async fn flush(&self) -> Result<()> {
        todo!()
    }

    pub fn stats(&self) -> Stats {
        todo!()
    }
}

/// An open tenant. Dropping it without [`Tenant::close`] is a crash: the log is replayed.
pub struct Tenant {
    _private: (),
}

impl Tenant {
    pub fn id(&self) -> &str {
        todo!()
    }

    /// Queue a frame made of `parts`, in order. Doesn't wait; the caller serializes its appends.
    pub fn append(&self, _parts: &[&[u8]]) -> Result<Lsn> {
        todo!()
    }

    /// Returns once every frame up to `lsn` is in object storage: only then acknowledge it.
    pub async fn durable(&self, _lsn: Lsn) -> Result<()> {
        todo!()
    }

    /// Wait while the log is over `max_pending_bytes`.
    pub async fn ready(&self) -> Result<()> {
        todo!()
    }

    /// Resolves when another node took the tenant over.
    pub async fn fenced(&self) {
        todo!()
    }

    /// Where a new object of this tenant goes: a key never used before.
    pub fn new_key(&self, _kind: &str) -> String {
        todo!()
    }

    /// The product stored its frames up to `state.covered` in objects of its own: from now on they
    /// are replayed from there. The objects must be in object storage already.
    pub async fn advance(&self, _state: State) -> Result<()> {
        todo!()
    }

    /// The log after `covered`: how much a wake-up would replay.
    pub fn backlog(&self) -> (u64, usize) {
        todo!()
    }

    /// Wait for everything appended, write the manifest and forget the tenant.
    pub async fn close(self) -> Result<()> {
        todo!()
    }
}
