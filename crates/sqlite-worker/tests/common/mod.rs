//! Databases over object storage in memory.
#![allow(dead_code)]

#[path = "../../../tenant-log/tests/common/mod.rs"]
pub mod bucket;

use bucket::{Bucket, Faults};
use sqlite_store::{Db, Store, StoreConfig};
use std::sync::Arc;
use std::time::Duration;

pub fn new_bucket(latency: Duration) -> Arc<Bucket> {
    Bucket::new(1, Faults { latency, ..Default::default() })
}

/// A node over the bucket.
pub async fn node(b: &Arc<Bucket>) -> Arc<Store> {
    Store::start(tenant_log::Log::start("test", b.objects(), bucket::quick()).await.unwrap(), StoreConfig::default()).unwrap()
}

pub async fn create(node: &Arc<Store>, id: &str) -> Db {
    node.create(id, Duration::from_secs(3600)).await.unwrap();
    node.open(id).await.unwrap()
}

/// A new database in a bucket of its own.
pub async fn database() -> Db {
    create(&node(&new_bucket(Duration::ZERO)).await, "sqlite/a").await
}
