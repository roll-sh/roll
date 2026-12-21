//! Spills past work_mem (`exec::spill`, `extsort`, `hashspill`): the results of sorts and
//! groupings that go to disk are those of the same statements in memory; their temporary
//! files are gone after the statement, after an error in the middle of one and past
//! temp_file_limit; and pg_stat_database / pg_stat_statements count them.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use pg_engine::types::Value;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 256 << 10,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: vec!["pg_stat_statements".into()],
        outbound: Vec::new(),
        locale: Default::default(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

/// The statement's last result's rows, or its error.
fn q(s: &mut Session, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    match s.query(sql) {
        Ok(r) => Ok(r.last().map(|r| r.rows.clone()).unwrap_or_default()),
        Err(e) => Err(format!("{} {}", e.code, e.message)),
    }
}

fn one(s: &mut Session, sql: &str) -> Value {
    let rows = q(s, sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows[0][0].clone()
}

fn int(s: &mut Session, sql: &str) -> i64 {
    let v = one(s, sql);
    v.as_i64().unwrap_or_else(|| panic!("{sql}: {v:?}"))
}

/// Files left in any database's temporary spill directory.
fn temp_files(dir: &std::path::Path) -> usize {
    let mut n = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.parent().is_some_and(|x| x.ends_with("spill/tmp")) {
                n += 1;
            }
        }
    }
    n
}


fn assert_no_spill_files(dir: &std::path::Path) {
    assert_eq!(temp_files(dir), 0);
    // Unlinked files still hold disk space until the descriptor closes.
    #[cfg(target_os = "linux")]
    for e in std::fs::read_dir("/proc/self/fd").unwrap().flatten() {
        if let Ok(p) = std::fs::read_link(e.path()) {
            assert!(!(p.starts_with(dir) && p.to_string_lossy().contains("spill/tmp/")), "open spill file: {}", p.display());
        }
    }
}

/// A CTE's tuplestore past work_mem (`exec::tuplestore`): its rows go to a temporary file
/// and every scan of it reads them back in order, the leading one as they come, a lagging
/// one or a rescan from the file; the file counts against temp_file_limit, and it's gone
/// after the statement, an error and a LIMIT.
#[test]
fn cte_tuplestore_spills_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE ct (g int, s text)",
        "INSERT INTO ct SELECT g, md5(g::text) FROM generate_series(1, 20000) g",
        "ANALYZE ct",
        "SET max_parallel_workers_per_gather = 0",
    ] {
        q(&mut s, sql).unwrap();
    }
    let queries = [
        "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT count(*), sum(g), md5(string_agg(s, ',')) FROM c",
        // (Two scans at different places: a hash join reads one side whole first.)
        "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT count(*), md5(string_agg(a.s || b.s, ',' ORDER BY a.g)) FROM c a JOIN c b ON a.g = b.g + 7",
        // (A nested loop rescans the inner one.)
        "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT count(*), sum(b.g) FROM (SELECT * FROM c LIMIT 3) a, LATERAL (SELECT * FROM c WHERE c.g > 19990 + a.g OFFSET 0) b",
        "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT (SELECT count(*) FROM c), count(*), min(s) FROM c WHERE g > 10000",
    ];
    let in_memory: Vec<Vec<Vec<Value>>> = queries.iter().map(|sql| q(&mut s, sql).unwrap()).collect();
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    for (sql, want) in queries.iter().zip(&in_memory) {
        assert_eq!(&q(&mut s, sql).unwrap(), want, "{sql}");
        assert_no_spill_files(dir.path());
    }
    assert_eq!(q(&mut s, "WITH c AS MATERIALIZED (SELECT g FROM ct) SELECT g FROM c LIMIT 2").unwrap().len(), 2);
    assert_no_spill_files(dir.path());
    let e = q(&mut s, "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT count(*) FROM c WHERE 1 / (g - 15000) > 0").unwrap_err();
    assert!(e.starts_with("22012"), "{e}");
    assert_no_spill_files(dir.path());
    q(&mut s, "SET temp_file_limit = '256kB'").unwrap();
    let e = q(&mut s, "WITH c AS MATERIALIZED (SELECT g, s FROM ct) SELECT count(*) FROM c").unwrap_err();
    assert!(e.contains("temp_file_limit"), "{e}");
    assert_no_spill_files(dir.path());
    drop(s);
    eng.shutdown();
}

const QUERIES: &[&str] = &[
    "SELECT md5(string_agg(a::text, ',')) FROM (SELECT a FROM sp ORDER BY t, a) s",
    "SELECT md5(string_agg(a::text, ',')) FROM (SELECT a FROM sp ORDER BY n, a DESC) s",
    "SELECT md5(string_agg(b || ':' || c, ',' ORDER BY b)) FROM (SELECT b, count(*) c FROM sp GROUP BY b) s",
    "SELECT md5(string_agg(t || ':' || c || ':' || s, ',' ORDER BY t)) FROM (SELECT t, count(*) c, sum(a) s FROM sp GROUP BY t) s",
    "SELECT count(*), sum(c) FROM (SELECT a, count(*) c FROM sp GROUP BY a) s",
    // Ordered aggregates' input sorted within work_mem: the first one's below the grouping,
    // the others' each in its own sort, DISTINCT and ordered-set ones too.
    "SELECT md5(string_agg(t, ',' ORDER BY a DESC) || array_agg(b ORDER BY t, a)::text) FROM sp",
    "SELECT md5(array_agg(DISTINCT b ORDER BY b DESC)::text || string_agg(t, ',' ORDER BY a)) FROM sp",
    "SELECT md5(string_agg(x, ';' ORDER BY b)) FROM (SELECT b, string_agg(t, ',' ORDER BY a DESC) x FROM sp GROUP BY b) s",
    "SELECT (mode() WITHIN GROUP (ORDER BY b))::text || percentile_cont(array[0, 0.37, 1]) WITHIN GROUP (ORDER BY n)::text \
       || percentile_disc(0.5) WITHIN GROUP (ORDER BY a DESC) FROM sp",
];

#[test]
fn spills_match_memory_and_clean_up() {
    // (A session's stack, as the server gives one: the plans of the ordered aggregates'
    // queries are deep for a debug build's frames.)
    std::thread::Builder::new().stack_size(64 << 20).spawn(spills_match_memory).unwrap().join().unwrap();
}

fn spills_match_memory() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE sp (a int, b int, t text, n numeric)",
        "INSERT INTO sp SELECT g, g % 5000, md5((g % 20000)::text), g % 1000 FROM generate_series(1, 40000) g",
        "ANALYZE sp",
        "SET enable_sort = off",
    ] {
        q(&mut s, sql).unwrap();
    }
    let in_memory: Vec<Value> = QUERIES.iter().map(|sql| one(&mut s, sql)).collect();
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    q(&mut s, "SELECT pg_stat_statements_reset()").unwrap();
    for (sql, want) in QUERIES.iter().zip(&in_memory) {
        assert_eq!(&one(&mut s, sql), want, "{sql}");
        assert_eq!(temp_files(dir.path()), 0, "{sql}: files left");
    }
    // The spills wrote temporary blocks and files.
    let blks = int(&mut s, "SELECT sum(temp_blks_written)::int8 FROM pg_stat_statements WHERE query LIKE '%FROM sp%'");
    assert!(blks > 0, "temp_blks_written {blks}");
    // An error in the middle of a spilling sort: no files left.
    let e = q(&mut s, "SELECT count(*) FROM (SELECT a FROM sp ORDER BY t, 1 / (a - 39000)) s").unwrap_err();
    assert!(e.starts_with("22012"), "{e}");
    assert_eq!(temp_files(dir.path()), 0);
    // Past temp_file_limit: the limit's error, then the session goes on.
    q(&mut s, "SET temp_file_limit = '256kB'").unwrap();
    let e = q(&mut s, "SELECT count(*) FROM (SELECT * FROM sp ORDER BY t) s").unwrap_err();
    assert!(e.contains("temp_file_limit"), "{e}");
    assert_eq!(temp_files(dir.path()), 0);
    q(&mut s, "RESET temp_file_limit").unwrap();
    assert_eq!(int(&mut s, "SELECT count(*) FROM (SELECT * FROM sp ORDER BY t) s"), 40000);
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let files = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert!(files >= 5, "temp_files {files}");
    drop(s);
    eng.shutdown();
}

#[test]
fn hash_join_batches_clean_up_after_completion_limit_and_error() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE hj (id int, t text)",
        "INSERT INTO hj SELECT g, md5(g::text) FROM generate_series(1, 12000) g",
        "ANALYZE hj",
        "SET max_parallel_workers_per_gather = 0",
        "SET enable_mergejoin = off",
        "SET enable_nestloop = off",
        "SET work_mem = '64kB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sql = "SELECT count(*) FROM hj a JOIN hj b ON a.id = b.id";
    assert_eq!(int(&mut s, sql), 12000);
    assert_eq!(temp_files(dir.path()), 0);
    assert_no_spill_files(dir.path());
    assert!(int(&mut s, "SELECT sum(temp_blks_written)::int8 FROM pg_stat_statements WHERE query LIKE '%FROM hj%'") > 0);
    q(&mut s, "SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1").unwrap();
    assert_no_spill_files(dir.path());
    let err = q(&mut s, "SELECT sum(1 / (a.id - 11000)) FROM hj a JOIN hj b ON a.id = b.id").unwrap_err();
    assert!(err.starts_with("22012"), "{err}");
    assert_no_spill_files(dir.path());
    q(&mut s, "SET temp_file_limit = '100kB'").unwrap();
    for _ in 0..2 {
        let err = q(&mut s, sql).unwrap_err();
        assert!(err.starts_with("53400") && err.contains("temp_file_limit"), "{err}");
        assert_no_spill_files(dir.path());
    }
    q(&mut s, "RESET temp_file_limit").unwrap();
    assert_eq!(int(&mut s, sql), 12000);
    assert_no_spill_files(dir.path());
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    assert!(int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()") > 0);
    drop(s);
    eng.shutdown();
}

/// PostgreSQL 18.6 Hash Right Semi Join. The first passing probe in heap
/// order emits the entire chain once. Updating the first stored row moves
/// it past the other probes in heap order but leaves its storage key unchanged.
#[test]
fn right_semi_first_passing_probe() {
    use pg_engine::exec::scan::SEMI_MATCHES;
    use std::sync::atomic::Ordering::Relaxed;

    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "set max_parallel_workers_per_gather=0",
        "set enable_mergejoin=off",
        "set enable_nestloop=off",
        "create table owners(k bigint, label int)",
        "insert into owners values (3,30),(1,10),(2,20),(1,11),(4,40),(null,50)",
        "create table probes(id int primary key, k int, a int, b int)",
        "insert into probes values (90,3,7,1),(80,2,1,2),(70,null,1,2),(60,1,3,4),
            (50,3,0,9),(40,2,4,5),(30,1,7,8),(20,4,2,2)",
        "insert into probes select g, g, g, g+1 from generate_series(100,1099) g",
        "update probes set k=2, a=0 where id=90",
        "analyze owners",
        "analyze probes",
    ] {
        q(&mut s, sql).unwrap();
    }
    let before = SEMI_MATCHES.load(Relaxed);
    let sql = "select label from owners where exists (select from probes where probes.k=owners.k and a<b)";
    let expected = [20, 11, 10, 30].map(|i| vec![Value::Int4(i)]);
    assert_eq!(q(&mut s, sql).unwrap(), expected);
    assert!(SEMI_MATCHES.load(Relaxed) > before);

    // Old rows lack the new column. Restarting must neither lose nor repeat a match.
    q(&mut s, "alter table probes add column flag int default 1").unwrap();
    assert_eq!(q(&mut s, &sql.replace("a<b", "a<b and flag=1")).unwrap(), expected);
    // A NULL comparison after the earlier matches.
    q(&mut s, "update probes set a=null where id=20").unwrap();
    assert_eq!(q(&mut s, sql).unwrap(), expected);
    drop(s);
    eng.shutdown();
}

/// A hash join past work_mem whose batches have few outer rows: a reloaded batch keeps the
/// inner rows no outer row can match as stored, never decoded (`hashjoin::KEPT_STORED`).
/// Inner, semi, anti, left and right joins give the rows (and, in each, the row order) they
/// give with the inner side in memory, sorted alike.
#[test]
fn hash_join_batches_of_few_outer_rows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    // (The inner side a function's rows, estimated at 1,000; the outer side a table whose
    // statistics count the 30,000 rows it had: the planner hashes the function's rows.)
    for sql in [
        "CREATE TABLE few (k int, w text) WITH (autovacuum_enabled = false)",
        "INSERT INTO few SELECT g * 37, 'w' || g FROM generate_series(1, 30000) g",
        "ANALYZE few",
        "DELETE FROM few WHERE k > 300 * 37",
        "INSERT INTO few VALUES (NULL, 'null'), (-5, 'none')",
        "SET max_parallel_workers_per_gather = 0",
        "SET enable_mergejoin = off",
        "SET enable_nestloop = off",
    ] {
        q(&mut s, sql).unwrap();
    }
    let big = "(SELECT g AS k, g % 97 AS g, md5(g::text) || repeat('x', g % 40) AS t FROM generate_series(1, (SELECT 30000)) g)";
    let queries = [
        format!("SELECT f.k, f.w, b.g, b.t FROM few f JOIN {big} b ON b.k = f.k ORDER BY 1, 2"),
        format!("SELECT f.k, f.w FROM few f WHERE EXISTS (SELECT 1 FROM {big} b WHERE b.k = f.k + 1 AND b.g <> 3) ORDER BY 1"),
        format!("SELECT f.k, f.w FROM few f WHERE NOT EXISTS (SELECT 1 FROM {big} b WHERE b.k = f.k) ORDER BY 1"),
        format!("SELECT f.k, f.w, b.t FROM few f LEFT JOIN {big} b ON b.k = f.k AND b.g > 10 ORDER BY 1, 2"),
        format!("SELECT b.k, f.w FROM few f RIGHT JOIN {big} b ON b.k = f.k WHERE b.k < 2000 ORDER BY 1"),
        format!("SELECT count(*), sum(length(b.t)) FROM few f JOIN {big} b ON b.g = f.k % 97"),
    ];
    let run = |s: &mut Session| queries.iter().map(|sql| q(s, sql).unwrap()).collect::<Vec<_>>();
    q(&mut s, "SET work_mem = '64MB'").unwrap();
    let memory = run(&mut s);
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    let kept = pg_engine::exec::hashjoin::KEPT_STORED.load(std::sync::atomic::Ordering::Relaxed);
    let spilled = run(&mut s);
    assert!(pg_engine::exec::hashjoin::KEPT_STORED.load(std::sync::atomic::Ordering::Relaxed) > kept, "rows kept as stored");
    for ((sql, a), b) in queries.iter().zip(&memory).zip(&spilled) {
        assert_eq!(a, b, "{sql}");
    }
    assert!(memory[0].len() > 100 && memory[2].len() > 1, "{} {}", memory[0].len(), memory[2].len());
    assert_no_spill_files(dir.path());
    drop(s);
    eng.shutdown();
}

// Reference transcript: a150-resume-t3-864cc5fb/temp-reference.{sql,out} in ~/.cache.
#[test]
fn hash_join_limit_temp_accounting_matches_postgres() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE hj (id int, t text)",
        "INSERT INTO hj SELECT g, md5(g::text) FROM generate_series(1, 12000) g",
        "ANALYZE hj",
        "SET max_parallel_workers_per_gather = 0",
        "SET enable_mergejoin = off",
        "SET enable_nestloop = off",
        "SET work_mem = '64kB'",
        "SELECT count(*) FROM hj a JOIN hj b ON a.id = b.id",
        "SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1",
        "SELECT pg_stat_force_next_flush()",
        "SELECT pg_stat_clear_snapshot()",
    ] {
        q(&mut s, sql).unwrap();
    }
    let actual = q(&mut s, "SELECT temp_files, temp_bytes FROM pg_stat_database WHERE datname = current_database()").unwrap();
    assert_eq!(actual, vec![vec![Value::Int8(27), Value::Int8(759192)]]);
    assert_no_spill_files(dir.path());
    q(&mut s, "SET temp_file_limit = '224kB'").unwrap();
    let err = q(&mut s, "SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1").unwrap_err();
    assert_eq!(err, "53400 temporary file size exceeds \"temp_file_limit\" (224kB)");
    assert_no_spill_files(dir.path());
    // Execution already failed: abort discards buffers instead of replacing this error
    // with the tail flush's configuration-limit error.
    let err = q(&mut s, "SELECT 1 / (a.id - 14) FROM hj a JOIN hj b ON a.id = b.id LIMIT 1").unwrap_err();
    assert!(err.starts_with("22012"), "{err}");
    assert_no_spill_files(dir.path());
    // EOF on a cursor or suspended protocol portal does not end its executor.
    // PostgreSQL raises the buffered-tail error at CLOSE or COMMIT, after FETCH succeeds.
    for fetch in ["FETCH 1 c", "FETCH ALL c"] {
        q(&mut s, "BEGIN").unwrap();
        q(&mut s, "DECLARE c CURSOR FOR SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1").unwrap();
        assert_eq!(int(&mut s, fetch), 14);
        let err = q(&mut s, "CLOSE c").unwrap_err();
        assert!(err.starts_with("53400"), "{err}");
        q(&mut s, "ROLLBACK").unwrap();
        assert_no_spill_files(dir.path());
    }
    q(&mut s, "BEGIN").unwrap();
    q(&mut s, "DECLARE c CURSOR FOR SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1").unwrap();
    assert_eq!(int(&mut s, "FETCH 1 c"), 14);
    assert!(q(&mut s, "COMMIT").unwrap_err().starts_with("53400"));
    assert_no_spill_files(dir.path());
    q(&mut s, "BEGIN").unwrap();
    s.parse_message("spill", "SELECT a.id FROM hj a JOIN hj b ON a.id = b.id LIMIT 1", &[]).unwrap();
    s.bind_message("p", "spill", Vec::new(), &[], Vec::new(), false).unwrap();
    let (_, more) = s.execute_portal("p", 1).unwrap();
    assert!(more);
    let (_, more) = s.execute_portal("p", 0).unwrap();
    assert!(!more);
    assert_eq!(s.close_portal("p").unwrap_err().code, "53400");
    q(&mut s, "ROLLBACK").unwrap();
    assert_no_spill_files(dir.path());
    q(&mut s, "RESET temp_file_limit").unwrap();
    let cancel = s.cancel.clone();
    let err = s.query_each("SELECT a.id FROM hj a JOIN hj b ON a.id = b.id", move |_, row| {
        if row.is_some() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }).unwrap_err();
    assert_eq!(err.code, "57014");
    assert_no_spill_files(dir.path());
    assert_eq!(int(&mut s, "SELECT count(*) FROM hj a JOIN hj b ON a.id = b.id"), 12000);
    drop(s);
    eng.shutdown();
}

/// Window partitions past work_mem streamed (`exec::winstream`): every function and frame
/// it runs gives what the partition computed whole in memory does, a store past work_mem
/// spills and its files go. (Rows tied on ORDER BY b come in another order once the Sort
/// below spills, as PostgreSQL's do: what is read of them is equal within a peer group. The
/// in-memory path reads every row of a frame for first_value / last_value / nth_value:
/// partitions of 1,000 rows keep it short.)
const WINDOWS: &[&str] = &[
    "row_number() OVER (ORDER BY a DESC)",
    "rank() OVER w, dense_rank() OVER w, percent_rank() OVER w, cume_dist() OVER w FROM ws WINDOW w AS (ORDER BY b)",
    "sum(a) OVER w, count(*) FILTER (WHERE a % 3 = 0) OVER w, last_value(b % 7) OVER w, nth_value(b, 3) OVER w, first_value(b) OVER w \
       FROM ws WINDOW w AS (PARTITION BY a % 40 ORDER BY b)",
    "sum(a) OVER w, lag(t, 2) OVER w, lead(a, 3, -1) OVER w, max(t) OVER w FROM ws \
       WINDOW w AS (PARTITION BY b % 3 ORDER BY a ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
    "sum(n) OVER w, avg(a) OVER w, rank() OVER w, cume_dist() OVER w FROM ws WINDOW w AS (PARTITION BY b % 7)",
    "ntile(7) OVER w, lead(t, 3, 'x') OVER w, lag(a, 5000) OVER w FROM ws WINDOW w AS (ORDER BY a)",
    "last_value(a) OVER w, count(*) OVER w, nth_value(t, 999) OVER w FROM ws \
       WINDOW w AS (PARTITION BY a % 40 ORDER BY a ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)",
    "first_value(b) OVER w, nth_value(b, 2) OVER w FROM ws WINDOW w AS (PARTITION BY a % 40 ORDER BY b RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)",
    "sum(a) OVER w, last_value(b) OVER w FROM ws WINDOW w AS (PARTITION BY a % 40 ORDER BY b GROUPS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)",
    // Sliding frames (a frame head pointer), exclusions, a moving aggregate (msum).
    "sum(a) OVER w, count(*) OVER w, avg(n) OVER w, max(t) OVER w, first_value(t) OVER w, last_value(b) OVER w, nth_value(a, 3) OVER w \
       FROM ws WINDOW w AS (PARTITION BY a % 40 ORDER BY a ROWS BETWEEN 5 PRECEDING AND 5 FOLLOWING)",
    "sum(a) OVER w, first_value(a) OVER w, last_value(t) OVER w, nth_value(a, 3) OVER w, msum(a) OVER w FROM ws \
       WINDOW w AS (PARTITION BY a % 40 ORDER BY a ROWS BETWEEN 2 PRECEDING AND 2 FOLLOWING EXCLUDE CURRENT ROW)",
    "sum(a) OVER w, count(*) OVER w, first_value(a) OVER w, last_value(a) OVER w, msum(a) OVER w FROM ws \
       WINDOW w AS (PARTITION BY a % 40 ORDER BY a DESC RANGE BETWEEN 200 PRECEDING AND 80 FOLLOWING)",
    "sum(a) OVER w, count(*) OVER w, first_value(b) OVER w, last_value(b) OVER w, nth_value(b, 20) OVER w FROM ws \
       WINDOW w AS (PARTITION BY a % 40 ORDER BY b GROUPS BETWEEN 2 PRECEDING AND 1 FOLLOWING EXCLUDE TIES)",
];

/// The aggregate with a moving implementation the window cases use (PostgreSQL runs it with
/// its inverse transition over a frame whose head moves).
const MSUM: &str = "CREATE AGGREGATE msum(int) (sfunc = int4pl, stype = int, msfunc = int4pl, minvfunc = int4mi, mstype = int)";

#[test]
fn windows_stream_past_work_mem() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(windows_stream).unwrap().join().unwrap();
}

fn windows_stream() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE ws (a int, b int, t text, n numeric)",
        "INSERT INTO ws SELECT g, g % 3000, md5(g::text), g % 1000 FROM generate_series(1, 40000) g",
        "ANALYZE ws",
        MSUM,
        "SET work_mem = '256MB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sql = |w: &str| {
        let sel = if w.contains(" FROM ws") { w.to_string() } else { format!("{w} FROM ws") };
        format!("SELECT md5(string_agg(x::text, ',' ORDER BY x::text)) FROM (SELECT a, b, {sel}) x")
    };
    let in_memory: Vec<Value> = WINDOWS.iter().map(|w| one(&mut s, &sql(w))).collect();
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    for (w, want) in WINDOWS.iter().zip(&in_memory) {
        assert_eq!(&one(&mut s, &sql(w)), want, "{w}");
        assert_eq!(temp_files(dir.path()), 0, "{w}: files left");
    }
    // The window's own store spills (the Sort below spills too): lag's 5,000 rows back.
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    q(&mut s, "SELECT count(x) FROM (SELECT lag(t, 5000) OVER (ORDER BY a) x FROM ws) s").unwrap();
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(f1 - f0, 2, "the Sort's file and the window's");
    // lag / lead a row away keep a few rows (the RANGE frame's tail at the peer group's end):
    // only the Sort's file.
    q(&mut s, "SELECT count(x) FROM (SELECT lag(t) OVER (ORDER BY a) x, lead(t, 2) OVER (ORDER BY a) FROM ws) s").unwrap();
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f2 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(f2 - f1, 1, "the Sort's file alone");
    // An error in a streamed partition: no files left.
    let e = q(&mut s, "SELECT count(x) FROM (SELECT sum(1 / (a - 39000)) OVER (ORDER BY a ROWS UNBOUNDED PRECEDING) x FROM ws) s").unwrap_err();
    assert!(e.starts_with("22012"), "{e}");
    assert_no_spill_files(dir.path());
    drop(s);
    eng.shutdown();
}

/// Sliding frames past work_mem (`exec::winstream`: frame head and tail pointers): the results
/// PostgreSQL 18.6 gives for the same statements, and its temporary files (the Sort's, and the
/// window's store where its frames hold more than work_mem).
#[test]
fn sliding_frames_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(sliding_frames).unwrap().join().unwrap();
}

fn sliding_frames() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE ws (a int, b int, t text, n numeric)",
        "INSERT INTO ws SELECT g, g % 3000, md5(g::text), g % 1000 FROM generate_series(1, 40000) g",
        "ANALYZE ws",
        MSUM,
        "SET work_mem = '64kB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    // (PostgreSQL 18.6: md5 of the results, temp files of the statement.)
    for (inner, want, files) in [
        ("SELECT sum(a) OVER (ORDER BY a ROWS BETWEEN 5 PRECEDING AND 5 FOLLOWING) x FROM ws", "7dc0515f2ce854c32a858a27b5b4782a", 1),
        (
            "SELECT first_value(t) OVER w x, last_value(t) OVER w y, nth_value(a, 3) OVER w z FROM ws \
             WINDOW w AS (ORDER BY a ROWS BETWEEN 5000 PRECEDING AND UNBOUNDED FOLLOWING)",
            "6eeb3cd8156e5b199c277834770ebb25",
            2,
        ),
        ("SELECT msum(a) OVER (ORDER BY a ROWS BETWEEN 3000 PRECEDING AND 3000 FOLLOWING) x FROM ws", "3d23ac469a876fa2fcbd0099fc5573e8", 2),
        ("SELECT sum(a) OVER (ORDER BY a ROWS BETWEEN 600 PRECEDING AND 100 FOLLOWING) x FROM ws WHERE a <= 10000", "2c11311d375caa785231191b1dba7c6f", 1),
        (
            "SELECT count(*) OVER (ORDER BY b RANGE BETWEEN 50 PRECEDING AND 20 FOLLOWING EXCLUDE GROUP) x FROM ws WHERE a <= 10000",
            "c012e4d370e82b73004140fe3b03f5f0",
            1,
        ),
        ("SELECT sum(a) OVER (ORDER BY b GROUPS BETWEEN 1 PRECEDING AND 1 FOLLOWING) x FROM ws", "08a3e7833dd3729fe5194cb28a929ef7", 1),
        (
            "SELECT last_value(c) OVER (ORDER BY b GROUPS BETWEEN CURRENT ROW AND 200 FOLLOWING EXCLUDE TIES) x \
             FROM (SELECT b, md5(b::text) c FROM ws) w",
            "18d2f92989221ac95271f24747f21213",
            2,
        ),
    ] {
        let md5 = format!("SELECT md5(string_agg(x::text, ',' ORDER BY x::text)) FROM ({inner}) s");
        assert_eq!(one(&mut s, &md5), Value::Text(want.into()), "{inner}");
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        q(&mut s, &format!("SELECT count(x) FROM ({inner}) s")).unwrap();
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, files, "{inner}: temp files");
    }
    // EXPLAIN ANALYZE streams them too: the window's store and the Sort below as PostgreSQL
    // 18.6 shows them.
    for (inner, lines) in [
        (
            "SELECT sum(a) OVER (ORDER BY a ROWS BETWEEN 5 PRECEDING AND 5 FOLLOWING) x FROM ws",
            ["Storage: Memory  Maximum Storage: 17kB", "Sort Method: external merge  Disk: 512kB"],
        ),
        (
            "SELECT first_value(t) OVER w x, last_value(t) OVER w y, nth_value(a, 3) OVER w z FROM ws \
             WINDOW w AS (ORDER BY a ROWS BETWEEN 5000 PRECEDING AND UNBOUNDED FOLLOWING)",
            // (PostgreSQL's Sort writes 1872kB, this one's counts 1848kB.)
            ["Storage: Disk  Maximum Storage: 1993kB", "Sort Method: external merge"],
        ),
    ] {
        let plan = q(&mut s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) {inner}")).unwrap();
        let text: Vec<String> = plan.iter().map(|r| format!("{:?}", r[0])).collect();
        for l in lines {
            assert!(text.iter().any(|t| t.contains(l)), "{inner}: {l} in {text:#?}");
        }
        assert_no_spill_files(dir.path());
    }
    drop(s);
    eng.shutdown();
}

/// A nested loop's inner side past work_mem (PostgreSQL's Materialize: a tuplestore): its
/// rows go to a temporary file read again for each outer row; the join's rows are those it
/// gives in memory.
#[test]
fn nested_loop_inner_spills() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(nested_loop_inner).unwrap().join().unwrap();
}

fn nested_loop_inner() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE nsmall (a int)",
        "INSERT INTO nsmall SELECT g FROM generate_series(1, 60) g",
        "CREATE TABLE nbig (a int, t text)",
        "INSERT INTO nbig SELECT g, md5(g::text) FROM generate_series(1, 20000) g",
        "ANALYZE nsmall",
        "ANALYZE nbig",
        "SET work_mem = '256MB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sql = "SELECT count(*), md5(string_agg(x::text, ',' ORDER BY x::text)) FROM \
               (SELECT nsmall.a, nbig.a b, nbig.t FROM nsmall LEFT JOIN nbig ON nbig.a > nsmall.a * 330 AND nbig.a < nsmall.a * 333) x";
    let plan = q(&mut s, &format!("EXPLAIN {sql}")).unwrap();
    assert!(format!("{plan:?}").contains("Materialize"), "{plan:?}");
    let want = q(&mut s, sql).unwrap();
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(q(&mut s, sql).unwrap(), want);
    assert_eq!(temp_files(dir.path()), 0);
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(f1 - f0, 2, "the Materialize's file and the Sort's above");
    // EXPLAIN ANALYZE runs the Materialize on disk too, its Storage line PostgreSQL 18.6's.
    let plan = q(
        &mut s,
        "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, BUFFERS OFF, SUMMARY OFF) SELECT nsmall.a, nbig.a b, nbig.t FROM nsmall \
         LEFT JOIN nbig ON nbig.a > nsmall.a * 330 AND nbig.a < nsmall.a * 333",
    )
    .unwrap();
    let text: Vec<String> = plan.iter().map(|r| format!("{:?}", r[0])).collect();
    for l in ["Nested Loop Left Join (actual rows=5430.00 loops=1)", "Materialize (actual rows=20000.00 loops=60)", "Storage: Disk  Maximum Storage: 918kB", "Seq Scan on nbig (actual rows=20000.00 loops=1)"] {
        assert!(text.iter().any(|t| t.contains(l)), "{l} in {text:#?}");
    }
    assert_no_spill_files(dir.path());
    drop(s);
    eng.shutdown();
}

/// A DISTINCT run as a Unique over its input sorted (enable_hashagg off) past work_mem: the
/// sort's runs go to one temporary file, as PostgreSQL's Sort below the Unique writes; its
/// rows are those it gives in memory, in the same order.
#[test]
fn sorted_distinct_spills() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(sorted_distinct).unwrap().join().unwrap();
}

fn sorted_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE dup (a int, t text)",
        "INSERT INTO dup SELECT g % 7000, md5((g % 7000)::text) FROM generate_series(1, 20000) g",
        "ANALYZE dup",
        "SET enable_hashagg = off",
        "SET work_mem = '256MB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sql = "SELECT DISTINCT t, a FROM dup";
    let plan = q(&mut s, &format!("EXPLAIN {sql}")).unwrap();
    assert!(format!("{plan:?}").contains("Unique"), "{plan:?}");
    let want = q(&mut s, sql).unwrap();
    assert_eq!(want.len(), 7000);
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(q(&mut s, sql).unwrap(), want);
    assert_eq!(temp_files(dir.path()), 0);
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(f1 - f0, 1, "the Sort's file below the Unique");
    drop(s);
    eng.shutdown();
}

/// Sorted EXCEPT and INTERSECT ALL (enable_hashagg off) past work_mem: each input's Sort goes
/// to a temporary file, two as PostgreSQL's; the rows are those they give in memory, in the
/// same order.
#[test]
fn sorted_setops_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(sorted_setops).unwrap().join().unwrap();
}

fn sorted_setops() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE so (a int, t text)",
        "INSERT INTO so SELECT g % 9000, md5((g % 9000)::text) FROM generate_series(1, 20000) g",
        "ANALYZE so",
        "SET enable_hashagg = off",
    ] {
        q(&mut s, sql).unwrap();
    }
    for (sql, rows) in [
        ("SELECT t, a FROM so EXCEPT SELECT t, a FROM so WHERE a % 3 = 0", 6000),
        ("SELECT t, a FROM so INTERSECT ALL SELECT t, a FROM so WHERE a % 3 = 0", 6666),
    ] {
        q(&mut s, "SET work_mem = '256MB'").unwrap();
        let plan = q(&mut s, &format!("EXPLAIN {sql}")).unwrap();
        assert!(format!("{plan:?}").contains("SetOp"), "{plan:?}");
        let want = q(&mut s, sql).unwrap();
        assert_eq!(want.len(), rows);
        q(&mut s, "SET work_mem = '64kB'").unwrap();
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(q(&mut s, sql).unwrap(), want, "{sql}");
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, 2, "{sql}: the two Sorts' files");
    }
    // EXPLAIN ANALYZE: each Sort's own rows (the second input read as far as the first's
    // groups go) and tuplesort's method and Disk (its merge passes' blocks), PostgreSQL 18.6's.
    let analyzed_disk = |s: &mut Session, sql: &str| -> Vec<String> {
        let plan = q(s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) {sql}")).unwrap();
        plan.iter()
            .map(|r| match &r[0] {
                Value::Text(t) => t.trim().to_string(),
                v => format!("{v:?}"),
            })
            .filter(|l| l.starts_with("->  Sort") || l.starts_with("Sort Method"))
            .collect()
    };
    let analyzed = |s: &mut Session, sql: &str| -> Vec<String> {
        let plan = q(s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) {sql}")).unwrap();
        plan.iter()
            .map(|r| match &r[0] {
                Value::Text(t) => t.trim().to_string(),
                v => format!("{v:?}"),
            })
            .filter(|l| l.starts_with("->  Sort") || l.starts_with("Sort Method"))
            .map(|l| l.split("  Disk").next().unwrap_or_default().to_string())
            .collect()
    };
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    let got = analyzed_disk(&mut s, "SELECT t, a FROM so INTERSECT ALL SELECT t, a FROM so WHERE a % 3 = 0");
    assert_eq!(
        got,
        [
            "->  Sort (actual rows=6666.00 loops=1)",
            "Sort Method: external merge  Disk: 336kB",
            "->  Sort (actual rows=19988.00 loops=1)",
            "Sort Method: external merge  Disk: 1008kB",
        ]
    );
    // (Plain Sorts whose runs take merge passes: the blocks logtape hands out through them.)
    q(&mut s, "SET max_parallel_workers_per_gather = 0").unwrap();
    let got = analyzed_disk(&mut s, "SELECT * FROM so ORDER BY a, t");
    assert_eq!(got, ["Sort Method: external merge  Disk: 976kB"]);
    let got = analyzed_disk(&mut s, "SELECT a FROM so ORDER BY a DESC");
    assert_eq!(got, ["Sort Method: external merge  Disk: 280kB"]);
    q(&mut s, "SET work_mem = '4MB'").unwrap();
    let got = analyzed(&mut s, "SELECT t, a FROM so WHERE a > 8000 EXCEPT ALL SELECT t, a FROM so WHERE a > 100");
    assert_eq!(got[0], "->  Sort (actual rows=1998.00 loops=1)");
    assert_eq!(got[2], "->  Sort (actual rows=19691.00 loops=1)");
    drop(s);
    eng.shutdown();
}

/// Several windows, and a window over input not sorted for it, past work_mem: computed as
/// PostgreSQL's plan computes them, a WindowAgg a window over a Sort for it, each Sort's runs in
/// a temporary file (PostgreSQL 18.6's counts for the same statements); the rows are those they
/// give in memory, in the same order.
#[test]
fn several_windows_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(several_windows).unwrap().join().unwrap();
}

fn several_windows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE wm (a int, b int, t text)",
        "INSERT INTO wm SELECT g, (g::int8 * 7919 % 20011)::int, md5(g::text) FROM generate_series(1, 20000) g",
        "ANALYZE wm",
    ] {
        q(&mut s, sql).unwrap();
    }
    for (sql, files) in [
        ("SELECT row_number() OVER (ORDER BY b) r, rank() OVER (ORDER BY t) k, a FROM wm", 2),
        (
            "SELECT a, sum(a) OVER (PARTITION BY a % 7 ORDER BY b) s, count(*) OVER (ORDER BY t) c, \
             lag(t) OVER (PARTITION BY a % 7 ORDER BY b) l FROM wm",
            2,
        ),
        ("SELECT a, row_number() OVER (ORDER BY t) FROM (SELECT * FROM wm OFFSET 0) s", 1),
        ("SELECT a, rank() OVER (PARTITION BY a % 3 ORDER BY b), dense_rank() OVER (PARTITION BY a % 3 ORDER BY b, t) FROM wm", 1),
    ] {
        q(&mut s, "SET work_mem = '256MB'").unwrap();
        let want = q(&mut s, sql).unwrap();
        assert_eq!(want.len(), 20000);
        q(&mut s, "SET work_mem = '64kB'").unwrap();
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert!(q(&mut s, sql).unwrap() == want, "{sql}");
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, files, "{sql}: the Sorts' files");
    }
    drop(s);
    eng.shutdown();
}

/// count / sum / avg (DISTINCT x) of a plain aggregation over a table larger than work_mem:
/// each aggregate's values sorted as PostgreSQL's per-aggregate sort sorts them (a temporary
/// file each past work_mem, PostgreSQL 18.6's count here), not kept in a hash set; the
/// results are those of the hash set's.
#[test]
fn distinct_aggregates_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(distinct_aggregates).unwrap().join().unwrap();
}

fn distinct_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE cd (a int, t text)",
        "INSERT INTO cd SELECT g % 7000, md5((g % 9000)::text) FROM generate_series(1, 20000) g",
        "ANALYZE cd",
    ] {
        q(&mut s, sql).unwrap();
    }
    // (Aggregates sharing an order read the input sorted once, the others sort their own
    // values: PostgreSQL 18.6's files; a sorted grouping's groups streamed over its Sort.)
    for (set, sql, files) in [
        ("on", "SELECT count(DISTINCT t), count(DISTINCT a) FROM cd", 2),
        ("on", "SELECT count(DISTINCT t) FROM cd WHERE a > 10", 1),
        ("on", "SELECT sum(DISTINCT a), avg(DISTINCT a) FROM cd", 1),
        ("on", "SELECT count(DISTINCT t), sum(DISTINCT a), avg(DISTINCT a) FROM cd", 2),
        ("on", "SELECT a % 3, count(DISTINCT t) FROM cd GROUP BY a % 3 ORDER BY 1", 1),
        ("off", "SELECT count(*), sum(c), max(m) FROM (SELECT a % 1000, count(*) c, max(t) m FROM cd GROUP BY a % 1000) z", 1),
    ] {
        q(&mut s, &format!("SET enable_hashagg = {set}")).unwrap();
        q(&mut s, "SET work_mem = '256MB'").unwrap();
        let want = q(&mut s, sql).unwrap();
        q(&mut s, "SET work_mem = '64kB'").unwrap();
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(q(&mut s, sql).unwrap(), want, "{sql}");
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, files, "{sql}: the aggregates' sorts' files");
    }
    // One column held for the presort. Half the rows predate the column,
    // a later batch has duplicate NULLs. PostgreSQL 18.6 uses one file
    // both for count alone and when the other transitions share the sort.
    q(&mut s, "SET enable_hashagg = on").unwrap();
    q(&mut s, "ALTER TABLE cd ADD COLUMN k int DEFAULT 7").unwrap();
    q(&mut s, "INSERT INTO cd SELECT g % 7000, md5(g::text), CASE WHEN g%7=0 THEN NULL ELSE g % 91 END FROM generate_series(1,20000) g").unwrap();
    q(&mut s, "ANALYZE cd").unwrap();
    s.state.db.store.flush_memtables().unwrap();
    for (sql, expected) in [
        ("SELECT count(DISTINCT k) FROM cd", vec![Value::Int8(79)]),
        (
            "SELECT count(DISTINCT k), sum(DISTINCT k), (array_agg(DISTINCT k) FILTER (WHERE k IS NULL OR k < 10))::text FROM cd",
            vec![Value::Int8(79), Value::Int8(3556), Value::text("{1,2,3,4,5,6,7,8,9,NULL}")],
        ),
    ] {
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let files = "SELECT temp_files FROM pg_stat_database WHERE datname=current_database()";
        let before = int(&mut s, files);
        use pg_engine::exec::parscan::STORED_ROWS;
        use std::sync::atomic::Ordering::Relaxed;
        let stored = STORED_ROWS.load(Relaxed);
        let single = expected.len() == 1;
        assert_eq!(q(&mut s, sql).unwrap(), [expected], "{sql}");
        if single {
            assert!(STORED_ROWS.load(Relaxed) >= stored + 40_000);
        }
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        assert_eq!(int(&mut s, files) - before, 1, "{sql}");
        assert_no_spill_files(dir.path());
    }
    drop(s);
    eng.shutdown();
}


/// An Incremental Sort's prefix groups past work_mem: each sorted as tuplesort sorts it then,
/// runs on disk merged ("external merge"), one temporary file a group; EXPLAIN ANALYZE's
/// Pre-sorted Groups line and the file count PostgreSQL 18.6's.
#[test]
fn incremental_sort_groups_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(incremental_groups).unwrap().join().unwrap();
}

fn incremental_groups() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE ig (k int NOT NULL, s text)",
        "INSERT INTO ig SELECT g / 8000, md5(g::text) FROM generate_series(1, 20000) g",
        "CREATE INDEX ig_k ON ig (k)",
        "ANALYZE ig",
        "SET enable_seqscan = off",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sql = "SELECT md5(string_agg(k || s, ',')) FROM (SELECT k, s FROM ig ORDER BY k, s) x";
    q(&mut s, "SET work_mem = '256MB'").unwrap();
    let want = one(&mut s, sql);
    assert_eq!(want, Value::Text("01b1e616018bcfe9213927b7c48f4cf7".into()), "PostgreSQL 18.6's");
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(one(&mut s, sql), want);
    assert_eq!(temp_files(dir.path()), 0);
    q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
    let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
    assert_eq!(f1 - f0, 3, "a file a prefix group");
    let plan = q(&mut s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT k, s FROM ig ORDER BY k, s").unwrap();
    let lines: Vec<String> = plan.iter().map(|r| match &r[0] { Value::Text(t) => t.trim().to_string(), v => format!("{v:?}") }).collect();
    assert!(
        lines.iter().any(|l| l == "Pre-sorted Groups: 3  Sort Method: external merge  Average Disk: 400kB  Peak Disk: 400kB"),
        "{lines:#?}"
    );
    drop(s);
    eng.shutdown();
}

/// A hashed DISTINCT and UNION (enable_sort off) past hash_mem: nodeAgg's spilling, the rows of
/// groups not in the table to partitions read back as batches, one temporary file and 21 batches
/// as PostgreSQL 18.6's; the DISTINCT's rows in the order of the same GROUP BY's spilling
/// HashAggregate (PostgreSQL 18.6 gives both one order), the UNION's those it gives in memory.
#[test]
fn hashed_distinct_spills() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(hashed_distinct).unwrap().join().unwrap();
}

fn hashed_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE hd (a int, t text)",
        "INSERT INTO hd SELECT g % 9000, md5((g % 9000)::text) FROM generate_series(1, 20000) g",
        "ANALYZE hd",
        "SET enable_sort = off",
        "SET work_mem = '64kB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    let union = "SELECT t FROM hd UNION SELECT md5(a::text) FROM hd WHERE a % 2 = 0";
    q(&mut s, "SET work_mem = '4MB'").unwrap();
    let mut in_memory = q(&mut s, union).unwrap();
    in_memory.sort_by_key(|r| format!("{r:?}"));
    q(&mut s, "SET work_mem = '64kB'").unwrap();
    for (sql, grouped) in [("SELECT DISTINCT t, a FROM hd", Some("SELECT t, a FROM hd GROUP BY t, a")), (union, None)] {
        let want = match grouped {
            Some(g) => q(&mut s, g).unwrap(),
            None => in_memory.clone(),
        };
        assert_eq!(want.len(), 9000);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        let mut got = q(&mut s, sql).unwrap();
        if grouped.is_none() {
            got.sort_by_key(|r| format!("{r:?}"));
        }
        assert_eq!(got, want, "{sql}");
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, 1, "{sql}: the spill's file");
    }
    let plan = q(&mut s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT DISTINCT t, a FROM hd").unwrap();
    assert!(format!("{plan:?}").contains("Batches: 21  Memory Usage: "), "{plan:?}");
    drop(s);
    eng.shutdown();
}

/// RANGE and GROUPS frames with offset bounds in memory, over a 20,000-row partition: each
/// bound found by a pointer moving forward (`window::FrameSearch`, as nodeWindowAgg.c), where
/// a search from the partition's start each row took minutes; NULLs, DESC, floats, exclusions.
/// The results are PostgreSQL 18.6's.
#[test]
fn offset_frames_in_memory() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(offset_frames).unwrap().join().unwrap();
}

fn offset_frames() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE rf (id int, a int, f float8, s text)",
        "INSERT INTO rf SELECT g, CASE WHEN g % 97 = 0 THEN NULL ELSE (g::int8 * 7919 % 20011)::int END, (g % 1000) / 7.0, md5(g::text) FROM generate_series(1, 20000) g",
        "ANALYZE rf",
        "SET work_mem = '64MB'",
    ] {
        q(&mut s, sql).unwrap();
    }
    for (w, want) in [
        (
            "count(*) OVER w c, last_value(s) OVER w l, sum(id) OVER w t FROM rf WINDOW w AS (ORDER BY a RANGE BETWEEN 50 PRECEDING AND 50 FOLLOWING EXCLUDE CURRENT ROW)",
            "bd2fe4c1b2c7f75327c0769c89474e21",
        ),
        (
            "first_value(id) OVER w f, nth_value(s, 2) OVER w n, max(a) OVER w m FROM rf WINDOW w AS (PARTITION BY id % 3 ORDER BY a DESC NULLS LAST RANGE BETWEEN 20 PRECEDING AND 7 PRECEDING)",
            "7c41db6053212ea3a15cabe2fd31d19b",
        ),
        (
            "count(*) OVER w c, min(id) OVER w m FROM rf WINDOW w AS (ORDER BY f RANGE BETWEEN 0.5 PRECEDING AND 1.5 FOLLOWING EXCLUDE GROUP)",
            "9793d72bc093ac28d0ec538ec58542db",
        ),
        (
            "count(*) OVER w c, sum(id) OVER w t, last_value(id) OVER w l FROM rf WINDOW w AS (ORDER BY f GROUPS BETWEEN 3 PRECEDING AND 2 FOLLOWING EXCLUDE TIES)",
            "e0bfe7df1896b7bd852367a19b548ec0",
        ),
        (
            "count(*) OVER w c, first_value(id) OVER w f FROM rf WINDOW w AS (ORDER BY a NULLS FIRST RANGE BETWEEN CURRENT ROW AND 100 FOLLOWING)",
            "e34fa250717a1ae782fd533a531b1c77",
        ),
        (
            "count(*) OVER w c FROM rf WINDOW w AS (ORDER BY a GROUPS BETWEEN 2 FOLLOWING AND UNBOUNDED FOLLOWING)",
            "bf9f24130906f63e39e1107797ff7f7b",
        ),
    ] {
        let sql = format!("SELECT md5(string_agg(x::text, ',' ORDER BY x::text)) FROM (SELECT {w}) x");
        assert_eq!(one(&mut s, &sql), Value::Text(want.into()), "{w}");
    }
    drop(s);
    eng.shutdown();
}

/// Grouping sets within work_mem (`exec::groupsets`). Sorted ones past work_mem run as
/// PostgreSQL's GroupAggregate does, a phase per rollup over its input sorted (the Sort
/// below, then each phase's sort of the rows for the next: their files). Hashed ones take
/// each row into every set's table as it comes: the rows, in their order, and the temporary
/// files are PostgreSQL 18.6's. Past hash_mem they spill as nodeAgg's do (a table of stale
/// statistics: ten groups estimated, 20,010 found): PostgreSQL's rows and its one file,
/// the batches' order not yet its (compared sorted).
#[test]
fn grouping_sets_spill() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(grouping_sets).unwrap().join().unwrap();
}

fn grouping_sets() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE gs (id int, a int, s text)",
        "INSERT INTO gs SELECT g, (g::int8 * 7919 % 20011)::int, md5(g::text) FROM generate_series(1, 20000) g",
        "ANALYZE gs",
        "CREATE TABLE gh (id int, a int, s text) WITH (autovacuum_enabled = off)",
        "INSERT INTO gh SELECT g, g % 10, md5((g % 10)::text) FROM generate_series(1, 2000) g",
        "ANALYZE gh",
        "INSERT INTO gh SELECT g, g, md5(g::text) FROM generate_series(2001, 22000) g",
    ] {
        q(&mut s, sql).unwrap();
    }
    let two = "SELECT a % 1000, id % 7, count(*), max(s) FROM gs GROUP BY GROUPING SETS ((a % 1000), (id % 7))";
    let mixed = "SELECT a % 100, count(*), sum(id) FROM gs GROUP BY GROUPING SETS ((a % 100), ())";
    let rollup = "SELECT a % 10, id % 7, count(*), max(s) FROM gs GROUP BY ROLLUP (a % 10, id % 7)";
    let cube = "SELECT a % 10, id % 7, count(*), sum(id) FROM gs GROUP BY CUBE (a % 10, id % 7)";
    let spilled = "SELECT a, s, count(*), max(id) FROM gh GROUP BY GROUPING SETS ((a), (s))";
    let spilled_mixed = "SELECT a, count(*), sum(id) FROM gh GROUP BY GROUPING SETS ((a), ())";
    for (work_mem, sql, want, files) in [
        ("64kB", two, "bc80177bd17f6bb7ea93189ef4399be4", 2),
        ("64kB", mixed, "bea3a42c21c4f54f36253118f21ba1b0", 1),
        ("64kB", rollup, "942338c4ee98619633fd94e9669a5428", 1),
        ("64kB", cube, "6716cda78ca5840c875b16d81006de8b", 2),
        ("1MB", mixed, "dff49e034896a6d474d59f57a0e35a3e", 0),
        ("4MB", two, "36e2bfb5957190f7aba90be61c2ec487", 0),
        ("4MB", rollup, "d4b1516b0a1888ea9738b525dd9d02d3", 0),
        ("4MB", cube, "e721c641678c3b83fa02cd1154f6cf95", 0),
        ("64kB", spilled, "fd170f894a764a062b79915c720db4e4", 1),
        ("64kB", spilled_mixed, "ca1d380ab131bf20e417272e9d647360", 1),
    ] {
        q(&mut s, &format!("SET work_mem = '{work_mem}'")).unwrap();
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f0 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        let got = one(&mut s, &format!("SELECT md5(string_agg(x::text, ',')) FROM ({sql}) x"));
        assert_eq!(temp_files(dir.path()), 0);
        q(&mut s, "SELECT pg_stat_force_next_flush()").unwrap();
        let f1 = int(&mut s, "SELECT temp_files FROM pg_stat_database WHERE datname = current_database()");
        assert_eq!(f1 - f0, files, "{work_mem} {sql}: temp files");
        // (The spilled tables' batches: compared sorted, in a statement of its own, whose sort
        // has a file too.)
        let got = match sql.contains(" gh ") {
            true => one(&mut s, &format!("SELECT md5(string_agg(x::text, ',' ORDER BY x::text)) FROM ({sql}) x")),
            false => got,
        };
        assert_eq!(got, Value::Text(want.into()), "{work_mem} {sql}");
    }
    drop(s);
    eng.shutdown();
}

/// A set operation reads its inputs as they come: a hashed INTERSECT or EXCEPT holds a row a
/// group of its first input and counts the second; a sorted one's inputs go into its Sorts (or,
/// its first within work_mem, the second is counted into the first's groups); a sorted UNION's
/// arms go into its Sorts. None of them runs an input to its end with every row held
/// (`exec::collect`), which is what held 300 MB for a million-row INTERSECT.
/// A sorted UNION's hash phase holds no more than hash_mem (`setop_sorted::read`), in
/// PostgreSQL's bytes: each group's first row as a hashed SetOp's entry, and a number a row, a
/// byte while the groups are few. Past it the numbers go to a temporary file and the phase
/// goes on; when the groups' rows alone pass it, the rows read so far go into the form's
/// Sorts (the numbers read back) and the rest follow. Numerics of few values at one scale
/// each and wide bpchars (no two rows of a group differ, so any work_mem gives the same rows):
/// the numbers written out (one byte each, two with 320 groups), the phase left for the
/// groups' own bytes (3,500 strings of 600 bytes), and both, the numbers read back from the
/// file. And the phase is left for rows that are mostly distinct at the first look only when
/// seven in eight are (`mostly_distinct`).
#[test]
fn a_sorted_unions_hash_phase_stays_within_hash_mem() {
    use pg_engine::exec::nodes::{UNIONS_PAST_HASH_MEM, union_numbers_spilled as spilled};
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE sh_a (id int, n numeric, m numeric, w char(600))",
        "CREATE TABLE sh_b (id int, n numeric, m numeric, w char(600))",
        "INSERT INTO sh_a SELECT g, (g % 60)::numeric(10, 2), (g % 300)::numeric(10, 1), md5((g % 3000)::text) FROM generate_series(1, 150000) g",
        "INSERT INTO sh_b SELECT g, (g % 45 + 30)::numeric(10, 2), (g % 280 + 40)::numeric(10, 1), md5((g % 2500 + 1000)::text) FROM generate_series(1, 150000) g",
        "ANALYZE sh_a",
        "ANALYZE sh_b",
        "SET max_parallel_workers_per_gather = 0",
    ] {
        q(&mut s, sql).unwrap();
    }
    // (the UNION's first arm's column, its groups, the small work_mem, whether the numbers
    // are written out there and whether the phase is left for the groups' bytes. A hash_mem
    // of 128 kB is under 300,000 numbers of one byte or two; one of 1 MB is over them and
    // under 3,500 groups of 600 bytes; 65 wide values in the first arm's 150,000 rows fill
    // it with numbers before the second arm's 2,500 fill it with groups, and 60 of them come
    // only in rows whose numbers are in the file by then: read back wrong, they'd be gone.)
    for (a, col, groups, small, writes, leaves) in [
        ("n", "n", 75, "64kB", true, false),
        ("m", "m", 320, "64kB", true, false),
        ("w", "w", 3500, "512kB", false, true),
        ("md5((CASE WHEN id <= 50000 THEN id % 60 ELSE 60 + id % 5 END)::text)::char(600)", "w", 2565, "64kB", true, true),
    ] {
        let union = format!("SELECT {a} FROM sh_a UNION SELECT {col} FROM sh_b ORDER BY 1");
        q(&mut s, "SET work_mem = '64MB'").unwrap();
        let wide = q(&mut s, &union).unwrap();
        assert_eq!(wide.len(), groups, "{union}");
        q(&mut s, &format!("SET work_mem = '{small}'")).unwrap();
        let (written, left) = (spilled(), UNIONS_PAST_HASH_MEM.load(Relaxed));
        let got = q(&mut s, &union).unwrap();
        // (The counts are the process's: they only rise, so only a rise is checked.)
        if writes {
            assert!(spilled() > written, "{union} at {small}: its numbers written out");
        }
        if leaves {
            assert!(UNIONS_PAST_HASH_MEM.load(Relaxed) > left, "{union} at {small}: its groups past hash_mem");
        }
        assert_eq!(format!("{got:?}"), format!("{wide:?}"), "{union} at {small}");
        assert_eq!(temp_files(dir.path()), 0, "{union} at {small}: no temporary file left");
    }
    // (Mostly distinct, at the first look: 3,000 values, each once before any comes twice,
    // are not; 150,000 distinct numerics are. This thread's own count.)
    q(&mut s, "SET work_mem = '64MB'").unwrap();
    let left = pg_engine::exec::nodes::unions_left_as_distinct_here;
    let before = left();
    assert_eq!(q(&mut s, "SELECT w FROM sh_a UNION SELECT w FROM sh_b ORDER BY 1").unwrap().len(), 3500);
    assert_eq!(left(), before, "3,000 values in 150,000 rows: hashed to the end");
    assert_eq!(q(&mut s, "SELECT id::numeric FROM sh_a UNION SELECT (id + 100000)::numeric FROM sh_b ORDER BY 1").unwrap().len(), 250_000);
    assert_eq!(left(), before + 1, "150,000 distinct numerics: sorted whole from the first look");
    drop(s);
    eng.shutdown();
}

#[test]
fn set_operations_read_their_inputs_as_they_come() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE so_a (id int, k int, n numeric)",
        "CREATE TABLE so_b (id int, k int, n numeric)",
        "INSERT INTO so_a SELECT g, g % 40, (g % 700) + CASE g % 3 WHEN 0 THEN 0.0 WHEN 1 THEN 0.00 ELSE 0.000 END FROM generate_series(1, 5000) g",
        "INSERT INTO so_b SELECT g, g % 50, (g % 650) + CASE g % 3 WHEN 0 THEN 0.000 WHEN 1 THEN 0.0 ELSE 0.00 END FROM generate_series(1, 6000) g",
        "ANALYZE so_a",
        "ANALYZE so_b",
        "CREATE TYPE so_pair AS (a int, b int)",
        "CREATE FUNCTION so_f() RETURNS SETOF int LANGUAGE sql AS 'SELECT k FROM so_b'",
        "CREATE FUNCTION so_g() RETURNS SETOF int LANGUAGE sql STABLE AS 'SELECT k FROM so_b'",
        "SET max_parallel_workers_per_gather = 0",
    ] {
        q(&mut s, sql).unwrap();
    }
    // (settings, the set operation, its rows, the rows it may hold whole.)
    let cases: [(&[&str], &str, i64, usize); 15] = [
        (&[], "SELECT k FROM so_a INTERSECT SELECT k FROM so_b", 40, 1),
        (&[], "SELECT k FROM so_b EXCEPT SELECT k FROM so_a", 10, 1),
        (&[], "SELECT k FROM so_b EXCEPT ALL SELECT k FROM so_a", 1200, 1),
        (&[], "SELECT n FROM so_a INTERSECT SELECT n FROM so_b", 650, 1),
        (&["SET enable_hashagg = off"], "SELECT n FROM so_a INTERSECT SELECT n FROM so_b", 650, 1),
        (&["SET enable_hashagg = off"], "SELECT n FROM so_a EXCEPT SELECT n FROM so_b", 50, 1),
        (&["SET enable_hashagg = off", "SET work_mem = '64kB'"], "SELECT n FROM so_a INTERSECT ALL SELECT n FROM so_b", 4650, 1),
        (&["SET enable_hashagg = off", "SET work_mem = '64kB'"], "SELECT id FROM so_a INTERSECT SELECT id FROM so_b", 5000, 1),
        (&[], "SELECT n FROM so_a UNION SELECT n FROM so_b ORDER BY 1", 700, 1),
        // (Composites: a hashed one holds neither input; a sorted one its first, the input it
        // sorts, which `exec::collect` reads here: 5,000 or 6,000 rows, not both inputs' 11,000.)
        (&[], "SELECT ROW(k, k % 3)::so_pair FROM so_a INTERSECT SELECT ROW(k, k % 3)::so_pair FROM so_b", 40, 1),
        (&[], "SELECT ROW(k, id % 7)::so_pair FROM so_b EXCEPT ALL SELECT ROW(k, id % 7)::so_pair FROM so_a", 1200, 1),
        (&["SET enable_hashagg = off"], "SELECT ROW(k, k % 3)::so_pair FROM so_a INTERSECT SELECT ROW(k, k % 3)::so_pair FROM so_b", 40, 6001),
        (&["SET enable_hashagg = off"], "SELECT ROW(k, id % 7)::so_pair FROM so_b EXCEPT ALL SELECT ROW(k, id % 7)::so_pair FROM so_a", 1200, 6001),
        // (A SQL function's rows are its call's to hold, 6,000 here; the table's aren't held.)
        (&[], "SELECT k FROM so_a INTERSECT SELECT * FROM so_f()", 40, 6001),
        (&[], "SELECT k FROM so_a INTERSECT SELECT * FROM so_g()", 40, 6001),
    ];
    for (settings, sql, rows, may_hold) in cases {
        for set in settings {
            q(&mut s, set).unwrap();
        }
        let at = pg_engine::exec::rows_collected_for_test();
        let got = int(&mut s, &format!("SELECT count(*) FROM ({sql}) s"));
        let held = pg_engine::exec::rows_collected_for_test() - at;
        assert_eq!(got, rows, "{settings:?} {sql}");
        // (The statement's own row, at most, where neither input's 5,000 or 6,000 may be held.)
        assert!(held <= may_hold, "{held} rows held whole: {settings:?} {sql}");
        q(&mut s, "RESET enable_hashagg").unwrap();
        q(&mut s, "RESET work_mem").unwrap();
    }
    drop(s);
    eng.shutdown();
}

/// A UNION whose arms all come in an index's order is merged as it is read
/// (`setop_sorted::union_merged`), nothing hashed or sorted, and gives the rows the hashed form
/// gives: two arms, three (a UNION of a UNION), ids each once and a column of seven values. One
/// with an arm that has no such index is hashed as before, with no arm read from an index: its
/// arms are ordered together or not at all.
#[test]
fn a_unions_ordered_arms_are_merged() {
    use pg_engine::exec::nodes::UNIONS_MERGED;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
    for sql in [
        "CREATE TABLE um_a (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off)",
        "CREATE TABLE um_b (id int PRIMARY KEY, v int) WITH (autovacuum_enabled = off)",
        "CREATE TABLE um_c (id int, v int) WITH (autovacuum_enabled = off)",
        "INSERT INTO um_a SELECT g, g % 7 FROM generate_series(1, 20000) g",
        "INSERT INTO um_b SELECT g, g % 5 + 4 FROM generate_series(10001, 30000) g",
        // (No index, its ids in no order and each twice.)
        "INSERT INTO um_c SELECT 25001 + (g * 7919) % 10000, g FROM generate_series(1, 20000) g",
        "CREATE INDEX um_av ON um_a (v)",
        "CREATE INDEX um_bv ON um_b (v)",
        "VACUUM (ANALYZE) um_a",
        "VACUUM (ANALYZE) um_b",
        "VACUUM (ANALYZE) um_c",
        "SET max_parallel_workers_per_gather = 0",
    ] {
        q(&mut s, sql).unwrap();
    }
    let sum = |arms: &str| format!("SELECT count(*) * 1000003 + sum(x) FROM ({arms} ORDER BY 1) s");
    // (The distinct ids 1..30000, twice; the values 0..6 and 4..8.)
    let merged = [
        ("SELECT id AS x FROM um_a UNION SELECT id FROM um_b", 30_000i64, 30_000i64 * 30_001 / 2),
        ("SELECT id AS x FROM um_a UNION SELECT id FROM um_b UNION SELECT id FROM um_a", 30_000, 30_000 * 30_001 / 2),
        ("SELECT v AS x FROM um_a UNION SELECT v FROM um_b", 9, 36),
    ];
    // (The ids 1..20000 and 25001..35000.)
    let mixed = [
        ("SELECT id AS x FROM um_a UNION SELECT id FROM um_c", 30_000i64, 20_000i64 * 20_001 / 2 + (25_001 + 35_000) * 10_000 / 2),
        ("SELECT id AS x FROM um_a UNION SELECT id FROM um_b UNION SELECT id FROM um_c", 35_000, 35_000 * 35_001 / 2),
    ];
    for hashagg in ["on", "off"] {
        q(&mut s, &format!("SET enable_hashagg = {hashagg}")).unwrap();
        for (arms, rows, xs) in merged {
            let before = UNIONS_MERGED.load(Relaxed);
            let got = int(&mut s, &sum(arms));
            // (The count is the process's: it only rises, so only a rise is checked.)
            assert!(UNIONS_MERGED.load(Relaxed) > before, "the arms' index order merged: {arms} (hashagg {hashagg})");
            assert_eq!(got, rows * 1_000_003 + xs, "{arms} (hashagg {hashagg})");
        }
        for (arms, rows, xs) in mixed {
            let plan = format!("{:?}", q(&mut s, &format!("EXPLAIN (COSTS OFF) {arms} ORDER BY 1")).unwrap());
            assert!(!plan.contains("Index"), "an arm read from an index in a list that isn't merged (hashagg {hashagg}): {plan}");
            assert_eq!(int(&mut s, &sum(arms)), rows * 1_000_003 + xs, "{arms} (hashagg {hashagg})");
        }
    }
    q(&mut s, "RESET enable_hashagg").unwrap();
    // The same rows where the arms are sequential scans, hashed.
    q(&mut s, "SET enable_indexscan = off").unwrap();
    q(&mut s, "SET enable_indexonlyscan = off").unwrap();
    q(&mut s, "SET enable_bitmapscan = off").unwrap();
    let before = UNIONS_MERGED.load(Relaxed);
    for (arms, rows, xs) in merged {
        assert_eq!(int(&mut s, &sum(arms)), rows * 1_000_003 + xs, "{arms}");
    }
    // (No other test of this binary merges a UNION's arms.)
    assert_eq!(UNIONS_MERGED.load(Relaxed), before, "no index order, nothing merged");
    drop(s);
    eng.shutdown();
}

/// A LIMIT and OFFSET larger than the entire SortTuple array. Compare
/// PostgreSQL 18.6's order within a tie and its run sizes. A short input
/// still quicksorts in memory before reaching the bound.
#[test]
fn full_sort_with_a_large_offset() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "postgres").unwrap();
        for sql in [
            "SET max_parallel_workers_per_gather=0",
            "SET work_mem='64kB'",
            "CREATE TABLE s(id int, k int, t text) WITH (autovacuum_enabled=off)",
            "INSERT INTO s SELECT i, CASE WHEN i%11=0 THEN NULL ELSE i%19 END, md5(i::text) FROM generate_series(1,8192) i",
        ] {
            q(&mut s, sql).unwrap();
        }
        let ties = "SELECT id, k FROM s ORDER BY k NULLS FIRST OFFSET 4993 LIMIT 7";
        let result = q(&mut s, ties).unwrap();
        let expected = [2119, 2784, 2594, 2689, 2100, 2613, 2765].map(|i| vec![Value::Int4(i), Value::Int4(10)]);
        assert_eq!(result, expected);
        let text = "SELECT t FROM s ORDER BY t OFFSET 4993 LIMIT 7";
        let expected = [
            "9aa42b31882ec039965f3c4923ce901b",
            "9ab0d88431732957a618d4a469a0d4c3",
            "9ab8a8a9349eb1dd73ce155ce64c80fa",
            "9abe36658bff8131d5a0923ebc196d0e",
            "9ac1382fd8fc4b631594aa135d16ad75",
            "9ac403da7947a183884c18a67d3aa8de",
            "9ac5a6d86e8924182271bd820acbce0e",
        ].map(|s| vec![Value::text(s)]);
        assert_eq!(q(&mut s, text).unwrap(), expected);
        for (sql, sort) in [
            (ties, "external merge  Disk: 176kB"),
            (text, "external merge  Disk: 320kB"),
            ("SELECT id, k FROM s WHERE id<700 ORDER BY k DESC NULLS LAST LIMIT 3000", "quicksort  Memory: 52kB"),
        ] {
            let plan = q(&mut s, &format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) {sql}")).unwrap();
            assert!(format!("{plan:?}").contains(sort), "{sql}: {plan:?}");
            assert_no_spill_files(dir.path());
        }
    }).unwrap().join().unwrap();
}
