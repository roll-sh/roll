//! Databases whose home is the same core: what one of them waits for holds up no other.

use redis_engine::{Config, Reply};
use redis_server::client::RespClient;
use redis_server::{Database, start_single};
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn start(id: &str, config: Config) -> (Arc<Database>, String) {
    // SAFETY: before any core started, and every test here sets the same.
    unsafe { std::env::set_var("ROLL_CORES", "1") };
    let db = Database::new(id, config, 1);
    db.start_cron();
    let addr = start_single(db.clone(), None).await.unwrap().to_string();
    (db, addr)
}

/// Runs for about so long, in a script that wrote nothing.
fn script(ms: u64) -> String {
    format!("local t = redis.call('TIME') local stop = t[1] * 1000000 + t[2] + {ms}000 while true do t = redis.call('TIME') if t[1] * 1000000 + t[2] > stop then return 'done' end end")
}

type Act = Box<dyn Fn(RespClient, String) -> futures::future::BoxFuture<'static, ()>>;

fn sends(args: &'static [&'static str]) -> Act {
    Box::new(move |mut c, _| {
        Box::pin(async move {
            c.send(args).await.unwrap();
            // (Its answer may take as long as the script.)
            let _ = tokio::time::timeout(Duration::from_secs(4), c.read()).await;
        })
    })
}

/// A script runs on one database, and a second client of it does something that needs the database. Clients of the other
/// database are answered all the while.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_database_holds_up_no_other() {
    let acts: Vec<(&str, Act)> = vec![
        ("nothing", Box::new(|c, _| Box::pin(async move { tokio::time::sleep(Duration::from_millis(900)).await; drop(c) }))),
        ("leaves", Box::new(|c, _| Box::pin(async move { drop(c) }))),
        ("another connects", Box::new(|c, at| Box::pin(async move {
            let mut new = RespClient::connect(&at).await.unwrap();
            new.send(["PING"]).await.unwrap();
            let _ = tokio::time::timeout(Duration::from_secs(4), new.read()).await;
            drop(c)
        }))),
        ("HELLO", sends(&["HELLO", "3"])),
        ("GET", sends(&["GET", "k"])),
        ("WAIT", sends(&["WAIT", "0", "10"])),
        ("WAITAOF", sends(&["WAITAOF", "0", "0", "10"])),
        ("MONITOR", sends(&["MONITOR"])),
        ("REPLCONF", sends(&["REPLCONF", "capa", "eof"])),
        ("PSYNC", sends(&["PSYNC", "?", "-1"])),
        ("FAILOVER ABORT", sends(&["FAILOVER", "ABORT"])),
        ("SHUTDOWN ABORT", sends(&["SHUTDOWN", "ABORT"])),
        ("CLIENT KILL", sends(&["CLIENT", "KILL", "ID", "999999"])),
        ("SUBSCRIBE", sends(&["SUBSCRIBE", "c"])),
        ("EVAL", sends(&["EVAL", "return 1", "0"])),
        ("MULTI", sends(&["MULTI"])),
    ];
    let (_a, one) = start("one", Config::default()).await;
    let (_b, two) = start("two", Config::default()).await;
    let mut other = RespClient::connect(&two).await.unwrap();
    other.cmd(["SET", "k", "v"]).await.unwrap();
    let mut slow = Vec::new();
    for (what, act) in acts {
        let mut runs = RespClient::connect(&one).await.unwrap();
        runs.cmd(["PING"]).await.unwrap();
        let mut second = RespClient::connect(&one).await.unwrap();
        second.cmd(["PING"]).await.unwrap();
        runs.send(["EVAL", &script(1_000), "0"]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let acts = tokio::spawn(act(second, one.clone()));
        let (until, mut most) = (Instant::now() + Duration::from_millis(700), Duration::ZERO);
        while Instant::now() < until {
            let began = Instant::now();
            assert_eq!(other.cmd(["GET", "k"]).await.unwrap(), Reply::bulk("v"));
            most = most.max(began.elapsed());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        println!("{what}: the other database waited up to {most:?}");
        if most > Duration::from_millis(200) {
            slow.push((what, most));
        }
        assert_eq!(runs.read().await.unwrap(), Reply::bulk("done"));
        acts.await.unwrap();
    }
    assert!(slow.is_empty(), "{slow:?}");
}

/// The same with a script that never ends, and a server that never says it's busy. It can be killed once it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_script_without_end_can_be_killed_after_a_client_left() {
    let cfg = Config { busy_reply_threshold: 200, ..Default::default() };
    let (_a, one) = start("endless", cfg).await;
    let mut runs = RespClient::connect(&one).await.unwrap();
    runs.cmd(["PING"]).await.unwrap();
    let mut leaves = RespClient::connect(&one).await.unwrap();
    leaves.cmd(["PING"]).await.unwrap();
    let mut kills = RespClient::connect(&one).await.unwrap();
    kills.cmd(["PING"]).await.unwrap();
    runs.send(["EVAL", "while true do end", "0"]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(leaves);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let killed = tokio::time::timeout(Duration::from_secs(5), kills.cmd(["SCRIPT", "KILL"])).await.expect("the one who kills it is heard").unwrap();
    assert_eq!(killed, Reply::Ok);
    let r = tokio::time::timeout(Duration::from_secs(5), runs.read()).await.expect("it ends").unwrap();
    assert!(matches!(r, Reply::Error(_)), "{r:?}");
    // And who left is gone.
    let Reply::Bulk(list) = kills.cmd(["CLIENT", "LIST"]).await.unwrap() else { panic!() };
    assert_eq!(String::from_utf8_lossy(&list).lines().count(), 2);
}

/// A client of `to` that follows it with PSYNC and says that it has everything.
async fn replica(to: &str, port: &str) -> RespClient {
    let mut r = RespClient::connect(to).await.unwrap();
    assert_eq!(r.cmd(["REPLCONF", "ip-address", "127.0.0.1", "listening-port", port]).await.unwrap(), Reply::Ok);
    assert!(matches!(r.cmd(["PSYNC", "?", "-1"]).await.unwrap(), Reply::Status(s) if s.starts_with("FULLRESYNC")));
    r
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A failover that's aborted while a script keeps it from handing over: the database stays what it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_aborted_failover_hands_nothing_over() {
    let (db, one) = start("aborted", Config::default()).await;
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port().to_string();
    let _r = replica(&one, &port).await;
    until("the replica is there", || redis_server::repl::psync::redis_replica_count(&db) == 1).await;
    let mut runs = RespClient::connect(&one).await.unwrap();
    runs.cmd(["PING"]).await.unwrap();
    let mut c = RespClient::connect(&one).await.unwrap();
    assert_eq!(c.cmd(["FAILOVER", "TO", "127.0.0.1", &port, "FORCE", "TIMEOUT", "300"]).await.unwrap(), Reply::Ok);
    // (It reads only: writes are paused.)
    runs.send(["EVAL_RO", &script(1_500), "0"]).await.unwrap();
    until("it hands over", || db.failover.lock().as_ref().is_some_and(|f| f.in_progress)).await;
    assert_eq!(c.cmd(["FAILOVER", "ABORT"]).await.unwrap(), Reply::Ok);
    assert!(db.failover.lock().is_none());
    assert!(!matches!(runs.read().await.unwrap(), Reply::Error(_)));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(db.upstream.lock().is_none(), "it follows nobody");
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), c.cmd(["SET", "k", "v"])).await.expect("nothing is paused").unwrap(), Reply::Ok);
    // And the next one isn't refused, once a replica is there again.
    let _r = replica(&one, &port).await;
    until("the replica is there", || redis_server::repl::psync::redis_replica_count(&db) == 1).await;
    assert_eq!(c.cmd(["FAILOVER", "TO", "127.0.0.1", &port, "FORCE", "TIMEOUT", "60000"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["FAILOVER", "ABORT"]).await.unwrap(), Reply::Ok);
    assert_eq!(c.cmd(["SET", "k", "v2"]).await.unwrap(), Reply::Ok);
}

/// REPLICAOF and FAILOVER at the same moment: whichever has its turn first is done, and the other is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failover_and_replicaof_take_turns() {
    for failover_first in [false, true] {
        let (db, one) = start(&format!("turns-{failover_first}"), Config::default()).await;
        let (_other, two) = start(&format!("turns-other-{failover_first}"), Config::default()).await;
        let _r = replica(&one, "7000").await;
        until("the replica is there", || redis_server::repl::psync::redis_replica_count(&db) == 1).await;
        let mut first = RespClient::connect(&one).await.unwrap();
        let mut second = RespClient::connect(&one).await.unwrap();
        let (follow, fail) = (["REPLICAOF", "127.0.0.1", two.rsplit(':').next().unwrap()], ["FAILOVER"]);
        let (a, b): (&[&str], &[&str]) = if failover_first { (&fail, &follow) } else { (&follow, &fail) };
        let turn = db.following.lock().await;
        first.send(a).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        second.send(b).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(turn);
        assert_eq!(first.read().await.unwrap(), Reply::Ok);
        let r = second.read().await.unwrap();
        let why = if failover_first { "not allowed while failing over" } else { "not valid when server is a replica" };
        assert!(matches!(&r, Reply::Error(e) if e.contains(why)), "{r:?}");
        assert_eq!((db.failover.lock().is_some(), db.upstream.lock().is_some()), (failover_first, !failover_first));
    }
}

/// HELLO while a script goes on says what it says otherwise.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hello_is_the_same_while_a_script_goes_on() {
    let (_db, one) = start("names", Config::default()).await;
    let mut c = RespClient::connect(&one).await.unwrap();
    for (set, to) in [("busy-reply-threshold", "50"), ("availability-zone", "zone-1"), ("extended-redis-compatibility", "yes")] {
        assert_eq!(c.cmd(["CONFIG", "SET", set, to]).await.unwrap(), Reply::Ok);
    }
    let idle = format!("{:?}", c.cmd(["HELLO", "3"]).await.unwrap());
    assert!(idle.contains("zone-1") && idle.contains("redis"), "{idle}");
    let mut runs = RespClient::connect(&one).await.unwrap();
    runs.cmd(["PING"]).await.unwrap();
    runs.send(["EVAL", &script(1_000), "0"]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    assert_eq!(format!("{:?}", c.cmd(["HELLO", "3"]).await.unwrap()), idle);
    assert!(began.elapsed() < Duration::from_millis(400), "{:?}", began.elapsed());
    runs.read().await.unwrap();
}

/// Replicas that come at the same moment, the first this database has: both are its replicas.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_replicas_share_a_backlog() {
    for n in 0..20 {
        let (db, one) = start(&format!("first-{n}"), Config::default()).await;
        let all = futures::future::join_all((0..4).map(|i| {
            let one = one.clone();
            async move { replica(&one, &(7000 + i).to_string()).await }
        }))
        .await;
        until("all of them are there", || redis_server::repl::psync::redis_replica_count(&db) == all.len()).await;
    }
}

/// A database that follows another reads with scripts while the other one writes. Clients of a third are answered all the while.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_that_reads_holds_up_no_other() {
    let (_p, primary) = start("primary", Config::default()).await;
    let (f, follower) = start("follower", Config::default()).await;
    let (_o, third) = start("third", Config::default()).await;
    let port = primary.rsplit(':').next().unwrap().to_string();
    let mut c = RespClient::connect(&follower).await.unwrap();
    assert_eq!(c.cmd(["REPLICAOF", "127.0.0.1", &port]).await.unwrap(), Reply::Ok);
    let mut p = RespClient::connect(&primary).await.unwrap();
    p.cmd(["SET", "n", "0"]).await.unwrap();
    until("it follows", || f.total_keys() == 1).await;
    let writes = tokio::spawn(async move {
        for _ in 0..3_000 {
            p.cmd(["INCR", "n"]).await.unwrap();
        }
        p
    });
    let reads = tokio::spawn(async move {
        for _ in 0..8 {
            let r = c.cmd(["EVAL_RO", &script(200), "0"]).await.unwrap();
            assert!(!matches!(r, Reply::Error(_)), "{r:?}");
        }
        c
    });
    let mut other = RespClient::connect(&third).await.unwrap();
    let mut most = Duration::ZERO;
    while !reads.is_finished() {
        let began = Instant::now();
        other.cmd(["PING"]).await.unwrap();
        most = most.max(began.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(most < Duration::from_millis(150), "{most:?}");
    writes.await.unwrap();
    let mut c = reads.await.unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while c.cmd(["GET", "n"]).await.unwrap() != Reply::bulk("3000") {
        assert!(Instant::now() < end, "it has everything in the end");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
