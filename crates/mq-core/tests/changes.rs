//! What other nodes change reaches this one, also when it can't be read or done at once.

use bytes::Bytes;
use mq_core::exchange::Dest;
use mq_core::log::{Log, LogStore, MemStore};
use mq_core::meta::{Change, MemMeta, MetaStore, kind};
use mq_core::queue::ConfirmTicket;
use mq_core::value::FieldValue as Arg;
use mq_core::policy::Policy;
use mq_core::vhost::{DeclareQueue, VHost, VHostInfo};
use mq_core::auth::{Permission, User};
use mq_core::{Broker, BrokerConfig, FieldTable, Message, Properties};
use parking_lot::Mutex;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// The nodes' metadata as this node reads it: some reads fail.
struct Meta {
    all: Arc<MemMeta>,
    /// `get`, `list`, `put` or `delete`, the kind, a part of the key, and how often.
    fails: Mutex<Vec<(&'static str, &'static str, &'static str, usize)>>,
    /// What one that fails takes, in seconds.
    takes: AtomicU64,
    /// How often a vhost's rows were listed.
    lists: AtomicU64,
    /// What `read` names whose answer takes five seconds to arrive, once.
    late: Mutex<Option<(&'static str, &'static str, &'static str)>>,
    /// How many ms every `get` takes, one after the other: there's one connection.
    each: AtomicU64,
    connection: tokio::sync::Mutex<()>,
    /// Reading this exchange's row panics, once.
    panics: Mutex<Option<&'static str>>,
}

impl Meta {
    fn new() -> Arc<Meta> {
        Arc::new(Meta { all: MemMeta::new(), fails: Mutex::default(), takes: AtomicU64::new(0), lists: AtomicU64::new(0), late: Mutex::default(), each: AtomicU64::new(0), connection: Default::default(), panics: Mutex::default() })
    }

    fn fail(&self, what: &'static str, kind: &'static str, key: &'static str, times: usize) {
        self.fails.lock().push((what, kind, key, times));
    }

    async fn arrives(&self, what: &str, kind: &str, key: &str) {
        let late = self.late.lock().take_if(|l| l.0 == what && l.1 == kind && key.contains(l.2)).is_some();
        if late {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    async fn read(&self, what: &str, kind: &str, key: &str) -> anyhow::Result<()> {
        let fails = self.fails.lock().iter_mut().find(|f| f.0 == what && f.1 == kind && key.contains(f.2) && f.3 > 0).map(|f| f.3 -= 1);
        if fails.is_some() {
            tokio::time::sleep(Duration::from_secs(self.takes.load(Ordering::Relaxed))).await;
            anyhow::bail!("connection closed");
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl MetaStore for Meta {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        self.read("get", kind, key).await?;
        let row = self.all.get(kind, key).await;
        let each = self.each.load(Ordering::Relaxed);
        if each > 0 {
            let _c = self.connection.lock().await;
            tokio::time::sleep(Duration::from_millis(each)).await;
        }
        if kind == kind::EXCHANGE && self.panics.lock().take_if(|x| key.ends_with(*x)).is_some() {
            panic!("on purpose");
        }
        self.arrives("get", kind, key).await;
        row
    }
    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        self.read("put", kind, key).await?;
        self.all.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.read("delete", kind, key).await?;
        self.all.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        self.all.list(kind).await
    }
    async fn list_vhost(&self, kind: &str, vhost: &str) -> anyhow::Result<Vec<(String, Value)>> {
        self.read("list", kind, vhost).await?;
        self.lists.fetch_add(1, Ordering::Relaxed);
        let rows = self.all.list_vhost(kind, vhost).await;
        self.arrives("list", kind, vhost).await;
        rows
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        if self.each.load(Ordering::Relaxed) > 0 {
            let _c = self.connection.lock().await;
            tokio::time::sleep(Duration::from_millis(self.each.load(Ordering::Relaxed))).await;
        }
        let written = self.all.cas(kind, key, expected, value).await;
        self.arrives("cas", kind, key).await;
        written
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

/// Two nodes with "/" awake: `there` everything is declared, `here` reads through `meta`.
struct Nodes {
    _other: Arc<Broker>,
    there: Arc<VHost>,
    b: Arc<Broker>,
    here: Arc<VHost>,
    meta: Arc<Meta>,
    from: i64,
}

impl Nodes {
    async fn start() -> Nodes {
        Nodes::start_with(MemStore::new()).await
    }

    async fn start_with(logs: Arc<dyn LogStore>) -> Nodes {
        let meta = Meta::new();
        let other = Broker::start(BrokerConfig::default(), meta.all.clone(), MemStore::new()).await.unwrap();
        let b = Broker::start(BrokerConfig::default(), meta.clone(), logs).await.unwrap();
        let from = meta.changes_since(0).await.unwrap().1;
        Nodes { there: other.vhost("/").unwrap(), _other: other, here: b.vhost("/").unwrap(), b, meta, from }
    }

    /// What `mq-cluster` does with the feed.
    async fn follow(&mut self) {
        let (changes, latest) = self.meta.changes_since(self.from).await.unwrap();
        self.b.apply_changes(changes).await;
        self.from = latest;
    }

    /// Until nothing is left to try again, or a minute is over.
    async fn settle(&mut self) {
        for _ in 0..60 {
            self.follow().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

async fn exchange(vh: &VHost, name: &str, kind: &str) {
    let mut args = FieldTable::new();
    if kind == "x-delayed-message" {
        args.insert("x-delayed-type", Arg::from("fanout"));
    }
    vh.declare_exchange(name, kind, true, false, false, args, false).await.unwrap();
}

async fn queue(vh: &VHost, name: &str) {
    let d = DeclareQueue { name: name.into(), durable: true, exclusive_owner: None, auto_delete: false, args: Default::default(), passive: false };
    vh.declare_queue(d).await.unwrap();
}

async fn bind(vh: &VHost, exchange: &str, queue: &str) {
    vh.bind(exchange, Dest::queue(queue), "", FieldTable::default(), None).await.unwrap();
}

/// How many queues it went to, and what its sender hears.
async fn publish(vh: &VHost, exchange: &str, delay: Option<i64>) -> (usize, bool) {
    let (tx, confirmed) = oneshot::channel();
    let ticket = ConfirmTicket::new(move |ok| {
        let _ = tx.send(ok);
    });
    let mut props = Properties { delivery_mode: Some(2), ..Default::default() };
    if let Some(ms) = delay {
        let mut headers = FieldTable::new();
        headers.insert("x-delay", Arg::from(ms));
        props.headers = Some(headers);
    }
    let sent = vh.publish(exchange, Message::new(exchange, "", props, Bytes::from_static(b"x")), Some(ticket)).await.unwrap();
    if let Some(t) = sent.confirm {
        t.settle(true);
    }
    (sent.routed, confirmed.await.unwrap_or(false))
}

#[tokio::test(start_paused = true)]
async fn a_change_that_cant_be_read_is_tried_again() {
    let failures: [&[(&str, &str, &str)]; 7] = [
        &[("get", kind::QUEUE, "jobs")],
        &[("get", kind::BINDING, "jobs")],
        // The bindings of an exchange, and those of a queue.
        &[("list", kind::BINDING, "/")],
        &[("list", kind::BINDING, "/"), ("list", kind::BINDING, "/")],
        // Its binding comes through, and has nothing to hold on to.
        &[("get", kind::EXCHANGE, "all")],
        &[("get", kind::EXCHANGE, "all"), ("get", kind::QUEUE, "jobs")],
        &[("get", kind::EXCHANGE, "all"), ("get", kind::QUEUE, "jobs"), ("get", kind::BINDING, "jobs")],
    ];
    for fails in failures {
        for declared_here_too in [false, true] {
            let mut n = Nodes::start().await;
            exchange(&n.there, "all", "fanout").await;
            queue(&n.there, "jobs").await;
            bind(&n.there, "all", "jobs").await;
            for (what, kind, key) in fails {
                n.meta.fail(what, kind, key, 1);
            }
            n.follow().await;
            assert!(n.b.picture.has_missed(), "{fails:?}");
            // Without its bindings it isn't shown: what's sent to them would go nowhere.
            assert_eq!(n.here.queue("jobs").is_none(), fails.iter().any(|f| f.1 == kind::QUEUE) || fails.len() == 2 && fails[0].0 == "list", "{fails:?}");
            if declared_here_too {
                // As clients do when they connect.
                exchange(&n.here, "all", "fanout").await;
            }
            n.settle().await;
            assert!(!n.b.picture.has_missed(), "{fails:?}");
            assert_eq!(publish(&n.here, "all", None).await, (1, true), "{fails:?}, declared here too: {declared_here_too}");
            assert_eq!(n.here.queue("jobs").unwrap().shared.messages(), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn changes_that_always_fail_hold_up_no_others() {
    let mut n = Nodes::start().await;
    for i in 0..6 {
        queue(&n.there, &format!("bad{i}")).await;
    }
    n.meta.fail("get", kind::QUEUE, "bad", usize::MAX);
    n.meta.takes.store(10, Ordering::Relaxed);
    n.follow().await;
    exchange(&n.there, "all", "fanout").await;
    queue(&n.there, "jobs").await;
    bind(&n.there, "all", "jobs").await;
    n.settle().await;
    assert_eq!(publish(&n.here, "all", None).await, (1, true));
    assert!(n.b.picture.has_missed());
}

#[tokio::test(start_paused = true)]
async fn a_queue_deleted_before_its_change_is_read_stays_deleted() {
    let mut n = Nodes::start().await;
    queue(&n.there, "jobs").await;
    n.meta.fail("get", kind::QUEUE, "jobs", 3);
    n.follow().await;
    n.there.delete_queue("jobs", false, false, None).await.unwrap();
    n.settle().await;
    assert!(n.here.queue("jobs").is_none());
    assert!(!n.b.picture.has_missed());
}

/// While the vhost wakes up its changes are kept, and one that fails afterwards is, too.
#[tokio::test(start_paused = true)]
async fn a_change_that_came_while_the_vhost_woke_up_is_tried_again() {
    let meta = Meta::new();
    let other = Broker::start(BrokerConfig::default(), meta.all.clone(), MemStore::new()).await.unwrap();
    let there = other.vhost("/").unwrap();
    exchange(&there, "all", "fanout").await;
    queue(&there, "slow").await;
    let logs = Arc::new(Logs { all: MemStore::new(), slow: "slow", fails: Mutex::new(("", 0)) });
    let b = Broker::start(BrokerConfig { vhost_idle_suspend_ms: 300_000, ..Default::default() }, meta.clone(), logs).await.unwrap();
    let waking = tokio::spawn({
        let b = b.clone();
        async move { b.open_vhost("/").await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let from = meta.changes_since(0).await.unwrap().1;
    queue(&there, "jobs").await;
    bind(&there, "all", "jobs").await;
    let changes = meta.changes_since(from).await.unwrap().0;
    b.apply_changes(changes).await;
    meta.fail("get", kind::BINDING, "jobs", 1);
    meta.fail("get", kind::QUEUE, "jobs", 1);
    let here = waking.await.unwrap();
    assert!(b.picture.has_missed());
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        b.apply_changes(Vec::new()).await;
    }
    assert_eq!(publish(&here, "all", None).await, (1, true));
}

/// Logs in memory: some take a second to open, some can't be opened for a while.
struct Logs {
    all: Arc<MemStore>,
    slow: &'static str,
    fails: Mutex<(&'static str, usize)>,
}

#[async_trait::async_trait]
impl LogStore for Logs {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        if key.contains(self.slow) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        {
            let mut f = self.fails.lock();
            if f.1 > 0 && key.starts_with(f.0) {
                f.1 -= 1;
                anyhow::bail!("an object of the log isn't there");
            }
        }
        self.all.open(key, epoch).await
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

/// Without its log a delayed exchange can't keep a message: it refuses it rather than sending it
/// on at once.
#[tokio::test(start_paused = true)]
async fn a_delayed_exchange_whose_log_opens_later_delays() {
    let logs = Arc::new(Logs { all: MemStore::new(), slow: "none", fails: Mutex::new(("d/", usize::MAX)) });
    let mut n = Nodes::start_with(logs.clone()).await;
    exchange(&n.there, "later", "x-delayed-message").await;
    queue(&n.there, "jobs").await;
    bind(&n.there, "later", "jobs").await;
    n.follow().await;
    assert!(!publish(&n.here, "later", Some(5_000)).await.1);
    assert_eq!(n.here.queue("jobs").unwrap().shared.messages(), 0);
    logs.fails.lock().1 = 0;
    n.settle().await;
    assert!(publish(&n.here, "later", Some(5_000)).await.1);
}

/// A vhost's bindings are read once for all the queues a node hears of, not once for each.
#[tokio::test(start_paused = true)]
async fn many_new_queues_read_the_bindings_once() {
    let mut n = Nodes::start().await;
    exchange(&n.there, "all", "fanout").await;
    for i in 0..50 {
        let name = format!("jobs{i}");
        queue(&n.there, &name).await;
        bind(&n.there, "all", &name).await;
    }
    n.meta.lists.store(0, Ordering::Relaxed);
    n.follow().await;
    assert_eq!(n.meta.lists.load(Ordering::Relaxed), 1);
    assert_eq!(publish(&n.here, "all", None).await, (50, true));
}

/// Deleted, declared and bound again before this node looks: it has the new queue, and it's bound.
#[tokio::test(start_paused = true)]
async fn a_queue_made_anew_is_bound_as_it_was_there() {
    let mut n = Nodes::start().await;
    exchange(&n.there, "all", "fanout").await;
    queue(&n.there, "jobs").await;
    bind(&n.there, "all", "jobs").await;
    n.follow().await;
    let first = n.here.queue("jobs").unwrap().meta.generation.clone();
    n.there.delete_queue("jobs", false, false, None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    queue(&n.there, "jobs").await;
    bind(&n.there, "all", "jobs").await;
    n.follow().await;
    assert_ne!(n.here.queue("jobs").unwrap().meta.generation, first);
    assert_eq!(publish(&n.here, "all", None).await, (1, true));
}

/// A queue whose row can't be deleted is still there for every other node. So it is here, too, and
/// whoever deleted it hears that.
#[tokio::test(start_paused = true)]
async fn a_queue_whose_row_can_not_be_deleted_is_still_there() {
    for times in [1, usize::MAX] {
        let n = Nodes::start().await;
        exchange(&n.here, "all", "fanout").await;
        queue(&n.here, "jobs").await;
        bind(&n.here, "all", "jobs").await;
        n.meta.fail("delete", kind::QUEUE, "jobs", times);
        let deleted = n.here.delete_queue("jobs", false, false, None).await;
        assert_eq!(deleted.is_ok(), times == 1, "{deleted:?}");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(n.here.queue("jobs").is_none(), times == 1);
        if times == 1 {
            continue;
        }
        assert_eq!(publish(&n.here, "all", None).await, (1, true));
        n.meta.fails.lock().clear();
        n.here.delete_queue("jobs", false, false, None).await.unwrap();
        assert!(n.here.queue("jobs").is_none() && n.meta.all.get(kind::QUEUE, "/\u{1f}jobs").await.unwrap().is_none());
    }
}

/// What the metadata didn't take isn't so on this node either.
#[tokio::test(start_paused = true)]
async fn what_fails_changes_nothing() {
    let n = Nodes::start().await;
    exchange(&n.here, "all", "fanout").await;
    queue(&n.here, "jobs").await;
    let to = || Dest::queue("jobs");
    n.meta.fail("put", kind::BINDING, "jobs", 1);
    assert!(n.here.bind("all", to(), "", FieldTable::default(), None).await.is_err());
    assert_eq!(publish(&n.here, "all", None).await, (0, true));
    bind(&n.here, "all", "jobs").await;
    assert_eq!(n.meta.all.list(kind::BINDING).await.unwrap().len(), 1, "the second try is stored");
    n.meta.fail("delete", kind::BINDING, "jobs", 1);
    assert!(n.here.unbind("all", to(), "", FieldTable::default(), None).await.is_err());
    assert_eq!(publish(&n.here, "all", None).await, (1, true));
    // What was never stored doesn't need the metadata to go.
    let d = DeclareQueue { name: "mine".into(), durable: false, exclusive_owner: None, auto_delete: false, args: Default::default(), passive: false };
    n.here.declare_queue(d).await.unwrap();
    bind(&n.here, "all", "mine").await;
    n.meta.fail("delete", kind::BINDING, "mine", 1);
    n.here.unbind("all", Dest::queue("mine"), "", FieldTable::default(), None).await.unwrap();
    n.meta.fail("delete", kind::EXCHANGE, "all", 1);
    assert!(n.here.delete_exchange("all", false).await.is_err());
    assert_eq!(publish(&n.here, "all", None).await, (1, true));
}

/// Clients that connect again declare what's there: that doesn't wait for a store that hangs.
#[tokio::test(start_paused = true)]
async fn what_is_there_is_declared_without_the_metadata() {
    let mut n = Nodes::start().await;
    exchange(&n.there, "all", "fanout").await;
    queue(&n.there, "jobs").await;
    bind(&n.there, "all", "jobs").await;
    n.follow().await;
    n.meta.fail("get", kind::EXCHANGE, "slow", 1);
    n.meta.takes.store(10, Ordering::Relaxed);
    exchange(&n.there, "slow", "fanout").await;
    let b = n.b.clone();
    let hangs = tokio::spawn(async move { b.apply_change(kind::EXCHANGE, "/\u{1f}slow").await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let began = Instant::now();
    exchange(&n.here, "all", "fanout").await;
    queue(&n.here, "jobs").await;
    bind(&n.here, "all", "jobs").await;
    assert_eq!(began.elapsed(), Duration::ZERO);
    assert!(hangs.await.unwrap().is_err());
}

/// Everyone else has a turn, whoever can go on already; those they start come after this one's next turn.
async fn others() {
    let mut had = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut had, true) {
            return std::task::Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await
}

/// A queue is deleted here, and for a moment its row is still there. Whoever declares it just then gets a new
/// one, what this node hears of the row doesn't bring the old one back, and one that another node declares as
/// soon as it can is found.
#[tokio::test(start_paused = true)]
async fn a_queue_that_is_being_deleted_is_not_there_any_more() {
    let key = "/\u{1f}jobs";
    for then in ["declared", "heard of", "declared elsewhere"] {
        let n = Nodes::start().await;
        queue(&n.here, "jobs").await;
        let old = n.here.queue("jobs").unwrap().meta.generation.clone();
        // (A task like the others, so that it has its turns with them.)
        let (row, here) = tokio::spawn(async move {
            let row = async || n.meta.all.get(kind::QUEUE, key).await.unwrap().map(|r| r["generation"].as_str().unwrap().to_string());
            let hears = |b: Arc<Broker>| tokio::spawn(async move { b.apply_change(kind::QUEUE, key).await.unwrap() });
            let deletes = tokio::spawn({
                let here = n.here.clone();
                async move { here.delete_queue("jobs", false, false, None).await }
            });
            while n.here.queue("jobs").is_some() {
                others().await;
            }
            assert!(row().await.is_some(), "{then}: its row is still there");
            match then {
                "declared" => queue(&n.here, "jobs").await,
                "heard of" => n.b.apply_change(kind::QUEUE, key).await.unwrap(),
                _ => {
                    // This node is about to look at the row already.
                    let hears = hears(n.b.clone());
                    while row().await.is_some() {
                        others().await;
                    }
                    queue(&n.there, "jobs").await;
                    hears.await.unwrap();
                    n.b.apply_change(kind::QUEUE, key).await.unwrap();
                }
            }
            deletes.await.unwrap().unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
            (row().await, n.here.queue("jobs").filter(|q| !q.is_deleted()).map(|q| q.meta.generation.clone()))
        })
        .await
        .unwrap();
        assert_eq!(here, row, "{then}: this node and the metadata agree");
        assert_eq!(row.is_some(), then != "heard of", "{then}");
        assert_ne!(row, Some(old), "{then}");
    }
}

/// Nobody knows whether the row is gone while the metadata doesn't answer: that's no yes.
#[tokio::test(start_paused = true)]
async fn a_deletion_the_metadata_does_not_answer_is_not_confirmed() {
    let n = Nodes::start().await;
    queue(&n.here, "jobs").await;
    n.meta.fail("delete", kind::QUEUE, "jobs", 1);
    n.meta.takes.store(60, Ordering::Relaxed);
    let e = n.here.delete_queue("jobs", false, false, None).await.unwrap_err();
    assert!(e.to_string().contains("may still be there"), "{e}");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(n.here.queue("jobs").is_some(), "it was, and is here again");
}

/// What `mq-cluster` does with the feed: it goes on reading while changes are applied.
fn take(n: &mut Nodes, changes: Vec<Change>) {
    n.from = changes.last().map_or(n.from, |c| c.version);
    n.b.take_changes(changes);
}

async fn new(n: &Nodes) -> Vec<Change> {
    n.meta.all.changes_since(n.from).await.unwrap().0
}

/// One vhost's change takes long to apply. Another vhost's come through meanwhile, and so does a user.
#[tokio::test(start_paused = true)]
async fn a_vhost_waits_for_no_other_vhosts_changes() {
    let mut n = Nodes::start().await;
    let calm = n._other.create_vhost(VHostInfo { name: "calm".into(), ..Default::default() }).await.unwrap();
    n.follow().await;
    *n.meta.late.lock() = Some(("get", kind::QUEUE, "jobs"));
    queue(&n.there, "jobs").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    exchange(&calm, "news", "fanout").await;
    n._other.put_user(User::new("ann", "secret", vec![])).await.unwrap();
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(n.here.queue("jobs").is_none(), "that one is still on its way");
    assert!(n.b.vhost("calm").unwrap().exchange("news").is_some());
    assert!(n.b.user("ann").is_some());
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(n.here.queue("jobs").is_some());
}

/// Many vhosts are stuck, each with a hundred changes behind it: in some somebody has the lock and doesn't let go, in others
/// a queue doesn't open. The metadata is asked over one connection. A calm vhost's change comes through all the same.
#[tokio::test(start_paused = true)]
async fn vhosts_that_are_stuck_or_never_end_hold_up_no_other() {
    let logs = Arc::new(Logs { all: MemStore::new(), slow: "never", fails: Mutex::new(("", 0)) });
    let mut n = Nodes::start_with(logs).await;
    let mut busy = Vec::new();
    for i in 0..60 {
        busy.push(n._other.create_vhost(VHostInfo { name: format!("busy{i}"), ..Default::default() }).await.unwrap());
    }
    let calm = n._other.create_vhost(VHostInfo { name: "calm".into(), ..Default::default() }).await.unwrap();
    n.follow().await;
    n.meta.each.store(3, Ordering::Relaxed);
    // Whoever declares here has the lock until the metadata answers, and that's in five seconds.
    let mut held = Vec::new();
    for i in 0..20 {
        *n.meta.late.lock() = Some(("cas", kind::QUEUE, "held"));
        let vh = n.b.vhost(&format!("busy{i}")).unwrap();
        held.push(tokio::spawn(async move { queue(&vh, "held").await }));
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(n.meta.late.lock().is_none(), "it's at it");
    }
    for (i, vh) in busy.iter().enumerate() {
        if (20..40).contains(&i) {
            queue(vh, "never").await;
        }
        for x in 0..100 {
            exchange(vh, &format!("x{x}"), "fanout").await;
        }
    }
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(500)).await;
    exchange(&calm, "news", "fanout").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    let began = Instant::now();
    while n.b.vhost("calm").unwrap().exchange("news").is_none() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(began.elapsed() < Duration::from_secs(2), "after {:?}", began.elapsed());
    assert!(n.b.vhost("busy0").unwrap().exchange("x99").is_none(), "those are still at it");
}

/// A thousand vhosts have changed at once, as when a node was away for a while. A client that declares a queue meanwhile isn't
/// behind all of them.
#[tokio::test(start_paused = true)]
async fn a_client_is_not_behind_every_vhost_that_changed() {
    let mut n = Nodes::start().await;
    let mut many = Vec::new();
    for i in 0..1000 {
        many.push(n._other.create_vhost(VHostInfo { name: format!("v{i}"), ..Default::default() }).await.unwrap());
    }
    n.follow().await;
    for vh in &many {
        exchange(vh, "news", "fanout").await;
    }
    n.meta.each.store(3, Ordering::Relaxed);
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let began = Instant::now();
    queue(&n.here, "jobs").await;
    assert!(began.elapsed() < Duration::from_millis(100), "after {:?}", began.elapsed());
    assert!(n.b.vhost("v999").unwrap().exchange("news").is_none(), "they're still at it");
    n.settle().await;
    assert!(n.b.vhost("v999").unwrap().exchange("news").is_some());
}

/// The broker stops while a queue that another node declared is being opened, with another one behind it: neither runs on.
#[tokio::test(start_paused = true)]
async fn a_node_that_stops_opens_no_queue_any_more() {
    let logs = Arc::new(Logs { all: MemStore::new(), slow: "slow", fails: Mutex::new(("", 0)) });
    let mut n = Nodes::start_with(logs).await;
    queue(&n.there, "slow1").await;
    queue(&n.there, "slow2").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    n.b.stop().await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(["slow1", "slow2"].iter().all(|q| n.here.queue(q).is_none_or(|q| q.is_deleted())));
}

/// Applying one change panics. What comes after it in the same vhost is applied, and so is that one, the next time.
#[tokio::test(start_paused = true)]
async fn a_change_that_panics_ends_nothing_else() {
    let mut n = Nodes::start().await;
    *n.meta.panics.lock() = Some("all");
    exchange(&n.there, "all", "fanout").await;
    queue(&n.there, "jobs").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::timeout(Duration::from_secs(600), n.settle()).await.expect("somebody is said to be at work who isn't");
    assert!(n.here.queue("jobs").is_some() && n.here.exchange("all").is_some());
    assert!(!n.b.picture.has_missed());
}

/// A vhost is being created here when a queue is declared in it elsewhere: its rows have been read by then.
#[tokio::test(start_paused = true)]
async fn a_queue_in_a_vhost_that_is_being_created_is_found() {
    let mut n = Nodes::start().await;
    let there = n._other.create_vhost(VHostInfo { name: "new".into(), ..Default::default() }).await.unwrap();
    *n.meta.late.lock() = Some(("list", kind::QUEUE, "new"));
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    queue(&there, "jobs").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(n.b.vhost("new").unwrap().queue("jobs").is_some());
}

/// A vhost is deleted and made again, with permissions. This node is still busy with the first one's end.
#[tokio::test(start_paused = true)]
async fn permissions_given_anew_outlive_the_vhost_that_was_deleted() {
    let mut n = Nodes::start().await;
    let all = || Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() };
    n._other.create_vhost(VHostInfo { name: "shop".into(), ..Default::default() }).await.unwrap();
    n.follow().await;
    n._other.delete_vhost("shop").await.unwrap();
    *n.meta.late.lock() = Some(("get", kind::VHOST, "shop"));
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    n._other.create_vhost(VHostInfo { name: "shop".into(), ..Default::default() }).await.unwrap();
    n._other.set_permission(&n._other.of("shop").unwrap(), "guest", all()).await.unwrap();
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(n.b.vhost("shop").is_some() && n.b.permission("shop", "guest").is_some());
}

/// A policy comes while a queue it's for is being opened.
#[tokio::test(start_paused = true)]
async fn a_queue_that_is_being_opened_gets_the_policy_that_comes_meanwhile() {
    let logs = Arc::new(Logs { all: MemStore::new(), slow: "slow", fails: Mutex::new(("", 0)) });
    let mut n = Nodes::start_with(logs).await;
    queue(&n.there, "slow").await;
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let short = Policy { vhost: "/".into(), name: "short".into(), pattern: ".*".into(), apply_to: "queues".into(), definition: serde_json::json!({ "max-length": 1 }), priority: 0 };
    n._other.put_policy(&n._other.of("/").unwrap(), short, false).await.unwrap();
    let changes = new(&n).await;
    take(&mut n, changes);
    tokio::time::sleep(Duration::from_secs(20)).await;
    for _ in 0..3 {
        n.here.publish_to_queue("slow", Arc::new(Message::new("", "slow", Properties::default(), Bytes::from_static(b"x"))), None).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(n.here.queue("slow").unwrap().shared.messages(), 1);
}

/// A node of a later version has put a field into some rows that this one doesn't know. It's still there after this one has written them,
/// and goes when what the row stands for is deleted.
#[tokio::test(start_paused = true)]
async fn a_rows_fields_that_a_node_does_not_know_stay() {
    let n = Nodes::start().await;
    let (b, meta) = (&n.b, &n.meta.all);
    let shop = |description: &str| VHostInfo { name: "shop".into(), description: description.into(), ..Default::default() };
    let user = |password: &str| User::new("ann", password, vec![]);
    let may = |write: &str| Permission { configure: ".*".into(), write: write.into(), read: ".*".into() };
    let policy = |n: i64| -> Policy { serde_json::from_value(serde_json::json!({"vhost": "shop", "name": "p", "pattern": ".*", "definition": {"max-length": n}})).unwrap() };
    b.create_vhost(shop("first")).await.unwrap();
    b.put_user(user("one")).await.unwrap();
    b.set_permission(&b.of("shop").unwrap(), "ann", may("a")).await.unwrap();
    b.put_policy(&b.of("shop").unwrap(), policy(1), false).await.unwrap();
    b.put_policy(&b.of("shop").unwrap(), policy(1), true).await.unwrap();
    let of_shop = mq_core::meta::key(&["shop", "ann"]);
    let its_policy = mq_core::meta::key(&["shop", "p"]);
    let rows = [(kind::VHOST, "shop"), (kind::USER, "ann"), (kind::PERMISSION, &*of_shop), (kind::POLICY, &*its_policy), (kind::OPERATOR_POLICY, &*its_policy)];
    for (kind, key) in rows {
        let mut row = meta.get(kind, key).await.unwrap().unwrap();
        row["later"] = kind.into();
        meta.put(kind, key, &row).await.unwrap();
    }
    b.change_vhost_limits(&b.of("shop").unwrap(), |l| _ = l.insert("max-queues".into(), 7)).await.unwrap();
    let row = meta.get(kind::VHOST, "shop").await.unwrap().unwrap();
    assert_eq!((&row["later"], &row["limits"]["max-queues"]), (&kind::VHOST.into(), &7.into()));
    b.create_vhost(shop("second")).await.unwrap();
    b.put_user(user("two")).await.unwrap();
    b.set_permission(&b.of("shop").unwrap(), "ann", may("b")).await.unwrap();
    b.put_policy(&b.of("shop").unwrap(), policy(2), false).await.unwrap();
    b.put_policy(&b.of("shop").unwrap(), policy(2), true).await.unwrap();
    for (kind, key) in rows {
        assert_eq!(meta.get(kind, key).await.unwrap().unwrap()["later"], kind, "{kind}");
    }
    let said = |row: Option<serde_json::Value>, field: &str| row.unwrap()[field].clone();
    assert_eq!(said(meta.get(kind::VHOST, "shop").await.unwrap(), "description"), "second");
    assert_eq!(said(meta.get(kind::PERMISSION, &of_shop).await.unwrap(), "write"), "b");
    assert_eq!(said(meta.get(kind::POLICY, &its_policy).await.unwrap(), "definition")["max-length"], 2);
    b.delete_vhost("shop").await.unwrap();
    b.create_vhost(shop("third")).await.unwrap();
    assert!(said(meta.get(kind::VHOST, "shop").await.unwrap(), "later").is_null(), "another vhost of that name has nothing of it");
}
