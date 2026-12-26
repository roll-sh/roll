//! What a queue does with a message it couldn't store, and with a duplicate of one.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::{Durable, Log, LogStore, MemLog};
use mq_core::meta::MemMeta;
use mq_core::queue::{ConfirmTicket, QueueRef};
use mq_core::vhost::{DeclareQueue, VHost};
use mq_core::{Broker, BrokerConfig, FieldTable, FieldValue, Message, Properties};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, PartialEq)]
enum Disk {
    Writes,
    Held,
    Fails,
}

struct Store(watch::Sender<Disk>);
struct Slow {
    log: MemLog,
    disk: watch::Receiver<Disk>,
}

async fn written(mut disk: watch::Receiver<Disk>) -> anyhow::Result<()> {
    match *disk.wait_for(|d| *d != Disk::Held).await? {
        Disk::Fails => anyhow::bail!("no space left on device"),
        _ => Ok(()),
    }
}

#[async_trait::async_trait]
impl Log for Slow {
    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        written(self.disk.clone()).await?;
        self.log.append(entries).await
    }
    async fn append_pipelined(&self, entries: Vec<Bytes>) -> anyhow::Result<(u64, Durable)> {
        Ok((self.log.append(entries).await?, Box::pin(written(self.disk.clone()))))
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
        Ok(Arc::new(Slow { log: MemLog::new(4096), disk: self.0.subscribe() }))
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

async fn start() -> (Arc<Broker>, Arc<VHost>, Arc<Store>) {
    let disk = Arc::new(Store(watch::channel(Disk::Writes).0));
    let b = Broker::start(BrokerConfig::default(), MemMeta::new(), disk.clone()).await.unwrap();
    let vh = b.vhost("/").unwrap();
    (b, vh, disk)
}

async fn declare(vh: &VHost, name: &str, kind: &str, dedup: bool) -> QueueRef {
    let args = [("x-queue-type", FieldValue::str(kind.to_string())), ("x-message-deduplication", FieldValue::Bool(dedup))].into_iter().collect();
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
    vh.declare_queue(d).await.unwrap().queue
}

fn job() -> Arc<Message> {
    let headers: FieldTable = [("x-deduplication-header", FieldValue::str("one".to_string()))].into_iter().collect();
    Arc::new(Message::new("", "jobs", Properties { delivery_mode: Some(2), headers: Some(headers), ..Default::default() }, Bytes::from_static(b"job")))
}

async fn send(q: &QueueRef) -> oneshot::Receiver<bool> {
    let (tx, confirmed) = oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    q.publish(job(), Some(ticket)).await.unwrap();
    confirmed
}

async fn send_to(vh: &VHost, exchange: &str) -> oneshot::Receiver<bool> {
    let (tx, confirmed) = oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    let out = vh.publish(exchange, Arc::into_inner(job()).unwrap(), Some(ticket)).await.unwrap();
    assert_eq!(out.routed, 1);
    if let Some(t) = out.confirm {
        t.settle(true);
    }
    confirmed
}

async fn there(q: &QueueRef) -> usize {
    q.peek(0, 10).await.unwrap().len()
}

#[tokio::test]
async fn a_duplicate_is_confirmed_when_the_first_one_is_stored() {
    let (_b, vh, disk) = start().await;
    for kind in ["classic", "quorum"] {
        let q = declare(&vh, kind, kind, true).await;
        disk.0.send_replace(Disk::Held);
        let mut first = send(&q).await;
        // Its write is under way by now.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut again = send(&q).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(first.try_recv().is_err() && again.try_recv().is_err(), "{kind}: confirmed before it's stored");
        disk.0.send_replace(Disk::Fails);
        assert_eq!((first.await, again.await), (Ok(false), Ok(false)), "{kind}");
        assert_eq!(send(&q).await.await, Ok(false), "{kind}: sent again while nothing can be stored");

        disk.0.send_replace(Disk::Writes);
        assert_eq!(send(&q).await.await, Ok(true), "{kind}: sent again");
        assert_eq!(send(&q).await.await, Ok(true), "{kind}: a real duplicate");
        assert_eq!(there(&q).await, 1, "{kind}");
    }
}

#[tokio::test]
async fn a_message_that_couldnt_be_stored_isnt_kept_once_its_sender_knows() {
    let (_b, vh, disk) = start().await;
    for kind in ["classic", "quorum"] {
        let q = declare(&vh, kind, kind, false).await;
        disk.0.send_replace(Disk::Fails);
        for _ in 0..3 {
            assert_eq!(send(&q).await.await, Ok(false), "{kind}");
        }
        // The queue's numbers don't wait until somebody asks it something.
        let counted = async {
            while q.shared.messages() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), counted).await.expect("still counted");
        assert_eq!(there(&q).await, 0, "{kind}: they're sent again");
        // This one's sender asked for no answer, so nobody sends it again.
        q.publish(job(), None).await.unwrap();
        assert_eq!(there(&q).await, 1, "{kind}");
        disk.0.send_replace(Disk::Writes);
        assert_eq!(send(&q).await.await, Ok(true), "{kind}");
        assert_eq!(there(&q).await, 2, "{kind}");
    }
}

#[tokio::test]
async fn an_exchange_confirms_a_duplicate_when_the_first_one_is_stored() {
    let (_b, vh, disk) = start().await;
    for kind in ["classic", "quorum"] {
        let q = declare(&vh, kind, kind, false).await;
        let ex = format!("once-{kind}");
        vh.declare_exchange(&ex, "x-message-deduplication", true, false, false, FieldTable::default(), false).await.unwrap();
        vh.bind(&ex, Dest::queue(kind), "jobs", FieldTable::default(), None).await.unwrap();

        disk.0.send_replace(Disk::Held);
        let mut first = send_to(&vh, &ex).await;
        let mut again = send_to(&vh, &ex).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(first.try_recv().is_err() && again.try_recv().is_err(), "{kind}: confirmed before it's stored");
        disk.0.send_replace(Disk::Fails);
        assert_eq!((first.await, again.await), (Ok(false), Ok(false)), "{kind}");
        assert_eq!(send_to(&vh, &ex).await.await, Ok(false), "{kind}: sent again while nothing can be stored");

        disk.0.send_replace(Disk::Held);
        let first = send_to(&vh, &ex).await;
        let again = send_to(&vh, &ex).await;
        disk.0.send_replace(Disk::Writes);
        assert_eq!((first.await, again.await), (Ok(true), Ok(true)), "{kind}: sent again");
        assert_eq!(send_to(&vh, &ex).await.await, Ok(true), "{kind}: a real duplicate");
        assert_eq!(there(&q).await, 1, "{kind}");
    }
}
