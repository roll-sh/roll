//! A message that moves from one queue to the next is in one of them whenever a server ends.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::{FileStore, Log, LogStore};
use mq_core::meta::SqliteMeta;
use mq_core::queue::{ConfirmTicket, Outcome, PublishResult, QueueRef};
use mq_core::vhost::{DeclareQueue, VHost};
use mq_core::{Broker, BrokerConfig, FieldTable, FieldValue, Message, Properties};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;

const LIVES_MS: i64 = 400;

/// What becomes of what the queue `failed` writes.
#[derive(Clone, Copy, PartialEq)]
enum Writes {
    Stored,
    /// Nothing comes back.
    Held,
    Refused,
}

/// Logs on disk.
struct Disk {
    files: Arc<FileStore>,
    writes: watch::Receiver<Writes>,
}

struct Slow {
    log: Arc<dyn Log>,
    writes: watch::Receiver<Writes>,
}

#[async_trait::async_trait]
impl Log for Slow {
    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        if *self.writes.clone().wait_for(|w| *w != Writes::Held).await? == Writes::Refused {
            anyhow::bail!("no space left on device");
        }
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
impl LogStore for Disk {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        let log = self.files.open(key, epoch).await?;
        Ok(if key.contains("/failed/") { Arc::new(Slow { log, writes: self.writes.clone() }) } else { log })
    }
    fn describe(&self) -> String {
        "files".into()
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let d = Dir(std::env::temp_dir().join(format!("mq-core-letters-{}", mq_core::rand_u64())));
        std::fs::create_dir_all(&d.0).unwrap();
        d
    }

    /// What a server that's killed now leaves on the disk.
    fn as_it_is(&self) -> Self {
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for e in std::fs::read_dir(from).unwrap() {
                let e = e.unwrap();
                let to = to.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    copy(&e.path(), &to);
                } else {
                    std::fs::copy(e.path(), to).unwrap();
                }
            }
        }
        let d = Dir::new();
        copy(&self.0, &d.0);
        d
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn start(dir: &Dir, writes: &watch::Sender<Writes>) -> (Arc<Broker>, Arc<VHost>) {
    let meta = SqliteMeta::open(&dir.0.join("meta.db")).unwrap();
    let logs = Arc::new(Disk { files: FileStore::new(dir.0.join("logs")), writes: writes.subscribe() });
    let b = Broker::start(BrokerConfig::default(), meta, logs).await.unwrap();
    let vh = b.vhost("/").unwrap();
    (b, vh)
}

fn word(s: &str) -> FieldValue {
    FieldValue::str(s.to_string())
}

async fn declare(vh: &VHost, name: &str, args: &[(&str, FieldValue)]) -> QueueRef {
    let args: FieldTable = args.iter().cloned().collect();
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args, passive: false };
    vh.declare_queue(d).await.unwrap().queue
}

fn persistent(body: &'static str, headers: &[(&str, FieldValue)]) -> Message {
    let headers = (!headers.is_empty()).then(|| headers.iter().cloned().collect());
    Message::new("", "jobs", Properties { delivery_mode: Some(2), headers, ..Default::default() }, Bytes::from_static(body.as_bytes()))
}

async fn bodies(q: &QueueRef) -> Vec<Bytes> {
    q.peek(0, 10).await.unwrap().into_iter().map(|p| p.msg.body.clone()).collect()
}

/// What's in `q` once something is, or after five seconds.
async fn arrived(q: &QueueRef) -> Vec<Bytes> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let got = bodies(q).await;
        if !got.is_empty() || Instant::now() > until {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_lettered_message_leaves_its_queue_once_the_next_one_has_it() {
    for kind in ["classic", "quorum"] {
        let (dir, writes) = (Dir::new(), watch::channel(Writes::Stored).0);
        let (_b, vh) = start(&dir, &writes).await;
        vh.declare_exchange("dlx", "fanout", true, false, false, FieldTable::new(), false).await.unwrap();
        let failed = declare(&vh, "failed", &[("x-queue-type", word(kind))]).await;
        vh.bind("dlx", Dest::queue("failed"), "", FieldTable::new(), None).await.unwrap();
        let q = declare(&vh, "jobs", &[("x-queue-type", word(kind)), ("x-dead-letter-exchange", word("dlx"))]).await;

        writes.send_replace(Writes::Held);
        let lives = Properties { delivery_mode: Some(2), expiration: Some(LIVES_MS.to_string()), ..Default::default() };
        let job = Message::new("", "jobs", lives, Bytes::from_static(b"job"));
        assert_eq!(q.publish_wait(Arc::new(job), None).await.unwrap(), PublishResult::Accepted);
        tokio::time::sleep(Duration::from_millis(LIVES_MS as u64)).await;
        until("its time runs out", || q.shared.messages() == 0).await;
        // The first queue goes on meanwhile: it stores, confirms and hands out.
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, q.publish_wait(Arc::new(persistent("another", &[])), None)).await.expect("the first queue waits for the next one").unwrap();
        let got = tokio::time::timeout(wait, q.get(1, true)).await.unwrap().unwrap().expect("a message to read");
        assert_eq!(&got.msg.body[..], b"another");
        tokio::time::sleep(Duration::from_millis(300)).await;

        let killed = dir.as_it_is();
        let free = watch::channel(Writes::Stored).0;
        let (_b2, vh2) = start(&killed, &free).await;
        assert_eq!(arrived(&vh2.queue("failed").unwrap()).await, [&b"job"[..]], "{kind}: after a kill");

        // And without one it's there once, and nowhere else.
        writes.send_replace(Writes::Stored);
        assert_eq!(arrived(&failed).await, [&b"job"[..]], "{kind}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!((bodies(&failed).await.len(), q.shared.messages()), (1, 0));
    }
}

/// A next queue with room for one message, whose storage fails for longer than one try.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queue_that_cant_store_isnt_a_full_one() {
    for kind in ["classic", "quorum"] {
        let (dir, writes) = (Dir::new(), watch::channel(Writes::Stored).0);
        let (_b, vh) = start(&dir, &writes).await;
        let small = [("x-queue-type", word(kind)), ("x-max-length", FieldValue::I64(1)), ("x-overflow", word("reject-publish"))];
        let failed = declare(&vh, "failed", &small).await;
        let q = declare(&vh, "jobs", &[("x-queue-type", word(kind)), ("x-dead-letter-exchange", word("")), ("x-dead-letter-routing-key", word("failed"))]).await;
        writes.send_replace(Writes::Refused);
        q.publish_wait(Arc::new(persistent("job", &[])), None).await.unwrap();
        let d = q.get(1, false).await.unwrap().expect("the message");
        q.settle(1, vec![d.seq], Outcome::Reject).await;
        tokio::time::sleep(Duration::from_millis(2500)).await;

        let killed = dir.as_it_is();
        let free = watch::channel(Writes::Stored).0;
        let (_b2, vh2) = start(&killed, &free).await;
        // The first queue still has it, and hands it out or passes it on.
        let (jobs, next) = (vh2.queue("jobs").unwrap(), vh2.queue("failed").unwrap());
        assert_eq!([bodies(&jobs).await, bodies(&next).await].concat(), [&b"job"[..]], "{kind}: after a kill");

        writes.send_replace(Writes::Stored);
        assert_eq!(arrived(&failed).await, [&b"job"[..]], "{kind}");
        assert_eq!(bodies(&failed).await.len(), 1, "{kind}: and nothing of the tries before");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_message_leaves_its_exchange_once_the_queue_has_it() {
    let (dir, writes) = (Dir::new(), watch::channel(Writes::Stored).0);
    let (_b, vh) = start(&dir, &writes).await;
    declare(&vh, "failed", &[]).await;
    vh.declare_exchange("later", "x-delayed-message", true, false, false, [("x-delayed-type", word("fanout"))].into_iter().collect(), false).await.unwrap();
    vh.bind("later", Dest::queue("failed"), "", FieldTable::new(), None).await.unwrap();
    writes.send_replace(Writes::Held);
    let (tx, stored) = tokio::sync::oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    vh.publish("later", persistent("job", &[("x-delay", FieldValue::I64(LIVES_MS))]), Some(ticket)).await.unwrap();
    assert!(stored.await.unwrap());
    tokio::time::sleep(Duration::from_millis(LIVES_MS as u64 + 500)).await;

    let killed = dir.as_it_is();
    let free = watch::channel(Writes::Stored).0;
    let (_b2, vh2) = start(&killed, &free).await;
    assert_eq!(arrived(&vh2.queue("failed").unwrap()).await, [&b"job"[..]]);
}

/// A queue whose dead letters come back to it, and that takes no duplicates.
#[tokio::test]
async fn a_message_that_comes_back_to_its_own_queue_is_there_once() {
    let (dir, writes) = (Dir::new(), watch::channel(Writes::Stored).0);
    let (_b, vh) = start(&dir, &writes).await;
    let q = declare(&vh, "jobs", &[("x-dead-letter-exchange", word("")), ("x-message-deduplication", FieldValue::Bool(true))]).await;
    q.publish_wait(Arc::new(persistent("job", &[("x-deduplication-header", word("one"))])), None).await.unwrap();
    for times in 1..=3 {
        let d = q.get(1, false).await.unwrap().expect("the message");
        q.settle(1, vec![d.seq], Outcome::Reject).await;
        // (The queue is asked itself: its counters may still be those from before the message was taken.)
        let back = async {
            loop {
                let p = q.peek(0, 10).await.unwrap();
                if !p.is_empty() {
                    return p;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let p = tokio::time::timeout(Duration::from_secs(10), back).await.expect("it comes back");
        assert_eq!(p.len(), 1);
        let deaths = p[0].msg.props.header("x-death").and_then(|v| v.as_array()).expect("x-death");
        assert_eq!((deaths.len(), deaths[0].as_table().and_then(|t| t.get_i64("count"))), (1, Some(times)));
    }
    // And no second one follows.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(q.peek(0, 10).await.unwrap().len(), 1);
}
