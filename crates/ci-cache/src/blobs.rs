//! Where archives are stored. The shape is `pg_storage::Objects`' (`crates/pg-storage`), so that
//! an adapter is one line a method.

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

pub type ByteStream = BoxStream<'static, anyhow::Result<Bytes>>;

/// An object store.
#[async_trait]
pub trait Blobs: Send + Sync + 'static {
    /// Store `body` as `key`, replacing what's there: whole, or not at all when the body fails.
    /// Up to 10 GiB, so a store uploads it in parts as it arrives, and aborts them on an error.
    async fn put(&self, key: &str, body: ByteStream) -> anyhow::Result<()>;

    /// An object's bytes, or a non-empty `range` that starts inside it. `None` when it doesn't exist.
    async fn get(&self, key: &str, range: Option<Range<u64>>) -> anyhow::Result<Option<ByteStream>>;

    /// What the objects under `prefix` (which ends in `/`) come to: an object's bytes count as
    /// soon as its put is done.
    async fn total(&self, prefix: &str) -> anyhow::Result<u64>;

    /// A URL at the store itself that lets whoever has it put or get `key` for `ttl`. `None` when the
    /// store has none to give: the bytes then go through roll.
    async fn signed(&self, _put: bool, _key: &str, _ttl: Duration) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// Delete every object under `prefix` (which ends in `/`); none is fine.
    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()>;
}

/// Blobs in memory, for tests.
#[derive(Default)]
pub struct MemoryBlobs(Mutex<BTreeMap<String, Bytes>>);

impl MemoryBlobs {
    pub fn keys(&self) -> Vec<String> {
        self.0.lock().keys().cloned().collect()
    }
}

#[async_trait]
impl Blobs for MemoryBlobs {
    async fn put(&self, key: &str, mut body: ByteStream) -> anyhow::Result<()> {
        let mut all = Vec::new();
        while let Some(chunk) = body.next().await {
            all.extend_from_slice(&chunk?);
        }
        self.0.lock().insert(key.to_string(), all.into());
        Ok(())
    }

    async fn get(&self, key: &str, range: Option<Range<u64>>) -> anyhow::Result<Option<ByteStream>> {
        let Some(blob) = self.0.lock().get(key).cloned() else { return Ok(None) };
        let blob = match range {
            Some(r) => blob.slice((r.start as usize).min(blob.len())..(r.end as usize).min(blob.len())),
            None => blob,
        };
        Ok(Some(futures::stream::iter([Ok(blob)]).boxed()))
    }

    async fn total(&self, prefix: &str) -> anyhow::Result<u64> {
        Ok(self.0.lock().iter().filter(|(k, _)| k.starts_with(prefix)).map(|(_, b)| b.len() as u64).sum())
    }

    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        self.0.lock().retain(|k, _| !k.starts_with(prefix));
        Ok(())
    }
}
