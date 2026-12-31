//! Multi-tenant nodes: routing, scale to zero, lazy restore.

#[path = "../../../tests/support/held.rs"]
mod held;

use redis_engine::Reply;
use redis_server::client::RespClient;
use redis_server::directory::AuthRequest;
use redis_server::node::{Catalog, DbSpec, Node, NodeConfig, Owner, Refused, StaticCatalog, Tenure, route};
use redis_server::persist::{Shipper, ShipperConfig};
use redis_server::{Database, Directory, serve_tcp};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

fn spec(id: &str, secret: &str) -> DbSpec {
    DbSpec::new(id, secret)
}

async fn start(idle: Option<Duration>) -> (SocketAddr, Arc<Node>) {
    let o = redis_server::persist::test_objects("node");
    let cfg = ShipperConfig { flush_interval: Duration::from_millis(20), codec: Some(Arc::new(redis_server::RdbCodec)), ..Default::default() };
    let shipper = Shipper::start("n1", o, cfg).await.unwrap();
    let catalog = Arc::new(StaticCatalog::default());
    catalog.insert(spec("alpha", "pa"));
    catalog.insert(spec("beta", "pb"));
    catalog.insert(DbSpec { replica_of: Some("alpha".into()), ..spec("alpha-ro", "pr") });
    let mut dbg = spec("dbg", "pd");
    dbg.config.enable_debug_command = redis_engine::config::PROTECTED_YES;
    catalog.insert(dbg);
    let node = Node::new(catalog, Some(shipper), NodeConfig { idle_timeout: idle, domain: Some("redis.test".into()), ..Default::default() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node.clone();
    tokio::spawn(serve_tcp(listener, dir));
    (addr, node)
}

/// A catalog that can't be asked just now.
struct Unread;

impl Catalog for Unread {
    fn lookup(&self, _: &str) -> futures::future::BoxFuture<'_, anyhow::Result<Option<DbSpec>>> {
        Box::pin(async { Err(anyhow::anyhow!("no answer")) })
    }
}

/// Whether there is such a database can't be told: nobody is let in, and nobody hears that their password is wrong.
#[tokio::test]
async fn a_login_that_cant_be_looked_up_is_to_be_tried_again() {
    let node = Node::new(Arc::new(Unread), None, NodeConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node;
    tokio::spawn(serve_tcp(listener, dir.clone()));
    let mut c = RespClient::connect(addr).await.unwrap();
    assert!(matches!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Error(e) if e.starts_with("LOADING ")));
    assert!(matches!(c.cmd(["GET", "k"]).await.unwrap(), Reply::Error(e) if e.starts_with("NOAUTH ")));
    let rest = redis_server::http::start(dir).await.unwrap();
    let r = reqwest::Client::new().get(format!("http://{rest}/get/k")).bearer_auth("alpha_pa").send().await.unwrap();
    assert_eq!(r.status(), 503);
}

/// DEBUG's crash and restart subcommands restart the database like SHUTDOWN: no reply, every
/// connection closed, the data kept. DEBUG RELOAD with a key already there (NOFLUSH) is a crash.
#[tokio::test]
async fn debug_crashes_restart_the_database() {
    let (addr, node) = start(None).await;
    let connect = || async {
        let mut c = RespClient::connect(addr).await.unwrap();
        assert_eq!(c.cmd(["AUTH", "dbg_pd"]).await.unwrap(), Reply::Ok);
        c
    };
    for crash in [&["DEBUG", "SEGFAULT"][..], &["DEBUG", "PANIC"], &["DEBUG", "ASSERT"], &["DEBUG", "OOM"], &["DEBUG", "RESTART"], &["DEBUG", "CRASH-AND-RECOVER", "10"], &["DEBUG", "RELOAD", "NOFLUSH"]] {
        let mut c = connect().await;
        let mut other = connect().await;
        assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["CONFIG", "SET", "maxmemory-samples", "7"]).await.unwrap(), Reply::Ok);
        // Nothing after the crash runs.
        c.send(crash).await.unwrap();
        c.send(["SET", "after", "1"]).await.unwrap();
        assert!(c.read().await.is_err(), "{crash:?}");
        assert!(other.cmd(["PING"]).await.is_err(), "{crash:?}");
        assert!(node.get_loaded("dbg").is_none(), "{crash:?}");
        let mut c = connect().await;
        assert_eq!(c.cmd(["GET", "k"]).await.unwrap(), Reply::bulk(b"v"), "{crash:?}");
        assert_eq!(c.cmd(["EXISTS", "after"]).await.unwrap(), Reply::Int(0), "{crash:?}");
        assert_eq!(c.cmd(["CONFIG", "GET", "maxmemory-samples"]).await.unwrap(), Reply::Array(vec![Reply::bulk(b"maxmemory-samples"), Reply::bulk(b"5")]));
    }
    // Inside MULTI too: no EXEC reply.
    let mut c = connect().await;
    for cmd in [&["MULTI"][..], &["SET", "m", "1"], &["DEBUG", "PANIC"]] {
        c.cmd(cmd).await.unwrap();
    }
    assert!(c.cmd(["EXEC"]).await.is_err());
    // Without enable-debug-command, nothing happens.
    let mut a = RespClient::connect(addr).await.unwrap();
    assert_eq!(a.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert!(matches!(a.cmd(["DEBUG", "SEGFAULT"]).await.unwrap(), Reply::Error(e) if e.starts_with("ERR DEBUG command not allowed")));
    assert_eq!(a.cmd(["PING"]).await.unwrap(), Reply::Status("PONG".into()));
}

#[test]
fn routing() {
    let r = |user: Option<&'static str>, pass: &'static str, sni: Option<&'static str>| {
        route(&AuthRequest { user: user.map(str::as_bytes), password: pass.as_bytes(), sni, client: None, command: b"auth", place: None }, Some("redis.test"))
            .map(|(db, u, s)| (db, u, String::from_utf8(s.to_vec()).unwrap()))
    };
    assert_eq!(r(None, "alpha_secret", None), Some(("alpha".into(), None, "secret".into())));
    assert_eq!(r(Some("app@beta"), "pw", None), Some(("beta".into(), Some("app".into()), "pw".into())));
    assert_eq!(r(Some("default"), "pw", Some("gamma.redis.test")), Some(("gamma".into(), Some("default".into()), "pw".into())));
    assert_eq!(r(None, "rdb_x4k9_secret", None), Some(("rdb_x4k9".into(), None, "secret".into())));
    assert_eq!(r(None, "nounderscore", None), None);
}

#[tokio::test]
async fn tenants_are_isolated() {
    let (addr, _node) = start(None).await;
    let mut a = RespClient::connect(addr).await.unwrap();
    assert!(matches!(a.cmd(["GET", "k"]).await.unwrap(), Reply::Error(e) if e.starts_with("NOAUTH")));
    assert!(matches!(a.cmd(["AUTH", "alpha_wrong"]).await.unwrap(), Reply::Error(e) if e.starts_with("WRONGPASS")));
    assert!(matches!(a.cmd(["AUTH", "beta_pa"]).await.unwrap(), Reply::Error(e) if e.starts_with("WRONGPASS")));
    assert_eq!(a.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(a.cmd(["SET", "k", "from-alpha"]).await.unwrap(), Reply::Ok);
    let mut b = RespClient::connect(addr).await.unwrap();
    assert_eq!(b.cmd(["AUTH", "default@beta", "pb"]).await.unwrap(), Reply::Ok);
    assert_eq!(b.cmd(["GET", "k"]).await.unwrap(), Reply::Nil);
    assert_eq!(b.cmd(["DBSIZE"]).await.unwrap(), Reply::Int(0));
    // `user@db` names a tenant ACL user; the platform secret is only the default user's.
    assert!(matches!(b.cmd(["AUTH", "app@beta", "pb"]).await.unwrap(), Reply::Error(e) if e.starts_with("WRONGPASS")));
    assert_eq!(b.cmd(["ACL", "SETUSER", "app", "on", ">apppw", "~*", "+@all"]).await.unwrap(), Reply::Ok);
    let mut app = RespClient::connect(addr).await.unwrap();
    assert_eq!(app.cmd(["AUTH", "app@beta", "apppw"]).await.unwrap(), Reply::Ok);
    assert_eq!(app.cmd(["ACL", "WHOAMI"]).await.unwrap(), Reply::bulk(b"app"));
    assert!(matches!(app.cmd(["AUTH", "app@alpha", "apppw"]).await.unwrap(), Reply::Error(e) if e.starts_with("WRONGPASS")));
    // Pub/sub is per database too.
    assert_eq!(b.cmd(["PUBLISH", "c", "x"]).await.unwrap(), Reply::Int(0));
}

/// A database's id is in every URL, so it proves nothing: only its current secret logs in as the
/// default user, in either form of AUTH and as `default@db`, even after the tenant makes the
/// default user password-less again; a rotated-out secret is refused at once.
#[tokio::test]
async fn only_the_current_secret_logs_in_as_the_default_user() {
    let catalog = Arc::new(StaticCatalog::default());
    catalog.insert(spec("alpha", "pa"));
    let node = Node::new(catalog.clone(), None, NodeConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node;
    tokio::spawn(serve_tcp(listener, dir));
    let auth = |args: &'static [&'static str]| async move {
        let mut c = RespClient::connect(addr).await.unwrap();
        match c.cmd(args.iter().copied()).await.unwrap() {
            Reply::Ok => "OK".to_string(),
            Reply::Error(e) => e.split(' ').next().unwrap().to_string(),
            other => format!("{other:?}"),
        }
    };
    let wrong: &[&'static [&'static str]] = &[&["AUTH", "alpha_wrong"], &["AUTH", "default", "alpha_wrong"], &["AUTH", "default@alpha", "wrong"]];
    let check_wrong = || async {
        for &args in wrong {
            assert_eq!(auth(args).await, "WRONGPASS", "{args:?}");
        }
    };
    // Before the database is loaded, and once it is.
    check_wrong().await;
    assert_eq!(auth(&["AUTH", "alpha_pa"]).await, "OK");
    assert_eq!(auth(&["AUTH", "default", "alpha_pa"]).await, "OK");
    assert_eq!(auth(&["AUTH", "default@alpha", "pa"]).await, "OK");
    check_wrong().await;
    let mut tenant = RespClient::connect(addr).await.unwrap();
    assert_eq!(tenant.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(tenant.cmd(["ACL", "SETUSER", "default", "nopass"]).await.unwrap(), Reply::Ok);
    check_wrong().await;
    // Rotated: the old secret is refused in both forms, the new one logs in.
    catalog.insert(spec("alpha", "pa2"));
    assert_eq!(auth(&["AUTH", "alpha_pa"]).await, "WRONGPASS");
    assert_eq!(auth(&["AUTH", "default", "alpha_pa"]).await, "WRONGPASS");
    assert_eq!(auth(&["AUTH", "alpha_pa2"]).await, "OK");
    assert_eq!(auth(&["AUTH", "default", "alpha_pa2"]).await, "OK");
}

#[tokio::test]
async fn scales_to_zero_and_back() {
    let (addr, node) = start(Some(Duration::from_millis(200))).await;
    {
        let mut c = RespClient::connect(addr).await.unwrap();
        assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
        for i in 0..500 {
            c.send(["SET", &format!("key:{i}"), &format!("value {i}")]).await.unwrap();
        }
        for _ in 0..500 {
            c.read().await.unwrap();
        }
        assert!(!c.cmd(["HELLO", "3"]).await.unwrap().is_error());
        // A connected client keeps the database loaded even when idle.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(node.get_loaded("alpha").is_some());
    }
    // Disconnected and idle: unloaded.
    let mut unloaded = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if node.get_loaded("alpha").is_none() {
            unloaded = true;
            break;
        }
    }
    assert!(unloaded, "idle database should unload");
    // Reconnecting restores it.
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["DBSIZE"]).await.unwrap(), Reply::Int(500));
    assert_eq!(c.cmd(["GET", "key:499"]).await.unwrap(), Reply::bulk(b"value 499"));
}

/// Whoever moves a server here doesn't have to stay connected: a database that follows one is in use. It
/// sleeps again once it follows nobody, or when its primary has been gone for a day.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_that_follows_an_outside_primary_stays_awake() {
    use std::sync::atomic::Ordering;
    let idle = Duration::from_millis(100);
    let (addr, node) = start(Some(idle)).await;
    let set = |db: &Database, k: &str| {
        let args: Vec<bytes::Bytes> = ["SET", k, "v"].iter().map(|s| bytes::Bytes::copy_from_slice(s.as_bytes())).collect();
        assert_eq!(db.engine(0).call(&mut redis_engine::Client::new(1), &args).unwrap_reply(), Reply::Ok);
    };
    let until = async |what: &str, f: &dyn Fn() -> bool| {
        for _ in 0..1000 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never: {what}");
    };
    for left in [true, false] {
        let out = Database::new("outside", Default::default(), 1);
        set(&out, "before");
        let primary = redis_server::start_single(out.clone(), None).await.unwrap();
        let id = if left { "alpha" } else { "beta" };
        let mut c = RespClient::connect(addr).await.unwrap();
        assert_eq!(c.cmd(["AUTH", if left { "alpha_pa" } else { "beta_pb" }]).await.unwrap(), Reply::Ok);
        assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &primary.port().to_string()]).await.unwrap(), Reply::Ok);
        drop(c);
        let db = node.get_loaded(id).unwrap();
        let link = db.upstream.lock().as_ref().unwrap().follower.upgrade().unwrap();
        until("the link", &|| link.connected.load(Ordering::SeqCst)).await;
        tokio::time::sleep(idle * 10).await;
        set(&out, "after");
        until("the later write", &|| db.total_keys() == 2).await;
        assert!(node.get_loaded(id).is_some_and(|now| Arc::ptr_eq(&now, &db)), "it slept");
        if left {
            redis_server::repl::psync::unset_master(&db);
        } else {
            // Out of reach, for as long as a day.
            link.connected.store(false, Ordering::SeqCst);
            link.link_changed.fetch_sub(86_400_000, Ordering::Relaxed);
        }
        until("asleep", &|| node.get_loaded(id).is_none()).await;
    }
    // One that never reached its primary (a firewall that isn't open yet) goes on trying as long.
    let nobody = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &nobody.port().to_string()]).await.unwrap(), Reply::Ok);
    drop(c);
    let db = node.get_loaded("alpha").unwrap();
    tokio::time::sleep(idle * 10).await;
    assert!(node.get_loaded("alpha").is_some_and(|now| Arc::ptr_eq(&now, &db)), "it slept");
    let link = db.upstream.lock().as_ref().unwrap().follower.upgrade().unwrap();
    assert!(!link.connected.load(Ordering::SeqCst));
    link.link_changed.fetch_sub(86_400_000, Ordering::Relaxed);
    until("asleep", &|| node.get_loaded("alpha").is_none()).await;
}

#[tokio::test]
async fn http_wakes_databases_too() {
    let (addr, node) = start(Some(Duration::from_millis(100))).await;
    let dir: Arc<dyn Directory> = node.clone();
    let http = redis_server::http::start(dir).await.unwrap();
    let c = reqwest::Client::new();
    let r: serde_json::Value = c.post(format!("http://{http}/")).bearer_auth("beta_pb").json(&["SET", "h", "1"]).send().await.unwrap().json().await.unwrap();
    assert_eq!(r, serde_json::json!({"result": "OK"}));
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if node.get_loaded("beta").is_none() {
            break;
        }
    }
    assert!(node.get_loaded("beta").is_none());
    let r: serde_json::Value = c.get(format!("http://{http}/get/h")).bearer_auth("beta_pb").send().await.unwrap().json().await.unwrap();
    assert_eq!(r, serde_json::json!({"result": "1"}));
    let _ = addr;
}

/// A request over HTTP is answered by its token, before its body is there.
#[tokio::test]
async fn a_token_is_read_before_the_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_, node) = start(None).await;
    let http = redis_server::http::start(node.clone()).await.unwrap();
    let mut c = tokio::net::TcpStream::connect(http).await.unwrap();
    c.write_all(b"POST / HTTP/1.1\r\nhost: r\r\nauthorization: Bearer beta_wrong\r\ncontent-length: 100\r\n\r\n[\"SET\",").await.unwrap();
    let mut said = [0; 12];
    tokio::time::timeout(Duration::from_secs(10), c.read_exact(&mut said)).await.expect("an answer").unwrap();
    assert_eq!(&said, b"HTTP/1.1 401");
}

/// A request over HTTP whose body is still on its way doesn't keep its database here.
#[tokio::test]
async fn a_database_leaves_while_a_request_arrives() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_, node) = start(None).await;
    let http = redis_server::http::start(node.clone()).await.unwrap();
    let mut c = tokio::net::TcpStream::connect(http).await.unwrap();
    c.write_all(b"POST / HTTP/1.1\r\nhost: r\r\nauthorization: Bearer beta_pb\r\ncontent-length: 100\r\n\r\n[\"SET\",").await.unwrap();
    for _ in 0..200 {
        if node.get_loaded("beta").is_some_and(|db| db.connections.load(std::sync::atomic::Ordering::SeqCst) > 0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let began = std::time::Instant::now();
    assert!(node.evict("beta").await.unwrap());
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    let mut said = [0; 12];
    c.read_exact(&mut said).await.unwrap();
    assert_eq!(&said, b"HTTP/1.1 503");
}

#[tokio::test]
async fn tls_with_sni_routing() {
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
    let ck = rcgen::generate_simple_self_signed(vec!["*.redis.test".into()]).unwrap();
    let cert_pem = ck.cert.pem();
    let acceptor = redis_server::net::tls_acceptor(cert_pem.as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap();

    let (_, node) = start(None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir: Arc<dyn Directory> = node.clone();
    tokio::spawn(redis_server::net::serve(listener, dir, redis_server::net::ListenOptions { tls: Some(acceptor), proxy_protocol: true }));

    let mut roots = RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(cfg));
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // As if behind an NLB with proxy protocol v1.
    tcp.write_all(b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 6379\r\n").await.unwrap();
    let mut tls = connector.connect(ServerName::try_from("beta.redis.test").unwrap(), tcp).await.unwrap();
    // Plain password: the database comes from SNI.
    tls.write_all(b"AUTH pb\r\nCLIENT INFO\r\n").await.unwrap();
    tls.flush().await.unwrap();
    let mut buf = vec![0u8; 4096];
    let mut got = Vec::new();
    // +OK, the bulk header and the CLIENT INFO line.
    while got.windows(2).filter(|w| *w == b"\r\n").count() < 3 {
        let n = tls.read(&mut buf).await.unwrap();
        got.extend_from_slice(&buf[..n]);
    }
    let s = String::from_utf8_lossy(&got);
    assert!(s.starts_with("+OK\r\n"), "{s}");
    assert!(s.contains("addr=203.0.113.7:51234"), "{s}");
}

/// An answer is flushed when its last byte is written, and so is what a replica is sent.
#[tokio::test]
async fn an_answer_is_flushed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (plain, node) = start(None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        redis_server::conn::serve_with(redis_server::conn::Fixed(held::Held::new(sock)), peer, addr, node, None, -1).await;
    });
    let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut other = RespClient::connect(plain).await.unwrap();
    assert_eq!(other.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    let mut heard = Vec::new();
    for (says, hears) in [("AUTH alpha_pa\r\n", "+OK\r\n"), ("SET k one\r\n", "+OK\r\n"), ("GET k\r\n", "$3\r\none\r\n"), ("PSYNC ? -1\r\n", "+FULLRESYNC "), ("", "written-later")] {
        c.write_all(says.as_bytes()).await.unwrap();
        if says.is_empty() {
            assert_eq!(other.cmd(["SET", "k", "written-later"]).await.unwrap(), Reply::Ok);
        }
        let all = async {
            while !heard.windows(hears.len()).any(|w| w == hears.as_bytes()) {
                assert!(c.read_buf(&mut heard).await.unwrap() > 0, "closed before {hears:?}");
            }
        };
        tokio::time::timeout(Duration::from_secs(5), all).await.unwrap_or_else(|_| panic!("{hears:?} isn't flushed after {says:?}"));
        heard.clear();
    }
}

/// Who takes no more of what is flushed is let go when their database leaves, and a replica when it is killed.
#[tokio::test]
async fn who_takes_no_more_is_let_go() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (plain, node) = start(None).await;
    let mut other = RespClient::connect(plain).await.unwrap();
    assert_eq!(other.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(other.cmd(["SET", "k", &"v".repeat(1000)]).await.unwrap(), Reply::Ok);
    for (says, answers) in [("PSYNC ? -1\r\n", &b"+FULLRESYNC"[..]), ("GET k\r\n", b"$1000\r\nvv")] {
        let (mut c, theirs) = tokio::io::duplex(64);
        let (dir, at) = (node.clone(), SocketAddr::from(([127, 0, 0, 1], 1)));
        let served = tokio::spawn(redis_server::conn::serve_with(redis_server::conn::Fixed(held::Held::new(theirs)), at, at, dir, None, -1));
        c.write_all(b"AUTH alpha_pa\r\n").await.unwrap();
        c.read_exact(&mut [0; 5]).await.unwrap();
        c.write_all(says.as_bytes()).await.unwrap();
        // It takes the beginning, and nothing after that.
        let mut begins = vec![0; answers.len()];
        c.read_exact(&mut begins).await.unwrap();
        assert_eq!(begins, answers);
        if says.starts_with("PSYNC") {
            assert_eq!(other.cmd(["CLIENT", "KILL", "TYPE", "replica"]).await.unwrap(), Reply::Int(1));
        } else {
            assert!(node.evict("alpha").await.unwrap(), "unloaded");
        }
        tokio::time::timeout(Duration::from_secs(5), served).await.unwrap_or_else(|_| panic!("still there after {says:?}")).unwrap();
    }
}

/// A client has its place until it has signed in: one that doesn't is let go when that is lost, whatever it sends.
#[tokio::test]
async fn who_does_not_sign_in_is_let_go() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_, node) = start(None).await;
    let places = roll_sign_in::SignIns::new("test", 10);
    let at = SocketAddr::from(([127, 0, 0, 1], 1));
    let connect = || {
        let (c, theirs) = tokio::io::duplex(1 << 16);
        let place = places.enter(at.ip(), Duration::from_millis(500)).into();
        (c, tokio::spawn(redis_server::conn::serve_placed(redis_server::conn::Fixed(theirs), at, at, node.clone(), None, -1, Some(place))))
    };
    let (mut signed, stays) = connect();
    signed.write_all(b"AUTH alpha_pa\r\n").await.unwrap();
    signed.read_exact(&mut [0; 5]).await.unwrap();
    let ((_silent, silent), (mut asks, asking)) = (connect(), connect());
    let asks = tokio::spawn(async move { while asks.write_all(b"PING\r\nAUTH alpha_wrong\r\n").await.is_ok() && asks.read(&mut [0; 4096]).await.is_ok_and(|n| n > 0) {} });
    for gone in [silent, asking, asks] {
        tokio::time::timeout(Duration::from_secs(5), gone).await.expect("let go").unwrap();
    }
    assert!(!stays.is_finished());
    signed.write_all(b"PING\r\n").await.unwrap();
    let mut pong = [0; 7];
    signed.read_exact(&mut pong).await.unwrap();
    assert_eq!(&pong, b"+PONG\r\n");
}

/// Lets a node have a database when it's told to.
struct Slow {
    asked: std::sync::atomic::AtomicUsize,
    go: tokio::sync::Semaphore,
}

impl Slow {
    fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Owner for Slow {
    fn claim<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> futures::future::BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            self.go.acquire().await.unwrap().forget();
            Ok(Box::new(Stays) as Box<dyn Tenure>)
        })
    }
}

struct Stays;

impl Tenure for Stays {
    fn ending(&self) -> futures::future::BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }

    fn is_ending(&self) -> bool {
        false
    }
}

/// A load goes on without those who asked for it: the next one finds it as far as it got. Who has shown the database's own
/// credential keeps nobody from a place while it waits, and the time a load takes is nobody's.
#[tokio::test]
async fn a_load_outlives_who_asked_for_it() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_, node) = start(None).await;
    let owner = Arc::new(Slow { asked: Default::default(), go: tokio::sync::Semaphore::new(0) });
    node.set_owner(owner.clone());
    let places = roll_sign_in::SignIns::new("test", 1);
    // Each from an address of its own, so that it gets the place of the one before.
    let asks = |from: u8, auth: &'static [u8]| {
        let at = SocketAddr::from(([127, 0, 0, from], 1));
        let (mut c, theirs) = tokio::io::duplex(1 << 16);
        let place = places.enter(at.ip(), Duration::from_millis(300)).into();
        tokio::spawn(redis_server::conn::serve_placed(redis_server::conn::Fixed(theirs), at, at, node.clone(), None, -1, Some(place)));
        tokio::spawn(async move {
            c.write_all(auth).await.unwrap();
            let mut answer = [0; 5];
            c.read_exact(&mut answer).await.map(|_| answer)
        })
    };
    let asked = async |n| {
        while owner.asked() < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    // (Only the loaded database can tell that this isn't one of its passwords.)
    let first = asks(1, b"AUTH alpha_wrong\r\n");
    asked(1).await;
    let second = asks(2, b"AUTH alpha_wrong\r\n");
    assert!(first.await.unwrap().is_err(), "let go");
    let owns = asks(3, b"AUTH alpha_pa\r\n");
    assert!(second.await.unwrap().is_err(), "let go");
    while places.waiting() > 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let other = asks(4, b"AUTH beta_wrong\r\n");
    asked(2).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    owner.go.add_permits(2);
    assert_eq!(&owns.await.unwrap().expect("it waits"), b"+OK\r\n");
    assert_eq!(&other.await.unwrap().expect("that wasn't its time"), b"-WRON");
    assert_eq!(owner.asked(), 2);
}

/// A replica from outside is let go when its database leaves, whether it takes what it's sent or not; and one that takes nothing
/// more can be killed in the middle of a write.
#[tokio::test]
async fn a_replica_is_let_go() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (plain, node) = start(None).await;
    let connect = async || {
        let mut c = RespClient::connect(plain).await.unwrap();
        assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
        c
    };
    for (reads, killed) in [(true, false), (false, false), (false, true)] {
        let mut other = connect().await;
        let (mut c, theirs) = tokio::io::duplex(64);
        let (dir, at) = (node.clone(), SocketAddr::from(([127, 0, 0, 1], 1)));
        let served = tokio::spawn(redis_server::conn::serve_with(redis_server::conn::Fixed(theirs), at, at, dir, None, -1));
        c.write_all(b"AUTH alpha_pa\r\n").await.unwrap();
        c.read_exact(&mut [0; 5]).await.unwrap();
        c.write_all(b"PSYNC ? -1\r\n").await.unwrap();
        let mut begins = [0; 11];
        c.read_exact(&mut begins).await.unwrap();
        assert_eq!(&begins, b"+FULLRESYNC");
        let _reader = if reads {
            tokio::spawn(async move { tokio::io::copy(&mut c, &mut tokio::io::sink()).await.map(|_| ()) })
        } else {
            tokio::spawn(async move {
                let _c = c;
                std::future::pending().await
            })
        };
        assert_eq!(other.cmd(["SET", "k", &"v".repeat(100_000)]).await.unwrap(), Reply::Ok);
        if killed {
            assert_eq!(other.cmd(["CLIENT", "KILL", "TYPE", "replica"]).await.unwrap(), Reply::Int(1));
        } else {
            assert!(node.evict("alpha").await.unwrap(), "unloaded");
        }
        tokio::time::timeout(Duration::from_secs(2), served).await.unwrap_or_else(|_| panic!("still there: reads {reads}, killed {killed}")).unwrap();
    }
}

/// The same over TLS, with a socket that is full while an answer is written.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_flushed_over_tls() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
    let ck = rcgen::generate_simple_self_signed(vec!["*.redis.test".into()]).unwrap();
    let acceptor = redis_server::net::tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap();
    let (_, node) = start(None).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (sock, peer) = listener.accept().await.unwrap();
        // With so small a buffer the socket is full when the last bytes are written.
        socket2::SockRef::from(&sock).set_send_buffer_size(16 << 10).unwrap();
        let tls = acceptor.accept(sock).await.unwrap();
        redis_server::conn::serve_with(tls, peer, addr, node, Some("beta.redis.test".into()), -1).await;
    });

    let mut roots = RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(16 << 10).unwrap();
    let tcp = socket.connect(addr).await.unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(Arc::new(cfg)).connect(ServerName::try_from("beta.redis.test").unwrap(), tcp).await.unwrap();
    const SIZE: usize = 1 << 20;
    tls.write_all(format!("AUTH pb\r\nSETRANGE k {} x\r\n", SIZE - 1).as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    let (mut heard, mut some) = (0, vec![0u8; 64 << 10]);
    let first = format!("+OK\r\n:{SIZE}\r\n").len();
    let answer = format!("${SIZE}\r\n").len() + SIZE + 2;
    for n in 0..4 {
        while heard < first + n * answer {
            let read = tokio::time::timeout(Duration::from_secs(10), tls.read(&mut some)).await;
            heard += read.unwrap_or_else(|_| panic!("{} bytes of answer {n} aren't flushed", first + n * answer - heard)).unwrap();
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tls.write_all(b"GET k\r\n").await.unwrap();
        tls.flush().await.unwrap();
    }
}

#[tokio::test]
async fn read_replica_endpoint() {
    let (addr, _node) = start(None).await;
    let mut p = RespClient::connect(addr).await.unwrap();
    assert_eq!(p.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(p.cmd(["SET", "before", "1"]).await.unwrap(), Reply::Ok);
    let mut r = RespClient::connect(addr).await.unwrap();
    assert_eq!(r.cmd(["AUTH", "alpha-ro_pr"]).await.unwrap(), Reply::Ok);
    assert_eq!(p.cmd(["SET", "after", "2"]).await.unwrap(), Reply::Ok);
    let mut ok = false;
    for _ in 0..100 {
        if r.cmd(["GET", "after"]).await.unwrap() == Reply::bulk(b"2") {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ok, "replica should catch up");
    assert_eq!(r.cmd(["GET", "before"]).await.unwrap(), Reply::bulk(b"1"));
    assert_eq!(r.cmd(["SET", "x", "1"]).await.unwrap(), Reply::error("READONLY You can't write against a read only replica."));
    assert!(matches!(r.cmd(["ROLE"]).await.unwrap(), Reply::Array(a) if a[0] == Reply::bulk(b"slave")));
}

#[tokio::test]
async fn evict_disconnects_and_clients_reconnect_to_reloaded_state() {
    let (addr, node) = start(None).await;
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    assert!(node.evict("alpha").await.unwrap());
    assert!(c.cmd(["PING"]).await.is_err(), "the connection is closed");
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["GET", "k"]).await.unwrap(), Reply::bulk(b"v"));
}

#[tokio::test]
async fn shutdown_restarts_the_database_with_its_data() {
    let (addr, node) = start(None).await;
    let mut c = RespClient::connect(addr).await.unwrap();
    let mut other = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(other.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["CONFIG", "SET", "maxmemory-samples", "7"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SHUTDOWN", "ABORT"]).await.unwrap(), Reply::error("ERR No shutdown in progress."));
    // No reply: the connection closes, and so does every other one.
    assert!(c.cmd(["SHUTDOWN", "NOSAVE"]).await.is_err());
    assert!(other.cmd(["PING"]).await.is_err());
    assert!(node.get_loaded("alpha").is_none(), "unloaded");
    // The next connection finds the data, and a fresh server's runtime state.
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["AUTH", "alpha_pa"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["GET", "k"]).await.unwrap(), Reply::bulk(b"v"));
    assert_eq!(c.cmd(["CONFIG", "GET", "maxmemory-samples"]).await.unwrap(), Reply::Array(vec![Reply::bulk(b"maxmemory-samples"), Reply::bulk(b"5")]));
}
