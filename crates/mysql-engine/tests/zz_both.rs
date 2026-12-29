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
async fn one_database() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    for i in 0..10 {
        assert_eq!(run(&mut s, &format!("CREATE TABLE b{i} (id INT PRIMARY KEY, n INT, b LONGTEXT)")).await, "");
        assert_eq!(run(&mut s, &format!("INSERT INTO b{i} VALUES (1, 1, '{}')", noise(i as u64 + 1, 30 << 20))).await, "");
    }
    // Again and again for 15 s: those with large rows, and beside them lists; each group alone and both together.
    let lists: [(&str, usize); 3] = [("lists of 40,000", 40_000), ("lists of 100,000", 100_000), ("lists of 150,000", 150_000)];
    for (name, len) in lists {
        let q = Arc::new(format!("SELECT COUNT(*) FROM t WHERE id = 1 AND SLEEP(0.05) = 0 AND n IN ({})", list(len)));
        for (rows, others) in [(10usize, 0usize), (0, 10), (10, 10)] {
            let until = Instant::now() + Duration::from_secs(15);
            let mut running = Vec::new();
            for i in 0..rows + others {
                let (mut s, q) = (n.session(Some("test")).await, q.clone());
                running.push((i < rows, tokio::spawn(async move {
                    let (mut took, mut bad) = (vec![], vec![]);
                    for round in 0.. {
                        if Instant::now() >= until { break; }
                        let own = match (i + round) % 3 { 0 => format!("UPDATE b{i} SET n = n + 1"), 1 => format!("ALTER TABLE b{i} MODIFY n {}, ALGORITHM=COPY", if round % 2 == 0 { "BIGINT" } else { "INT" }), _ => format!("INSERT INTO b{i} SELECT 2, n, b FROM b{i} WHERE id = 1; DELETE FROM b{i} WHERE id = 2") };
                        let began = Instant::now();
                        let said = run(&mut s, if i < rows { &own } else { &q }).await;
                        if said.contains("1041 ") { bad.push((said, began.elapsed())) } else { assert!(said.len() < 3, "{said}"); took.push(began.elapsed()) }
                    }
                    (took, bad)
                })));
            }
            let mut of = [(vec![], vec![]), (vec![], vec![])];
            for (is_rows, r) in running {
                let (t, b) = r.await.unwrap();
                of[usize::from(!is_rows)].0.extend(t);
                of[usize::from(!is_rows)].1.extend(b);
            }
            for (who, k, (mut t, b)) in [("large rows", rows, std::mem::take(&mut of[0])), (name, others, std::mem::take(&mut of[1]))] {
                if k == 0 { continue; }
                t.sort();
                println!("ROW {k} with {who}, beside {}: {} through, median {:.1?}, longest {:.1?}; 1041 {} {:?}", if k == rows && who == "large rows" { format!("{others} {name}") } else { format!("{rows} with large rows") }, t.len(), t.get(t.len() / 2), t.last(), b.len(), b.first().map(|b| (b.0.chars().take(100).collect::<String>(), b.1)));
            }
        }
    }
}
