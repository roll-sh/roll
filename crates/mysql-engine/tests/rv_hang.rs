//! Review rv-engine: a client that hangs up in the middle of a statement, over TCP: how soon its statement ends, its
//! locks are free, and what it hadn't committed is gone. In each case with a connection that is closed and one that is
//! reset, and while another connection asks.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_hang -- --nocapture`


use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

/// The server, with a directory for transactions that are larger than memory, as rolld gives it one.
struct Server { url: String, task: tokio::task::JoinHandle<()>, _dir: tempfile::TempDir }

impl Server {
    async fn start() -> Server {
        use mysql_server::{Config, LocalUsers, Mysql, Node};
        let dir = tempfile::tempdir().unwrap();
        let bucket = pg_storage::Objects::over(std::sync::Arc::new(object_store::memory::InMemory::new()), "memory");
        let log = tenant_log::Log::start("hang", bucket, Default::default()).await.unwrap();
        let store = kv_store::Store::new(log, kv_store::StoreOptions { spill_dir: Some(dir.path().join("changes")), ..Default::default() }).unwrap();
        store.create("mysql/one", Duration::from_secs(3600)).await.unwrap();
        let users = LocalUsers::new([("root", "root", false)]);
        let work = mysql_engine::Work::new(mysql_engine::WorkOptions::new(dir.path())).unwrap();
        let config = Config { default_database: Some("one".into()), ..Config::default() };
        let node = Node::new(config, users.clone(), Mysql { store, work, directory: Box::new(move |db| users.directory(db)) });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("mysql://root:root@{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { let _ = node.serve_listener(listener, None).await; });
        Conn::new(Opts::from_url(&url).unwrap()).await.unwrap().query_drop("CREATE DATABASE test").await.unwrap();
        Server { url, task, _dir: dir }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One connection's way to the server, that breaks off when it's told to.
async fn relay(to: String, reset: bool) -> (u16, oneshot::Sender<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let (cut, told) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut a, _) = l.accept().await.unwrap();
        let mut b = TcpStream::connect(to).await.unwrap();
        tokio::select! {
            _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
            _ = told => {}
        }
        if reset {
            // Nothing is waited for: the other side hears a reset.
            #[allow(deprecated)]
            b.set_linger(Some(Duration::ZERO)).unwrap();
        }
    });
    (port, cut)
}

async fn plain(url: &str) -> Conn {
    let mut c = Conn::new(Opts::from_url(url).unwrap()).await.unwrap();
    c.query_drop("USE test").await.unwrap();
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h1_a_client_hangs_up() {
    let server = Server::start().await;
    let address = server.url.rsplit('@').next().unwrap().to_string();
    let mut c = plain(&server.url).await;
    for q in ["SET cte_max_recursion_depth = 1000000", "CREATE TABLE t (id INT PRIMARY KEY, n INT, s VARCHAR(100))", "INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 7500) SELECT n, n % 1000, CONCAT('some text of row ', n) FROM q",
        "INSERT INTO t SELECT id + 7500, n, s FROM t", "INSERT INTO t SELECT id + 15000, n, s FROM t", "INSERT INTO t SELECT id + 30000, n, s FROM t", "CREATE TABLE k (id INT PRIMARY KEY, n INT)", "INSERT INTO k VALUES (1, 0), (2, 0)", "CREATE TABLE into_it (id INT PRIMARY KEY, n INT)",
        // (For what goes through a whole table: seconds of it.)
        "CREATE TABLE large (id INT PRIMARY KEY, n INT, s VARCHAR(100))",
        "CREATE PROCEDURE ever() BEGIN LOOP SET @a = 1; END LOOP; END", "CREATE PROCEDURE ever_caught() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET @b = 1; LOOP SET @a = (SELECT MAX(id) FROM k); END LOOP; END", "CREATE FUNCTION takes_long(x INT) RETURNS INT NO SQL BEGIN DO SLEEP(0.01); RETURN x; END"] {
        c.query_drop(q).await.unwrap();
    }
    // (A transaction may change 8 MB here.)
    for n in 0..24 {
        c.query_drop(format!("INSERT INTO large SELECT {n} * 60000 + id, n, s FROM t WHERE id <= 30000")).await.unwrap();
    }
    let mut blocks = plain(&server.url).await;
    let mut wrong = Vec::new();
    // `RV_ONLY=long` asks one, `RV_TIMES=10` each so often.
    let only = std::env::var("RV_ONLY").unwrap_or_default();
    let times = std::env::var("RV_TIMES").map_or(1, |n| n.parse().unwrap());
    for reset in [false, true].repeat(times) {
        for (what, q) in [
            ("a sleep", "SELECT SLEEP(600)"), ("a join of all pairs", "SELECT COUNT(*) FROM t a JOIN t b ON a.s < b.s"), ("a loop for ever", "CALL ever()"), ("a loop that catches", "CALL ever_caught()"), ("a function for each row", "SELECT SUM(takes_long(id)) FROM t"),
            ("a pattern", "SELECT COUNT(*) FROM t a JOIN t b WHERE CONCAT(a.s, b.s) REGEXP '(t|e|x)+q(o|f)+$'"), ("long texts", "SELECT SUM(LENGTH(SHA2(REPEAT(s, 100000), 512))) FROM t"), ("texts of 20 MB", "SELECT SUM(LENGTH(SHA2(REPEAT(s, 900000), 512))) FROM t"),
            ("a sort", "SELECT COUNT(*) FROM (SELECT a.s, b.id FROM t a JOIN t b ON b.id < 60 ORDER BY CONCAT(a.s, b.s) LIMIT 5000000) q"),
            ("rows that nobody takes", "SELECT a.s, b.s FROM t a JOIN t b ON a.id <> b.id"), ("an insert", "INSERT INTO into_it SELECT a.id * 1000 + b.id, takes_long(1) FROM t a JOIN t b ON b.id < 500"), ("a wait for a lock", "UPDATE k SET n = 2 WHERE id = 2"), ("a user lock", "SELECT GET_LOCK('held', 600)"), ("two statements", "SELECT SLEEP(1); SELECT SLEEP(600)"),
            // Work that isn't a query's: a long text that is read and planned, a table that is changed, much that is stored.
            ("a long text", "@long"), ("an index that is made", "ALTER TABLE large ADD KEY rv (s, n), ADD KEY rv2 (n, s), ADD KEY rv3 ((CONCAT(s, REPEAT('x', 200))))"), ("a table that is copied", "ALTER TABLE large MODIFY n BIGINT, ADD c VARCHAR(400) AS (REPEAT(s, 10)) STORED"),
            ("a check of a table", "CHECK TABLE large, large, large, large, large, large, large, large"), ("texts put together", "SELECT LENGTH(GROUP_CONCAT(a.s, b.s ORDER BY b.s, a.s)) FROM t a JOIN t b ON b.id < 200"), ("a window", "SELECT SUM(x) FROM (SELECT SUM(a.n) OVER (PARTITION BY b.id ORDER BY a.s, a.id ROWS BETWEEN 200 PRECEDING AND CURRENT ROW) AS x FROM t a JOIN t b ON b.id < 100) q"),
        ] {
            if !what.contains(&only) {
                continue;
            }
            if what == "a wait for a lock" {
                blocks.query_drop("BEGIN").await.unwrap();
                blocks.query_drop("UPDATE k SET n = 1 WHERE id = 2").await.unwrap();
            }
            if what == "a user lock" {
                blocks.query_drop("DO GET_LOCK('held', 0)").await.unwrap();
            }
            c.query_drop("UPDATE k SET n = 0 WHERE id = 1").await.unwrap();
            let (port, cut) = relay(address.clone(), reset).await;
            let opts = OptsBuilder::from_opts(Opts::from_url(&server.url).unwrap()).ip_or_hostname("127.0.0.1").tcp_port(port).prefer_socket(false).max_allowed_packet(Some(64 << 20)).wait_timeout(Some(28_800));
            let mut far = Conn::new(opts).await.unwrap();
            far.query_drop("USE test").await.unwrap();
            let id: u64 = far.query_first("SELECT CONNECTION_ID()").await.unwrap().unwrap();
            // It holds a row, and has changed it. (These three would commit it.)
            let changes = what == "an index that is made" || what == "a table that is copied" || what == "a check of a table";
            if !changes {
                far.query_drop("BEGIN").await.unwrap();
                far.query_drop("UPDATE k SET n = 77 WHERE id = 1").await.unwrap();
            }
            // (As many conditions as there is room for: more are refused at once.)
            let q = if q == "@long" { format!("SELECT COUNT(*) FROM t WHERE {}", (0..std::env::var("RV_CONDITIONS").map_or(100_000, |n| n.parse().unwrap())).map(|i| format!("n <> {}", i + 5_000)).collect::<Vec<_>>().join(" AND ")) } else { q.to_string() };
            let nobody = what == "rows that nobody takes";
            let j = tokio::spawn(async move {
                if nobody {
                    // The first row is taken, and then none.
                    let mut r = far.query_iter(q).await?;
                    let _ = r.next().await?;
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    return Ok::<_, mysql_async::Error>(());
                }
                far.query_drop(q).await
            });
            tokio::time::sleep(Duration::from_millis(if what == "a long text" { 250 } else { 1500 })).await;
            let runs: Option<(String, Option<String>)> = c.exec_first("SELECT command, state FROM information_schema.processlist WHERE id = ?", (id,)).await.unwrap();
            let done = j.is_finished();
            let began = Instant::now();
            let kill = std::env::var_os("RV_KILL").is_some();
            let cut = if kill { let said = c.query_drop(format!("KILL {id}")).await; if !done { said.unwrap(); } Some(cut) } else { let _ = cut.send(()); None };
            let (mut gone, mut free, mut slowest) = (None, None, Duration::ZERO);
            while began.elapsed() < Duration::from_secs(60) && (gone.is_none() || free.is_none()) {
                let asked = Instant::now();
                let there: u64 = c.exec_first("SELECT COUNT(*) FROM information_schema.processlist WHERE id = ?", (id,)).await.unwrap().unwrap();
                let row: Vec<u64> = c.query("SELECT n FROM k WHERE id = 1 FOR UPDATE SKIP LOCKED").await.unwrap();
                slowest = slowest.max(asked.elapsed());
                if there == 0 { gone.get_or_insert(began.elapsed()); }
                if let Some(n) = row.first() {
                    free.get_or_insert(began.elapsed());
                    if *n != 0 { wrong.push(format!("{what}: the row has {n}, which nobody committed")); }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if what == "a wait for a lock" { blocks.query_drop("ROLLBACK").await.unwrap(); }
            if what == "a user lock" { blocks.query_drop("DO RELEASE_ALL_LOCKS()").await.unwrap(); }
            if !done { j.abort(); }
            drop(cut);
            let how = if kill { "killed" } else if reset { "reset" } else { "closed" };
            println!("{how}, {what}: it ran as {runs:?}{}; gone after {gone:.1?}, its row free after {free:.1?}, others waited up to {slowest:.0?}", if done { " AND WAS OVER" } else { "" });
            if done { wrong.push(format!("{how}, {what}: it was over before: {:?}", j.await)); }
            if gone.is_none_or(|t| t > Duration::from_secs(3)) || free.is_none_or(|t| t > Duration::from_secs(3)) {
                wrong.push(format!("{how}, {what}: gone after {gone:?}, its row free after {free:?}"));
            }
        }
        // Neither of the two was made, in part or whole.
        let made: (String, String) = c.query_first("SHOW CREATE TABLE large").await.unwrap().unwrap();
        if made.1.contains("rv") || made.1.contains("bigint") || made.1.contains("`c`") { wrong.push(format!("the table was changed: {}", made.1)); }
        let left: u64 = c.query_first("SELECT COUNT(*) FROM into_it").await.unwrap().unwrap();
        if left > 0 { wrong.push(format!("{left} rows of the insert are there")); }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
