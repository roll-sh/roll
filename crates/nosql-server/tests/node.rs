//! Multi-tenant nodes: routing by SASL user and TLS SNI, the PROXY protocol, scale to zero with
//! data surviving, eviction with status events, read-only databases, metrics.

mod common;

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use bytes::Bytes;
use common::*;
use nosql_engine::Dialect;
use nosql_proto::client::{Client, ClientConfig, ClientError, TlsConfig};
use nosql_proto::event::{EventType, StatusChangeType};
use nosql_proto::{Event, QueryParams, ResultBody, Value, Version, code};
use nosql_server::node::MOVE_SPREAD;
use nosql_server::{Catalog, DbSpec, Directory, ListenOptions, Node, NodeConfig, net};
use nosql_storage::store::{Store, StoreConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn q() -> QueryParams {
    QueryParams::default()
}

fn rows(r: ResultBody) -> nosql_proto::Rows {
    match r {
        ResultBody::Rows(r) => r,
        other => panic!("not rows: {other:?}"),
    }
}

fn server_error(e: ClientError) -> nosql_proto::ErrorBody {
    match e {
        ClientError::Server(b) => b,
        other => panic!("not a server error: {other:?}"),
    }
}

/// n1: ScyllaDB, password `cassandra`/`pw1`, 4 shards. n2: Cassandra, AllowAll. n3: read-only.
/// n5: Cassandra, password `admin`/`pw5`, CassandraAuthorizer, read-only.
fn catalog(n: &NodeServer) {
    let mut n1 = DbSpec::new("n1", Dialect::Scylla).with_password("cassandra", "pw1").with_token("tok1");
    n1.config.settings.shards = 4;
    n.catalog.insert(n1);
    n.catalog.insert(DbSpec::new("n2", Dialect::Cassandra));
    let mut n3 = DbSpec::new("n3", Dialect::Scylla);
    n3.read_only = true;
    n.catalog.insert(n3);
    let mut n5 = DbSpec::new("n5", Dialect::Cassandra).with_password("admin", "pw5");
    n5.config.settings.authorizer = "CassandraAuthorizer".into();
    n5.config.settings.auth_bcrypt_log2_rounds = 4;
    n5.read_only = true;
    n.catalog.insert(n5);
}

async fn start(cfg: NodeConfig, opts: ListenOptions) -> NodeServer {
    let n = node(cfg, opts).await;
    catalog(&n);
    n
}

fn user(addr: std::net::SocketAddr, u: &str, p: &str) -> ClientConfig {
    let mut c = cfg(addr, Version::V4).credentials(u, p);
    c.max_version = Version::V4;
    c
}

async fn create(c: &Client, ks: &str) {
    c.query(&format!("CREATE KEYSPACE {ks} WITH replication = {{'class': 'NetworkTopologyStrategy', 'replication_factor': 1}}"), q()).await.unwrap();
    c.query(&format!("CREATE TABLE {ks}.t (k int PRIMARY KEY, v text)"), q()).await.unwrap();
}

#[tokio::test]
async fn routing_by_sasl_user() {
    init_tracing();
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let a = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&a, "srv_r1").await;
    a.query("INSERT INTO srv_r1.t (k, v) VALUES (1, 'one')", q()).await.unwrap();
    // n2 allows everyone, and doesn't see n1's data.
    let b = Client::connect(user(n.addr, "whoever@n2", "x")).await.unwrap();
    let e = server_error(b.query("SELECT v FROM srv_r1.t", q()).await.unwrap_err());
    assert_eq!(e.code, code::INVALID);
    // Unknown databases and users without a database.
    for u in ["cassandra@nope", "cassandra"] {
        let e = Client::connect(user(n.addr, u, "pw1")).await.unwrap_err();
        let e = server_error(e);
        assert_eq!((e.code, e.message.as_str()), (code::BAD_CREDENTIALS, "Username and/or password are incorrect"), "{u}");
    }
    // The role keeps any `@` before the last one.
    let c = Client::connect(user(n.addr, "x@y@n2", "x")).await.unwrap();
    assert_eq!(rows(c.query("SELECT key FROM system.local", q()).await.unwrap()).len(), 1);
    // Both databases are loaded now.
    assert!(n.node.get_loaded("n1").is_some() && n.node.get_loaded("n2").is_some());
    assert!(n.node.get_loaded("n3").is_none());
}

/// SASL rounds on a node: a failed AUTH_RESPONSE leaves the connection unbound, so the next
/// one may fix the password or name another database; once bound, a new negotiation logs in
/// again inside that database only, and a failed one keeps the session.
#[tokio::test]
async fn sasl_rounds_route_each_attempt() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let auth = |u: &str, p: &str| {
        let tok = format!("\0{u}\0{p}");
        let mut b = (tok.len() as i32).to_be_bytes().to_vec();
        b.extend_from_slice(tok.as_bytes());
        envelope(4, 0, 2, 15, &b)
    };
    let bad = Some((code::BAD_CREDENTIALS, "Username and/or password are incorrect".to_string()));
    let mut r = common::Raw::connect(n.addr).await;
    r.send(&envelope(4, 0, 1, 1, &startup_body(&[("CQL_VERSION", "3.0.0")]))).await;
    let f = r.read().await.unwrap();
    assert_eq!((f.opcode, &f.body[2..]), (3, &b"org.apache.cassandra.auth.PasswordAuthenticator"[..]));
    for (u, p) in [("cassandra@n1", "wrong"), ("cassandra@nope", "pw1"), ("nobody@n1", "pw1")] {
        r.send(&auth(u, p)).await;
        assert_eq!(r.read().await.unwrap().error(), bad, "{u}");
    }
    assert!(n.node.get_loaded("n1").is_some(), "the failed attempts loaded n1");
    r.send(&auth("cassandra@n1", "pw1")).await;
    assert_eq!(r.read().await.unwrap().opcode, 0x10);
    let query = |sql: &str| envelope(4, 0, 3, 7, &query_body(sql, 0));
    r.send(&query("CREATE KEYSPACE srv_sasl WITH replication = {'class': 'NetworkTopologyStrategy', 'replication_factor': 1}")).await;
    assert_eq!(r.read().await.unwrap().opcode, 8);
    // Ready: `role@n2` is a role of n1 now, and a failure keeps the logged-in session.
    r.send(&auth("x@n2", "y")).await;
    assert_eq!(r.read().await.unwrap().error(), bad);
    r.send(&query("SELECT keyspace_name FROM system_schema.keyspaces WHERE keyspace_name = 'srv_sasl'")).await;
    let f = r.read().await.unwrap();
    assert_eq!(f.opcode, 8, "{:?}", f.error());
    r.send(&auth("cassandra@n1", "pw1")).await;
    assert_eq!(r.read().await.unwrap().opcode, 0x10);
    // An AllowAll database after failed attempts elsewhere.
    let mut r = common::Raw::connect(n.addr).await;
    r.send(&envelope(4, 0, 1, 1, &startup_body(&[("CQL_VERSION", "3.0.0")]))).await;
    assert_eq!(r.read().await.unwrap().opcode, 3);
    r.send(&auth("cassandra@n1", "wrong")).await;
    assert_eq!(r.read().await.unwrap().error(), bad);
    r.send(&auth("anyone@n2", "y")).await;
    assert_eq!(r.read().await.unwrap().opcode, 0x10);
    r.send(&query("SELECT keyspace_name FROM system_schema.keyspaces WHERE keyspace_name = 'srv_sasl'")).await;
    let f = r.read().await.unwrap();
    assert_eq!(f.opcode, 8);
    assert_eq!(i32::from_be_bytes(f.body[f.body.len() - 4..].try_into().unwrap()), 0, "n2 has no srv_sasl");
}

#[tokio::test]
async fn sni_routing_over_tls() {
    let ck = rcgen::generate_simple_self_signed(vec!["*.nosql.test".into()]).unwrap();
    let acceptor = net::tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap();
    let cfg = NodeConfig { domain: Some("nosql.test".into()), ..Default::default() };
    let n = start(cfg, ListenOptions { tls: Some(acceptor), ..Default::default() }).await;
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let tls = |name: &str| TlsConfig::with_roots(roots.clone(), name).unwrap();
    // n2 by SNI: Cassandra's dialect from the first byte (v5, its SUPPORTED map), no auth.
    let c = Client::connect(ClientConfig::new(n.addr.to_string()).tls(tls("n2.nosql.test"))).await.unwrap();
    assert_eq!(c.version(), Version::V5);
    assert_eq!(c.supported(), &nosql_proto::supported::cassandra());
    assert_eq!(rows(c.query("SELECT key FROM system.local", q()).await.unwrap()).len(), 1);
    // n1 by SNI needs its password; the user may name the database too.
    let base = || ClientConfig::new(n.addr.to_string()).tls(tls("n1.nosql.test"));
    assert!(matches!(Client::connect(base()).await.unwrap_err(), ClientError::Auth(_)));
    for u in ["cassandra", "cassandra@n1"] {
        let c = Client::connect(base().credentials(u, "pw1")).await.unwrap();
        assert_eq!(c.version(), Version::V4);
        assert_eq!(c.supported().get("SCYLLA_NR_SHARDS").unwrap(), ["4"]);
        assert_eq!(c.supported().get("SCYLLA_HOST_ID").unwrap(), [nosql_types::timeuuid::format_uuid(&nosql_engine::DbConfig::new("n1", Dialect::Scylla).host_id())]);
    }
    // An unknown name routes by user instead.
    let c = Client::connect(ClientConfig::new(n.addr.to_string()).tls(tls("zz.nosql.test")).credentials("a@n2", "b")).await.unwrap();
    assert_eq!(rows(c.query("SELECT key FROM system.local", q()).await.unwrap()).len(), 1);
    // The clients table shows the TLS session (Java's names) and the role.
    let r = rows(c.query("SELECT ssl_enabled, ssl_protocol, ssl_cipher_suite, username FROM system_views.clients", q()).await.unwrap()).to_vec();
    assert_eq!(r.len(), 2, "both connections to n2");
    let text = |i: usize| String::from_utf8_lossy(r[0][i].as_ref().unwrap()).into_owned();
    assert_eq!(r[0][0].as_deref(), Some(&[1u8][..]));
    assert_eq!(text(1), "TLSv1.3");
    assert!(text(2).starts_with("TLS_") && !text(2).starts_with("TLS13_"), "{}", text(2));
    assert_eq!(text(3), "anonymous", "n2 allows everyone");
    // ScyllaDB connections report their shard (n1 has 4).
    let c = Client::connect(base().credentials("cassandra", "pw1")).await.unwrap();
    let r = rows(c.query("SELECT shard_id, ssl_enabled FROM system.clients", q()).await.unwrap()).to_vec();
    assert_eq!(r.len(), 1);
    assert!(i32::from_be_bytes(r[0][0].as_ref().unwrap()[..].try_into().unwrap()) < 4);
    assert_eq!(r[0][1].as_deref(), Some(&[1u8][..]));
}

/// SCYLLA_SHARD in the SUPPORTED answer to an OPTIONS sent on `s`.
async fn shard_of<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(s: &mut S) -> String {
    s.write_all(&envelope(4, 0, 1, 5, &[])).await.unwrap();
    let mut buf = vec![0u8; 4096];
    let mut got = Vec::new();
    while got.len() < 9 || got.len() < 9 + u32::from_be_bytes(got[5..9].try_into().unwrap()) as usize {
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0, "closed");
        got.extend_from_slice(&buf[..n]);
    }
    let mut r = nosql_proto::wire::Reader::new(Bytes::copy_from_slice(&got[9..]));
    let map = r.string_multimap().unwrap();
    map.iter().find(|(k, _)| k == "SCYLLA_SHARD").unwrap().1[0].clone()
}

#[tokio::test]
async fn proxy_protocol_on_the_shard_aware_port() {
    // n1 (4 shards) is the default database, so OPTIONS presents its shard count.
    let cfg = NodeConfig { default_db: Some("n1".into()), ..Default::default() };
    let n = start(cfg, ListenOptions { proxy_protocol: true, shard_aware: true, ..Default::default() }).await;
    // v1: the client's port from the header picks the shard.
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    s.write_all(b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 19042\r\n").await.unwrap();
    assert_eq!(shard_of(&mut s).await, (51234 % 4).to_string());
    // v2, IPv4.
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let mut h = b"\r\n\r\n\0\r\nQUIT\n".to_vec();
    h.extend_from_slice(&[0x21, 0x11, 0, 12, 198, 51, 100, 9, 10, 0, 0, 1]);
    h.extend_from_slice(&51235u16.to_be_bytes());
    h.extend_from_slice(&19042u16.to_be_bytes());
    s.write_all(&h).await.unwrap();
    assert_eq!(shard_of(&mut s).await, (51235 % 4).to_string());
    // LOCAL (health checks): the socket's own port.
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    let port = s.local_addr().unwrap().port();
    let mut h = b"\r\n\r\n\0\r\nQUIT\n".to_vec();
    h.extend_from_slice(&[0x20, 0x00, 0, 0]);
    s.write_all(&h).await.unwrap();
    assert_eq!(shard_of(&mut s).await, (port % 4).to_string());
    // No header: closed.
    let mut s = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    s.write_all(&envelope(4, 0, 1, 5, &[])).await.unwrap();
    let mut buf = [0u8; 16];
    assert!(matches!(tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf)).await, Ok(Ok(0)) | Ok(Err(_))));
}

#[tokio::test]
async fn proxy_protocol_with_tls() {
    use tokio_rustls::rustls::pki_types::ServerName;
    let ck = rcgen::generate_simple_self_signed(vec!["*.nosql.test".into()]).unwrap();
    let acceptor = net::tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap();
    let cfg = NodeConfig { domain: Some("nosql.test".into()), ..Default::default() };
    let n = start(cfg, ListenOptions { tls: Some(acceptor), proxy_protocol: true, shard_aware: true, ..Default::default() }).await;
    let mut roots = tokio_rustls::rustls::RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let tls = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let mut tcp = tokio::net::TcpStream::connect(n.addr).await.unwrap();
    tcp.write_all(b"PROXY TCP4 203.0.113.7 10.0.0.1 40003 19042\r\n").await.unwrap();
    let mut s = connector.connect(ServerName::try_from("n1.nosql.test").unwrap(), tcp).await.unwrap();
    assert_eq!(shard_of(&mut s).await, (40003 % 4).to_string());
}

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

#[tokio::test]
async fn idle_unload_and_reload_keep_the_data() {
    let cfg = NodeConfig { idle_timeout: Some(Duration::from_millis(300)), ..Default::default() };
    let n = start(cfg, ListenOptions::default()).await;
    {
        let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
        create(&c, "srv_idle").await;
        for i in 0..50 {
            c.query("INSERT INTO srv_idle.t (k, v) VALUES (?, ?)", QueryParams { values: vec![Value::Set(int(i)), Value::Set(text(&format!("v{i}")))], ..q() })
                .await
                .unwrap();
        }
        // Not unloaded while connected.
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(n.node.get_loaded("n1").is_some());
    }
    assert!(wait_for(|| n.node.get_loaded("n1").is_none()).await, "unloaded once idle");
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    let r = rows(c.query("SELECT k, v FROM srv_idle.t", q()).await.unwrap());
    assert_eq!(r.len(), 50);
    let m = n.node.metrics("n1").unwrap();
    assert_eq!(m.loads, 2);
    assert_eq!(m.connections, 1);
    // A zero idle timeout never unloads.
    let mut keep = DbSpec::new("n4", Dialect::Scylla);
    keep.idle_timeout = Some(Duration::ZERO);
    n.catalog.insert(keep);
    drop(Client::connect(user(n.addr, "a@n4", "x")).await.unwrap());
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(n.node.get_loaded("n4").is_some());
    assert_eq!(n.node.idle_timeout("n4"), None);
    // A new idle timeout applies to the loaded database at once.
    n.node.set_idle_timeout("n4", Some(Duration::from_millis(100)));
    assert_eq!(n.node.idle_timeout("n4"), Some(Duration::from_millis(100)));
    assert!(wait_for(|| n.node.get_loaded("n4").is_none()).await, "unloaded with the new timeout");
    // The next load takes the spec's (zero: never) again.
    drop(Client::connect(user(n.addr, "a@n4", "x")).await.unwrap());
    assert_eq!(n.node.idle_timeout("n4"), None);
    // `None` falls back to the node's default.
    n.node.set_idle_timeout("n4", None);
    assert_eq!(n.node.idle_timeout("n4"), Some(Duration::from_millis(300)));
    assert!(wait_for(|| n.node.get_loaded("n4").is_none()).await);
}

/// Polls `f` until it has waited more than `n` times, then drops it, as the request of a client
/// that hung up is. True: it ended before that.
async fn cut_off<F: Future>(f: F, n: usize) -> bool {
    let mut f = std::pin::pin!(f);
    let mut left = n;
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        Poll::Ready(_) => Poll::Ready(true),
        Poll::Pending if left == 0 => Poll::Ready(false),
        Poll::Pending => {
            left -= 1;
            Poll::Pending
        }
    })
    .await
}

/// A database that moves away waits for the statements that run, and each is answered before its connection ends, also one that takes
/// seconds. What a client doesn't take of its answers keeps the database for a moment only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_that_runs_when_its_database_moves_is_answered() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&c, "srv_slow").await;
    c.query("INSERT INTO srv_slow.t (k, v) VALUES (1, 'old')", q()).await.unwrap();
    let token = rows(c.query("SELECT token(k) FROM srv_slow.t", q()).await.unwrap()).to_vec()[0][0].clone().unwrap();
    let token = i64::from_be_bytes(token.as_ref().try_into().unwrap());
    // Another statement of the row's is before it for a while.
    let loaded = n.node.get_loaded("n1").unwrap();
    let table = loaded.db.schema().table("srv_slow", "t").unwrap().id;
    let before = loaded.db.lock_partition(&table, token).await;
    let statement = c.query("UPDATE srv_slow.t SET v = 'new' WHERE k = 1 IF v = 'old'", q());
    let moves = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let node = n.node.clone();
        let released = tokio::spawn(async move { node.release("n1").await });
        tokio::time::sleep(MOVE_SPREAD + Duration::from_millis(1500)).await;
        assert!(!released.is_finished(), "it doesn't go while a statement runs");
        drop(before);
        released.await.unwrap();
    };
    let (answer, ()) = tokio::join!(statement, moves);
    assert_eq!(rows(answer.expect("it was done, and its client hears so")).to_vec()[0][0].as_deref(), Some(&[1u8][..]));
    drop(loaded);

    // Answers of some 60 MB, more than find a place in the connection's queue, and nobody reads them: neither a move nor an eviction (a
    // delete, a restore) waits long for that.
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    assert_eq!(rows(c.query("SELECT v FROM srv_slow.t", q()).await.unwrap()).to_vec(), vec![vec![Some(text("new"))]]);
    c.query(&format!("INSERT INTO srv_slow.t (k, v) VALUES (2, '{}')", "x".repeat(100 << 10)), q()).await.unwrap();
    for moves in [true, false] {
        let mut deaf = Raw::connect(n.addr).await;
        deaf.send(&envelope(4, 0, 1, 1, &startup_body(&[("CQL_VERSION", "3.0.0")]))).await;
        assert_eq!(deaf.read().await.unwrap().opcode, 3);
        let login = b"\0cassandra@n1\0pw1";
        deaf.send(&envelope(4, 0, 2, 15, &[&(login.len() as u32).to_be_bytes()[..], login].concat())).await;
        assert_eq!(deaf.read().await.unwrap().opcode, 0x10);
        for stream in 0..600 {
            deaf.send(&envelope(4, 0, stream, 7, &query_body("SELECT v FROM srv_slow.t WHERE k = 2", 0))).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let goes = async { if moves { n.node.release("n1").await } else { assert!(n.node.evict("n1").await.expect("it has clients still")) } };
        tokio::time::timeout(Duration::from_secs(4), goes).await.expect("it waits for a client that takes nothing");
    }
}

/// A database moves away while a client still has answers of some 20 MB to take, and a write's behind them. It pauses for some seconds, and
/// then has them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_pauses_has_its_answers_when_its_database_moves() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&c, "srv_pause").await;
    c.query(&format!("INSERT INTO srv_pause.t (k, v) VALUES (1, '{}')", "x".repeat(100 << 10)), q()).await.unwrap();
    drop(c);
    let mut slow = Raw::connect(n.addr).await;
    slow.send(&envelope(4, 0, 1, 1, &startup_body(&[("CQL_VERSION", "3.0.0")]))).await;
    assert_eq!(slow.read().await.unwrap().opcode, 3);
    let login = b"\0cassandra@n1\0pw1";
    slow.send(&envelope(4, 0, 2, 15, &[&(login.len() as u32).to_be_bytes()[..], login].concat())).await;
    assert_eq!(slow.read().await.unwrap().opcode, 0x10);
    const READS: i16 = 200;
    for stream in 0..READS {
        slow.send(&envelope(4, 0, stream, 7, &query_body("SELECT v FROM srv_pause.t WHERE k = 1", 0))).await;
    }
    slow.send(&envelope(4, 0, READS, 7, &query_body("INSERT INTO srv_pause.t (k, v) VALUES (2, 'x')", 0))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    n.node.release("n1").await;
    assert!(began.elapsed() < Duration::from_secs(4), "the move took {:?}", began.elapsed());
    tokio::time::sleep(Duration::from_secs(6).saturating_sub(began.elapsed())).await;
    let mut heard = std::collections::BTreeSet::new();
    while let Some(f) = slow.read().await {
        assert_eq!(f.opcode, 8);
        heard.insert(f.stream);
    }
    assert_eq!(heard, (0..=READS).collect());
}

/// A database moves away while a client still has answers of some 20 MB to take, and a write's behind them. It asks on
/// meanwhile, and has them all, and then the connection's end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_asks_on_has_its_answers_when_its_database_moves() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&c, "srv_asks").await;
    c.query(&format!("INSERT INTO srv_asks.t (k, v) VALUES (1, '{}')", "x".repeat(100 << 10)), q()).await.unwrap();
    drop(c);
    let mut slow = Raw::connect(n.addr).await;
    slow.send(&envelope(4, 0, 1, 1, &startup_body(&[("CQL_VERSION", "3.0.0")]))).await;
    assert_eq!(slow.read().await.unwrap().opcode, 3);
    let login = b"\0cassandra@n1\0pw1";
    slow.send(&envelope(4, 0, 2, 15, &[&(login.len() as u32).to_be_bytes()[..], login].concat())).await;
    assert_eq!(slow.read().await.unwrap().opcode, 0x10);
    const READS: i16 = 200;
    for stream in 0..READS {
        slow.send(&envelope(4, 0, stream, 7, &query_body("SELECT v FROM srv_asks.t WHERE k = 1", 0))).await;
    }
    slow.send(&envelope(4, 0, READS, 7, &query_body("INSERT INTO srv_asks.t (k, v) VALUES (2, 'x')", 0))).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    n.node.release("n1").await;
    assert!(began.elapsed() < Duration::from_secs(4), "the move took {:?}", began.elapsed());
    for stream in 0..20 {
        slow.send(&envelope(4, 0, 1000 + stream, 7, &query_body("SELECT v FROM srv_asks.t WHERE k = 1", 0))).await;
    }
    let mut heard = std::collections::BTreeSet::new();
    while let Some(f) = slow.read().await {
        assert_eq!(f.opcode, 8);
        heard.insert(f.stream);
    }
    assert_eq!(heard, (0..=READS).collect());
}

/// A database asked to unload by a request whose client hangs up (a delete, a restore, a setting)
/// is asleep in the end or serves again, wherever the unload was: the next client gets in and
/// finds every row.
#[tokio::test]
async fn an_unload_cut_off_anywhere_lets_the_next_client_in() {
    let mut wrong = Vec::new();
    for w in 0.. {
        let n = start(NodeConfig::default(), ListenOptions::default()).await;
        let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
        create(&c, "srv_cut").await;
        c.query("INSERT INTO srv_cut.t (k, v) VALUES (1, 'kept')", q()).await.unwrap();
        let ended = cut_off(n.node.evict("n1"), w).await;
        let next = async {
            let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await?;
            c.query("SELECT v FROM srv_cut.t WHERE k = 1", q()).await
        };
        match tokio::time::timeout(Duration::from_secs(3), next).await {
            Ok(Ok(r)) => assert_eq!(rows(r).to_vec(), vec![vec![Some(text("kept"))]], "cut at wait {w}"),
            Ok(Err(e)) => wrong.push(format!("cut at wait {w}: {e:?}")),
            Err(_) => wrong.push(format!("cut at wait {w}: the next client waits for ever")),
        }
        if ended {
            break;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A client hangs up while its database wakes, another node takes the database, and it comes back:
/// the next client gets in and finds what was written there, whether or not this node noticed
/// that it had moved. (The wake ends all the same; what one that failed leaves is
/// `a_copy_that_cant_be_written_out_doesnt_keep_its_database_shut`'s.)
#[tokio::test]
async fn a_wake_cut_off_anywhere_leaves_nothing_a_move_makes_stale() {
    let mut wrong = Vec::new();
    for noticed in [false, true] {
        for w in 0.. {
            let a = start(NodeConfig::default(), ListenOptions::default()).await;
            {
                let c = Client::connect(user(a.addr, "x@n2", "x")).await.unwrap();
                create(&c, "srv_moved").await;
                c.query("INSERT INTO srv_moved.t (k, v) VALUES (1, 'old')", q()).await.unwrap();
            }
            a.node.evict("n2").await.unwrap();
            let spec = Arc::new(DbSpec::new("n2", Dialect::Cassandra));
            if cut_off(a.node.open(&spec), w).await {
                break;
            }
            // Its lease is gone: the wake runs on, ends first and is put away.
            a.node.release("n2").await;
            let cfg = StoreConfig { node: "elsewhere".into(), ..Default::default() };
            let store = Store::start(a.store.objects().clone(), cfg).await.unwrap();
            let b = Node::new(a.catalog.clone(), store, NodeConfig::default());
            let addr = net::start(b.clone() as Arc<dyn Directory>, ListenOptions::default()).await.unwrap();
            {
                // What the cut-off wake had begun to store may still arrive first, and refuse this one once.
                let c = match Client::connect(user(addr, "x@n2", "x")).await {
                    Ok(c) => c,
                    Err(_) => Client::connect(user(addr, "x@n2", "x")).await.unwrap(),
                };
                c.query("INSERT INTO srv_moved.t (k, v) VALUES (1, 'elsewhere')", q()).await.unwrap();
            }
            b.evict("n2").await.unwrap();
            if noticed {
                for db in a.store.loaded() {
                    let _ = db.write_manifest(false).await;
                }
            }
            let next = async {
                let c = Client::connect(user(a.addr, "x@n2", "x")).await?;
                c.query("SELECT v FROM srv_moved.t WHERE k = 1", q()).await
            };
            match tokio::time::timeout(Duration::from_secs(5), next).await {
                Ok(Ok(r)) if rows(r.clone()).to_vec() == vec![vec![Some(text("elsewhere"))]] => {}
                Ok(Ok(r)) => wrong.push(format!("cut at wait {w}, noticed: {noticed}: an old state: {:?}", rows(r).to_vec())),
                Ok(Err(e)) => wrong.push(format!("cut at wait {w}, noticed: {noticed}: {e:?}")),
                Err(_) => wrong.push(format!("cut at wait {w}, noticed: {noticed}: the next client waits for ever")),
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A client gives up while its database wakes: the wake ends all the same, so the next one finds
/// it awake. Beginning again each time, a database that takes longer than its clients wait would
/// never wake.
#[tokio::test]
async fn a_wake_nobody_waits_for_still_ends() {
    let mut wrong = Vec::new();
    for w in 0.. {
        let n = start(NodeConfig::default(), ListenOptions::default()).await;
        let spec = Arc::new(DbSpec::new("n2", Dialect::Cassandra));
        if cut_off(n.node.open(&spec), w).await {
            break;
        }
        if !wait_for(|| n.node.get_loaded("n2").is_some()).await {
            wrong.push(format!("cut at wait {w}: asleep"));
        }
        if wrong.len() > 3 {
            break;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Storage takes nothing new right under these folders while this is held.
struct Down(Vec<std::path::PathBuf>);

impl Down {
    /// No new manifest of `n2`.
    fn manifests(store: &Store) -> Option<Self> {
        Self::set(vec![Self::home(store)?])
    }

    /// No new SSTable of `n2`.
    fn sstables(store: &Store) -> Option<Self> {
        let sst = Self::home(store)?.join("sst");
        let tables = std::fs::read_dir(&sst).unwrap().map(|d| d.unwrap().path());
        Self::set(tables.chain([sst.clone()]).collect())
    }

    /// Where a local store keeps it; there's nothing to take away from a bucket.
    fn home(store: &Store) -> Option<std::path::PathBuf> {
        let root = store.objects().description.strip_prefix("file://").map(|r| std::path::Path::new(r).join("nosql/db/n2"));
        if root.is_none() {
            eprintln!("skipped: needs a local store");
        }
        root
    }

    fn set(dirs: Vec<std::path::PathBuf>) -> Option<Self> {
        dirs.iter().for_each(|d| Self::mode(d, 0o555));
        let down = Down(dirs);
        // Root writes there all the same.
        let probe = down.0[0].join("probe");
        if std::fs::write(&probe, "").is_ok() {
            std::fs::remove_file(&probe).unwrap();
            eprintln!("skipped: needs a user whose folder rights count");
            return None;
        }
        Some(down)
    }

    fn mode(dir: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Down {
    fn drop(&mut self) {
        self.0.iter().for_each(|d| Self::mode(d, 0o755));
    }
}

/// What a wake whose engine failed leaves when its clean-up fails too. While storage is down the
/// database doesn't open, says so and keeps the copy. Then it opens with every row: this node's,
/// or the other node's if one had the database meanwhile.
#[tokio::test]
async fn a_copy_whose_unload_failed_is_kept_until_storage_answers() {
    for had_elsewhere in [false, true] {
        let a = start(NodeConfig::default(), ListenOptions::default()).await;
        let read = async || {
            let c = Client::connect(user(a.addr, "x@n2", "x")).await?;
            c.query("SELECT v FROM srv_copy.t", q()).await
        };
        {
            let c = Client::connect(user(a.addr, "x@n2", "x")).await.unwrap();
            create(&c, "srv_copy").await;
            c.query("INSERT INTO srv_copy.t (k, v) VALUES (1, 'here')", q()).await.unwrap();
        }
        a.node.evict("n2").await.unwrap();
        a.store.open("n2", Default::default()).await.unwrap();
        {
            let Some(_down) = Down::manifests(&a.store) else { return };
            assert!(a.store.unload("n2").await.is_err());
            assert!(read().await.is_err(), "opened without storage");
            assert!(a.store.get("n2").is_some(), "thrown away");
        }
        let mut want = vec![vec![Some(text("here"))]];
        if had_elsewhere {
            let cfg = StoreConfig { node: "elsewhere".into(), ..Default::default() };
            let b = Node::new(a.catalog.clone(), Store::start(a.store.objects().clone(), cfg).await.unwrap(), NodeConfig::default());
            let addr = net::start(b.clone() as Arc<dyn Directory>, ListenOptions::default()).await.unwrap();
            let c = Client::connect(user(addr, "x@n2", "x")).await.unwrap();
            c.query("INSERT INTO srv_copy.t (k, v) VALUES (1, 'elsewhere')", q()).await.unwrap();
            drop(c);
            b.evict("n2").await.unwrap();
            want = vec![vec![Some(text("elsewhere"))]];
        }
        let r = tokio::time::timeout(Duration::from_secs(5), read()).await.expect("waits for ever");
        assert_eq!(rows(r.unwrap_or_else(|e| panic!("had elsewhere: {had_elsewhere}: {e:?}"))).to_vec(), want);
    }
}

/// What a failed wake left holds writes only the log has, and can't be written out although storage
/// takes the log: the database opens with every row all the same.
#[tokio::test]
async fn a_copy_that_cant_be_written_out_doesnt_keep_its_database_shut() {
    let a = start(NodeConfig::default(), ListenOptions::default()).await;
    let read = async || {
        let c = Client::connect(user(a.addr, "x@n2", "x")).await?;
        c.query("SELECT v FROM srv_stuck.t", q()).await
    };
    {
        let c = Client::connect(user(a.addr, "x@n2", "x")).await.unwrap();
        create(&c, "srv_stuck").await;
        c.query("INSERT INTO srv_stuck.t (k, v) VALUES (1, 'written out')", q()).await.unwrap();
        for cql in [
            "CREATE TABLE srv_stuck.counted (k int PRIMARY KEY, n counter)",
            "CREATE TABLE srv_stuck.emptied (k int PRIMARY KEY)",
            "CREATE TABLE srv_stuck.dropped (k int PRIMARY KEY)",
            "UPDATE srv_stuck.counted SET n = n + 1 WHERE k = 1",
            "INSERT INTO srv_stuck.emptied (k) VALUES (1)",
        ] {
            c.query(cql, q()).await.unwrap();
        }
    }
    a.node.evict("n2").await.unwrap();
    {
        let spec = DbSpec::new("n2", Dialect::Cassandra);
        let storage = a.store.open("n2", spec.storage_config()).await.unwrap();
        let db = nosql_engine::Database::open(spec.config.clone(), storage).await.unwrap();
        let mut s = db.connect(Default::default());
        for cql in [
            "INSERT INTO srv_stuck.t (k, v) VALUES (2, 'in the log')",
            "UPDATE srv_stuck.t SET v = 'on a condition' WHERE k = 1 IF v = 'written out'",
            "INSERT INTO srv_stuck.t (k, v) VALUES (3, 'if there is none') IF NOT EXISTS",
            "BEGIN BATCH INSERT INTO srv_stuck.t (k, v) VALUES (4, 'batch'); INSERT INTO srv_stuck.t (k, v) VALUES (5, 'batch') APPLY BATCH",
            "UPDATE srv_stuck.counted SET n = n + 5 WHERE k = 1",
            "UPDATE srv_stuck.counted SET n = n - 2 WHERE k = 1",
            "TRUNCATE srv_stuck.emptied",
            "INSERT INTO srv_stuck.emptied (k) VALUES (2)",
            "DROP TABLE srv_stuck.dropped",
        ] {
            s.query(cql, Default::default()).await.unwrap_or_else(|e| panic!("{cql}: {e:?}"));
        }
    }
    let check = async || {
        let mut got = rows(read().await.expect("shut")).to_vec();
        got.sort();
        let mut want: Vec<_> = ["on a condition", "in the log", "if there is none", "batch", "batch"].iter().map(|v| vec![Some(text(v))]).collect();
        want.sort();
        assert_eq!(got, want);
        let c = Client::connect(user(a.addr, "x@n2", "x")).await.unwrap();
        assert_eq!(rows(c.query("SELECT n FROM srv_stuck.counted", q()).await.unwrap()).to_vec(), vec![vec![Some(Bytes::from_static(&[0, 0, 0, 0, 0, 0, 0, 4]))]]);
        assert_eq!(rows(c.query("SELECT k FROM srv_stuck.emptied", q()).await.unwrap()).to_vec(), vec![vec![Some(int(2))]]);
        assert!(c.query("SELECT k FROM srv_stuck.dropped", q()).await.is_err());
    };
    {
        let Some(_down) = Down::sstables(&a.store) else { return };
        tokio::time::timeout(Duration::from_secs(5), check()).await.expect("waits for ever");
    }
    a.node.evict("n2").await.unwrap();
    check().await;
}

/// How an unload that disconnects everybody fails.
#[derive(Clone, Copy, Debug)]
enum Fails {
    /// The tables can't be written out: the database takes writes again at once.
    Tables,
    /// Nor can the manifest: it takes them again once storage answers.
    Manifest,
    /// Something still uses the database after everybody was told to leave.
    InUse,
}

/// A database whose unload failed after its clients were disconnected serves again: whoever comes
/// next gets in, stays in and finds every row, over CQL and the DynamoDB API.
#[tokio::test]
async fn an_unload_that_fails_after_the_disconnect_lets_the_next_client_in() {
    let one = async |fails: Fails| -> Result<(), String> {
        let n = start(NodeConfig { alternator_domain: Some("db.test".into()), ..Default::default() }, ListenOptions::default()).await;
        let http = nosql_server::alternator::start(n.node.clone(), Default::default(), "127.0.0.1:0".parse().unwrap()).await.unwrap();
        let c = Client::connect(user(n.addr, "x@n2", "x")).await.unwrap();
        create(&c, "srv_back").await;
        c.query("INSERT INTO srv_back.t (k, v) VALUES (1, 'kept')", q()).await.unwrap();
        // A first clean unload, so that its folders exist.
        n.node.evict("n2").await.unwrap();
        let c = Client::connect(user(n.addr, "x@n2", "x")).await.unwrap();
        let mut want = vec![vec![Some(text("kept"))]];
        if matches!(fails, Fails::Tables) {
            c.query("INSERT INTO srv_back.t (k, v) VALUES (2, 'in memory')", q()).await.unwrap();
            want.push(vec![Some(text("in memory"))]);
            want.sort();
        }
        let loaded = n.node.get_loaded("n2").unwrap();
        {
            let (_down, _lease) = match fails {
                Fails::Tables => (Some(Down::sstables(&n.store).ok_or("skipped")?), None),
                Fails::Manifest => (Some(Down::manifests(&n.store).ok_or("skipped")?), None),
                Fails::InUse => (None, Some(nosql_server::Lease::acquire(&loaded).unwrap())),
            };
            assert!(n.node.evict("n2").await.is_err(), "{fails:?}: unloaded");
            assert!(c.query("SELECT key FROM system.local", q()).await.is_err(), "{fails:?}: its client is still there");
            assert_eq!(loaded.is_closed(), matches!(fails, Fails::Manifest), "{fails:?}");
        }
        let next = async {
            let c = Client::connect(user(n.addr, "x@n2", "x")).await?;
            let mut got = rows(c.query("SELECT v FROM srv_back.t", q()).await?).to_vec();
            got.sort();
            assert_eq!(got, want, "{fails:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
            c.query("SELECT key FROM system.local", q()).await
        };
        let cql = tokio::time::timeout(Duration::from_secs(5), next).await;
        let r = reqwest::Client::new()
            .post(format!("http://{http}/"))
            .header("Host", "n2.db.test")
            .header("Content-Type", "application/x-amz-json-1.0")
            .header("X-Amz-Target", "DynamoDB_20120810.ListTables")
            .body("{}")
            .send()
            .await
            .unwrap();
        let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
        assert!(Arc::ptr_eq(&loaded, &n.node.get_loaded("n2").unwrap()), "{fails:?}: loaded anew");
        match cql {
            Ok(Ok(_)) if status == 200 => Ok(()),
            cql => Err(format!("{fails:?}: CQL: {:?}; HTTP: {status} {body}", cql.map(|r| r.map(|_| "ok")))),
        }
    };
    let (a, b, c) = tokio::join!(one(Fails::Tables), one(Fails::Manifest), one(Fails::InUse));
    let wrong: Vec<_> = [a, b, c].into_iter().filter_map(Result::err).filter(|e| e != "skipped").collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Nobody loads a database while somebody holds its turn to change what's stored. Who waited gets
/// it as the catalog has it afterwards, or is refused if it's gone.
#[tokio::test]
async fn nobody_loads_a_database_whose_turn_is_held() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let spec = Arc::new(DbSpec::new("n2", Dialect::Cassandra));
    for gone in [false, true] {
        let held = n.node.evict_held("n2").await.unwrap();
        let mut opening = std::pin::pin!(n.node.open(&spec));
        assert!(tokio::time::timeout(Duration::from_millis(300), &mut opening).await.is_err(), "gone: {gone}");
        if gone {
            n.catalog.remove("n2");
        } else {
            n.catalog.insert(DbSpec { read_only: true, ..DbSpec::clone(&spec) });
        }
        drop(held);
        match tokio::time::timeout(Duration::from_secs(5), opening).await.expect("waits for ever") {
            Ok(l) => assert!(!gone && l.spec.read_only),
            Err(e) => assert!(gone, "{e:#}"),
        }
    }
    assert!(n.node.get_loaded("n2").is_none());
}

#[tokio::test]
async fn evict_disconnects_with_status_change() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&c, "srv_ev").await;
    c.query("INSERT INTO srv_ev.t (k, v) VALUES (1, 'kept')", q()).await.unwrap();
    let mut events = c.register(&[EventType::StatusChange]).await.unwrap();
    let other = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    assert!(n.node.evict("n1").await.unwrap());
    let e = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
    assert_eq!(e, Event::StatusChange { change: StatusChangeType::Down, node: "127.0.0.1:9042".parse().unwrap() });
    assert!(c.query("SELECT key FROM system.local", q()).await.is_err());
    assert!(other.query("SELECT key FROM system.local", q()).await.is_err());
    assert!(n.node.get_loaded("n1").is_none());
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    let r = rows(c.query("SELECT v FROM srv_ev.t WHERE k = 1", q()).await.unwrap());
    assert_eq!(r.to_vec(), vec![vec![Some(text("kept"))]]);
    // Evicting or unloading something not loaded is a no-op.
    assert!(!n.node.evict("n3").await.unwrap());
    assert!(!n.node.unload("nope").await.unwrap());
    // Announcements reach registered connections.
    let mut topo = c.register(&[EventType::TopologyChange]).await.unwrap();
    let addr: std::net::SocketAddr = "10.1.2.3:9042".parse().unwrap();
    assert!(n.node.announce("n1", nosql_engine::Event::TopologyChange { change: "MOVED_NODE", address: addr }));
    let e = tokio::time::timeout(Duration::from_secs(5), topo.recv()).await.unwrap().unwrap();
    assert_eq!(e, Event::TopologyChange { change: nosql_proto::event::TopologyChangeType::MovedNode, node: addr });
    assert!(!n.node.announce("n3", nosql_engine::Event::StatusChange { change: "UP", address: addr }));
}

#[tokio::test]
async fn read_only_databases() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "a@n3", "x")).await.unwrap();
    assert_eq!(rows(c.query("SELECT key FROM system.local", q()).await.unwrap()).len(), 1);
    let e = server_error(
        c.query("CREATE KEYSPACE srv_ro WITH replication = {'class': 'NetworkTopologyStrategy', 'replication_factor': 1}", q()).await.unwrap_err(),
    );
    assert_eq!((e.code, e.message.as_str()), (code::UNAUTHORIZED, "This database is read-only"));
    // Role and permission statements too; listing works.
    let c = Client::connect(user(n.addr, "admin@n5", "pw5")).await.unwrap();
    for cql in ["CREATE ROLE r WITH PASSWORD = 'r' AND LOGIN = true", "GRANT SELECT ON ALL KEYSPACES TO admin", "ALTER ROLE admin WITH PASSWORD = 'x'"] {
        let e = server_error(c.query(cql, q()).await.unwrap_err());
        assert_eq!((e.code, e.message.as_str()), (code::UNAUTHORIZED, "This database is read-only"), "{cql}");
    }
    assert!(!rows(c.query("LIST ROLES", q()).await.unwrap()).is_empty());
    c.query("LIST ALL PERMISSIONS", q()).await.unwrap();
    // The node switches a loaded database live, without reconnecting.
    assert!(n.node.set_read_only("n5", false));
    c.query("CREATE ROLE r WITH PASSWORD = 'r' AND LOGIN = true", q()).await.unwrap();
    assert!(n.node.set_read_only("n5", true));
    let e = server_error(c.query("DROP ROLE r", q()).await.unwrap_err());
    assert_eq!(e.message, "This database is read-only");
    assert!(!n.node.set_read_only("nope", true));
    // The platform credential is the engine's superuser role.
    let e = server_error(Client::connect(user(n.addr, "admin@n5", "wrong")).await.unwrap_err());
    assert_eq!((e.code, e.message.as_str()), (code::BAD_CREDENTIALS, "Provided username admin and/or password are incorrect"));
}

#[tokio::test]
async fn metrics_per_database() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    c.query("SELECT key FROM system.local", q()).await.unwrap();
    assert!(c.query("SELEC", q()).await.is_err());
    let m = n.node.metrics("n1").unwrap();
    assert_eq!(m.connections, 1);
    assert_eq!(m.connections_total, 1);
    assert!(m.requests >= 2, "{m:?}");
    assert!(m.errors >= 1, "{m:?}");
    assert!(m.bytes_in > 50 && m.bytes_out > 100, "{m:?}");
    drop(c);
    assert!(wait_for(|| n.node.metrics("n1").unwrap().connections == 0).await);
    assert!(n.node.metrics("n2").is_none());
    assert_eq!(n.node.all_metrics().len(), 1);
}

#[tokio::test]
async fn single_mode_default_database() {
    let cfg = NodeConfig { default_db: Some("n2".into()), ..Default::default() };
    let n = start(cfg, ListenOptions::default()).await;
    // No SNI, no credentials: the default database, which allows everyone.
    let c = Client::connect(cfg_v(n.addr)).await.unwrap();
    assert_eq!(c.supported(), &nosql_proto::supported::cassandra());
    assert_eq!(rows(c.query("SELECT key FROM system.local", q()).await.unwrap()).len(), 1);
    // Every connection without SNI lands there (READY comes before any credentials).
    let c = Client::connect(user(n.addr, "cassandra@n1", "pw1")).await.unwrap();
    create(&c, "srv_sm").await;
    let d = Client::connect(cfg_v(n.addr)).await.unwrap();
    assert_eq!(rows(d.query("SELECT v FROM srv_sm.t", q()).await.unwrap()).len(), 0);
    assert!(n.node.get_loaded("n1").is_none());
    // Users without a database go to the default; users naming one go there.
    let dir: Arc<dyn Directory> = n.node.clone();
    assert_eq!(dir.route_user("bob").await.unwrap().unwrap().0.id, "n2");
    assert_eq!(dir.route_user("bob@n1").await.unwrap().unwrap().0.id, "n1");
    let (spec, role) = dir.route_user("bob@nope").await.unwrap().unwrap();
    assert_eq!((spec.id.as_str(), role.as_str()), ("n2", "bob@nope"));
}

/// A catalog that can't be asked just now.
struct Unread;

impl Catalog for Unread {
    fn lookup(&self, _: &str) -> futures::future::BoxFuture<'_, anyhow::Result<Option<DbSpec>>> {
        Box::pin(async { Err(anyhow::anyhow!("no answer")) })
    }
}

/// Whether there is such a database can't be told: nobody is let in, and nobody hears that their credentials are bad.
#[tokio::test]
async fn a_login_that_cant_be_looked_up_is_to_be_tried_again() {
    let node = Node::new(Arc::new(Unread), store("unread").await, NodeConfig::default());
    let addr = net::start(node as Arc<dyn Directory>, ListenOptions::default()).await.unwrap();
    let e = server_error(Client::connect(user(addr, "cassandra@n1", "pw1")).await.expect_err("nobody is let in"));
    assert_eq!(e.code, code::SERVER_ERROR, "{e:?}");
}

fn cfg_v(addr: std::net::SocketAddr) -> ClientConfig {
    ClientConfig::new(addr.to_string())
}

#[tokio::test]
async fn token_routing() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let dir: Arc<dyn Directory> = n.node.clone();
    assert_eq!(dir.route_token(Some("n1_tok1")).await.unwrap().unwrap().id, "n1");
    assert!(dir.route_token(Some("n1_wrong")).await.unwrap().is_none());
    assert!(dir.route_token(Some("n2_tok1")).await.unwrap().is_none(), "n2 has no tokens");
    assert!(dir.route_token(None).await.unwrap().is_none());
}

/// A client has its place until its login: one that doesn't log in is let go when that is lost, and one that did stays.
#[tokio::test]
async fn who_does_not_log_in_is_let_go() {
    let n = start(NodeConfig::default(), ListenOptions::default()).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let node = n.node.clone();
    tokio::spawn(async move {
        let places = roll_sign_in::SignIns::new("test", 10);
        while let Ok((sock, peer)) = l.accept().await {
            let accepted = nosql_server::conn::Accepted { peer, sni: None, shard_aware: false, tls: None, certificate: None };
            tokio::spawn(nosql_server::conn::serve_placed(Box::new(sock), accepted, node.clone(), places.enter(peer.ip(), Duration::from_millis(1500)).into()));
        }
    });
    let mut c = ClientConfig::new(addr.to_string()).version(Version::V4);
    c.credentials = Some(("cassandra@n1".into(), "pw1".into()));
    let logged_in = Client::connect(c).await.unwrap();
    let mut asks = Raw::connect(addr).await;
    asks.send(&envelope(4, 0, 1, 5, &[])).await;
    assert_eq!(asks.read().await.unwrap().opcode, 6);
    assert!(tokio::time::timeout(Duration::from_secs(5), asks.closed()).await.expect("let go"));
    logged_in.query("SELECT key FROM system.local", q()).await.unwrap();

    // Nor is anything left of one that doesn't take what it asked for.
    use tokio::io::AsyncWriteExt;
    let (mut takes_nothing, theirs) = tokio::io::duplex(64);
    let accepted = nosql_server::conn::Accepted { peer: addr, sni: None, shard_aware: false, tls: None, certificate: None };
    let place = roll_sign_in::SignIns::new("test", 10).enter(addr.ip(), Duration::from_millis(300)).into();
    let served = tokio::spawn(nosql_server::conn::serve_placed(Box::new(theirs), accepted, n.node.clone(), place));
    takes_nothing.write_all(&envelope(4, 0, 1, 5, &[])).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), served).await.expect("let go").unwrap();
    let gone = async { while takes_nothing.write_all(&[0]).await.is_ok() {} };
    tokio::time::timeout(Duration::from_secs(5), gone).await.expect("its connection is closed");
}
