//! rv-wire's fourth look: who gives back, who is counted late, and what is said without the lease. (A counting
//! allocator; one at a time.)

mod common;

use budget::{Budget, Share};
use common::*;
use futures::future::BoxFuture;
use mysql_server::{Account, Catalog, Config, Mysql, Node, Owner, Refused, Tenure};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, SeqCst) + l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const MB: usize = 1 << 20;

fn alone(test: impl Future<Output = ()>) {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(test);
    drop(rt);
}

/// `my-1` is one customer's, `my-2` another's.
struct Two(Users);

impl Catalog for Two {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Option<Account>>> {
        Box::pin(async move {
            Ok(self.0.lookup(db, user).await?.map(|a| Account { who: Some(budget::Who::new(&format!("owner of {db}"), db)), ..a }))
        })
    }
}

async fn real(memory: &Arc<Budget>, sleep_after: Duration) -> std::net::SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, Default::default()).unwrap();
    for db in ["mysql/my-1", "mysql/my-2"] {
        store.create(db, Duration::from_secs(3600)).await.unwrap();
    }
    let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap();
    let cfg = Config { memory: memory.clone(), sleep_after, ..quick() };
    let node = Node::new(cfg, Arc::new(Two(Users::default())), Mysql { store, work });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

/// A row that finds no room is refused; its bytes are gone, and so is what was counted for them.
#[test]
fn a_refused_row_isnt_counted_afterwards() {
    alone(async {
        let mut worst = (0, 0);
        for size in [3, 4, 5, 6, 7, 8, 9, 10, 12, 14] {
            let memory = Budget::new(bytes(16 * MB));
            let addr = real(&memory, Duration::from_millis(60)).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            let before = memory.held();
            let got = c.query(&format!("SELECT REPEAT('x', {})", size * MB)).await.map(|r| r[0].len());
            assert_eq!(c.ask(b"\x0e").await[0], 0);
            // Long asleep.
            tokio::time::sleep(Duration::from_millis(500)).await;
            let held = memory.held().saturating_sub(before);
            println!("a row of {size} MB of 16: {:?}; the sleeping connection is counted for {held} bytes", got.map_err(|e| e.0));
            worst = worst.max((held, size));
        }
        assert!(worst.0 < MB, "a sleeping connection that holds nothing is counted for {} MB", worst.0 / MB);
    });
}

/// What a statement writes is counted when it is over: many at a time that wait for a lock hold it before.
#[test]
fn what_running_statements_wrote_is_counted() {
    alone(async {
        let memory = Budget::new(Share { node: 64 * MB, owner: 16 * MB, database: 16 * MB });
        let addr = real(&memory, Duration::from_secs(60)).await;
        let mut lock = Client::connect(addr, "app.my-1").await;
        let mut other = Client::connect(addr, "app.my-2").await;
        lock.query("CREATE DATABASE d").await.unwrap();
        lock.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
        assert_eq!(other.query("SET @a = 'x'").await, Ok(vec![]));
        lock.query("BEGIN").await.unwrap();
        let locked: Vec<String> = (0..24).map(|i| format!("({}, '')", 1_000_000 + i)).collect();
        lock.query(&format!("INSERT INTO d.t VALUES {}", locked.join(", "))).await.unwrap();
        let before = LIVE.load(SeqCst);
        let mut all = Vec::new();
        for i in 0..24 {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.query("BEGIN").await.unwrap();
            let rows: Vec<String> = (0..7).map(|n| format!("({}, REPEAT('x', 1000000))", i * 10 + n)).collect();
            // Its last row waits for the lock's holder, who takes its own back later.
            c.command(format!("\x03INSERT INTO d.t VALUES {}, (1000000 + {}, '')", rows.join(", "), i).as_bytes()).await;
            all.push(c);
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let kept = (LIVE.load(SeqCst) - before) / MB as isize;
        let held = memory.held() / MB;
        println!("24 statements of one database that wait for a lock hold {kept} MB, counted {held} MB of 16");
        // They go on: each has its transaction, and its changes, still.
        lock.query("ROLLBACK").await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (after, counted) = ((LIVE.load(SeqCst) - before) / MB as isize, memory.held() / MB);
        let got = other.query("SET @a = 'xy'").await;
        println!("afterwards {after} MB, counted {counted} MB; another customer's SET: {got:?}");
        assert!(kept < 40 && got.is_ok(), "{kept} MB, where the database may hold 16 MB; another customer: {got:?}");
    });
}

/// Changes that were made one after the other in open transactions, each while there was still room.
#[test]
fn a_full_database_can_still_commit_and_roll_back() {
    alone(async {
        let memory = Budget::new(Share { node: 64 * MB, owner: 16 * MB, database: 16 * MB });
        let addr = real(&memory, Duration::from_secs(60)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        let mut hog = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
        let mut code = 0;
        for end in ["COMMIT", "ROLLBACK"] {
            c.query("BEGIN").await.unwrap();
            c.query("INSERT INTO d.t VALUES (1, 'kept')").await.unwrap();
            for step in [1_000_000, 100_000, 10_000, 1000, 100] {
                for i in 0..40 {
                    if hog.query(&format!("SET @v{step}_{i} = REPEAT('x', {step})")).await.is_err() {
                        break;
                    }
                }
            }
            code = c.query("INSERT INTO d.t VALUES (2, 'not')").await.map_or_else(|e| e.0, |_| 0);
            let ended = c.query(end).await;
            println!("full: an INSERT answers {code}, {end} {ended:?}");
            ended.unwrap();
            assert_eq!(hog.ask(b"\x1f").await[0], 0);
            assert_eq!(c.query("SELECT COUNT(*) FROM d.t").await.unwrap(), ["1"]);
            c.query("DELETE FROM d.t").await.unwrap();
            c.query("INSERT INTO d.t VALUES (1, 'kept')").await.unwrap();
            if end == "COMMIT" {
                c.query("DELETE FROM d.t").await.unwrap();
                c.query("INSERT INTO d.t VALUES (7, 'before')").await.unwrap();
            }
        }
        assert_eq!(code, 1041);
    });
}

/// It has the database loaded, and its lease is another's.
struct Lost;

impl Tenure for Lost {
    fn ending(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }
    fn holds(&self) -> bool {
        false
    }
}

impl Owner for Lost {
    fn claim<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
        Box::pin(async { Ok(Box::new(Lost) as Box<dyn Tenure>) })
    }
}

/// The new owner may have the schema by now: "there is none" is an answer from the database like any.
#[test]
fn a_node_that_lost_a_database_doesnt_say_what_isnt_there() {
    alone(async {
        let s = server(quick(), None).await;
        s.node.set_owner(Arc::new(Lost));
        let connect = async |schema| Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, "app.my-1", Some(schema)).await.err().map(|e| error(&e));
        let (there, not) = (connect("shop").await, connect("nosuch").await);
        println!("a login without the lease: {there:?}, and with a schema that isn't there {not:?}");
        assert_eq!((there.unwrap().0, not.unwrap().0), (1053, 1053));
    });
}

/// How much larger than counted a statement's IN list gets, when it is long.
#[test]
fn a_long_in_list_takes_about_what_is_counted() {
    alone(async {
        let memory = Budget::new(bytes(1024 * MB));
        let addr = real(&memory, Duration::from_secs(60)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY, b INT)").await.unwrap();
        c.query("INSERT INTO d.t VALUES (1, 1)").await.unwrap();
        for n in [20_000, 200_000] {
            let sql = format!("SELECT COUNT(*) FROM d.t WHERE b IN ({})", (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
            let (before, held) = (LIVE.load(SeqCst), memory.held());
            PEAK.store(before, SeqCst);
            let most = Arc::new(AtomicIsize::new(0));
            let (to, of) = (most.clone(), memory.clone());
            let watch = std::thread::spawn(move || while Arc::strong_count(&to) > 1 {
                to.fetch_max(of.held() as isize, SeqCst);
                std::thread::sleep(Duration::from_micros(200));
            });
            c.query(&sql).await.unwrap();
            let (peak, counted) = (PEAK.load(SeqCst) - before, most.load(SeqCst) - held as isize);
            drop(most);
            watch.join().unwrap();
            println!("IN of {n}: {} KB of text, {} KB at most, counted {} KB ({} %)", sql.len() >> 10, peak >> 10, counted >> 10, 100 * counted / peak);
            assert!(peak < 3 * counted);
        }
    });
}
