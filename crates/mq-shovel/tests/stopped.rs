//! Links that met a message they don't take stay stopped: when they start again, and on every node.

mod common;

use async_trait::async_trait;
use common::until;
use mq_core::log::MemStore;
use mq_core::meta::{self, Change, MemMeta, MetaStore, kind};
use mq_core::policy::Policy;
use mq_core::{Broker, BrokerConfig};
use mq_shovel::Shovels;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The metadata that nodes share. While `fails` is set no stop can be written.
struct Shared {
    all: Arc<MemMeta>,
    fails: AtomicBool,
}

#[async_trait]
impl MetaStore for Shared {
    async fn write_of(&self, of: &mq_core::meta::Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<mq_core::meta::Wrote> {
        self.all.write_of(of, kind, key, value, expected).await
    }
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        self.all.get(kind, key).await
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
        anyhow::ensure!(!(kind == kind::HELD_LINK && self.fails.load(SeqCst)), "the metadata doesn't answer");
        self.all.cas(kind, key, expected, value).await
    }
    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        self.all.get_versioned(kind, key).await
    }
    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        self.all.changes_since(version).await
    }
    fn describe(&self) -> String {
        "shared".into()
    }
}

struct Node {
    broker: Arc<Broker>,
    shovels: Arc<Shovels>,
    follows: tokio::task::JoinHandle<()>,
}

impl Node {
    async fn start(name: &str, meta: &Arc<Shared>) -> Node {
        let _ = tracing_subscriber::fmt().with_env_filter("mq_shovel=info,mq_core=warn").with_test_writer().try_init();
        let config = BrokerConfig { cluster_name: "c".into(), node_name: format!("rabbit@{name}"), ..Default::default() };
        let broker = Broker::start(config, meta.clone(), MemStore::new()).await.unwrap();
        let shovels = Shovels::start(broker.clone());
        let (b, m) = (broker.clone(), meta.clone());
        let (_, mut from) = m.changes_since(i64::MAX).await.unwrap();
        // As a node of a cluster does.
        let follows = tokio::spawn(async move {
            loop {
                let (changes, latest) = m.changes_since(from).await.unwrap();
                for c in changes {
                    b.apply_change(&c.kind, &c.key).await.unwrap();
                }
                from = from.max(latest);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        Node { broker, shovels, follows }
    }

    async fn stop(self) {
        self.shovels.stop();
        self.follows.abort();
        self.broker.stop().await;
    }

    fn link(&self) -> Value {
        self.shovels.status().into_iter().chain(self.shovels.federation_status()).next().unwrap_or_default()
    }

    fn is_stopped(&self) -> bool {
        let l = self.link();
        let why = l["reason"].as_str().or(l["error"].as_str()).unwrap_or_default();
        (l["state"] == "terminated" || l["status"] == "error") && why.contains("has a message of 17825792 bytes")
    }

    fn runs(&self) -> bool {
        let l = self.link();
        l["state"] == "running" || l["status"] == "running"
    }

    fn got(&self) -> usize {
        self.broker.vhost("/").and_then(|v| v.queue("here")).map_or(0, |q| q.shared.messages() as usize)
    }
}

fn frame(kind: u8, ch: u16, p: &[u8]) -> Vec<u8> {
    [&[kind][..], &ch.to_be_bytes(), &(p.len() as u32).to_be_bytes(), p, &[0xce]].concat()
}

fn method(ch: u16, class: u16, id: u16, args: &[u8]) -> Vec<u8> {
    frame(1, ch, &[&class.to_be_bytes()[..], &id.to_be_bytes(), args].concat())
}

/// A message of so many bytes, of which none is sent if it's more than one frame.
fn message(ch: u16, tag: u64, size: u64) -> Vec<u8> {
    let d = method(ch, 60, 60, &[b"\x01c", &tag.to_be_bytes()[..], b"\0\0\x01q"].concat());
    let h = frame(2, ch, &[&[0, 60, 0, 0][..], &size.to_be_bytes(), &[0, 0]].concat());
    [d, h, if size < 1000 { frame(3, ch, &vec![7; size as usize]) } else { vec![] }].concat()
}

/// A source that counts who consumes from it, who is connected and what is acknowledged.
#[derive(Default)]
struct Source {
    tries: AtomicUsize,
    connected: AtomicUsize,
    acks: AtomicUsize,
    /// How many consumers more get the message that no link takes. The others get small ones, one after the other.
    large: AtomicUsize,
    /// The large one comes now, to who consumes already.
    now: tokio::sync::Notify,
}

impl Source {
    async fn start(large: usize) -> (Arc<Source>, String) {
        let me = Arc::new(Source { large: large.into(), ..Default::default() });
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("amqp://guest:secret@{}/%2f", l.local_addr().unwrap());
        let its = me.clone();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let its = its.clone();
                tokio::spawn(async move {
                    its.connected.fetch_add(1, SeqCst);
                    let _ = its.serve(s).await;
                    its.connected.fetch_sub(1, SeqCst);
                });
            }
        });
        (me, uri)
    }

    async fn serve(self: &Arc<Self>, s: TcpStream) -> std::io::Result<()> {
        let (mut r, w) = s.into_split();
        let w = Arc::new(tokio::sync::Mutex::new(w));
        r.read_exact(&mut [0u8; 8]).await?;
        w.lock().await.write_all(&method(0, 10, 10, b"\0\x09\0\0\0\0\0\0\0\x05PLAIN\0\0\0\x05en_US")).await?;
        let mut sends = tokio::task::JoinSet::new();
        loop {
            let mut h = [0u8; 7];
            r.read_exact(&mut h).await?;
            let ch = u16::from_be_bytes([h[1], h[2]]);
            let mut p = vec![0u8; u32::from_be_bytes(h[3..7].try_into().unwrap()) as usize + 1];
            r.read_exact(&mut p).await?;
            if h[0] != 1 {
                continue;
            }
            let answer = match (u16::from_be_bytes([p[0], p[1]]), u16::from_be_bytes([p[2], p[3]])) {
                (10, 11) => method(0, 10, 30, &[0, 0, 0, 2, 0, 0, 0, 60]),
                (10, 40) => method(0, 10, 41, &[0]),
                (10, 50) => method(0, 10, 51, &[]),
                (20, 10) => method(ch, 20, 11, &[0; 4]),
                (20, 40) => method(ch, 20, 41, &[]),
                (50, 10) => method(ch, 50, 11, b"\x01q\0\0\0\0\0\0\0\0"),
                (40 | 50, id @ (10 | 20 | 30 | 40 | 50)) => method(ch, u16::from_be_bytes([p[0], p[1]]), if id == 40 { 51 } else { id + 1 }, &[]),
                (60, 10) => method(ch, 60, 11, &[]),
                (60, 30) => {
                    sends.shutdown().await;
                    method(ch, 60, 31, b"\x01c")
                }
                (60, 80) => {
                    self.acks.fetch_add(1, SeqCst);
                    continue;
                }
                (60, 20) => {
                    self.tries.fetch_add(1, SeqCst);
                    let is_large = self.large.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
                    let (w, its) = (w.clone(), self.clone());
                    sends.spawn(async move {
                        let _ = w.lock().await.write_all(&method(ch, 60, 21, b"\x01c")).await;
                        for tag in 1..=2000 {
                            let now = tokio::time::timeout(Duration::ZERO, its.now.notified()).await.is_ok();
                            let size = if now || is_large && tag == 3 { 17 << 20 } else { 10 };
                            let _ = w.lock().await.write_all(&message(ch, tag, size)).await;
                            if size > 10 {
                                return;
                            }
                            tokio::time::sleep(Duration::from_millis(if is_large { 0 } else { 5 })).await;
                        }
                    });
                    continue;
                }
                _ => continue,
            };
            w.lock().await.write_all(&answer).await?;
        }
    }

    fn tries(&self) -> usize {
        self.tries.load(SeqCst)
    }
}

const ALWAYS: usize = 1_000_000;

fn shared() -> Arc<Shared> {
    Arc::new(Shared { all: MemMeta::new(), fails: AtomicBool::new(false) })
}

fn shovel(uri: &str) -> Value {
    json!({ "src-uri": uri, "src-queue": "q", "dest-uri": "amqp://", "dest-queue": "here", "reconnect-delay": 0.1 })
}

/// Whether it stays as it is for a while.
async fn stays(what: impl Fn() -> bool) -> bool {
    for _ in 0..30 {
        if !what() {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

async fn stops(m: &Shared) -> Vec<Value> {
    m.list(kind::HELD_LINK).await.unwrap().into_iter().map(|(_, v)| v).collect()
}

#[tokio::test]
async fn a_definition_put_again_has_a_new_version() {
    let dir = tempfile::tempdir().unwrap();
    let all: [Arc<dyn MetaStore>; 2] = [MemMeta::new(), meta::SqliteMeta::open(&dir.path().join("meta.db")).unwrap()];
    for m in all {
        let mut last = 0;
        for round in 0..3 {
            m.put(kind::PARAMETER, "k", &json!(1)).await.unwrap();
            let (_, v) = m.get_versioned(kind::PARAMETER, "k").await.unwrap().unwrap();
            assert!(v > last, "{round}");
            last = v;
        }
        m.delete(kind::PARAMETER, "k").await.unwrap();
        m.put(kind::PARAMETER, "k", &json!(1)).await.unwrap();
        assert!(m.get_versioned(kind::PARAMETER, "k").await.unwrap().unwrap().1 > last);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_shovel_stays_stopped_when_its_node_starts_again() {
    let (m, (src, uri)) = (shared(), Source::start(ALWAYS).await);
    let a = Node::start("a", &m).await;
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "it stops", async || a.is_stopped()).await;
    until(10, "it's gone from the source", async || src.connected.load(SeqCst) == 0).await;
    assert_eq!((src.tries(), a.got(), src.acks.load(SeqCst)), (1, 2, 2));
    let (before, all) = (a.link(), stops(&m).await);
    assert!(all.len() == 1 && all[0]["bytes"] == 17825792 && all[0]["limit"] == 16777216 && all[0]["queue"] == "q", "{all:?}");
    assert!(!all[0].to_string().contains("secret") && !all[0].to_string().contains("127.0.0.1"));
    a.stop().await;

    let a = Node::start("a", &m).await;
    until(10, "it knows", async || a.is_stopped()).await;
    assert!(stays(|| a.is_stopped() && src.tries() == 1 && src.connected.load(SeqCst) == 0).await);
    assert_eq!((&a.link()["reason"], &a.link()["timestamp"]), (&before["reason"], &before["timestamp"]));

    // Put again it tries again, once.
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "it tries", async || src.tries() == 2 && a.is_stopped()).await;
    assert!(stays(|| a.is_stopped() && src.tries() == 2).await);
    // Restarted, too.
    assert!(a.shovels.restart("/", "s"));
    until(10, "it tries", async || src.tries() == 3 && a.is_stopped()).await;
    assert!(stays(|| a.is_stopped() && src.tries() == 3).await);
    // And with the message taken out it runs.
    src.large.store(0, SeqCst);
    assert!(a.shovels.restart("/", "s"));
    until(10, "it runs", async || a.runs() && a.got() > 20).await;
    assert_eq!(src.tries(), 4);
    a.broker.delete_parameter("shovel", &a.broker.of("/").unwrap(), "s").await.unwrap();
    until(10, "nothing is left of it", async || stops(&m).await.is_empty() && src.connected.load(SeqCst) == 0).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_stops_and_settles_what_is_on_its_way() {
    // One node meets it, the other gets small ones.
    let (m, (src, uri)) = (shared(), Source::start(0).await);
    let (a, b) = (Node::start("a", &m).await, Node::start("b", &m).await);
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "both run", async || a.runs() && b.runs() && b.got() > 5).await;
    a.stop().await;
    src.large.store(1, SeqCst);
    let a = Node::start("a", &m).await;
    until(10, "both stop", async || a.is_stopped() && b.is_stopped()).await;
    until(10, "nobody is connected", async || src.connected.load(SeqCst) == 0).await;
    assert_eq!(src.tries(), 3);
    assert_eq!(stops(&m).await.len(), 1);
    assert!(stays(|| a.is_stopped() && b.is_stopped() && src.tries() == 3).await);
    let had = b.got();

    // Started again on one of them, both run.
    assert!(b.shovels.restart("/", "s"));
    until(10, "both run", async || a.runs() && b.runs() && b.got() > had).await;
    assert_eq!(src.tries(), 5);
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_arrives_is_acknowledged_when_another_node_stops() {
    let (m, (src, uri)) = (shared(), Source::start(0).await);
    let b = Node::start("b", &m).await;
    b.broker.put_parameter("shovel", &b.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "it runs", async || b.got() > 20).await;
    let (def, version) = m.get_versioned(kind::PARAMETER, &meta::key(&["shovel", "/", "s"])).await.unwrap().unwrap();
    // What another node writes that met the message, for this definition and for one before it.
    let (m2, (_other, uri2)) = (shared(), Source::start(ALWAYS).await);
    let c = Node::start("c", &m2).await;
    c.broker.put_parameter("shovel", &c.broker.of("/").unwrap(), "s", shovel(&uri2)).await.unwrap();
    until(10, "it stops", async || stops(&m2).await.len() == 1).await;
    let mut stop = stops(&m2).await.remove(0);
    stop["def"] = json!(format!("{:016x}", def.to_string().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))));
    let key = meta::key(&["/", "shovel", "s"]);
    stop["version"] = json!(version - 1);
    m.put(kind::HELD_LINK, &key, &stop).await.unwrap();
    assert!(stays(|| b.runs() && src.tries() == 1).await, "one of an older definition does nothing");
    stop["version"] = json!(version);
    m.put(kind::HELD_LINK, &key, &stop).await.unwrap();
    until(10, "it stops", async || b.is_stopped() && src.connected.load(SeqCst) == 0).await;
    assert_eq!(b.got(), src.acks.load(SeqCst), "each once");

    // An older one is taken away by who starts.
    stop["version"] = json!(version - 1);
    m.put(kind::HELD_LINK, &key, &stop).await.unwrap();
    b.stop().await;
    let b = Node::start("b", &m).await;
    until(10, "it runs", async || b.runs() && stops(&m).await.is_empty()).await;
    b.stop().await;
    c.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_cant_be_written_holds_here_and_is_written_later() {
    let (m, (src, uri)) = (shared(), Source::start(ALWAYS).await);
    m.fails.store(true, SeqCst);
    let a = Node::start("a", &m).await;
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "it stops", async || a.is_stopped() && src.connected.load(SeqCst) == 0).await;
    // Hearing of the definition again doesn't start it either.
    a.broker.emit(mq_core::broker::Event::ParameterChanged { component: "shovel".into(), vhost: "/".into(), name: "s".into() });
    assert!(stays(|| a.is_stopped() && src.tries() == 1).await);
    assert!(stops(&m).await.is_empty());
    m.fails.store(false, SeqCst);
    until(10, "it's written", async || stops(&m).await.len() == 1).await;
    assert_eq!(src.tries(), 1);
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_federation_link_stays_stopped_until_its_upstream_or_its_policy_changes() {
    let (m, (src, uri)) = (shared(), Source::start(ALWAYS).await);
    let a = Node::start("a", &m).await;
    let vh = a.broker.vhost("/").unwrap();
    vh.declare_exchange("fed", "fanout", true, false, false, Default::default(), false).await.unwrap();
    let up = json!({ "uri": uri, "reconnect-delay": 1 });
    a.broker.put_parameter("federation-upstream", &a.broker.of("/").unwrap(), "up", up.clone()).await.unwrap();
    let policy = Policy { vhost: "/".into(), name: "f".into(), pattern: "^fed$".into(), apply_to: "exchanges".into(), definition: json!({ "federation-upstream-set": "all" }), priority: 0 };
    a.broker.put_policy(&a.broker.of("/").unwrap(), policy.clone(), false).await.unwrap();
    until(20, "it stops", async || a.is_stopped() && src.connected.load(SeqCst) == 0).await;
    assert_eq!((src.tries(), stops(&m).await.len()), (1, 1));
    a.stop().await;

    let a = Node::start("a", &m).await;
    until(20, "it knows", async || a.is_stopped()).await;
    assert!(stays(|| a.is_stopped() && src.tries() == 1).await);
    a.broker.put_parameter("federation-upstream", &a.broker.of("/").unwrap(), "up", up).await.unwrap();
    until(20, "it tries", async || src.tries() == 2 && a.is_stopped()).await;
    // Without its policy it's forgotten, with it it's a new one.
    a.broker.delete_policy(&a.broker.of("/").unwrap(), "f", false).await.unwrap();
    until(20, "it's gone", async || stops(&m).await.is_empty() && a.link().is_null()).await;
    a.broker.put_policy(&a.broker.of("/").unwrap(), policy, false).await.unwrap();
    until(20, "it tries", async || src.tries() == 3 && a.is_stopped()).await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_definition_put_again_while_its_link_runs_is_the_one_that_stops() {
    let (m, (src, uri)) = (shared(), Source::start(0).await);
    let a = Node::start("a", &m).await;
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    until(10, "it runs", async || a.got() > 5).await;
    a.broker.put_parameter("shovel", &a.broker.of("/").unwrap(), "s", shovel(&uri)).await.unwrap();
    assert!(stays(|| a.runs() && src.tries() == 1).await, "it just goes on");
    src.now.notify_one();
    until(10, "it stops", async || a.is_stopped() && src.connected.load(SeqCst) == 0).await;
    let (_, version) = m.get_versioned(kind::PARAMETER, &meta::key(&["shovel", "/", "s"])).await.unwrap().unwrap();
    assert_eq!(stops(&m).await[0]["version"], json!(version));
    a.stop().await;
    let a = Node::start("a", &m).await;
    until(10, "it knows", async || a.is_stopped()).await;
    assert!(stays(|| a.is_stopped() && src.tries() == 1).await, "not one try more");
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_starts_though_what_changed_isnt_its_own() {
    // The upstream's row is newer than what the node knew when it made the link, and a set covers what changed.
    let (m, (src, uri)) = (shared(), Source::start(0).await);
    let mut a = Node::start("a", &m).await;
    a.broker.vhost("/").unwrap().declare_exchange("fed", "fanout", true, false, false, Default::default(), false).await.unwrap();
    let up = |hops: u32| json!({ "uri": uri, "max-hops": hops, "reconnect-delay": 1 });
    a.broker.put_parameter("federation-upstream", &a.broker.of("/").unwrap(), "up", up(1)).await.unwrap();
    a.broker.put_parameter("federation-upstream-set", &a.broker.of("/").unwrap(), "set", json!([{ "upstream": "up", "max-hops": 3 }])).await.unwrap();
    // This node hears of the row a while after it was written.
    a.follows.abort();
    let _ = (&mut a.follows).await;
    m.put(kind::PARAMETER, &meta::key(&["federation-upstream", "/", "up"]), &up(2)).await.unwrap();
    let policy = Policy { vhost: "/".into(), name: "f".into(), pattern: "^fed$".into(), apply_to: "exchanges".into(), definition: json!({ "federation-upstream-set": "set" }), priority: 0 };
    a.broker.put_policy(&a.broker.of("/").unwrap(), policy, false).await.unwrap();
    assert!(stays(|| src.tries() == 0).await, "it waits until it knows");
    a.broker.apply_change(kind::PARAMETER, &meta::key(&["federation-upstream", "/", "up"])).await.unwrap();
    until(10, "it runs", async || a.runs() && src.tries() == 1).await;
    a.stop().await;
}
