//! Sequential scans of a modelled heap whose rows aren't stored in heap order (rows an update
//! moved, rows put in free space) stream them in heap order (`exec::heaporder`), holding only
//! the displaced rows: what they return is what `ORDER BY ctid` returns, in and out of
//! transactions, under LIMIT, counted, and while the scan feeds an UPDATE of its own table.
//! A small table's rows are held from the first read and returned from there, and those of one
//! not big kept where they were read, their positions put in order (`exec::placed`): the same.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::exec::scan::{HEAP_ORDER_HELD, HEAP_ORDER_KEPT, HEAP_ORDER_PLACED, HEAP_ORDER_STREAMED};
use pg_engine::session::Session;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    open_with(dir, 64 << 20)
}

fn open_with(dir: &std::path::Path, cache_bytes: usize) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes,
        memtable_bytes: 8 << 20,
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: vec![("autovacuum_naptime".into(), "2147483".into())],
    })
    .unwrap()
}

fn out(s: &mut Session, sql: &str) -> Vec<String> {
    match s.query(sql) {
        Ok(r) => r
            .last()
            .map(|q| q.rows.iter().map(|row| format!("{row:?}")).collect())
            .unwrap_or_default(),
        Err(e) => vec![format!("ERROR: {}", e.message)],
    }
}

fn same_as_ctid_order(s: &mut Session, what: &str) {
    same_as_ctid_order_of(s, "t", what);
}

fn same_as_ctid_order_of(s: &mut Session, t: &str, what: &str) {
    for (q, oracle) in [
        ("SELECT a, b FROM t", "SELECT a, b FROM t ORDER BY ctid"),
        ("SELECT a FROM t WHERE b > 5", "SELECT a FROM t WHERE b > 5 ORDER BY ctid"),
        ("SELECT a, ctid FROM t LIMIT 37", "SELECT a, ctid FROM t ORDER BY ctid LIMIT 37"),
        ("SELECT count(*) FROM t WHERE b % 3 = 1", "SELECT count(*) FROM (SELECT b FROM t ORDER BY ctid) x WHERE b % 3 = 1"),
    ] {
        let (q, oracle) = (q.replace(" t", &format!(" {t}")), oracle.replace(" t", &format!(" {t}")));
        let (q, oracle) = (q.as_str(), oracle.as_str());
        let (got, want) = (out(s, q), out(s, oracle));
        assert!(!want.is_empty(), "{what}: {oracle} returned nothing");
        assert_eq!(got, want, "{what}: {q}");
    }
}

/// The tests here take turns: they compare counters of the whole process.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// An index scan's rows of equal keys come in heap order, as runs found entry by entry; on a
/// unique index's entries none is looked for (`distinct_entries`). Its range read over several
/// batches of entries returns every row, as the sequential scan does, and with a deferrable key
/// (runs looked for) the same.
#[test]
fn unique_index_range_reads_every_batch() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "u").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    s.query("CREATE TABLE u (id int PRIMARY KEY, v int NOT NULL); INSERT INTO u SELECT g, g % 97 FROM generate_series(1, 5000) g").unwrap();
    s.query("CREATE TABLE d (id int NOT NULL, v int NOT NULL); INSERT INTO d SELECT * FROM u; ALTER TABLE d ADD PRIMARY KEY (id) DEFERRABLE").unwrap();
    s.query("ANALYZE u; ANALYZE d").unwrap();
    let q = |t: &str| format!("SELECT count(v), sum(v), min(id), max(id) FROM (SELECT id, v FROM {t} WHERE id BETWEEN 100 AND 3099) x");
    s.query("SET enable_seqscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off").unwrap();
    for t in ["u", "d"] {
        let plan = out(&mut s, &format!("EXPLAIN (COSTS OFF) SELECT id, v FROM {t} WHERE id BETWEEN 100 AND 3099")).join(" ");
        assert!(plan.contains("Index Scan using"), "{t}: {plan}");
        let by_index = out(&mut s, &q(t));
        s.query("SET enable_seqscan = on; SET enable_indexscan = off").unwrap();
        let by_seq = out(&mut s, &q(t));
        s.query("SET enable_seqscan = off; SET enable_indexscan = on").unwrap();
        assert_eq!(by_index, by_seq, "{t}");
        assert!(by_index[0].starts_with("[Int8(3000)"), "{t}: {by_index:?}");
    }
}

#[test]
fn heap_order_scans_stream_displaced_rows() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            pg_engine::stack::set_limit(60 << 20);
            run();
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A float sum adds its rows in heap order, bit for bit, whichever way they are read: few rows
/// out of place or half of them, a small table or one of parallel scans, before a VACUUM and
/// after, the transaction's own writes, and rows another session changes after the snapshot.
#[test]
fn float_sums_add_in_heap_order() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| {
            pg_engine::stack::set_limit(60 << 20);
            let dir = tempfile::tempdir().unwrap();
            let engine = open(dir.path());
            let (mut s, mut other) = (engine.connect(1, "postgres", "postgres", "t").unwrap(), engine.connect(2, "postgres", "postgres", "t").unwrap());
            for (rows, moved) in [(2_000, "a % 2 = 0"), (20_000, "a % 3 <> 0"), (60_000, "a % 2 = 0"), (60_000, "a % 5000 = 7")] {
                let what = format!("{rows} rows, {moved} moved");
                s.query(&format!(
                    "DROP TABLE IF EXISTS f; CREATE TABLE f (a int, x float8, pad text); \
                     INSERT INTO f SELECT i, 1.0 / i, repeat('x', 90) FROM generate_series(1, {rows}) i; UPDATE f SET x = -x WHERE {moved}"
                ))
                .unwrap();
                let same = |s: &mut Session, when: &str| {
                    // (Sorted by ctid, added one by one.)
                    let want = out(s, "SELECT sum(x ORDER BY c)::text, sum(x ORDER BY c) FILTER (WHERE a % 7 = 3)::text FROM (SELECT a, x, ctid c FROM f) z");
                    for workers in [0, 2] {
                        s.query(&format!("SET max_parallel_workers_per_gather = {workers}")).unwrap();
                        assert_eq!(out(s, "SELECT sum(x)::text, sum(x) FILTER (WHERE a % 7 = 3)::text FROM f"), want, "{what}, {when}, {workers} workers");
                        let grouped = "SELECT a % 7, sum(x)::text FROM f GROUP BY 1 ORDER BY 1";
                        let by_ctid = "SELECT g, sum(x ORDER BY c)::text FROM (SELECT a % 7 g, x, ctid c FROM f) z GROUP BY 1 ORDER BY 1";
                        assert_eq!(out(s, grouped), out(s, by_ctid), "{what}, {when}, {workers} workers, grouped");
                    }
                };
                same(&mut s, "after the UPDATE");
                s.query("BEGIN; DELETE FROM f WHERE a % 11 = 5; INSERT INTO f SELECT i, 0.1 * i, 'n' FROM generate_series(1, 500) i; UPDATE f SET x = x / 3 WHERE a % 13 = 1").unwrap();
                same(&mut s, "own writes");
                s.query("ROLLBACK").unwrap();
                s.query("DELETE FROM f WHERE a % 4 = 1").unwrap();
                s.query("VACUUM f").unwrap();
                same(&mut s, "after a VACUUM");
                s.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
                let before = out(&mut s, "SELECT sum(x)::text FROM f");
                other.query("UPDATE f SET x = x * 7 WHERE a % 3 = 0").unwrap();
                assert_eq!(out(&mut s, "SELECT sum(x)::text FROM f"), before, "{what}: rows as the snapshot has them");
                same(&mut s, "changed by another session");
                s.query("COMMIT").unwrap();
                assert_ne!(out(&mut s, "SELECT sum(x)::text FROM f"), before);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

fn run() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    s.query("CREATE TABLE t (a int PRIMARY KEY, b int, pad text)").unwrap();
    s.query("INSERT INTO t SELECT i, i % 11, repeat('x', 40) FROM generate_series(1, 3000) i").unwrap();
    // A key range moved to the end, scattered rows moved, rows deleted and their space
    // reused by new rows of greater keys.
    s.query("UPDATE t SET b = b + 1 WHERE a <= 300").unwrap();
    s.query("UPDATE t SET b = b + 2 WHERE a % 97 = 0").unwrap();
    s.query("DELETE FROM t WHERE a % 50 = 1").unwrap();
    s.query("VACUUM t").unwrap();
    s.query("INSERT INTO t SELECT i, i % 7, 'y' FROM generate_series(3001, 3040) i").unwrap();

    let (placed, streamed) = (HEAP_ORDER_PLACED.load(Relaxed), HEAP_ORDER_STREAMED.load(Relaxed));
    same_as_ctid_order(&mut s, "committed");
    assert!(HEAP_ORDER_PLACED.load(Relaxed) > placed, "the rows placed where they were read");
    assert_eq!(HEAP_ORDER_STREAMED.load(Relaxed), streamed, "a table not big isn't read again");

    // A table of more pages than are held (16 MB): streamed, the displaced rows alone held.
    s.query("CREATE TABLE w (a int PRIMARY KEY, b int, pad text)").unwrap();
    s.query("ALTER TABLE w ALTER pad SET STORAGE PLAIN").unwrap();
    s.query("INSERT INTO w SELECT i, i % 11, repeat('x', 1900) FROM generate_series(1, 9000) i").unwrap();
    s.query("UPDATE w SET b = b + 1 WHERE a <= 300").unwrap();
    s.query("UPDATE w SET b = b + 2 WHERE a % 97 = 0").unwrap();
    s.query("DELETE FROM w WHERE a % 50 = 1").unwrap();
    s.query("VACUUM w").unwrap();
    s.query("INSERT INTO w SELECT i, i % 7, 'y' FROM generate_series(9001, 9040) i").unwrap();
    let held = HEAP_ORDER_HELD.load(Relaxed);
    same_as_ctid_order_of(&mut s, "w", "big");
    assert!(HEAP_ORDER_STREAMED.load(Relaxed) > streamed, "the scans streamed");
    let per_scan = (HEAP_ORDER_HELD.load(Relaxed) - held) / (HEAP_ORDER_STREAMED.load(Relaxed) - streamed);
    assert!(per_scan < 1000, "only the displaced rows held: {per_scan} of ~8,860");
    // (So an aggregation on this thread, and a filter above the scan with workers on: neither
    // holds the table to place its rows.)
    let listed = pg_engine::exec::parscan::LIST_FILL_ROWS.load(Relaxed);
    // (Of a column no index has: by an index alone the sum adds in its order, here as in PostgreSQL.)
    let (sum, by_ctid) = ("SELECT sum(a / 7.0::float8 + b)::text FROM w", "SELECT sum(v ORDER BY c)::text FROM (SELECT a / 7.0::float8 + b v, ctid c FROM w) z");
    assert_eq!(out(&mut s, sum), out(&mut s, by_ctid));
    s.query("SET max_parallel_workers_per_gather = 2").unwrap();
    let like = "SELECT a, b FROM w WHERE pad LIKE '%xy%' OR a::text LIKE '%77%'";
    assert_eq!(out(&mut s, like), out(&mut s, &format!("{like} ORDER BY ctid")));
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(pg_engine::exec::parscan::LIST_FILL_ROWS.load(Relaxed), listed, "a big table's rows aren't held");
    s.query("DROP TABLE w").unwrap();

    // The transaction's own writes, and a scan feeding an UPDATE of its own table.
    s.query("BEGIN").unwrap();
    s.query("UPDATE t SET b = b + 1 WHERE a % 10 = 3").unwrap();
    s.query("INSERT INTO t VALUES (5000, 1, 'z')").unwrap();
    same_as_ctid_order(&mut s, "own writes");
    let before = out(&mut s, "SELECT count(*), sum(b)::bigint FROM t");
    s.query("UPDATE t SET b = b + 1").unwrap();
    let after = out(&mut s, "SELECT count(*), (sum(b) - count(*))::bigint FROM t");
    assert_eq!(before.len(), 1);
    assert_eq!(before, after, "each row updated once");
    same_as_ctid_order(&mut s, "after updating every row");
    s.query("ROLLBACK").unwrap();
    same_as_ctid_order(&mut s, "rolled back");

    // A small table (held whole from the first read), its rows moved by updates; a prepared
    // statement's generic plan filtering on `$1` (the filter's kernel takes the parameter's
    // value), as an UPDATE's scan and a plain one.
    s.query("CREATE TABLE u (a int, b int, pad text)").unwrap();
    s.query("INSERT INTO u SELECT i, i % 11, repeat('x', 20) FROM generate_series(1, 300) i").unwrap();
    s.query("UPDATE u SET b = b + 1 WHERE a % 7 = 0").unwrap();
    s.query("UPDATE u SET b = b + 1 WHERE a <= 30").unwrap();
    let streamed = HEAP_ORDER_STREAMED.load(Relaxed);
    same_as_ctid_order_of(&mut s, "u", "small");
    assert_eq!(HEAP_ORDER_STREAMED.load(Relaxed), streamed, "a small table's rows held, not streamed");
    s.query("PREPARE up(int, int) AS UPDATE u SET b = b + $2 WHERE a = $1 RETURNING a, b").unwrap();
    s.query("PREPARE sel(int) AS SELECT a FROM u WHERE b = $1").unwrap();
    s.query("SET plan_cache_mode = force_generic_plan").unwrap();
    let kept = HEAP_ORDER_KEPT.load(Relaxed);
    for i in 1..=12 {
        let a = i * 23 % 300 + 1;
        let want = out(&mut s, &format!("SELECT a, b + {i} FROM u WHERE a = {a}"));
        assert_eq!(out(&mut s, &format!("EXECUTE up({a}, {i})")), want, "generic UPDATE of a = {a}");
        let want = out(&mut s, &format!("SELECT a FROM u WHERE b = {} ORDER BY ctid", i % 11));
        assert_eq!(out(&mut s, &format!("EXECUTE sel({})", i % 11)), want, "generic SELECT of b = {}", i % 11);
    }
    s.query("RESET plan_cache_mode").unwrap();
    assert!(HEAP_ORDER_KEPT.load(Relaxed) > kept, "the scans read its kept hot range");
    same_as_ctid_order_of(&mut s, "u", "small, after the prepared updates");
    // (Its range kept hot by now: the rows the filter rejects over their stored values are
    // left in the chains, and counted as before.)
    let plan = out(&mut s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT a FROM u WHERE a = 5");
    assert!(plan.iter().any(|l| l.contains("Rows Removed by Filter: 299")), "{plan:?}");
}

/// The rows of `t` (a unique index on `id`) by reading it, by their keys, and changed by them.
fn each_row_by_its_key(s: &mut Session, want: &[String], what: &str) {
    const Q: &str = "SELECT id, a, b FROM t WHERE id > 0 ORDER BY id";
    for way in ["seqscan", "indexscan"] {
        out(s, &format!("SET enable_seqscan = {way_s}; SET enable_indexscan = {way_i}; SET enable_bitmapscan = off", way_s = way == "seqscan", way_i = way == "indexscan"));
        assert!(out(s, Q) == want, "{what}: the rows by {way}");
    }
    let one = "SELECT count(*) FROM t x WHERE NOT EXISTS (SELECT 1 FROM t y WHERE y.id = x.id AND y.a = x.a AND y.b = x.b OFFSET 0)";
    assert_eq!(out(s, one), ["[Int8(0)]"], "{what}: each by its key");
    let n = want.len();
    assert_eq!(out(s, "WITH u AS (UPDATE t SET a = a + 1 WHERE id > 0 RETURNING 1) SELECT count(*) FROM u"), [format!("[Int8({n})]")], "{what}: changed by its key");
    out(s, "RESET ALL");
    assert_eq!(out(s, "SELECT count(*), count(DISTINCT id) FROM t"), [format!("[Int8({n}), Int8({n})]")], "{what}: changed, each once");
}

/// A large DELETE of a table with rows an UPDATE moved into the room a VACUUM made, which its scan
/// reads in heap order: every row it leaves, by reading the table and by its key. Its scan gives
/// no rows to a new file of the table (one is begun, and given up).
#[test]
fn a_large_delete_after_moved_rows() {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let ok = |s: &mut Session, q: &str| drop(s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}")));
    // (The rows, their length, one in how many of them stays, the room, the rows moved there, those
    // deleted. The first table is put in order in memory, the others have more pages than that.)
    for (rows, width, stays, room, moved, deleted) in [
        (189_970, 0, 4, (480, 600), (66_038, 66_038), "id % 4 <> 2"),
        (70_000, 220, 50, (480, 2_000), (47_251, 48_750), "c > 0"),
        (70_000, 220, 50, (966, 2_505), (55_246, 56_745), "c > 0"),
    ] {
        let what = format!("{rows} rows, {moved:?} moved to {room:?}");
        // (An engine for each: no merge of another's files is due. The rows of an INSERT are a file of
        // their own, as a server's of this size are; and the cache is one that a statement may hold
        // so many rows of.)
        let dir = tempfile::tempdir().unwrap();
        let engine = pg_engine::storage::with_txn_spill_bytes(1 << 20, || open_with(dir.path(), 256 << 20));
        let mut s = engine.connect(1, "postgres", "postgres", "test").unwrap();
        ok(&mut s, &format!("CREATE TABLE t (id int NOT NULL, a int, b text, c int NOT NULL) WITH (autovacuum_enabled = off);
            INSERT INTO t SELECT g, g, repeat('x', {width}) || 'some text ' || g % 100,
                CASE WHEN g % {stays} <> 0 OR g BETWEEN {} AND {} THEN 1 ELSE 0 END FROM generate_series(1, {rows}) g;
            CREATE UNIQUE INDEX t_id ON t (id); CREATE INDEX t_a ON t (a); CREATE INDEX t_b ON t (b);
            DELETE FROM t WHERE id BETWEEN {} AND {}", moved.0, moved.1, room.0, room.1));
        ok(&mut s, "VACUUM (INDEX_CLEANUP ON) t");
        ok(&mut s, &format!("UPDATE t SET a = -1 WHERE id BETWEEN {} AND {}", moved.0, moved.1));
        assert_eq!(out(&mut s, "SELECT max((ctid::text::point)[0]) < 200 FROM t WHERE a = -1"), ["[Bool(true)]"], "{what}: to the front");
        // (All of it, what is in memory too, merged into the table's own file, which a new file can
        // take the place of: not left to whether the background thread has come to it yet.)
        engine.databases_flushed_for_test(false);
        engine.compact_for_test().unwrap();
        let want = out(&mut s, &format!("SELECT id, a, b FROM t WHERE NOT ({deleted}) ORDER BY id"));
        let before = engine.rewrite_counts_for_test();
        ok(&mut s, &format!("DELETE FROM t WHERE {deleted}"));
        let why = pg_engine::storage::rewrite::last_why();
        // (The background thread's work: a file put in place or given up.)
        let mut now = engine.rewrite_counts_for_test();
        for _ in 0..1000 {
            if now != before {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            now = engine.rewrite_counts_for_test();
        }
        assert_eq!(out(&mut s, &format!("SELECT count(*) FROM t WHERE {deleted}")), ["[Int8(0)]"], "{what}");
        each_row_by_its_key(&mut s, &want, &what);
        // (One was begun, and given up for the order the scan reads in: the case is the one meant.)
        assert!(now.0 == before.0 && now.1 > before.1, "{what}: {before:?}, then {now:?}: {why}");
        assert!(why.ends_with("a row not as stored, or a scan of a part"), "{what}: {why}");
    }
}
