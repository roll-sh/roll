//! What databases cost that nobody uses, and connections that are only open (docs/databases/README.md,
//! "The budget"): nothing on the node but under 16 KB a connection, and no request to object storage.
//! `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_CONNECTIONS=1000 ROLL_IDLE_SECONDS=60 ROLL_IDLE_FORGET_MS=600000`
//! is the whole budget; by default a tenth of it in a few seconds, against a tenth of the bound.
//! `ROLL_IDLE_CLUSTER=1`: on a node of a cluster, which holds leases (they go after 30 to 40 s).
//! `ROLL_IDLE_WHO=1` says who allocated what is still held.

#[path = "../../tenant-log/tests/common/mod.rs"]
mod bucket;
mod common;
#[path = "../../tenant-control/tests/idle/mod.rs"]
mod idle;
mod world;

use common::Shared;
use futures::StreamExt;
use idle::{asked, live, process, who};
use kv_store::StoreOptions;
use mysql_async::prelude::Queryable;
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Semaphore};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<idle::Counting> = thread_heap::Counting(idle::Counting);

/// The clients, in a process of their own: their memory isn't the node's.
struct Clients {
    _child: Child,
    to: ChildStdin,
    from: Lines<BufReader<ChildStdout>>,
}

const CLIENTS: &str = "ROLL_IDLE_CLIENTS";

impl Clients {
    fn start() -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "the_clients_process", "--nocapture"])
            .env(CLIENTS, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self { to: child.stdin.take().unwrap(), from: BufReader::new(child.stdout.take().unwrap()).lines(), _child: child }
    }

    async fn say(&mut self, line: &str) {
        self.to.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }

    /// `n` answers: how long each took, in ms, sorted.
    async fn answers(&mut self, n: usize) -> Vec<f64> {
        let mut took: Vec<f64> = Vec::new();
        while took.len() < n {
            let line = self.from.next_line().await.unwrap().expect("the clients are there");
            let Some(said) = line.strip_prefix("@ ") else { continue };
            took.push(said.parse::<f64>().unwrap_or_else(|_| panic!("a client: {said}")));
        }
        took.sort_by(f64::total_cmp);
        took
    }

    /// The same of one client after the other, each with a database that sleeps.
    async fn each(&mut self, what: &str, of: std::ops::Range<u64>, sql: &str) -> String {
        let mut took: Vec<f64> = Vec::new();
        for i in of {
            self.say(&format!("{what}\t{i}\t{sql}")).await;
            took.extend(self.answers(1).await);
        }
        took.sort_by(f64::total_cmp);
        format!("{:.0} ms (median of {}), worst {:.0} ms", took[took.len() / 2], took.len(), took[took.len() - 1])
    }
}

/// What is held is counted for the whole process: one test at a time.
static ONE: Mutex<()> = Mutex::const_new(());

/// Not a test: [`Clients`]. A line each, with tabs between: `url <url>` names the next database;
/// `open <n> <SQL|SQL>` connects to the `n`th and stays; `ask <n> <SQL>` asks over that connection, `new <n>
/// <SQL>` over one of its own; `close` closes all. Each but the first is answered `@ <ms>`, or why it failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_clients_process() {
    if std::env::var_os(CLIENTS).is_none() {
        return;
    }
    let (mut urls, open, places) = (Vec::<String>::new(), Arc::new(Mutex::new(HashMap::new())), Arc::new(Semaphore::new(16)));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let words: Vec<String> = line.split('\t').map(String::from).collect();
        if words[0] == "url" {
            urls.push(words[1].clone());
            continue;
        }
        if words[0] == "close" {
            open.lock().await.clear();
            println!("@ 0");
            continue;
        }
        let n: usize = words[1].parse().unwrap();
        let (url, open, place) = (urls[n].clone(), open.clone(), places.clone().acquire_owned().await.unwrap());
        tokio::spawn(async move {
            let _place = place;
            let began = Instant::now();
            let done: mysql_async::Result<()> = async {
                let mut conn = match words[0].as_str() {
                    "ask" => open.lock().await.remove(&n).expect("it was opened"),
                    _ => mysql_async::Conn::new(mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(&url)?).prefer_socket(false)).await?,
                };
                for sql in words[2].split('|') {
                    conn.query_drop(sql).await?;
                }
                if words[0] != "new" {
                    open.lock().await.insert(n, conn);
                }
                Ok(())
            }
            .await;
            match done {
                Ok(()) => println!("@ {:.1}", began.elapsed().as_secs_f64() * 1e3),
                Err(e) => println!("@ {n}: {e}"),
            }
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn databases_and_connections_nobody_uses_cost_nothing() {
    let _one = ONE.lock().await;
    let (databases, seconds) = (asked("ROLL_IDLE_DATABASES", 1_000), asked("ROLL_IDLE_SECONDS", 5));
    let connections = asked("ROLL_IDLE_CONNECTIONS", databases / 10);
    let forgetful = asked("ROLL_IDLE_FORGETFUL", 100.min(databases / 10));
    let forget = Duration::from_millis(asked("ROLL_IDLE_FORGET_MS", 1_000));
    let shared = Shared::new("mysql_idle");
    let cluster: Option<Arc<Cluster>> = if asked("ROLL_IDLE_CLUSTER", 0) > 0 {
        let config = ClusterConfig::for_tests("test", "http://127.0.0.1:1", b"mysql idle test secret".to_vec());
        Some(tokio::task::spawn_blocking(move || Cluster::join(Box::new(Memory::new(MemoryStore::new())), config).unwrap()).await.unwrap())
    } else {
        None
    };
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().into())).unwrap();
    let options = StoreOptions { tx_idle: forget, ..Default::default() };
    let n = shared.node_on("test", cluster.clone(), objects, options, mysql_server::Config::default().grace).await;
    let clients = Mutex::new(Clients::start());

    // Each made and used once.
    let use_once = async |count: u64| {
        futures::stream::iter(0..count)
            .for_each_concurrent(16, |i| {
                let (n, clients) = (&n, &clients);
                async move {
                    let (id, url) = n.create(&format!("d{i}")).await;
                    n.console(&id, "CREATE TABLE t (a INT)").await;
                    n.console(&id, "INSERT INTO t VALUES (1)").await;
                    clients.lock().await.say(&format!("url\t{url}")).await;
                }
            })
            .await;
    };
    let leases = || cluster.as_ref().map_or(0, |c| c.owned().iter().filter(|(k, _)| k.starts_with("mysql:db:")).count());
    // Everything let go and counted; the time that took.
    let asleep = async || {
        let began = Instant::now();
        while n.engine.node.loaded() > 0 || leases() > 0 {
            assert!(began.elapsed() < forget * 2 + Duration::from_secs(90), "{} databases are still open, with {} leases", n.engine.node.loaded(), leases());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let took = began.elapsed();
        n.mysql.control.usage.flush().await;
        assert_eq!(n.mysql.control.usage.pending(), 0);
        tokio::time::sleep(Duration::from_secs(2)).await;
        took
    };
    // Nothing happens while nobody asks for anything.
    let quiet = async |what: &str| {
        let (before, (_, cpu)) = (n.mysql.control.log.stats(), process());
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        let (rss, after) = process();
        println!("    {} ms of processor time in {seconds} s, {rss} KiB resident", after - cpu);
        assert_eq!(n.mysql.control.log.stats(), before, "{what}: an idle node asked object storage for something");
        assert_eq!((n.engine.node.loaded(), leases()), (0, 0), "{what}");
    };

    // What a node has once it was in use: its pools and caches of everything but databases.
    let warm = 64;
    use_once(warm).await;
    {
        let mut c = clients.lock().await;
        for i in 0..warm {
            c.say(&format!("open\t{i}\tSELECT a FROM t")).await;
        }
        c.answers(warm as usize).await;
        c.say("close").await;
        c.answers(1).await;
    }
    asleep().await;
    let empty = live();
    if asked("ROLL_IDLE_WHO", 0) > 0 {
        who::start();
    }
    let bound = (2 << 20) * databases as i64 / 10_000 + (64 << 10);
    let strict = asked("ROLL_IDLE_WHO", 0) == 0;

    let began = Instant::now();
    use_once(databases).await;
    asleep().await;
    let held = live() - empty;
    println!("{databases} databases made, used and let go in {:.1?}: {held} bytes held", began.elapsed());
    quiet("databases").await;
    assert!(held < bound || !strict, "{held} bytes held for {databases} idle databases");

    let mut c = clients.lock().await;
    let of = warm..warm + connections;
    let some = |of: &std::ops::Range<u64>| of.start..of.end.min(of.start + 20);
    println!("the first answer of one that slept, over a new connection: {}", c.each("new", some(&of), "SELECT a FROM t").await);

    for i in of.clone() {
        c.say(&format!("open\t{i}\tSELECT a FROM t")).await;
    }
    c.answers(connections as usize).await;
    asleep().await;
    let each = (live() - empty - held) / connections.max(1) as i64;
    println!("{connections} connections left open, each to a database of its own: {each} bytes each, nothing loaded");
    quiet("connections").await;
    assert!(each < 16 << 10 || !strict, "{each} bytes for an idle connection");
    println!("the first answer of one that slept, over an open connection: {}", c.each("ask", some(&of), "SELECT a FROM t").await);

    // Clients that read once with autocommit off, and never end that transaction.
    let of = of.end..of.end + forgetful;
    for i in of.clone() {
        c.say(&format!("open\t{i}\tSET autocommit = 0|SELECT a FROM t")).await;
    }
    c.answers(forgetful as usize).await;
    let awake = n.engine.node.loaded();
    let took = asleep().await;
    println!("{forgetful} clients forgot a transaction that read ({awake} databases awake): all asleep {took:.1?} later, the limit is {forget:?}");
    quiet("forgotten transactions").await;
    println!("they go on without an error: {}", c.each("ask", some(&of), "SELECT a FROM t").await);

    c.say("close").await;
    c.answers(1).await;
    asleep().await;
    let held = live() - empty;
    println!("all connections closed: {held} bytes held");
    who::print();
    assert!(held < bound || !strict, "{held} bytes held once {connections} connections were closed");
}

/// A connection whose database is another node's is open at both. Together they hold little more for it than one node alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_that_pass_through_a_node_cost_little_there() {
    let _one = ONE.lock().await;
    let (_w, all, id, url) = world::patient_pair("mysql_idle_passing").await;
    let (has, connections) = (world::owner(&all, &id).await, 300);
    let port = |m: &world::Machine| format!(":{}/", m.node.port);
    let made_on = port(&all[0]);
    assert!(url.contains(&made_on), "its address has the port of the node that made it");
    let mut clients = Clients::start();
    // Each with an answer that isn't small, as a buffer would have grown by it.
    let ask = "SET @a = 1|SELECT REPEAT('a', 50000)";
    let mut at = 0;
    let mut each = async |m: &world::Machine, count: usize| {
        let asleep = async || {
            while all.iter().any(|m| m.node.engine.node.loaded() > 0) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        };
        asleep().await;
        let before = live();
        let says_who = asked("ROLL_IDLE_WHO", 0) > 0 && count > 20;
        if says_who {
            who::start();
        }
        for _ in 0..count {
            clients.say(&format!("url\t{}", url.replace(&made_on, &port(m)))).await;
            clients.say(&format!("open\t{at}\t{ask}")).await;
            at += 1;
        }
        clients.answers(count).await;
        asleep().await;
        let held = (live() - before) / count as i64;
        if says_who {
            println!("{count} connections, {held} bytes each:");
            who::print();
        }
        clients.say("close").await;
        clients.answers(1).await;
        held
    };
    // (What is made once isn't the connections'.)
    for m in &all {
        each(m, 20).await;
    }
    let (direct, both) = (each(&all[has], connections).await, each(&all[1 - has], connections).await);
    println!("{connections} connections at rest: {direct} bytes each at their database's node, {} more at both nodes where they pass through the other", both - direct);
    assert!(both - direct < 8 << 10, "{direct} bytes, and {both} at both nodes");
}
