//! roll postgres on several nodes in one process (`pg_control::cluster`): one object store, one
//! catalog and one lease store. Each node has its internal API (forwarded requests, the splice
//! hop) and a proxy. Runs with `ROLL_ENGINE_BIN`, a built `roll-engine`; skipped without.
//!
//! - requests, connections and cancel requests that reach any node run on the project's owner;
//! - a drained node hands its projects over with every acknowledged commit;
//! - so does one that died or lost its lease, and it can't write any more.

use pg_control::control::ControlError;
use pg_control::{Config, Control, SqlAs, api, reconciler};
use pg_control::cluster::Reached;
use pg_control::store::{Endpoint, EndpointState, Project};
use pg_proxy::{Proxy, ProxyConfig};
use pg_storage::StorageConfig;
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

const SECRET: &str = "postgres cluster test secret, 32 bytes";

/// What becomes of a node's next connections to others, first to last; then they get there.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    /// The other node is gone before it says anything, or while its compute starts.
    Lost,
    LostStarting,
    /// It's gone with its compute, which had the client's start.
    LostAfter,
    /// The two are of two versions: neither hears or says anything first.
    Old,
    /// It goes to this node: the one that had the project, as the first remembers it.
    To(usize),
}

/// A node's connections to others: who was called, and for what.
#[derive(Default)]
struct Hops {
    fates: Mutex<VecDeque<Fate>>,
    made: Mutex<Vec<(String, String)>>,
}

struct Node {
    hops: Arc<Hops>,
    control: Arc<Control>,
    cluster: Arc<Cluster>,
    api: String,
    proxy: SocketAddr,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

struct Fleet {
    nodes: Vec<Node>,
    root: PathBuf,
}

impl Drop for Fleet {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fleet {
    /// `None` without an engine to run.
    async fn new(name: &str, n: usize) -> Option<Fleet> {
        let Some(bin) = std::env::var_os("ROLL_ENGINE_BIN").map(PathBuf::from) else {
            eprintln!("skipped: set ROLL_ENGINE_BIN to a built roll-engine to run");
            return None;
        };
        let root = std::env::temp_dir().join(format!("roll-pg-cluster-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let leases = MemoryStore::new();
        let mut f = Fleet { nodes: Vec::new(), root };
        for i in 0..n {
            let node = f.node(&format!("n{i}"), &bin, &leases).await;
            f.nodes.push(node);
        }
        wait_for("the nodes to see each other", || async { f.nodes.iter().all(|x| x.cluster.nodes().len() == n) }).await;
        Some(f)
    }

    async fn node(&self, id: &str, bin: &std::path::Path, leases: &MemoryStore) -> Node {
        let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", api_listener.local_addr().unwrap());
        let mut cc = ClusterConfig::for_tests(id, api.clone(), SECRET.as_bytes());
        // Its computes stop in a handoff.
        cc.handoff_timeout = cc.handoff_timeout.max(Duration::from_secs(20));
        let backend = Box::new(Memory::new(leases.clone()));
        let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cc)).await.unwrap().unwrap();

        let mut config = Config::local(self.root.join(id));
        config.engine = Some(bin.to_path_buf());
        config.storage = StorageConfig::Local(self.root.join("objects"));
        // On Postgres each node has a connection alone, as on the fleet.
        config.database = Some(match std::env::var(code_sql::TEST_DATABASE_ENV) {
            Ok(url) if !url.is_empty() => {
                let schema = self.root.file_name().unwrap().to_str().unwrap().replace('-', "_");
                (code_sql::Target::Postgres { url, schema }, code_sql::PgOptions { max_connections: 1, ..Default::default() })
            }
            _ => (code_sql::Target::Sqlite(self.root.join("catalog.db")), Default::default()),
        });
        let control = Control::new(config).await.unwrap();
        let signer = roll_edge::splice::Signer::new(SECRET).unwrap();
        let s = signer.clone();
        let hops = Arc::new(Hops::default());
        let h = hops.clone();
        let known: Vec<String> = self.nodes.iter().map(|n| n.api.clone()).collect();
        control
            .join(
                cluster.clone(),
                Arc::new(move |mut to: pg_control::cluster::HopTo| {
                    let s = s.clone();
                    let fate = h.fates.lock().unwrap().pop_front();
                    if let Some(Fate::To(i)) = fate {
                        to.node = known[i].clone();
                    }
                    h.made.lock().unwrap().push((to.node.clone(), to.host.clone()));
                    Box::pin(async move {
                        let says: Option<&[u8]> = match fate {
                            Some(Fate::Lost) => Some(b""),
                            Some(Fate::LostStarting) => Some(b"H"),
                            Some(Fate::LostAfter) => Some(b"HG"),
                            Some(Fate::Old | Fate::To(_)) | None => None,
                        };
                        if let Some(says) = says {
                            let (near, mut far) = tokio::io::duplex(1 << 12);
                            tokio::spawn(async move {
                                pg_proxy::protocol::read_startup(&mut far).await.unwrap();
                                pg_proxy::protocol::write_all(&mut far, says).await.unwrap();
                            });
                            return Ok(Reached { io: Box::new(near), says: true });
                        }
                        let hop = roll_edge::splice::Hop { product: pg_control::cluster::PRODUCT.into(), tenant: to.host, client: to.client, sni: None, login: None, hops: 0 };
                        if fate == Some(Fate::Old) {
                            return Ok(Reached { io: Box::new(roll_edge::splice::connect(&to.node, &s, &hop).await?), says: false });
                        }
                        let (io, says) = roll_edge::splice::connect_asking(&to.node, &s, &hop).await?;
                        Ok(Reached { io: Box::new(io), says })
                    })
                }),
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let proxy = Arc::new(Proxy::new(api::proxy_router(control.clone()), ProxyConfig { listen: addr, default_endpoint: None }));
        let handlers = roll_edge::splice::Handlers::default();
        let p = proxy.clone();
        handlers.register_saying(
            pg_control::cluster::PRODUCT,
            Arc::new(move |io, hop, asks| {
                let p = p.clone();
                Box::pin(async move {
                    let _ = p.serve_spliced(io, hop.tenant, hop.client, asks).await;
                })
            }),
        );
        let router = api::router(control.clone())
            .merge(pg_control::cluster::internal_router(control.clone()))
            .merge(roll_edge::splice::router(signer, handlers))
            .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
        let tasks = vec![
            tokio::spawn(async move {
                let _ = axum::serve(api_listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
            }),
            tokio::spawn(async move {
                let _ = proxy.serve_listener(listener).await;
            }),
        ];
        Node { hops, control, cluster, api, proxy: addr, tasks }
    }

    async fn project(&self, at: usize) -> (Project, Endpoint) {
        let c = &self.nodes[at].control;
        let project = c.create_project("app", None).await.unwrap();
        let branch = c.branch_in(&project.id, "main").unwrap();
        let ep = c.store.endpoint_for_branch(&branch.id).unwrap().unwrap();
        (project, ep)
    }

    fn owner(&self, project: &str) -> Option<usize> {
        let key = pg_control::cluster::key(project);
        self.nodes.iter().position(|n| n.cluster.owns(&key))
    }

    async fn query(&self, at: usize, endpoint: &str, sql: &str) -> (u16, Value) {
        let url = format!("{}/v1/endpoints/{endpoint}/query", self.nodes[at].api);
        let r = reqwest::Client::new().post(url).json(&json!({ "sql": sql })).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
}

impl Node {
    async fn try_connect(&self, project: &Project, ep: &Endpoint) -> Result<Client, tokio_postgres::Error> {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host("127.0.0.1").port(self.proxy.port()).user("roll").password(&project.password).dbname("main").options(format!("endpoint={}", ep.id));
        let (client, conn) = cfg.connect(NoTls).await?;
        tokio::spawn(conn);
        Ok(client)
    }

    async fn connect(&self, project: &Project, ep: &Endpoint) -> Client {
        self.try_connect(project, ep).await.unwrap_or_else(|e| panic!("connecting through {}: {e:?}", self.cluster.node_id()))
    }
}

async fn wait_for<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < Duration::from_secs(60), "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn count(c: &Client) -> i64 {
    c.query_one("SELECT count(*) FROM t", &[]).await.unwrap().get(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_reaches_the_owner() {
    let Some(f) = Fleet::new("route", 3).await else { return };
    let (project, ep) = f.project(0).await;
    let c = f.nodes[0].connect(&project, &ep).await;
    c.batch_execute("CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1)").await.unwrap();
    let owner = f.owner(&project.id).expect("an owner");
    assert_eq!(owner, 0, "a new project starts where it was made");
    for (i, n) in f.nodes.iter().enumerate() {
        let c = n.connect(&project, &ep).await;
        c.execute("INSERT INTO t VALUES ($1)", &[&(i as i32 + 10)]).await.unwrap();
        let (status, answer) = f.query(i, &ep.id, "SELECT count(*) FROM t").await;
        assert_eq!((status, answer["results"][0]["rows"][0][0].as_str()), (200, Some((i + 2).to_string().as_str())), "{answer}");
        assert_eq!(n.control.driver.engine().unwrap().ports(&ep.id).is_some(), i == owner, "it runs on its owner only");
        // SQL another product of the node runs in process.
        let r = n.control.query(&ep.id, "SELECT count(*) FROM public.t", SqlAs::Internal).await.unwrap();
        assert_eq!(r[0].rows[0][0].as_deref(), Some((i + 2).to_string().as_str()));
        let e = n.control.query(&ep.id, "SELECT nothing", SqlAs::Internal).await.err().unwrap();
        assert!(matches!(&e, ControlError::Invalid(m) if m.starts_with("42703:")), "{e}");
        // Every node's loop leaves it alone but its owner's.
        reconciler::scale(&n.control, &mut Default::default()).await.unwrap();
    }
    assert_eq!(f.nodes[1].control.endpoint_or_404(&ep.id).unwrap().state, EndpointState::Running);
    // What nodes ask each other is for nobody else, whatever it says.
    let r = reqwest::Client::new().post(format!("{}/internal/postgres/sql", f.nodes[0].api)).body("x").send().await.unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // A cancel request comes in on a connection of its own, at any node: here, one that has
    // nothing to do with the query's.
    let token = c.cancel_token();
    let sleeper = tokio::spawn(async move { c.batch_execute("SELECT pg_sleep(30)").await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let elsewhere = tokio::net::TcpStream::connect(f.nodes[2].proxy).await.unwrap();
    token.cancel_query_raw(elsewhere, NoTls).await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(10), sleeper).await.expect("the cancel took effect").unwrap().unwrap_err();
    assert_eq!(e.code(), Some(&SqlState::QUERY_CANCELED));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drained_node_hands_its_projects_over() {
    let Some(f) = Fleet::new("drain", 2).await else { return };
    let (project, ep) = f.project(0).await;
    let c = f.nodes[0].connect(&project, &ep).await;
    c.batch_execute("CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t SELECT generate_series(1, 500)").await.unwrap();
    f.nodes[0].cluster.drain(Duration::from_secs(30)).await;
    assert!(f.nodes[0].control.driver.engine().unwrap().ports(&ep.id).is_none(), "its compute stopped first");
    let e = c.query("SELECT 1", &[]).await.unwrap_err();
    assert!(e.is_closed() || e.code() == Some(&SqlState::ADMIN_SHUTDOWN), "{e:?}");
    // Through the drained node too: it still serves what comes in.
    for n in &f.nodes {
        assert_eq!(count(&n.connect(&project, &ep).await).await, 500);
    }
    assert_eq!(f.owner(&project.id), Some(1));
}

/// A node remembers for a moment who had a project. Clients that it sends there while the project is another's already come to that one
/// without noticing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_follows_a_project_that_moved() {
    let Some(f) = Fleet::new("follows", 3).await else { return };
    let (project, ep) = f.project(0).await;
    let c = f.nodes[0].connect(&project, &ep).await;
    c.batch_execute("CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1)").await.unwrap();
    f.nodes[0].cluster.drain(Duration::from_secs(30)).await;
    assert_eq!(count(&f.nodes[1].connect(&project, &ep).await).await, 1);
    let owner = f.owner(&project.id).expect("an owner");
    let first = &f.nodes[3 - owner];
    first.hops.made.lock().unwrap().clear();
    first.hops.fates.lock().unwrap().extend([Fate::To(0); 10]);
    let begun = Instant::now();
    let starts = (0..10).map(|_| async { count(&first.connect(&project, &ep).await).await });
    assert_eq!(futures::future::join_all(starts).await, [1; 10]);
    assert!(begun.elapsed() < Duration::from_secs(5), "they waited {:?}", begun.elapsed());
    let to = |i: usize| first.hops.made.lock().unwrap().iter().filter(|(node, _)| *node == f.nodes[i].api).count();
    assert_eq!((to(0), to(owner)), (10, 10), "each asked the old one once");
}

/// A start whose node is gone before a compute had it goes to the owner after all. Not one that a compute may have had. And a cancel request
/// is passed on once to each node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_is_passed_on_again_only_while_no_compute_had_it() {
    let Some(f) = Fleet::new("again", 3).await else { return };
    let (project, ep) = f.project(1).await;
    let (first, owner) = (&f.nodes[0], &f.nodes[1]);
    let made = || std::mem::take(&mut *first.hops.made.lock().unwrap());
    let to_owner = |n| vec![(owner.api.clone(), ep.id.clone()); n];
    for (fates, hops) in [(vec![], 1), (vec![Fate::Lost, Fate::LostStarting], 3), (vec![Fate::Old], 1)] {
        first.hops.fates.lock().unwrap().extend(fates.iter().copied());
        first.connect(&project, &ep).await.batch_execute("SELECT 1").await.unwrap();
        assert_eq!(made(), to_owner(hops), "{fates:?}");
    }
    first.hops.fates.lock().unwrap().push_back(Fate::LostAfter);
    let e = first.try_connect(&project, &ep).await.expect_err("its compute is gone");
    assert!(e.is_closed() || e.code().is_none(), "{e:?}");
    assert_eq!(made(), to_owner(1), "a compute had it");

    let c = first.connect(&project, &ep).await;
    let token = c.cancel_token();
    let sleeper = tokio::spawn(async move { c.batch_execute("SELECT pg_sleep(30)").await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    made();
    token.cancel_query_raw(tokio::net::TcpStream::connect(first.proxy).await.unwrap(), NoTls).await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(10), sleeper).await.expect("the cancel took effect").unwrap().unwrap_err();
    assert_eq!(e.code(), Some(&SqlState::QUERY_CANCELED));
    let mut cancels = made();
    cancels.sort();
    let mut others = vec![(owner.api.clone(), String::new()), (f.nodes[2].api.clone(), String::new())];
    others.sort();
    assert_eq!(cancels, others);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_nodes_projects_are_taken_over() {
    let Some(f) = Fleet::new("dead", 2).await else { return };
    let (project, ep) = f.project(0).await;
    let (idle, idle_ep) = f.project(0).await;
    drop(f.nodes[0].connect(&idle, &idle_ep).await);
    let c = f.nodes[0].connect(&project, &ep).await;
    c.batch_execute("CREATE TABLE t (id int PRIMARY KEY)").await.unwrap();
    // It goes on committing until its node is cut off: what was acknowledged is there afterwards.
    let writer = tokio::spawn(async move {
        let mut acknowledged = 0;
        for i in 0.. {
            match tokio::time::timeout(Duration::from_secs(10), c.execute("INSERT INTO t VALUES ($1)", &[&i])).await {
                Ok(Ok(_)) => acknowledged = i as i64 + 1,
                _ => break,
            }
        }
        acknowledged
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    f.nodes[0].cluster.fault_kill();
    for t in &f.nodes[0].tasks {
        t.abort();
    }
    let begun = Instant::now();
    let through = loop {
        match f.nodes[1].try_connect(&project, &ep).await {
            Ok(c) => break c,
            Err(e) => assert!(begun.elapsed() < Duration::from_secs(60), "the other node never served it: {e:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    // (What the old one still commits from here on is refused, so counting after it ended is exact.)
    let acknowledged = writer.await.unwrap();
    let kept = count(&through).await;
    assert!(acknowledged > 0 && (acknowledged..=acknowledged + 1).contains(&kept), "{kept} rows, {acknowledged} acknowledged");
    wait_for("the dead node's compute to end", || async { f.nodes[0].control.driver.engine().unwrap().ports(&ep.id).is_none() }).await;
    // Nobody connects to the other one: it's seen to have ended all the same.
    wait_for("the idle project to be settled", || async {
        f.nodes[1].control.adopt_strays().await.unwrap();
        f.nodes[1].control.endpoint_or_404(&idle_ep.id).unwrap().state == EndpointState::Suspended
    })
    .await;
}
