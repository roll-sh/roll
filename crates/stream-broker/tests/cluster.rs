//! Streams on the fleet: several brokers in one process, one catalog and one object store, with
//! leases on the memory backend and on DynamoDB Local (`ROLL_CLUSTER_TEST_DYNAMODB` names its
//! endpoint, else `amazon/dynamodb-local` is started in Docker as `roll-cloud-streams-ddb`; the
//! DynamoDB tests skip without either). Connections a node doesn't own are spliced to the owner
//! in process, as the edge does over its internal hop.
//!
//! - Kafka connections and HTTP requests through any node reach the stream's owner.
//! - Deleting a key ends the connections and streams opened with it, through whichever node.
//! - The owner dies: another node takes over within the lease, and every acknowledged record is
//!   there.
//! - A drain hands the stream off: an idempotent producer and a consumer see nothing but a
//!   reconnect, and nothing is lost or written twice.
//! - The owner dies between a transaction's offsets and its end: the next one commits it with them.
//! - The write-ahead log stays short while a stream is written to, a takeover reads only what it
//!   needs of it, and a transaction that's open longer than that is still there.
//! - The next owner knows the producer of every record it has: after a kill, whether or not the
//!   client had its answer, and in an open transaction.
//! - Two nodes believing they own a stream: the one that claimed it last is the only writer.
//! - What began under an earlier tenure of a stream ends with it: a compaction, a topic a request
//!   kept, an append, a transaction's end.
//! - A compacted topic's offsets go on after a takeover, whatever compaction dropped at its end.
//! - A branch of records acknowledged only in the write-ahead log has every one of them.

mod common;

use bytes::Bytes;
use common::client::Conn;
use common::{init_tracing, temp_dir, test_config};
use futures::future::BoxFuture;
use kafka_protocol::messages::produce_request::{PartitionProduceData, TopicProduceData};
use kafka_protocol::messages::{BrokerId, EndTxnRequest, FetchRequest, ProduceRequest, ProduceResponse, ResponseHeader, SaslAuthenticateRequest, SaslHandshakeRequest, TopicName, TransactionalId, fetch_request};
use kafka_protocol::protocol::{Decodable, StrBytes};
use rdkafka::ClientContext;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::message::Message;
use rdkafka::producer::{BaseProducer, BaseRecord, DeliveryResult, Producer, ProducerContext, ThreadedProducer};
use roll_cluster::{Cluster, ClusterConfig, DynamoDb, DynamoDbConfig, Memory, MemoryStore, Node, placement};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};
use stream_broker::fleet::{self, Hop, Io, Splicer};
use stream_broker::store::{Settings, WalRow};
use stream_broker::{Broker, server};
use stream_log::batch::{self, BatchOptions, NewRecord};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

const SECRET: &[u8] = b"test cluster secret, 32 bytes!!";
const T: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
enum Kind {
    Memory,
    DynamoDb,
}

macro_rules! on_every_backend {
    ($($name:ident),* $(,)?) => {
        mod memory { $(#[tokio::test(flavor = "multi_thread", worker_threads = 6)] async fn $name() { super::$name(super::Kind::Memory).await })* }
        mod dynamodb { $(#[tokio::test(flavor = "multi_thread", worker_threads = 6)] async fn $name() { super::$name(super::Kind::DynamoDb).await })* }
    };
}

on_every_backend!(
    connections_and_requests_reach_the_owner,
    a_deleted_key_ends_what_it_opened,
    the_owner_dies_and_no_acknowledged_record_is_lost,
    who_comes_while_the_owner_is_silent_is_served_by_the_next,
    a_drain_hands_off_with_only_a_reconnect,
    a_transactions_offsets_are_there_after_a_takeover,
    a_stream_claimed_elsewhere_has_one_writer,
    the_write_ahead_log_stays_short_under_steady_writes,
    a_takeover_reads_what_it_needs,
    a_transaction_outlasts_the_write_ahead_log,
    a_producer_goes_on_after_a_kill_without_an_answer,
    a_producer_goes_on_after_a_kill_with_its_answer,
    a_new_owner_shows_no_open_transaction,
);

type Registry = Arc<RwLock<HashMap<String, Arc<Broker>>>>;

/// The edge's splice, in process: the owner serves the connection as if it had accepted it. A node that isn't there says
/// nothing, and is given up after a moment.
struct InProcess {
    nodes: Registry,
    /// How often one was tried that isn't there.
    unanswered: Arc<AtomicUsize>,
}

/// Two ends of a connection.
async fn sockets() -> (tokio::net::TcpStream, tokio::net::TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (here, there) = tokio::join!(tokio::net::TcpStream::connect(l.local_addr().unwrap()), l.accept());
    (here.unwrap(), there.unwrap().0)
}

impl Splicer for InProcess {
    fn connect(&self, to: &Node, hop: Hop) -> BoxFuture<'static, std::io::Result<Box<dyn Io>>> {
        let (owner, unanswered) = (self.nodes.read().unwrap().get(&to.id).cloned(), self.unanswered.clone());
        Box::pin(async move {
            let Some(owner) = owner else {
                unanswered.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(100)).await;
                return Err(std::io::ErrorKind::TimedOut.into());
            };
            let (here, there) = sockets().await;
            tokio::spawn(server::serve_spliced(owner, there, hop));
            Ok(Box::new(here) as Box<dyn Io>)
        })
    }
}

enum Leases {
    Memory(MemoryStore),
    Dynamo { endpoint: String, table: String },
}

/// Nodes sharing a catalog, object storage and a lease backend.
struct Fleet {
    leases: Leases,
    scale: u32,
    db: code_sql::Db,
    dir: PathBuf,
    storage: pg_storage::StorageConfig,
    registry: Registry,
    unanswered: Arc<AtomicUsize>,
    /// Upload chunks only after a long while: acknowledged records are in the write-ahead log
    /// alone.
    lazy_uploads: bool,
    /// How long the write-ahead log is kept, and how often it's looked at.
    retain: Duration,
    clean_interval_ms: u64,
    /// How long the write-ahead log gathers. (Chunks are uploaded every 100 ms.)
    linger: Duration,
    /// How long a transaction's end waits for its markers.
    markers_timeout: Duration,
    /// How long a handoff waits for what still uses the stream, if not as long as the timings say.
    handoff_timeout: Option<Duration>,
}

struct TestNode {
    id: String,
    broker: Arc<Broker>,
    cluster: Arc<Cluster>,
    kafka: String,
    http: String,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for TestNode {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl Fleet {
    fn new(kind: Kind, name: &str) -> Option<Fleet> {
        init_tracing();
        let (leases, scale) = match kind {
            Kind::Memory => (Leases::Memory(MemoryStore::new()), 1),
            Kind::DynamoDb => (Leases::Dynamo { endpoint: dynamodb_endpoint()?, table: format!("t-streams-{name}-{:016x}", random()) }, 2),
        };
        let dir = temp_dir(&format!("fleet-{name}"));
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("catalog.db")), "streams").unwrap();
        // One object store for every node (S3 under one prefix with ROLL_E2E_S3_BUCKET).
        let storage = test_config(&dir).storage;
        Some(Fleet { leases, scale, db, dir, storage, registry: Registry::default(), unanswered: Arc::default(), lazy_uploads: false, retain: Duration::from_secs(60), clean_interval_ms: 200, linger: Duration::from_millis(5), markers_timeout: T, handoff_timeout: None })
    }

    fn timings(&self, id: &str, url: &str) -> ClusterConfig {
        let mut c = ClusterConfig::for_tests(id, url, SECRET);
        for d in [&mut c.heartbeat, &mut c.node_ttl, &mut c.lease_ttl, &mut c.renew_every, &mut c.lease_margin, &mut c.sweep_every, &mut c.rebalance_every, &mut c.handoff_timeout] {
            *d *= self.scale;
        }
        // Handoffs flush and upload before letting go.
        c.handoff_timeout = self.handoff_timeout.unwrap_or(c.handoff_timeout * 2);
        c
    }

    async fn join(&self, id: &str) -> TestNode {
        let kafka = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (kafka_addr, http_url) = (kafka.local_addr().unwrap(), format!("http://{}", http.local_addr().unwrap()));
        let cfg = self.timings(id, &http_url);
        let backend: Box<dyn roll_cluster::Backend> = match &self.leases {
            Leases::Memory(m) => Box::new(Memory::new(m.clone())),
            Leases::Dynamo { endpoint, table } => {
                let mut c = DynamoDbConfig::new(table.clone());
                c.endpoint = Some(endpoint.clone());
                c.create_table = true;
                let c2 = c.clone();
                Box::new(tokio::task::spawn_blocking(move || DynamoDb::connect(c2)).await.unwrap().unwrap())
            }
        };
        let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
        let mut config = test_config(&self.dir.join(id));
        config.storage = self.storage.clone();
        config.listen = kafka_addr;
        config.advertised_port = kafka_addr.port();
        config.http_url = http_url.clone();
        config.default_stream = Some("test".into());
        config.clean_interval_ms = self.clean_interval_ms;
        config.txn.markers_timeout = self.markers_timeout;
        if self.lazy_uploads {
            config.upload.min_bytes = 64 << 20;
            config.upload.max_age_ms = 600_000;
        }
        let mut f = fleet::Fleet::new(cluster.clone(), Arc::new(InProcess { nodes: self.registry.clone(), unanswered: self.unanswered.clone() }));
        f.linger = self.linger;
        f.retain = self.retain;
        let broker = Broker::on_fleet(config, self.db.clone(), f).await.unwrap();
        self.registry.write().unwrap().insert(id.to_string(), broker.clone());
        let mut tasks = vec![];
        let b = broker.clone();
        tasks.push(tokio::spawn(async move {
            let _ = server::serve_on(b, kafka).await;
        }));
        tasks.push(tokio::spawn(broker.clone().run()));
        let router = stream_broker::http::router(broker.clone());
        tasks.push(tokio::spawn(async move {
            let _ = axum::serve(http, router).await;
        }));
        TestNode { id: id.to_string(), broker, cluster, kafka: kafka_addr.to_string(), http: http_url, tasks }
    }

    async fn nodes(&self, ids: &[&str]) -> Vec<TestNode> {
        let mut nodes = vec![];
        for id in ids {
            nodes.push(self.join(id).await);
        }
        let deadline = Instant::now() + T;
        while nodes.iter().any(|n| n.cluster.nodes().len() != ids.len()) {
            assert!(Instant::now() < deadline, "membership never converged");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let first = &nodes[0].broker;
        if first.find_stream("test").is_none() {
            first.create_stream("test", Settings::default()).unwrap();
        }
        nodes
    }

    /// Crash a node: its leases lapse, its memory is gone, nothing reaches it any more.
    fn kill(&self, n: &TestNode) {
        self.registry.write().unwrap().remove(&n.id);
        n.cluster.fault_kill();
        for t in &n.tasks {
            t.abort();
        }
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stream_id(n: &TestNode) -> String {
    n.broker.find_stream("test").unwrap().id.clone()
}

/// The node that should own the test stream among `nodes`, and one that shouldn't.
fn owner_and_other(nodes: &[TestNode]) -> (&TestNode, &TestNode) {
    let key = fleet::key(&stream_id(&nodes[0]));
    let want = placement::rendezvous(&key, nodes.iter().map(|n| n.id.as_str())).unwrap();
    let owner = nodes.iter().find(|n| n.id == want).unwrap();
    (owner, nodes.iter().find(|n| n.id != want).unwrap())
}

/// Wait until `f` holds.
async fn eventually(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) -> Duration {
    let started = Instant::now();
    while !f() {
        assert!(started.elapsed() < timeout, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    started.elapsed()
}

/// Whether `f` comes true in time: for a test that has more to say than that it didn't.
async fn within(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    tokio::time::timeout(timeout, async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

fn serving(n: &TestNode, stream: &str) -> bool {
    n.broker.stream(stream).is_some_and(|s| matches!(s.tenure.serving(), fleet::Serving::Yes { .. }))
}

#[derive(Default)]
struct Deliveries {
    ok: AtomicUsize,
    failed: AtomicUsize,
}

impl ClientContext for Deliveries {}

impl ProducerContext for Deliveries {
    type DeliveryOpaque = ();
    fn delivery(&self, r: &DeliveryResult<'_>, _: ()) {
        match r {
            Ok(_) => self.ok.fetch_add(1, Ordering::Relaxed),
            Err((e, _)) => {
                eprintln!("delivery failed: {e}");
                self.failed.fetch_add(1, Ordering::Relaxed)
            }
        };
    }
}

fn client(addr: &str) -> ClientConfig {
    let mut c = ClientConfig::new();
    c.set("bootstrap.servers", addr).set("broker.address.family", "v4").set("reconnect.backoff.ms", "50").set("reconnect.backoff.max.ms", "500");
    if std::env::var("RDKAFKA_DEBUG").is_ok() {
        c.set("debug", "broker,protocol,topic,msg,eos");
    }
    c
}

fn producer(addr: &str) -> ThreadedProducer<Deliveries> {
    client(addr)
        .set("enable.idempotence", "true")
        .set("linger.ms", "2")
        .set("message.timeout.ms", "60000")
        .create_with_context(Deliveries::default())
        .expect("producer")
}

fn consumer(addr: &str) -> BaseConsumer {
    client(addr).set("group.id", "readers").set("auto.offset.reset", "earliest").set("enable.auto.commit", "false").create().expect("consumer")
}

fn send(p: &ThreadedProducer<Deliveries>, topic: &str, i: usize) {
    let v = i.to_string();
    while let Err((e, _)) = p.send(BaseRecord::to(topic).key(&v).payload(&v)) {
        assert!(matches!(e, rdkafka::error::KafkaError::MessageProduction(rdkafka::types::RDKafkaErrorCode::QueueFull)), "send: {e}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Every record of a one-partition topic from the start: `(offset, value)`.
fn read_all(c: &BaseConsumer, topic: &str, n: usize) -> Vec<(i64, usize)> {
    let out = read_there(c, topic, n);
    assert!(out.len() >= n, "timed out with {} of {n} records", out.len());
    assert!(out.len() == n, "an extra record at offset {}", out[n].0);
    out
}

/// What there is of the `n` records of a one-partition topic, and whatever comes after them.
fn read_there(c: &BaseConsumer, topic: &str, n: usize) -> Vec<(i64, usize)> {
    let mut tpl = rdkafka::TopicPartitionList::new();
    tpl.add_partition_offset(topic, 0, rdkafka::Offset::Beginning).unwrap();
    c.assign(&tpl).unwrap();
    let mut out = vec![];
    let mut until = Instant::now() + T;
    let mut all = false;
    while Instant::now() < until {
        if let Some(Ok(m)) = c.poll(Duration::from_millis(100)) {
            out.push((m.offset(), std::str::from_utf8(m.payload().unwrap()).unwrap().parse().unwrap()));
        }
        if out.len() >= n && !all {
            // Nothing more.
            (all, until) = (true, Instant::now() + Duration::from_millis(500));
        }
    }
    out
}

async fn blocking<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    tokio::task::spawn_blocking(f).await.expect("client thread panicked")
}

async fn http_produce(base: &str, topic: &str, value: &str) -> reqwest::Response {
    reqwest::Client::new().post(format!("{base}/v1/streams/test/topics/{topic}/records")).json(&serde_json::json!({ "value": value })).send().await.unwrap()
}

async fn http_read(base: &str, topic: &str) -> Vec<String> {
    let v: serde_json::Value = reqwest::get(format!("{base}/v1/streams/test/topics/{topic}/partitions/0/records?offset=0&limit=1000")).await.unwrap().json().await.unwrap();
    v["records"].as_array().unwrap_or_else(|| panic!("no records in {v}")).iter().map(|r| r["value"].as_str().unwrap().to_string()).collect()
}

/// Whichever node a client reaches, its connection and its HTTP requests run on the stream's
/// owner, and only the owner opens the stream's partitions.
async fn connections_and_requests_reach_the_owner(kind: Kind) {
    let Some(f) = Fleet::new(kind, "route") else { return };
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let (addr, http) = (via.kafka.clone(), via.http.clone());
    let delivered = blocking(move || {
        let p = producer(&addr);
        for i in 0..50 {
            send(&p, "orders", i);
        }
        p.flush(T).unwrap();
        let c = consumer(&addr);
        let got = read_all(&c, "orders", 50);
        assert_eq!(got, (0..50).map(|i| (i as i64, i)).collect::<Vec<_>>());
        p.context().ok.load(Ordering::Relaxed)
    })
    .await;
    assert_eq!(delivered, 50);
    assert!(serving(owner, &stream_id(owner)), "the preferred node took the stream");
    // HTTP through the other non-owner reaches the same log.
    let third = nodes.iter().find(|n| n.id != owner.id && n.id != via.id).unwrap();
    assert!(http_produce(&third.http, "orders", "50").await.status().is_success());
    assert_eq!(http_read(&http, "orders").await.len(), 51);
    for n in &nodes {
        let s = n.broker.find_stream("test").unwrap();
        let open = s.topic("orders").and_then(|t| t.partition(0)).and_then(|p| p.loaded()).is_some();
        assert_eq!(open, n.id == owner.id, "node {}: only the owner opens partitions", n.id);
    }
}

/// A Kafka connection to `addr` signed in with a key, waiting a minute for the next record.
async fn waiting(addr: &str, user: &str, secret: &str) -> Conn {
    let s = |v: &str| StrBytes::from_string(v.to_string());
    let mut c = Conn::connect(addr).await;
    assert_eq!(c.call(1, &SaslHandshakeRequest::default().with_mechanism(s("PLAIN"))).await.error_code, 0);
    let token = Bytes::from(format!("\0{user}\0{secret}"));
    assert_eq!(c.call(2, &SaslAuthenticateRequest::default().with_auth_bytes(token)).await.error_code, 0);
    let at = fetch_request::FetchPartition::default().with_fetch_offset(1).with_partition_max_bytes(1 << 20).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
    let topic = fetch_request::FetchTopic::default().with_topic(TopicName(s("orders"))).with_partitions(vec![at]);
    let next = FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(60_000).with_min_bytes(1).with_max_bytes(1 << 20).with_session_epoch(-1).with_topics(vec![topic]);
    c.send(12, &next).await;
    c
}

/// Deleting a key ends what it opened, though all of it is only waiting: Kafka connections
/// through the owner and through another node, and a `tail`. Another key's connection goes on.
async fn a_deleted_key_ends_what_it_opened(kind: Kind) {
    let Some(f) = Fleet::new(kind, "key") else { return };
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, via) = owner_and_other(&nodes);
    assert!(http_produce(&via.http, "orders", "0").await.status().is_success());
    let stream = owner.broker.find_stream("test").unwrap();
    let (leaked, secret) = owner.broker.create_key(&stream, "leaked").unwrap();
    let (kept, kept_secret) = owner.broker.create_key(&stream, "kept").unwrap();

    let mut here = waiting(&owner.kafka, &leaked.username, &secret).await;
    let mut there = waiting(&via.kafka, &leaked.username, &secret).await;
    let mut other = waiting(&via.kafka, &kept.username, &kept_secret).await;
    let web = reqwest::Client::new();
    let tail = web.get(format!("{}/v1/streams/test/topics/orders/tail", via.http)).basic_auth(&leaked.username, Some(&secret)).send().await.unwrap();
    assert!(tail.status().is_success());
    eventually("everything open on the owner", T, || owner.broker.open.len() == 4).await;

    let gone = web.delete(format!("{}/v1/streams/test/keys/{}", via.http, leaked.username)).send().await.unwrap();
    assert!(gone.status().is_success());
    let soon = Duration::from_secs(5);
    assert!(tokio::time::timeout(soon, here.recv_frame()).await.expect("ends on the owner").is_none());
    assert!(tokio::time::timeout(soon, there.recv_frame()).await.expect("ends through another node").is_none());
    let said = tokio::time::timeout(soon, tail.text()).await.expect("the tail ends").unwrap();
    assert!(said.contains("this API key was deleted"), "{said}");

    assert!(http_produce(&via.http, "orders", "1").await.status().is_success());
    assert!(tokio::time::timeout(soon, other.recv_frame()).await.expect("the other key still reads").is_some());
    assert_eq!(owner.broker.open.len(), 1);
}

/// The owner dies with acknowledged records it hadn't uploaded as chunks yet: another node takes
/// the stream over within the lease and serves every one of them, at the same offsets.
async fn the_owner_dies_and_no_acknowledged_record_is_lost(kind: Kind) {
    let Some(mut f) = Fleet::new(kind, "crash") else { return };
    f.lazy_uploads = true;
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let addr = via.kafka.clone();
    let delivered = blocking(move || {
        let p = producer(&addr);
        for i in 0..200 {
            send(&p, "events", i);
            // Several write-ahead log objects.
            if i % 50 == 49 {
                p.flush(T).unwrap();
            }
        }
        p.flush(T).unwrap();
        p.context().ok.load(Ordering::Relaxed)
    })
    .await;
    assert_eq!(delivered, 200);
    let s = owner.broker.stream(&id).unwrap();
    assert!(s.topic("events").unwrap().partition(0).unwrap().loaded().unwrap().stats().pending_upload_bytes > 0, "records are only in the write-ahead log");
    owner.broker.halt().await;
    f.kill(owner);
    let lease = owner.cluster.config().lease_ttl;
    let took = eventually("a takeover", lease * 4 + Duration::from_secs(2), || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    eprintln!("taken over {took:?} after the owner died (lease {lease:?})");
    assert!(took < lease * 3, "taken over in {took:?} (lease {lease:?})");
    let addr = via.kafka.clone();
    blocking(move || {
        let got = read_all(&consumer(&addr), "events", 200);
        assert_eq!(got, (0..200).map(|i| (i as i64, i)).collect::<Vec<_>>());
        let p = producer(&addr);
        send(&p, "events", 200);
        p.flush(T).unwrap();
        assert_eq!(p.context().ok.load(Ordering::Relaxed), 1);
    })
    .await;
}

/// The owner doesn't answer, as a machine that just died: its lease names it for a while yet. A client that comes then waits on the
/// connection it has, until the owner answers again or there is another; one that leaves isn't passed on any more.
async fn who_comes_while_the_owner_is_silent_is_served_by_the_next(kind: Kind) {
    let Some(f) = Fleet::new(kind, "silent") else { return };
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, _) = owner_and_other(&nodes);
    let id = stream_id(owner);
    assert!(http_produce(&owner.http, "orders", "0").await.status().is_success());
    assert!(http_produce(&owner.http, "orders", "1").await.status().is_success());
    let (key, secret) = owner.broker.create_key(&owner.broker.find_stream("test").unwrap(), "app").unwrap();
    // One that won't own the stream next: it passes the connection on, before and after.
    let next = placement::rendezvous(&fleet::key(&id), nodes.iter().map(|n| n.id.as_str()).filter(|n| *n != owner.id)).unwrap();
    let via = nodes.iter().find(|n| n.id != owner.id && n.id != next).unwrap();

    // The owner has its lease, and doesn't answer. A client that leaves meanwhile isn't passed on any more.
    let there = f.registry.write().unwrap().remove(&owner.id).unwrap();
    let tried = || f.unanswered.load(Ordering::SeqCst);
    let before = tried();
    let leaves = waiting(&via.kafka, &key.username, &secret).await;
    eventually("the owner is tried again", T, || tried() >= before + 3).await;
    drop(leaves);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let after = tried();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(tried() <= after + 1, "a client that is gone is still passed on");

    // It answers again: whoever waited goes on there.
    let mut stays = waiting(&via.kafka, &key.username, &secret).await;
    eventually("the owner is tried", T, || tried() > after + 1).await;
    f.registry.write().unwrap().insert(owner.id.clone(), there);
    assert!(tokio::time::timeout(T, stays.recv_frame()).await.expect("an answer").is_some());

    // It dies: who comes at once waits for the next owner, on the same connection.
    owner.broker.halt().await;
    f.kill(owner);
    let before = tried();
    let mut comes = waiting(&via.kafka, &key.username, &secret).await;
    assert!(tokio::time::timeout(T, comes.recv_frame()).await.expect("an answer").is_some(), "it was closed");
    assert!(tried() > before, "nothing was asked of the one that died");
    assert!(nodes.iter().any(|n| n.id == next && serving(n, &id)));
}

/// Draining the owner hands the stream to another node while an idempotent producer keeps going, for as
/// long as the drain takes and on to the next owner: the handoff isn't cut short, the producer reconnects,
/// nothing fails, nothing is lost or written twice. Whatever went wrong, what's there is read back before the test says so.
async fn a_drain_hands_off_with_only_a_reconnect(kind: Kind) {
    let Some(f) = Fleet::new(kind, "drain") else { return };
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let addr = via.kafka.clone();
    let p = Arc::new(blocking(move || producer(&addr)).await);
    let p2 = p.clone();
    // It sends until this is dropped, also by a test that fails.
    let going = Arc::new(());
    let goes = Arc::downgrade(&going);
    let producing = tokio::task::spawn_blocking(move || {
        let mut sent = 0;
        while goes.strong_count() > 0 {
            send(&p2, "steady", sent);
            sent += 1;
            std::thread::sleep(Duration::from_millis(3));
        }
        (sent, p2.flush(T).map_err(|e| e.to_string()))
    });
    let ok = || p.context().ok.load(Ordering::Relaxed);
    // Drain in the middle of the traffic.
    eventually("records flowing", T, || ok() >= 150).await;
    let (before, began) = (owner.cluster.stats(), Instant::now());
    owner.cluster.drain(Duration::from_secs(20)).await;
    let (took, after) = (began.elapsed(), owner.cluster.stats());
    let (handed, cut_short) = (after.handoffs - before.handoffs, after.handoff_failures - before.handoff_failures);
    let moved = within(T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let by_then = ok();
    let went_on = within(T, || ok() >= by_then + 150).await;
    drop(going);
    let (sent, flushed) = producing.await.unwrap();
    let (ok, failed) = (ok(), p.context().failed.load(Ordering::Relaxed));
    let addr = via.kafka.clone();
    let got = blocking(move || read_there(&consumer(&addr), "steady", sent)).await;
    let mut times = vec![0; sent];
    got.iter().for_each(|(_, i)| times[*i] += 1);
    let which = |f: fn(&i32) -> bool| times.iter().enumerate().filter(|(_, n)| f(n)).map(|(i, _)| i).collect::<Vec<_>>();
    let (lost, twice) = (which(|n| *n == 0), which(|n| *n > 1));
    let in_order = got.iter().enumerate().all(|(at, (offset, i))| (*offset, *i) == (at as i64, at));
    assert!(
        handed >= 1 && cut_short == 0 && moved && went_on && flushed.is_ok() && (ok, failed) == (sent, 0) && got.len() == sent && in_order,
        "drained in {took:?}: {handed} handed over, {cut_short} cut short; another owner: {moved}, records went on there: {went_on}, flushed: {flushed:?}; {sent} sent, {ok} acknowledged, {failed} failed; {} read back, in order: {in_order}, not there: {lost:?}, more than once: {twice:?}",
        got.len()
    );
}

/// A consume-transform-produce transaction commits its offsets on one node, the node dies, and the
/// transaction ends on the next: its records and its offsets are both there, so its input is
/// processed once.
async fn a_transactions_offsets_are_there_after_a_takeover(kind: Kind) {
    let Some(f) = Fleet::new(kind, "txoff") else { return };
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let addr = via.kafka.clone();
    let tx = blocking(move || {
        let p = producer(&addr);
        for i in 0..10 {
            send(&p, "in", i);
        }
        p.flush(T).unwrap();
        let tx: BaseProducer = client(&addr).set("transactional.id", "copy").create().unwrap();
        tx.init_transactions(T).unwrap();
        tx.begin_transaction().unwrap();
        let c = consumer(&addr);
        for (_, v) in read_all(&c, "in", 10) {
            let v = v.to_string();
            tx.send(BaseRecord::to("out").key(&v).payload(&v)).map_err(|(e, _)| e).unwrap();
        }
        tx.flush(T).unwrap();
        let mut read = rdkafka::TopicPartitionList::new();
        read.add_partition_offset("in", 0, rdkafka::Offset::Offset(10)).unwrap();
        tx.send_offsets_to_transaction(&read, &c.group_metadata().unwrap(), T).unwrap();
        tx
    })
    .await;
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let addr = via.kafka.clone();
    blocking(move || {
        tx.commit_transaction(T).unwrap();
        let c = consumer(&addr);
        let mut input = rdkafka::TopicPartitionList::new();
        input.add_partition("in", 0);
        let committed = c.committed_offsets(input, T).unwrap();
        assert_eq!(committed.find_partition("in", 0).unwrap().offset(), rdkafka::Offset::Offset(10), "the input isn't read again");
        assert_eq!(read_all(&c, "out", 10).len(), 10);
    })
    .await;
}

async fn logged(n: &TestNode, stream: &str) -> Vec<WalRow> {
    let (b, id) = (n.broker.clone(), stream.to_string());
    blocking(move || b.store.wal(&id).unwrap()).await
}

/// While a stream is written to all the time there's always something that waits for an upload. Its
/// write-ahead log goes all the same once chunks have it.
async fn the_write_ahead_log_stays_short_under_steady_writes(kind: Kind) {
    let Some(mut f) = Fleet::new(kind, "short") else { return };
    f.retain = Duration::from_secs(1);
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, _) = owner_and_other(&nodes);
    let id = stream_id(owner);
    assert!(http_produce(&owner.http, "events", "0").await.status().is_success());
    let addr = owner.kafka.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = std::thread::spawn({
        let stop = stop.clone();
        move || {
            let p = producer(&addr);
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                send(&p, "events", n);
                n += 1;
                std::thread::sleep(Duration::from_millis(3));
            }
            p.flush(T).unwrap();
            (n, p.context().ok.load(Ordering::Relaxed))
        }
    });
    tokio::time::sleep(Duration::from_secs(6)).await;
    let before = logged(owner, &id).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let rows = logged(owner, &id).await;
    let now = stream_broker::ids::now_ms();
    stop.store(true, Ordering::Relaxed);
    let (sent, ok) = blocking(move || writer.join().unwrap()).await;
    assert_eq!(sent, ok);
    let (first, last) = (rows.first().unwrap(), rows.last().unwrap());
    assert!(first.seq > last.seq / 2, "{} to {} are left", first.seq, last.seq);
    let gone: Vec<i64> = before.iter().filter(|r| now - r.created_at < 1000 && r.seq < first.seq).map(|r| now - r.created_at).collect();
    assert!(gone.is_empty(), "what's younger than a second stays: gone after {gone:?} ms");
}

/// A new owner reads the write-ahead log from where chunks or a producer's last tries need it, however
/// much of it there is, and nothing before that.
async fn a_takeover_reads_what_it_needs(kind: Kind) {
    let Some(mut f) = Fleet::new(kind, "needs") else { return };
    f.retain = Duration::from_millis(600);
    // Nobody deletes any.
    f.clean_interval_ms = 3_600_000;
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    for i in 0..10 {
        assert!(http_produce(&owner.http, "events", &i.to_string()).await.status().is_success());
    }
    let old = logged(owner, &id).await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    for i in 10..15 {
        assert!(http_produce(&owner.http, "events", &i.to_string()).await.status().is_success());
    }
    assert!(logged(owner, &id).await.len() > old.len());
    // So nobody can have read them.
    for r in &old {
        owner.broker.objects.delete(&r.key).await.unwrap();
    }
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    assert_eq!(http_read(&via.http, "events").await, (0..15).map(|i| i.to_string()).collect::<Vec<_>>());
}

/// A transaction is open for longer than the write-ahead log is kept, others write meanwhile, and the
/// owner is killed. Its records are there once it's committed, and not before.
async fn a_transaction_outlasts_the_write_ahead_log(kind: Kind) {
    let Some(mut f) = Fleet::new(kind, "outlasts") else { return };
    f.retain = Duration::from_millis(300);
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let addr = via.kafka.clone();
    let tx = blocking(move || {
        let tx: BaseProducer = client(&addr).set("transactional.id", "long").create().unwrap();
        tx.init_transactions(T).unwrap();
        tx.begin_transaction().unwrap();
        for i in 0..3 {
            tx.send(BaseRecord::to("out").key("k").payload(&i.to_string())).map_err(|(e, _)| e).unwrap();
        }
        tx.flush(T).unwrap();
        tx
    })
    .await;
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        assert!(http_produce(&via.http, "events", "x").await.status().is_success());
    }
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let addr = via.kafka.clone();
    blocking(move || {
        assert_eq!(read_all(&consumer(&addr), "out", 0).len(), 0);
        tx.commit_transaction(T).unwrap();
        assert_eq!(read_all(&consumer(&addr), "out", 3).iter().map(|(_, v)| *v).collect::<Vec<_>>(), [0, 1, 2]);
    })
    .await;
}

/// `n` records of one idempotent producer, from sequence number `seq` on.
fn numbered(seq: i32, n: i32) -> Bytes {
    let recs: Vec<NewRecord> = (seq..seq + n).map(|i| NewRecord { value: Some(Bytes::from(i.to_string())), ..Default::default() }).collect();
    batch::build(&recs, BatchOptions { producer_id: 77_000, producer_epoch: 0, base_sequence: seq, attributes: 0 }, stream_broker::ids::now_ms())
}

/// Produce with `acks=all`: the error code, or `None` if there was no answer within `wait`.
async fn produce(c: &mut Conn, topic: &str, records: Bytes, wait: Duration) -> Option<i16> {
    let p = PartitionProduceData::default().with_records(Some(records));
    let t = TopicProduceData::default().with_name(TopicName(StrBytes::from_string(topic.into()))).with_partition_data(vec![p]);
    let req = ProduceRequest::default().with_acks(-1).with_timeout_ms(20_000).with_topic_data(vec![t]);
    c.send(9, &req).await;
    let mut frame = tokio::time::timeout(wait, c.recv_frame()).await.ok().flatten()?;
    let _ = ResponseHeader::decode(&mut frame, 1).unwrap();
    Some(ProduceResponse::decode(&mut frame, 9).unwrap().responses[0].partition_responses[0].error_code)
}

/// A client whose side ends while it has requests open, on the owner and through another node (a node that leaves ends it so,
/// `roll_edge::leaving`): whatever came whole is done and answered, in order, a fetch that waits too, and then the connection ends. What
/// came in half isn't done.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn what_is_open_when_the_clients_side_ends_is_answered() {
    let f = Fleet::new(Kind::Memory, "half").unwrap();
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, via) = owner_and_other(&nodes);
    create_topic(owner, "quiet", serde_json::json!({})).await;
    for (at, topic) in [(owner, "here"), (via, "there")] {
        create_topic(owner, topic, serde_json::json!({})).await;
        let name = |t: &str| TopicName(StrBytes::from_string(t.into()));
        let put = |v: i32, acks: i16| {
            let one = batch::build(&[NewRecord { value: Some(Bytes::from(v.to_string())), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
            let t = TopicProduceData::default().with_name(name(topic)).with_partition_data(vec![PartitionProduceData::default().with_records(Some(one))]);
            ProduceRequest::default().with_acks(acks).with_timeout_ms(20_000).with_topic_data(vec![t])
        };
        let next = fetch_request::FetchPartition::default().with_partition_max_bytes(1 << 20).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
        let next = fetch_request::FetchTopic::default().with_topic(name("quiet")).with_partitions(vec![next]);
        let next = FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(1500).with_min_bytes(1).with_max_bytes(1 << 20).with_session_epoch(-1).with_topics(vec![next]);
        let mut c = Conn::connect(&at.kafka).await;
        let mut asked = vec![];
        for v in 0..5 {
            asked.push(c.send(9, &put(v, -1)).await);
        }
        c.send(9, &put(5, 0)).await;
        asked.push(c.send(12, &next).await);
        asked.push(c.send(9, &put(6, -1)).await);
        c.send_half_and_end(9, &put(7, -1)).await;
        let mut answered = vec![];
        while let Some(frame) = c.recv_frame().await {
            answered.push(i32::from_be_bytes(frame[..4].try_into().unwrap()));
        }
        assert_eq!(answered, asked, "{topic}");
        assert_eq!(http_read(&at.http, topic).await, ["0", "1", "2", "3", "4", "5", "6"], "{topic}");
    }
}

/// A client whose side ended and that still waits for an answer (a fetch that waits long) doesn't hold up its stream's move for longer than
/// one that is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_client_whose_side_ended_doesnt_hold_up_a_move() {
    let mut f = Fleet::new(Kind::Memory, "ended").unwrap();
    f.handoff_timeout = Some(T);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "quiet", serde_json::json!({})).await;
    let next = fetch_request::FetchPartition::default().with_partition_max_bytes(1 << 20).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
    let next = fetch_request::FetchTopic::default().with_topic(TopicName(StrBytes::from_static_str("quiet"))).with_partitions(vec![next]);
    let next = FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(12_000).with_min_bytes(1).with_max_bytes(1 << 20).with_session_epoch(-1).with_topics(vec![next]);
    let mut c = Conn::connect(&a.kafka).await;
    c.send(12, &next).await;
    c.end().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    next_tenure(&a, &id).await;
    // (It leaves within a second, and stays two for its answers.)
    assert!(began.elapsed() < Duration::from_secs(8), "the move took {:?}", began.elapsed());
}

async fn a_producer_goes_on_after_a_kill_without_an_answer(kind: Kind) {
    killed_beside_an_upload(kind, false).await;
}

async fn a_producer_goes_on_after_a_kill_with_its_answer(kind: Kind) {
    killed_beside_an_upload(kind, true).await;
}

/// The owner is killed while a batch waits for the write-ahead log's next object and chunks are
/// uploaded all the time, before or after its client had an answer. That one carries on where it was,
/// and each record is there once and in order.
async fn killed_beside_an_upload(kind: Kind, answered: bool) {
    let Some(mut f) = Fleet::new(kind, "known") else { return };
    f.linger = Duration::from_secs(1);
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    assert!(http_produce(&via.http, "events", "first").await.status().is_success());
    let mut c = Conn::connect(&via.kafka).await;
    assert_eq!(produce(&mut c, "events", numbered(0, 2), T).await, Some(0));
    // The next owner will know the producer from the write-ahead log.
    let started = Instant::now();
    loop {
        let (b, sid) = (owner.broker.clone(), id.clone());
        let rows = blocking(move || b.store.wal(&sid).unwrap()).await;
        if rows.iter().flat_map(|r| &r.ends).any(|e| e.3 >= 3) {
            break;
        }
        assert!(started.elapsed() < T, "the write-ahead log never had the first batch");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let got = produce(&mut c, "events", numbered(2, 3), if answered { T } else { Duration::from_millis(400) }).await;
    assert!(!answered || got == Some(0), "{got:?}");
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let mut c = Conn::connect(&via.kafka).await;
    if !answered {
        assert_eq!(produce(&mut c, "events", numbered(2, 3), T).await, Some(0), "the same batch again");
    }
    assert_eq!(produce(&mut c, "events", numbered(5, 3), T).await, Some(0), "the next one (45: out of order)");
    let want: Vec<String> = std::iter::once("first".to_string()).chain((0..8).map(|i| i.to_string())).collect();
    assert_eq!(http_read(&via.http, "events").await, want);
}

/// The owner is killed with a transaction open. Until it's committed nobody reads its records from
/// the next one either, whichever way they got there.
async fn a_new_owner_shows_no_open_transaction(kind: Kind) {
    let Some(mut f) = Fleet::new(kind, "opentx") else { return };
    f.linger = Duration::from_secs(2);
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    assert!(http_produce(&via.http, "out", "0").await.status().is_success());
    let addr = via.kafka.clone();
    let tx = blocking(move || {
        let tx: BaseProducer = client(&addr).set("transactional.id", "open").set("linger.ms", "2").create().unwrap();
        tx.init_transactions(T).unwrap();
        tx.begin_transaction().unwrap();
        for i in 1..4 {
            tx.send(BaseRecord::to("out").key("k").payload(&i.to_string())).map_err(|(e, _)| e).unwrap();
        }
        // Sent, and in a chunk if it's going to be.
        let until = Instant::now() + Duration::from_millis(700);
        while Instant::now() < until {
            tx.poll(Duration::from_millis(20));
        }
        tx
    })
    .await;
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let addr = via.kafka.clone();
    blocking(move || {
        assert_eq!(read_all(&consumer(&addr), "out", 1).len(), 1, "the transaction is still open");
        tx.commit_transaction(T).unwrap();
        assert_eq!(read_all(&consumer(&addr), "out", 4).iter().map(|(_, v)| *v).collect::<Vec<_>>(), [0, 1, 2, 3]);
    })
    .await;
}

/// Two nodes both believe they own the stream (a lease moved under a frozen owner): the one that
/// claimed it last is the only one that can acknowledge anything. The other's write fails and
/// is never visible; the stream carries on with an owner that claims it properly. That can be done
/// before the write arrives: then the new owner takes it, and it's there to read.
async fn a_stream_claimed_elsewhere_has_one_writer(kind: Kind) {
    let Some(f) = Fleet::new(kind, "fence") else { return };
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, other) = owner_and_other(&nodes);
    let id = stream_id(owner);
    for i in 0..10 {
        assert!(http_produce(&owner.http, "ledger", &i.to_string()).await.status().is_success());
    }
    // The other node claims the stream, as a new owner would.
    let (b, sid) = (other.broker.clone(), id.clone());
    let stolen = tokio::task::spawn_blocking(move || b.store.claim(&sid, "b")).await.unwrap().unwrap();
    let r = http_produce(&owner.http, "ledger", "late").await;
    let taken = r.status().is_success();
    assert!(taken || r.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE, "{} {:?}", r.status(), r.text().await);
    // The stream gets an owner again, whose claim fences the other node's. Only that one can have
    // taken the write; one that failed never appears.
    let newer = |n: &TestNode| n.broker.stream(&id).is_some_and(|s| matches!(s.tenure.serving(), fleet::Serving::Yes { generation, .. } if generation > stolen));
    if taken {
        assert!(nodes.iter().any(newer), "a write was acknowledged with no owner since the claim of generation {stolen}");
    }
    eventually("an owner again", T, || nodes.iter().any(newer)).await;
    assert!(http_produce(&other.http, "ledger", "10").await.status().is_success());
    let values = http_read(&other.http, "ledger").await;
    let mut want: Vec<_> = (0..=10).map(|i| i.to_string()).collect();
    if taken {
        want.insert(10, "late".into());
    }
    assert_eq!(values, want);
}

// ── DynamoDB Local ──

const CONTAINER: &str = "roll-cloud-streams-ddb";
/// DynamoDB Local, pinned by digest (the multi-arch index), as every suite pins its images.
const DYNAMODB_IMAGE: &str = "amazon/dynamodb-local:3.3.2@sha256:6ada631ec7aa5fc83446855eb17233e3dad184fec47477e8140c6c569cfe0c86";

fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    h.finish()
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker").args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

extern "C" fn remove_container() {
    let _ = Command::new("docker").args(["rm", "-fv", CONTAINER]).output();
}

fn answers_http(addr: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect(addr) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 12];
    s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").is_ok() && s.read_exact(&mut buf).is_ok() && buf.starts_with(b"HTTP/")
}

/// DynamoDB Local's endpoint for this run, or `None` (the DynamoDB tests then skip, unless
/// `ROLL_CLUSTER_DYNAMODB_REQUIRED=1`).
fn dynamodb_endpoint() -> Option<String> {
    static EP: OnceLock<Option<String>> = OnceLock::new();
    let ep = EP.get_or_init(|| {
        if let Ok(e) = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB")
            && !e.is_empty()
        {
            return Some(e);
        }
        let port = |s: &str| s.lines().next().and_then(|l| l.rsplit(':').next()).map(str::to_string);
        let p = match docker(&["port", CONTAINER, "8000/tcp"]).ok().and_then(|s| port(&s)) {
            Some(p) => p,
            None => {
                if let Err(e) = docker(&["run", "-d", "--rm", "--name", CONTAINER, "-p", "127.0.0.1::8000", DYNAMODB_IMAGE]) {
                    eprintln!("skipping the DynamoDB tests: Docker can't start amazon/dynamodb-local ({e})");
                    return None;
                }
                // SAFETY: registering a plain extern "C" function to run at exit.
                unsafe { libc::atexit(remove_container) };
                port(&docker(&["port", CONTAINER, "8000/tcp"]).ok()?)?
            }
        };
        let addr = format!("127.0.0.1:{p}");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !answers_http(&addr) {
            if Instant::now() > deadline {
                eprintln!("skipping the DynamoDB tests: DynamoDB Local never answered on {addr}");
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


async fn http_records(base: &str, stream: &str, topic: &str) -> Vec<(i64, String)> {
    let v: serde_json::Value = reqwest::get(format!("{base}/v1/streams/{stream}/topics/{topic}/partitions/0/records?offset=0&limit=1000")).await.unwrap().json().await.unwrap();
    v["records"].as_array().unwrap_or_else(|| panic!("no records in {v}")).iter().map(|r| (r["offset"].as_i64().unwrap(), r["value"].as_str().unwrap().to_string())).collect()
}

/// A branch asked of a node that doesn't own the parent, whose records are acknowledged only in
/// the write-ahead log: the parent's owner uploads them and cuts the branch there, and the branch
/// (owned on its own) serves every one of them at the same offsets, then goes its own way.
/// Leases don't matter here, so this runs on the memory backend only.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_branch_has_every_acknowledged_record() {
    let Some(mut f) = Fleet::new(Kind::Memory, "branch") else { return };
    f.lazy_uploads = true;
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let http = reqwest::Client::new();
    let r = http.post(format!("{}/v1/streams/test/topics", via.http)).json(&serde_json::json!({ "name": "orders" })).send().await.unwrap();
    assert!(r.status().is_success());
    for i in 0..20 {
        assert!(http_produce(&via.http, "orders", &i.to_string()).await.status().is_success());
    }
    let p = owner.broker.find_stream("test").unwrap().topic("orders").unwrap().partition(0).unwrap();
    assert!(p.loaded().unwrap().stats().pending_upload_bytes > 0, "records are only in the write-ahead log");

    let r = http.post(format!("{}/v1/streams/test/branches", via.http)).json(&serde_json::json!({ "name": "pv" })).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::CREATED);
    let id = r.json::<serde_json::Value>().await.unwrap()["id"].as_str().unwrap().to_string();
    let want: Vec<(i64, String)> = (0..20).map(|i| (i, i.to_string())).collect();
    for n in &nodes {
        assert_eq!(http_records(&n.http, &id, "orders").await, want, "through {}", n.id);
    }
    assert_eq!(nodes.iter().filter(|n| serving(n, &id)).count(), 1, "the branch has one owner");

    let r = http.post(format!("{}/v1/streams/{id}/topics/orders/records", via.http)).json(&serde_json::json!({ "value": "branch" })).send().await.unwrap();
    assert!(r.status().is_success());
    assert!(http_produce(&via.http, "orders", "parent").await.status().is_success());
    assert_eq!(http_records(&via.http, &id, "orders").await.last().unwrap(), &(20, "branch".to_string()));
    assert_eq!(http_records(&via.http, "test", "orders").await.last().unwrap(), &(20, "parent".to_string()));
}

// ── what's left of an earlier tenure, and what compaction leaves at the end of a topic ──
//
// These don't depend on how a lease is held, so they run on the memory backend only.

/// Make `topic` with `configs`, through the HTTP API.
async fn create_topic(n: &TestNode, topic: &str, configs: serde_json::Value) {
    let r = reqwest::Client::new().post(format!("{}/v1/streams/test/topics", n.http)).json(&serde_json::json!({ "name": topic, "configs": configs })).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
}

/// Append records with keys in one batch, and answer the last one's offset. (`None`: a tombstone.)
async fn append(n: &TestNode, topic: &str, records: &[(&str, Option<&str>)]) -> i64 {
    let records: Vec<_> = records.iter().map(|(k, v)| serde_json::json!({ "key": k, "value": v })).collect();
    let r = reqwest::Client::new().post(format!("{}/v1/streams/test/topics/{topic}/records", n.http)).json(&serde_json::json!({ "records": records })).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    let v: serde_json::Value = r.json().await.unwrap();
    v["offsets"].as_array().unwrap().last().unwrap()["offset"].as_i64().unwrap()
}

/// The numbers a consumer reads from the start of `topic`.
async fn consume(n: &TestNode, topic: &'static str, count: usize) -> Vec<usize> {
    let addr = n.kafka.clone();
    blocking(move || read_all(&consumer(&addr), topic, count).into_iter().map(|(_, v)| v).collect()).await
}

/// The chunks of `topic`'s only partition.
fn chunks(n: &TestNode, stream: &str, topic: &str) -> Vec<stream_log::Chunk> {
    let t = n.broker.store.topics_of(stream).unwrap().into_iter().find(|t| t.name == topic).unwrap();
    n.broker.store.chunks(&t.id, 0).unwrap()
}

/// Every record up to `last` is in a chunk.
async fn uploaded(n: &TestNode, stream: &str, topic: &str, last: i64) {
    eventually("a chunk", T, || chunks(n, stream, topic).last().is_some_and(|c| c.last == last)).await;
}

/// Kill `old`, and have a new node take its stream over.
async fn replace(f: &Fleet, old: TestNode, id: &str, stream: &str) -> TestNode {
    old.broker.halt().await;
    f.kill(&old);
    let n = f.join(id).await;
    eventually("a takeover", T, || serving(&n, stream)).await;
    n
}

/// The only node hands the stream off, so it's the next owner too.
async fn next_tenure(n: &TestNode, stream: &str) {
    let was = n.broker.store.tenure(stream);
    assert!(n.cluster.handoff(&fleet::key(stream)));
    eventually("the next tenure", T, || serving(n, stream) && n.broker.store.tenure(stream).is_some_and(|g| Some(g) != was)).await;
}

/// Compaction drops the last record of a topic (an expired tombstone). The offset it had stays given
/// out, and what's appended after it is found by whoever takes the stream over next.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn an_offset_is_given_out_once_whatever_compaction_drops() {
    let mut f = Fleet::new(Kind::Memory, "compacted-end").unwrap();
    f.retain = Duration::from_millis(100);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact", "delete.retention.ms": "0", "min.cleanable.dirty.ratio": "0", "min.compaction.lag.ms": "0" })).await;
    assert_eq!(append(&a, "state", &[("a", Some("1"))]).await, 0);
    assert_eq!(append(&a, "state", &[("b", None)]).await, 1);
    uploaded(&a, &id, "state", 1).await;
    eventually("an empty write-ahead log", T, || a.broker.store.wal(&id).unwrap().is_empty()).await;
    f.lazy_uploads = true;
    let b = replace(&f, a, "b", &id).await;
    eventually("a compaction", T, || chunks(&b, &id, "state").iter().any(|c| c.key.contains(".c"))).await;
    assert_eq!(consume(&b, "state", 1).await, [1], "the tombstone is gone");
    // From the chunks alone, then from them and the write-ahead log.
    let c = replace(&f, b, "c", &id).await;
    assert_eq!(append(&c, "state", &[("c", Some("3"))]).await, 2);
    let d = replace(&f, c, "d", &id).await;
    assert_eq!(append(&d, "state", &[("d", Some("4"))]).await, 3);
    assert_eq!(consume(&d, "state", 3).await, [1, 3, 4]);
}

/// The same, of a chunk whose row doesn't tell the offsets it lost at its end: the write-ahead log
/// goes on within a batch the chunk has a part of.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_compacted_chunk_may_end_within_a_batch_of_the_write_ahead_log() {
    let f = Fleet::new(Kind::Memory, "compacted-across").unwrap();
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact" })).await;
    assert_eq!(append(&a, "state", &[("a", Some("1")), ("b", Some("2")), ("c", Some("3"))]).await, 2);
    uploaded(&a, &id, "state", 2).await;
    a.broker.halt().await;
    let one = batch::build(&[NewRecord { key: Some("a".into()), value: Some("1".into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
    let (key, len) = (format!("streams/{id}/0-0.c1.t1.kb"), one.len() as i64);
    a.broker.objects.put(&key, one).await.unwrap();
    let db = f.db.clone();
    blocking(move || db.write(|c| -> code_sql::Result<()> { c.execute("UPDATE chunks SET last = 0, key = ?1, bytes = ?2", code_sql::params![key, len]).map(drop) }).unwrap()).await;
    let b = replace(&f, a, "b", &id).await;
    assert_eq!(append(&b, "state", &[("d", Some("4"))]).await, 3);
    assert_eq!(consume(&b, "state", 2).await, [1, 4]);
}

/// A compaction that began under an earlier tenure is over when a later one has the stream, on the
/// same node too.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_compaction_ends_with_its_tenure() {
    let mut f = Fleet::new(Kind::Memory, "late-compaction").unwrap();
    f.clean_interval_ms = 3_600_000;
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact", "min.cleanable.dirty.ratio": "0", "min.compaction.lag.ms": "0" })).await;
    for v in ["1", "2", "3"] {
        append(&a, "state", &[("k", Some(v))]).await;
    }
    uploaded(&a, &id, "state", 2).await;
    let open = || async {
        next_tenure(&a, &id).await;
        http_read(&a.http, "state").await;
        let s = a.broker.stream(&id).unwrap();
        let t = s.topic("state").unwrap();
        let p = t.partition(0).unwrap();
        let log = p.loaded().unwrap();
        (s, t, p, log)
    };
    let (_, _, _, old) = open().await;
    let (s, t, p, log) = open().await;
    a.broker.compact_partition(&s, &t, &p, &log).await.unwrap().expect("a compaction");
    let now = chunks(&a, &id, "state");
    assert!(a.broker.compact_partition(&s, &t, &p, &old).await.is_err());
    assert_eq!(chunks(&a, &id, "state"), now, "the later tenure's chunks stay");
    append(&a, "state", &[("k", Some("4"))]).await;
    assert_eq!(http_read(&a.http, "state").await, ["3", "4"]);
}

/// A request holds a topic while this node loses the stream and gets it back. It opens no log of its
/// own beside the one the stream has now.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_topic_kept_from_an_earlier_tenure_opens_no_log() {
    let mut f = Fleet::new(Kind::Memory, "kept-topic").unwrap();
    f.clean_interval_ms = 3_600_000;
    let a = f.nodes(&["a"]).await.remove(0);
    let (id, b) = (stream_id(&a), a.broker.clone());
    assert!(http_produce(&a.http, "out", "0").await.status().is_success());
    let kept = b.stream(&id).unwrap().topic("out").unwrap();
    let p = kept.partition(0).unwrap();
    next_tenure(&a, &id).await;
    let now = b.stream(&id).unwrap().topic("out").unwrap();
    b.log(&now, &now.partition(0).unwrap()).unwrap();
    assert!(b.log(&kept, &p).is_err(), "two logs on the same files");
    assert!(http_produce(&a.http, "out", "1").await.status().is_success());
    assert_eq!(http_read(&a.http, "out").await, ["0", "1"]);
}

/// Nothing is appended to a stream until its next owner has replayed it, so every confirmed record
/// is there afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn appends_wait_until_a_stream_is_replayed() {
    let mut f = Fleet::new(Kind::Memory, "early-append").unwrap();
    f.lazy_uploads = true;
    f.clean_interval_ms = 3_600_000;
    let a = f.nodes(&["a"]).await.remove(0);
    let (id, b) = (stream_id(&a), a.broker.clone());
    let confirmed: Vec<String> = (0..250).map(|i| i.to_string()).collect();
    for v in &confirmed {
        assert!(http_produce(&a.http, "out", v).await.status().is_success());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let early = tokio::spawn({
        let (b, id, stop) = (b.clone(), id.clone(), stop.clone());
        async move {
            let mut early = 0;
            while !stop.load(Ordering::Relaxed) {
                let s = b.stream(&id).unwrap();
                let recovering = || matches!(s.tenure.serving(), fleet::Serving::Recovering { .. });
                if recovering() && let Some(t) = s.topic("out") && let Some(p) = t.partition(0) {
                    let one = batch::build(&[NewRecord { value: Some("early".into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
                    // (Replayed between the two: then it's no early one.)
                    early += (stream_broker::handlers::produce::append(&b, &s, &t, &p, &[one]).is_ok() && recovering()) as usize;
                }
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
            early
        }
    });
    b.halt().await;
    next_tenure(&a, &id).await;
    stop.store(true, Ordering::Relaxed);
    assert_eq!(early.await.unwrap(), 0, "appended before everything was replayed");
    let got = http_read(&a.http, "out").await;
    assert_eq!(confirmed.iter().filter(|v| !got.contains(v)).count(), 0, "confirmed records are missing");
}

/// Two requests of a transaction still wait when the stream has a new tenure and the client has gone
/// on there: whatever they knew of the transaction is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_transactions_requests_end_with_their_tenure() {
    let mut f = Fleet::new(Kind::Memory, "old-transaction").unwrap();
    f.linger = Duration::from_secs(1);
    f.clean_interval_ms = 3_600_000;
    f.markers_timeout = Duration::from_secs(6);
    let a = f.nodes(&["a"]).await.remove(0);
    let (id, b) = (stream_id(&a), a.broker.clone());
    assert!(http_produce(&a.http, "out", "0").await.status().is_success());
    let parts = [("out".to_string(), 0)];
    let old = b.txns.init(&b, &id, Some("x"), 60_000, -1, -1).await;
    assert_eq!((old.error, old.epoch), (0, 0));
    b.txns.add_partitions(&b, &id, "x", old.producer_id, old.epoch, &parts).await.unwrap();
    // (Something still holds the log, so the first request waits for its markers until it gives up.)
    let held = b.stream(&id).unwrap().topic("out").unwrap().partition(0).unwrap().loaded().unwrap();
    let (b2, id2) = (b.clone(), id.clone());
    let end = tokio::spawn(async move { b2.txns.end(&b2, &id2, "x", old.producer_id, old.epoch, true).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    let (b2, id2) = (b.clone(), id.clone());
    let init = tokio::spawn(async move { b2.txns.init(&b2, &id2, Some("x"), 60_000, -1, -1).await.error });
    tokio::time::sleep(Duration::from_millis(150)).await;
    b.halt().await;
    next_tenure(&a, &id).await;
    let new = b.txns.init(&b, &id, Some("x"), 60_000, -1, -1).await;
    assert_eq!(new.error, 0);
    b.txns.add_partitions(&b, &id, "x", new.producer_id, new.epoch, &parts).await.unwrap();
    let row = || {
        let t = b.store.txns_of(&id).unwrap().remove(0);
        (t.state, t.epoch, t.started_at)
    };
    let now = row();
    assert!(!init.is_finished() && !end.is_finished(), "too late for what this is about");
    let _ = (end.await.unwrap(), init.await.unwrap());
    drop(held);
    assert_eq!(row(), now);
    b.txns.end(&b, &id, "x", new.producer_id, new.epoch, true).await.unwrap();
}

/// Another node claims a stream whose owner keeps its lease. Whichever write of the owner is refused
/// first, one to a log or not, the stream is served again.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_stream_claimed_elsewhere_is_served_again_whichever_write_notices() {
    let mut f = Fleet::new(Kind::Memory, "claimed-write").unwrap();
    f.clean_interval_ms = 3_600_000;
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, other) = owner_and_other(&nodes);
    let id = stream_id(owner);
    // (Any request, so that the stream is served there. Then a topic nobody has read or written yet.)
    assert!(http_produce(&owner.http, "first", "0").await.status().is_success());
    let (b, stream) = (owner.broker.clone(), id.clone());
    blocking(move || b.create_topic(&b.stream(&stream).unwrap(), "out", 1, -1, Default::default(), false).unwrap()).await;
    assert!(owner.broker.stream(&id).unwrap().topic("out").unwrap().partition(0).unwrap().loaded().is_none(), "it isn't open");
    let row = stream_broker::store::OffsetRow { topic: "out".into(), partition: 0, offset: 0, leader_epoch: -1, metadata: None, committed_at: 1 };
    let (a, b, stream) = (owner.broker.clone(), other.broker.clone(), id.clone());
    blocking(move || {
        b.store.claim(&stream, "somebody").unwrap();
        assert!(a.store.commit_offsets(&stream, a.store.tenure(&stream), "g", &[row]).is_err());
    })
    .await;
    let started = Instant::now();
    while !http_produce(&owner.http, "out", "1").await.status().is_success() {
        assert!(started.elapsed() < T, "nobody serves the stream");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(http_read(&other.http, "out").await, ["1"]);
}

/// Records are deleted up to an offset within a batch that no chunk has yet, and the owner dies. What's
/// after that offset was confirmed: it's there, whatever follows it, and no offset is given out twice.
/// (`below`: the owner died before it had deleted a chunk that's wholly below the new start.)
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn records_after_a_deleted_part_of_a_batch_are_kept() {
    let cases = [("delete", true, false), ("delete", false, false), ("compact,delete", true, false), ("compact,delete", false, false), ("delete", true, true), ("delete", false, true)];
    let all = futures::future::join_all(cases.map(|(policy, more, below)| tokio::spawn(deleted_within_a_batch(policy, more, below)))).await;
    let failed: Vec<_> = cases.iter().zip(all).filter(|(_, r)| r.is_err()).map(|(c, _)| c).collect();
    assert!(failed.is_empty(), "(policy, batches after it, a chunk below the start): {failed:?}");
}

async fn deleted_within_a_batch(policy: &str, more: bool, below: bool) {
    let mut f = Fleet::new(Kind::Memory, &format!("deleted-{policy}-{more}-{below}")).unwrap();
    let first = [("a", Some("0")), ("b", Some("1")), ("c", Some("2")), ("d", Some("3"))];
    let mut a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "out", serde_json::json!({ "cleanup.policy": policy })).await;
    f.lazy_uploads = true;
    if below {
        assert_eq!(append(&a, "out", &first).await, 3);
        uploaded(&a, &id, "out", 3).await;
        a = replace(&f, a, "a2", &id).await;
    } else {
        a = replace(&f, a, "a2", &id).await;
        assert_eq!(append(&a, "out", &first).await, 3);
    }
    assert_eq!(append(&a, "out", &[("e", Some("4")), ("f", Some("5")), ("g", Some("6")), ("h", Some("7"))]).await, 7);
    let mut want = vec![6, 7];
    if more {
        assert_eq!(append(&a, "out", &[("i", Some("8"))]).await, 8);
        want.push(8);
    }
    let s = a.broker.stream(&id).unwrap();
    let t = s.topic("out").unwrap();
    if below {
        a.broker.store.set_log_start(&id, a.broker.store.tenure(&id), &t.id, 0, 6).unwrap();
    } else {
        assert_eq!(a.broker.clean_partition(&s, &t, &t.partition(0).unwrap(), Some(6)).await.unwrap(), 6);
    }
    assert_eq!(chunks(&a, &id, "out").len(), below as usize);
    let b = replace(&f, a, "b", &id).await;
    assert_eq!(consume(&b, "out", want.len()).await, want);
    let next = 7 + more as i64 + 1;
    assert_eq!(append(&b, "out", &[("z", Some("9"))]).await, next);
    want.push(9);
    // And once more, from chunks.
    f.lazy_uploads = false;
    let c = replace(&f, b, "c", &id).await;
    uploaded(&c, &id, "out", next).await;
    let d = replace(&f, c, "d", &id).await;
    assert_eq!(consume(&d, "out", want.len()).await, want);
}

/// What's left of the chunks of a topic whose write-ahead log goes on some offsets later.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Left {
    /// One that compaction shortened.
    Compacted,
    /// None: retention took it, and moved the start of the log.
    Start,
    /// None, and the log starts where it always did: compaction dropped everything.
    Nothing,
    /// One nobody compacted.
    Chunk,
}

/// The chunks of a compacted topic may end before the write-ahead log goes on. Whoever takes the stream
/// over serves it, whatever became of the chunks and the topic's policy since.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_topic_is_taken_over_whatever_is_left_of_its_chunks() {
    let cases = [(Left::Compacted, "compact"), (Left::Compacted, "delete"), (Left::Start, "compact"), (Left::Start, "delete"), (Left::Nothing, "compact")];
    futures::future::join_all(cases.map(|(left, policy)| taken_over_with_a_gap(left, policy, true))).await;
}

/// With no such reason for a gap something is missing, and the stream isn't served as if nothing were.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_stream_with_missing_records_is_not_served() {
    futures::future::join_all([(Left::Chunk, "compact"), (Left::Chunk, "delete"), (Left::Nothing, "delete")].map(|(left, policy)| taken_over_with_a_gap(left, policy, false))).await;
}

async fn taken_over_with_a_gap(left: Left, policy: &str, served: bool) {
    let mut f = Fleet::new(Kind::Memory, &format!("gap-{left:?}-{policy}")).unwrap();
    f.retain = Duration::from_millis(100);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact", "min.cleanable.dirty.ratio": "1" })).await;
    for (i, k) in ["a", "b", "c", "d"].into_iter().enumerate() {
        assert_eq!(append(&a, "state", &[(k, Some("1"))]).await, i as i64);
    }
    uploaded(&a, &id, "state", 3).await;
    eventually("an empty write-ahead log", T, || a.broker.store.wal(&id).unwrap().is_empty()).await;
    f.lazy_uploads = true;
    f.retain = T;
    let b = replace(&f, a, "b", &id).await;
    assert_eq!(append(&b, "state", &[("e", Some("5"))]).await, 4);
    let r = reqwest::Client::new().patch(format!("{}/v1/streams/test/topics/state", b.http)).json(&serde_json::json!({ "configs": { "cleanup.policy": policy } })).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    b.broker.halt().await;
    let topic = b.broker.store.topics_of(&id).unwrap().remove(0).id;
    let first = b.broker.objects.get(&chunks(&b, &id, "state")[0].key).await.unwrap().unwrap();
    let first = first.slice(..batch::headers(&first).next().unwrap().1.size);
    let (key, len) = (format!("streams/{id}/{}", if left == Left::Chunk { "0-0.t1.kb" } else { "0-0.c1.t1.kb" }), first.len() as i64);
    b.broker.objects.put(&key, first).await.unwrap();
    let db = f.db.clone();
    blocking(move || {
        db.write(|c| -> code_sql::Result<()> {
            c.execute("DELETE FROM chunks", code_sql::params![])?;
            match left {
                Left::Compacted | Left::Chunk => c.execute(
                    "INSERT INTO chunks (topic_id, partition, first, last, max_ts, bytes, key, created_at) VALUES (?1, 0, 0, 0, ?4, ?2, ?3, ?4)",
                    code_sql::params![topic.to_string(), len, key, stream_broker::ids::now_ms()],
                )?,
                Left::Start => c.execute(
                    "INSERT INTO partitions (topic_id, partition, log_start) VALUES (?1, 0, 1) ON CONFLICT (topic_id, partition) DO UPDATE SET log_start = 1",
                    code_sql::params![topic.to_string()],
                )?,
                Left::Nothing => 0,
            };
            Ok(())
        })
        .unwrap()
    })
    .await;
    f.kill(&b);
    f.lazy_uploads = false;
    let c = f.join("c").await;
    if !served {
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            assert!(!serving(&c, &id), "served although something is missing");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if left == Left::Nothing {
            // An operator who knows why says so (README, "When a takeover fails").
            let db = f.db.clone();
            blocking(move || db.write(|c| c.execute("INSERT INTO partitions (topic_id, partition, log_start) VALUES (?1, 0, 4)", code_sql::params![topic.to_string()]).map(drop)).unwrap()).await;
            eventually("a takeover", T, || serving(&c, &id)).await;
            assert_eq!(consume(&c, "state", 1).await, [5], "what's in the write-ahead log is there");
        }
        return;
    }
    eventually(&format!("a takeover ({left:?}, {policy})"), T, || serving(&c, &id)).await;
    assert_eq!(append(&c, "state", &[("f", Some("6"))]).await, 5);
    let want: &[usize] = if left == Left::Compacted { &[1, 5, 6] } else { &[5, 6] };
    assert_eq!(consume(&c, "state", want.len()).await, want, "{left:?}, {policy}");
}

/// A read by an HTTP consumer of group `g`.
async fn read_as(n: &TestNode, consumer: &str, more: &str) -> reqwest::Response {
    reqwest::get(format!("{}/v1/streams/test/topics/out/records?group=g&consumer={consumer}{more}", n.http)).await.unwrap()
}

async fn values(r: reqwest::Response) -> Vec<String> {
    let status = r.status();
    let v: serde_json::Value = r.json().await.unwrap();
    assert!(status.is_success(), "{status}: {v}");
    v["records"].as_array().unwrap().iter().map(|r| r["value"].as_str().unwrap().to_string()).collect()
}

/// An HTTP consumer's group went on elsewhere while this node didn't have the stream. When it's back
/// its consumers go on from what's committed, not from where this node saw them last.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn http_consumers_go_on_from_what_is_committed() {
    let f = Fleet::new(Kind::Memory, "http-group").unwrap();
    let a = f.nodes(&["a"]).await.remove(0);
    let (id, b) = (stream_id(&a), a.broker.clone());
    for i in 0..5 {
        assert!(http_produce(&a.http, "out", &i.to_string()).await.status().is_success());
    }
    assert_eq!(values(read_as(&a, "c", "&limit=2").await).await, ["0", "1"]);
    next_tenure(&a, &id).await;
    // (What the owner in between committed.)
    let row = stream_broker::store::OffsetRow { topic: "out".into(), partition: 0, offset: 4, leader_epoch: -1, metadata: None, committed_at: stream_broker::ids::now() };
    b.store.commit_offsets(&id, b.store.tenure(&id), "g", &[row]).unwrap();
    assert_eq!(values(read_as(&a, "c", "").await).await, ["4"]);
    assert_eq!(b.store.offsets(&id, "g").unwrap()[0].offset, 4);
    // It's delivered again to whoever comes next if this one never does.
    next_tenure(&a, &id).await;
    assert_eq!(values(read_as(&a, "d", "").await).await, ["4"]);
}

/// The stream moves while a consumer's read waits for records: it hears that it should ask again.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn an_http_read_beside_a_move_is_asked_again() {
    let f = Fleet::new(Kind::Memory, "http-move").unwrap();
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    assert!(http_produce(&a.http, "out", "0").await.status().is_success());
    assert_eq!(values(read_as(&a, "c", "").await).await, ["0"]);
    let (waits, ()) = tokio::join!(read_as(&a, "c", "&wait_ms=8000"), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        next_tenure(&a, &id).await;
        assert!(http_produce(&a.http, "out", "1").await.status().is_success());
    });
    assert_eq!(waits.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(waits.headers()["retry-after"], "1");
}

/// The last thing the owner before did is recorded while the next one already has the partition's
/// chunks: a compaction, then retention. Its readers and its own compaction find what's there.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn chunks_replaced_at_the_last_moment_are_found() {
    let mut f = Fleet::new(Kind::Memory, "late-chunks").unwrap();
    f.clean_interval_ms = 3_600_000;
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact", "min.cleanable.dirty.ratio": "0", "min.compaction.lag.ms": "0" })).await;
    for i in 0..4 {
        assert_eq!(append(&a, "state", &[(&format!("k{i}"), Some(&i.to_string()))]).await, i);
        uploaded(&a, &id, "state", i).await;
    }
    let mut n = a;
    for (next, start) in [("b", 0), ("c", 2), ("d", 2)] {
        n = replace(&f, n, next, &id).await;
        let b = n.broker.clone();
        let s = b.stream(&id).unwrap();
        let t = s.topic("state").unwrap();
        let p = t.partition(0).unwrap();
        let log = b.log(&t, &p).unwrap();
        let was = chunks(&n, &id, "state");
        let merged = if next == "c" {
            b.store.set_log_start(&id, b.store.tenure(&id), &t.id, 0, 2).unwrap();
            None
        } else {
            let (x, y) = (b.objects.get(&was[0].key).await.unwrap().unwrap(), b.objects.get(&was[1].key).await.unwrap().unwrap());
            let data = Bytes::from([x, y].concat());
            let c = stream_log::Chunk { first: was[0].first, last: was[1].last, max_timestamp: was[1].max_timestamp, bytes: data.len() as u64, key: format!("streams/{id}/{next}.c1.kb") };
            b.objects.put(&c.key, data).await.unwrap();
            Some(c)
        };
        let gone = &was[..if merged.is_some() { 2 } else { 1 }];
        b.store.replace_chunks(&id, b.store.tenure(&id), &t.id, 0, gone, merged.as_slice(), 1).unwrap().expect("the chunks there are");
        for c in gone {
            b.objects.delete(&c.key).await.unwrap();
        }
        if next == "d" {
            assert!(b.compact_partition(&s, &t, &p, &log).await.unwrap().is_none(), "the next pass");
            b.compact_partition(&s, &t, &p, &log).await.unwrap().expect("a compaction");
        }
        assert_eq!(consume(&n, "state", 4 - start).await, (start..4).collect::<Vec<_>>(), "{next}");
    }
}

/// The stream moves while a request can't be answered (a transaction's end whose markers take their
/// time, here). The connection closes with the tenure: its client asks the next owner instead of
/// waiting on this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_connection_closes_with_the_tenure_whatever_is_unanswered() {
    let mut f = Fleet::new(Kind::Memory, "unanswered").unwrap();
    f.linger = Duration::from_secs(1);
    let a = f.nodes(&["a"]).await.remove(0);
    let (id, b) = (stream_id(&a), a.broker.clone());
    assert!(http_produce(&a.http, "out", "0").await.status().is_success());
    let x = b.txns.init(&b, &id, Some("x"), 60_000, -1, -1).await;
    b.txns.add_partitions(&b, &id, "x", x.producer_id, x.epoch, &[("out".to_string(), 0)]).await.unwrap();
    // (Something still holds the log, so its markers wait.)
    let held = b.stream(&id).unwrap().topic("out").unwrap().partition(0).unwrap().loaded().unwrap();
    let mut c = Conn::connect(&a.kafka).await;
    let end = EndTxnRequest::default().with_transactional_id(TransactionalId(StrBytes::from_static_str("x"))).with_producer_id(x.producer_id.into()).with_producer_epoch(x.epoch).with_committed(true);
    c.send(1, &end).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    b.halt().await;
    next_tenure(&a, &id).await;
    let closed = tokio::time::timeout(Duration::from_secs(3), async { while c.recv_frame().await.is_some() {} }).await;
    assert!(closed.is_ok(), "the connection is still open");
    drop(held);
}

/// The stream moves while a flush takes long. A producer that isn't idempotent has its answer all the
/// same: without one it would send its records again, and they'd be there twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_slow_handoff_answers_every_produce() {
    let mut f = Fleet::new(Kind::Memory, "slow-handoff").unwrap();
    f.linger = Duration::from_secs(5);
    f.scale = 4;
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, other) = owner_and_other(&nodes);
    let id = stream_id(owner);
    create_topic(owner, "steady", serde_json::json!({})).await;
    let addr = other.kafka.clone();
    let p = blocking(move || {
        let p: ThreadedProducer<Deliveries> = client(&addr).set("linger.ms", "2").create_with_context(Deliveries::default()).unwrap();
        for i in 0..20 {
            send(&p, "steady", i);
        }
        std::thread::sleep(Duration::from_millis(500));
        p
    })
    .await;
    let drained = tokio::spawn({
        let c = owner.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    let answered = blocking(move || {
        p.flush(T).unwrap();
        p.context().ok.load(Ordering::Relaxed)
    })
    .await;
    drained.await.unwrap();
    assert_eq!(answered, 20);
    eventually("another owner", T, || serving(other, &id)).await;
    assert_eq!(consume(other, "steady", 20).await, (0..20).collect::<Vec<_>>());
}

/// An HTTP request that comes while its stream changes nodes waits for the next owner, through
/// whichever node, as a connection does. A record is written once.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn requests_wait_while_their_stream_moves() {
    let mut f = Fleet::new(Kind::Memory, "waits").unwrap();
    f.handoff_timeout = Some(Duration::from_secs(20));
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, other) = owner_and_other(&nodes);
    let id = stream_id(owner);
    create_topic(owner, "steady", serde_json::json!({})).await;
    let key = fleet::key(&id);
    let Ok(roll_cluster::Route::Local(running)) = owner.cluster.route_async(&key).await else { panic!("the owner doesn't have it") };
    let drained = tokio::spawn({
        let c = owner.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    let deadline = Instant::now() + T;
    while !matches!(owner.cluster.route_async(&key).await, Ok(roll_cluster::Route::Unavailable { .. })) {
        assert!(Instant::now() < deadline, "the stream never left");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let cluster_id = owner.broker.find_stream("test").unwrap().cluster_id.clone();
    let mut asked = vec![];
    for n in &nodes {
        let (base, topics) = (n.http.clone(), format!("{}/kafka/v3/clusters/{cluster_id}/topics", n.http));
        asked.push(tokio::spawn(async move { http_produce(&base, "steady", "x").await.status().as_u16() }));
        asked.push(tokio::spawn(async move { reqwest::get(topics).await.unwrap().status().as_u16() }));
    }
    // Longer than a node asks again for by itself.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let early = asked.iter().filter(|a| a.is_finished()).count();
    drop(running);
    let mut statuses = vec![];
    for a in asked {
        statuses.push(tokio::time::timeout(T, a).await.expect("the request ends").unwrap());
    }
    assert!(statuses.iter().all(|s| (200..300).contains(s)) && early == 0, "{statuses:?}, {early} of them early");
    drained.await.unwrap();
    assert_eq!(http_read(&other.http, "steady").await.len(), 2);
}

/// Whoever waits until a node serves a stream, over HTTP or on a connection, doesn't keep it from its next owner, and is served there.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn who_waits_to_be_served_doesnt_keep_the_stream() {
    let mut f = Fleet::new(Kind::Memory, "yet-to-serve").unwrap();
    f.handoff_timeout = Some(Duration::from_secs(20));
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, other) = owner_and_other(&nodes);
    let id = stream_id(owner);
    create_topic(owner, "steady", serde_json::json!({})).await;
    eventually("its owner", T, || serving(owner, &id)).await;
    // It has the lease, and doesn't serve the stream.
    owner.broker.give_up(&id).await;
    assert!(owner.cluster.owns(&fleet::key(&id)) && !serving(owner, &id));
    let asked = tokio::spawn({
        let base = owner.http.clone();
        async move { http_produce(&base, "steady", "x").await.status().as_u16() }
    });
    let connects = tokio::spawn({
        let b = owner.broker.clone();
        let stream = b.stream(&id).unwrap();
        async move { matches!(b.route_stream(&stream).await, fleet::Routed::Forward(_)) }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!asked.is_finished() && !connects.is_finished());
    let drained = tokio::spawn({
        let c = owner.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    // (Each of them waits fifteen seconds to be served.)
    let both = async { (asked.await.unwrap(), connects.await.unwrap()) };
    let (status, forward) = tokio::time::timeout(Duration::from_secs(8), both).await.expect("they keep the stream");
    assert!((200..300).contains(&status) && forward, "{status} {forward}");
    drained.await.unwrap();
    assert_eq!(http_read(&other.http, "steady").await, ["x"]);
}

/// The stream moves while a client that reads slowly has a large answer to take, and a produce's behind it: it has both.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_slow_client_has_its_answers_when_the_stream_moves() {
    let mut f = Fleet::new(Kind::Memory, "slow-client").unwrap();
    f.handoff_timeout = Some(T);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "large", serde_json::json!({})).await;
    let one = |bytes: usize| batch::build(&[NewRecord { value: Some(vec![b'x'; bytes].into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
    let mut c = Conn::connect(&a.kafka).await;
    for _ in 0..24 {
        assert_eq!(produce(&mut c, "large", one(900 << 10), T).await, Some(0));
    }
    let ask = async |c: &mut Conn, most: i32| {
        let all = fetch_request::FetchPartition::default().with_partition_max_bytes(most).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
        let all = fetch_request::FetchTopic::default().with_topic(TopicName(StrBytes::from_static_str("large"))).with_partitions(vec![all]);
        c.send(12, &FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(100).with_min_bytes(1).with_max_bytes(most).with_session_epoch(-1).with_topics(vec![all])).await;
        let t = TopicProduceData::default().with_name(TopicName(StrBytes::from_static_str("large"))).with_partition_data(vec![PartitionProduceData::default().with_records(Some(one(1)))]);
        c.send(9, &ProduceRequest::default().with_acks(-1).with_timeout_ms(20_000).with_topic_data(vec![t])).await
    };
    // Half a megabyte at a time, and a pause; once a long one.
    let (near, far) = tokio::io::duplex(64 << 10);
    let node = tokio::net::TcpStream::connect(&a.kafka).await.unwrap();
    tokio::spawn(async move {
        let ((mut from, mut to), (mut answers, mut on)) = (tokio::io::split(far), node.into_split());
        tokio::spawn(async move { tokio::io::copy(&mut from, &mut on).await });
        let mut b = vec![0; 512 << 10];
        let mut all = 0;
        while let Ok(n @ 1..) = answers.read(&mut b).await {
            to.write_all(&b[..n]).await.unwrap();
            let long = all < 4 << 20 && all + n >= 4 << 20;
            all += n;
            tokio::time::sleep(Duration::from_millis(if long { 7000 } else { 50 })).await;
        }
        let _ = to.shutdown().await;
    });
    let mut slow = Conn::over(Box::new(near));
    let last = ask(&mut slow, 32 << 20).await;
    let end = || a.broker.find_stream("test")?.topic("large")?.partition(0)?.loaded().map(|log| log.log_end());
    eventually("its record", T, || end() == Some(25)).await;
    let hears = async {
        let (mut heard, mut bytes) = (0, 0);
        while let Some(frame) = slow.recv_frame().await {
            (heard, bytes) = (i32::from_be_bytes(frame[..4].try_into().unwrap()), bytes + frame.len());
        }
        (heard, bytes)
    };
    let ((heard, bytes), ()) = tokio::join!(hears, next_tenure(&a, &id));
    assert_eq!(heard, last, "its record is there, and it isn't told");
    assert!(bytes > 20 << 20, "{bytes}");
}

/// A client that takes nothing of its answers when its stream moves doesn't hold the stream up: neither with more answers than fit between
/// the two, nor with more requests than may wait for theirs at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_move_doesnt_wait_for_a_client_that_takes_nothing() {
    let mut f = Fleet::new(Kind::Memory, "deaf-client").unwrap();
    f.handoff_timeout = Some(T);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "large", serde_json::json!({})).await;
    let one = |bytes: usize| batch::build(&[NewRecord { value: Some(vec![b'x'; bytes].into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
    let name = || TopicName(StrBytes::from_static_str("large"));
    let mut c = Conn::connect(&a.kafka).await;
    for _ in 0..4 {
        assert_eq!(produce(&mut c, "large", one(900 << 10), T).await, Some(0));
    }
    let mut deaf = Conn::connect(&a.kafka).await;
    for _ in 0..50 {
        let next = fetch_request::FetchPartition::default().with_partition_max_bytes(1 << 20).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
        let next = fetch_request::FetchTopic::default().with_topic(name()).with_partitions(vec![next]);
        deaf.send(12, &FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(100).with_min_bytes(1).with_max_bytes(1 << 20).with_session_epoch(-1).with_topics(vec![next])).await;
        let t = TopicProduceData::default().with_name(name()).with_partition_data(vec![PartitionProduceData::default().with_records(Some(one(1)))]);
        deaf.send(9, &ProduceRequest::default().with_acks(-1).with_timeout_ms(20_000).with_topic_data(vec![t])).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    next_tenure(&a, &id).await;
    assert!(began.elapsed() < Duration::from_secs(8), "the move took {:?}", began.elapsed());
}

/// A client sent half a request when its stream moves: the stream doesn't wait for the rest.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_move_doesnt_wait_for_the_rest_of_a_request() {
    let mut f = Fleet::new(Kind::Memory, "half-request").unwrap();
    f.handoff_timeout = Some(T);
    let a = f.nodes(&["a"]).await.remove(0);
    let id = stream_id(&a);
    create_topic(&a, "steady", serde_json::json!({})).await;
    let mut c = Conn::connect(&a.kafka).await;
    let one = batch::build(&[NewRecord { value: Some(Bytes::from_static(b"x")), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
    assert_eq!(produce(&mut c, "steady", one, T).await, Some(0));
    c.send_raw(&[0, 0, 1, 0, 0, 0]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    next_tenure(&a, &id).await;
    assert!(began.elapsed() < Duration::from_secs(8), "the move took {:?}", began.elapsed());
    assert!(c.closed_within(Duration::from_secs(3)).await);
}

/// Who shows no good key has no stream opened: nobody takes it over for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_key_opens_no_stream() {
    let f = Fleet::new(Kind::Memory, "wrong-key").unwrap();
    let nodes = f.nodes(&["a", "b"]).await;
    let (stream, key, secret) = nodes[0].broker.create_stream("idle", Settings::default()).unwrap();
    let ask = async |n: &TestNode, secret: &str| {
        let url = format!("{}/v1/streams/{}/topics/none/records", n.http, stream.id);
        reqwest::Client::new().get(url).basic_auth(&key.username, Some(secret)).send().await.unwrap().status().as_u16()
    };
    for n in &nodes {
        assert_eq!(ask(n, "wrong").await, 401);
        // Nor for who asks as another node would, and isn't one.
        let url = format!("{}/internal/streams/{}/topics/none/record", n.http, stream.id);
        assert_eq!(reqwest::Client::new().post(url).body("x").send().await.unwrap().status().as_u16(), 401);
    }
    assert!(!nodes.iter().any(|n| serving(n, &stream.id)));
    assert_eq!(ask(&nodes[0], &secret).await, 404, "no such topic");
    assert!(nodes.iter().any(|n| serving(n, &stream.id)));

    // A node's own request gets there, from the stream's owner and from the other, and passed on by one that isn't its owner.
    let r = reqwest::Client::new().post(format!("{}/v1/streams/{}/topics", nodes[0].http, stream.id)).json(&serde_json::json!({ "name": "events" })).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    for n in &nodes {
        n.broker.refresh_streams().unwrap();
        let stream = n.broker.stream(&stream.id).unwrap();
        let topic = stream.topic("events").unwrap();
        stream_broker::http::produce_one(&n.broker, &stream, &topic, None, Bytes::from_static(b"x"), Vec::new(), T).await.unwrap();
        let path = format!("/internal/streams/{}/topics/events/record", stream.id);
        let signed = n.cluster.sign(&reqwest::Method::POST, &path);
        let one = serde_json::json!({ "key": null, "value": "eA==", "headers": [], "timeout_ms": 10_000 });
        let r = reqwest::Client::new().post(format!("{}{path}", n.http)).headers(signed).json(&one).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 204);
    }
}

// ── what a log's end and the catalog say of each other ──

/// The aborted transactions the catalog has of `topic`'s only partition: `(first, last)`.
fn aborted(n: &TestNode, stream: &str, topic: &str) -> Vec<(i64, i64)> {
    let t = n.broker.store.topics_of(stream).unwrap().into_iter().find(|t| t.name == topic).unwrap();
    n.broker.store.aborted(&t.id, 0).unwrap().iter().map(|a| (a.first_offset, a.last_offset)).collect()
}

type Opened = (Arc<stream_broker::broker::Stream>, Arc<stream_broker::broker::Topic>, Arc<stream_broker::broker::Partition>, Arc<stream_log::Log>);

fn opened(n: &TestNode, stream: &str, topic: &str) -> Opened {
    let s = n.broker.stream(stream).unwrap();
    let t = s.topic(topic).unwrap();
    let p = t.partition(0).unwrap();
    let log = n.broker.log(&t, &p).unwrap();
    (s, t, p, log)
}

/// A transaction with one record, which is stored, and its end begun: five records of others and its
/// marker are after it, and the catalog has its range, but the write-ahead log doesn't have them yet.
async fn ending_unstored(owner: &TestNode, via: &TestNode, id: &str) -> JoinHandle<BaseProducer> {
    create_topic(via, "out", serde_json::json!({})).await;
    let addr = via.kafka.clone();
    let tx = blocking(move || {
        let tx: BaseProducer = client(&addr).set("transactional.id", "ends").set("linger.ms", "2").create().unwrap();
        tx.init_transactions(T).unwrap();
        tx.begin_transaction().unwrap();
        tx.send(BaseRecord::to("out").key("k").payload("100")).map_err(|(e, _)| e).unwrap();
        tx.flush(T).unwrap();
        tx
    })
    .await;
    uploaded(owner, id, "out", 0).await;
    let (_, _, _, log) = opened(owner, id, "out");
    for i in 0..5 {
        let one = batch::build(&[NewRecord { value: Some(Bytes::from(i.to_string())), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
        log.append(&[one], stream_log::AppendOptions::at(stream_broker::ids::now_ms())).unwrap();
    }
    let ending = tokio::task::spawn_blocking(move || {
        tx.abort_transaction(T).unwrap();
        tx
    });
    eventually("the transaction's range", T, || !aborted(owner, id, "out").is_empty()).await;
    assert_eq!((aborted(owner, id, "out"), log.high_watermark()), (vec![(0, 6)], 1), "none of it is stored");
    ending
}

/// The owner dies there. The next one's log is shorter, and the marker is written again, lower: that's
/// where the transaction ends, and the same producer's next one is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn an_aborted_transaction_ends_where_its_marker_is() {
    let mut f = Fleet::new(Kind::Memory, "marker-again").unwrap();
    f.linger = Duration::from_secs(2);
    let nodes = f.nodes(&["a", "b", "c"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let ending = ending_unstored(owner, via, &id).await;
    owner.broker.halt().await;
    f.kill(owner);
    eventually("a takeover", T, || nodes.iter().any(|n| n.id != owner.id && serving(n, &id))).await;
    let tx = ending.await.unwrap();
    let addr = via.kafka.clone();
    let read = blocking(move || {
        tx.begin_transaction().unwrap();
        tx.send(BaseRecord::to("out").key("k").payload("7")).map_err(|(e, _)| e).unwrap();
        tx.commit_transaction(T).unwrap();
        // (A reader that comes after the marker is told of every range that reaches so far.)
        let c = consumer(&addr);
        let mut tpl = rdkafka::TopicPartitionList::new();
        tpl.add_partition_offset("out", 0, rdkafka::Offset::Offset(2)).unwrap();
        c.assign(&tpl).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if let Some(Ok(m)) = c.poll(Duration::from_millis(100)) {
                return Some(String::from_utf8(m.payload().unwrap().to_vec()).unwrap());
            }
        }
        None
    })
    .await;
    let now = nodes.iter().find(|n| n.id != owner.id && serving(n, &id)).unwrap();
    assert_eq!((read.as_deref(), aborted(now, &id, "out")), (Some("7"), vec![(0, 1)]));
}

/// A branch taken there ends before the marker. What was aborted stays so in it, whoever takes it over,
/// also if its range goes past its end, as branches had it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_branch_keeps_what_its_parent_aborted() {
    let mut f = Fleet::new(Kind::Memory, "branch-aborted").unwrap();
    f.linger = Duration::from_secs(2);
    let nodes = f.nodes(&["a", "b"]).await;
    let (owner, via) = owner_and_other(&nodes);
    let id = stream_id(owner);
    let ending = ending_unstored(owner, via, &id).await;
    let parent = owner.broker.stream(&id).unwrap();
    let (one, _, _) = owner.broker.branch_stream(&parent, "one").await.unwrap();
    let (two, _, _) = owner.broker.branch_stream(&parent, "two").await.unwrap();
    assert_eq!(aborted(owner, &one.id, "out"), [(0, 1)]);
    let (db, topic) = (f.db.clone(), owner.broker.store.topics_of(&two.id).unwrap()[0].id.to_string());
    blocking(move || db.write(|c| -> code_sql::Result<()> { c.execute("UPDATE aborted_txns SET last = 6 WHERE topic_id = ?1", [&topic]).map(drop) }).unwrap()).await;
    for b in [&one.id, &two.id] {
        assert_eq!(http_records(&via.http, b, "out").await, [], "{b}");
        let r = reqwest::Client::new().post(format!("{}/v1/streams/{b}/topics/out/records", via.http)).json(&serde_json::json!({ "value": "1" })).send().await.unwrap();
        assert!(r.status().is_success());
        assert_eq!(http_records(&via.http, b, "out").await, [(1, "1".to_string())], "{b}");
        assert_eq!(aborted(via, b, "out"), [(0, 1)], "{b}");
    }
    ending.await.unwrap();
    assert_eq!(aborted(owner, &id, "out"), [(0, 6)], "the parent's marker got there");
}

/// The catalog refuses a compaction, or takes it and the answer is lost. Whatever the passes after it do,
/// it has every offset once, and the next owner reads what there is.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_compaction_counts_once_the_catalog_has_it() {
    for lost in [false, true] {
        let mut f = Fleet::new(Kind::Memory, "compaction-refused").unwrap();
        f.clean_interval_ms = 3_600_000;
        let a = f.nodes(&["a"]).await.remove(0);
        let id = stream_id(&a);
        create_topic(&a, "state", serde_json::json!({ "cleanup.policy": "compact", "segment.bytes": "1024", "min.cleanable.dirty.ratio": "0", "min.compaction.lag.ms": "0" })).await;
        for i in 0..4 {
            append(&a, "state", &[(&format!("k{i}"), Some(&i.to_string()))]).await;
            uploaded(&a, &id, "state", i).await;
        }
        next_tenure(&a, &id).await;
        let (s, t, p, log) = opened(&a, &id, "state");
        let sql = |q: &'static str| {
            let db = f.db.clone();
            blocking(move || db.write(|c| -> code_sql::Result<()> { c.execute(q, ()).map(drop) }).unwrap())
        };
        let pg = f.db.backend() == code_sql::Backend::Postgres;
        if pg {
            sql("CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''refused''; END'").await;
            sql("CREATE TRIGGER refuse BEFORE INSERT ON chunks FOR EACH ROW WHEN (NEW.key LIKE '%.c%') EXECUTE FUNCTION refuse()").await;
        } else {
            sql("CREATE TRIGGER refuse BEFORE INSERT ON chunks WHEN NEW.key LIKE '%.c%' BEGIN SELECT RAISE(ABORT, 'refused'); END").await;
        }
        let was = chunks(&a, &id, "state");
        assert!(a.broker.compact_partition(&s, &t, &p, &log).await.is_err());
        sql(if pg { "DROP TRIGGER refuse ON chunks" } else { "DROP TRIGGER refuse" }).await;
        assert_eq!(chunks(&a, &id, "state"), was);
        let all = a.broker.objects.list(&format!("streams/{id}/")).await.unwrap();
        let (first, bytes) = all.into_iter().find(|(k, _)| k.contains(".c")).expect("the compacted chunk");
        if lost {
            let key = first.clone();
            let (db, topic) = (f.db.clone(), t.id.to_string());
            blocking(move || {
                db.write(|c| -> code_sql::Result<()> {
                    c.execute("DELETE FROM chunks WHERE topic_id = ?1 AND first < 4", [&topic])?;
                    c.execute("INSERT INTO chunks (topic_id, partition, first, last, max_ts, bytes, key, created_at) VALUES (?1, 0, 0, 3, 1, ?2, ?3, 1)", code_sql::params![topic, bytes as i64, key]).map(drop)
                })
                .unwrap()
            })
            .await;
        }
        // (Each fills a segment: the one before it can be compacted.)
        let big = |n: usize| format!("{n:01000}");
        for i in 4..7 {
            append(&a, "state", &[(&format!("k{i}"), Some(&big(i)))]).await;
            uploaded(&a, &id, "state", i as i64).await;
        }
        let mut passes = 0;
        for _ in 0..3 {
            passes += usize::from(a.broker.compact_partition(&s, &t, &p, &log).await.unwrap().is_some());
        }
        assert!(passes > 0, "lost: {lost}");
        let now = chunks(&a, &id, "state");
        assert!(now[0].first == 0 && now.windows(2).all(|w| w[1].first == w[0].last + 1) && now.last().unwrap().last == 6, "lost: {lost}: {now:?}");
        assert_eq!(log.chunks(), now, "lost: {lost}");
        let there = a.broker.objects.list(&format!("streams/{id}/")).await.unwrap();
        assert!(there.iter().any(|(k, _)| *k == first) == lost, "lost: {lost}: an object nobody has stays");
        let b = replace(&f, a, "b", &id).await;
        assert_eq!(append(&b, "state", &[("k7", Some("7"))]).await, 7);
        assert_eq!(consume(&b, "state", 8).await, (0..8).collect::<Vec<_>>(), "lost: {lost}");
    }
}


// ── a connection that the server ends ──

/// How a client is connected.
#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    Itself,
    /// The stream's owner isn't the node it came to.
    AnotherNode,
    Tls,
}

async fn connected(by: By, owner: &TestNode, other: &TestNode) -> Box<dyn Io> {
    let plain = async |n: &TestNode| tokio::net::TcpStream::connect(&n.kafka).await.unwrap();
    match by {
        By::Itself => Box::new(plain(owner).await),
        By::AnotherNode => Box::new(plain(other).await),
        By::Tls => {
            use tokio_rustls::rustls::{ClientConfig, RootCertStore};
            let ck = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
            let key = stream_broker::tls::load_key(ck.signing_key.serialize_pem().as_bytes()).unwrap();
            let tls = stream_broker::tls::acceptor_from(vec![ck.cert.der().clone()], key).unwrap();
            let ((near, far), b) = (sockets().await, owner.broker.clone());
            let peer = far.peer_addr().unwrap();
            tokio::spawn(async move { server::serve_connection(b, tls.accept(far).await.unwrap(), peer, true, None).await });
            let mut roots = RootCertStore::empty();
            roots.add(ck.cert.der().clone()).unwrap();
            let cfg = ClientConfig::builder_with_provider(roll_tls::provider(tokio_rustls::rustls::crypto::ring::default_provider)).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
            Box::new(tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect("localhost".try_into().unwrap(), near).await.unwrap())
        }
    }
}

/// The stream moves while a client has a large answer to take, and a produce's behind it. It asks on meanwhile, and has both
/// answers, and then the connection's end.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_client_that_asks_on_has_its_answers_when_the_stream_moves() {
    for by in [By::Itself, By::AnotherNode, By::Tls] {
        let mut f = Fleet::new(Kind::Memory, "asks-on").unwrap();
        f.handoff_timeout = Some(T);
        let nodes = f.nodes(&["a", "b"]).await;
        let (owner, other) = owner_and_other(&nodes);
        create_topic(other, "large", serde_json::json!({})).await;
        let id = stream_id(owner);
        let one = |bytes: usize| batch::build(&[NewRecord { value: Some(vec![b'x'; bytes].into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
        let mut c = Conn::connect(&owner.kafka).await;
        for _ in 0..24 {
            assert_eq!(produce(&mut c, "large", one(900 << 10), T).await, Some(0));
        }
        let (near, far) = tokio::io::duplex(64 << 10);
        let node = connected(by, owner, other).await;
        let took = Arc::new(AtomicUsize::new(0));
        let all = took.clone();
        tokio::spawn(async move {
            let ((mut from, mut to), (mut answers, mut on)) = (tokio::io::split(far), tokio::io::split(node));
            tokio::spawn(async move {
                let asks = tokio::io::copy(&mut from, &mut on);
                let _ = tokio::time::timeout(Duration::from_secs(3), asks).await;
                let _ = on.write_all(&[0, 0, 0, 20, 0, 3, 0, 9]).await;
                let _ = on.flush().await;
                std::future::pending::<()>().await
            });
            let mut b = vec![0; 512 << 10];
            while let Ok(n @ 1..) = answers.read(&mut b).await {
                all.fetch_add(n, Ordering::SeqCst);
                to.write_all(&b[..n]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(n as u64 * 150 / (512 << 10))).await;
            }
            let _ = to.shutdown().await;
        });
        let mut slow = Conn::over(Box::new(near));
        let most = fetch_request::FetchPartition::default().with_partition_max_bytes(32 << 20).with_current_leader_epoch(-1).with_last_fetched_epoch(-1);
        let most = fetch_request::FetchTopic::default().with_topic(TopicName(StrBytes::from_static_str("large"))).with_partitions(vec![most]);
        slow.send(12, &FetchRequest::default().with_replica_id(BrokerId(-1)).with_max_wait_ms(100).with_min_bytes(1).with_max_bytes(32 << 20).with_session_epoch(-1).with_topics(vec![most])).await;
        let t = TopicProduceData::default().with_name(TopicName(StrBytes::from_static_str("large"))).with_partition_data(vec![PartitionProduceData::default().with_records(Some(one(1)))]);
        let last = slow.send(9, &ProduceRequest::default().with_acks(-1).with_timeout_ms(20_000).with_topic_data(vec![t])).await;
        let end = || owner.broker.find_stream("test")?.topic("large")?.partition(0)?.loaded().map(|log| log.log_end());
        eventually("its record", T, || end() == Some(25)).await;
        assert!(owner.cluster.handoff(&fleet::key(&id)));
        let mut heard = 0;
        while let Some(frame) = slow.recv_frame().await {
            heard = i32::from_be_bytes(frame[..4].try_into().unwrap());
        }
        assert_eq!(heard, last, "{by:?}: after {} bytes", took.load(Ordering::SeqCst));
    }
}

/// A producer without idempotence has many requests on their way when the stream moves: what is stored has its answer, and what has none
/// isn't stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn what_a_producer_has_no_answer_for_isnt_stored() {
    for by in [By::Itself, By::AnotherNode, By::Tls] {
        let mut f = Fleet::new(Kind::Memory, "on-their-way").unwrap();
        f.handoff_timeout = Some(T);
        let nodes = f.nodes(&["a", "b"]).await;
        let (owner, other) = owner_and_other(&nodes);
        create_topic(other, "steady", serde_json::json!({})).await;
        let id = stream_id(owner);
        // (An owner says for a moment yet that it serves the stream when it's the next one's.)
        let tenure = |n: &TestNode| match n.broker.stream(&id)?.tenure.serving() {
            fleet::Serving::Yes { generation, .. } => Some(generation),
            _ => None,
        };
        let mut had = None;
        for round in 0..3 {
            let now = nodes.iter().find(|n| tenure(n) > had).unwrap();
            had = tenure(now);
            let end = |n: &TestNode| n.broker.log(&n.broker.stream(&id).unwrap().topic("steady").unwrap(), &n.broker.stream(&id).unwrap().topic("steady").unwrap().partition(0).unwrap()).unwrap().log_end();
            let before = end(now);
            let (mut answers, mut asks) = tokio::io::split(connected(by, now, nodes.iter().find(|n| n.id != now.id).unwrap()).await);
            let asking = tokio::spawn(async move {
                let one = batch::build(&[NewRecord { value: Some(vec![b'x'; 20 << 10].into()), ..Default::default() }], BatchOptions::default(), stream_broker::ids::now_ms());
                let (near, mut far) = tokio::io::duplex(1 << 20);
                let mut c = Conn::over(Box::new(near));
                let mut b = vec![0; 1 << 20];
                loop {
                    let t = TopicProduceData::default().with_name(TopicName(StrBytes::from_static_str("steady"))).with_partition_data(vec![PartitionProduceData::default().with_records(Some(one.clone()))]);
                    c.send(9, &ProduceRequest::default().with_acks(-1).with_timeout_ms(20_000).with_topic_data(vec![t])).await;
                    let n = far.read(&mut b).await.unwrap();
                    if asks.write_all(&b[..n]).await.is_err() || asks.flush().await.is_err() {
                        return;
                    }
                }
            });
            let hears = async {
                let (mut heard, mut all) = (0, Vec::new());
                let mut b = vec![0; 64 << 10];
                while let Ok(n @ 1..) = answers.read(&mut b).await {
                    all.extend_from_slice(&b[..n]);
                    while all.len() >= 4 && all.len() >= 4 + u32::from_be_bytes(all[..4].try_into().unwrap()) as usize {
                        all.drain(..4 + u32::from_be_bytes(all[..4].try_into().unwrap()) as usize);
                        heard += 1;
                    }
                }
                heard
            };
            let moves = async {
                // (Until it's served it would only wait for the next owner.)
                eventually("its connection", T, || now.broker.stream(&id).is_some_and(|s| s.tenure.active() > 0)).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(now.cluster.handoff(&fleet::key(&id)));
            };
            let (heard, ()) = tokio::join!(hears, moves);
            asking.abort();
            eventually("the next owner", T, || nodes.iter().any(|n| tenure(n) > had)).await;
            let stored = end(nodes.iter().find(|n| tenure(n) > had).unwrap()) - before;
            assert!(heard > 0 && heard == stored, "{by:?}, round {round}: {heard} answers, {stored} stored");
        }
    }
}
