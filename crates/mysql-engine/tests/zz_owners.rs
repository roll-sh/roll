//! Statements that each fit into their database's memory and don't fit together: every one is answered, in the order they
//! come, and one that can never fit is refused at once.

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Param, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Collation, Result, Type, Value};
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::sync::Barrier;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// What a database may have on a node of 8 GB.
const SHARE: usize = 96 << 20;

/// A database's part of a node: the owner is of the same name.
struct Of(Arc<Budget>, &'static str);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new(self.1, self.1)
    }
}

/// The text of every value, a tab between two and a line for a row.
#[derive(Default)]
struct Text(String);

#[async_trait]
impl Sink for Text {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        for r in rows {
            self.0 += &r.iter().map(|v| match v {
                Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                Value::Int(n) => n.to_string(),
                Value::UInt(n) => n.to_string(),
                v => format!("{v:?}"),
            }).collect::<Vec<_>>().join("\t");
            self.0.push('\n');
        }
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

struct Node {
    engine: Arc<Engine>,
    room: Arc<Of>,
    _dir: tempfile::TempDir,
}

impl Node {
    async fn start() -> Node {
        Node::with(SHARE).await
    }

    async fn with(share: usize) -> Node {
        Node::on(&Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: share }), "a").await
    }

    /// Database `name` on a node whose memory it has with others.
    async fn on(all: &Arc<Budget>, name: &'static str) -> Node {
        let share = all.share().database;
        let dir = tempfile::tempdir().unwrap();
        let spill = dir.path().join("spill");
        std::fs::create_dir(&spill).unwrap();
        let work = Work::new(WorkOptions { statement_most: share, ..WorkOptions::new(spill.clone()) }).unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let log = Log::start("test", objects, LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap();
        let store = Store::new(log, StoreOptions { spill_dir: Some(spill), ..StoreOptions::default() }).unwrap();
        store.create("mysql/a", Duration::from_secs(3600)).await.unwrap();
        let room = Arc::new(Of(all.clone(), name));
        let engine = Engine::open(Options { store, tenant: "mysql/a".into(), work, directory: None, sleepers: None, room: Some(room.clone()) }).await.unwrap();
        let n = Node { engine, room, _dir: dir };
        let made = "CREATE DATABASE test; CREATE TABLE test.t (id INT PRIMARY KEY, n INT); INSERT INTO test.t VALUES (1, 1), (2, 2); CREATE TABLE test.u (id INT PRIMARY KEY, n INT)";
        assert_eq!(run(&mut n.session(None).await, made).await, "");
        n
    }

    /// What is held but for what is kept to spare: compiled triggers and tables' definitions.
    fn held(&self) -> usize {
        SHARE - self.room.0.left(&self.room.who())
    }

    async fn session(&self, database: Option<&str>) -> Session {
        let options = ClientOptions { multi_statements: true, ..ClientOptions::default() };
        // (Locks of names and the process list go by it.)
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let login = Login { connection_id: NEXT.fetch_add(1, Relaxed), user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255, options, ..Login::default() };
        self.engine.connect(login).await.unwrap()
    }

    /// `n` connections say `sql(i)` at the same moment. What they were answered, and how long the last one took.
    async fn at_once(&self, n: usize, sql: impl Fn(usize) -> String) -> (Vec<String>, Duration) {
        let (said, took): (Vec<String>, Vec<Duration>) = self.each_at_once(n, sql).await.into_iter().unzip();
        (said, took.into_iter().max().unwrap_or_default())
    }

    /// The same, with how long each one took.
    async fn each_at_once(&self, n: usize, sql: impl Fn(usize) -> String) -> Vec<(String, Duration)> {
        let all = Arc::new(Barrier::new(n + 1));
        let mut running = Vec::new();
        for i in 0..n {
            let (mut s, sql, all) = (self.session(Some("test")).await, sql(i), all.clone());
            running.push(tokio::spawn(async move {
                all.wait().await;
                let began = Instant::now();
                (run(&mut s, &sql).await, began.elapsed())
            }));
        }
        all.wait().await;
        futures::future::join_all(running).await.into_iter().map(|s| s.unwrap()).collect()
    }
}

async fn run(s: &mut Session, sql: &str) -> String {
    let mut sink = Text::default();
    match s.execute(sql.as_bytes(), &mut sink).await {
        Ok(()) => sink.0,
        Err(e) => sink.0 + &format!("{} {}", e.code, e.message),
    }
}

fn list(n: usize) -> String {
    (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

fn noise(seed: u64, n: usize) -> String {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (b'a' + (x >> 40) as u8 % 26) as char }).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owners() {
    let all = Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: SHARE });
    let mut nodes = Vec::new();
    for i in 0..41 {
        let n = Arc::new(Node::on(&all, Box::leak(format!("o{i}").into_boxed_str())).await);
        if i < 40 {
            let mut s = n.session(Some("test")).await;
            assert_eq!(run(&mut s, "CREATE TABLE big (id INT PRIMARY KEY, n INT, b LONGTEXT)").await, "");
            let said = run(&mut s, &format!("INSERT INTO big VALUES (1, 1, '{}')", noise(i, 30 << 20))).await;
            assert_eq!(said, "", "row of {i}");
            assert_eq!(run(&mut s, "INSERT INTO big SELECT id + 1, n, b FROM big").await, "");
        }
        nodes.push(n);
    }
    println!("ROW made, held {} MB", all.held() >> 20);
    let small = format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(10_000));
    for (what, sql) in [
        ("ALTER COPY", "ALTER TABLE big MODIFY n BIGINT, ALGORITHM=COPY"),
        ("UPDATE", "UPDATE big SET n = n + 1"),
        ("in a transaction", "BEGIN; UPDATE t SET n = n + 1; UPDATE big SET n = n + 1; COMMIT"),
        ("INSERT SELECT", "INSERT INTO big SELECT id + 10, n, b FROM big WHERE id = 1"),
        ("DELETE", "DELETE FROM big WHERE id = 10 OR id = 11"),
        ("ALTER COPY again", "ALTER TABLE big MODIFY n INT, ALGORITHM=COPY"),
    ] {
        let began = Instant::now();
        let alone = run(&mut nodes[0].session(Some("test")).await, sql).await;
        println!("ROW {what}, one alone: {:?} after {:.2?}", alone, began.elapsed());
        for many in [10usize, 40] {
            let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
            // Another owner, meanwhile: a tiny statement, and one that needs 5 MB.
            let beside: Vec<_> = ["SELECT COUNT(*) FROM t".to_string(), small.clone()].into_iter().map(|q| {
                let (n, over) = (nodes[40].clone(), over.clone());
                tokio::spawn(async move {
                    let (mut s, mut took, mut bad) = (n.session(Some("test")).await, vec![], vec![]);
                    while !over.load(Relaxed) {
                        let began = Instant::now();
                        let said = run(&mut s, &q).await;
                        took.push(began.elapsed());
                        if said != "2\n" { bad.push(said); }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    took.sort();
                    format!("{} times, median {:.1?}, longest {:.1?}, refused {} {:?}", took.len(), took[took.len() / 2], took.last().unwrap(), bad.len(), bad.first())
                })
            }).collect();
            let (all2, over2) = (all.clone(), over.clone());
            let most = tokio::spawn(async move { let mut most = 0; while !over2.load(Relaxed) { most = most.max(all2.held()); tokio::time::sleep(Duration::from_millis(2)).await; } most });
            let start = Arc::new(Barrier::new(many));
            let running: Vec<_> = nodes[..many].iter().map(|n| {
                let (n, start) = (n.clone(), start.clone());
                tokio::spawn(async move {
                    let mut s = n.session(Some("test")).await;
                    start.wait().await;
                    let began = Instant::now();
                    let said = run(&mut s, sql).await;
                    let took = began.elapsed();
                    run(&mut s, "ROLLBACK").await;
                    (said, took)
                })
            }).collect();
            let mut got: Vec<(String, Duration)> = futures::future::join_all(running).await.into_iter().map(|r| r.unwrap()).collect();
            over.store(true, Relaxed);
            got.sort_by_key(|g| g.1);
            let ok: Vec<_> = got.iter().filter(|g| g.0.is_empty()).collect();
            println!("ROW {what}, {many} owners: {} through, the last after {:.1?}; node held {} MB at most", ok.len(), ok.last().map(|g| g.1).unwrap_or_default(), most.await.unwrap() >> 20);
            let mut why = std::collections::BTreeMap::<String, Vec<f64>>::new();
            got.iter().filter(|g| !g.0.is_empty()).for_each(|g| why.entry(g.0.chars().take(110).collect()).or_default().push((g.1.as_secs_f64() * 10.0).round() / 10.0));
            for (w, t) in why { println!("ROW     refused {}: {w} after {:?}..{:?} s", t.len(), t[0], t[t.len() - 1]); }
            for b in beside { println!("ROW     beside: {}", b.await.unwrap()); }
        }
    }
    println!("ROW held in the end {} MB", all.held() >> 20);
}
