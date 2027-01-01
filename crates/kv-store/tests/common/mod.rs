//! A node on an object store in memory.
#![allow(dead_code)]

#[path = "../../../tenant-log/tests/common/mod.rs"]
pub mod bucket;

pub use bucket::{Bucket, Faults};
use bytes::Bytes;
use kv_store::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::Log;

pub const DAY: Duration = Duration::from_secs(86_400);

pub async fn node(bucket: &Arc<Bucket>, options: StoreOptions) -> (Arc<Log>, Arc<Store>) {
    let log = Log::start("test", bucket.objects(), bucket::quick()).await.unwrap();
    (log.clone(), Store::new(log, options).unwrap())
}

/// A database of its own, on a node of its own.
pub async fn database(options: StoreOptions) -> (Arc<Bucket>, Arc<Store>, Db) {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    (bucket, store, db)
}

pub fn index() -> Span {
    Span::prefix(vec![1])
}

pub fn key(n: u32) -> Bytes {
    [&[1u8][..], &n.to_be_bytes()].concat().into()
}

pub const ROW: DuplicateLock = DuplicateLock { mode: LockMode::Shared, gap: false };

pub async fn insert(tx: &Tx, n: u32, value: impl Into<Bytes>) -> Result<Inserted> {
    tx.insert(&index(), key(n), value.into(), ROW).await
}

/// Every row plain reads see.
pub async fn all(tx: &Tx) -> Vec<(Bytes, Bytes)> {
    rows(tx, index().into(), ScanOptions::default()).await
}

pub async fn rows(tx: &Tx, range: KeyRange, options: ScanOptions) -> Vec<(Bytes, Bytes)> {
    try_rows(tx, range, options).await.unwrap()
}

pub async fn try_rows(tx: &Tx, range: KeyRange, options: ScanOptions) -> Result<Vec<(Bytes, Bytes)>> {
    let mut cursor = tx.scan(range, options)?;
    let mut out = Vec::new();
    loop {
        let b = cursor.next_batch().await?;
        if b.is_empty() {
            return Ok(out);
        }
        out.extend(b.iter().map(|(k, v)| (Bytes::copy_from_slice(k), v.clone())));
    }
}

/// Waits until no tables are merged any more. How many there are in each level then, or None if that doesn't come.
pub async fn merged(db: &Db) -> Option<Vec<usize>> {
    for _ in 0..10_000 {
        if let Some(shape) = db.shape() {
            return Some(shape);
        }
        if let Err(Error::Gone(_)) = db.begin(TxOptions::default()) {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    None
}
