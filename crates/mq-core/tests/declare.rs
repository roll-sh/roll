//! A queue has one row in the metadata, whichever node declares it.

use mq_core::exchange::Dest;
use mq_core::log::MemStore;
use mq_core::meta::{Change, MemMeta, MetaStore, generation_of, kind};
use mq_core::value::FieldValue;
use mq_core::vhost::{DeclareQueue, VHost};
use mq_core::{Broker, BrokerConfig, FieldTable, Message, Properties};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const JOBS: &str = "/\u{1f}jobs";

/// Metadata in memory. The answer to a write gets lost if so told.
struct Meta {
    all: Arc<MemMeta>,
    no_answer: AtomicBool,
    /// Reads take a moment to arrive.
    slow: AtomicBool,
}

#[async_trait::async_trait]
impl MetaStore for Meta {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        let row = self.all.get(kind, key).await;
        if self.slow.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        row
    }
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        self.all.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.all.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        self.all.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        let done = self.all.cas(kind, key, expected, value).await;
        anyhow::ensure!(!self.no_answer.swap(false, Ordering::SeqCst), "connection closed");
        done
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        self.all.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        self.all.changes_since(version).await
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

async fn two_nodes() -> (Arc<Meta>, [Arc<Broker>; 2]) {
    let meta = Arc::new(Meta { all: MemMeta::new(), no_answer: AtomicBool::new(false), slow: AtomicBool::new(false) });
    let a = Broker::start(BrokerConfig::default(), meta.clone(), MemStore::new()).await.unwrap();
    let b = Broker::start(BrokerConfig::default(), meta.clone(), MemStore::new()).await.unwrap();
    (meta, [a, b])
}

async fn declare(vh: &VHost, ttl: Option<i64>) -> mq_core::Result<String> {
    let mut args = FieldTable::new();
    ttl.into_iter().for_each(|ms| args.insert("x-message-ttl", FieldValue::from(ms)));
    let d = DeclareQueue { name: "jobs".into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
    vh.declare_queue(d).await.map(|d| d.queue.meta.generation.clone())
}

#[tokio::test]
async fn a_queue_has_one_row_and_one_log() {
    let (meta, [a, b]) = two_nodes().await;
    let (a, b) = (a.vhost("/").unwrap(), b.vhost("/").unwrap());
    let (x, y) = tokio::join!(declare(&a, None), declare(&b, None));
    let x = x.unwrap();
    assert_eq!(x, y.unwrap());
    assert_eq!(generation_of(&meta.get(kind::QUEUE, JOBS).await.unwrap().unwrap()), x);
}

#[tokio::test]
async fn a_queue_declared_with_other_arguments_is_refused() {
    let (meta, [a, b]) = two_nodes().await;
    let first = declare(&a.vhost("/").unwrap(), None).await.unwrap();
    let e = declare(&b.vhost("/").unwrap(), Some(1000)).await.unwrap_err();
    assert!(e.to_string().contains("x-message-ttl"), "{e}");
    assert_eq!(generation_of(&meta.get(kind::QUEUE, JOBS).await.unwrap().unwrap()), first);
}

#[tokio::test]
async fn a_declaration_whose_answer_got_lost_is_known() {
    let (meta, [a, _]) = two_nodes().await;
    meta.no_answer.store(true, Ordering::SeqCst);
    let g = declare(&a.vhost("/").unwrap(), None).await.unwrap();
    assert_eq!(generation_of(&meta.get(kind::QUEUE, JOBS).await.unwrap().unwrap()), g);
}

/// Deleting a queue takes its row, but not that of one declared under its name since.
#[tokio::test]
async fn deleting_a_queue_leaves_its_successor() {
    let (meta, [a, b]) = two_nodes().await;
    let (a, b) = (a.vhost("/").unwrap(), b.vhost("/").unwrap());
    declare(&a, None).await.unwrap();
    declare(&b, None).await.unwrap();
    let gone = async || {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        meta.get(kind::QUEUE, JOBS).await.unwrap().is_none()
    };
    a.delete_queue("jobs", false, false, None).await.unwrap();
    assert!(gone().await);
    let next = declare(&a, None).await.unwrap();
    // This node hasn't heard of either, and deletes the first.
    b.delete_queue("jobs", false, false, None).await.unwrap();
    assert!(!gone().await);
    assert_eq!(generation_of(&meta.get(kind::QUEUE, JOBS).await.unwrap().unwrap()), next);
}

/// What the feed reads is not applied to a queue declared here since.
#[tokio::test]
async fn an_old_answer_does_not_take_a_new_queue() {
    let (meta, [a, _]) = two_nodes().await;
    let vh = a.vhost("/").unwrap();
    declare(&vh, None).await.unwrap();
    vh.delete_queue("jobs", false, false, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(meta.get(kind::QUEUE, JOBS).await.unwrap().is_none());
    meta.slow.store(true, Ordering::SeqCst);
    let feed = tokio::spawn({
        let a = a.clone();
        async move { a.apply_change(kind::QUEUE, JOBS).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    declare(&vh, None).await.unwrap();
    feed.await.unwrap();
    assert!(vh.queue("jobs").is_some());
}

/// What's bound to a queue is so on every node that declares it.
#[tokio::test]
async fn a_queue_that_was_there_has_its_bindings() {
    let (_, [a, b]) = two_nodes().await;
    let (a, b) = (a.vhost("/").unwrap(), b.vhost("/").unwrap());
    declare(&a, None).await.unwrap();
    a.bind("amq.fanout", Dest::queue("jobs"), "", FieldTable::new(), None).await.unwrap();
    declare(&b, None).await.unwrap();
    let msg = Message::new("amq.fanout", "", Default::default(), Default::default());
    assert_eq!(b.publish("amq.fanout", msg, None).await.unwrap().routed, 1);
}

#[tokio::test]
async fn a_message_that_may_wait_for_ever_does() {
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), MemStore::new()).await.unwrap();
    let vh = b.vhost("/").unwrap();
    declare(&vh, None).await.unwrap();
    let props = Properties { expiration: Some(u64::MAX.to_string()), ..Default::default() };
    vh.publish("", Message::new("", "jobs", props, bytes::Bytes::from_static(b"job")), None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(vh.queue("jobs").unwrap().get(1, true).await.unwrap().is_some());
}
