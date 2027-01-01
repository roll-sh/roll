//! Nodes of roll mysql, each with a runtime of its own, that can die, stand still, hand over and leave: what `nodes.rs` and `going.rs`
//! test with.
#![allow(dead_code)] // each test binary uses its own part of it

use crate::bucket::{Bucket, Faults};
use crate::common::{Node, Shared};
use kv_store::StoreOptions;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Error};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_edge::splice::{Handlers, Signer, router};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};

pub const SECRET: &str = "mysql nodes test secret";
pub const MS: Duration = Duration::from_millis(1);
/// What statements and transactions get when their database moves: as on a real node, more than is
/// between a lease that ran out and its next holder.
pub const GRACE: Duration = Duration::from_millis(3000);

/// What all nodes share.
pub struct World {
    pub shared: Shared,
    pub leases: MemoryStore,
    pub bucket: Arc<Bucket>,
    /// How long a lease that is handed over waits for its database.
    pub waits: Duration,
    /// What statements and transactions get.
    pub grace: Duration,
}

pub struct Machine {
    /// Taken when it ends.
    pub runtime: Option<Runtime>,
    pub node: Arc<Node>,
    pub cluster: Arc<Cluster>,
    pub bucket: Arc<Bucket>,
}

impl World {
    pub fn new(name: &str, seed: u64, faults: Faults) -> Arc<World> {
        Arc::new(World { shared: Shared::new(name), leases: MemoryStore::new(), bucket: Bucket::new(seed, faults), waits: MS * 1500, grace: GRACE })
    }

    /// As with real nodes, where a lease waits for longer than statements and transactions may go on.
    pub fn patient(name: &str, seed: u64, faults: Faults) -> Arc<World> {
        Arc::new(World { waits: MS * 10_000, ..Arc::into_inner(World::new(name, seed, faults)).unwrap() })
    }

    pub async fn start(self: &Arc<Self>, name: &str) -> Machine {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (w, bucket) = (self.clone(), self.bucket.another());
        let (objects, node_name) = (bucket.objects(), name.to_string());
        let started = runtime.spawn(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (backend, mut cfg) = (Box::new(Memory::new(w.leases.clone())), ClusterConfig::for_tests(node_name.clone(), url, SECRET.as_bytes().to_vec()));
            cfg.handoff_timeout = w.waits;
            let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
            // Written out often, so that takeovers meet flushes and merges.
            let options = StoreOptions { memtable_bytes: 32 << 10, ..Default::default() };
            let node = w.shared.node_on(&node_name, Some(cluster.clone()), objects, options, w.grace).await;
            let handlers = Handlers::default();
            handlers.register_staying(mysql_control::cluster::PRODUCT, node.front.handler());
            let internal = mysql_control::api::router(node.mysql.clone())
                .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
                .merge(router(Signer::new(SECRET).unwrap(), handlers));
            tokio::spawn(async move { axum::serve(listener, internal).await });
            (Arc::new(node), cluster)
        });
        let (node, cluster) = started.await.unwrap();
        Machine { runtime: Some(runtime), node, cluster, bucket }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(r) = self.runtime.take() {
            r.shutdown_background();
        }
    }
}

impl Machine {
    /// Run `f` as this machine would.
    pub async fn run<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> T {
        self.runtime.as_ref().expect("it runs").spawn(f).await.unwrap()
    }

    /// A new database, made on this machine: its id and URL. (Object storage may refuse something.)
    pub async fn create(&self, name: &str) -> (String, String) {
        let (node, name) = (self.node.clone(), name.to_string());
        let made = async move {
            for _ in 0..5 {
                let (status, d) = node.call("POST", "/v1/mysql/databases", serde_json::json!({ "name": name })).await;
                if status.is_success() {
                    return (d["id"].as_str().unwrap().into(), d["user"]["url"].as_str().unwrap().into());
                }
            }
            panic!("a database can't be made");
        };
        self.run(made).await
    }

    pub fn has(&self, id: &str) -> bool {
        self.cluster.owns(&lease(id))
    }

    /// The process is gone, in the middle of whatever it did.
    pub fn die(self) {
        self.bucket.die();
        self.cluster.fault_kill();
    }

    /// The process is asked to stop.
    pub async fn leave(self) {
        let (node, cluster) = (self.node.clone(), self.cluster.clone());
        let left = self.run(async move {
            // As rolld's `stop`: the others know it until its clients are gone.
            let stay = cluster.stay();
            let clients = async {
                cluster.handed_over().await;
                node.front.shutdown().await;
                drop(stay);
            };
            tokio::join!(cluster.drain(MS * 20_000), clients);
            node.mysql.control.log.flush().await.unwrap();
        });
        timeout(MS * 30_000, left).await.expect("a node that is asked to stop does");
    }
}

pub fn lease(id: &str) -> String {
    format!("mysql:db:{id}")
}

/// Which of `all` has database `id`, once it's where it stays: made on one node, it may belong on
/// another.
pub async fn owner(all: &[Machine], id: &str) -> usize {
    let found = async {
        loop {
            let home = |m: &Machine| m.cluster.preferred(&lease(id)).is_some_and(|n| n.id == m.cluster.node_id());
            if let Some(n) = all.iter().position(|m| m.has(id) && home(m)) {
                return n;
            }
            sleep(MS * 10).await;
        }
    };
    timeout(MS * 10_000, found).await.expect("some node has it")
}

/// Run what a test begins with, until all of it is done: the machine may stand still, and object storage refuse
/// something. (So it must be fit to run twice.)
pub async fn set_up(m: &Machine, url: &str, all: &[&str]) {
    let began = Instant::now();
    loop {
        let r = async {
            let mut c = m.node.connect(url).await?;
            for sql in all {
                c.query_drop(*sql).await?;
            }
            Ok::<_, Error>(())
        };
        let Err(e) = r.await else { return };
        assert!(began.elapsed() < MS * 40_000, "{e}");
        sleep(MS * 50).await;
    }
}

pub async fn pair(name: &str) -> (Arc<World>, Vec<Machine>, String, String) {
    pair_in(World::new(name, 1, Faults { latency: MS * 5, ..Default::default() })).await
}

pub async fn patient_pair(name: &str) -> (Arc<World>, Vec<Machine>, String, String) {
    pair_in(World::patient(name, 1, Faults { latency: MS * 5, ..Default::default() })).await
}

pub async fn pair_in(w: Arc<World>) -> (Arc<World>, Vec<Machine>, String, String) {
    let all = vec![w.start("node-a").await, w.start("node-b").await];
    // (One that knows of no other takes every database for its own, and hands half of them over when it does.)
    let meet = async {
        while all.iter().any(|m| m.cluster.nodes().len() < all.len()) {
            sleep(MS * 10).await;
        }
    };
    timeout(MS * 15_000, meet).await.expect("they find each other");
    let (id, url) = all[0].create("d").await;
    set_up(&all[0], &url, &["CREATE TABLE IF NOT EXISTS t (a INT PRIMARY KEY)"]).await;
    (w, all, id, url)
}

pub async fn rows(c: &mut Conn) -> Vec<i64> {
    c.query("SELECT a FROM t ORDER BY a").await.unwrap()
}

/// What the nodes of this process log from [`listen`] on.
static SAID: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

struct Hears;

impl std::io::Write for Hears {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        SAID.lock().unwrap().extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn listen() {
    let _ = tracing_subscriber::fmt().with_max_level(tracing_subscriber::filter::LevelFilter::INFO).with_ansi(false).with_writer(|| Hears).try_init();
}

pub fn said_of(id: &str) -> String {
    String::from_utf8_lossy(&SAID.lock().unwrap()).lines().filter(|l| l.contains(id)).collect::<Vec<_>>().join("\n")
}
