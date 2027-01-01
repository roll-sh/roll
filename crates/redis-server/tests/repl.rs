//! Read replicas, WAIT, storage-tailing replicas, resync and promotion.

use bytes::Bytes;
use redis_engine::{Client, Config, Reply};
use redis_server::Database;
use redis_server::client::RespClient;
use redis_server::persist::{self, Objects, Shipper, ShipperConfig};
use redis_server::repl::{self, Follower, PrimaryMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

fn objects(name: &str) -> Objects {
    persist::test_objects(name)
}

fn run(db: &Database, c: &mut Client, line: &str) -> Reply {
    let args: Vec<Bytes> = line.split(' ').map(|s| Bytes::copy_from_slice(s.as_bytes())).collect();
    db.engine(0).call(c, &args).unwrap_reply()
}

async fn repl_server(map: Arc<PrimaryMap>, durable: u64) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(repl::serve(l, map, "s3cret".into(), Arc::new(move |_: &str| durable)));
    addr
}

async fn eventually(mut f: impl FnMut() -> bool) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

#[tokio::test]
async fn streaming_replica_and_wait() {
    let primary = Database::new("p", Config::default(), 1);
    let map = Arc::new(PrimaryMap::default());
    let backlog = map.add(primary.clone(), 1 << 20);
    let addr = repl_server(map, 0).await;

    let replica_db = Database::new("p", Config::default(), 1);
    let f = Follower::new(replica_db.clone());
    tokio::spawn(f.clone().stream(addr, "p".into(), "s3cret".into(), None));

    let mut c = Client::new(1);
    run(&primary, &mut c, "SET a 1");
    run(&primary, &mut c, "SELECT 2");
    run(&primary, &mut c, "SET b 2 PX 100000");
    run(&primary, &mut c, "INCRBYFLOAT f 1.5");
    let end = primary.stream_offset();
    // WAIT 1 returns once the replica acknowledged everything written so far.
    let n = repl::wait_acks(&backlog, end, 1, Duration::from_secs(5)).await;
    assert_eq!(n, 1);
    assert_eq!(f.applied(), end);

    let mut rc = Client::new(2);
    assert_eq!(run(&replica_db, &mut rc, "GET a"), Reply::bulk(b"1"));
    run(&replica_db, &mut rc, "SELECT 2");
    assert_eq!(run(&replica_db, &mut rc, "GET f"), Reply::bulk(b"1.5"));
    assert!(matches!(run(&replica_db, &mut rc, "PTTL b"), Reply::Int(t) if t > 90_000));
    // Read-only.
    assert_eq!(run(&replica_db, &mut rc, "SET x 1"), Reply::error("READONLY You can't write against a read only replica."));

    // Failover: promote, and the new primary is writable and continues the stream offset.
    f.promote();
    assert_eq!(run(&replica_db, &mut rc, "SET x 1"), Reply::Ok);
    assert!(replica_db.stream_offset() > end);
}

#[tokio::test]
async fn wait_over_resp() {
    let primary = Database::new("p", Config::default(), 1);
    let map = Arc::new(PrimaryMap::default());
    map.add(primary.clone(), 1 << 20);
    let raddr = repl_server(map, 0).await;
    let addr = redis_server::start_single(primary.clone(), None).await.unwrap();
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
    // No replica yet: times out with 0.
    assert_eq!(c.cmd(["WAIT", "1", "50"]).await.unwrap(), Reply::Int(0));
    let f = Follower::new(Database::new("p", Config::default(), 1));
    tokio::spawn(f.clone().stream(raddr, "p".into(), "s3cret".into(), None));
    assert_eq!(c.cmd(["SET", "k", "v2"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["WAIT", "1", "5000"]).await.unwrap(), Reply::Int(1));
    assert_eq!(c.cmd(["WAIT", "0", "0"]).await.unwrap(), Reply::Int(1));
}

#[tokio::test]
async fn bad_secret_is_refused() {
    let primary = Database::new("p", Config::default(), 1);
    let map = Arc::new(PrimaryMap::default());
    map.add(primary, 1 << 20);
    let addr = repl_server(map, 0).await;
    let mut c = RespClient::connect(addr).await.unwrap();
    assert_eq!(c.cmd(["REPLICATE", "p", "0", "nope"]).await.unwrap(), Reply::error("NOAUTH bad replication secret"));
}

#[tokio::test]
async fn resync_from_storage_when_backlog_is_outrun() {
    let o = objects("resync");
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { flush_interval: Duration::from_secs(3600), ..Default::default() }).await.unwrap();
    let primary = Database::new("p", Config::default(), 1);
    shipper.attach(&primary, Default::default()).await.unwrap();
    // A tiny backlog: the replica can't catch up from offset 0 through it.
    let map = Arc::new(PrimaryMap::default());
    map.add(primary.clone(), 64);
    let mut c = Client::new(1);
    for i in 0..200 {
        run(&primary, &mut c, &format!("SET k{i} {i}"));
    }
    shipper.flush().await.unwrap();
    let durable = primary.stream_offset();
    let addr = repl_server(map, durable).await;

    let f = Follower::new(Database::new("p", Config::default(), 1));
    tokio::spawn(f.clone().stream(addr, "p".into(), "s3cret".into(), Some(o.clone())));
    eventually(|| f.connected.load(std::sync::atomic::Ordering::SeqCst)).await;
    assert_eq!(f.applied(), durable);
    run(&primary, &mut c, "SET after resync");
    let end = primary.stream_offset();
    eventually(|| f.applied() == end).await;
    assert_eq!(f.db.total_keys(), 201);
}

#[tokio::test]
async fn storage_tailing_replica() {
    let o = objects("tail");
    let shipper = Shipper::start("n1", o.clone(), ShipperConfig { flush_interval: Duration::from_millis(10), ..Default::default() }).await.unwrap();
    let primary = Database::new("p", Config::default(), 1);
    let m = persist::restore(&o, &primary, None).await.unwrap();
    shipper.attach(&primary, m).await.unwrap();

    let f = Follower::new(Database::new("p", Config::default(), 1));
    tokio::spawn(f.clone().tail_storage(o.clone(), "p".into(), Duration::from_millis(10)));
    let mut c = Client::new(1);
    for i in 0..50 {
        run(&primary, &mut c, &format!("SET k{i} {i}"));
    }
    let end = primary.stream_offset();
    eventually(|| f.applied() == end).await;
    assert_eq!(f.db.total_keys(), 50);
    run(&primary, &mut c, "DEL k0");
    let end = primary.stream_offset();
    eventually(|| f.applied() == end).await;
    assert_eq!(f.db.total_keys(), 49);
}

/// `redis-cli` quoting, for script bodies.
fn run_quoted(db: &Database, c: &mut Client, line: &str) -> Reply {
    let args: Vec<Bytes> = redis_server::client::args(line).into_iter().map(Bytes::from).collect();
    db.engine(0).call(c, &args).unwrap_reply()
}

#[tokio::test]
async fn scripts_and_functions_replicate_as_their_effects() {
    let primary = Database::new("p", Config::default(), 1);
    let map = Arc::new(PrimaryMap::default());
    let backlog = map.add(primary.clone(), 1 << 20);
    let addr = repl_server(map, 0).await;
    let replica_db = Database::new("p", Config::default(), 1);
    let f = Follower::new(replica_db.clone());
    tokio::spawn(f.clone().stream(addr, "p".into(), "s3cret".into(), None));

    let mut c = Client::new(1);
    // Non-deterministic writes replicate as what they did, not as the script.
    let r = run_quoted(&primary, &mut c, "EVAL \"redis.call('SET', 'r', math.random(1000000)) redis.call('RPUSH', 'l', redis.call('TIME')[1]) return redis.call('GET', 'r')\" 0");
    let Reply::Bulk(r) = r else { panic!("{r:?}") };
    run_quoted(&primary, &mut c, "EVAL \"redis.set_repl(redis.REPL_NONE) redis.call('SET', 'local_only', 1)\" 0");
    let lib = "FUNCTION LOAD \"#!lua name=lib\nredis.register_function('incr2', function(keys) redis.call('INCR', keys[1]) return redis.call('INCR', keys[1]) end)\"";
    assert_eq!(run_quoted(&primary, &mut c, lib), Reply::bulk(b"lib"));
    assert_eq!(run_quoted(&primary, &mut c, "FCALL incr2 1 n"), Reply::Int(2));
    let end = primary.stream_offset();
    assert_eq!(repl::wait_acks(&backlog, end, 1, Duration::from_secs(5)).await, 1);

    let mut rc = Client::new(2);
    assert_eq!(run(&replica_db, &mut rc, "GET r"), Reply::Bulk(r));
    assert_eq!(run(&replica_db, &mut rc, "LLEN l"), Reply::Int(1));
    assert_eq!(run(&replica_db, &mut rc, "EXISTS local_only"), Reply::Int(0));
    assert_eq!(run(&replica_db, &mut rc, "GET n"), Reply::bulk(b"2"));
    // The library itself replicated: read-only functions run on the replica, writing ones don't.
    assert!(matches!(run_quoted(&replica_db, &mut rc, "FCALL incr2 1 n"), Reply::Error(e) if e.starts_with("READONLY")));
    assert_eq!(run_quoted(&replica_db, &mut rc, "FUNCTION LIST"), run_quoted(&primary, &mut c, "FUNCTION LIST"));

    run_quoted(&primary, &mut c, "FUNCTION DELETE lib");
    let end = primary.stream_offset();
    assert_eq!(repl::wait_acks(&backlog, end, 1, Duration::from_secs(5)).await, 1);
    assert_eq!(run_quoted(&replica_db, &mut rc, "FUNCTION LIST"), Reply::Array(vec![]));
}

/// Redis' `master_repl_offset`: nothing counts until a primary has a replication backlog
/// (created for its first replica, under a new replication id); from then on it follows the
/// stream, and PSYNC speaks it while the stream keeps its own positions.
#[tokio::test]
async fn replication_offset_starts_with_the_backlog() {
    let db = Database::new("o", Config::default(), 1);
    let mut c = Client::new(1);
    run(&db, &mut c, "SET a 1");
    run(&db, &mut c, "SET b 2");
    assert_eq!(db.repl_offset(), 0);
    let before = db.stream_offset();
    assert!(before > 0);
    let replid = db.replid.lock().clone();

    let conf = redis_engine::commands::replication::ReplicaConf::default();
    let args: Vec<Bytes> = ["PSYNC", "?", "-1"].iter().map(|s| Bytes::from_static(s.as_bytes())).collect();
    let start = repl::psync::start(&db, &args, &conf).await.unwrap_or_else(|_| panic!("psync"));
    let preamble = String::from_utf8_lossy(&start.preamble).into_owned();
    let new_id = db.replid.lock().clone();
    assert_ne!(new_id, replid, "a backlog created from scratch starts a new history");
    assert!(preamble.starts_with(&format!("+FULLRESYNC {new_id} 0\r\n")), "{preamble:?}");
    assert_eq!(start.offset, before, "the stream continues from its own position");

    run(&db, &mut c, "SET c 3");
    let grown = db.stream_offset() - before;
    assert_eq!(db.repl_offset(), grown);
    // A partial resync at a replication offset reads the backlog at the stream position.
    let args: Vec<Bytes> = vec![Bytes::from_static(b"PSYNC"), Bytes::from(new_id.clone()), Bytes::from("1")];
    let start = repl::psync::start(&db, &args, &conf).await.unwrap_or_else(|_| panic!("psync"));
    assert!(String::from_utf8_lossy(&start.preamble).starts_with("+CONTINUE"));
    assert_eq!(start.offset, before);

    // Freed after repl-backlog-ttl without replicas: the offset stays, under a new id.
    let b = db.backlog.lock().clone().unwrap();
    b.idle_since.store(0, std::sync::atomic::Ordering::Relaxed);
    repl::psync::backlog_ttl_cron(&db, 3600, redis_engine::util::now_ms());
    assert!(db.backlog.lock().is_none());
    assert_ne!(*db.replid.lock(), new_id);
    run(&db, &mut c, "SET d 4");
    assert_eq!(db.repl_offset(), grown);
}

/// A server whose commands reach public addresses only (`rule`), or any, and a client of it.
async fn linking(rule: bool) -> (Arc<Database>, SocketAddr, RespClient) {
    let cfg = Config { refused_addr: rule.then_some(roll_net::private_ip as fn(std::net::IpAddr) -> bool), ..Config::default() };
    let db = Database::new("links", cfg, 1);
    db.start_cron();
    let addr = redis_server::start_single(db.clone(), None).await.unwrap();
    (db, addr, RespClient::connect(addr).await.unwrap())
}

/// Whether anything connects to `l` within `ms`.
async fn connected(l: &tokio::net::TcpListener, ms: u64) -> bool {
    tokio::time::timeout(Duration::from_millis(ms), l.accept()).await.is_ok()
}

/// REPLICAOF: an address is refused at once, a name when its link looks it up, on every reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_to_public_addresses_only() {
    let primary = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = primary.local_addr().unwrap().port().to_string();

    let (db, _, mut c) = linking(true).await;
    for host in ["127.0.0.1", "::ffff:10.0.0.1", "169.254.169.254"] {
        assert_eq!(c.cmd(["REPLICAOF", host, &port]).await.unwrap(), Reply::Error("ERR the primary's host has to be a public address".into()), "{host}");
    }
    assert!(db.upstream.lock().is_none());
    assert_eq!(c.cmd(["REPLICAOF", "localhost", &port]).await.unwrap(), Reply::Ok);
    // It tries again every second.
    assert!(!connected(&primary, 2500).await);
    let Reply::Bulk(info) = c.cmd(["INFO", "replication"]).await.unwrap() else { panic!("no INFO") };
    assert!(String::from_utf8_lossy(&info).contains("master_link_status:down"));
    assert_eq!(c.cmd(["REPLICAOF", "NO", "ONE"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);

    let (_, _, mut c) = linking(false).await;
    assert_eq!(c.cmd(["REPLICAOF", "localhost", &port]).await.unwrap(), Reply::Ok);
    assert!(connected(&primary, 5000).await);
}

/// FAILOVER: a replica says itself where it is. Handed over to one that isn't at a public address,
/// the server connects nowhere and is the primary again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failover_to_public_addresses_only() {
    for rule in [true, false] {
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = target.local_addr().unwrap().port().to_string();
        let (db, addr, mut c) = linking(rule).await;
        let mut replica = RespClient::connect(addr).await.unwrap();
        assert_eq!(replica.cmd(["REPLCONF", "ip-address", "127.0.0.1", "listening-port", &port]).await.unwrap(), Reply::Ok);
        assert!(matches!(replica.cmd(["PSYNC", "?", "-1"]).await.unwrap(), Reply::Status(s) if s.starts_with("FULLRESYNC")));
        eventually(|| redis_server::repl::psync::redis_replica_count(&db) == 1).await;
        assert_eq!(c.cmd(["FAILOVER", "TO", "127.0.0.1", &port, "FORCE", "TIMEOUT", "50"]).await.unwrap(), Reply::Ok);
        assert_eq!(connected(&target, if rule { 2500 } else { 10_000 }).await, !rule);
        if rule {
            assert!(db.failover.lock().is_none() && db.upstream.lock().is_none());
            assert_eq!(c.cmd(["SET", "k", "v"]).await.unwrap(), Reply::Ok);
        }
    }
}

/// A database that follows a server holds what that one holds: its own memory limit removes nothing, or
/// it would be another data set, under the same offset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_replica_evicts_nothing() {
    use redis_server::repl::psync;
    let out = Database::new("outside", Default::default(), 1);
    let up = redis_server::start_single(out.clone(), None).await.unwrap();
    let mut c = Client::new(1);
    run(&out, &mut c, "SET first v");
    let mut cfg = Config { maxmemory: 4 << 20, ..Default::default() };
    cfg.maxmemory_policy = redis_engine::config::Policy::AllKeysLru;
    let db = Database::new("a", cfg, 1);
    let link = psync::follow(&db, up.ip().to_string(), up.port(), 0);
    eventually(|| link.connected.load(std::sync::atomic::Ordering::SeqCst)).await;
    let v = "x".repeat(10_000);
    // (More than it may have, but not by far.)
    for i in 0..430 {
        run(&out, &mut c, &format!("SET k{i} {v}"));
    }
    eventually(|| db.total_keys() == 431).await;
    assert!(db.used_memory() > 4 << 20);
    let mut reader = Client::new(2);
    for i in 0..50 {
        assert_eq!(run(&db, &mut reader, &format!("STRLEN k{i}")), Reply::Int(10_000));
    }
    assert_eq!((db.total_keys(), db.repl_offset()), (431, out.repl_offset()));
}

/// What a primary goes on sending has to fit as well. The link ends when it doesn't, the reason is said,
/// and what's here stays as it is. Once the primary has less, asking again brings that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_primary_that_outgrows_its_replica_is_refused() {
    use redis_server::repl::psync;
    use std::sync::atomic::Ordering::SeqCst;
    let out = Database::new("outside", Default::default(), 1);
    let up = redis_server::start_single(out.clone(), None).await.unwrap();
    let mut c = Client::new(1);
    run(&out, &mut c, "SET first v");
    let max = 4 << 20;
    let db = Database::new("a", Config { maxmemory: max as u64, ..Default::default() }, 1);
    let link = psync::follow(&db, up.ip().to_string(), up.port(), 0);
    eventually(|| link.connected.load(SeqCst)).await;
    let v = "x".repeat(10_000);
    for by in [440, 3000] {
        for i in 0..by {
            run(&out, &mut c, &format!("SET k{i} {v}"));
            if i % 100 == 99 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        if by == 440 {
            // A little over, and not for long.
            eventually(|| db.total_keys() == 441).await;
            assert!(db.used_memory() > max);
            run(&out, &mut c, "FLUSHALL");
            eventually(|| db.total_keys() == 0).await;
            assert!(link.connected.load(SeqCst) && link.refused.lock().is_none());
        }
    }
    eventually(|| link.refused.lock().is_some()).await;
    let why = link.refused.lock().clone().unwrap();
    assert_eq!(why, "the primary's data takes more than the 4 MB of memory this database may have");
    let (keys, used) = (db.total_keys(), db.used_memory());
    assert!(!link.connected.load(SeqCst) && keys > 400 && used < max * 2, "{keys} keys, {used} bytes");
    assert_eq!(run(&db, &mut Client::new(2), "STRLEN k5"), Reply::Int(10_000));
    // Less by now.
    run(&out, &mut c, "FLUSHALL");
    run(&out, &mut c, "SET last v");
    link.stop();
    let link = psync::follow(&db, up.ip().to_string(), up.port(), 0);
    eventually(|| link.connected.load(SeqCst) && db.total_keys() == 1).await;
    assert_eq!((run(&db, &mut Client::new(2), "GET last"), db.repl_offset()), (Reply::bulk(b"v"), out.repl_offset()));
}

/// A command that never ends is more than fits at some point, and not kept until then and beyond.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_without_an_end_is_refused() {
    use redis_server::repl::psync;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    // An empty primary, which then begins a value of half a gigabyte.
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = sent.clone();
    tokio::spawn(async move {
        let (mut rd, mut wr) = l.accept().await.unwrap().0.into_split();
        let mut lines = BufReader::new(&mut rd).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            match line.to_ascii_lowercase().as_str() {
                "ping" => wr.write_all(b"+PONG\r\n").await.unwrap(),
                "replconf" => wr.write_all(b"+OK\r\n").await.unwrap(),
                "psync" => break,
                _ => {}
            }
        }
        let rdb = redis_server::snapshot::RdbCodec;
        let mut empty = Vec::new();
        persist::SnapshotCodec::save(&rdb, &Database::new("e", Default::default(), 1).engine(0), &mut empty).unwrap();
        wr.write_all(format!("+FULLRESYNC {} 0\r\n${}\r\n", "a".repeat(40), empty.len()).as_bytes()).await.unwrap();
        wr.write_all(&empty).await.unwrap();
        wr.write_all(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$536870912\r\n").await.unwrap();
        let piece = vec![b'x'; 64 << 10];
        while count.load(std::sync::atomic::Ordering::SeqCst) < 400 << 20 && wr.write_all(&piece).await.is_ok() {
            count.fetch_add(piece.len(), std::sync::atomic::Ordering::SeqCst);
        }
    });
    let db = Database::new("a", Config { maxmemory: 4 << 20, ..Default::default() }, 1);
    let link = psync::follow(&db, up.ip().to_string(), up.port(), 0);
    eventually(|| link.refused.lock().is_some()).await;
    assert_eq!(link.refused.lock().as_deref(), Some("the primary's data takes more than the 4 MB of memory this database may have"));
    // (What's on its way between the two counts too.)
    assert!(sent.load(std::sync::atomic::Ordering::SeqCst) < 40 << 20);
    assert_eq!(db.total_keys(), 0);
}

/// A database that follows a server and is followed itself says nothing of its own in between: all three
/// count alike, however long nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_follows_adds_nothing_to_the_stream() {
    use redis_server::repl::psync;
    let dbs = ["first", "second", "third"].map(|id| Database::new(id, Default::default(), 1));
    let mut above: Option<SocketAddr> = None;
    for db in &dbs {
        db.start_cron();
        let at = redis_server::start_single(db.clone(), None).await.unwrap();
        if let Some(up) = above.replace(at) {
            let link = psync::follow(db, up.ip().to_string(), up.port(), at.port());
            for _ in 0..500 {
                if link.connected.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    // (A message for who listens here.)
    run(&dbs[1], &mut Client::new(1), "PUBLISH channel message");
    // Longer than the time between two PINGs.
    tokio::time::sleep(Duration::from_secs(psync::PING_PERIOD_S + 2)).await;
    run(&dbs[0], &mut Client::new(1), "SET k v");
    for _ in 0..500 {
        if dbs[2].total_keys() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let [first, second, third] = dbs.each_ref().map(|d| d.repl_offset());
    assert!(first > 0);
    assert_eq!((second, third), (first, first));
}
