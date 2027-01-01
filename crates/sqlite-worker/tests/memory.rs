//! What workers hold is counted as it grows, and a node that has no more says so (docs/databases/README.md, "What a node gives away").

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

test_worker!(worker_main_with(probe));

const MB: usize = 1 << 20;

/// Code of a tenant's in the worker, which takes memory and asks nobody.
fn probe(megabytes: &str) -> String {
    if let Some(n) = megabytes.strip_prefix("pages ") {
        return (pages_left(n.parse().unwrap_or(usize::MAX)) == 0).to_string();
    }
    // (Of the other connections.)
    if let Some(how) = megabytes.strip_prefix("allocations ") {
        let (once, n) = how.split_once(' ').unwrap();
        return allocations_left(n.parse().ok().map(|n| (n, once == "once"))).to_string();
    }
    let all = vec![1u8; megabytes.parse::<usize>().unwrap() * MB];
    std::thread::sleep(Duration::from_secs(5));
    all[all.len() / 2].to_string()
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };

/// Of a node whose workers may have so much altogether, and of a database.
fn pool(node: usize, database: usize) -> Arc<Pool> {
    pool_with(node, database, |_| {})
}

fn pool_with(node: usize, database: usize, change: impl FnOnce(&mut Limits)) -> Arc<Pool> {
    let mut cfg = Config::new(Program::test());
    change(&mut cfg.limits);
    cfg.held = Share { node: node * MB, owner: node * MB, database: database * MB };
    Pool::new(cfg)
}

async fn open(pool: &Arc<Pool>, name: &str) -> Arc<Db> {
    Db::open_of(pool, Who::new(name, name), common::database().await, |_| {}).unwrap()
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

fn code(r: Result<Answer, Error>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(Error::Sql(e)) => code_name(e.code).into(),
        Err(e) => panic!("{e:?}"),
    }
}

/// Keeps `n` MB in memory until it's dropped.
fn keep(n: usize) -> String {
    format!("CREATE TEMP TABLE kept AS WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n}) SELECT randomblob(1000000) AS b FROM s")
}

/// Needs `n` MB until it's over.
fn sort(n: usize) -> String {
    format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n}) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)")
}

/// A statement gets what it needs as long as the node has it. Without it, it's told to try again, and nobody else is the worse for it. What a
/// database needed once comes back though it's still in use.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_holds_what_is_counted() {
    let pool = pool(120, 100);
    let (one, other) = (open(&pool, "one").await, open(&pool, "other").await);
    let (mut a, mut b) = (one.connect().await.unwrap(), other.connect().await.unwrap());
    for c in [&mut a, &mut b] {
        run(c, "CREATE TABLE t(n)").await.unwrap();
    }
    assert_eq!(pool.held(), 16 * MB);
    let began = Instant::now();
    run(&mut a, &keep(60)).await.unwrap();
    println!("60 MB kept after {:?}, {} MB counted", began.elapsed(), pool.held() / MB);
    assert!((68 * MB..=108 * MB).contains(&pool.held()), "{} MB", pool.held() / MB);

    b.sequence("BEGIN; INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    let began = Instant::now();
    assert_eq!(code(run(&mut b, &sort(60)).await), "SQLITE_BUSY");
    println!("no after {:?}, {} MB counted", began.elapsed(), pool.held() / MB);
    assert!(began.elapsed() < Duration::from_secs(3), "{:?}", began.elapsed());
    let n = async |c: &mut Conn| run(c, "SELECT count(*) FROM t").await.unwrap().rows[0][0].clone();
    println!("after it failed: {:?}, a transaction is open: {}", n(&mut b).await, !b.state().autocommit);
    assert_eq!(n(&mut a).await, Value::Integer(0));

    // (The connection goes with what it kept, and the worker stays.)
    a = one.connect().await.unwrap();
    let began = Instant::now();
    while pool.held() > 56 * MB {
        assert!(began.elapsed() < Duration::from_secs(10), "{} MB are still counted", pool.held() / MB);
        run(&mut a, "SELECT 1").await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    println!("{} MB counted after {:?}", pool.held() / MB, began.elapsed());
    run(&mut b, &sort(60)).await.unwrap();

    // More than a database may ever have is another answer than the one of who waited in vain.
    drop((b, other));
    assert_eq!(code(run(&mut a, &sort(110)).await), "SQLITE_NOMEM");
    drop((a, one));
    for _ in 0..100 {
        if pool.held() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} MB are still counted", pool.held() / MB);
}

/// A commit whose pages find no memory leaves nothing behind, in the file or for the connection's next commit. (SQLite writes some before
/// the commit when its cache is smaller than what it changes: after an error there it mustn't believe its cache.)
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_without_memory_is_no_commit() {
    let pool = pool_with(512, 272, |limits| limits.connection_cache_bytes = 100 << 10);
    let db = open(&pool, "one").await;
    let (mut c, mut other) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    c.sequence("CREATE TABLE u(n); CREATE TABLE t(id INTEGER PRIMARY KEY, n, b); WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000) INSERT INTO t(n, b) SELECT 1, zeroblob(300) FROM s".into(), BOUNDS).await.unwrap();
    let ways = [("SELECT 1", "UPDATE t SET n = 2", "SQLITE_BUSY"), ("BEGIN; UPDATE t SET n = 2", "COMMIT", "SQLITE_ABORT_ROLLBACK")];
    // (COMMIT has few left to write.)
    for (left, (before, sql, expected)) in [0, 1, 2, 5, 20].into_iter().flat_map(|left| ways.map(|way| (left, way))).filter(|(left, (_, sql, _))| *left < 3 || *sql != "COMMIT") {
        c.sequence(before.into(), BOUNDS).await.unwrap();
        run(&mut other, &format!("SELECT roll_probe('pages {left}')")).await.unwrap();
        assert_eq!(code(run(&mut c, sql).await), expected, "{sql}");
        run(&mut other, "SELECT roll_probe('pages for all')").await.unwrap();
        assert!(c.state().autocommit);
        run(&mut c, "INSERT INTO u VALUES (1)").await.unwrap();
        for c in [&mut c, &mut other] {
            assert_eq!(run(c, "SELECT sum(n) FROM t").await.unwrap().rows, [[Value::Integer(1000)]], "{sql}, after {left} pages");
        }
    }
}

/// Whichever allocation of SQLite's finds no memory, alone or with all that come after it, and whichever page: the statement did all that it
/// says or nothing, and the worker goes on. So do the extensions, and a connection that is being made.
#[tokio::test(flavor = "multi_thread")]
async fn any_allocation_may_find_no_memory() {
    // (Side by side, each part with a database and a worker of its own.)
    let mut parts = tokio::task::JoinSet::new();
    for how in ["allocations always", "allocations once", "pages"] {
        for part in 0..PARTS {
            parts.spawn(each_finds_no_memory(how, part));
        }
    }
    println!("{} statements failed", parts.join_all().await.iter().sum::<usize>());
}

const PARTS: usize = 4;

/// Every so many of the statements. How many failed.
async fn each_finds_no_memory(how: &str, part: usize) -> usize {
    let pool = pool_with(512, 272, |limits| limits.connection_cache_bytes = 100 << 10);
    let db = open(&pool, "one").await;
    let mut by = db.connect().await.unwrap();
    // (With a key of text, a partition, columns to filter by and one beside.)
    let m = "CREATE VIRTUAL TABLE m USING vec0(id text primary key, u int partition key, e float[2], n int, s text, o boolean, f float, +x text);
        INSERT INTO m(id, u, e, n, s, o, f, x) VALUES ('a', 1, '[1,2]', 5, 'short', 1, 0.5, 'aux'), ('b', 1, '[3,4]', 6, 'a text that is longer than twelve', 0, 1.5, 'aux2'),
            ('c', 2, '[5,6]', 7, 'another text that is long enough', 1, 2.5, NULL);";
    by.sequence(m.into(), BOUNDS).await.unwrap();
    by.sequence("CREATE VIRTUAL TABLE v USING vec0(id INTEGER PRIMARY KEY, e float[4]); INSERT INTO v VALUES (1, '[1,2,3,4]'), (2, '[4,3,2,1]');
        CREATE VIRTUAL TABLE f USING fts5(a, b); INSERT INTO f VALUES ('one two', 'three'), ('two', 'four');
        CREATE VIRTUAL TABLE r USING rtree(id, x0, x1); INSERT INTO r VALUES (1, 0, 1), (2, 5, 9);
        CREATE TABLE t(id INTEGER PRIMARY KEY, a TEXT, n INT); CREATE INDEX ta ON t(a);
        INSERT INTO t(a, n) WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 200) SELECT hex(randomblob(20)), i % 7 FROM s".into(), BOUNDS).await.unwrap();
    // What is there: every table's rows, and what a search finds of the vectors and of the words.
    let there = "SELECT (SELECT count(*) || ' ' || sum(length(a)) || ' ' || sum(n) FROM t) || ', ' || (SELECT group_concat(id || vec_to_json(e)) FROM v) || ', ' || (SELECT count(*) FROM v WHERE e MATCH '[0,0,0,0]' AND k = 100)
        || ', ' || (SELECT group_concat(rowid || a) FROM f) || ', ' || (SELECT count(*) FROM f WHERE f MATCH 'five OR two') || ', ' || (SELECT group_concat(id || x0) FROM r)
        || ', ' || (SELECT group_concat(id || u || vec_to_json(e) || n || s || o || f || ifnull(x, '-')) FROM (SELECT * FROM m ORDER BY id)) || (SELECT count(*) FROM m WHERE e MATCH '[1,2]' AND k = 9 AND n >= 5)";
    let statements = [
        ("SELECT 1", ""),
        ("SELECT id, distance FROM v WHERE e MATCH '[1,2,3,5]' AND k = 2 ORDER BY distance", ""),
        ("INSERT INTO v(id, e) VALUES (9, '[9,9,9,9]')", "DELETE FROM v WHERE id = 9"),
        ("UPDATE v SET e = '[7,7,7,7]' WHERE id = 2", "UPDATE v SET e = '[4,3,2,1]' WHERE id = 2"),
        ("DELETE FROM v WHERE id = 2", "INSERT INTO v VALUES (2, '[4,3,2,1]')"),
        ("SELECT vec_to_json(vec_normalize(vec_f32('[1,2,3]'))), vec_distance_cosine('[1,2]', '[2,1]'), vec_length('[1,2]'), vec_to_json(vec_slice('[1,2,3]', 0, 2)), vec_quantize_binary('[1,2,3,4,5,6,7,8]'), vec_to_json(vec_int8('[1,2]'))", ""),
        ("SELECT value, vec_to_json(vec_add('[1,2]', '[3,4]')) FROM vec_each('[1,2,3]')", ""),
        ("SELECT highlight(f, 0, '<', '>'), bm25(f) FROM f WHERE f MATCH 'two OR thr*' ORDER BY rank", ""),
        ("INSERT INTO f(rowid, a, b) VALUES (9, 'five six', 'seven')", "DELETE FROM f WHERE rowid = 9"),
        ("SELECT id FROM r WHERE x0 > 1 AND x1 < 10", ""),
        ("INSERT INTO r(id, x0, x1) VALUES (9, 2, 3)", "DELETE FROM r WHERE id = 9"),
        ("SELECT json_group_array(json_object('a', a)), group_concat(n) FROM (SELECT a, n FROM t ORDER BY a LIMIT 20)", ""),
        ("SELECT n, count(*), sum(n) OVER (ORDER BY n) FROM t GROUP BY n HAVING count(*) > 2", ""),
        ("UPDATE t SET a = a || 'x' WHERE n = 3", "UPDATE t SET a = substr(a, 1, 40)"),
        ("CREATE VIRTUAL TABLE w USING vec0(id text primary key, e float[2], m int, p int partition key, +a text)", "DROP TABLE w"),
        ("INSERT INTO m(id, u, e, n, s, o, f, x) VALUES ('d', 3, '[1,2]', 5, 'a text that is longer than twelve', 1, 0.5, 'aux')", "DELETE FROM m WHERE id = 'd'"),
        ("UPDATE m SET s = 'now another text that is long', n = 9, x = 'new' WHERE id = 'b'", "UPDATE m SET s = 'a text that is longer than twelve', n = 6, x = 'aux2' WHERE id = 'b'"),
        ("UPDATE m SET e = '[9,9]' WHERE id = 'a'", "UPDATE m SET e = '[1,2]' WHERE id = 'a'"),
        ("DELETE FROM m WHERE id = 'c'", "INSERT INTO m(id, u, e, n, s, o, f, x) VALUES ('c', 2, '[5,6]', 7, 'another text that is long enough', 1, 2.5, NULL)"),
        ("SELECT id, distance, s, x FROM m WHERE e MATCH '[1,2]' AND k = 3 AND u = 1 AND n >= 5 AND o = 1", ""),
        ("SELECT id FROM m WHERE e MATCH '[1,2]' AND k = 3 AND s > 'a' AND f < 2.0", ""),
        ("SELECT id FROM m WHERE e MATCH '[1,2]' AND k = 3 AND s IN ('short', 'another text that is long enough') AND n IN (5, 7)", ""),
        ("DROP TABLE m", m),
    ];
    let rows = async |c: &mut Conn, sql: &str| run(c, sql).await.unwrap_or_else(|e| panic!("{sql}: {e}")).rows;
    let truth = [[Value::Text("true".into())]];
    let before = rows(&mut by, there).await;
    let (mut c, mut failed) = (db.connect().await.unwrap(), 0);
    for (sql, undo) in statements.into_iter().skip(part).step_by(PARTS) {
        for n in 0.. {
            // (A connection is made with its first request.)
            if sql == "SELECT 1" {
                // (That one isn't used again, with a setting of its own.)
                run(&mut c, "PRAGMA foreign_keys = ON").await.unwrap();
                c = db.connect().await.unwrap();
            }
            rows(&mut by, &format!("SELECT roll_probe('{how} {n}')")).await;
            let said = c.execute(Statement::new(sql, vec![]), BOUNDS).await;
            let one_failed = rows(&mut by, &format!("SELECT roll_probe('{how} for all')")).await == truth;
            let what = format!("{sql}, {how} after {n}");
            match said {
                Ok(_) if undo.is_empty() => {}
                Ok(_) => _ = by.sequence(undo.into(), BOUNDS).await.unwrap_or_else(|e| panic!("{undo}: {e}")),
                Err(Error::Sql(_)) => failed += 1,
                Err(e) => panic!("{what}: {e}"),
            }
            assert!(c.state().autocommit, "{what}");
            // (For the one on which it failed too, which is made anew by this. Who only reads changes nothing.)
            if undo.is_empty() {
                rows(&mut c, "SELECT 1").await;
            } else {
                assert!(rows(&mut by, there).await == before && rows(&mut c, there).await == before, "{what}");
            }
            if !one_failed {
                println!("{what}: no more are needed");
                break;
            }
        }
    }
    assert!(rows(&mut c, there).await == before);
    assert_eq!(rows(&mut c, "PRAGMA integrity_check").await, [[Value::Text("ok".into())]]);
    failed
}

/// What others of its database hold is no reason to tell a small request that it's too large.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_request_is_busy_beside_a_large_one() {
    let pool = pool(512, 80);
    let db = open(&pool, "one").await;
    let (mut large, mut small) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    let mut n = 60;
    while code(run(&mut large, &if n == 60 { keep(n) } else { "INSERT INTO kept SELECT randomblob(1000000)".to_string() }).await) == "ok" {
        n += 1;
    }
    let began = Instant::now();
    assert_eq!(code(run(&mut small, &sort(20)).await), "SQLITE_BUSY");
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    drop(large);
    assert_eq!(code(run(&mut small, &sort(20)).await), "ok");
    assert_eq!(code(run(&mut small, &sort(90)).await), "SQLITE_NOMEM");
}

/// Those who wait for the write lock with much in their hands leave enough for the one who has it, on the smallest plan too.
#[tokio::test(flavor = "multi_thread")]
async fn who_waits_to_write_leaves_room_for_who_writes() {
    let pool = pool(512, 80);
    let db = open(&pool, "one").await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(b)").await.unwrap();
    run(&mut c, "BEGIN IMMEDIATE").await.unwrap();
    let insert = || Statement::new("INSERT INTO t VALUES (?)", vec![Value::Blob(vec![7u8; 12_000_000])]);
    let mut waiting = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let mut c = db.connect().await.unwrap();
        // (As clients do, they try again.)
        waiting.spawn(async move {
            while code(c.execute(insert(), BOUNDS).await) != "ok" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    for _ in 0..4 {
        c.execute(insert(), BOUNDS).await.unwrap();
    }
    run(&mut c, "COMMIT").await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), waiting.join_all()).await.expect("all of them in the end");
    assert_eq!(run(&mut c, "SELECT count(*) FROM t").await.unwrap().rows, [[Value::Integer(12)]]);
}

/// A large request that waits for memory gives up before rolld gives the worker up, however little time it has: it's told so, and nobody else of
/// the database loses a thing.
#[tokio::test(flavor = "multi_thread")]
async fn a_large_request_that_waits_costs_nobody_their_connection() {
    let pool = pool(512, 80);
    let db = open(&pool, "one").await;
    let (mut holds, mut beside) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    run(&mut beside, "CREATE TABLE t(b)").await.unwrap();
    run(&mut holds, &keep(55)).await.unwrap();
    beside.sequence("BEGIN; INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    let mut all = tokio::task::JoinSet::new();
    for time_ms in [1, 200, 1000, 20_000] {
        let mut c = db.connect().await.unwrap();
        all.spawn(async move {
            let began = Instant::now();
            let large = Statement::new("SELECT length(?)", vec![Value::Blob(vec![7u8; 16_000_000])]);
            let said = c.execute(large, Bounds { time_ms, ..BOUNDS }).await;
            (time_ms, code(said), began.elapsed(), code(run(&mut c, "SELECT 1").await))
        });
    }
    for (time_ms, said, after, then) in all.join_all().await {
        println!("{time_ms} ms: {said} after {after:?}");
        assert!(["SQLITE_BUSY", "SQLITE_INTERRUPT"].contains(&said.as_str()) && then == "ok" && after < Duration::from_secs(3), "{time_ms} ms: {said}, {after:?}, {then}");
    }
    run(&mut beside, "COMMIT").await.unwrap();
    assert_eq!(run(&mut holds, "SELECT count(*) FROM kept").await.unwrap().rows, [[Value::Integer(55)]]);
}

/// What `last_insert_rowid()` and the like say stays a connection's user's, though it's made anew after one request without memory, and the next
/// isn't even read.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_keeps_their_counts_without_memory() {
    let pool = pool(512, 80);
    let db = open(&pool, "one").await;
    let (mut c, mut by, mut holds) = (db.connect().await.unwrap(), db.connect().await.unwrap(), db.connect().await.unwrap());
    run(&mut c, "CREATE TABLE t(id INTEGER PRIMARY KEY)").await.unwrap();
    run(&mut c, "INSERT INTO t VALUES (41), (42)").await.unwrap();
    run(&mut by, "SELECT roll_probe('allocations always 0')").await.unwrap();
    assert_eq!(code(run(&mut c, "SELECT hex(randomblob(50000))").await), "SQLITE_BUSY");
    run(&mut by, "SELECT roll_probe('allocations for all')").await.unwrap();
    run(&mut holds, &keep(55)).await.unwrap();
    let large = Statement::new("SELECT length(?)", vec![Value::Blob(vec![7u8; 16_000_000])]);
    assert_eq!(code(c.execute(large, BOUNDS).await), "SQLITE_BUSY");
    assert_eq!(c.state().counts.last_insert_rowid, 42);
    assert_eq!(run(&mut c, "SELECT last_insert_rowid(), total_changes()").await.unwrap().rows, [[Value::Integer(42), Value::Integer(2)]]);
}

/// The smallest plan of the smallest node writes and reads the largest value.
#[tokio::test(flavor = "multi_thread")]
async fn the_largest_value_fits_the_least_that_a_database_has() {
    let pool = pool(512, 80);
    let db = open(&pool, "one").await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(b)").await.unwrap();
    let large = vec![7u8; 16_000_000];
    c.execute(Statement::new("INSERT INTO t VALUES (?)", vec![Value::Blob(large.clone())]), BOUNDS).await.unwrap();
    let read = run(&mut c, "SELECT b FROM t").await.unwrap();
    assert!(read.rows == [[Value::Blob(large)]]);
}

/// Workers that nobody uses go at once when the node has no room for another.
#[tokio::test(flavor = "multi_thread")]
async fn unused_workers_make_room() {
    let pool = pool(16, 16);
    let (one, other) = (open(&pool, "one").await, open(&pool, "other").await);
    for db in [&one, &other] {
        run(&mut db.connect().await.unwrap(), "SELECT 1").await.unwrap();
    }
    let used = other.connect().await.unwrap();
    let watch = tokio::spawn(async move {
        one.idle(Duration::from_secs(60)).await;
        assert!(one.try_close());
    });
    let third = open(&pool, "third").await;
    let began = Instant::now();
    run(&mut third.connect().await.unwrap(), "SELECT 1").await.unwrap();
    println!("the third began after {:?}", began.elapsed());
    watch.await.unwrap();
    assert!(!other.try_close());
    drop(used);
}

/// Who wants one more database on a full node waits, and is then told to try again, whichever of its connections asks. Nobody who is there
/// notices.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_database_on_a_full_node_is_told_to_try_again() {
    let pool = pool(16, 16);
    let (one, other, third) = (open(&pool, "one").await, open(&pool, "other").await, open(&pool, "third").await);
    let (mut a, mut b) = (one.connect().await.unwrap(), other.connect().await.unwrap());
    for c in [&mut a, &mut b] {
        c.sequence("CREATE TABLE t(n); BEGIN; INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    }
    let mut asks = tokio::task::JoinSet::new();
    for after in [0, 1, 500] {
        let third = third.clone();
        asks.spawn(async move {
            tokio::time::sleep(Duration::from_millis(after)).await;
            let began = Instant::now();
            (third.connect().await.map(|_| ()).map_err(|e| e.to_string()), began.elapsed())
        });
    }
    while let Ok(None) = tokio::time::timeout(Duration::from_millis(20), async { asks.try_join_next() }).await {
        for c in [&mut a, &mut b] {
            run(c, "INSERT INTO t VALUES (2)").await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (said, after) in asks.join_all().await {
        assert_eq!(said, Err("this node is busy: try again in a moment".into()));
        assert!((Duration::from_secs(4)..Duration::from_secs(7)).contains(&after), "{after:?}");
    }
    for c in [&mut a, &mut b] {
        run(c, "COMMIT").await.unwrap();
    }
    // One leaves: there is room.
    drop(a);
    one.close();
    assert_eq!(code(run(&mut third.connect().await.unwrap(), "SELECT 1").await), "ok");
}

/// A tenant's code in a worker that takes what it wasn't given: its process is ended.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_takes_more_is_ended() {
    let pool = pool(512, 272);
    // (gVisor doesn't say what a process holds of its own.)
    if std::fs::read_to_string("/proc/self/statm").unwrap().split(' ').nth(2) == Some("0") {
        return;
    }
    let db = open(&pool, "one").await;
    for (megabytes, ends) in [(40, false), (200, true)] {
        let mut c = db.connect().await.unwrap();
        let began = Instant::now();
        let r = c.execute(Statement::new(format!("SELECT roll_probe('{megabytes}')"), vec![]), BOUNDS).await;
        println!("{megabytes} MB: {:?} after {:?}", r.as_ref().map(|a| &a.rows), began.elapsed());
        assert_eq!(matches!(r, Err(Error::Lost(_))), ends, "{megabytes} MB: {r:?}");
        assert!(!ends || began.elapsed() < Duration::from_secs(4));
    }
    // The database goes on with a new one.
    run(&mut db.connect().await.unwrap(), "SELECT 1").await.unwrap();
}
