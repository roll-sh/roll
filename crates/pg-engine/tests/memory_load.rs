//! Memory under concurrent load (BENCH.md "Memory under load"), with a counting allocator:
//!
//! - the parse tree cache holds about the bytes it counts against its bound (it once counted
//!   a tenth of them: "32 MB" held 300 MB);
//! - so do the statement templates (`sql::literals`), within their share of the plan caches;
//! - many sessions starting a mixed workload at once on a database just opened (the
//!   tables' size models not yet built) stay within a bound of heap over what they held
//!   connected: each session used to build its own copy of a table's model, 100-400 MB
//!   per session at once.
//!
//! `cargo test -p pg-engine --test memory_load -- --nocapture` prints the numbers;
//! `MEMLOAD_SESSIONS=200 MEMLOAD_SECS=10` makes a bigger burst.

mod common;

use common::pgclient::PgClient;
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::server::{AuthMethod, ServerOptions};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Barrier, Mutex};
use std::time::Duration;

struct Counting;

static CUR: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// What this thread allocated less what it freed (the engine's other threads don't
    /// count).
    static MINE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

fn mine(d: isize) {
    let _ = MINE.try_with(|m| m.set(m.get() + d));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            let n = CUR.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(n, Relaxed);
            mine(l.size() as isize);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CUR.fetch_sub(l.size(), Relaxed);
        mine(-(l.size() as isize));
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            mine(new as isize - l.size() as isize);
            if new > l.size() {
                let n = CUR.fetch_add(new - l.size(), Relaxed) + new - l.size();
                PEAK.fetch_max(n, Relaxed);
            } else {
                CUR.fetch_sub(l.size() - new, Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static A: Counting = Counting;

const MB: f64 = 1048576.0;

/// One test at a time: both read the process's allocations.
static SERIAL: Mutex<()> = Mutex::new(());

fn parse_cache_bytes() -> usize {
    pg_engine::lru::footprints().iter().find(|(n, _)| *n == "parse trees").map_or(0, |(_, f)| f.bytes)
}

#[test]
fn parse_cache_holds_what_it_counts() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Emptied, filled below its bound, then emptied again: what that frees on this thread
    // is what the cache held.
    pg_engine::lru::set_plan_cache_bytes(0);
    pg_engine::lru::set_plan_cache_bytes(pg_engine::lru::PLAN_CACHE_BYTES);
    for i in 0..600 {
        let texts = [
            format!("{ORM}{i}"),
            format!("SELECT sum(burst_fa(g)) FROM generate_series({i}, {}) g", i + 99),
            CAT_D.replace("'b_orders'", &format!("'t{i}'")),
        ];
        for t in &texts {
            pg_engine::sql::parse::parse(t).unwrap();
        }
    }
    let counted = parse_cache_bytes() as f64;
    let before = MINE.with(|m| m.get());
    pg_engine::lru::set_plan_cache_bytes(0);
    let held = (before - MINE.with(|m| m.get())) as f64;
    pg_engine::lru::set_plan_cache_bytes(pg_engine::lru::PLAN_CACHE_BYTES);
    eprintln!("parse cache: {:.1} MB held, {:.1} MB counted", held / MB, counted / MB);
    assert!(counted > (1 << 20) as f64, "nothing cached");
    let r = held / counted;
    assert!((0.7..=1.3).contains(&r), "the parse cache holds {r:.2}x the bytes it counts");
}

fn cache_bytes(name: &str) -> usize {
    pg_engine::lru::footprints().iter().find(|(n, _)| *n == name).map_or(0, |(_, f)| f.bytes)
}

#[test]
fn one_off_schema_changes_do_not_fill_the_plan_caches() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    pg_engine::lru::set_plan_cache_bytes(0);
    pg_engine::lru::set_plan_cache_bytes(pg_engine::lru::PLAN_CACHE_BYTES);
    let held = || parse_cache_bytes() + cache_bytes("statement templates");
    for i in 0..100 {
        for sql in [
            format!("CREATE TABLE migration_{i} (id serial PRIMARY KEY, qty int CHECK (qty > 0))"),
            format!("CREATE INDEX ON migration_{i} (qty)"),
            format!("ALTER TABLE migration_{i} ADD COLUMN note text"),
            format!("DROP TABLE migration_{i}"),
        ] {
            pg_engine::sql::parse::parse_live(&sql).unwrap();
        }
    }
    assert!(held() < 64 << 10, "unique definitions retained {} bytes", held());
    // Repeated definitions can still use the shared caches.
    let before = (parse_cache_bytes(), cache_bytes("statement templates"));
    for n in 1..=3 {
        pg_engine::sql::parse::parse_live("CREATE TEMP TABLE scratch (id int)").unwrap();
        pg_engine::sql::parse::parse_live(&format!("ALTER TABLE scratch ALTER id SET DEFAULT {n}")).unwrap();
    }
    assert!(parse_cache_bytes() > before.0);
    assert!(cache_bytes("statement templates") > before.1);
}

#[test]
fn statement_templates_hold_what_they_count() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Simple queries of many shapes read through templates (a template's first query is
    // parsed into the parse tree cache too): what emptying both frees is what they held.
    pg_engine::lru::set_plan_cache_bytes(0);
    pg_engine::lru::set_plan_cache_bytes(pg_engine::lru::PLAN_CACHE_BYTES);
    for i in 0..1500 {
        let texts = [
            format!("UPDATE pgbench_accounts SET abalance = abalance + {i} WHERE aid = 7 AND bid{i} = 'x'"),
            format!("SELECT c{i}, 'a' || 'b', 3.5 FROM b_orders o JOIN b_item it ON it.order_id = o.id WHERE o.id IN (1, 2, {i})"),
        ];
        for t in &texts {
            pg_engine::sql::parse::parse_live(t).unwrap();
        }
    }
    let templates = cache_bytes("statement templates") as f64;
    let counted = templates + parse_cache_bytes() as f64;
    let before = MINE.with(|m| m.get());
    pg_engine::lru::set_plan_cache_bytes(0);
    let held = (before - MINE.with(|m| m.get())) as f64;
    pg_engine::lru::set_plan_cache_bytes(pg_engine::lru::PLAN_CACHE_BYTES);
    eprintln!("templates: {:.1} MB counted; with the parse cache {:.1} MB held, {:.1} MB counted", templates / MB, held / MB, counted / MB);
    assert!(templates > (1 << 20) as f64, "no templates");
    assert!(templates <= (pg_engine::lru::PLAN_CACHE_BYTES / 9 * 2) as f64, "past their share");
    let r = held / counted;
    assert!((0.7..=1.3).contains(&r), "the templates and parse cache hold {r:.2}x the bytes they count");
}

const SETUP: &str = "
CREATE TABLE pgbench_branches (bid int PRIMARY KEY, bbalance int, filler char(88));
CREATE TABLE pgbench_tellers (tid int PRIMARY KEY, bid int, tbalance int, filler char(84));
CREATE TABLE pgbench_accounts (aid int PRIMARY KEY, bid int, abalance int, filler char(84));
CREATE TABLE pgbench_history (tid int, bid int, aid int, delta int, mtime timestamp, filler char(22));
INSERT INTO pgbench_branches SELECT g, 0, '' FROM generate_series(1, 2) g;
INSERT INTO pgbench_tellers SELECT g, (g - 1) / 10 + 1, 0, '' FROM generate_series(1, 20) g;
INSERT INTO pgbench_accounts SELECT g, (g - 1) / 20000 + 1, 0, '' FROM generate_series(1, 40000) g;
CREATE TABLE b_customer (id int PRIMARY KEY, name text, city text);
CREATE TABLE b_orders (id int PRIMARY KEY, customer_id int NOT NULL, placed timestamptz, note text);
CREATE TABLE b_item (id int PRIMARY KEY, order_id int NOT NULL, qty int, price numeric);
INSERT INTO b_customer SELECT g, 'name ' || g, 'city ' || g % 100 FROM generate_series(1, 2000) g;
INSERT INTO b_orders SELECT g, (g * 7919) % 2000 + 1, timestamptz '2025-06-01' + g * interval '1 min', 'note ' || g
  FROM generate_series(1, 10000) g;
INSERT INTO b_item SELECT g, (g - 1) / 4 + 1, g % 7 + 1, (g % 300) / 3.0 FROM generate_series(1, 40000) g;
CREATE INDEX b_orders_customer ON b_orders (customer_id);
CREATE INDEX b_item_order ON b_item (order_id);
CREATE FUNCTION burst_pl(start int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE v int; s int := 0;
BEGIN
  FOR i IN start .. start + 9 LOOP
    SELECT abalance INTO v FROM pgbench_accounts WHERE aid = i;
    s := s + coalesce(v, 0);
  END LOOP;
  RETURN s;
END $$;
CREATE FUNCTION burst_fa(a int) RETURNS int LANGUAGE sql STABLE AS
  'SELECT abalance + 1 FROM pgbench_accounts WHERE aid = a';
ANALYZE";

const ORM: &str = "SELECT c.*, o.*, i.* FROM b_customer c JOIN b_orders o ON o.customer_id = c.id \
  JOIN b_item i ON i.order_id = o.id WHERE c.id = ";

const CAT_D: &str = "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), \
  (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true) FROM pg_catalog.pg_attrdef d \
   WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef), a.attnotnull \
  FROM pg_catalog.pg_attribute a WHERE a.attrelid = 'b_orders'::regclass AND a.attnum > 0 \
  AND NOT a.attisdropped ORDER BY a.attnum";

fn options(dir: &std::path::Path) -> EngineOptions {
    EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 16 << 20,
        sync: false,
        ..EngineOptions::default()
    }
}

fn op(c: &mut PgClient, k: usize, i: u64) {
    let aid = (i * 7919) % 39_000 + 1;
    let sql = match k % 5 {
        0 => format!("SELECT burst_pl({aid})"),
        1 => format!("SELECT sum(burst_fa(g)) FROM generate_series({aid}, {}) g", aid + 99),
        2 => format!("{ORM}{}", i % 2000 + 1),
        3 => CAT_D.to_string(),
        _ => format!(
            "BEGIN; UPDATE pgbench_accounts SET abalance = abalance + 1 WHERE aid = {aid}; \
             SELECT abalance FROM pgbench_accounts WHERE aid = {aid}; \
             UPDATE pgbench_tellers SET tbalance = tbalance + 1 WHERE tid = {}; \
             UPDATE pgbench_branches SET bbalance = bbalance + 1 WHERE bid = {}; \
             INSERT INTO pgbench_history VALUES (1, 1, {aid}, 1, now(), ''); COMMIT",
            i % 20 + 1,
            i % 2 + 1
        ),
    };
    c.simple_query(&sql).unwrap();
}

#[test]
fn many_sessions_stay_bounded() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let n: usize = std::env::var("MEMLOAD_SESSIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(100);
    let secs: f64 = std::env::var("MEMLOAD_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(3.0);
    let dir = tempfile::tempdir().unwrap();
    // (A database closes 0.3 s after its last session: the burst opens it again, when no
    // table has a size model yet.)
    let engine = Engine::open(EngineOptions { idle_close: Duration::from_millis(300), ..options(dir.path()) }).unwrap();
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust })
        .unwrap()
        .to_string();
    let mut c = PgClient::connect(&addr, "postgres", "", "postgres").unwrap();
    c.simple_query("CREATE DATABASE memload").unwrap();
    let mut c = PgClient::connect(&addr, "postgres", "", "memload").unwrap();
    c.simple_query(SETUP).unwrap();
    drop(c);
    std::thread::sleep(Duration::from_millis(1500));
    let ready = Barrier::new(n + 1);
    let go = Barrier::new(n + 1);
    let stop = AtomicBool::new(false);
    let ops = AtomicUsize::new(0);
    let (connected, peak) = std::thread::scope(|sc| {
        for s in 0..n {
            let (addr, ready, go, stop, ops) = (&addr, &ready, &go, &stop, &ops);
            std::thread::Builder::new()
                .stack_size(1 << 20)
                .spawn_scoped(sc, move || {
                    let mut c = PgClient::connect(addr, "postgres", "", "memload").unwrap();
                    ready.wait();
                    go.wait();
                    let mut i = s as u64 * 1_000_003;
                    while !stop.load(Relaxed) {
                        op(&mut c, i as usize + s, i);
                        i += 1;
                        ops.fetch_add(1, Relaxed);
                    }
                })
                .unwrap();
        }
        ready.wait();
        let connected = CUR.load(Relaxed);
        PEAK.store(connected, Relaxed);
        go.wait();
        std::thread::sleep(Duration::from_secs_f64(secs));
        stop.store(true, Relaxed);
        (connected, PEAK.load(Relaxed))
    });
    let over = (peak - connected) as f64 / MB;
    eprintln!(
        "{n} sessions, {} operations: heap {:.1} MB connected, peak +{over:.1} MB, model waits given up {}",
        ops.load(Relaxed),
        connected as f64 / MB,
        pg_engine::exec::sizing::build_waits_expired()
    );
    // Measured at 100 sessions (round 22, release build): +93 MB; with every session building
    // its own models of the tables, +640 MB (and 120 operations instead of 3,570).
    let bound = 40.0 + 0.8 * n as f64;
    assert!(over <= bound, "{n} sessions peaked at +{over:.1} MB of heap (bound {bound:.0} MB)");
}

#[test]
fn hash_join_spilling_bounds_the_build_heap() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "hash_memory");
    for sql in [
        "CREATE TABLE hm (id int, pad text)",
        "INSERT INTO hm SELECT g, repeat(md5(g::text), 32) FROM generate_series(1, 16000) g",
        "ANALYZE hm",
        "SET max_parallel_workers_per_gather = 0",
        "SET enable_mergejoin = off",
        "SET enable_nestloop = off",
        "SET work_mem = '64kB'",
    ] {
        s.query(sql).unwrap();
    }
    let sql = "SELECT sum(length(a.pad) + length(b.pad)) FROM hm a JOIN hm b ON a.id = b.id";
    // Warm table models, parsed plans and the storage cache before either measurement.
    let expected = s.query(sql).unwrap().pop().unwrap().rows;
    let mut peak = |work_mem: &str| {
        s.query(&format!("SET work_mem = '{work_mem}'")).unwrap();
        let before = CUR.load(Relaxed);
        PEAK.store(before, Relaxed);
        assert_eq!(s.query(sql).unwrap().pop().unwrap().rows, expected);
        PEAK.load(Relaxed).saturating_sub(before)
    };
    let spilled = peak("64kB");
    let memory = peak("64MB");
    eprintln!("hash join heap above warm baseline: spilled {} bytes, in memory {} bytes", spilled, memory);
    assert!(spilled < 16 << 20, "spilled build used {spilled} bytes");
    assert!(memory > spilled * 2, "spilling did not bound the build: {spilled} vs {memory}");
}

#[test]
fn streaming_cursor_bounds_keys_and_backward_work() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "cursor_memory");
    for sql in [
        "CREATE TABLE cm (id int primary key)",
        "INSERT INTO cm SELECT g FROM generate_series(1, 100000) g",
        "SET max_parallel_workers_per_gather = 0",
        "SELECT sum(id) FROM cm",
        "BEGIN",
        "DECLARE warm NO SCROLL CURSOR FOR SELECT id FROM cm",
        "MOVE ALL FROM warm",
        "CLOSE warm",
        "DECLARE c NO SCROLL CURSOR FOR SELECT id FROM cm",
        "MOVE 1000 FROM c",
    ] {
        s.query(sql).unwrap();
    }
    let before = MINE.with(|m| m.get());
    for _ in 0..98 {
        s.query("MOVE 1000 FROM c").unwrap();
    }
    let retained = MINE.with(|m| m.get()) - before;
    eprintln!("streamed cursor retained {retained} bytes after 98000 additional rows");
    assert!(retained < 1 << 20, "cursor retained row keys: {retained} bytes");
    // The current key must survive pruning and still target the last fetched row.
    s.query("UPDATE cm SET id = -id WHERE CURRENT OF c").unwrap();
    assert_eq!(s.query("SELECT id FROM cm WHERE id < 0").unwrap().pop().unwrap().rows,
        vec![vec![pg_engine::types::Value::Int4(-99000)]]);
    s.query("ROLLBACK").unwrap();
    s.query("BEGIN").unwrap();
    s.query("DECLARE b SCROLL CURSOR FOR SELECT id FROM cm LIMIT 20000").unwrap();
    s.query("MOVE ALL FROM b").unwrap();
    let start = std::time::Instant::now();
    let r = s.query("FETCH BACKWARD ALL FROM b").unwrap().pop().unwrap();
    assert_eq!(r.rows.len(), 20000);
    assert_eq!(r.rows[0], vec![pg_engine::types::Value::Int4(20000)]);
    assert_eq!(r.rows[19999], vec![pg_engine::types::Value::Int4(1)]);
    let elapsed = start.elapsed();
    eprintln!("backward fetch of 20000 rows took {elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "backward fetch rescanned prefixes: {elapsed:?}");
    s.query("ROLLBACK").unwrap();
}

#[test]
fn default_cursor_stable_qual_releases_retained_rows_on_close() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "cursor_stable_memory");
    for sql in [
        "CREATE TABLE cm (id int primary key)",
        "INSERT INTO cm SELECT g FROM generate_series(1, 100000) g",
        "CREATE FUNCTION cm_qual(int) RETURNS bool STABLE LANGUAGE plpgsql AS $$ BEGIN RETURN $1 > 0; END $$",
        "SET max_parallel_workers_per_gather = 0",
        "SELECT sum(id) FROM cm",
        "BEGIN",
        "DECLARE warm CURSOR FOR SELECT id FROM cm WHERE cm_qual(id)",
        "MOVE ALL FROM warm",
        "CLOSE warm",
        "DECLARE c CURSOR FOR SELECT id FROM cm WHERE cm_qual(id)",
    ] {
        s.query(sql).unwrap();
    }
    let before = MINE.with(|m| m.get());
    s.query("MOVE 20000 FROM c").unwrap();
    let at20 = MINE.with(|m| m.get()) - before;
    let rows20 = s.state.cursors.borrow()["c"].rows.len();
    s.query("MOVE ALL FROM c").unwrap();
    let at100 = MINE.with(|m| m.get()) - before;
    let rows100 = s.state.cursors.borrow()["c"].rows.len();
    eprintln!("default STABLE qual cursor retained: 20000 rows => {rows20} stored/{at20} bytes; 100000 rows => {rows100} stored/{at100} bytes");
    // This cursor requires qualifier re-evaluation and currently retains input rows.
    // Record its O(n) limitation rather than extending the NO SCROLL bound to it.
    assert_eq!(rows100, 100000);
    s.query("CLOSE c").unwrap();
    let closed = MINE.with(|m| m.get()) - before;
    eprintln!("default STABLE qual cursor after CLOSE: {closed} bytes above opened baseline");
    assert!(at100 - closed > 1 << 20, "CLOSE retained cursor rows: {at100} vs {closed}");
    s.query("ROLLBACK").unwrap();
}

#[test]
fn selective_cursor_qual_memory_and_close() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "cursor_selective_memory");
    for sql in [
        "CREATE TABLE cm (id int primary key)",
        "INSERT INTO cm SELECT g FROM generate_series(1, 100000) g",
        "CREATE FUNCTION cm_qual(int) RETURNS bool STABLE LANGUAGE plpgsql AS $$ BEGIN RETURN $1 % 100 = 0; END $$",
        "SET max_parallel_workers_per_gather = 0",
        "SELECT sum(id) FROM cm",
        "BEGIN",
        "DECLARE warm NO SCROLL CURSOR FOR SELECT id FROM cm WHERE cm_qual(id)",
        "MOVE ALL FROM warm",
        "CLOSE warm",
    ] {
        s.query(sql).unwrap();
    }
    let mut measurements = Vec::new();
    for mode in ["NO SCROLL", ""] {
        s.query(&format!("DECLARE c {mode} CURSOR FOR SELECT id FROM cm WHERE cm_qual(id)")).unwrap();
        let before = MINE.with(|m| m.get());
        let tag = s.query("MOVE ALL FROM c").unwrap().pop().unwrap().tag;
        assert_eq!(tag, "MOVE 1000");
        let retained = MINE.with(|m| m.get()) - before;
        let stored = s.state.cursors.borrow()["c"].rows.len();
        eprintln!("selective {mode:?} cursor: scanned100000/qualified1000/stored{stored}/retained{retained}bytes");
        s.query("CLOSE c").unwrap();
        let closed = MINE.with(|m| m.get()) - before;
        eprintln!("selective {mode:?} cursor CLOSE: {closed}bytes above opened baseline");
        measurements.push((stored, retained, closed));
    }
    assert_eq!(measurements[0].0, 0, "NO SCROLL retained rejected scan inputs");
    assert!(measurements[0].1 < 1 << 20, "NO SCROLL retained heap: {:?}", measurements[0]);
    // Scrollable observable quals currently spool all inputs, including rejected rows.
    // This is O(scanned), not O(result); CLOSE must release that spool.
    assert_eq!(measurements[1].0, 100000);
    assert!(measurements[1].1 - measurements[1].2 > 1 << 20);
    s.query("ROLLBACK").unwrap();
}

#[test]
fn plain_cursor_restarts_after_own_current_writes() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "cursor_restart_writes");
    s.query("CREATE TABLE cw (id int primary key, v text)").unwrap();
    s.query("INSERT INTO cw VALUES (1, 'one'), (2, 'two'), (3, 'three')").unwrap();
    for write in ["UPDATE cw SET v = 'changed' WHERE CURRENT OF c", "DELETE FROM cw WHERE CURRENT OF c"] {
        for sql in ["BEGIN", "DECLARE c CURSOR FOR SELECT * FROM cw", "FETCH 2 FROM c"] {
            s.query(sql).unwrap();
        }
        assert!(s.state.cursors.borrow()["c"].rows.is_empty(), "must exercise discarded rows before first backward fetch");
        s.query(write).unwrap();
        let prior = s.query("FETCH PRIOR FROM c").unwrap().pop().unwrap().rows;
        let next = s.query("FETCH NEXT FROM c").unwrap().pop().unwrap().rows;
        use pg_engine::types::Value;
        assert_eq!(prior, vec![vec![Value::Int4(1), Value::text("one")]]);
        assert_eq!(next, vec![vec![Value::Int4(2), Value::text("two")]]);
        assert!(!s.state.cursors.borrow()["c"].rows.is_empty(), "restart retains rows for subsequent backward movement");
        s.query("ROLLBACK").unwrap();
    }
}

/// What an index's page model takes (`ginsim::MODEL_BYTES`) has a limit whatever the values are: elements longer than a page, compressible and not, more keys than
/// fit, and rows much longer decompressed than stored. The index is built all the same, or refused as in PostgreSQL.
#[test]
fn index_models_keep_to_their_limit() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "models");
    s.query("SET max_parallel_maintenance_workers = 0; CREATE FUNCTION rnd(int, int) RETURNS text LANGUAGE sql AS 'SELECT string_agg(md5(($1 * 1000 + g)::text), '''') FROM generate_series(1, $2 / 32) g'").unwrap();
    // (Values of the rows, the index, what the build and a plan may take in MB, what refuses the build, a search and what it counts.)
    let cases = [
        ("ARRAY[g || repeat('lorem ipsum ', 1666), 'k' || g % 4] v FROM generate_series(1, 400) g", "gin (v)", 100.0, None, "v @> ARRAY['k1']", "100"),
        ("ARRAY[rnd(g, 20000)] v FROM generate_series(1, 300) g", "gin (v)", 100.0, Some("54000"), "", ""),
        ("(SELECT array_agg(g * 100000 + x) FROM generate_series(1, 25000) x) v FROM generate_series(1, 160) g", "gin (v)", 640.0, None, "v @> ARRAY[700007]", "1"),
        ("g || repeat('lorem ipsum ', 1666) v FROM generate_series(1, 5000) g", "brin (v)", 60.0, None, "v = 7 || repeat('lorem ipsum ', 1666)", "1"),
    ];
    let mut wrong = Vec::new();
    for (rows, index, bound, refused, find, found) in cases {
        s.query(&format!("CREATE TABLE m AS SELECT {rows}")).unwrap();
        let before = CUR.load(Relaxed);
        PEAK.store(before, Relaxed);
        let built = s.query(&format!("CREATE INDEX i ON m USING {index}"));
        assert_eq!(built.as_ref().err().map(|e| &*e.code), refused, "{index}: {:?}", built.err());
        if refused.is_none() {
            // (Its size is told all the same: 4 million keys take more than 40 MB.)
            let pages = format!("{:?}", s.query("SELECT (pg_relation_size('i') / 8192 > 5000)::text").unwrap().pop().unwrap().rows);
            assert_eq!(pages.contains("true"), rows.contains("25000"), "{index} over {rows}: {pages}");
            s.query(&format!("EXPLAIN SELECT 1 FROM m WHERE {find}")).unwrap();
        }
        let peak = PEAK.load(Relaxed).saturating_sub(before) as f64 / MB;
        if refused.is_none() {
            // (And the size follows the table: half as many rows again, no other index than its build's before a VACUUM. What that takes is
            // told apart: the rows alone, the same into a table without an index, are 80 arrays of 25,000.)
            if rows.contains("25000") {
                let took = |s: &mut pg_engine::session::Session, what: &str| {
                    let before = CUR.load(Relaxed);
                    PEAK.store(before, Relaxed);
                    s.query(what).unwrap();
                    let mb = PEAK.load(Relaxed).saturating_sub(before) as f64 / MB;
                    eprintln!("  {}: {mb:.0} MB, {:.0} kept", &what[..what.len().min(40)], (CUR.load(Relaxed) as f64 - before as f64) / MB);
                    mb
                };
                s.query("SELECT pg_relation_size('i') AS was, 0::float8 AS now INTO sizes; CREATE TABLE bare(v int[])").unwrap();
                let more = "SELECT (SELECT array_agg(x + 100000000) FROM unnest(v) x) FROM m LIMIT 80";
                took(&mut s, &format!("INSERT INTO bare {more}"));
                took(&mut s, &format!("INSERT INTO m {more}"));
                took(&mut s, "UPDATE sizes SET now = pg_relation_size('i') / was::float8");
                let vacuum = took(&mut s, "VACUUM m");
                if vacuum > bound {
                    wrong.push(format!("VACUUM of {rows}: {vacuum:.0} MB of {bound:.0}"));
                }
                let grown = s.query("SELECT (now BETWEEN 1.3 AND 1.7)::text || (SELECT relpages = pg_relation_size('i') / 8192 FROM pg_class WHERE relname = 'i')::text, now FROM sizes").unwrap().pop().unwrap().rows;
                assert!(format!("{grown:?}").contains("truetrue"), "{grown:?}");
                s.query("DROP TABLE sizes, bare").unwrap();
            }
        }
        eprintln!("{index} over {rows}: {peak:.0} MB");
        if peak > bound {
            wrong.push(format!("{index} over {rows}: {peak:.0} MB of {bound:.0}"));
        }
        if refused.is_none() {
            let n = s.query(&format!("SELECT count(*)::text FROM m WHERE {find}")).unwrap().pop().unwrap().rows;
            assert_eq!(format!("{n:?}").matches(&format!("\"{found}\"")).count(), 1, "{index}: {n:?}");
        }
        s.query("DROP TABLE m").unwrap();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A search by an index whose structure is past its limit reads the rows, and one by many key ranges or candidates reads those: a few at a time, not a
/// list of them all.
#[test]
fn a_search_holds_a_few_rows_at_a_time() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "rows");
    // (6,000 rows of 12 kB that don't compress: 72 MB. A search wants none of them, a few, or all with a condition beside it that leaves a few.)
    s.query("CREATE EXTENSION pg_trgm; CREATE FUNCTION rnd(int, int) RETURNS text LANGUAGE sql AS 'SELECT string_agg(md5(($1 * 1000 + g)::text), '''') FROM generate_series(1, $2 / 32) g'").unwrap();
    s.query("CREATE TABLE r AS SELECT g id, ARRAY[rnd(g, 2000), rnd(g + 10000, 2000), rnd(g + 20000, 2000), 'k' || g % 1000, 'all'] a, 'all ' || rnd(g + 100000, 6000) t FROM generate_series(1, 6000) g").unwrap();
    s.query("CREATE INDEX r_a ON r USING gin (a); CREATE INDEX r_t ON r USING gin (t gin_trgm_ops); CREATE INDEX r_b ON r USING brin (id); ANALYZE r; SET enable_seqscan = off").unwrap();
    let mut wrong = Vec::new();
    for limit in [4 << 20, 0] {
        pg_engine::exec::search::BUDGET_FOR_TEST.store(limit, Relaxed);
        for (find, found) in [("a @> ARRAY['k7']", "6"), ("a @> ARRAY['none']", "0"), ("t LIKE '%all %' AND id < 5", "4"), ("id > 0 AND t = 'none'", "0"), ("a && ARRAY['all'] AND id < 9", "8")] {
            // (The first search makes the structure, or gives it up.)
            for turn in 0..2 {
                let before = CUR.load(Relaxed);
                PEAK.store(before, Relaxed);
                let n = s.query(&format!("SELECT count(*)::text FROM r WHERE {find}")).unwrap().pop().unwrap().rows;
                let peak = PEAK.load(Relaxed).saturating_sub(before) as f64 / MB;
                assert_eq!(format!("{n:?}").matches(&format!("\"{found}\"")).count(), 1, "{find}: {n:?}");
                eprintln!("limit {limit}, {find}, search {turn}: {peak:.0} MB");
                if turn == 1 && peak > 32.0 {
                    wrong.push(format!("limit {limit}, {find}: {peak:.0} MB"));
                }
            }
        }
    }
    pg_engine::exec::search::BUDGET_FOR_TEST.store(0, Relaxed);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Many searches that come upon a structure to be given up or made again wait for the one that does it, and use what it made: each built its own once,
/// and twenty at a time took the server down. One that is cancelled at it leaves it to the next, who doesn't get its error.
#[test]
fn searches_wait_for_one_builder() {
    use pg_engine::exec::search::{BUDGET_FOR_TEST, BUILT_FOR_TEST};
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    const N: usize = 16;
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(options(dir.path())).unwrap();
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let client = || PgClient::connect(&addr, "postgres", "", "postgres").unwrap();
    let mut c = client();
    let mut run = |sql: &str| format!("{:?}", c.simple_query(sql).unwrap());
    run("CREATE TABLE h (id int, a text[]); CREATE INDEX h_a ON h USING gin (a)");
    let rows = |from: usize, to: usize| {
        format!("INSERT INTO h SELECT g, ARRAY['k' || g % 10, repeat(md5(g::text), 30), repeat(md5((-g)::text), 30)] FROM generate_series({from}, {to}) g")
    };
    // N searches at once: their answers, how many built, and the heap they took at the most.
    let find = "SELECT 'found', count(*) FROM h WHERE a @> ARRAY['k3']";
    let mut others: Vec<PgClient> = (0..N).map(|_| client()).collect();
    for o in &mut others {
        o.simple_query("SET enable_seqscan = off").unwrap();
    }
    let mut at_once = |first: Option<&str>| {
        let (built, before) = (BUILT_FOR_TEST.load(Relaxed), CUR.load(Relaxed));
        PEAK.store(before, Relaxed);
        let go = Barrier::new(N);
        let each = |(i, o): (usize, &mut PgClient)| {
            // (The one that is to be cancelled goes first.)
            if let Some(sql) = first.filter(|_| i == 0) {
                o.simple_query(sql).unwrap();
            }
            go.wait();
            if first.is_some() && i > 0 {
                std::thread::sleep(Duration::from_millis(15));
            }
            format!("{:?}", o.simple_query(find).unwrap())
        };
        let each = &each;
        let said: Vec<String> = std::thread::scope(|sc| {
            let all: Vec<_> = others.iter_mut().enumerate().map(|x| sc.spawn(move || each(x))).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        (said, BUILT_FOR_TEST.load(Relaxed) - built, PEAK.load(Relaxed).saturating_sub(before) as f64 / MB)
    };
    let right = |said: &[String], n: usize| said.iter().all(|s| s.contains(&format!("\"{n}\"")) || s.contains(&format!("{:?}", n.to_string().as_bytes())));
    // Missing: one builds.
    run(&rows(1, 4000));
    let (said, built, _) = at_once(None);
    assert!(right(&said, 400) && built == 1, "missing: {built} built, {said:?}");
    // Piled up: one builds it again. (Twice as many rows and 4,096 more than it was built of.)
    run(&rows(4001, 17000));
    let (said, built, _) = at_once(None);
    assert!(right(&said, 1700) && built == 1, "stale: {built} built, {said:?}");
    // Past its limit by what was added: nobody builds.
    BUDGET_FOR_TEST.store(24 << 20, Relaxed);
    run("INSERT INTO h SELECT g, ARRAY['x' || g] FROM generate_series(1, 10) g");
    let (said, built, peak) = at_once(None);
    assert!(right(&said, 1700) && built == 0, "given up: {built} built, {said:?}");
    eprintln!("{N} searches as it is given up: {peak:.0} MB");
    // (16 at a time read a few rows each.)
    assert!(peak < 200.0, "{N} searches took {peak:.0} MB");
    BUDGET_FOR_TEST.store(0, Relaxed);
    // Cancelled as it builds: the next one does, and only the first has the error.
    for ms in [5, 20, 60] {
        run("DROP INDEX h_a; CREATE INDEX h_a ON h USING gin (a)");
        let (said, built, _) = at_once(Some(&format!("SET statement_timeout = {ms}")));
        let timeout = said[0].contains("57014");
        assert!(right(&said[1..], 1700) && (timeout || right(&said[..1], 1700)), "cancelled after {ms} ms: {said:?}");
        assert!(built <= 1 + timeout as usize, "cancelled after {ms} ms: {built} built");
        eprintln!("cancelled after {ms} ms: {timeout}, {built} built");
        at_once(Some("RESET statement_timeout"));
    }
}

/// What a table's writes take in the log its structures follow has a limit, and a structure that was given up keeps nothing in it.
#[test]
fn a_structures_log_is_bounded() {
    use pg_engine::exec::search::BUDGET_FOR_TEST;
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "log");
    s.query("CREATE TABLE l (id int, a text[]); CREATE INDEX l_a ON l USING gin (a); SET enable_seqscan = off; INSERT INTO l SELECT g, ARRAY['k' || g % 10] FROM generate_series(1, 1000) g").unwrap();
    let find = "SELECT count(*)::text FROM l WHERE a @> ARRAY['k3']";
    // (Rows of 1.8 kB that don't compress: a longer value is stored beside its row, and the log has what points at it.)
    let more = "INSERT INTO l SELECT g, ARRAY['k' || g % 10, (SELECT string_agg(md5((g * 100 + x)::text), '') FROM generate_series(1, 56) x)] FROM generate_series(1, 1000) g";
    let db = s.state.db.clone();
    let mut held = |limit: usize, turns: usize| {
        BUDGET_FOR_TEST.store(limit, Relaxed);
        s.query(find).unwrap();
        let mut most = 0;
        for _ in 0..turns {
            s.query(more).unwrap();
            most = most.max(db.watch.log_bytes());
        }
        let n = s.query(find).unwrap().pop().unwrap().rows;
        (most as f64 / MB, db.watch.log_bytes() as f64 / MB, format!("{n:?}"))
    };
    let (most, _, n) = held(0, 90);
    eprintln!("a structure's log: {most:.0} MB");
    assert!(most > 50.0 && most < 160.0, "{most:.0} MB of log");
    assert!(n.contains("9100"), "{n}");
    held(1 << 20, 1);
    // (The index's size model reads the log as well, as a query is planned: nothing is left then.)
    let (_, left, n) = held(1 << 20, 10);
    BUDGET_FOR_TEST.store(0, Relaxed);
    eprintln!("one given up: {left:.0} MB left");
    assert!(left < 1.0 && n.contains("10200"), "{left:.0} MB of log, {n}");
}

/// A build, and the model of what it built, end at a timeout and a cancel wherever they are.
#[test]
fn an_index_builds_model_ends_at_a_cancel() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(options(dir.path())).unwrap();
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap().to_string();
    let mut c = PgClient::connect(&addr, "postgres", "", "postgres").unwrap();
    c.simple_query("CREATE TABLE m (id int, v int[]); INSERT INTO m SELECT g, (SELECT array_agg(g * 100000 + x) FROM generate_series(1, 25000) x) FROM generate_series(1, 100) g").unwrap();
    // (How long a build takes: the fastest so far, the first reads the table from the disk.)
    let build = |c: &mut PgClient| {
        let start = std::time::Instant::now();
        let failed = c.simple_query("CREATE INDEX i ON m USING gin (v)").unwrap().into_iter().find_map(|e| if let common::Event::Error(f) = e { Some(f) } else { None });
        let took = start.elapsed();
        match &failed {
            Some(f) => assert_eq!(f.code, "57014", "{}", f.message),
            None => _ = c.simple_query("DROP INDEX i").unwrap(),
        }
        (took, failed.is_some())
    };
    let mut whole = (0..3).map(|_| build(&mut c).0).min().unwrap();
    let (mut late, mut ended) = (Vec::new(), 0);
    // (`at`: when the build was told to end, known when it has.)
    let mut one = |c: &mut PgClient, whole: &mut Duration, at: &mut dyn FnMut() -> Duration, what: &str| {
        let (took, failed) = build(c);
        let at = at();
        ended += failed as usize;
        // (Freeing millions of keys takes its time too. Without the looks every one takes the whole build.)
        if took > at + *whole / 3 + Duration::from_millis(200) {
            late.push(format!("{what} at {at:?}: {took:?}, {} (all of it {whole:?})", if failed { "ended" } else { "built" }));
        }
        if !failed {
            *whole = took.min(*whole);
        }
    };
    for i in 1..=12u32 {
        let at = whole * i / 13;
        c.simple_query(&format!("SET statement_timeout = {}", at.as_millis().max(1))).unwrap();
        one(&mut c, &mut whole, &mut || at, "a timeout");
    }
    c.simple_query("SET statement_timeout = 0; SET application_name = 'builder'").unwrap();
    for i in [3u32, 6, 8, 10] {
        let at = whole * i / 13;
        let addr = addr.clone();
        let start = std::time::Instant::now();
        let other = std::thread::spawn(move || {
            let mut c = PgClient::connect(&addr, "postgres", "", "postgres").unwrap();
            std::thread::sleep(at);
            let now = start.elapsed();
            c.simple_query("SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'builder' AND state = 'active'").unwrap();
            now
        });
        let mut other = Some(other);
        one(&mut c, &mut whole, &mut || other.take().unwrap().join().unwrap(), "a cancel");
    }
    assert!(late.is_empty() && ended >= 8, "{ended} ended of 16, all of it {whole:?}; {late:#?}");
}
