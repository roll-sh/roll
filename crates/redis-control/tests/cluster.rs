//! Redis on a cluster (redis_control::cluster): three nodes in one process, each with the RESP
//! front door, the REST data plane and an internal API on ports of their own, sharing one catalog
//! (SQLite, or Postgres with `ROLL_CODE_TEST_DATABASE`) and one object store. Leases are in
//! memory, or on DynamoDB Local (`ROLL_CLUSTER_TEST_DYNAMODB`; those are ignored unless they're
//! asked for: `-- --include-ignored`). Cluster timings are `ClusterConfig::for_tests`.
//!
//! Each node's RESP front door is served as the edge serves its listeners (`roll_edge::listener`,
//! following the node's `roll_edge::Drain`).
//!
//! Covered: connections, REST and control requests through any node reach the database's owner;
//! a killed owner's database moves with every acknowledged write; a node's stop (the edge's order:
//! stop accepting, the products' drain, then the edge closes what's left) hands a busy database
//! over with nothing lost and nothing but one reconnect for its clients; two nodes that both serve
//! a database can't both make writes durable.


use bytes::Bytes;
use redis_control::cluster::Front;
use redis_control::store::Store;
use redis_control::{Control, DbOptions, RedisConfig};
use redis_proto::Reply;
use redis_server::client::RespClient;
use redis_server::persist::Objects;
use roll_cluster::{Backend, Cluster, ClusterConfig, DynamoDb, DynamoDbConfig, Memory, MemoryStore};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::task::AbortHandle;

const SECRET: &str = "redis cluster test secret, 32 bytes";

#[derive(Clone, Copy, Debug)]
enum Kind {
    Memory,
    DynamoDb,
}

macro_rules! on_every_backend {
    ($($name:ident),* $(,)?) => {
        mod memory { $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)] async fn $name() { super::$name(super::Kind::Memory).await })* }
        mod dynamodb { $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)] #[ignore = "needs DynamoDB Local: ROLL_CLUSTER_TEST_DYNAMODB"] async fn $name() { super::$name(super::Kind::DynamoDb).await })* }
    };
}

on_every_backend!(
    requests_through_any_node_reach_the_owner,
    a_killed_owners_databases_move_with_every_acknowledged_write,
    a_drain_hands_a_busy_database_over_losing_nothing,
    a_restore_says_that_its_done_while_a_replica_moves,
);

struct Env {
    _dir: tempfile::TempDir,
    catalog: code_sql::Db,
    objects: Objects,
    memory: MemoryStore,
    dynamodb: Option<DynamoDbConfig>,
    /// How long a move may take, if not as long as in other tests.
    handoff: Option<Duration>,
    /// The API is behind a gate that wants this token, as in rolld.
    gate: Option<&'static str>,
}

impl Env {
    fn new(kind: Kind, name: &str) -> Env {
        let _ = tracing_subscriber_init();
        let dynamodb = match kind {
            Kind::Memory => None,
            Kind::DynamoDb => {
                let endpoint = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB").ok().filter(|e| !e.is_empty()).expect("ROLL_CLUSTER_TEST_DYNAMODB=<DynamoDB Local's address>");
                let mut c = DynamoDbConfig::new(format!("t-redis-{name}-{:x}", redis_engine::util::Rng::new().next_u64()));
                c.endpoint = Some(endpoint);
                c.create_table = true;
                Some(c)
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let catalog = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("redis.db")), &format!("redis_{name}")).unwrap();
        Env { _dir: dir, catalog, objects: redis_server::persist::test_objects(name), memory: MemoryStore::new(), dynamodb, handoff: None, gate: None }
    }

    fn backend(&self) -> Box<dyn Backend> {
        match &self.dynamodb {
            Some(c) => Box::new(DynamoDb::connect(c.clone()).unwrap()),
            None => Box::new(Memory::new(self.memory.clone())),
        }
    }

    fn config(&self, id: &str, url: &str) -> ClusterConfig {
        let mut c = ClusterConfig::for_tests(id, url, SECRET.as_bytes());
        if self.dynamodb.is_some() {
            // A call to DynamoDB Local can take a good part of a second on a busy machine.
            for d in [&mut c.heartbeat, &mut c.node_ttl, &mut c.lease_ttl, &mut c.renew_every, &mut c.lease_margin, &mut c.sweep_every, &mut c.rebalance_every, &mut c.handoff_timeout] {
                *d *= 2;
            }
        }
        c.handoff_timeout = self.handoff.unwrap_or(c.handoff_timeout);
        c
    }

    async fn node(&self, id: &str) -> TestNode {
        let internal = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", internal.local_addr().unwrap());
        let (backend, cfg) = (self.backend(), self.config(id, &url));
        let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
        let mut rcfg = RedisConfig::local(self._dir.path().join(id));
        rcfg.node_name = id.into();
        rcfg.flush_interval = Duration::from_millis(50);
        rcfg.gc_interval = None;
        rcfg.keys = Some(roll_keyring::DeploymentKeys::new(zeroize::Zeroizing::new(SECRET.repeat(4)), None, None).unwrap());
        rcfg.handoff_spread = Duration::from_millis(300);
        let control = Control::with_store(rcfg, self.objects.clone(), Store::open(self.catalog.clone()).unwrap()).await.unwrap();
        control.join(cluster.clone());
        let resp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rest = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (resp_addr, rest_addr) = (resp.local_addr().unwrap(), rest.local_addr().unwrap());
        let front = Front::new(control.clone(), SECRET, resp_addr).unwrap();
        let handlers = roll_edge::splice::Handlers::default();
        handlers.register(redis_control::cluster::PRODUCT, front.handler());
        let mut api = redis_control::api::router(control.clone());
        if let Some(token) = self.gate {
            let gate = roll_auth::Gate::new(Some(roll_auth::AdminToken::new(token).unwrap()), vec![]);
            api = api.layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
        }
        let api = api
            .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
            .merge(redis_control::cluster::internal_router(control.clone()))
            .merge(roll_edge::splice::router(roll_edge::splice::Signer::new(SECRET).unwrap(), handlers));
        // The front door as the edge's listeners run it: accepting until the drain stops it, each
        // connection until it ends or the edge closes what's left.
        let drain = roll_edge::Drain::new();
        let door = {
            let drain = drain.clone();
            roll_edge::listener::serve_tcp(resp, Default::default(), drain.clone(), move |sock, peer| {
                let (front, drain) = (front.clone(), drain.clone());
                let fd = std::os::fd::AsRawFd::as_raw_fd(&sock) as i64;
                // Kept on its event loop, as the edge's TLS streams are.
                async move {
                    drain.until_closing(front.serve(redis_server::conn::Fixed(sock), peer, resp_addr, None, fd, None)).await;
                }
            })
        };
        let tasks = vec![
            tokio::spawn(async move { axum::serve(internal, api.into_make_service_with_connect_info::<SocketAddr>()).await }).abort_handle(),
            tokio::spawn(door).abort_handle(),
            tokio::spawn({
                let r = redis_control::cluster::rest_router(control.clone());
                async move { axum::serve(rest, r.into_make_service_with_connect_info::<SocketAddr>()).await }
            })
            .abort_handle(),
        ];
        TestNode { id: id.into(), control, cluster, url, resp: resp_addr, rest: rest_addr, drain, tasks }
    }
}

fn tracing_subscriber_init() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "roll_cluster=info,redis_control=info,redis_server=info".into()))
        .with_test_writer()
        .try_init()
}

struct TestNode {
    id: String,
    control: Arc<Control>,
    cluster: Arc<Cluster>,
    /// The internal API (control routes, forwarded REST, splices).
    url: String,
    resp: SocketAddr,
    rest: SocketAddr,
    /// The front door's drain (the edge's).
    drain: roll_edge::Drain,
    tasks: Vec<AbortHandle>,
}

impl TestNode {
    fn loaded(&self, db: &str) -> bool {
        self.control.node.get_loaded(db).is_some()
    }

    /// Die like a killed process: no handoff, no flush, nothing served from now on (its log
    /// shipper keeps running, as a stalled process's might).
    fn kill(&self) {
        self.cluster.fault_kill();
        for t in &self.tasks {
            t.abort();
        }
    }
}

async fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !f() {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A database on the shared catalog, and its token.
fn create(node: &TestNode, name: &str, durability: &str) -> (String, String) {
    let d = node.control.create(name, DbOptions { durability: Some(durability.into()), ..Default::default() }).unwrap();
    let token = format!("{}_{}", d.id, d.password);
    (d.id, token)
}

async fn client(at: SocketAddr, token: &str) -> RespClient {
    let mut c = RespClient::connect(at).await.unwrap();
    assert_eq!(c.cmd(["AUTH", token]).await.unwrap(), Reply::Ok);
    c
}

/// Connect as a client library reconnects: a connection that closes before AUTH is answered
/// (it reached the old owner just as the database left) is tried again. Never an error reply.
async fn reconnect(at: SocketAddr, token: &str) -> RespClient {
    for _ in 0..50 {
        let mut c = RespClient::connect(at).await.unwrap();
        match c.cmd(["AUTH", token]).await {
            Ok(Reply::Ok) => return c,
            Ok(other) => panic!("AUTH answered {other:?}: a moving database shows clients nothing but a closed connection"),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("no connection to the database's new owner")
}

fn bulk(s: &str) -> Reply {
    Reply::Bulk(Bytes::copy_from_slice(s.as_bytes()))
}

async fn requests_through_any_node_reach_the_owner(kind: Kind) {
    let env = Env::new(kind, "route");
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let (id, token) = create(&nodes[0], "app", "async");
    // RESP through every node: one database, served by one of them.
    for (i, n) in nodes.iter().enumerate() {
        let mut c = client(n.resp, &token).await;
        assert_eq!(c.cmd(["INCR", "hits"]).await.unwrap(), Reply::Int(i as i64 + 1), "through {}", n.id);
    }
    let owners: Vec<&TestNode> = nodes.iter().filter(|n| n.loaded(&id)).collect();
    assert_eq!(owners.len(), 1, "loaded on exactly one node");
    let owner = owners[0];
    let other = nodes.iter().find(|n| n.id != owner.id).unwrap();
    // Pipelined commands after the AUTH that named the database arrive with it.
    let mut c = RespClient::connect(other.resp).await.unwrap();
    c.send_raw(format!("PING\r\nAUTH {token}\r\nGET hits\r\n").as_bytes()).await.unwrap();
    assert!(matches!(c.read().await.unwrap(), Reply::Error(e) if e.starts_with("NOAUTH")));
    assert_eq!(c.read().await.unwrap(), Reply::Ok);
    assert_eq!(c.read().await.unwrap(), bulk("3"));
    // REST through a node that isn't the owner.
    let http = reqwest::Client::new();
    let r = http.post(format!("http://{}/", other.rest)).bearer_auth(&token).body(r#"["INCR","hits"]"#).send().await.unwrap();
    let (status, body) = (r.status(), r.text().await.unwrap());
    assert_eq!((status.as_u16(), body.as_str()), (200, r#"{"result":4}"#));
    // The control API's view of the database is its owner's.
    let r: serde_json::Value = http.get(format!("{}/v1/redis/databases/{id}", other.url)).send().await.unwrap().json().await.unwrap();
    assert_eq!(r["status"]["state"], "active", "{r}");
    assert!(nodes.iter().filter(|n| n.id != owner.id).all(|n| !n.loaded(&id)));
    // A read replica is served by another node than its primary, and follows it there.
    let replica = owner.control.create_replica(&id).unwrap();
    let mut c = client(owner.resp, &format!("{}_{}", replica.id, replica.password)).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while c.cmd(["GET", "hits"]).await.unwrap() != bulk("4") {
        assert!(Instant::now() < deadline, "the replica never caught up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let at: Vec<&str> = nodes.iter().filter(|n| n.loaded(&replica.id)).map(|n| n.id.as_str()).collect();
    assert!(at.len() == 1 && at[0] != owner.id, "replica on {at:?}, primary on {}", owner.id);
}

async fn a_killed_owners_databases_move_with_every_acknowledged_write(kind: Kind) {
    let env = Env::new(kind, "kill");
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let (id, token) = create(&nodes[0], "orders", "sync");
    let mut c = client(nodes[0].resp, &token).await;
    for i in 0..50 {
        assert_eq!(c.cmd(["RPUSH", "log", &i.to_string()]).await.unwrap(), Reply::Int(i + 1));
    }
    let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    owner.kill();
    let survivor = nodes.iter().find(|n| n.id != owner.id).unwrap();
    // Through a survivor, the database comes back on another node once the lease lapses, with
    // every acknowledged write: the old owner's log was fenced and replayed.
    let started = Instant::now();
    let mut c = client(survivor.resp, &token).await;
    assert_eq!(c.cmd(["LLEN", "log"]).await.unwrap(), Reply::Int(50));
    let lease = owner.cluster.config().lease_ttl + owner.cluster.config().lease_margin;
    assert!(started.elapsed() < lease * 3, "took {:?}", started.elapsed());
    // The old owner, still running, can't make a write durable any more: its next segment hits the fence.
    let stale = owner.control.node.get_loaded(&id).unwrap();
    {
        let mut e = stale.engine(0);
        let mut cl = redis_engine::Client::new(1);
        e.call(&mut cl, &[Bytes::from_static(b"RPUSH"), Bytes::from_static(b"log"), Bytes::from_static(b"zombie")]);
    }
    assert!(wait_for(Duration::from_secs(5), || !owner.loaded(&id)).await, "the old owner drops a database taken over");
    assert_eq!(c.cmd(["RPUSH", "log", "after"]).await.unwrap(), Reply::Int(51));
}

async fn a_drain_hands_a_busy_database_over_losing_nothing(kind: Kind) {
    let env = Env::new(kind, "drain");
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let (id, token) = create(&nodes[0], "busy", "async");
    let mut c = client(nodes[0].resp, &token).await;
    assert_eq!(c.cmd(["PING"]).await.unwrap(), Reply::Status("PONG".into()));
    let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    let entry = nodes.iter().find(|n| n.id != owner.id).unwrap().resp;
    // Clients writing through a node that isn't the owner, reconnecting when a connection closes.
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let token = token.clone();
            tokio::spawn(async move {
                let (mut acked, mut reconnects, mut c) = (0i64, 0, client(entry, &token).await);
                let until = Instant::now() + Duration::from_secs(3);
                while Instant::now() < until {
                    match c.cmd(["RPUSH", &format!("w{w}"), &acked.to_string()]).await {
                        Ok(Reply::Int(n)) => {
                            assert_eq!(n, acked + 1, "writer {w}: every acknowledged write is there, once");
                            acked += 1;
                        }
                        Ok(other) => panic!("writer {w}: {other:?}: a handoff shows clients nothing but a closed connection"),
                        Err(_) => {
                            reconnects += 1;
                            // An unanswered write may or may not have happened: start again from what's there.
                            c = reconnect(entry, &token).await;
                            let Reply::Int(n) = c.cmd(["LLEN", &format!("w{w}")]).await.unwrap() else { panic!() };
                            assert!(n == acked || n == acked + 1, "writer {w}: {n} after {acked} acknowledged");
                            acked = n;
                        }
                    }
                }
                (acked, reconnects)
            })
        })
        .collect();
    // On the owner itself: a client of the busy database (the product's to close), and one of a
    // database another node serves (spliced on: no product here owns it).
    let mut direct = client(owner.resp, &token).await;
    let mut bystander = None;
    for i in 0..20 {
        let (other, other_token) = create(&nodes[0], &format!("elsewhere{i}"), "async");
        let mut c = client(owner.resp, &other_token).await;
        assert_eq!(c.cmd(["PING"]).await.unwrap(), Reply::Status("PONG".into()));
        if !owner.loaded(&other) {
            bystander = Some(c);
            break;
        }
    }
    let mut bystander = bystander.expect("a database another node serves");
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The node stops as rolld stops it behind the edge.
    let delay = Duration::from_millis(400);
    let pong = || Reply::Status("PONG".into());
    let accepting = async {
        // While the load balancer lets go, the front door still takes new connections.
        tokio::time::sleep(delay / 4).await;
        assert!(owner.drain.is_draining());
        assert_eq!(client(owner.resp, &token).await.cmd(["PING"]).await.unwrap(), pong());
    };
    let stopped = owner.drain.stop(delay, Duration::ZERO, async {
        // Then it takes none (they go to another node), and what's connected is still served
        // until its product lets it go.
        assert!(tokio::net::TcpStream::connect(owner.resp).await.is_err(), "the front door still accepts during the products' drain");
        assert_eq!(direct.cmd(["PING"]).await.unwrap(), pong());
        owner.cluster.drain(Duration::from_secs(10)).await;
        // The product closed its own client as it handed the database over; the edge hasn't
        // touched the one no product here owns.
        assert!(direct.cmd(["PING"]).await.is_err(), "the handoff closes its database's connections");
        assert_eq!(bystander.cmd(["PING"]).await.unwrap(), pong(), "closed before the products drained");
    });
    tokio::join!(accepting, stopped);
    // The edge closes what's left at the end.
    assert!(bystander.read().await.is_err(), "the edge closes the connections left");
    assert!(!owner.loaded(&id), "drained");
    let mut total_reconnects = 0;
    let mut c = reconnect(entry, &token).await;
    for (w, h) in writers.into_iter().enumerate() {
        let (acked, reconnects) = h.await.unwrap();
        total_reconnects += reconnects;
        assert!(acked > 0);
        assert_eq!(c.cmd(["LLEN", &format!("w{w}")]).await.unwrap(), Reply::Int(acked));
    }
    assert!(total_reconnects >= 4, "every client reconnected once ({total_reconnects})");
    let new_owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    assert_ne!(new_owner.id, owner.id);
}

/// Two nodes that both serve a database (no cluster to tell them apart): the one that loaded it
/// last fenced the other, whose `sync` client never sees a write acknowledged again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_nodes_serving_a_database_only_the_last_to_load_it_can_write() {
    let env = Env::new(Kind::Memory, "race");
    let start = |name: &str| {
        let mut rcfg = RedisConfig::local(env._dir.path().join(name));
        rcfg.node_name = name.into();
        rcfg.flush_interval = Duration::from_millis(50);
        rcfg.gc_interval = None;
        Control::with_store(rcfg, env.objects.clone(), Store::open(env.catalog.clone()).unwrap())
    };
    let (a, b) = (start("a").await.unwrap(), start("b").await.unwrap());
    let d = a.create("race", DbOptions { durability: Some("sync".into()), ..Default::default() }).unwrap();
    let token = format!("{}_{}", d.id, d.password);
    let serve = |c: &Arc<Control>| {
        let dir: Arc<dyn redis_server::Directory> = c.node.clone();
        async move {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = l.local_addr().unwrap();
            tokio::spawn(redis_server::net::serve(l, dir, Default::default()));
            addr
        }
    };
    let (at_a, at_b) = (serve(&a).await, serve(&b).await);
    let mut ca = client(at_a, &token).await;
    assert_eq!(ca.cmd(["SET", "k", "a"]).await.unwrap(), Reply::Ok);
    let mut cb = client(at_b, &token).await;
    assert_eq!(cb.cmd(["GET", "k"]).await.unwrap(), bulk("a"));
    assert_eq!(cb.cmd(["SET", "k", "b"]).await.unwrap(), Reply::Ok);
    // A's write can't reach storage past B's fence: its client gets no OK, only a closed connection.
    assert!(ca.cmd(["SET", "k", "lost"]).await.is_err());
    assert!(wait_for(Duration::from_secs(5), || a.node.get_loaded(&d.id).is_none()).await);
    assert_eq!(cb.cmd(["GET", "k"]).await.unwrap(), bulk("b"));
    let c = Control::with_store(RedisConfig { node_name: "c".into(), gc_interval: None, ..RedisConfig::local(env._dir.path().join("c")) }, env.objects.clone(), Store::open(env.catalog.clone()).unwrap())
        .await
        .unwrap();
    let mut cc = client(serve(&c).await, &token).await;
    assert_eq!(cc.cmd(["GET", "k"]).await.unwrap(), bulk("b"));
}

/// A call about a database that comes while the database changes nodes waits for the next owner,
/// through whichever node: the control API and the REST data plane, as connections do. It's done once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_wait_while_their_database_moves() {
    let mut env = Env::new(Kind::Memory, "waits");
    env.handoff = Some(Duration::from_secs(20));
    let nodes = [env.node("a").await, env.node("b").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 2)).await);
    let (id, token) = create(&nodes[0], "moves", "sync");
    let mut c = client(nodes[0].resp, &token).await;
    assert_eq!(c.cmd(["SET", "n", "1"]).await.unwrap(), Reply::Ok);
    let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    let key = redis_control::cluster::db_key(&id, None);
    let Ok(roll_cluster::Route::Local(running)) = owner.cluster.route_async(&key).await else { panic!("not where it's loaded") };
    let stops = tokio::spawn({
        let c = owner.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(owner.cluster.route_async(&key).await, Ok(roll_cluster::Route::Unavailable { .. })) {
        assert!(Instant::now() < deadline, "it never left");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let http = reqwest::Client::new();
    let calls: Vec<_> = nodes
        .iter()
        .flat_map(|n| [http.get(format!("{}/v1/redis/databases/{id}", n.url)), http.post(format!("http://{}/", n.rest)).bearer_auth(&token).body(r#"["INCR","n"]"#)])
        .map(|r| tokio::spawn(async move { r.send().await.unwrap().status().as_u16() }))
        .collect();
    // One that's too large to be kept is told so, as clients read it.
    for n in &nodes {
        let r = http.post(format!("http://{}/set/large", n.rest)).bearer_auth(&token).body(vec![b'x'; 5 << 20]).send().await.unwrap();
        assert!(r.status() == 503 && r.headers().contains_key("retry-after"), "{r:?}");
        let said = r.json::<serde_json::Value>().await.expect("JSON");
        assert!(said["error"].as_str().is_some_and(|e| e.starts_with("LOADING")), "{said}");
    }
    // Longer than a node asks again for by itself.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let early = calls.iter().filter(|c| c.is_finished()).count();
    drop(running);
    let mut statuses = vec![];
    for c in calls {
        statuses.push(tokio::time::timeout(Duration::from_secs(20), c).await.expect("the call ends").unwrap());
    }
    assert_eq!((statuses, early), (vec![200; 4], 0));
    stops.await.unwrap();
    let mut c = reconnect(nodes.iter().find(|n| n.id != owner.id).unwrap().resp, &token).await;
    assert_eq!(c.cmd(["GET", "n"]).await.unwrap(), bulk("3"));
}

/// A REST request that hasn't opened its database yet when that is to go elsewhere doesn't keep it: its next owner has it at once, and does
/// what was asked, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_yet_to_open_a_database_doesnt_keep_it() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use tokio::sync::Notify;
    let mut env = Env::new(Kind::Memory, "yet_to_open");
    env.handoff = Some(Duration::from_secs(20));
    let nodes = [env.node("a").await, env.node("b").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 2)).await);
    let (id, token) = create(&nodes[0], "moves", "sync");
    let mut c = client(nodes[0].resp, &token).await;
    assert_eq!(c.cmd(["SET", "n", "1"]).await.unwrap(), Reply::Ok);
    let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    // The first request stands still on its way from the lease to the database.
    let (came, goes_on, first) = (Arc::new(Notify::new()), Arc::new(Notify::new()), Arc::new(AtomicBool::new(true)));
    let (tells, waits) = (came.clone(), goes_on.clone());
    let stands = move |req: axum::extract::Request, next: axum::middleware::Next| {
        let (tells, waits, first) = (tells.clone(), waits.clone(), first.clone());
        async move {
            if first.swap(false, SeqCst) {
                tells.notify_one();
                waits.notified().await;
            }
            next.run(req).await
        }
    };
    let app = redis_server::http::router(owner.control.node.clone()).layer(axum::middleware::from_fn(stands));
    let app = redis_control::cluster::on_the_owner(owner.control.clone(), app);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await });
    let asks = tokio::spawn(reqwest::Client::new().post(at).bearer_auth(&token).body(r#"["INCR","n"]"#).send());
    tokio::time::timeout(Duration::from_secs(5), came.notified()).await.expect("it has come");
    let key = redis_control::cluster::db_key(&id, None);
    let had = owner.cluster.tenure(&key).expect("it runs on the owner");
    assert!(owner.cluster.handoff(&key));
    // (A lease waits twenty seconds here for whoever holds it.)
    assert!(wait_for(Duration::from_secs(10), || owner.cluster.tenure(&key) != Some(had)).await, "the request keeps it");
    goes_on.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(20), asks).await.expect("an answer").unwrap().unwrap();
    assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (200, r#"{"result":2}"#.to_string()));
    let mut c = reconnect(nodes.iter().find(|n| n.id != owner.id).unwrap().resp, &token).await;
    assert_eq!(c.cmd(["GET", "n"]).await.unwrap(), bulk("2"));
}

/// A restore is done when its database has its earlier state. It says so also while one of the
/// database's replicas is on its way to another node, and the replica has that state then too.
async fn a_restore_says_that_its_done_while_a_replica_moves(kind: Kind) {
    let mut env = Env::new(kind, "restore");
    env.handoff = Some(Duration::from_secs(20));
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let (id, token) = create(&nodes[0], "undone", "sync");
    let mut c = client(nodes[0].resp, &token).await;
    assert_eq!(c.cmd(["SET", "v", "before"]).await.unwrap(), Reply::Ok);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let at = redis_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.cmd(["SET", "v", "after"]).await.unwrap(), Reply::Ok);
    let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
    let replica = owner.control.create_replica(&id).unwrap();
    let of_replica = format!("{}_{}", replica.id, replica.password);
    let mut c = client(owner.resp, &of_replica).await;
    assert_eq!(c.cmd(["GET", "v"]).await.unwrap(), bulk("after"));
    let holder = nodes.iter().find(|n| n.loaded(&replica.id)).unwrap();
    assert_ne!(holder.id, owner.id);
    // Something still runs on the replica while its node stops.
    let key = redis_control::cluster::db_key(&replica.id, Some(&id));
    let Ok(roll_cluster::Route::Local(running)) = holder.cluster.route_async(&key).await else { panic!("the replica isn't where it's loaded") };
    let stops = tokio::spawn({
        let c = holder.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(holder.cluster.route_async(&key).await, Ok(roll_cluster::Route::Unavailable { .. })) {
        assert!(Instant::now() < deadline, "the replica never left");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let http = reqwest::Client::new();
    let r = http.post(format!("{}/v1/redis/databases/{id}/restore", owner.url)).json(&serde_json::json!({ "at": at })).send().await.unwrap();
    let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
    let mut c = reconnect(owner.resp, &token).await;
    let now = c.cmd(["GET", "v"]).await.unwrap();
    assert_eq!((status, &now), (200, &bulk("before")), "{body}");
    drop(running);
    stops.await.unwrap();
    let mut c = reconnect(owner.resp, &of_replica).await;
    assert_eq!(c.cmd(["GET", "v"]).await.unwrap(), bulk("before"));
}

/// A database's replica on another node answers what the database was restored to as soon as the restore is done, however long it had been
/// quiet before. And when the database is deleted it's gone there too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_on_another_node_has_a_restored_state_at_once() {
    const TOKEN: &str = "operator-token-0123456789abcdef-0123";
    let mut env = Env::new(Kind::Memory, "restored_replica");
    env.gate = Some(TOKEN);
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let (id, token) = create(&nodes[0], "restored", "sync");
    let mut c = client(nodes[0].resp, &token).await;
    assert_eq!(c.cmd(["SET", "v", "before"]).await.unwrap(), Reply::Ok);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let at = redis_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(c.cmd(["SET", "v", "after"]).await.unwrap(), Reply::Ok);
    // (Its name decides where it is.)
    let (owner, other) = (nodes.iter().find(|n| n.loaded(&id)).unwrap(), nodes.iter().find(|n| !n.loaded(&id)).unwrap());
    let mut replica = None;
    for _ in 0..40 {
        let r = owner.control.create_replica(&id).unwrap();
        let of_replica = format!("{}_{}", r.id, r.password);
        assert_eq!(client(owner.resp, &of_replica).await.cmd(["GET", "v"]).await.unwrap(), bulk("after"));
        if other.loaded(&r.id) {
            replica = Some((r.id, of_replica));
            break;
        }
    }
    let (replica, of_replica) = replica.expect("a replica on the other node");
    // Quiet for so long that it looks for news only now and then.
    let mut reads = client(other.resp, &of_replica).await;
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        assert_eq!(reads.cmd(["GET", "v"]).await.unwrap(), bulk("after"));
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let http = reqwest::Client::new();
    let r = http.post(format!("{}/v1/redis/databases/{id}/restore", owner.url)).bearer_auth(TOKEN).json(&serde_json::json!({ "at": at })).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let done = Instant::now();
    let mut old = 0;
    loop {
        let mut c = reconnect(other.resp, &of_replica).await;
        if c.cmd(["GET", "v"]).await.unwrap() == bulk("before") {
            break;
        }
        old += 1;
        assert!(done.elapsed() < Duration::from_secs(60), "the replica never noticed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let noticed = done.elapsed();
    // A node that is asked to unload it and hasn't got it any more passes that on. (Not to whoever asks.)
    let third = nodes.iter().find(|n| n.id != owner.id && n.id != other.id).unwrap();
    let mut ask = axum::extract::Request::post(format!("/internal/redis/replicas/{replica}/unload?of={id}")).body(axum::body::Body::empty()).unwrap();
    ask.extensions_mut().insert(roll_cluster::Own);
    assert!(other.loaded(&replica));
    assert_eq!(third.cluster.forward(&owner.cluster.node(), ask, 0).await.status(), 204);
    assert!(!other.loaded(&replica));
    // And the database can be deleted, its replicas with it.
    let mut reads = client(other.resp, &of_replica).await;
    assert_eq!(reads.cmd(["GET", "v"]).await.unwrap(), bulk("before"));
    let r = http.delete(format!("{}/v1/redis/databases/{id}", owner.url)).bearer_auth(TOKEN).send().await.unwrap();
    let (status, said) = (r.status(), r.text().await.unwrap());
    assert!(status.is_success() && old == 0, "{status} {said}; {old} answers of the old state, for {noticed:?}");
    assert!(reads.cmd(["GET", "v"]).await.is_err() && !other.loaded(&replica));
}

/// A database that copied an outside primary's data has it on the next node, whether it's moved there
/// (its node is replaced) or its node dies, as soon as the link was up, and after REPLICAOF NO ONE with
/// what it acknowledged since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_copy_of_an_outside_primary_moves_with_its_database() {
    for (dies, own) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("dies: {dies}, a primary of its own: {own}");
        let env = Env::new(Kind::Memory, "copy");
        let nodes = [env.node("a").await, env.node("b").await];
        assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 2)).await);
        let outside = redis_server::Database::new("outside", Default::default(), 1);
        let at = redis_server::start_single(outside.clone(), None).await.unwrap();
        let mut o = RespClient::connect(at).await.unwrap();
        for i in 0..2000 {
            assert_eq!(o.cmd(["SET", &format!("k{i}"), "from outside"]).await.unwrap(), Reply::Ok);
        }
        let (id, token) = create(&nodes[0], "copy", "sync");
        let mut c = client(nodes[0].resp, &token).await;
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !format!("{:?}", c.cmd(["ROLE"]).await.unwrap()).contains("\"connected\"") {
            assert!(Instant::now() < deadline, "{case}: the link never came up");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if own {
            assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
            assert_eq!(c.cmd(["SET", "mine", "x"]).await.unwrap(), Reply::Ok);
        }
        let owner = nodes.iter().find(|n| n.loaded(&id)).unwrap();
        let next = nodes.iter().find(|n| n.id != owner.id).unwrap();
        match dies {
            true => owner.kill(),
            false => owner.cluster.drain(Duration::from_secs(20)).await,
        }
        let mut c = reconnect(next.resp, &token).await;
        assert_eq!(c.cmd(["DBSIZE"]).await.unwrap(), Reply::Int(2000 + i64::from(own)), "{case}");
        assert_eq!(c.cmd(["GET", "k1999"]).await.unwrap(), bulk("from outside"), "{case}");
    }
}

/// A database that follows a server outside goes on with it on the next node, with nobody connected: after
/// its node was replaced, and after it died. One that's loaded for that again and again, and nobody hears
/// how it ended, isn't any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_goes_on_following_with_nobody_connected() {
    let env = Env::new(Kind::Memory, "following");
    let nodes = [env.node("a").await, env.node("b").await, env.node("c").await];
    assert!(wait_for(Duration::from_secs(10), || nodes.iter().all(|n| n.cluster.nodes().len() == 3)).await);
    let out = redis_server::Database::new("outside", Default::default(), 1);
    let at = redis_server::start_single(out.clone(), None).await.unwrap();
    let mut o = RespClient::connect(at).await.unwrap();
    let (id, token) = create(&nodes[0], "moving-in", "sync");
    {
        let mut c = client(nodes[0].resp, &token).await;
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &at.port().to_string()]).await.unwrap(), Reply::Ok);
    }
    let on = |not: &[String]| nodes.iter().filter(|n| !not.contains(&n.id)).find(|n| n.loaded(&id));
    let mut gone = Vec::new();
    for how in ["told to", "replaced", "dead"] {
        if how != "told to" {
            let owner = on(&gone).unwrap();
            gone.push(owner.id.clone());
            match how {
                "dead" => owner.kill(),
                _ => _ = owner.cluster.drain(Duration::from_secs(20)).await,
            }
        }
        assert_eq!(o.cmd(["SET", how, "v"]).await.unwrap(), Reply::Ok);
        // (It was loaded for that just now, and isn't again for two minutes.)
        env.catalog.execute("UPDATE redis_following SET next = 0", ()).unwrap();
        let began = Instant::now();
        loop {
            for n in nodes.iter().filter(|n| !gone.contains(&n.id)) {
                n.control.look_after_followers().await.unwrap();
            }
            if let Some(db) = on(&gone).and_then(|n| n.control.node.get_loaded(&id))
                && db.total_keys() == out.total_keys()
            {
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(30), "{how}: nobody goes on with it");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let last = on(&gone).unwrap();
    let listed = || last.control.store.sql().query("SELECT db_id, tries FROM redis_following", (), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).unwrap();
    // Its link is up: that went well, and nothing counts from before.
    assert!(wait_for(Duration::from_secs(10), || redis_server::repl::psync::went_well(&last.control.node.get_loaded(&id).unwrap())).await);
    last.control.look_after_followers().await.unwrap();
    assert_eq!(listed(), [(id.clone(), 0)]);
    // Something in the way of loading it.
    last.control.node.evict(&id).await.unwrap();
    let manifest = redis_server::persist::manifest_key(&id);
    let whole = env.objects.get(&manifest).await.unwrap().unwrap();
    env.objects.put(&manifest, bytes::Bytes::from_static(b"{")).await.unwrap();
    for _ in 0..20 {
        // (The time of the next try has come.)
        last.control.store.sql().execute("UPDATE redis_following SET next = 0", ()).unwrap();
        last.control.look_after_followers().await.unwrap();
    }
    // (Each said why not: nothing went down with it.)
    assert_eq!(listed(), [(id.clone(), 0)]);
    // Three that nobody heard the end of are enough.
    env.objects.put(&manifest, whole.clone()).await.unwrap();
    last.control.store.sql().execute("UPDATE redis_following SET next = 0, tries = 3", ()).unwrap();
    last.control.look_after_followers().await.unwrap();
    assert!(!last.loaded(&id));
    // A client loads it all the same. NO ONE takes it off.
    let mut c = client(last.resp, &token).await;
    assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
    last.control.look_after_followers().await.unwrap();
    assert!(listed().is_empty());
}
