#![allow(dead_code, unused_imports)]
// Statements that each fit into their database's memory and don't fit together: every one is answered, in the order they
// come, and one that can never fit is refused at once.

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Param, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Collation, Result, Type, Value};
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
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

    async fn session(&self, database: Option<&str>) -> Session {
        let options = ClientOptions { multi_statements: true, ..ClientOptions::default() };
        let login = Login { user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255, options, ..Login::default() };
        self.engine.connect(login).await.unwrap()
    }

    /// `n` connections say `sql(i)` at the same moment. What they were answered, and how long the last one took.
    async fn at_once(&self, n: usize, sql: impl Fn(usize) -> String) -> (Vec<String>, Duration) {
        let all = Arc::new(Barrier::new(n + 1));
        let mut running = Vec::new();
        for i in 0..n {
            let (mut s, sql, all) = (self.session(Some("test")).await, sql(i), all.clone());
            running.push(tokio::spawn(async move {
                all.wait().await;
                run(&mut s, &sql).await
            }));
        }
        let began = Instant::now();
        all.wait().await;
        let said = futures::future::join_all(running).await.into_iter().map(|s| s.unwrap()).collect();
        (said, began.elapsed())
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

/// Others hold so many MB, in parts of 7 each of another owner.
fn others(n: &Node, mb: usize) -> Vec<Hold> {
    (0..mb / 7).map(|i| { let who = format!("o{i}"); let mut h = n.room.0.nothing(&Who::new(&who, &who)); h.must_grow(7 << 20); h }).collect()
}

async fn small(mb: usize, at_once: usize, numbers: usize, times: usize) {
    for _ in 0..times {
        let n = Node::start().await;
        let made = format!("CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({})", list(numbers));
        assert_eq!(run(&mut n.session(Some("test")).await, &made).await, "");
        let _others = others(&n, mb);
        let (said, took) = n.at_once(at_once, |i| format!("INSERT INTO fires VALUES ({i}, 1, 0)")).await;
        tell(&format!("{mb} MB held, {at_once} with a trigger of {numbers}"), said.iter().map(|s| s.is_empty().then_some(()).ok_or(s)), took);
    }
}

fn tell<'a>(what: &str, said: impl Iterator<Item = std::result::Result<(), &'a String>>, took: Duration) {
    let (mut ok, mut no) = (0, std::collections::BTreeMap::new());
    for s in said { match s { Ok(()) => ok += 1, Err(e) => *no.entry(e.chars().skip(5).take(60).collect::<String>()).or_insert(0) += 1 } }
    println!("{what}: {ok} answered in {took:.1?} {no:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m1_forty() { small(203, 20, 60_000, 3).await; small(203, 10, 60_000, 3).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_forty() { small(203, 40, 60_000, 3).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_forty() { small(203, 40, 100_000, 3).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m4_thirty() { small(150, 40, 60_000, 2).await; small(150, 40, 100_000, 2).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m5_empty() { small(0, 20, 60_000, 2).await; small(0, 40, 60_000, 1).await; }
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m6_lists() {
    for (at_once, numbers, times) in [(8, 185_000, 3), (5, 185_000, 2), (3, 185_000, 3), (20, 150_000, 1)] {
        for _ in 0..times {
            let n = Node::start().await;
            let sql = format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(numbers));
            let (said, took) = n.at_once(at_once, |_| sql.clone()).await;
            tell(&format!("{at_once} lists of {numbers}"), said.iter().map(|s| (s == "2\n").then_some(()).ok_or(s)), took);
        }
    }
}
