//! What a commit says when a message of it couldn't be stored.

mod common;

use bytes::Bytes;
use common::{Harness, wait_until};
use lapin::options::*;
use lapin::{BasicProperties, ConnectionProperties};
use mq_core::BrokerConfig;
use mq_core::log::{Log, LogStore, MemLog};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

#[derive(Default)]
struct Store(Arc<AtomicBool>);
struct Disk {
    log: MemLog,
    full: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Log for Disk {
    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        anyhow::ensure!(!self.full.load(SeqCst), "no space left on device");
        self.log.append(entries).await
    }
    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
        self.log.read(from, max, max_bytes).await
    }
    fn bounds(&self) -> (u64, u64) {
        self.log.bounds()
    }
    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        self.log.truncate_prefix(before).await
    }
    fn bytes(&self) -> u64 {
        self.log.bytes()
    }
    async fn destroy(&self) -> anyhow::Result<()> {
        self.log.destroy().await
    }
}

#[async_trait::async_trait]
impl LogStore for Store {
    async fn open(&self, _: &str, _: u64) -> anyhow::Result<Arc<dyn Log>> {
        Ok(Arc::new(Disk { log: MemLog::new(4096), full: self.0.clone() }))
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

/// Both protocols end with an error then, like RabbitMQ: AMQP the channel, STOMP the connection.
#[tokio::test]
async fn a_commit_is_answered_once_all_of_it_is_stored() {
    let store = Arc::new(Store::default());
    let full = store.0.clone();
    let h = Harness::on(mq_stomp::Config::default(), BrokerConfig::default(), store).await;
    let to = [("destination", "/queue/kept"), ("persistent", "true"), ("transaction", "t")];
    let mut stomp = h.client().await;
    stomp.sync("SEND", &to[..2], b"first").await;
    let amqp = lapin::Connection::connect(&h.amqp_url(), ConnectionProperties::default()).await.unwrap();
    let lasting = BasicProperties::default().with_delivery_mode(2);

    full.store(true, SeqCst);
    let tx = amqp.create_channel().await.unwrap();
    tx.tx_select().await.unwrap();
    tx.basic_publish("".into(), "kept".into(), BasicPublishOptions::default(), b"x", lasting.clone()).await.unwrap();
    let told = tx.tx_commit().await.unwrap_err();
    assert!(format!("{told:?}").contains("partial tx completion"), "{told:?}");
    stomp.send("BEGIN", &to[2..], b"").await;
    stomp.send("SEND", &to, b"x").await;
    stomp.send("COMMIT", &[to[2], ("receipt", "done")], b"").await;
    let e = stomp.expect("ERROR").await;
    assert_eq!((e.hh("message"), e.hh("receipt-id")), ("Message not confirmed", "done"));

    full.store(false, SeqCst);
    let tx = amqp.create_channel().await.unwrap();
    tx.tx_select().await.unwrap();
    tx.basic_publish("".into(), "kept".into(), BasicPublishOptions::default(), b"sent again", lasting).await.unwrap();
    tx.tx_commit().await.unwrap();
    wait_until(|| h.queue_len("kept") == Some(2)).await;
}
