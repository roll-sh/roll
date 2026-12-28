//! A declared queue whose log can't be opened at once, and one that is told to stop.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::{Log, LogStore, MemStore};
use mq_core::meta::{self, MemMeta, MetaStore, kind};
use mq_core::queue::{ConfirmTicket, Outcome, QueueRef};
use mq_core::vhost::{DeclareQueue, VHost};
use mq_core::{Broker, BrokerConfig, FieldTable, Message, Properties};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

#[derive(Clone, Copy, PartialEq)]
enum Trouble {
    Refused,
    Panics,
    /// Until it's over, and then it opens.
    Hangs,
}

/// Logs in memory. Those whose key has `name` in it can't be opened until told otherwise.
struct Store {
    logs: Arc<MemStore>,
    trouble: Mutex<Option<(&'static str, Trouble)>>,
    tries: AtomicUsize,
}

#[async_trait::async_trait]
impl LogStore for Store {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        let trouble = *self.trouble.lock();
        if let Some((_, t)) = trouble.filter(|(name, _)| key.contains(name)) {
            self.tries.fetch_add(1, Ordering::Relaxed);
            match t {
                Trouble::Refused => anyhow::bail!("an object of the log isn't there"),
                Trouble::Panics => panic!("an entry of the log can't be read"),
                Trouble::Hangs => {
                    while self.trouble.lock().is_some_and(|(name, _)| key.contains(name)) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        }
        self.logs.open(key, epoch).await
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

/// A broker that starts with "jobs" (one message in it) and "others", both bound to the fanout
/// "all", and can't open "jobs".
async fn restarted(trouble: Trouble) -> (Arc<Broker>, Arc<VHost>, Arc<Store>) {
    let (b, vh, store, _) = restarted_on(trouble).await;
    (b, vh, store)
}

async fn restarted_on(trouble: Trouble) -> (Arc<Broker>, Arc<VHost>, Arc<Store>, Arc<MemMeta>) {
    let (meta, logs) = (MemMeta::new(), MemStore::new());
    let first = Broker::start(BrokerConfig::default(), meta.clone(), logs.clone()).await.unwrap();
    let vh = first.vhost("/").unwrap();
    vh.declare_exchange("all", "fanout", true, false, false, FieldTable::default(), false).await.unwrap();
    for name in ["jobs", "others"] {
        declare(&vh, name).await.unwrap();
        vh.bind("all", Dest::queue(name), "", FieldTable::default(), None).await.unwrap();
    }
    assert_eq!(publish(&vh, "", "first").await.await, Ok(true));
    first.stop().await;
    let store = Arc::new(Store { logs, trouble: Mutex::new(Some(("jobs", trouble))), tries: AtomicUsize::new(0) });
    let b = Broker::start(BrokerConfig::default(), meta.clone(), store.clone()).await.unwrap();
    let vh = b.vhost("/").unwrap();
    (b, vh, store, meta)
}

async fn declare(vh: &VHost, name: &str) -> mq_core::Result<QueueRef> {
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args: Default::default(), passive: false };
    vh.declare_queue(d).await.map(|d| d.queue)
}

/// As a client's channel does it.
async fn publish(vh: &VHost, exchange: &str, body: &'static str) -> oneshot::Receiver<bool> {
    let (tx, confirmed) = oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    let msg = Message::new(exchange, "jobs", Properties { delivery_mode: Some(2), ..Default::default() }, Bytes::from_static(body.as_bytes()));
    if let Some(t) = vh.publish(exchange, msg, Some(ticket)).await.unwrap().confirm {
        t.settle(true);
    }
    confirmed
}

async fn bodies(q: &QueueRef) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(d) = q.get(1, true).await.unwrap() {
        out.push(String::from_utf8(d.msg.body.to_vec()).unwrap());
    }
    out
}

#[tokio::test(start_paused = true)]
async fn what_is_sent_to_a_queue_that_opens_later_waits_for_it() {
    for trouble in [Trouble::Refused, Trouble::Panics] {
        let (_b, vh, store) = restarted(trouble).await;
        let mut direct = publish(&vh, "", "second").await;
        let mut fanout = publish(&vh, "all", "third").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(direct.try_recv().is_err() && fanout.try_recv().is_err(), "answered before the queue could be opened");
        assert_eq!(bodies(&vh.queue("others").unwrap()).await, ["third"], "the others go on");
        // A client that starts declares its queues: that's the same queue, and doesn't take long.
        let t = Instant::now();
        declare(&vh, "jobs").await.unwrap();
        assert!(t.elapsed() < Duration::from_secs(1));

        *store.trouble.lock() = None;
        assert_eq!((direct.await, fanout.await), (Ok(true), Ok(true)));
        assert_eq!(publish(&vh, "", "fourth").await.await, Ok(true));
        assert_eq!(bodies(&vh.queue("jobs").unwrap()).await, ["first", "second", "third", "fourth"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_queue_that_never_opens_refuses_and_holds_nothing_up() {
    let (b, vh, store) = restarted(Trouble::Refused).await;
    let began = Instant::now();
    let (direct, fanout) = (publish(&vh, "", "second").await, publish(&vh, "all", "third").await);
    assert_eq!((direct.await, fanout.await), (Ok(false), Ok(false)));
    assert!((29..=31).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
    // From then on at once.
    let t = Instant::now();
    assert_eq!(publish(&vh, "", "fourth").await.await, Ok(false));
    let q = vh.queue("jobs").unwrap();
    assert!(q.get(1, true).await.is_err());
    assert!(t.elapsed() < Duration::from_secs(1));
    let before = store.tries.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(60)).await;
    let tries = store.tries.load(Ordering::Relaxed) - before;
    assert!((10..=20).contains(&tries), "tried {tries} times in a minute");
    // It can be deleted, and declared anew.
    vh.delete_queue("jobs", false, false, None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    *store.trouble.lock() = None;
    declare(&vh, "jobs").await.unwrap();
    assert_eq!(publish(&vh, "", "fifth").await.await, Ok(true));
    assert_eq!(bodies(&vh.queue("jobs").unwrap()).await, ["fifth"]);
    b.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_broker_stops_while_a_queue_waits_to_be_opened() {
    let (b, vh, _store) = restarted(Trouble::Refused).await;
    let waiting = publish(&vh, "", "second").await;
    tokio::time::timeout(Duration::from_secs(5), b.stop()).await.expect("it stops");
    assert!(!waiting.await.unwrap_or(false));
}

/// Another node deletes the queue while this one is opening it.
#[tokio::test(start_paused = true)]
async fn a_queue_deleted_while_it_is_being_opened_stays_deleted() {
    let (b, vh, store, meta) = restarted_on(Trouble::Refused).await;
    *store.trouble.lock() = Some(("jobs", Trouble::Hangs));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let waiting = publish(&vh, "", "second").await;
    let key = meta::key(&["/", "jobs"]);
    meta.delete(kind::QUEUE, &key).await.unwrap();
    b.apply_change(kind::QUEUE, &key).await.unwrap();
    *store.trouble.lock() = None;
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(vh.queue("jobs").is_none());
    assert!(!waiting.await.unwrap_or(false));
}

/// A queue is declared on another node while the vhost wakes up here.
#[tokio::test(start_paused = true)]
async fn a_queue_declared_while_its_vhost_wakes_up_is_known() {
    // Whoever woke it may leave before all is done.
    for leaves in [false, true] {
        let (meta, logs) = (MemMeta::new(), MemStore::new());
        let other = Broker::start(BrokerConfig::default(), meta.clone(), logs.clone()).await.unwrap();
        let there = other.vhost("/").unwrap();
        there.declare_exchange("all", "fanout", true, false, false, FieldTable::default(), false).await.unwrap();
        declare(&there, "jobs").await.unwrap();
        let store = Arc::new(Store { logs, trouble: Mutex::new(Some(("jobs", Trouble::Hangs))), tries: AtomicUsize::new(0) });
        let sleepy = BrokerConfig { vhost_idle_suspend_ms: 300_000, ..Default::default() };
        let b = Broker::start(sleepy, meta.clone(), store.clone()).await.unwrap();
        let waking = tokio::spawn({
            let b = b.clone();
            async move { b.open_vhost("/").await.unwrap() }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let from = meta.changes_since(0).await.unwrap().1;
        declare(&there, "late").await.unwrap();
        there.bind("all", Dest::queue("late"), "", FieldTable::default(), None).await.unwrap();
        for c in meta.changes_since(from).await.unwrap().0 {
            b.apply_change(&c.kind, &c.key).await.unwrap();
        }
        // "late" takes its time as well.
        *store.trouble.lock() = Some(("late", Trouble::Hangs));
        tokio::time::sleep(Duration::from_secs(1)).await;
        if leaves {
            waking.abort();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        *store.trouble.lock() = None;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let vh = b.vhost("/").expect("awake");
        assert_eq!(publish(&vh, "all", "message").await.await, Ok(true));
        assert_eq!(bodies(&vh.queue("late").expect("declared")).await, ["message"]);
    }
}

/// What an exchange still names of a queue nobody has declared doesn't stop the others.
#[tokio::test(start_paused = true)]
async fn a_binding_without_its_queue_is_left_out() {
    let (meta, logs) = (MemMeta::new(), MemStore::new());
    let first = Broker::start(BrokerConfig::default(), meta.clone(), logs.clone()).await.unwrap();
    let vh = first.vhost("/").unwrap();
    vh.declare_exchange("all", "fanout", true, false, false, FieldTable::default(), false).await.unwrap();
    for name in ["jobs", "others"] {
        declare(&vh, name).await.unwrap();
        vh.bind("all", Dest::queue(name), "", FieldTable::default(), None).await.unwrap();
    }
    first.stop().await;
    meta.delete(kind::QUEUE, &meta::key(&["/", "jobs"])).await.unwrap();
    let b = Broker::start(BrokerConfig::default(), meta, logs).await.unwrap();
    let vh = b.vhost("/").unwrap();
    assert_eq!(publish(&vh, "all", "message").await.await, Ok(true));
    assert_eq!(bodies(&vh.queue("others").unwrap()).await, ["message"]);
}

/// A log whose front takes long to cut, an entry at a time.
struct Slow {
    log: Arc<dyn Log>,
    stopped: Arc<AtomicBool>,
    late: Arc<Mutex<Vec<&'static str>>>,
}

impl Slow {
    fn touched(&self, how: &'static str) {
        if self.stopped.load(Ordering::SeqCst) {
            self.late.lock().push(how);
        }
    }
}

#[async_trait::async_trait]
impl Log for Slow {
    async fn append(&self, entries: Vec<Bytes>) -> anyhow::Result<u64> {
        self.touched("append");
        self.log.append(entries).await
    }
    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, Bytes)>> {
        self.log.read(from, max, max_bytes).await
    }
    fn bounds(&self) -> (u64, u64) {
        self.log.bounds()
    }
    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        for _ in 0..1000 {
            self.touched("cut");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.log.truncate_prefix(before).await
    }
    fn bytes(&self) -> u64 {
        self.log.bytes()
    }
    async fn destroy(&self) -> anyhow::Result<()> {
        self.log.destroy().await
    }
}

struct SlowStore(Arc<MemStore>, Arc<AtomicBool>, Arc<Mutex<Vec<&'static str>>>);

#[async_trait::async_trait]
impl LogStore for SlowStore {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        Ok(Arc::new(Slow { log: self.0.open(key, epoch).await?, stopped: self.1.clone(), late: self.2.clone() }))
    }
    fn describe(&self) -> String {
        "slow memory".into()
    }
}

/// Once a queue says that it has stopped, its log is the next owner's.
#[tokio::test(start_paused = true)]
async fn a_queue_that_has_stopped_leaves_its_log_alone() {
    // Told to stop when it has just been opened, and in the middle of cutting the front.
    for wait in [0, 3000] {
        let (meta, logs) = (MemMeta::new(), MemStore::new());
        let first = Broker::start(BrokerConfig::default(), meta.clone(), logs.clone()).await.unwrap();
        let vh = first.vhost("/").unwrap();
        let q = declare(&vh, "jobs").await.unwrap();
        for _ in 0..3 {
            assert_eq!(publish(&vh, "", "message").await.await, Ok(true));
        }
        let mut seqs = Vec::new();
        for _ in 0..2 {
            seqs.push(q.get(1, false).await.unwrap().unwrap().seq);
        }
        q.settle(1, seqs, Outcome::Ack).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        first.stop().await;

        let (stopped, late) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(Vec::new())));
        let b = Broker::start(BrokerConfig::default(), meta, Arc::new(SlowStore(logs, stopped.clone(), late.clone()))).await.unwrap();
        let vh = b.vhost("/").unwrap();
        let q = vh.queue("jobs").unwrap();
        if wait > 0 {
            // Something to do, and then the cut.
            drop(publish(&vh, "", "more").await);
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        let t = Instant::now();
        q.stop().await;
        stopped.store(true, Ordering::SeqCst);
        assert!(t.elapsed() < Duration::from_secs(1), "the next owner waited {:?}", t.elapsed());
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(*late.lock(), Vec::<&str>::new(), "stopped after {wait} ms");
    }
}
