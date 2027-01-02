//! Three nodes in one process, on roll-cluster. Each node runs on its own Tokio runtime with its
//! own internal API (the RPC route), roll-cluster membership and log store, so killing a node
//! (its membership dies without cleanup, its runtime shuts down) drops every task and socket it
//! had, like a crashed machine. Nodes share one metadata store (standing in for the system
//! database) and one object store (standing in for S3), which each node's object log
//! (`S3ExpressStore`, group commit on, as on the fleet) writes with put-if-absent. Leases are on
//! roll-cluster's memory backend, and the failover test also runs on DynamoDB Local. Clients
//! are unmodified AMQP clients (lapin).

use futures::StreamExt;
use lapin::options::*;
use lapin::types::{AMQPValue, FieldTable};
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties};
use mq_cluster::{Cluster, ClusterConfig};
use mq_core::log::{Log, LogStore};
use mq_core::meta::{MemMeta, MetaStore};
use mq_core::queue::{ConsumerSink, ConsumerSpec};
use mq_core::{Broker, BrokerConfig};
use roll_cluster::backend::{Confirmed, Holder, LeaseState, Member, Registration, Timing};
use roll_cluster::{Backend, DynamoDb, DynamoDbConfig, Memory, MemoryStore};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const SECRET: &[u8] = b"queues cluster test secret, 32 b";

enum Leases {
    Memory(MemoryStore),
    Far(MemoryStore, Arc<Line>),
    Dynamo { endpoint: String, table: String },
}

/// What the nodes of one test share.
struct Env {
    leases: Leases,
    meta: Arc<dyn MetaStore>,
    objects: Arc<dyn object_store::ObjectStore>,
    /// Instead of a node's own on `objects`.
    logs: Option<Arc<dyn LogStore>>,
    /// How long a node may take to hand a lease on, if not the tests' 1.5 s.
    handoff: Option<Duration>,
    /// How long the leases of these nodes last, if not as long as in the tests otherwise.
    lease: Option<(Duration, &'static [&'static str])>,
    /// After how many ms a node lets go of a vhost that nobody uses, as in production: it loads those only when somebody comes.
    idle: u64,
}

/// What a lease store does for all its nodes, one request after the other.
#[derive(Default)]
struct Line {
    turn: parking_lot::Mutex<()>,
    /// How often it was asked who holds a lease.
    asked: AtomicUsize,
    /// It gives no answer to that while this is set, and how many wait for one.
    silent: AtomicBool,
    waiting: AtomicUsize,
    /// `b`'s renewal is done but not answered while this is set, and whether it waits for that.
    hold: AtomicBool,
    held: AtomicBool,
}

/// A lease store that does about three hundred requests a second, as the node of this name has it.
struct FarStore(Memory, Arc<Line>, String);

impl FarStore {
    fn request(&self) {
        let turn = self.1.turn.lock();
        std::thread::sleep(Duration::from_millis(3));
        // To whoever has waited longest.
        parking_lot::MutexGuard::unlock_fair(turn);
    }
}

impl Backend for FarStore {
    fn name(&self) -> &'static str {
        "far"
    }
    fn join(&self, me: &Registration, t: Timing) -> roll_cluster::Result<()> {
        self.0.join(me, t)
    }
    fn heartbeat(&self, draining: bool) -> roll_cluster::Result<()> {
        self.0.heartbeat(draining)
    }
    fn members(&self) -> roll_cluster::Result<Vec<Member>> {
        self.request();
        self.0.members()
    }
    fn set_draining(&self, draining: bool) -> roll_cluster::Result<()> {
        self.0.set_draining(draining)
    }
    fn renew(&self) -> roll_cluster::Result<Confirmed> {
        self.request();
        let answer = self.0.renew();
        while self.2 == "b" && self.1.hold.load(Ordering::SeqCst) {
            self.1.held.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
        }
        answer
    }
    fn acquire(&self, keys: &[String]) -> roll_cluster::Result<Confirmed> {
        // As DynamoDB's does it: read the lease, take it, write it down with the node.
        keys.iter().for_each(|_| (0..3).for_each(|_| self.request()));
        self.0.acquire(keys)
    }
    fn release(&self, leases: &[(String, i64)]) -> roll_cluster::Result<()> {
        self.0.release(leases)
    }
    fn delete(&self, leases: &[(String, i64)]) -> roll_cluster::Result<()> {
        self.0.delete(leases)
    }
    fn sweep(&self, page: usize) -> roll_cluster::Result<(Vec<String>, bool)> {
        self.request();
        self.0.sweep(page)
    }
    fn lookup(&self, key: &str) -> roll_cluster::Result<Holder> {
        self.1.asked.fetch_add(1, Ordering::SeqCst);
        self.1.waiting.fetch_add(1, Ordering::SeqCst);
        while self.1.silent.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.1.waiting.fetch_sub(1, Ordering::SeqCst);
        self.request();
        self.0.lookup(key)
    }
    fn leave(&self, released_all: bool) -> roll_cluster::Result<()> {
        self.0.leave(released_all)
    }
    fn cleanup(&self) -> roll_cluster::Result<()> {
        self.0.cleanup()
    }
    fn holder(&self, key: &str) -> roll_cluster::Result<Option<(String, i64)>> {
        self.0.holder(key)
    }
    fn state(&self, key: &str) -> roll_cluster::Result<Option<LeaseState>> {
        self.0.state(key)
    }
}

impl Env {
    fn memory() -> Env {
        logs_on();
        Env { leases: Leases::Memory(MemoryStore::new()), meta: MemMeta::new(), objects: Arc::new(object_store::memory::InMemory::new()), logs: None, handoff: None, lease: None, idle: 0 }
    }

    /// On DynamoDB Local, or `None` (with a message) when it isn't available.
    fn dynamodb(name: &str) -> Option<Env> {
        logs_on();
        let endpoint = dynamodb_endpoint()?;
        let table = format!("q-{name}-{:x}", mq_core::rand_u64());
        Some(Env { leases: Leases::Dynamo { endpoint, table }, meta: MemMeta::new(), objects: Arc::new(object_store::memory::InMemory::new()), logs: None, handoff: None, lease: None, idle: 0 })
    }

    fn backend(&self, id: &str) -> Box<dyn Backend> {
        match &self.leases {
            Leases::Memory(m) => Box::new(Memory::new(m.clone())),
            Leases::Far(m, line) => Box::new(FarStore(Memory::new(m.clone()), line.clone(), id.into())),
            Leases::Dynamo { endpoint, table } => {
                let mut c = DynamoDbConfig::new(table.clone());
                c.endpoint = Some(endpoint.clone());
                c.create_table = true;
                Box::new(DynamoDb::connect(c).unwrap())
            }
        }
    }

    /// roll-cluster's test timings (leases of 1.5 s), twice as long on DynamoDB Local.
    fn timings(&self, mut c: roll_cluster::ClusterConfig) -> roll_cluster::ClusterConfig {
        if matches!(self.leases, Leases::Dynamo { .. }) {
            for d in [&mut c.heartbeat, &mut c.node_ttl, &mut c.lease_ttl, &mut c.renew_every, &mut c.lease_margin, &mut c.sweep_every, &mut c.rebalance_every, &mut c.handoff_timeout] {
                *d *= 2;
            }
        }
        c.handoff_timeout = self.handoff.unwrap_or(c.handoff_timeout);
        if let Some((lasts, _)) = self.lease.filter(|(_, of)| of.contains(&c.node_id.as_str())) {
            c.lease_ttl = lasts;
        }
        // The leases of the node that dies there run on: nobody can have its queues meanwhile.
        if matches!(self.leases, Leases::Far(..)) && c.node_id == "b" {
            c.lease_ttl = Duration::from_secs(30);
        }
        c
    }

    /// A node's own object log on the shared bucket, as a separate process would have.
    fn logs(&self) -> Arc<dyn LogStore> {
        if let Some(l) = &self.logs {
            return l.clone();
        }
        let cfg = mq_storage::ExpressConfig { group: Some(mq_storage::GroupConfig::default()), ..mq_storage::ExpressConfig::new(self.objects.clone(), "logs") };
        mq_storage::S3ExpressStore::new(cfg)
    }
}

/// The lease store of an environment, for a node that has other things of its own.
fn memory_of(env: &Env) -> MemoryStore {
    match &env.leases {
        Leases::Memory(m) => m.clone(),
        _ => panic!("another store"),
    }
}

fn logs_on() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "mq_cluster=info,roll_cluster=info,mq_core=warn,mq_storage=info".into());
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_test_writer().try_init();
}

struct Node {
    rt: Option<Runtime>,
    url: String,
    /// RabbitMQ Stream protocol listener.
    stream_port: u16,
    /// The stream protocol's server (the edge hands it connections).
    stream: mq_stream::Handle,
    nodes: Arc<roll_cluster::Cluster>,
    cluster: Arc<Cluster>,
    broker: Arc<Broker>,
}

impl Node {
    fn start(env: &Env, id: &str) -> Node {
        Node::start_with(env, id, None)
    }

    /// With `front`, other nodes reach this one's internal API through a proxy on that runtime
    /// that can go silent ([`cuttable`]).
    fn start_with(env: &Env, id: &str, front: Option<(&Runtime, Arc<Cut>)>) -> Node {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (api, stream_listener) = rt.block_on(async { (tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()) });
        let stream_addr = stream_listener.local_addr().unwrap();
        let api_addr = api.local_addr().unwrap();
        let advertise = match front {
            Some((on, cut)) => format!("http://{}", on.block_on(cuttable(api_addr, cut))),
            None => format!("http://{api_addr}"),
        };
        let nodes = roll_cluster::Cluster::join(env.backend(id), env.timings(roll_cluster::ClusterConfig::for_tests(id, advertise, SECRET))).unwrap();
        let (meta, logs) = (env.meta.clone(), env.logs());
        let config = ClusterConfig { listeners: [("stream".to_string(), stream_addr)].into(), follow: Duration::from_millis(30) };
        let (n, idle) = (nodes.clone(), env.idle);
        let (url, cluster, broker, stream) = rt.block_on(async move {
            let cluster = Cluster::join(n, config, meta.clone(), logs.clone()).await.unwrap();
            let bc = BrokerConfig { node_name: format!("rabbit@{id}"), vhost_idle_suspend_ms: idle, ..Default::default() };
            let broker = Broker::start_with_placement(bc, meta, logs, Some(cluster.placement())).await.unwrap();
            cluster.attach(&broker);
            tokio::spawn(axum::serve(api, cluster.routes()).into_future());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let b = broker.clone();
            tokio::spawn(async move {
                let _ = mq_amqp::serve_listener(b, listener, mq_amqp::ServerConfig { listen: addr, amqp10: None }).await;
            });
            let sc = mq_stream::Config { advertised_host: "127.0.0.1".into(), advertised_port: stream_addr.port(), ..mq_stream::Config::new(stream_addr) };
            let stream = mq_stream::start(broker.clone(), sc).await;
            let s = stream.clone();
            tokio::spawn(async move { s.serve_listener(stream_listener).await });
            (format!("amqp://guest:guest@{addr}/%2f"), cluster, broker, stream)
        });
        Node { rt: Some(rt), url, stream_port: stream_addr.port(), stream, nodes, cluster, broker }
    }

    /// Crash: membership stops without a word (its leases lapse), and every task and socket of
    /// this node goes away at once.
    fn kill(&mut self) {
        self.nodes.fault_kill();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }

    /// Run `f` on this node's runtime (from any other runtime).
    fn spawn<T: Send + 'static>(&self, f: impl std::future::Future<Output = T> + Send + 'static) -> tokio::task::JoinHandle<T> {
        self.rt.as_ref().unwrap().spawn(f)
    }

    fn owns(&self, queue: &str) -> bool {
        self.cluster.owned_keys().contains(&mq_cluster::queue_key("/", queue, 0))
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A machine that can die without a word, as the other nodes see it ([`cuttable`]).
#[derive(Default)]
struct Cut {
    /// Nothing passes in either direction any more, and nothing closes (no FIN, no RST).
    silent: AtomicBool,
    /// It hears the others, and they don't hear it.
    mute: AtomicBool,
    /// What it says takes so many ms longer.
    late: AtomicU64,
    /// Every connection breaks.
    sever: tokio::sync::Notify,
    /// Connections the other nodes still have to it.
    open: AtomicUsize,
    /// How often something came from them.
    came: AtomicUsize,
}

/// A TCP proxy to `to` that `cut` can silence.
async fn cuttable(to: std::net::SocketAddr, cut: Arc<Cut>) -> std::net::SocketAddr {
    /// `counted`: `r` is the other nodes' side.
    async fn pump(mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, cut: Arc<Cut>, counted: bool) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = vec![0u8; 64 << 10];
        loop {
            let n = tokio::select! {
                n = r.read(&mut buf) => n.unwrap_or(0),
                _ = cut.sever.notified() => return,
            };
            let silent = cut.silent.load(Ordering::SeqCst) || !counted && cut.mute.load(Ordering::SeqCst);
            if n == 0 && counted {
                cut.open.fetch_sub(1, Ordering::SeqCst);
            }
            if counted {
                cut.came.fetch_add(1, Ordering::SeqCst);
            }
            if silent && n > 0 {
                continue;
            }
            if n == 0 && silent {
                // The other side isn't told.
                std::future::pending::<()>().await;
            }
            if !counted {
                tokio::time::sleep(Duration::from_millis(cut.late.load(Ordering::SeqCst))).await;
            }
            if n == 0 || w.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = l.accept().await {
            let Ok(server) = tokio::net::TcpStream::connect(to).await else { continue };
            let ((cr, cw), (sr, sw)) = (client.into_split(), server.into_split());
            cut.open.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(pump(cr, sw, cut.clone(), true));
            tokio::spawn(pump(sr, cw, cut.clone(), false));
        }
    });
    at
}

async fn channel(url: &str) -> (Connection, Channel) {
    let c = Connection::connect(url, ConnectionProperties::default()).await.unwrap();
    let ch = c.create_channel().await.unwrap();
    (c, ch)
}

fn quorum() -> FieldTable {
    let mut t = FieldTable::default();
    t.insert("x-queue-type".into(), AMQPValue::LongString("quorum".into()));
    t
}

async fn declare(ch: &Channel, name: &str) {
    ch.queue_declare(name.into(), QueueDeclareOptions { durable: true, ..Default::default() }, quorum()).await.unwrap();
}

async fn wait_until(what: &str, timeout: Duration, mut f: impl AsyncFnMut() -> bool) {
    let t = Instant::now();
    while t.elapsed() < timeout {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Wait until `node` knows queue `name` (through the change feed).
async fn known_on(node: &Node, name: &str) {
    wait_until(&format!("{name} on {}", node.nodes.node_id()), Duration::from_secs(5), async || {
        let (_x, ch) = channel(&node.url).await;
        ch.queue_declare(name.into(), QueueDeclareOptions { passive: true, ..Default::default() }, FieldTable::default()).await.is_ok()
    })
    .await;
}

/// Publish `ids` with confirms through `ch`, returning the ids the broker confirmed.
async fn publish_confirmed(ch: &Channel, queue: &str, ids: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut ok = Vec::new();
    for i in ids {
        let props = BasicProperties::default().with_delivery_mode(2).with_message_id(i.to_string().into());
        let Ok(confirm) = ch.basic_publish("".into(), queue.into(), BasicPublishOptions::default(), i.to_string().as_bytes(), props).await else { break };
        match tokio::time::timeout(Duration::from_secs(10), confirm).await {
            Ok(Ok(c)) if c.is_ack() => ok.push(i),
            _ => {}
        }
    }
    ok
}

/// Consume until `want` distinct ids have arrived (or time out); returns the ids seen.
async fn consume_ids(url: &str, queue: &str, want: usize, timeout: Duration) -> HashSet<u32> {
    let (_c, ch) = channel(url).await;
    ch.basic_qos(200, BasicQosOptions::default()).await.unwrap();
    let mut consumer = ch.basic_consume(queue.into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
    let mut seen = HashSet::new();
    let t = Instant::now();
    while seen.len() < want && t.elapsed() < timeout {
        let Ok(Some(Ok(d))) = tokio::time::timeout(Duration::from_millis(500), consumer.next()).await else { continue };
        seen.insert(std::str::from_utf8(&d.data).unwrap().parse().unwrap());
        d.ack(BasicAckOptions::default()).await.unwrap();
    }
    seen
}

#[test]
fn queues_are_reachable_from_every_node() {
    let env = Env::memory();
    let (a, b, c) = (Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        declare(&cha, "orders").await;
        cha.exchange_declare("events".into(), lapin::ExchangeKind::Topic, ExchangeDeclareOptions { durable: true, ..Default::default() }, FieldTable::default())
            .await
            .unwrap();
        cha.queue_bind("orders".into(), "events".into(), "order.*".into(), QueueBindOptions::default(), FieldTable::default()).await.unwrap();
        wait_until("one owner", Duration::from_secs(5), async || [&a, &b, &c].iter().filter(|n| n.owns("orders")).count() == 1).await;

        // Topology reaches the other nodes through the change feed.
        known_on(&c, "orders").await;
        let (_cc, chc) = channel(&c.url).await;

        // Publish on b through the topic exchange, consume on c, wherever the queue runs.
        let (_cb, chb) = channel(&b.url).await;
        wait_until("binding on b", Duration::from_secs(3), async || {
            chb.confirm_select(ConfirmSelectOptions::default()).await.ok();
            let c = chb
                .basic_publish("events".into(), "order.created".into(), BasicPublishOptions { mandatory: true, ..Default::default() }, b"probe", BasicProperties::default())
                .await
                .unwrap()
                .await
                .unwrap();
            c.is_ack() && c.take_message().is_none()
        })
        .await;
        let got = chc.basic_get("orders".into(), BasicGetOptions { no_ack: true }).await.unwrap().expect("probe");
        assert_eq!(got.data, b"probe");

        let (_cb2, pub_ch) = channel(&b.url).await;
        pub_ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let sent = publish_confirmed(&pub_ch, "orders", 0..2000).await;
        assert_eq!(sent.len(), 2000);
        let seen = consume_ids(&c.url, "orders", 2000, Duration::from_secs(90)).await;
        assert_eq!(seen.len(), 2000, "every message delivered across nodes");

        // Counters on non-owners follow the owner within a moment; a delete from any node removes
        // the queue everywhere, and its lease goes with it.
        wait_until("counters on c", Duration::from_secs(3), async || {
            let q = chc.queue_declare("orders".into(), QueueDeclareOptions { passive: true, ..Default::default() }, FieldTable::default()).await.unwrap();
            q.message_count() == 0
        })
        .await;
        chb.queue_delete("orders".into(), QueueDeleteOptions::default()).await.unwrap();
        wait_until("delete everywhere", Duration::from_secs(3), async || {
            let (_x, ch) = channel(&a.url).await;
            ch.queue_declare("orders".into(), QueueDeclareOptions { passive: true, ..Default::default() }, FieldTable::default()).await.is_err()
        })
        .await;
        let key = mq_cluster::queue_key("/", "orders", 0);
        wait_until("the lease given up", Duration::from_secs(5), async || a.nodes.lease_record(&key).unwrap().is_none()).await;
    });
}

/// Logs in memory. Those of queues named `slow…` take nothing while it's `stuck`.
struct Sticky {
    logs: Arc<mq_core::log::MemStore>,
    stuck: tokio::sync::watch::Sender<bool>,
    /// How many writes have come while it was.
    held: Arc<AtomicUsize>,
    /// The logs that were opened, each time one was.
    opened: parking_lot::Mutex<Vec<String>>,
}

struct StickyLog(Arc<dyn Log>, tokio::sync::watch::Receiver<bool>, Arc<AtomicUsize>);

#[async_trait::async_trait]
impl LogStore for Sticky {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        let log = self.logs.open(key, epoch).await?;
        self.opened.lock().push(key.to_string());
        Ok(if key.contains("/slow") { Arc::new(StickyLog(log, self.stuck.subscribe(), self.held.clone())) } else { log })
    }
    fn describe(&self) -> String {
        "sticky".into()
    }
}

#[async_trait::async_trait]
impl Log for StickyLog {
    async fn append(&self, entries: Vec<bytes::Bytes>) -> anyhow::Result<u64> {
        self.2.fetch_add(*self.1.borrow() as usize, Ordering::SeqCst);
        let _ = self.1.clone().wait_for(|stuck| !*stuck).await;
        self.0.append(entries).await
    }
    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, bytes::Bytes)>> {
        self.0.read(from, max, max_bytes).await
    }
    fn bounds(&self) -> (u64, u64) {
        self.0.bounds()
    }
    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        self.0.truncate_prefix(before).await
    }
    fn bytes(&self) -> u64 {
        self.0.bytes()
    }
    async fn destroy(&self) -> anyhow::Result<()> {
        self.0.destroy().await
    }
}

/// Two nodes with a [`FarStore`], and `n` queues that run on `b`, made by `make`.
fn far(client: &Runtime, make: impl AsyncFn(&Channel, &str), n: usize) -> (Arc<Line>, Node, Node, Vec<String>) {
    let line = Arc::new(Line::default());
    let env = Env { leases: Leases::Far(MemoryStore::new(), line.clone()), ..Env::memory() };
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let names = client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        let (mut names, mut i) = (Vec::new(), 0);
        while names.len() < n {
            let q = format!("far{i}");
            i += 1;
            if a.nodes.preferred(&mq_cluster::queue_key("/", &q, 0)).is_some_and(|p| p.id == "b") {
                make(&ch, &q).await;
                names.push(q);
            }
        }
        wait_until("they run on b", Duration::from_secs(60), async || names.iter().all(|q| b.owns(q))).await;
        known_on(&a, names.last().unwrap()).await;
        names
    });
    (line, a, b, names)
}

/// A node dies, and hundreds of queues ask who has them now, for as long as its leases run on. The other
/// node goes on renewing its own through the same store.
#[test]
fn queues_that_look_for_their_owner_leave_the_store_its_time() {
    let client = Runtime::new().unwrap();
    let (line, a, mut b, queues) = far(&client, declare, 250);
    client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        let mut readers = Vec::new();
        for q in &queues {
            readers.push(ch.basic_consume(q.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap());
        }
        let own = (0..).map(|i| format!("another product's {i}")).find(|k| a.nodes.preferred(k).is_some_and(|p| p.id == "a")).unwrap();
        a.nodes.route(&own).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(a.nodes.owns(&own));
        let fenced = a.nodes.stats().fenced;
        // In the middle of a renewal, which is when a node that dies could still say something about its leases.
        line.hold.store(true, Ordering::SeqCst);
        wait_until("b renews", Duration::from_secs(5), async || line.held.load(Ordering::SeqCst)).await;
        b.kill();
        line.hold.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(4)).await;
        let asked = line.asked.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(4)).await;
        let (asked, fenced) = (line.asked.load(Ordering::SeqCst) - asked, a.nodes.stats().fenced - fenced);
        println!("{} queues ask {asked} times in 4 s, {fenced} leases ran out", queues.len());
        assert!(fenced == 0 && a.nodes.owns(&own), "{fenced} leases ran out");
        assert!(asked >= queues.len() && asked <= queues.len() * 5, "{asked} questions");
    });
}

/// Queues that somebody publishes to have all the turns there are to ask for their owner, whichever way it's done.
#[test]
fn queues_that_are_published_to_are_looked_for_first() {
    use mq_core::queue::stream::NativePublish;
    for streams in [false, true] {
        let client = Runtime::new().unwrap();
        let stream = async |ch: &Channel, q: &str| {
            let mut args = FieldTable::default();
            args.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
            ch.queue_declare(q.into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        };
        let (line, a, mut b, queues) = if streams { far(&client, stream, 20) } else { far(&client, declare, 20) };
        client.block_on(async {
            let vh = a.broker.vhost("/").unwrap();
            let publish = async |body: &'static [u8]| {
                for q in &queues {
                    let q = vh.queue(q).unwrap();
                    let msg = mq_core::Message::new("", q.name(), Default::default(), bytes::Bytes::from_static(body));
                    a.spawn(async move {
                        if streams {
                            let mut entry = bytes::BytesMut::new();
                            msg.encode(&mut entry);
                            let entries = vec![(0, entry.freeze())];
                            let _ = q.stream_publish(NativePublish { writer: None, entries, confirm: mq_core::queue::ConfirmTicket::new(|_| {}), passed: None }).await;
                        } else {
                            let _ = q.publish(Arc::new(msg), None).await;
                        }
                    });
                }
            };
            publish(b"before").await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            line.silent.store(true, Ordering::SeqCst);
            b.kill();
            tokio::time::sleep(Duration::from_millis(300)).await;
            publish(b"after").await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            let waiting = line.waiting.load(Ordering::SeqCst);
            line.silent.store(false, Ordering::SeqCst);
            assert_eq!(waiting, 8, "streams: {streams}");
        });
    }
}

/// A queue whose owner is there is served while the lease store is asked for it once more and says nothing.
#[test]
fn a_queue_is_served_while_its_owner_is_asked_for() {
    let client = Runtime::new().unwrap();
    let (line, a, _b, queues) = far(&client, declare, 12);
    client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        for q in &queues {
            assert_eq!(publish_confirmed(&ch, q, 0..1).await.len(), 1);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        line.silent.store(true, Ordering::SeqCst);
        for q in &queues {
            a.cluster.fault_look_again(&mq_cluster::queue_key("/", q, 0));
        }
        wait_until("the store is asked", Duration::from_secs(5), async || line.waiting.load(Ordering::SeqCst) > 0).await;
        for q in &queues {
            let t = tokio::time::timeout(Duration::from_secs(2), publish_confirmed(&ch, q, 1..2)).await;
            assert!(t.is_ok_and(|c| c.len() == 1), "{q} isn't served");
        }
        line.silent.store(false, Ordering::SeqCst);
    });
}

/// An owner loses a queue's lease and goes on living: whoever listens to the queue through it hears of that,
/// and finds the next owner as soon as the lease store answers again.
#[test]
fn an_owner_that_loses_its_lease_says_so() {
    let env = Env::memory();
    let (a, b, c) = (Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        // One that runs on b, and on c without b.
        let key = |q: &str| mq_cluster::queue_key("/", q, 0);
        wait_until("all see each other", Duration::from_secs(5), async || [&a, &b, &c].iter().all(|n| n.nodes.nodes().len() == 3)).await;
        let q = (0..).map(|i| format!("q{i}")).find(|q| {
            let first = |of: &[&str]| roll_cluster::placement::rendezvous(&key(q), of.iter().copied()).map(String::from);
            first(&["a", "b", "c"]).as_deref() == Some("b") && first(&["a", "c"]).as_deref() == Some("c")
        });
        let q = q.unwrap();
        declare(&cha, &q).await;
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        known_on(&c, &q).await;
        let mut reads = cha.basic_consume(q.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;

        // b's leases run out, and nothing but the queue's own look at it tells it. a can ask nobody meanwhile.
        a.nodes.fault_db_silent(Duration::from_millis(20));
        b.nodes.fault_suspend(true);
        wait_until("b's lease has run out", Duration::from_secs(5), async || !b.nodes.owns(&key(&q))).await;
        b.cluster.fault_look_again(&key(&q));
        // (Between two looks at the owner's figures, which come less and less often: after 4 s and after 8.)
        tokio::time::sleep(Duration::from_millis(4600)).await;
        a.nodes.fault_db(false);
        wait_until("it runs on c", Duration::from_secs(5), async || c.owns(&q)).await;
        let (_cc, chc) = channel(&c.url).await;
        chc.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&chc, &q, 0..1).await.len(), 1);
        tokio::time::timeout(Duration::from_secs(2), reads.next()).await.expect("a's reader has found c").unwrap().unwrap();
    });
}

/// The connection to a queue's owner breaks while a thousand messages wait for their answer. The owner is
/// looked for once, not once for each of them.
#[test]
fn after_a_broken_connection_the_owner_is_looked_for_once() {
    let env = Env::memory();
    let client = Runtime::new().unwrap();
    let cut = Arc::new(Cut::default());
    let (a, b) = (Node::start(&env, "a"), Node::start_with(&env, "b", Some((&client, cut.clone()))));
    client.block_on(async {
        let (_ca, ch) = channel(&a.url).await;
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        let q = (0..).map(|i| format!("q{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "b")).unwrap();
        declare(&ch, &q).await;
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, &q, 0..1).await.len(), 1);
        cut.mute.store(true, Ordering::SeqCst);
        let mut sent = Vec::new();
        for i in 1..1000 {
            sent.push(ch.basic_publish("".into(), q.as_str().into(), BasicPublishOptions::default(), i.to_string().as_bytes(), BasicProperties::default()).await.unwrap());
        }
        let there = b.broker.vhost("/").unwrap().queue(&q).unwrap();
        wait_until("b has them all", Duration::from_secs(5), async || there.shared.published.load(Ordering::SeqCst) == 1000).await;
        cut.mute.store(false, Ordering::SeqCst);
        cut.sever.notify_waiters();
        let broke = Instant::now();
        for s in sent {
            assert!(tokio::time::timeout(Duration::from_secs(60), s).await.expect("a confirm").unwrap().is_ack());
        }
        println!("all confirmed {:?} after the break", broke.elapsed());
        assert!(broke.elapsed() < Duration::from_secs(6), "{:?}", broke.elapsed());
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    Publish,
    /// A client of the stream protocol.
    Native,
    /// An exchange that holds it for a moment first.
    Delayed,
}

/// An owner stores what another node passed on, and dies before its answer arrives. Whether the next owner
/// is that node itself or a third one, each message is there once.
fn stored_unheard(cases: &[(&str, By, bool)]) {
    use mq_core::queue::stream::{NativeBody, NativePublish, NativeView, encode_native};
    let client = Runtime::new().unwrap();
    for &(kind, by, itself) in cases {
        let env = Env::memory();
        let cut = Arc::new(Cut::default());
        let (a, mut b, c) = (Node::start(&env, "a"), Node::start_with(&env, "b", Some((&client, cut.clone()))), Node::start(&env, "c"));
        client.block_on(async {
            let (_ca, cha) = channel(&a.url).await;
            let key = |q: &str| mq_cluster::queue_key("/", q, 0);
            wait_until("all see each other", Duration::from_secs(5), async || [&a, &b, &c].iter().all(|n| n.nodes.nodes().len() == 3)).await;
            let next = if itself { "a" } else { "c" };
            let q = (0..).map(|i| format!("q{i}")).find(|q| {
                let first = |of: &[&str]| roll_cluster::placement::rendezvous(&key(q), of.iter().copied()).map(String::from);
                first(&["a", "b", "c"]).as_deref() == Some("b") && first(&["a", "c"]).as_deref() == Some(next)
            });
            let q = q.unwrap();
            let mut args = FieldTable::default();
            args.insert("x-queue-type".into(), AMQPValue::LongString(kind.into()));
            cha.queue_declare(q.as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
            wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
            known_on(&c, &q).await;
            let (here, there) = (a.broker.vhost("/").unwrap().queue(&q).unwrap(), b.broker.vhost("/").unwrap().queue(&q).unwrap());
            let vh = a.broker.vhost("/").unwrap();
            if by == By::Delayed {
                let fanout = mq_core::FieldValue::LongStr("fanout".into());
                // (Not durable: so it's on this node.)
                vh.declare_exchange("later", "x-delayed-message", false, false, false, [("x-delayed-type", fanout)].into_iter().collect(), false).await.unwrap();
                vh.bind("later", mq_core::exchange::Dest::queue(&q), "", Default::default(), None).await.unwrap();
            }
            let (told, mut hears) = tokio::sync::mpsc::unbounded_channel();
            let publish = async |body: Vec<u8>| {
                let told = told.clone();
                let confirm = mq_core::queue::ConfirmTicket::new(move |ok| {
                    let _ = told.send(ok);
                });
                if by == By::Native {
                    let view = NativeView { exchange: "", routing_key: &q, props_raw: &[0, 0], body: NativeBody::Slice { offset: 0, len: body.len() } };
                    let mut e = bytes::BytesMut::new();
                    encode_native(&mut e, 1, None, None, &view, &body);
                    here.stream_publish(NativePublish { writer: None, entries: vec![(0, e.freeze())], confirm, passed: None }).await.unwrap();
                    return;
                }
                let mut props = mq_core::Properties { delivery_mode: Some(2), ..Default::default() };
                if by == By::Delayed {
                    props.headers = Some([("x-delay", mq_core::FieldValue::I64(200))].into_iter().collect());
                    vh.publish("later", mq_core::Message::new("later", &q, props, body.into()), Some(confirm)).await.unwrap();
                } else {
                    here.publish(Arc::new(mq_core::Message::new("", &q, props, body.into())), Some(confirm)).await.unwrap();
                }
            };
            publish(b"heard".to_vec()).await;
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), hears.recv()).await.unwrap(), Some(true));
            wait_until("it's there", Duration::from_secs(5), async || there.shared.published.load(Ordering::SeqCst) == 1).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            cut.mute.store(true, Ordering::SeqCst);
            for i in 0..20 {
                publish(format!("{}", i / 2).into_bytes()).await;
            }
            let published = |n: u64| there.shared.published.load(Ordering::SeqCst) >= n;
            wait_until("b has them all", Duration::from_secs(5), async || published(21)).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            // (The exchange has it, and says so.)
            assert_eq!(hears.try_recv().is_err(), by != By::Delayed, "nobody heard of it");
            drop(there);
            b.kill();
            for _ in if by == By::Delayed { 1 } else { 0 }..20 {
                assert_eq!(tokio::time::timeout(Duration::from_secs(20), hears.recv()).await.expect("an answer"), Some(true));
            }
            let owner = if itself { &a } else { &c };
            wait_until("the next owner runs it", Duration::from_secs(20), async || owner.owns(&q)).await;
            if by == By::Delayed {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let mut got: Vec<String> = here.peek(0, 100).await.unwrap().iter().map(|p| String::from_utf8(p.msg.body.to_vec()).unwrap()).collect();
            got.sort();
            let mut want: Vec<String> = (0..20).map(|i| format!("{}", i / 2)).chain(["heard".into()]).collect();
            want.sort();
            assert_eq!(got, want, "{kind}, {by:?}, next is a itself: {itself}");
        });
    }
}

#[test]
fn what_a_queue_stored_unheard_is_there_once() {
    stored_unheard(&[("quorum", By::Publish, true), ("quorum", By::Publish, false), ("classic", By::Publish, false)]);
}

#[test]
fn what_a_stream_stored_unheard_is_there_once() {
    stored_unheard(&[("stream", By::Publish, true), ("stream", By::Publish, false)]);
}

#[test]
fn what_a_stream_stored_unheard_from_its_own_clients_is_there_once() {
    stored_unheard(&[("stream", By::Native, true), ("stream", By::Native, false)]);
}

#[test]
fn a_delayed_message_that_was_stored_unheard_is_there_once() {
    stored_unheard(&[("quorum", By::Delayed, true), ("quorum", By::Delayed, false)]);
}

/// Three nodes, and a stream that runs on `b`, and on `c` without `b`. Its log takes nothing while it's
/// stuck.
fn a_stream_that_sticks(client: &Runtime, cut: &Arc<Cut>) -> (Arc<Sticky>, [Node; 3], String) {
    let sticky = Arc::new(Sticky { logs: mq_core::log::MemStore::new(), stuck: tokio::sync::watch::channel(false).0, held: Arc::default(), opened: Default::default() });
    let env = Env { logs: Some(sticky.clone()), ..Env::memory() };
    let (a, b, c) = (Node::start(&env, "a"), Node::start_with(&env, "b", Some((client, cut.clone()))), Node::start(&env, "c"));
    let q = client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        wait_until("all see each other", Duration::from_secs(5), async || [&a, &b, &c].iter().all(|n| n.nodes.nodes().len() == 3)).await;
        let q = (0..).map(|i| format!("slow{i}")).find(|q| {
            let first = |of: &[&str]| roll_cluster::placement::rendezvous(&mq_cluster::queue_key("/", q, 0), of.iter().copied()).map(String::from);
            first(&["a", "b", "c"]).as_deref() == Some("b") && first(&["a", "c"]).as_deref() == Some("c")
        });
        let q = q.unwrap();
        let mut args = FieldTable::default();
        args.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
        ch.queue_declare(q.as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        known_on(&c, &q).await;
        q
    });
    (sticky, [a, b, c], q)
}

/// A batch as a client of the stream protocol sends it, and whether it's confirmed.
fn a_batch(q: &str, bodies: &[&str]) -> (mq_core::queue::stream::NativePublish, tokio::sync::oneshot::Receiver<bool>) {
    use mq_core::queue::stream::{NativeBody, NativePublish, NativeView, encode_native};
    let entries = bodies.iter().map(|body| {
        let view = NativeView { exchange: "", routing_key: q, props_raw: &[0, 0], body: NativeBody::Slice { offset: 0, len: body.len() } };
        let mut e = bytes::BytesMut::new();
        encode_native(&mut e, 1, None, None, &view, body.as_bytes());
        (0, e.freeze())
    });
    let (told, hears) = tokio::sync::oneshot::channel();
    let confirm = mq_core::queue::ConfirmTicket::new(move |ok| {
        let _ = told.send(ok);
    });
    (NativePublish { writer: None, entries: entries.collect(), confirm, passed: None }, hears)
}

async fn bodies_of(q: &mq_core::queue::QueueRef) -> Vec<String> {
    let mut all: Vec<String> = q.peek(0, 100).await.unwrap().iter().map(|p| String::from_utf8(p.msg.body.to_vec()).unwrap()).collect();
    all.sort();
    all
}

/// Messages that nobody waits for lie in a busy stream's mailbox when a client of the stream protocol
/// publishes to it from the same node. They're stored, too.
#[test]
fn what_nobody_waits_for_is_stored_as_well() {
    let client = Runtime::new().unwrap();
    let (sticky, [a, b, _c], q) = a_stream_that_sticks(&client, &Arc::default());
    client.block_on(async {
        let (here, there) = (a.broker.vhost("/").unwrap().queue(&q).unwrap(), b.broker.vhost("/").unwrap().queue(&q).unwrap());
        sticky.stuck.send_replace(true);
        // One of its own keeps it busy: from a nothing waits for an answer.
        let (first, stored) = a_batch(&q, &["first"]);
        there.stream_publish(first).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        for i in 0..10 {
            here.publish(Arc::new(mq_core::Message::new("", &q, Default::default(), format!("m{i}").into())), None).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (last, last_stored) = a_batch(&q, &["last"]);
        here.stream_publish(last).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        sticky.stuck.send_replace(false);
        assert!(stored.await.unwrap() && last_stored.await.unwrap());
        let want: Vec<String> = ["first".into(), "last".into()].into_iter().chain((0..10).map(|i| format!("m{i}"))).collect();
        wait_until("they're all there", Duration::from_secs(5), async || bodies_of(&here).await.len() >= want.len()).await;
        assert_eq!(bodies_of(&here).await, want);
    });
}

/// An empty batch is answered while the message after it isn't stored yet, and then the owner dies. The next
/// one stores what's confirmed.
#[test]
fn a_message_after_an_empty_batch_is_stored() {
    let client = Runtime::new().unwrap();
    let cut = Arc::new(Cut::default());
    let (sticky, [a, mut b, c], q) = a_stream_that_sticks(&client, &cut);
    client.block_on(async {
        let here = a.broker.vhost("/").unwrap().queue(&q).unwrap();
        cut.late.store(500, Ordering::SeqCst);
        let (empty, mut answered) = a_batch(&q, &[]);
        here.stream_publish(empty).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        sticky.stuck.send_replace(true);
        let (x, mut x_stored) = a_batch(&q, &["x"]);
        here.stream_publish(x).await.unwrap();
        let (y, mut y_stored) = a_batch(&q, &["y"]);
        here.stream_publish(y).await.unwrap();
        let held = async |n: usize| wait_until("a write that waits", Duration::from_secs(20), async || sticky.held.load(Ordering::SeqCst) >= n).await;
        held(1).await;
        assert!(answered.try_recv().is_err(), "x is on its way before that answer is back");
        assert!(tokio::time::timeout(Duration::from_secs(5), answered).await.unwrap().unwrap());
        assert!(x_stored.try_recv().is_err() && y_stored.try_recv().is_err(), "and isn't answered itself, nor is y");
        assert_eq!(b.broker.vhost("/").unwrap().queue(&q).unwrap().shared.next_offset.load(Ordering::SeqCst), 0, "b has stored neither");
        b.kill();
        // The next owner's log takes nothing either until both have come to it.
        held(2).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(y_stored.try_recv().is_err());
        sticky.stuck.send_replace(false);
        for stored in [x_stored, y_stored] {
            assert!(tokio::time::timeout(Duration::from_secs(20), stored).await.expect("an answer").unwrap());
        }
        assert!(c.owns(&q));
        assert_eq!(bodies_of(&here).await, ["x", "y"]);
    });
}

/// The connection between two nodes breaks while a thousand messages wait for their answer, and the
/// owner lives on: each is there once, and each is confirmed. One that its reader refuses comes back to
/// the queue as a dead letter, and isn't taken for the one that was there.
#[test]
fn what_is_sent_again_to_the_same_owner_is_there_once() {
    let env = Env::memory();
    let client = Runtime::new().unwrap();
    let cut = Arc::new(Cut::default());
    let (a, b) = (Node::start(&env, "a"), Node::start_with(&env, "b", Some((&client, cut.clone()))));
    client.block_on(async {
        let (_ca, ch) = channel(&a.url).await;
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        let q = (0..).map(|i| format!("q{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "b")).unwrap();
        let mut args = quorum();
        args.insert("x-dead-letter-exchange".into(), AMQPValue::LongString("".into()));
        args.insert("x-dead-letter-routing-key".into(), AMQPValue::LongString(q.as_str().into()));
        ch.queue_declare(q.as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, &q, 0..1).await.len(), 1);
        cut.mute.store(true, Ordering::SeqCst);
        let mut sent = Vec::new();
        for i in 1..1000 {
            sent.push(ch.basic_publish("".into(), q.as_str().into(), BasicPublishOptions::default(), i.to_string().as_bytes(), BasicProperties::default()).await.unwrap());
        }
        let there = b.broker.vhost("/").unwrap().queue(&q).unwrap();
        let has = |n: u64| there.shared.ready.load(Ordering::SeqCst) == n;
        wait_until("b has them all", Duration::from_secs(5), async || has(1000)).await;
        cut.mute.store(false, Ordering::SeqCst);
        cut.sever.notify_waiters();
        for s in sent {
            assert!(tokio::time::timeout(Duration::from_secs(20), s).await.expect("a confirm").unwrap().is_ack());
        }
        // Which of them aren't there, and which are there more than once.
        let wrong = async || {
            let mut times = vec![0; 1000];
            for p in there.peek(0, 10_000).await.unwrap() {
                times[std::str::from_utf8(&p.msg.body).unwrap().parse::<usize>().unwrap()] += 1;
            }
            let those = |f: fn(i32) -> bool| (0..1000).filter(|i| f(times[*i])).collect::<Vec<_>>();
            (those(|n| n == 0), those(|n| n > 1))
        };
        assert_eq!(wrong().await, (vec![], vec![]), "missing, and there twice");

        for _ in 0..10 {
            let got = ch.basic_get(q.as_str().into(), BasicGetOptions::default()).await.unwrap().expect("a message");
            got.reject(BasicRejectOptions { requeue: false }).await.unwrap();
        }
        let since = Instant::now();
        while wrong().await != (vec![], vec![]) && since.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(wrong().await, (vec![], vec![]), "missing, and there twice, after they were refused");
    });
}

/// Logs in memory that take a second to close.
struct Closing(Arc<mq_core::log::MemStore>);

#[async_trait::async_trait]
impl LogStore for Closing {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        self.0.open(key, epoch).await
    }
    fn describe(&self) -> String {
        "closing".into()
    }
    async fn released(&self, _: &str) {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// A queue moves, and its owner has let go of it but still closes its log: the lease store names it until
/// that's done. The nodes whose clients use the queue ask it again now and then, however many messages
/// were on their way to it, and go on with the next owner at once.
#[test]
fn an_owner_that_let_go_of_a_queue_is_left_alone() {
    let env = Env { logs: Some(Arc::new(Closing(mq_core::log::MemStore::new()))), ..Env::memory() };
    let client = Runtime::new().unwrap();
    let cut = Arc::new(Cut::default());
    let (a, b) = (Node::start(&env, "a"), Node::start_with(&env, "b", Some((&client, cut.clone()))));
    // One that runs on b, and on c once there's c.
    let key = |q: &str| mq_cluster::queue_key("/", q, 0);
    let q = (0..).map(|i| format!("q{i}")).find(|q| {
        let first = |of: &[&str]| roll_cluster::placement::rendezvous(&key(q), of.iter().copied()).map(String::from);
        first(&["a", "b"]).as_deref() == Some("b") && first(&["a", "b", "c"]).as_deref() == Some("c")
    });
    let q = q.unwrap();
    let (_ca, cha) = client.block_on(channel(&a.url));
    let (_cp, chp) = client.block_on(channel(&a.url));
    let mut reads = client.block_on(async {
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        declare(&cha, &q).await;
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        chp.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&chp, &q, 0..1).await.len(), 1);
        cha.basic_consume(q.as_str().into(), "".into(), BasicConsumeOptions { no_ack: true, ..Default::default() }, FieldTable::default()).await.unwrap()
    });
    let c = Node::start(&env, "c");
    client.block_on(async {
        while b.owns(&q) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let (came, began) = (cut.came.load(Ordering::SeqCst), Instant::now());
        let publishes = async {
            let mut sent = Vec::new();
            for i in 1..201 {
                sent.push(chp.basic_publish("".into(), q.as_str().into(), BasicPublishOptions::default(), i.to_string().as_bytes(), BasicProperties::default()).await.unwrap());
            }
            for s in sent {
                assert!(tokio::time::timeout(Duration::from_secs(20), s).await.expect("a confirm").unwrap().is_ack());
            }
            began.elapsed()
        };
        let runs = async {
            wait_until("it runs on c", Duration::from_secs(10), async || c.owns(&q)).await;
            (cut.came.load(Ordering::SeqCst) - came, began.elapsed())
        };
        let (done, (came, away)) = tokio::join!(publishes, runs);
        let mut got = HashSet::new();
        while got.len() < 201 {
            let d = tokio::time::timeout(Duration::from_secs(5), reads.next()).await.expect("a's reader has found c").unwrap().unwrap();
            got.insert(d.data);
        }
        println!("away for {away:?}: b was spoken to {came} times; all confirmed after {done:?}, read after {:?}", began.elapsed());
        assert!(came < 60, "b was spoken to {came} times");
        assert!(done < away + Duration::from_secs(1), "all confirmed after {done:?}");
    });
}

/// Object storage at a distance: a request takes a while to get there, and its answer to come back.
#[derive(Clone, Debug)]
struct Away(Arc<object_store::memory::InMemory>);

const HALFWAY: Duration = Duration::from_millis(15);

impl std::fmt::Display for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "away")
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for Away {
    async fn put_opts(&self, at: &object_store::path::Path, p: object_store::PutPayload, o: object_store::PutOptions) -> object_store::Result<object_store::PutResult> {
        tokio::time::sleep(HALFWAY).await;
        let r = self.0.put_opts(at, p, o).await;
        tokio::time::sleep(HALFWAY).await;
        r
    }
    async fn put_multipart_opts(&self, at: &object_store::path::Path, o: object_store::PutMultipartOptions) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.0.put_multipart_opts(at, o).await
    }
    async fn get_opts(&self, at: &object_store::path::Path, o: object_store::GetOptions) -> object_store::Result<object_store::GetResult> {
        tokio::time::sleep(HALFWAY).await;
        let r = self.0.get_opts(at, o).await;
        tokio::time::sleep(HALFWAY).await;
        r
    }
    fn delete_stream(&self, those: futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>> {
        let all = self.0.delete_stream(those);
        futures::stream::once(tokio::time::sleep(HALFWAY)).flat_map(move |_| futures::stream::empty()).chain(all).boxed()
    }
    fn list(&self, prefix: Option<&object_store::path::Path>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
        let all = self.0.list(prefix);
        futures::stream::once(tokio::time::sleep(HALFWAY * 2)).flat_map(move |_| futures::stream::empty()).chain(all).boxed()
    }
    async fn list_with_delimiter(&self, prefix: Option<&object_store::path::Path>) -> object_store::Result<object_store::ListResult> {
        tokio::time::sleep(HALFWAY * 2).await;
        self.0.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &object_store::path::Path, to: &object_store::path::Path, o: object_store::CopyOptions) -> object_store::Result<()> {
        tokio::time::sleep(HALFWAY).await;
        self.0.copy_opts(from, to, o).await
    }
}

/// What becomes of a message, as its publisher and its readers see it.
#[derive(Default, Clone, Copy)]
struct Fate {
    confirmed: bool,
    refused: bool,
    acked: u32,
    /// How often it was there once everything had calmed down.
    left: u32,
}

/// Every message is followed while its queue's owner dies, or hands it on: publishers go on, readers
/// acknowledge and refuse, and what's refused comes back to the queue as a dead letter, some of it on its way
/// at that moment. (Only the lease of a node that dies runs out, however slow the machine is.)
fn followed(dies: bool) -> Vec<Fate> {
    const ALL: usize = 1500;
    let storage = Arc::new(object_store::memory::InMemory::new());
    let env = Env { objects: Arc::new(Away(storage.clone())), handoff: Some(Duration::from_secs(10)), lease: Some((Duration::from_secs(30), if dies { &["c"][..] } else { &["a", "b", "c"] })), ..Env::memory() };
    let client = Runtime::new().unwrap();
    let (a, mut b, c) = (Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c"));
    client.block_on(async {
        let (conn, ch) = channel(&a.url).await;
        wait_until("all see each other", Duration::from_secs(5), async || [&a, &b, &c].iter().all(|n| n.nodes.nodes().len() == 3)).await;
        let q = (0..).map(|i| format!("q{i}")).find(|q| {
            let first = |of: &[&str]| roll_cluster::placement::rendezvous(&mq_cluster::queue_key("/", q, 0), of.iter().copied()).map(String::from);
            first(&["a", "b", "c"]).as_deref() == Some("b") && first(&["a", "c"]).as_deref() == Some("c")
        });
        let q = q.unwrap();
        let mut args = quorum();
        args.insert("x-dead-letter-exchange".into(), AMQPValue::LongString("".into()));
        args.insert("x-dead-letter-routing-key".into(), AMQPValue::LongString(q.as_str().into()));
        ch.queue_declare(q.as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        known_on(&c, &q).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let id = |body: &[u8]| std::str::from_utf8(body).unwrap().parse::<usize>().unwrap();
        let book = parking_lot::Mutex::new(vec![Fate::default(); ALL]);
        let publish = async |ids: std::ops::Range<usize>| {
            for from in ids.clone().step_by(50) {
                let ids = from..(from + 50).min(ids.end);
                for i in publish_confirmed_together(&ch, &q, ids).await {
                    book.lock()[i].confirmed = true;
                }
            }
        };
        publish(0..700).await;

        let done = AtomicBool::new(false);
        let acks = conn.create_channel().await.unwrap();
        acks.basic_qos(20, BasicQosOptions::default()).await.unwrap();
        let mut reads = acks.basic_consume(q.as_str().into(), "acks".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        let reader = async {
            while !done.load(Ordering::SeqCst) {
                let Ok(Some(d)) = tokio::time::timeout(Duration::from_millis(100), reads.next()).await else { continue };
                let d = d.unwrap();
                d.ack(BasicAckOptions::default()).await.unwrap();
                book.lock()[id(&d.data)].acked += 1;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let gets = conn.create_channel().await.unwrap();
        let moves = async {
            let mut got = Vec::new();
            for _ in 0..200 {
                got.extend(gets.basic_get(q.as_str().into(), BasicGetOptions::default()).await.unwrap());
            }
            for m in got {
                m.reject(BasicRejectOptions { requeue: false }).await.unwrap();
                book.lock()[id(&m.data)].refused = true;
            }
            let since = Instant::now();
            if dies {
                b.kill();
            } else {
                let nodes = b.nodes.clone();
                b.spawn(async move { nodes.drain(Duration::from_secs(15)).await }).await.unwrap();
            }
            wait_until("c runs it", Duration::from_secs(60), async || c.owns(&q)).await;
            println!("c runs it after {:?}", since.elapsed());
            done.store(true, Ordering::SeqCst);
        };
        tokio::join!(publish(700..ALL), reader, moves);
        for ch in [acks, gets] {
            ch.close(200, "done".into()).await.unwrap();
        }
        // Whatever was confirmed and nobody took is in the storage, however its owner went.
        let mut kept = those(&book.lock(), |m| m.confirmed && m.acked == 0 && !m.refused);
        println!("{} confirmed and not taken", kept.len());
        for _ in 0..5 {
            // (One look can miss what moves from one object to another just then.)
            let (held, _) = in_storage(&*storage).await;
            kept.retain(|i| !held.contains(i));
            if kept.is_empty() {
                break;
            }
        }
        assert_eq!(kept, Vec::<usize>::new(), "confirmed and not stored");
        // What's there now, until nothing comes any more and c has none that isn't acknowledged. (A machine that stands still is
        // silent as well. And a letter may be on its way, which counts nowhere.)
        let rest = conn.create_channel().await.unwrap();
        let mut rest = rest.basic_consume(q.as_str().into(), "rest".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        let (mut silent, until) = (0, Instant::now() + Duration::from_secs(120));
        while silent < 2 {
            match tokio::time::timeout(Duration::from_secs(2), rest.next()).await {
                Ok(d) => {
                    let d = d.expect("the consumer goes on").unwrap();
                    book.lock()[id(&d.data)].left += 1;
                    d.ack(BasicAckOptions::default()).await.unwrap();
                    silent = 0;
                }
                Err(_) => {
                    let there = c.broker.vhost("/").unwrap().queue(&q).unwrap().shared.messages();
                    println!("silent for 2 s, {there} there");
                    assert!(Instant::now() < until, "after 120 s {there} are still there");
                    silent = if there == 0 { silent + 1 } else { 0 };
                }
            }
        }
        let fates = book.into_inner();
        let lost = those(&fates, |m| m.confirmed && m.acked + m.left == 0);
        if !lost.is_empty() {
            let (held, objects) = in_storage(&*storage).await;
            let ready = c.broker.vhost("/").unwrap().queue(&q).unwrap().shared.ready.load(Ordering::SeqCst);
            println!("{} were never seen, {} of them are in the storage ({objects} objects), and {ready} ready on c", lost.len(), lost.iter().filter(|i| held.contains(i)).count());
        }
        fates
    })
}

/// The messages that some object holds, whatever the nodes say, and how many objects there are. (Their bodies are numbers of up to
/// four digits, each stored behind its length.)
async fn in_storage(objects: &dyn object_store::ObjectStore) -> (HashSet<usize>, usize) {
    use futures::TryStreamExt;
    let (mut held, all) = (HashSet::new(), objects.list(None).try_collect::<Vec<_>>().await.unwrap());
    for o in &all {
        // (It may be deleted meanwhile.)
        let Ok(got) = objects.get_opts(&o.location, Default::default()).await else { continue };
        let b = got.bytes().await.unwrap();
        for at in 0..b.len().saturating_sub(4) {
            let n = b[at + 3] as usize;
            if b[at..at + 3] == [0; 3] && (1..=4).contains(&n) && at + 4 + n <= b.len() && b[at + 4..at + 4 + n].iter().all(u8::is_ascii_digit) {
                held.insert(std::str::from_utf8(&b[at + 4..at + 4 + n]).unwrap().parse().unwrap());
            }
        }
    }
    (held, all.len())
}

/// [`publish_confirmed`], but they're all on their way at once.
async fn publish_confirmed_together(ch: &Channel, queue: &str, ids: std::ops::Range<usize>) -> Vec<usize> {
    let mut sent = Vec::new();
    for i in ids {
        let props = BasicProperties::default().with_delivery_mode(2);
        sent.push((i, ch.basic_publish("".into(), queue.into(), BasicPublishOptions::default(), i.to_string().as_bytes(), props).await.unwrap()));
    }
    let mut ok = Vec::new();
    for (i, s) in sent {
        if matches!(tokio::time::timeout(Duration::from_secs(60), s).await, Ok(Ok(c)) if c.is_ack()) {
            ok.push(i);
        }
    }
    ok
}

fn those(fates: &[Fate], f: impl Fn(&Fate) -> bool) -> Vec<usize> {
    fates.iter().enumerate().filter(|(_, m)| f(m)).map(|(i, _)| i).collect()
}

#[test]
fn a_planned_move_loses_and_doubles_no_message() {
    let fates = followed(false);
    let none = Vec::<usize>::new();
    assert_eq!(those(&fates, |m| !m.confirmed), none, "confirmed");
    assert_eq!(those(&fates, |m| m.acked + m.left == 0), none, "lost");
    assert_eq!(those(&fates, |m| !m.refused && m.left > 1), none, "there twice");
    // (Letters wait for no longer than the move may take, so on a busy machine some can miss it.)
    let twice = those(&fates, |m| m.refused && m.left > 1);
    println!("{} refused, {} of them there twice", those(&fates, |m| m.refused).len(), twice.len());
    assert!(twice.len() < 10, "{twice:?}");
}

#[test]
fn an_owner_that_dies_loses_no_message() {
    let fates = followed(true);
    let none = Vec::<usize>::new();
    assert_eq!(those(&fates, |m| !m.confirmed), none, "confirmed");
    assert_eq!(those(&fates, |m| m.acked + m.left == 0), none, "lost");
    // (A dead letter that had arrived, and nobody heard of it, is sent again.)
    assert_eq!(those(&fates, |m| !m.refused && m.left > 1), none, "there twice");
}

/// A queue is handed on while a client of its owner's node still has a message to acknowledge. Another
/// message that's fetched meanwhile can be acknowledged, too, and a queue that's deleted meanwhile is gone.
#[test]
fn a_queue_is_used_while_it_is_handed_on() {
    let client = Runtime::new().unwrap();
    for deleted in [false, true] {
        let env = Env { handoff: Some(Duration::from_secs(10)), ..Env::memory() };
        let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
        client.block_on(async {
            let (conn, ch) = channel(&a.url).await;
            let other = conn.create_channel().await.unwrap();
            wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
            let q = declare_on(&a, &b, &ch, "used").await;
            ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
            assert_eq!(publish_confirmed(&ch, &q, 0..5).await.len(), 5);
            let get = async |ch: &Channel| ch.basic_get(q.as_str().into(), BasicGetOptions::default()).await.unwrap().expect("a message");
            let first = get(&ch).await;
            let nodes = a.nodes.clone();
            let drained = a.spawn(async move { nodes.drain(Duration::from_secs(15)).await });
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!drained.is_finished() && a.owns(&q), "it waits for the first one's ack");
            if deleted {
                assert_eq!(ch.queue_delete(q.as_str().into(), QueueDeleteOptions::default()).await.unwrap(), 4);
                drained.await.unwrap();
                let key = mq_cluster::queue_key("/", &q, 0);
                wait_until("it's gone everywhere", Duration::from_secs(10), async || [&a, &b].iter().all(|n| n.broker.vhost("/").unwrap().queue(&q).is_none() && !n.nodes.owns(&key))).await;
                return;
            }
            let ((), second) = tokio::join!(
                async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    first.ack(BasicAckOptions::default()).await.unwrap();
                },
                get(&other)
            );
            drained.await.unwrap();
            assert!(b.owns(&q));
            second.ack(BasicAckOptions::default()).await.unwrap();
            assert_eq!((&first.data[..], &second.data[..]), (&b"0"[..], &b"1"[..]));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(consume_ids(&b.url, &q, 3, Duration::from_secs(5)).await, HashSet::from([2, 3, 4]));
        });
    }
}

/// A queue is deleted while it's handed on, and its log is so slow that this is done only after the owner has
/// waited long enough. It isn't handed on any more, and who listens to it on another node hears of that. That's
/// so whether the lease is meant for the other node (`drains`) or for the same one again.
fn deleted_while_handed_on(drains: bool) {
    let sticky = Arc::new(Sticky { logs: mq_core::log::MemStore::new(), stuck: tokio::sync::watch::channel(false).0, held: Arc::default(), opened: Default::default() });
    let mut env = Env { logs: Some(sticky.clone()), handoff: Some(Duration::from_secs(10)), ..Env::memory() };
    // So is the metadata: the queue's row is there for a while yet.
    env.meta = Arc::new(OneAtATime { all: env.meta.clone(), turn: Default::default(), questions: Default::default(), answered: Default::default(), silent: AtomicBool::new(false), deletes_in: AtomicU64::new(700) });
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        let q = declare_on(&a, &b, &ch, "slow").await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, &q, 0..2).await.len(), 2);
        let _held = ch.basic_get(q.as_str().into(), BasicGetOptions::default()).await.unwrap().expect("a message");
        let (_there, chb) = channel(&b.url).await;
        let mut reads = chb.basic_consume(q.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), reads.next()).await.expect("b's client reads").unwrap().unwrap();
        sticky.stuck.send_replace(true);
        let key = mq_cluster::queue_key("/", &q, 0);
        let opened = || sticky.opened.lock().iter().filter(|log| log.contains(&format!("/{q}/"))).count();
        assert_eq!(opened(), 1);
        if drains {
            let nodes = a.nodes.clone();
            a.spawn(async move { nodes.drain(Duration::from_secs(15)).await });
        } else {
            assert!(a.nodes.handoff(&key));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        // The deletion comes behind a write that waits.
        let _written = ch.basic_publish("".into(), q.as_str().into(), BasicPublishOptions::default(), b"2", BasicProperties::default()).await.unwrap();
        let deleted = tokio::spawn({
            let (ch, q) = (ch.clone(), q.clone());
            async move { ch.queue_delete(q.as_str().into(), QueueDeleteOptions::default()).await }
        });
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(sticky.held.load(Ordering::SeqCst) > 0 && !deleted.is_finished());
        sticky.stuck.send_replace(false);
        tokio::time::timeout(Duration::from_secs(5), deleted).await.expect("it's deleted").unwrap().unwrap();
        wait_until("it's gone everywhere", Duration::from_secs(5), async || [&a, &b].iter().all(|n| n.broker.vhost("/").unwrap().queue(&q).is_none() && !n.nodes.owns(&key))).await;
        wait_until("and its lease", Duration::from_secs(5), async || b.nodes.lease_record(&key).unwrap().is_none()).await;
        let end = async {
            while let Some(Ok(_)) = reads.next().await {}
        };
        tokio::time::timeout(Duration::from_secs(5), end).await.expect("b's client is told");
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(opened(), 1, "nobody has opened its log again");
    });
}

#[test]
fn a_deletion_that_takes_long_ends_a_hand_over() {
    deleted_while_handed_on(false);
}

#[test]
fn a_deletion_that_takes_long_ends_a_drain() {
    deleted_while_handed_on(true);
}

/// A queue is deleted and declared anew under its name, again and again, while a client still holds messages of
/// the ones before. The last one is handed on with its message like any other.
#[test]
fn a_queue_that_was_declared_again_is_handed_on() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        let q = (0..).map(|i| format!("q{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "a")).unwrap();
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let mut held = Vec::new();
        for i in 0..40 {
            declare(&ch, &q).await;
            assert_eq!(publish_confirmed(&ch, &q, i..i + 1).await, [i]);
            held.push(ch.basic_get(q.as_str().into(), BasicGetOptions::default()).await.unwrap().expect("its message"));
            ch.queue_delete(q.as_str().into(), QueueDeleteOptions::default()).await.unwrap();
        }
        declare(&ch, &q).await;
        assert_eq!(publish_confirmed(&ch, &q, 100..101).await, [100]);
        known_on(&b, &q).await;
        let nodes = a.nodes.clone();
        a.spawn(async move { nodes.drain(Duration::from_secs(15)).await }).await.unwrap();
        wait_until("it runs on b", Duration::from_secs(10), async || b.owns(&q)).await;
        assert_eq!(consume_ids(&b.url, &q, 1, Duration::from_secs(5)).await, HashSet::from([100]));
    });
}

/// A queue whose log is slow answers a new consumer late, and a stream a new subscription. What a
/// consumer of another queue held on the same node goes back to that queue at once all the same.
#[test]
fn a_slow_queue_holds_up_no_other() {
    struct Nobody;
    impl mq_core::queue::stream::ChunkSink for Nobody {
        fn has_credit(&self) -> bool {
            false
        }
        fn max_bytes(&self) -> usize {
            0
        }
        fn deliver(&self, _: mq_core::queue::stream::Chunk) {}
        fn cancelled(&self) {}
    }
    let (stuck, _) = tokio::sync::watch::channel(false);
    let sticky = Arc::new(Sticky { logs: mq_core::log::MemStore::new(), stuck, held: Arc::default(), opened: Default::default() });
    let env = Env { logs: Some(sticky.clone()), ..Env::memory() };
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        // (Until then either thinks that all queues are its own, and they'd move in the middle of it.)
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let mut stream = FieldTable::default();
        stream.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
        for i in 0..8 {
            declare(&cha, &format!("slow{i}")).await;
            declare(&cha, &format!("quick{i}")).await;
            cha.queue_declare(format!("slow-stream{i}").as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, stream.clone()).await.unwrap();
        }
        let of_a = |kind: &str| (0..8).map(|i| format!("{kind}{i}")).find(|q| a.owns(q));
        // Where placement puts them, so that none moves in the middle of it.
        let settled = |q: String| a.nodes.preferred(&mq_cluster::queue_key("/", &q, 0)).is_some_and(|n| (n.id == a.nodes.node_id()) == a.owns(&q) && a.owns(&q) != b.owns(&q));
        wait_until("each on its node", Duration::from_secs(10), async || ["slow", "quick", "slow-stream"].iter().all(|k| (0..8).all(|i| settled(format!("{k}{i}"))) && of_a(k).is_some())).await;
        let quick = of_a("quick").unwrap();
        known_on(&b, &quick).await;
        for slow in [of_a("slow").unwrap(), of_a("slow-stream").unwrap()] {
            known_on(&b, &slow).await;
            assert_eq!(publish_confirmed(&cha, &quick, 0..5).await.len(), 5);
            // On the other node somebody reads and doesn't answer.
            let (_cb, holds) = channel(&b.url).await;
            let mut held = holds.basic_consume(quick.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
            for _ in 0..5 {
                tokio::time::timeout(Duration::from_secs(5), held.next()).await.unwrap().unwrap().unwrap();
            }
            // The slow one is in the middle of a write when a reader comes to it from there.
            sticky.stuck.send_replace(true);
            let props = BasicProperties::default().with_delivery_mode(2);
            let written = cha.basic_publish("".into(), slow.as_str().into(), BasicPublishOptions::default(), b"0", props).await.unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let comes = if slow.starts_with("slow-stream") {
                let q = b.broker.vhost("/").unwrap().queue(&slow).unwrap();
                let sub = mq_core::queue::stream::ChunkSubscription {
                    id: b.broker.next_id(),
                    conn: b.broker.next_id(),
                    tag: "reads".into(),
                    offset: mq_core::queue::StreamOffset::First,
                    filters: None,
                    match_unfiltered: false,
                    properties: Default::default(),
                    sink: Arc::new(Nobody),
                };
                tokio::spawn(async move { q.stream_subscribe(sub).await.unwrap() as usize })
            } else {
                let (url, slow) = (b.url.clone(), slow.clone());
                tokio::spawn(async move { 1 - consume_ids(&url, &slow, 1, Duration::from_secs(20)).await.len() })
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            // The reader goes.
            holds.close(200, "bye".into()).await.unwrap();
            assert_eq!(consume_ids(&a.url, &quick, 5, Duration::from_secs(3)).await.len(), 5, "beside {slow}");
            assert!(!comes.is_finished() && a.owns(&slow));
            sticky.stuck.send_replace(false);
            assert_eq!(comes.await.unwrap(), 0);
            assert!(written.await.unwrap().is_ack());
        }
    });
}

/// A new queue that runs on `a`, and that `b` knows.
async fn declare_on(a: &Node, b: &Node, ch: &Channel, name: &str) -> String {
    wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2 && b.nodes.nodes().len() == 2).await;
    for i in 0..8 {
        declare(ch, &format!("{name}{i}")).await;
    }
    let settled = |q: &str| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|n| n.id == "a") && a.owns(q);
    let of_a = || (0..8).map(|i| format!("{name}{i}")).find(|q| settled(q));
    wait_until("a queue on a", Duration::from_secs(10), async || of_a().is_some()).await;
    let queue = of_a().unwrap();
    known_on(b, &queue).await;
    queue
}

/// A client that takes so many messages, and no more.
struct Slow(usize, parking_lot::Mutex<Vec<u64>>);

impl ConsumerSink for Slow {
    fn has_credit(&self) -> bool {
        self.1.lock().len() < self.0
    }
    fn deliver(&self, d: mq_core::queue::Delivery) {
        self.1.lock().push(d.seq);
    }
    fn cancelled(&self, _: &str) {}
}

/// A consumer on another node than its queue leaves while messages are on their way to it. Those its
/// client never got are handed out again at once, in order, though its channel knows nothing of them;
/// and those it got, when its channel closes.
#[test]
fn a_consumer_that_leaves_gives_back_what_was_on_its_way() {
    /// Everything `queue` hands out within a second: ids, and whether it was handed out before.
    async fn rest(url: &str, queue: &str) -> Vec<(u32, bool)> {
        let (_c, ch) = channel(url).await;
        let mut c = ch.basic_consume(queue.into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        let (mut got, until) = (Vec::new(), tokio::time::Instant::now() + Duration::from_secs(1));
        while let Ok(Some(Ok(d))) = tokio::time::timeout_at(until, c.next()).await {
            got.push((std::str::from_utf8(&d.data).unwrap().parse().unwrap(), d.redelivered));
            d.ack(BasicAckOptions::default()).await.unwrap();
        }
        got
    }
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let queue = declare_on(&a, &b, &cha, "leave").await;
        let q = b.broker.vhost("/").unwrap().queue(&queue).unwrap();
        // How every protocol does it: `cancel`, `channel_closed`, or one after the other.
        for (takes, cancels, closes) in [(0, true, false), (0, false, true), (5, true, false), (5, false, true), (5, true, true)] {
            let at = format!("takes {takes}, cancels: {cancels}, closes: {closes}");
            assert_eq!(publish_confirmed(&cha, &queue, 0..100).await.len(), 100);
            let (id, sink) = (b.broker.next_id(), Arc::new(Slow(takes, Default::default())));
            let spec = ConsumerSpec { tag: "t".into(), channel: id, conn: b.broker.next_id(), no_ack: false, exclusive: false, priority: 0, args: Default::default(), sink: sink.clone() };
            let on = q.clone();
            b.spawn(async move { on.consume(spec).await }).await.unwrap().unwrap();
            // At once: what the owner hands out is on its way, or waits here for the client.
            wait_until("the client has its messages", Duration::from_secs(5), async || sink.1.lock().len() == takes).await;
            let on = q.clone();
            b.spawn(async move {
                if cancels {
                    assert!(on.cancel(id, "t".into()).await);
                }
                if closes {
                    on.channel_closed(id).await;
                }
            })
            .await
            .unwrap();
            let got = rest(&a.url, &queue).await;
            let first = if closes { 0 } else { takes as u32 };
            assert_eq!(got.iter().map(|(i, _)| *i).collect::<Vec<_>>(), (first..100).collect::<Vec<_>>(), "{at}");
            // Marked are those that had been handed out, and none behind them: 64 are on their way at most.
            let marked = got.iter().filter(|(_, again)| *again).count();
            assert!(got[..marked].iter().all(|(_, again)| *again) && marked <= 64 + takes, "{at}: {got:?}");
            assert!(!closes || marked >= takes, "{at}: {got:?}");
            if !closes {
                let on = q.clone();
                b.spawn(async move { on.channel_closed(id).await }).await.unwrap();
                assert_eq!(rest(&a.url, &queue).await, (0..first).map(|i| (i, true)).collect::<Vec<_>>(), "{at}, then its channel closes");
            }
        }
    });
}

/// Clients come and go on another node than their queue, each with one message in hand. Only what they
/// had in hand counts as delivered: the queue's delivery limit (20) takes that one, and no other.
#[test]
fn only_what_a_client_got_counts_as_delivered() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let queue = declare_on(&a, &b, &cha, "limit").await;
        assert_eq!(publish_confirmed(&cha, &queue, 0..100).await.len(), 100);
        let consume = async |ch: &Channel| ch.basic_consume(queue.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        for round in 0..25 {
            let (c, ch) = channel(&b.url).await;
            ch.basic_qos(1, BasicQosOptions::default()).await.unwrap();
            // Kept until the end: a consumer that's dropped cancels.
            let mut one = consume(&ch).await;
            let d = tokio::time::timeout(Duration::from_secs(5), one.next()).await.expect("a message").unwrap().unwrap();
            // The limit takes the first one after 21 deliveries.
            assert_eq!(std::str::from_utf8(&d.data).unwrap(), if round <= 20 { "0" } else { "1" }, "round {round}");
            // By turns the channel closes, and the whole connection.
            if round % 2 == 0 { ch.close(200, "bye".into()).await.unwrap() } else { c.close(200, "bye".into()).await.unwrap() }
        }
        let (_c, ch) = channel(&a.url).await;
        let (mut all, mut got) = (consume(&ch).await, Vec::new());
        while let Ok(Some(Ok(d))) = tokio::time::timeout(Duration::from_secs(2), all.next()).await {
            got.push(std::str::from_utf8(&d.data).unwrap().parse::<u32>().unwrap());
            d.ack(BasicAckOptions::default()).await.unwrap();
        }
        assert_eq!(got, (1..100).collect::<Vec<_>>());
    });
}

/// Takes `n` messages out of a queue: those that count as delivered before, and how often.
async fn delivered_before(ch: &Channel, queue: &str, n: usize) -> Vec<(u32, i64)> {
    let mut all = ch.basic_consume(queue.into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
    let mut counted = std::collections::BTreeMap::new();
    while counted.len() < n {
        let d = tokio::time::timeout(Duration::from_secs(20), all.next()).await.expect("all of them").unwrap().unwrap();
        let times = d.properties.headers().as_ref().and_then(|h| h.inner().get("x-delivery-count").and_then(|v| v.as_long_long_int())).unwrap_or(0);
        counted.insert(std::str::from_utf8(&d.data).unwrap().parse().unwrap(), times);
        d.ack(BasicAckOptions::default()).await.unwrap();
    }
    counted.into_iter().filter(|(_, times)| *times > 0).collect()
}

/// A node stops as it does at every update, with messages on their way to its clients: one leaves when it's
/// asked to, another never answers. What they got counts as delivered, the rest doesn't.
#[test]
fn a_node_that_stops_gives_back_what_its_clients_never_got() {
    let env = Env::memory();
    let (a, mut b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let queues = [declare_on(&a, &b, &cha, "stop").await, declare_on(&a, &b, &cha, "still").await];
        for q in &queues {
            assert_eq!(publish_confirmed(&cha, q, 0..100).await.len(), 100);
        }
        let (_cb, chb) = channel(&b.url).await;
        chb.basic_qos(1, BasicQosOptions::default()).await.unwrap();
        let mut one = chb.basic_consume(queues[0].as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), one.next()).await.expect("a message").unwrap().is_ok());
        let sink = Arc::new(Slow(1, Default::default()));
        let spec = ConsumerSpec { tag: "t".into(), channel: b.broker.next_id(), conn: b.broker.next_id(), no_ack: false, exclusive: false, priority: 0, args: Default::default(), sink: sink.clone() };
        let q = b.broker.vhost("/").unwrap().queue(&queues[1]).unwrap();
        b.spawn(async move { q.consume(spec).await }).await.unwrap().unwrap();
        wait_until("it has its message", Duration::from_secs(5), async || sink.1.lock().len() == 1).await;
        // rolld's order.
        let (broker, cluster) = (b.broker.clone(), b.cluster.clone());
        b.spawn(async move {
            broker.drain(Duration::from_millis(200)).await;
            broker.settle().await;
            cluster.leave().await;
            broker.stop().await;
        })
        .await
        .unwrap();
        b.kill();
        for q in &queues {
            assert_eq!(delivered_before(&cha, q, 100).await, [(0, 1)], "{q}");
        }
    });
}

/// A client's node dies. Only what the client got counts as delivered.
#[test]
fn what_a_dead_nodes_clients_never_got_does_not_count() {
    let env = Env::memory();
    let (a, mut b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let queue = declare_on(&a, &b, &cha, "dead").await;
        assert_eq!(publish_confirmed(&cha, &queue, 0..100).await.len(), 100);
        let (_c, ch) = channel(&b.url).await;
        ch.basic_qos(1, BasicQosOptions::default()).await.unwrap();
        let mut one = ch.basic_consume(queue.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), one.next()).await.expect("a message").unwrap().is_ok());
        // Its node says so.
        tokio::time::sleep(Duration::from_millis(200)).await;
        b.kill();
        assert_eq!(delivered_before(&cha, &queue, 100).await, [(0, 1)]);
    });
}

/// A client closes a channel with a consumer and goes on with another one of its connection: what it asks next
/// finds the messages of the closed one back in the queue.
#[test]
fn what_follows_a_closed_channel_finds_its_messages() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let queue = declare_on(&a, &b, &cha, "after").await;
        let (c, other) = channel(&b.url).await;
        for round in 0..30 {
            assert_eq!(publish_confirmed(&cha, &queue, 0..10).await.len(), 10);
            let ch = c.create_channel().await.unwrap();
            ch.basic_qos(1, BasicQosOptions::default()).await.unwrap();
            let mut one = ch.basic_consume(queue.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_secs(5), one.next()).await.expect("a message").unwrap().is_ok());
            ch.close(200, "bye".into()).await.unwrap();
            if round % 2 == 0 {
                let d = other.basic_get(queue.as_str().into(), BasicGetOptions { no_ack: true }).await.unwrap();
                assert_eq!(d.expect("a message").data, b"0", "round {round}");
            }
            other.queue_purge(queue.as_str().into(), QueuePurgeOptions::default()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(cha.basic_get(queue.as_str().into(), BasicGetOptions { no_ack: true }).await.unwrap().is_none(), "round {round}: a message outlived the purge");
        }
    });
}

/// A deleted user's connections close on every node, whichever one it was deleted on: a consumer
/// that already reads would go on getting messages otherwise. Everybody else's stay.
#[test]
fn a_deleted_user_is_disconnected_on_every_node() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        a.broker.put_user(mq_core::auth::User::new("shop", "pw", vec![])).await.unwrap();
        a.broker.set_permission(&a.broker.of("/").unwrap(), "shop", mq_core::auth::Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() }).await.unwrap();
        wait_until("the user on b", Duration::from_secs(5), async || b.broker.user("shop").is_some() && b.broker.permission("/", "shop").is_some()).await;
        let (_guest, cha) = channel(&a.url).await;
        declare(&cha, "orders").await;
        known_on(&b, "orders").await;

        let (here, _x) = channel(&a.url.replace("guest:guest", "shop:pw")).await;
        let (there, chb) = channel(&b.url.replace("guest:guest", "shop:pw")).await;
        let mut reads = chb.basic_consume("orders".into(), "".into(), BasicConsumeOptions { no_ack: true, ..Default::default() }, FieldTable::default()).await.unwrap();
        let (other, chg) = channel(&b.url).await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&cha, "orders", 0..1).await, [0]);
        assert_eq!(tokio::time::timeout(Duration::from_secs(10), reads.next()).await.unwrap().unwrap().unwrap().data, b"0");

        assert!(a.broker.delete_user("shop").await.unwrap());
        wait_until("closed where it was deleted", Duration::from_secs(5), async || !here.status().connected()).await;
        wait_until("closed on the other node", Duration::from_secs(5), async || !there.status().connected()).await;
        assert!(other.status().connected() && chg.status().connected(), "nobody else's connection closes");
    });
}

/// The nodes' metadata over one connection: a question for rows' histories takes a moment, one after
/// the other.
struct OneAtATime {
    all: Arc<dyn MetaStore>,
    turn: tokio::sync::Mutex<()>,
    questions: AtomicUsize,
    answered: parking_lot::Mutex<HashSet<String>>,
    silent: AtomicBool,
    /// How many ms it takes to delete a queue.
    deletes_in: AtomicU64,
}

#[async_trait::async_trait]
impl MetaStore for OneAtATime {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&serde_json::Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<serde_json::Value>> {
        self.all.get(kind, key).await
    }
    async fn put(&self, kind: &str, key: &str, value: &serde_json::Value) -> anyhow::Result<i64> {
        self.all.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.all.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
        self.all.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &serde_json::Value) -> anyhow::Result<Option<i64>> {
        self.all.cas(kind, key, expected, value).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(serde_json::Value, i64)>> {
        self.all.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<mq_core::meta::Change>, i64)> {
        self.all.changes_since(version).await
    }
    async fn history(&self, kind: &str, key: &str) -> anyhow::Result<Vec<Option<serde_json::Value>>> {
        Ok(self.histories(kind, &[key.to_string()]).await?.remove(key).unwrap_or_default())
    }
    async fn histories(&self, kind: &str, keys: &[String]) -> anyhow::Result<HashMap<String, Vec<Option<serde_json::Value>>>> {
        let _turn = self.turn.lock().await;
        self.questions.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(if self.silent.load(Ordering::SeqCst) { 60_000 } else { 50 })).await;
        self.answered.lock().extend(keys.iter().cloned());
        self.all.histories(kind, keys).await
    }
    async fn delete_queue(&self, vhost: &str, name: &str, version: i64) -> anyhow::Result<bool> {
        tokio::time::sleep(Duration::from_millis(self.deletes_in.load(Ordering::SeqCst))).await;
        self.all.delete_queue(vhost, name, version).await
    }
    fn describe(&self) -> String {
        "one at a time".into()
    }
}

/// A node that takes over many queues at once finds out for each which log it has, however long the
/// line. A store that answers nobody holds them up once, not one after the other.
#[test]
fn many_queues_that_move_at_once_are_all_asked_for() {
    for silent in [false, true] {
        let mut env = Env::memory();
        let many = if silent { 20 } else { 200 };
        let mut a = Node::start(&env, "a");
        let meta = Arc::new(OneAtATime { all: env.meta.clone(), turn: Default::default(), questions: Default::default(), answered: Default::default(), silent: AtomicBool::new(silent), deletes_in: Default::default() });
        env.meta = meta.clone();
        let client = Runtime::new().unwrap();
        client.block_on(async {
            let (_a, ch) = channel(&a.url).await;
            for i in 0..many {
                declare(&ch, &format!("q{i}")).await;
            }
        });
        let b = Node::start(&env, "b");
        client.block_on(known_on(&b, &format!("q{}", many - 1)));
        let before = b.cluster.owned_count();
        let asked = meta.questions.load(Ordering::SeqCst);
        let began = Instant::now();
        a.kill();
        client.block_on(wait_until("b runs them all", Duration::from_secs(40), async || b.cluster.owned_count() == many));
        let (took, moved, answered) = (began.elapsed(), many - before, meta.answered.lock().len());
        let questions = meta.questions.load(Ordering::SeqCst) - asked;
        println!("{moved} queues moved in {took:?}, {answered} answered to {questions} questions, silent: {silent}");
        if silent {
            assert!(took < Duration::from_secs(12), "{took:?}");
        } else {
            // Those it took when it joined have asked, too.
            assert_eq!(answered, many);
            assert!(questions < moved / 4, "{questions} questions for {moved} queues");
        }
    }
}

/// The nodes' metadata, of which a node can't read single rows while `gone` is set.
struct Gappy {
    all: Arc<dyn MetaStore>,
    gone: AtomicBool,
}

#[async_trait::async_trait]
impl MetaStore for Gappy {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&serde_json::Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<serde_json::Value>> {
        anyhow::ensure!(!self.gone.load(Ordering::SeqCst), "connection closed");
        self.all.get(kind, key).await
    }
    async fn put(&self, kind: &str, key: &str, value: &serde_json::Value) -> anyhow::Result<i64> {
        self.all.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.all.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
        self.all.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &serde_json::Value) -> anyhow::Result<Option<i64>> {
        self.all.cas(kind, key, expected, value).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(serde_json::Value, i64)>> {
        self.all.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<mq_core::meta::Change>, i64)> {
        self.all.changes_since(version).await
    }
    fn describe(&self) -> String {
        "gappy".into()
    }
}

/// A node that hears of a queue but can't read what it is learns of it as soon as it can.
#[test]
fn a_node_learns_of_a_queue_it_could_not_read_at_first() {
    let mut env = Env::memory();
    let a = Node::start(&env, "a");
    let meta = Arc::new(Gappy { all: env.meta.clone(), gone: AtomicBool::new(false) });
    env.meta = meta.clone();
    let b = Node::start(&env, "b");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_a, cha) = channel(&a.url).await;
        meta.gone.store(true, Ordering::SeqCst);
        declare(&cha, "orders").await;
        wait_until("a failed try", Duration::from_secs(5), async || b.broker.picture.has_missed()).await;
        meta.gone.store(false, Ordering::SeqCst);
        known_on(&b, "orders").await;
        let (_b, chb) = channel(&b.url).await;
        chb.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&chb, "orders", 0..5).await, [0, 1, 2, 3, 4]);
        assert_eq!(consume_ids(&a.url, "orders", 5, Duration::from_secs(10)).await.len(), 5);
    });
}

/// A queue in parts is deleted at once, whichever node is asked, and nothing of it stays in storage.
#[test]
fn a_queue_in_parts_is_deleted_whole() {
    let env = Env::memory();
    let nodes = [Node::start(&env, "a"), Node::start(&env, "b")];
    Runtime::new().unwrap().block_on(async {
        let (_a, cha) = channel(&nodes[0].url).await;
        let (_b, chb) = channel(&nodes[1].url).await;
        for i in 0..30 {
            let name = format!("parts{i}");
            let mut args = FieldTable::default();
            args.insert("x-partitions".into(), AMQPValue::LongInt(4));
            cha.queue_declare(name.as_str().into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
            wait_until("it on b", Duration::from_secs(5), async || nodes[1].broker.vhost("/").unwrap().queue(&name).is_some()).await;
            let ch = if i % 2 == 0 { &cha } else { &chb };
            let deleted = tokio::time::timeout(Duration::from_secs(5), ch.queue_delete(name.as_str().into(), QueueDeleteOptions::default())).await;
            deleted.unwrap_or_else(|_| panic!("no answer for {name}")).unwrap();
        }
        wait_until("no log left", Duration::from_secs(10), async || {
            env.objects.list(None).filter(|o| std::future::ready(o.as_ref().is_ok_and(|o| o.location.as_ref().contains("parts")))).count().await == 0
        })
        .await;
    });
}

/// Dead-letter headers a message is sent with decide nothing about its way, whichever node it's
/// sent to.
#[test]
fn sent_death_headers_are_no_history_on_any_node() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    Runtime::new().unwrap().block_on(async {
        let text = |t: &str| AMQPValue::LongString(t.into());
        let (_ca, cha) = channel(&a.url).await;
        declare(&cha, "work").await;
        let mut waits = quorum();
        waits.insert("x-message-ttl".into(), AMQPValue::LongInt(200));
        waits.insert("x-dead-letter-exchange".into(), text(""));
        waits.insert("x-dead-letter-routing-key".into(), text("work"));
        cha.queue_declare("wait".into(), QueueDeclareOptions { durable: true, ..Default::default() }, waits).await.unwrap();
        known_on(&b, "work").await;
        known_on(&b, "wait").await;
        let (mut death, mut sent) = (FieldTable::default(), FieldTable::default());
        death.insert("queue".into(), text("work"));
        death.insert("reason".into(), text("expired"));
        sent.insert("x-death".into(), AMQPValue::FieldArray(vec![AMQPValue::FieldTable(death)].into()));
        for (id, node) in [("0", &a), ("1", &b)] {
            let (_c, ch) = channel(&node.url).await;
            ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
            let props = BasicProperties::default().with_delivery_mode(2).with_headers(sent.clone());
            let c = ch.basic_publish("".into(), "wait".into(), BasicPublishOptions::default(), id.as_bytes(), props).await.unwrap().await.unwrap();
            assert!(c.is_ack());
        }
        assert_eq!(consume_ids(&a.url, "work", 2, Duration::from_secs(10)).await, HashSet::from([0, 1]));
    });
}

/// The owner dies while a publisher on another node waits for confirms: another node takes the
/// lease over once it lapses, replays the log, and every confirmed message is there.
fn owner_killed_under_load(env: Env) {
    let mut nodes: Vec<Node> = ["a", "b", "c"].iter().map(|id| Node::start(&env, id)).collect();
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&nodes[0].url).await;
        declare(&cha, "jobs").await;
        wait_until("an owner", Duration::from_secs(10), async || nodes.iter().any(|n| n.owns("jobs"))).await;
        let owner = nodes.iter().position(|n| n.owns("jobs")).unwrap();
        let (p, q) = ((owner + 1) % 3, (owner + 2) % 3);
        known_on(&nodes[p], "jobs").await;
        let (_cp, chp) = channel(&nodes[p].url).await;
        chp.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let publisher = {
            let chp = chp.clone();
            tokio::spawn(async move {
                let mut confirmed = Vec::new();
                let t = Instant::now();
                let mut next = 0;
                // Keep publishing (and retrying what wasn't confirmed, as a real publisher would)
                // until 3000 are confirmed.
                while confirmed.len() < 3000 && t.elapsed() < Duration::from_secs(60) {
                    let have: HashSet<u32> = confirmed.iter().copied().collect();
                    let batch: Vec<u32> = (0..next).filter(|i| !have.contains(i)).chain(next..next + 100).take(100).collect();
                    next = next.max(batch.last().map_or(0, |l| l + 1));
                    confirmed.extend(publish_confirmed(&chp, "jobs", batch.into_iter()).await);
                }
                confirmed
            })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        nodes[owner].kill();
        let killed = Instant::now();
        let confirmed = publisher.await.unwrap();
        assert!(confirmed.len() >= 3000, "publishing recovered after the owner died ({} confirmed)", confirmed.len());
        wait_until("a survivor owns the queue", Duration::from_secs(10), async || nodes[p].owns("jobs") || nodes[q].owns("jobs")).await;
        eprintln!("failover: 3000 confirmed {:?} after the kill", killed.elapsed());

        let want: HashSet<u32> = confirmed.into_iter().collect();
        let seen = consume_ids(&nodes[q].url, "jobs", want.len(), Duration::from_secs(30)).await;
        let lost: Vec<_> = want.difference(&seen).collect();
        assert!(lost.is_empty(), "lost {} confirmed messages: {:?}", lost.len(), &lost[..lost.len().min(10)]);
    });
}

#[test]
fn the_owner_killed_under_load_loses_no_confirmed_message() {
    owner_killed_under_load(Env::memory());
}

#[test]
fn the_owner_killed_under_load_loses_no_confirmed_message_on_dynamodb() {
    if let Some(env) = Env::dynamodb("kill") {
        owner_killed_under_load(env);
    }
}

/// Queues spread to nodes that join, and a node that drains (a deploy, scale-in, Spot) hands
/// every queue off, while a consumer and a publisher on other nodes carry on without
/// reconnecting and without losing a confirmed message.
#[test]
fn a_drain_hands_every_queue_off_while_clients_carry_on() {
    let env = Env::memory();
    let a = Node::start(&env, "a");
    let client = Runtime::new().unwrap();
    let queues: Vec<String> = (0..12).map(|i| format!("q{i}")).collect();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        for q in &queues {
            declare(&cha, q).await;
        }
    });
    assert_eq!(a.cluster.owned_count(), 12, "a node alone owns every queue");
    let b = Node::start(&env, "b");
    let c = Node::start(&env, "c");
    client.block_on(async {
        known_on(&b, "q11").await;
        known_on(&c, "q11").await;
        let (cb, chb) = channel(&b.url).await;
        chb.basic_qos(100, BasicQosOptions::default()).await.unwrap();
        let seen = Arc::new(parking_lot::Mutex::new(HashSet::<String>::new()));
        let mut tasks = Vec::new();
        for q in &queues {
            let mut cons = chb.basic_consume(q.as_str().into(), "".into(), BasicConsumeOptions::default(), FieldTable::default()).await.unwrap();
            let seen = seen.clone();
            tasks.push(tokio::spawn(async move {
                while let Some(Ok(d)) = cons.next().await {
                    seen.lock().insert(String::from_utf8(d.data.clone()).unwrap());
                    let _ = d.ack(BasicAckOptions::default()).await;
                }
            }));
        }

        let (_cc, chc) = channel(&c.url).await;
        chc.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let publisher = {
            let (chc, queues) = (chc.clone(), queues.clone());
            tokio::spawn(async move {
                let mut confirmed = HashSet::new();
                for round in 0..300u32 {
                    for q in &queues {
                        let body = format!("{q}:{round}");
                        let props = BasicProperties::default().with_delivery_mode(2);
                        if let Ok(p) = chc.basic_publish("".into(), q.as_str().into(), BasicPublishOptions::default(), body.as_bytes(), props).await
                            && let Ok(Ok(conf)) = tokio::time::timeout(Duration::from_secs(10), p).await
                            && conf.is_ack()
                        {
                            confirmed.insert(body);
                        }
                    }
                }
                confirmed
            })
        };

        // roll-cluster rebalances onto the new nodes while traffic flows.
        wait_until("queues spread over b and c", Duration::from_secs(20), async || b.cluster.owned_count() > 0 && c.cluster.owned_count() > 0).await;

        // A rolling upgrade: a drains completely while traffic keeps flowing.
        let an = a.nodes.clone();
        a.spawn(async move { an.drain(Duration::from_secs(15)).await }).await.unwrap();
        assert_eq!(a.cluster.owned_count(), 0, "the drain handed off every queue");
        wait_until("b and c own every queue", Duration::from_secs(10), async || b.cluster.owned_count() + c.cluster.owned_count() == 12).await;

        let confirmed = publisher.await.unwrap();
        assert_eq!(confirmed.len(), 300 * 12, "every publish confirmed through the moves");
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(20) && !confirmed.iter().all(|m| seen.lock().contains(m)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let missing = confirmed.iter().filter(|m| !seen.lock().contains(*m)).count();
        assert_eq!(missing, 0, "the consumer on b received every confirmed message without reconnecting");
        assert!(cb.status().connected(), "client connections never moved");
        for t in tasks {
            t.abort();
        }
    });
}

/// An owner that vanishes without a word (its connections neither close nor answer, as when a
/// machine dies) doesn't hold up its queue's publishers on other nodes past a lease: the RPC
/// connection to it is dropped when it stops answering pings, so a publish in flight goes to the
/// next owner and is confirmed there, and nothing confirmed before is lost.
#[test]
fn an_owner_that_vanishes_without_a_word_holds_nothing_up() {
    let env = Env::memory();
    let client = Runtime::new().unwrap();
    let cuts: [Arc<Cut>; 2] = Default::default();
    let nodes = [Node::start_with(&env, "a", Some((&client, cuts[0].clone()))), Node::start_with(&env, "b", Some((&client, cuts[1].clone())))];
    client.block_on(async {
        let (_c, ch) = channel(&nodes[0].url).await;
        declare(&ch, "silent").await;
        known_on(&nodes[1], "silent").await;
        let key = mq_cluster::queue_key("/", "silent", 0);
        wait_until("the queue on its node", Duration::from_secs(10), async || {
            let at = nodes[0].nodes.preferred(&key).map(|n| n.id);
            nodes.iter().any(|n| Some(n.nodes.node_id()) == at.as_deref() && n.owns("silent"))
        })
        .await;
        let owner = nodes.iter().position(|n| n.owns("silent")).unwrap();
        let other = &nodes[1 - owner];
        let (_c, ch) = channel(&other.url).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let mut confirmed = publish_confirmed(&ch, "silent", 0..50).await;
        assert_eq!(confirmed.len(), 50);

        // The owner goes silent: its membership stops (its lease lapses) and its connections
        // carry nothing more, without closing.
        cuts[owner].silent.store(true, Ordering::SeqCst);
        assert!(cuts[owner].open.load(Ordering::SeqCst) > 0);
        nodes[owner].nodes.fault_kill();
        let t = Instant::now();
        let props = BasicProperties::default().with_delivery_mode(2).with_message_id("50".into());
        let c = ch.basic_publish("".into(), "silent".into(), BasicPublishOptions::default(), b"50", props).await.unwrap();
        let c = tokio::time::timeout(Duration::from_secs(25), c).await.expect("the publish in flight is confirmed by the next owner").unwrap();
        assert!(c.is_ack(), "{c:?}");
        confirmed.push(50);
        assert!(other.owns("silent"), "the other node took the queue over");
        wait_until("no connection to it is left", Duration::from_secs(5), async || cuts[owner].open.load(Ordering::SeqCst) == 0).await;
        eprintln!("confirmed {:.1}s after the owner went silent", t.elapsed().as_secs_f64());
        confirmed.extend(publish_confirmed(&ch, "silent", 51..100).await);
        assert_eq!(confirmed.len(), 100);
        let seen = consume_ids(&other.url, "silent", 100, Duration::from_secs(20)).await;
        assert_eq!(seen, confirmed.into_iter().collect::<HashSet<u32>>(), "every confirmed message is there");
    });
}

/// A node that drained (its queues handed off, the cluster left) keeps serving the clients still
/// connected to it until it closes them: their publishes go to the queues' new owners.
#[test]
fn a_drained_node_serves_its_clients_until_it_closes_them() {
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_ca, cha) = channel(&a.url).await;
        declare(&cha, "after").await;
        known_on(&b, "after").await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&cha, "after", 0..20).await.len(), 20);
        let an = a.nodes.clone();
        a.spawn(async move { an.drain(Duration::from_secs(15)).await }).await.unwrap();
        assert_eq!(a.cluster.owned_count(), 0);
        let t = Instant::now();
        let after = publish_confirmed(&cha, "after", 20..40).await;
        assert_eq!(after.len(), 20, "publishes through the drained node, {:.1}s", t.elapsed().as_secs_f64());
        assert!(t.elapsed() < Duration::from_secs(3), "they waited {:.1}s", t.elapsed().as_secs_f64());
        let seen = consume_ids(&b.url, "after", 40, Duration::from_secs(20)).await;
        assert_eq!(seen, (0..40).collect::<HashSet<u32>>());
        // The last node stops as rolld does (drain, leave, then the broker): with no node left to
        // take its queues, the broker still stops.
        let (bn, bc, bb) = (b.nodes.clone(), b.cluster.clone(), b.broker.clone());
        let stopped = b.spawn(async move {
            bn.drain(Duration::from_secs(15)).await;
            bc.leave().await;
            tokio::time::timeout(Duration::from_secs(10), bb.stop()).await.is_ok()
        });
        assert!(stopped.await.unwrap(), "the last node's broker never stopped");
    });
}

/// A node stops as fast when the leases' store has gone silent: nobody can say then where its queues
/// are, and it doesn't ask that for one after the other.
#[test]
fn a_node_stops_while_the_lease_store_is_silent() {
    let env = Env::memory();
    let a = Node::start(&env, "a");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_a, ch) = channel(&a.url).await;
        for i in 0..40 {
            declare(&ch, &format!("q{i}")).await;
        }
        wait_until("a runs them all", Duration::from_secs(5), async || a.cluster.owned_count() == 40).await;
        let wait = Duration::from_millis(300);
        a.nodes.fault_db_silent(wait);
        // As rolld does.
        let (an, ac, ab) = (a.nodes.clone(), a.cluster.clone(), a.broker.clone());
        let took = a.spawn(async move {
            an.drain(Duration::from_secs(5)).await;
            ac.leave().await;
            let began = Instant::now();
            ab.stop().await;
            began.elapsed()
        });
        let took = took.await.unwrap();
        assert!(took < wait * 10, "{took:?} for 40 queues");
    });
}

/// Correctness never rests on the lease: an owner whose membership died but whose process keeps
/// running (cut off, frozen) is fenced out of the log by the next owner, so it can't confirm a
/// message the next owner doesn't have.
#[test]
fn a_deposed_owner_cannot_confirm() {
    let env = Env::memory();
    let a = Node::start(&env, "a");
    let client = Runtime::new().unwrap();
    let (_ca, cha) = client.block_on(async {
        let (ca, cha) = channel(&a.url).await;
        declare(&cha, "fenced").await;
        cha.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&cha, "fenced", 0..100).await.len(), 100);
        assert!(a.owns("fenced"));
        (ca, cha)
    });
    // a's membership dies without a word; its broker, actor and client connection go on.
    a.nodes.fault_kill();
    let b = Node::start(&env, "b");
    client.block_on(async {
        known_on(&b, "fenced").await;
        // Until a's lease lapses b forwards to a (whose actor still confirms: it still owns the
        // log); then b takes the lease over, fencing a's log.
        let (_cb, chb) = channel(&b.url).await;
        chb.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let mut from_b = Vec::new();
        let mut next = 1000;
        let t = Instant::now();
        while !b.owns("fenced") {
            assert!(t.elapsed() < Duration::from_secs(15), "b never took the queue over");
            from_b.extend(publish_confirmed(&chb, "fenced", next..next + 10).await);
            next += 10;
        }
        from_b.extend(publish_confirmed(&chb, "fenced", next..next + 10).await);

        // a still runs the queue it no longer owns: its publishes can't be confirmed.
        let from_a = publish_confirmed(&cha, "fenced", 2000..2010).await;

        let want: HashSet<u32> = (0..100).chain(from_b).collect();
        let seen = consume_ids(&b.url, "fenced", want.len() + from_a.len(), Duration::from_secs(20)).await;
        let kept: Vec<&u32> = from_a.iter().filter(|i| seen.contains(i)).collect();
        assert!(from_a.is_empty(), "a deposed owner confirmed {from_a:?} (the new owner has {kept:?} of them)");
        assert_eq!(seen, want, "the new owner has exactly what was confirmed");
    });
}

/// Stream protocol clients connected to any node publish to and read from the stream's owner:
/// `Metadata` names the owner as leader, as RabbitMQ does for its stream members.
#[test]
fn stream_clients_are_sent_to_the_owner() {
    use rabbitmq_stream_client::Environment;
    use rabbitmq_stream_client::types::{Message, OffsetSpecification};
    let env = Env::memory();
    let (a, b) = (Node::start(&env, "a"), Node::start(&env, "b"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_c, ch) = channel(&a.url).await;
        let mut args = FieldTable::default();
        args.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
        ch.queue_declare("events".into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        known_on(&b, "events").await;
        // Settled where placement puts it (a may take it before it sees b, then hand it over).
        let key = mq_cluster::queue_key("/", "events", 0);
        wait_until("the stream on its node", Duration::from_secs(10), async || {
            let at = a.nodes.preferred(&key).map(|n| n.id);
            [&a, &b].iter().any(|n| Some(n.nodes.node_id()) == at.as_deref() && n.owns("events"))
        })
        .await;
        // Connect to the node that doesn't own it.
        let other = if a.owns("events") { &b } else { &a };
        let env = Environment::builder().host("127.0.0.1").port(other.stream_port).build().await.unwrap();
        let producer = env.producer().build("events").await.unwrap();
        for i in 0..100 {
            producer.send_with_confirm(Message::builder().body(format!("e{i}")).build()).await.unwrap();
        }
        let mut consumer = env.consumer().offset(OffsetSpecification::First).build("events").await.unwrap();
        let mut got = Vec::new();
        while got.len() < 100 {
            let d = tokio::time::timeout(Duration::from_secs(10), consumer.next()).await.expect("deliveries").unwrap().unwrap();
            got.push(String::from_utf8(d.message().data().unwrap().to_vec()).unwrap());
        }
        assert_eq!(got, (0..100).map(|i| format!("e{i}")).collect::<Vec<_>>());
        let _ = producer.close().await;
    });
}

/// Behind the edge, every node answers stream clients as one virtual node at the address the
/// client used (`Open` and `Metadata` name it), and the stream's router carries publishes and
/// reads to wherever the stream runs. A producer (deduplicating) and a consumer that only ever
/// reach a node that doesn't own the stream keep going while the stream moves (its owner drains),
/// without reconnecting: every confirmed message is read once, in order.
#[test]
fn stream_clients_behind_the_edge_see_one_node_across_a_move() {
    use rabbitmq_stream_client::Environment;
    use rabbitmq_stream_client::types::{Message, OffsetSpecification};
    let env = Env::memory();
    let nodes = [Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c")];
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let (_c, ch) = channel(&nodes[0].url).await;
        let mut args = FieldTable::default();
        args.insert("x-queue-type".into(), AMQPValue::LongString("stream".into()));
        ch.queue_declare("events".into(), QueueDeclareOptions { durable: true, ..Default::default() }, args).await.unwrap();
        for n in &nodes {
            known_on(n, "events").await;
        }
        let key = mq_cluster::queue_key("/", "events", 0);
        wait_until("the stream on its node", Duration::from_secs(10), async || {
            let at = nodes[0].nodes.preferred(&key).map(|n| n.id);
            nodes.iter().any(|n| Some(n.nodes.node_id()) == at.as_deref() && n.owns("events"))
        })
        .await;
        let owner = nodes.iter().position(|n| n.owns("events")).unwrap();
        let edge = (owner + 1) % 3;

        // The edge's stream port on a node that doesn't own the stream: one virtual node, at the
        // address the client connects to.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let handle = nodes[edge].stream.clone();
        nodes[edge].spawn(async move {
            while let Ok((sock, peer)) = l.accept().await {
                let (h, local) = (handle.clone(), sock.local_addr().unwrap());
                tokio::spawn(async move { h.serve_connection(sock, peer, local, false, Some(("127.0.0.1".to_string(), port))).await });
            }
        });

        let senv = Environment::builder().host("127.0.0.1").port(port).build().await.unwrap();
        let mut producer = senv.producer().name("app").build("events").await.unwrap();
        let mut consumer = senv.consumer().offset(OffsetSpecification::First).build("events").await.unwrap();
        let got = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let reader = {
            let got = got.clone();
            tokio::spawn(async move {
                while let Ok(Some(Ok(d))) = tokio::time::timeout(Duration::from_secs(20), consumer.next()).await {
                    got.lock().push(String::from_utf8(d.message().data().unwrap().to_vec()).unwrap());
                }
            })
        };
        let mut send = async |i: u32| {
            let c = tokio::time::timeout(Duration::from_secs(20), producer.send_with_confirm(Message::builder().body(format!("e{i}")).build())).await;
            assert!(matches!(c, Ok(Ok(ref c)) if c.confirmed()), "e{i} not confirmed: {c:?}");
        };
        for i in 0..300 {
            send(i).await;
        }
        // The owner drains while the clients carry on: the stream moves.
        let on = nodes[owner].nodes.clone();
        let drain = nodes[owner].spawn(async move { on.drain(Duration::from_secs(15)).await });
        for i in 300..600 {
            send(i).await;
        }
        drain.await.unwrap();
        assert!(!nodes[owner].owns("events") && nodes.iter().any(|n| n.owns("events")), "the stream moved");
        for i in 600..800 {
            send(i).await;
        }
        let want: Vec<String> = (0..800).map(|i| format!("e{i}")).collect();
        let t = Instant::now();
        while got.lock().len() < want.len() && t.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(*got.lock(), want, "read once each, in order");
        // The clients never reached any node but the edge's.
        for (i, n) in nodes.iter().enumerate() {
            let streams = n.broker.connections().iter().filter(|c| c.protocol == "stream").count();
            assert_eq!(streams > 0, i == edge, "stream connections on node {i}: {streams}");
        }
        let _ = producer.close().await;
        reader.abort();
    });
}

// ── DynamoDB Local ──

const DDB_CONTAINER: &str = "roll-cloud-queues-ddb";

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker").args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

extern "C" fn remove_container() {
    let _ = Command::new("docker").args(["rm", "-fv", DDB_CONTAINER]).output();
}

fn answers_http(addr: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect(addr) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 12];
    s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").is_ok() && s.read_exact(&mut buf).is_ok() && buf.starts_with(b"HTTP/")
}

/// DynamoDB Local: `ROLL_CLUSTER_TEST_DYNAMODB` (the gates start one), else a container this
/// test binary starts and removes when it exits. `None` (with a message) without Docker, unless
/// `ROLL_CLUSTER_DYNAMODB_REQUIRED=1`.
fn dynamodb_endpoint() -> Option<String> {
    static EP: OnceLock<Option<String>> = OnceLock::new();
    let ep = EP.get_or_init(|| {
        if let Ok(e) = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB")
            && !e.is_empty()
        {
            return Some(e);
        }
        let port = |s: &str| s.lines().next().and_then(|l| l.rsplit(':').next()).map(str::to_string);
        let p = match docker(&["port", DDB_CONTAINER, "8000/tcp"]).ok().and_then(|s| port(&s)) {
            Some(p) => p,
            None => {
                if let Err(e) = docker(&["run", "-d", "--rm", "--name", DDB_CONTAINER, "-p", "127.0.0.1::8000", "amazon/dynamodb-local"]) {
                    eprintln!("skipping the DynamoDB test: Docker can't start amazon/dynamodb-local ({e})");
                    return None;
                }
                // SAFETY: registering a plain extern "C" function to run at exit.
                unsafe { libc::atexit(remove_container) };
                port(&docker(&["port", DDB_CONTAINER, "8000/tcp"]).ok()?)?
            }
        };
        let addr = format!("127.0.0.1:{p}");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !answers_http(&addr) {
            if Instant::now() > deadline {
                eprintln!("skipping the DynamoDB test: DynamoDB Local never answered on {addr}");
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Some(format!("http://{addr}"))
    });
    if ep.is_none() && std::env::var("ROLL_CLUSTER_DYNAMODB_REQUIRED").is_ok_and(|v| v == "1") {
        panic!("DynamoDB Local is required (ROLL_CLUSTER_DYNAMODB_REQUIRED=1) but isn't available");
    }
    ep.clone()
}

/// How many messages wait is the same from every node, the one that runs the queue included.
#[test]
fn a_queues_numbers_are_right_on_every_node() {
    let env = Env::memory();
    let nodes: Vec<Node> = ["a", "b", "c"].iter().map(|id| Node::start(&env, id)).collect();
    Runtime::new().unwrap().block_on(async {
        let (_c, ch) = channel(&nodes[0].url).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        let names: Vec<String> = (0..9).map(|i| format!("count{i}")).collect();
        for q in &names {
            declare(&ch, q).await;
            assert_eq!(publish_confirmed(&ch, q, 0..3).await.len(), 3);
        }
        for n in &nodes {
            for q in &names {
                known_on(n, q).await;
                wait_until(&format!("3 in {q} from {}, owned there: {}", n.nodes.node_id(), n.owns(q)), Duration::from_secs(3), async || {
                    let (_x, ch) = channel(&n.url).await;
                    ch.queue_declare(q.as_str().into(), QueueDeclareOptions { passive: true, ..Default::default() }, FieldTable::default()).await.unwrap().message_count() == 3
                })
                .await;
            }
        }
    });
}

/// The leases' store was made anew, so nobody knows how often a queue had changed hands. It opens at once all the same, with what was in
/// it, and an owner of before that still runs can confirm nothing any more.
#[test]
fn a_queue_opens_after_the_lease_store_was_made_anew() {
    let env = Env::memory();
    let client = Runtime::new().unwrap();
    let mut old = Node::start(&env, "old0");
    client.block_on(async {
        let (_c, ch) = channel(&old.url).await;
        declare(&ch, "jobs").await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, "jobs", 0..10).await.len(), 10);
    });
    let next = Node::start(&env, "old1");
    old.kill();
    old = next;
    client.block_on(wait_until("the next one has it", Duration::from_secs(20), async || old.owns("jobs")));
    let anew = Env { meta: env.meta.clone(), objects: env.objects.clone(), ..Env::memory() };
    let new = Node::start(&anew, "new");
    client.block_on(async {
        wait_until("it's open on the new one", Duration::from_secs(5), async || new.owns("jobs")).await;
        let (_c, ch) = channel(&new.url).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, "jobs", 10..15).await.len(), 5);
        let (_o, late) = channel(&old.url).await;
        late.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&late, "jobs", 100..101).await, Vec::<u32>::new(), "the old owner has nothing to say any more");
        let seen = consume_ids(&new.url, "jobs", 15, Duration::from_secs(20)).await;
        assert_eq!(seen, (0..15).collect(), "all that was confirmed");
    });
}

/// The same after some node's clock was six seconds ahead: the queue's log knows a higher number than the time. It stays closed, and nobody
/// is told that a message is stored, until the time has caught up and the lease has gone to somebody else once more. Then all is there.
#[test]
fn a_queue_whose_last_owner_was_ahead_of_the_time_opens_once_that_has_come() {
    let env = Env::memory();
    let Leases::Memory(store) = &env.leases else { panic!() };
    let client = Runtime::new().unwrap();
    let mut first = Node::start(&env, "old0");
    client.block_on(async {
        let (_c, ch) = channel(&first.url).await;
        declare(&ch, "jobs").await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        assert_eq!(publish_confirmed(&ch, "jobs", 0..10).await.len(), 10);
    });
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let ahead = now() + 6_000;
    store.fault_epoch(&mq_cluster::queue_key("/", "jobs", 0), ahead);
    let mut old = Node::start(&env, "old1");
    first.kill();
    client.block_on(async {
        wait_until("the next one has it", Duration::from_secs(5), async || old.owns("jobs")).await;
        assert_eq!(old.nodes.epoch(&mq_cluster::queue_key("/", "jobs", 0)), Some(ahead + 1));
    });
    old.kill();
    let anew = Env { meta: env.meta.clone(), objects: env.objects.clone(), ..Env::memory() };
    let mut early = Node::start(&anew, "early");
    client.block_on(async {
        tokio::time::sleep(Duration::from_millis(ahead.saturating_sub(now()).max(0) as u64 + 1_500)).await;
        assert!(!early.owns("jobs"), "its number is the one it had when it came");
    });
    let late = Node::start(&anew, "late");
    early.kill();
    client.block_on(wait_until("it's open", Duration::from_secs(10), async || late.owns("jobs")));
    let seen = client.block_on(consume_ids(&late.url, "jobs", 10, Duration::from_secs(20)));
    assert_eq!(seen, (0..10).collect(), "all that was confirmed");
}

/// A vhost is deleted and made again, with some of its queues, before another node has heard of either. That node lets go of the first
/// one and all that it ran of it, and takes part in the second.
#[test]
fn a_vhost_made_again_between_two_looks_is_another_one() {
    [0, 300_000].into_iter().for_each(made_again);
}

fn made_again(idle: u64) {
    let env = Env::memory();
    let feed = Arc::new(Behind { all: env.meta.clone(), behind: AtomicBool::new(false) });
    let a = Node::start(&env, "a");
    let b = Node::start(&Env { meta: feed.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), logs: None, handoff: None, lease: None, idle }, "b");
    let url = |n: &Node| n.url.replace("/%2f", "/shop");
    let id = |n: &Node| n.broker.vhost_info("shop").and_then(|vh| vh.id);
    let key = |q: &str| mq_cluster::queue_key("shop", q, 0);
    let names: Vec<String> = (0..12).map(|i| format!("q{i}")).collect();
    let make = async |queues: &[String]| {
        a.broker.make_vhost(mq_core::vhost::VHostInfo { name: "shop".into(), ..Default::default() }, None).await.unwrap();
        a.broker.set_permission(&a.broker.of("shop").unwrap(), "guest", mq_core::auth::Permission { configure: ".*".into(), write: ".*".into(), read: ".*".into() }).await.unwrap();
        let (_c, ch) = channel(&url(&a)).await;
        for q in queues {
            declare(&ch, q).await;
        }
    };
    let settled = async |queues: &[String]| {
        wait_until("both know it, and each queue is on its node", Duration::from_secs(10), async || {
            // (Somebody comes, if that's what it waits for.)
            b.broker.open_vhost("shop").await;
            let on = |n: &Node, q: &str| n.cluster.owned_keys().contains(&key(q));
            id(&a) == id(&b) && b.broker.permission("shop", "guest").is_some() && queues.iter().all(|q| {
                let at = a.nodes.preferred(&key(q)).unwrap().id;
                b.broker.vhost("shop").is_some_and(|vh| vh.queue(q).is_some()) && on(&a, q) == (at == "a") && on(&b, q) == (at == "b")
            })
        })
        .await
    };
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        make(&names).await;
        settled(&names).await;
        let first = id(&a);
        let (_a, ch) = channel(&url(&a)).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        for q in &names {
            assert_eq!(publish_confirmed(&ch, q, 0..3).await.len(), 3);
        }
        let (stays, _ch) = channel(&url(&b)).await;
        feed.behind.store(true, Ordering::SeqCst);
        a.broker.delete_vhost("shop").await.unwrap();
        let (again, gone) = names.split_at(8);
        make(again).await;
        assert!(id(&b) == first && id(&a) != first, "b hasn't heard of it");
        feed.behind.store(false, Ordering::SeqCst);
        settled(again).await;
        wait_until("whoever was connected to the first one isn't any more", Duration::from_secs(5), async || !stays.status().connected()).await;
        let (_a, ch) = channel(&url(&a)).await;
        ch.confirm_select(ConfirmSelectOptions::default()).await.unwrap();
        for q in again {
            assert_eq!(publish_confirmed(&ch, q, 100..103).await.len(), 3, "{q}");
            assert_eq!(consume_ids(&url(&b), q, 3, Duration::from_secs(5)).await, (100..103).collect(), "{q} has the second one's messages, and only those");
        }
        let vh = b.broker.vhost("shop").unwrap();
        let looked_for = |q: &str| b.cluster.placement().locate("shop", q).is_some();
        assert!(again.iter().all(|q| looked_for(q)));
        assert!(gone.iter().all(|q| vh.queue(q).is_none() && !looked_for(q)), "b asks nobody for those that are gone");
    });
}

// ── delayed exchanges ──

/// The metadata as a node sees it that hears of no change while it's `behind`.
struct Behind {
    all: Arc<dyn MetaStore>,
    behind: AtomicBool,
}

#[async_trait::async_trait]
impl MetaStore for Behind {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&serde_json::Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<serde_json::Value>> {
        self.all.get(kind, key).await
    }
    async fn put(&self, kind: &str, key: &str, value: &serde_json::Value) -> anyhow::Result<i64> {
        self.all.put(kind, key, value).await
    }
    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.all.delete(kind, key).await
    }
    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
        self.all.list(kind).await
    }
    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &serde_json::Value) -> anyhow::Result<Option<i64>> {
        self.all.cas(kind, key, expected, value).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(serde_json::Value, i64)>> {
        self.all.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<mq_core::meta::Change>, i64)> {
        if self.behind.load(Ordering::SeqCst) && version != i64::MAX {
            return Ok((Vec::new(), version));
        }
        self.all.changes_since(version).await
    }
    async fn history(&self, kind: &str, key: &str) -> anyhow::Result<Vec<Option<serde_json::Value>>> {
        self.all.history(kind, key).await
    }
    fn describe(&self) -> String {
        "behind".into()
    }
}

/// A node's own logs, which open and write nothing while they're stuck.
struct Stalls(Arc<dyn LogStore>, tokio::sync::watch::Sender<bool>);
struct StalledLog(Arc<dyn Log>, tokio::sync::watch::Receiver<bool>);

#[async_trait::async_trait]
impl LogStore for Stalls {
    async fn open(&self, key: &str, epoch: u64) -> anyhow::Result<Arc<dyn Log>> {
        let _ = self.1.subscribe().wait_for(|stuck| !stuck).await;
        Ok(Arc::new(StalledLog(self.0.open(key, epoch).await?, self.1.subscribe())))
    }
    async fn released(&self, key: &str) {
        self.0.released(key).await
    }
    fn describe(&self) -> String {
        "stalls".into()
    }
}

impl StalledLog {
    async fn moves(&self) {
        let _ = self.1.clone().wait_for(|stuck| !stuck).await;
    }
}

#[async_trait::async_trait]
impl Log for StalledLog {
    async fn append(&self, entries: Vec<bytes::Bytes>) -> anyhow::Result<u64> {
        self.moves().await;
        self.0.append(entries).await
    }
    async fn read(&self, from: u64, max: usize, max_bytes: usize) -> anyhow::Result<Vec<(u64, bytes::Bytes)>> {
        self.0.read(from, max, max_bytes).await
    }
    fn bounds(&self) -> (u64, u64) {
        self.0.bounds()
    }
    async fn truncate_prefix(&self, before: u64) -> anyhow::Result<u64> {
        self.moves().await;
        self.0.truncate_prefix(before).await
    }
    fn bytes(&self) -> u64 {
        self.0.bytes()
    }
    async fn destroy(&self) -> anyhow::Result<()> {
        self.moves().await;
        self.0.destroy().await
    }
}

type VHostRef = Arc<mq_core::VHost>;

fn slash(n: &Node) -> VHostRef {
    n.broker.vhost("/").unwrap()
}

/// The name of an exchange that belongs on the first of these nodes, and on the second without it.
fn placed_on(first: &str, then: &str, all: &[&str]) -> String {
    let on = |key: &str, of: &[&str]| roll_cluster::placement::rendezvous(key, of.iter().copied()).map(String::from);
    let others: Vec<&str> = all.iter().copied().filter(|n| *n != first).collect();
    (0..).map(|i| format!("later{i}")).find(|x| {
        let key = mq_cluster::exchange_key("/", x);
        on(&key, all).as_deref() == Some(first) && on(&key, &others).as_deref() == Some(then)
    }).unwrap()
}

async fn declare_later(vh: &VHostRef, name: &str) {
    let fanout = mq_core::FieldValue::LongStr("fanout".into());
    vh.declare_exchange(name, "x-delayed-message", true, false, false, [("x-delayed-type", fanout)].into_iter().collect(), false).await.unwrap();
}

async fn bind_new_queue(vh: &VHostRef, exchange: &str, queue: &str) {
    let d = mq_core::vhost::DeclareQueue { name: queue.into(), durable: true, exclusive_owner: None, auto_delete: false, args: Default::default(), passive: false };
    vh.declare_queue(d).await.unwrap();
    vh.bind(exchange, mq_core::exchange::Dest::queue(queue), "", Default::default(), None).await.unwrap();
}

fn delayed(exchange: &str, body: &str, ms: i64) -> mq_core::Message {
    let headers = [("x-delay", mq_core::FieldValue::I64(ms))].into_iter().collect();
    mq_core::Message::new(exchange, "", mq_core::Properties { delivery_mode: Some(2), headers: Some(headers), ..Default::default() }, body.as_bytes().to_vec().into())
}

/// Publish it, and hear whether it's stored.
async fn later(vh: &VHostRef, exchange: &str, body: &str, ms: i64) -> bool {
    let (told, hears) = tokio::sync::oneshot::channel();
    let confirm = mq_core::queue::ConfirmTicket::new(move |ok| {
        let _ = told.send(ok);
    });
    vh.publish(exchange, delayed(exchange, body, ms), Some(confirm)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), hears).await.expect("an answer").unwrap_or(false)
}

async fn held_on(node: &Node, exchange: &str) {
    wait_until(&format!("{exchange} is held there"), Duration::from_secs(15), async || node.cluster.owned_keys().contains(&mq_cluster::exchange_key("/", exchange))).await;
}

async fn all_see_each_other(nodes: &[&Node]) {
    wait_until("all see each other", Duration::from_secs(5), async || nodes.iter().all(|n| n.nodes.nodes().len() == nodes.len())).await;
}

/// Everything in the queue once nothing more comes for a while.
async fn come_to_rest(vh: &VHostRef, queue: &str, quiet: Duration) -> Vec<String> {
    let q = vh.queue(queue).unwrap();
    let (mut all, mut since) = (Vec::new(), Instant::now());
    while since.elapsed() < quiet {
        let mut now: Vec<String> = q.peek(0, 10_000).await.unwrap().iter().map(|p| String::from_utf8(p.msg.body.to_vec()).unwrap()).collect();
        now.sort();
        if now != all {
            (all, since) = (now, Instant::now());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    all
}

/// Whichever node a delayed message comes through, one node holds it, and it's there once.
#[test]
fn a_delayed_message_is_there_once() {
    let env = Env::memory();
    let (a, b, c) = (Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b, &c]).await;
        let x = placed_on("b", "c", &["a", "b", "c"]);
        let all = [slash(&a), slash(&b), slash(&c)];
        declare_later(&all[0], &x).await;
        bind_new_queue(&all[0], &x, "jobs").await;
        for n in [&b, &c] {
            wait_until("the others know the exchange", Duration::from_secs(5), async || slash(n).exchange(&x).is_some()).await;
        }
        let mut want = Vec::new();
        for i in 0..30 {
            want.push(format!("{i:02}"));
            assert!(later(&all[i % 3], &x, &want[i], 300).await);
        }
        assert_eq!(come_to_rest(&all[0], "jobs", Duration::from_secs(2)).await, want);
        let key = mq_cluster::exchange_key("/", &x);
        assert_eq!([&a, &b, &c].map(|n| n.cluster.owned_keys().contains(&key)), [false, true, false]);
    });
}

/// A client binds a new queue and publishes at once. The node that holds the message hears of the queue only
/// after it's due.
#[test]
fn a_delayed_message_finds_what_its_sender_had_bound() {
    let env = Env::memory();
    let feed = Arc::new(Behind { all: env.meta.clone(), behind: AtomicBool::new(false) });
    let a = Node::start(&env, "a");
    let b = Node::start(&Env { meta: feed.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), logs: None, handoff: None, lease: None, idle: 0 }, "b");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        let x = placed_on("b", "a", &["a", "b"]);
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, "first").await;
        held_on(&b, &x).await;
        wait_until("b knows the first queue", Duration::from_secs(5), async || slash(&b).queue("first").is_some()).await;
        assert!(later(&vh, &x, "before", 10).await);
        assert_eq!(come_to_rest(&vh, "first", Duration::from_millis(500)).await, ["before"]);
        feed.behind.store(true, Ordering::SeqCst);
        bind_new_queue(&vh, &x, "second").await;
        assert!(later(&vh, &x, "job", 10).await);
        tokio::time::sleep(Duration::from_millis(700)).await;
        feed.behind.store(false, Ordering::SeqCst);
        assert_eq!(come_to_rest(&vh, "second", Duration::from_secs(1)).await, ["job"]);
        assert_eq!(come_to_rest(&vh, "first", Duration::from_millis(200)).await, ["before", "job"]);
    });
}

/// An exchange is deleted and declared again on one node, and published to, before the node that holds its
/// messages has heard of any of it.
#[test]
fn a_delayed_exchange_declared_again_keeps_its_own_messages_only() {
    let env = Env::memory();
    let feed = Arc::new(Behind { all: env.meta.clone(), behind: AtomicBool::new(false) });
    let a = Node::start(&env, "a");
    let b = Node::start(&Env { meta: feed.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), logs: None, handoff: None, lease: None, idle: 0 }, "b");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        let x = placed_on("b", "a", &["a", "b"]);
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, "jobs").await;
        held_on(&b, &x).await;
        assert!(later(&vh, &x, "old", 1500).await);
        feed.behind.store(true, Ordering::SeqCst);
        vh.delete_exchange(&x, false).await.unwrap();
        declare_later(&vh, &x).await;
        vh.bind(&x, mq_core::exchange::Dest::queue("jobs"), "", Default::default(), None).await.unwrap();
        assert!(later(&vh, &x, "new", 1500).await);
        feed.behind.store(false, Ordering::SeqCst);
        // (The other node hears of it all now, and whoever sends just then may hear no.)
        while !later(&vh, &x, "newer", 1500).await {}
        assert_eq!(come_to_rest(&vh, "jobs", Duration::from_secs(4)).await, ["new", "newer"]);
    });
}

/// The node that holds a deleted exchange's messages stands still while it drops them, until another one has the
/// next exchange of that name.
#[test]
fn a_deleted_delayed_exchange_takes_nothing_from_the_next() {
    let env = Env::memory();
    let slow = Arc::new(Stalls(env.logs(), tokio::sync::watch::channel(false).0));
    let mut a = Node::start(&env, "a");
    let b = Node::start(&Env { logs: Some(slow.clone()), meta: env.meta.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), handoff: None, lease: None, idle: 0 }, "b");
    let client = Runtime::new().unwrap();
    let x = client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        let x = placed_on("b", "a", &["a", "b"]);
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        held_on(&b, &x).await;
        assert!(later(&vh, &x, "old", 60_000).await);
        slow.1.send_replace(true);
        vh.delete_exchange(&x, false).await.unwrap();
        wait_until("b drops them", Duration::from_secs(5), async || slash(&b).exchange(&x).is_none()).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        // It's out of the others' reach, but still there.
        b.nodes.fault_kill();
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, "jobs").await;
        held_on(&a, &x).await;
        assert!(later(&vh, &x, "new", 8000).await);
        slow.1.send_replace(false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(later(&vh, &x, "newer", 8000).await, "it's still a's");
        x
    });
    drop(b);
    // The next node has nothing but what's in the log.
    let c = Node::start(&env, "c");
    a.kill();
    client.block_on(async {
        held_on(&c, &x).await;
        let q = slash(&c);
        wait_until("both arrive", Duration::from_secs(15), async || q.queue("jobs").unwrap().shared.messages() >= 2).await;
        assert_eq!(come_to_rest(&q, "jobs", Duration::from_secs(1)).await, ["new", "newer"]);
    });
}

/// A process of an older version takes the log, and leaves a message there without saying which exchange it's for.
/// Then the exchange is deleted, and its owner can't empty the log. The next one of that name keeps this message, and
/// nothing else, whoever opens the log after that. (The older version is a stand-in: it writes what that does.)
#[test]
fn what_an_older_version_stored_for_a_delayed_exchange_is_kept() {
    let env = Env::memory();
    // It tidies its logs up at once, not after minutes.
    let group = mq_storage::GroupConfig { flush_after: Duration::from_millis(50), ..Default::default() };
    let logs = mq_storage::S3ExpressStore::new(mq_storage::ExpressConfig { group: Some(group), ..mq_storage::ExpressConfig::new(env.objects.clone(), "logs") });
    let mut a = Node::start(&Env { logs: Some(logs), meta: env.meta.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), handoff: None, lease: None, idle: 0 }, "a");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let vh = slash(&a);
        let tidied = || tokio::time::sleep(Duration::from_millis(500));
        let stored = async |body: &str| {
            // (One that finds the log taken is refused, and has it taken back.)
            for _ in 0..5 {
                if later(&vh, "later", body, 12_000).await {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            panic!("{body} isn't taken");
        };
        declare_later(&vh, "later").await;
        tidied().await;
        // One that comes through no other node has no number, and is known as this version's all the same.
        stored("left").await;
        stored("left too").await;
        tidied().await;
        let other = env.logs();
        let log = other.open("d///later", 0).await.unwrap();
        let mut add = vec![1u8];
        add.extend(2u64.to_be_bytes());
        add.extend((mq_core::now_ms() + 12_000).to_be_bytes());
        let mut msg = bytes::BytesMut::new();
        delayed("later", "theirs", 12_000).encode(&mut msg);
        add.extend(msg);
        log.append(vec![add.into()]).await.unwrap();
        stored("left behind theirs").await;
        tidied().await;
        drop(log);
        let log = env.logs().open("d///later", 0).await.unwrap();
        vh.delete_exchange("later", false).await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        log.append(vec![vec![9u8].into()]).await.expect("the owner hasn't taken the log back");
        declare_later(&vh, "later").await;
        bind_new_queue(&vh, "later", "jobs").await;
        stored("new").await;
        tidied().await;
        assert_eq!(vh.queue("jobs").unwrap().shared.messages(), 0, "nothing is due yet");
    });
    a.kill();
    let b = Node::start(&env, "b");
    client.block_on(async {
        held_on(&b, "later").await;
        let vh = slash(&b);
        wait_until("both arrive", Duration::from_secs(20), async || vh.queue("jobs").unwrap().shared.messages() >= 2).await;
        assert_eq!(come_to_rest(&vh, "jobs", Duration::from_secs(4)).await, ["new", "theirs"]);
    });
}

/// A node stands still while it opens the log, until another one has the next exchange of that name.
#[test]
fn a_node_that_opens_too_late_takes_nothing_from_the_next_exchange() {
    let env = Env::memory();
    let slow = Arc::new(Stalls(env.logs(), tokio::sync::watch::channel(true).0));
    let feed = Arc::new(Behind { all: env.meta.clone(), behind: AtomicBool::new(false) });
    let mut a = Node::start(&env, "a");
    let b = Node::start(&Env { logs: Some(slow.clone()), meta: feed.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), handoff: None, lease: None, idle: 0 }, "b");
    let client = Runtime::new().unwrap();
    let x = client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        let x = placed_on("b", "a", &["a", "b"]);
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        let key = mq_cluster::exchange_key("/", &x);
        wait_until("b is about to open it", Duration::from_secs(10), async || slash(&b).exchange(&x).is_some() && b.nodes.owns(&key)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        feed.behind.store(true, Ordering::SeqCst);
        b.nodes.fault_kill();
        vh.delete_exchange(&x, false).await.unwrap();
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, "jobs").await;
        held_on(&a, &x).await;
        assert!(later(&vh, &x, "new", 8000).await);
        slow.1.send_replace(false);
        tokio::time::sleep(Duration::from_secs(1)).await;
        // That one has taken the log from a, whose next write fails: its sender hears no, and a takes the log back.
        let mut refused = 0;
        while !later(&vh, &x, "newer", 8000).await {
            refused += 1;
            assert!(refused < 5, "it's a's again");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        x
    });
    drop(b);
    // The next node has nothing but what's in the log.
    let c = Node::start(&env, "c");
    a.kill();
    client.block_on(async {
        held_on(&c, &x).await;
        let q = slash(&c);
        wait_until("both arrive", Duration::from_secs(15), async || q.queue("jobs").unwrap().shared.messages() >= 2).await;
        assert_eq!(come_to_rest(&q, "jobs", Duration::from_secs(1)).await, ["new", "newer"]);
    });
}

/// An exchange that an older version declared, whose row and log have no name, is deleted while it's handed on. The
/// next one of its name sends nothing on that it held.
#[test]
fn a_delayed_exchange_deleted_while_handed_on_leaves_nothing() {
    let env = Env { handoff: Some(Duration::from_secs(5)), ..Env::memory() };
    let slow = Arc::new(Stalls(env.logs(), tokio::sync::watch::channel(false).0));
    let a = Node::start(&Env { logs: Some(slow.clone()), meta: env.meta.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), handoff: env.handoff, lease: env.lease, idle: 0 }, "a");
    let b = Node::start(&env, "b");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b]).await;
        let x = placed_on("b", "a", &["a", "b"]);
        let q = (0..).map(|i| format!("jobs{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "a")).unwrap();
        let vh = slash(&a);
        let row = serde_json::json!({ "name": x, "vhost": "/", "type": "x-delayed-message", "durable": true, "auto_delete": false, "internal": false, "arguments": { "x-delayed-type": "fanout" } });
        env.meta.put(mq_core::meta::kind::EXCHANGE, &mq_core::meta::key(&["/", &x]), &row).await.unwrap();
        wait_until("a knows it", Duration::from_secs(5), async || vh.exchange(&x).is_some()).await;
        held_on(&b, &x).await;
        bind_new_queue(&vh, &x, &q).await;
        assert!(later(&vh, &x, "left", 6000).await);
        // One is on its way for as long as the queue can't store it: that holds the handover up.
        slow.1.send_replace(true);
        assert!(later(&vh, &x, "first", 10).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let nodes = b.nodes.clone();
        let drained = b.spawn(async move { nodes.drain(Duration::from_secs(15)).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        vh.delete_exchange(&x, false).await.unwrap();
        drained.await.unwrap();
        slow.1.send_replace(false);
        declare_later(&vh, &x).await;
        vh.bind(&x, mq_core::exchange::Dest::queue(&q), "", Default::default(), None).await.unwrap();
        assert!(later(&vh, &x, "new", 500).await);
        assert_eq!(come_to_rest(&vh, &q, Duration::from_secs(7)).await, ["first", "new"]);
    });
}

/// Another process opens the log, as a node of an older version does that wakes the vhost, and leaves a message
/// there. The owner takes the log back: what it has sent on already isn't sent again, nor by whoever comes next.
#[test]
fn a_delayed_exchange_takes_its_log_back() {
    let env = Env::memory();
    let mut a = Node::start(&env, "a");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let vh = slash(&a);
        declare_later(&vh, "later").await;
        bind_new_queue(&vh, "later", "jobs").await;
        assert!(later(&vh, "later", "1", 600).await);
        assert!(later(&vh, "later", "2", 2500).await);
        let other = env.logs();
        let log = other.open("d///later", 0).await.unwrap();
        let mut add = vec![1u8];
        add.extend(2u64.to_be_bytes());
        add.extend((mq_core::now_ms() + 1500).to_be_bytes());
        let mut msg = bytes::BytesMut::new();
        delayed("later", "theirs", 1500).encode(&mut msg);
        add.extend(msg);
        log.append(vec![add.into()]).await.unwrap();
        // "1" is sent on now, and that can't be written down before the log is open again.
        wait_until("the first arrives", Duration::from_secs(5), async || slash(&a).queue("jobs").unwrap().shared.messages() >= 1).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(later(&vh, "later", "3", 1000).await);
        assert!(log.append(vec![vec![9u8].into()]).await.is_err(), "it's the owner's again");
        assert_eq!(come_to_rest(&vh, "jobs", Duration::from_secs(3)).await, ["1", "2", "3", "theirs"]);
    });
    drop(client);
    a.kill();
    let client = Runtime::new().unwrap();
    let b = Node::start(&env, "b");
    client.block_on(async {
        held_on(&b, "later").await;
        assert_eq!(come_to_rest(&slash(&b), "jobs", Duration::from_secs(2)).await, ["1", "2", "3", "theirs"]);
    });
}

/// Messages that fall due before, while and after the node that holds them goes. Those that were confirmed, and how
/// often each came.
fn delayed_while_it_moves(dies: bool) -> (Vec<String>, HashMap<String, usize>) {
    let env = Env::memory();
    let (a, mut b, c) = (Node::start(&env, "a"), Node::start(&env, "b"), Node::start(&env, "c"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b, &c]).await;
        let x = placed_on("b", "c", &["a", "b", "c"]);
        let q = (0..).map(|i| format!("jobs{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "a")).unwrap();
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, &q).await;
        held_on(&b, &x).await;
        let mut sent = tokio::task::JoinSet::new();
        for i in 0..400 {
            let (vh, x, body) = (vh.clone(), x.clone(), format!("{i:03}"));
            sent.spawn(async move {
                tokio::time::sleep(Duration::from_millis(5 * i)).await;
                later(&vh, &x, &body, 100 + (i as i64 * 37) % 3000).await.then_some(body)
            });
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
        if dies {
            b.kill();
        } else {
            let nodes = b.nodes.clone();
            b.spawn(async move { nodes.drain(Duration::from_secs(15)).await }).await.unwrap();
        }
        let mut confirmed = Vec::new();
        while let Some(body) = sent.join_next().await {
            confirmed.extend(body.unwrap());
        }
        held_on(&c, &x).await;
        let mut times = HashMap::new();
        for body in come_to_rest(&vh, &q, Duration::from_secs(5)).await {
            *times.entry(body).or_insert(0) += 1;
        }
        (confirmed, times)
    })
}

#[test]
fn a_planned_move_loses_and_doubles_no_delayed_message() {
    let (confirmed, times) = delayed_while_it_moves(false);
    assert_eq!(confirmed.len(), 400);
    let odd: Vec<_> = confirmed.iter().filter(|b| times.get(*b) != Some(&1)).collect();
    assert!(odd.is_empty(), "not there once: {odd:?}");
}

/// (What was sent on and not written down yet comes again.)
#[test]
fn a_node_that_dies_loses_no_delayed_message() {
    let (confirmed, times) = delayed_while_it_moves(true);
    let lost: Vec<_> = confirmed.iter().filter(|b| !times.contains_key(*b)).collect();
    println!("{} confirmed, {} of them came more than once", confirmed.len(), confirmed.iter().filter(|b| times.get(*b).is_some_and(|n| *n > 1)).count());
    assert!(confirmed.len() > 200 && lost.is_empty(), "{} confirmed, lost: {lost:?}", confirmed.len());
}

/// Messages have come and gone when the node that held them dies. The exchange is deleted while nobody has it, and
/// declared again: what was left of the first isn't sent on by the second.
#[test]
fn what_a_dead_node_held_is_not_the_next_exchanges() {
    let env = Env::memory();
    // It tidies its logs up at once, not after minutes.
    let group = mq_storage::GroupConfig { flush_after: Duration::from_millis(50), ..Default::default() };
    let logs = mq_storage::S3ExpressStore::new(mq_storage::ExpressConfig { group: Some(group), ..mq_storage::ExpressConfig::new(env.objects.clone(), "logs") });
    let tidy = Env { logs: Some(logs), meta: env.meta.clone(), leases: Leases::Memory(memory_of(&env)), objects: env.objects.clone(), handoff: None, lease: None, idle: 0 };
    let (a, mut b, c) = (Node::start(&env, "a"), Node::start(&tidy, "b"), Node::start(&env, "c"));
    let client = Runtime::new().unwrap();
    client.block_on(async {
        all_see_each_other(&[&a, &b, &c]).await;
        let x = placed_on("b", "c", &["a", "b", "c"]);
        let q = (0..).map(|i| format!("jobs{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "a")).unwrap();
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, &q).await;
        held_on(&b, &x).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(later(&vh, &x, "left", 6000).await);
        for i in 0..5 {
            assert!(later(&vh, &x, &format!("{i}"), 50).await);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(come_to_rest(&vh, &q, Duration::from_millis(500)).await.len(), 5);
        b.kill();
        vh.delete_exchange(&x, false).await.unwrap();
        declare_later(&vh, &x).await;
        vh.bind(&x, mq_core::exchange::Dest::queue(&q), "", Default::default(), None).await.unwrap();
        assert!(later(&vh, &x, "new", 1000).await);
        assert_eq!(come_to_rest(&vh, &q, Duration::from_secs(7)).await, ["0", "1", "2", "3", "4", "new"]);
    });
}

/// A row that this version can't do anything with holds the vhost's delayed messages up for a few tries only, and none that was sent
/// before the row was written.
#[test]
fn a_row_that_can_not_be_applied_holds_no_delayed_message_up_for_long() {
    let env = Env::memory();
    let a = Node::start(&env, "a");
    let client = Runtime::new().unwrap();
    client.block_on(async {
        let vh = slash(&a);
        declare_later(&vh, "later").await;
        bind_new_queue(&vh, "later", "jobs").await;
        assert!(later(&vh, "later", "early", 1500).await);
        let row = serde_json::json!({ "name": "odd", "vhost": "/", "type": "x-from-the-future", "durable": true, "arguments": {} });
        env.meta.put(mq_core::meta::kind::EXCHANGE, &mq_core::meta::key(&["/", "odd"]), &row).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(later(&vh, "later", "job", 10).await);
        // (The other one waits for three tries, which take three seconds.)
        wait_until("the early one arrives", Duration::from_secs(2), async || vh.queue("jobs").unwrap().shared.messages() == 1).await;
        wait_until("the other one does", Duration::from_secs(20), async || vh.queue("jobs").unwrap().shared.messages() == 2).await;
        assert_eq!(come_to_rest(&vh, "jobs", Duration::from_millis(200)).await, ["early", "job"]);
    });
}

/// A delayed exchange belongs on a node of an older version, which knows of queues only: it takes the lease and gives
/// it up again. (It's a stand-in for one: it answers as that does, and gives up any lease of roll queues.)
#[test]
fn a_delayed_exchange_that_belongs_on_an_older_node_is_held_by_another() {
    let env = Env::memory();
    let a = Node::start(&env, "a");
    let rt = Runtime::new().unwrap();
    let old = rt.block_on(async {
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", api.local_addr().unwrap());
        let nodes = roll_cluster::Cluster::join(env.backend("old"), env.timings(roll_cluster::ClusterConfig::for_tests("old", at, SECRET))).unwrap();
        let config = ClusterConfig { listeners: Default::default(), follow: Duration::from_millis(30) };
        let cluster = Cluster::join(nodes.clone(), config, env.meta.clone(), env.logs()).await.unwrap();
        tokio::spawn(axum::serve(api, cluster.routes()).into_future());
        let mut events = nodes.subscribe_ownership();
        let n = nodes.clone();
        tokio::spawn(async move {
            while let Some(e) = events.recv().await {
                if let roll_cluster::Ownership::Acquired { key, .. } = e {
                    n.retire(&key);
                }
            }
        });
        (nodes, cluster)
    });
    let client = Runtime::new().unwrap();
    client.block_on(async {
        wait_until("they see each other", Duration::from_secs(5), async || a.nodes.nodes().len() == 2).await;
        let x = placed_on("old", "a", &["a", "old"]);
        let q = (0..).map(|i| format!("jobs{i}")).find(|q| a.nodes.preferred(&mq_cluster::queue_key("/", q, 0)).is_some_and(|p| p.id == "a")).unwrap();
        let vh = slash(&a);
        declare_later(&vh, &x).await;
        bind_new_queue(&vh, &x, &q).await;
        let mut want = Vec::new();
        for i in 0..40 {
            want.push(format!("{i:02}"));
            assert!(later(&vh, &x, &want[i], 200).await, "{i}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(come_to_rest(&vh, &q, Duration::from_secs(5)).await, want);
    });
    drop(old);
}
