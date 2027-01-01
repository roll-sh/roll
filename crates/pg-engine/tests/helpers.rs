//! Which statements' scans start threads (`exec::parallel_part::helpers`): all they may have, or none.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::exec::parscan::started_here;
use pg_engine::session::Session;
use std::time::Duration;

fn options(dir: &std::path::Path) -> EngineOptions {
    EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 64 << 20,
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
    }
}

/// Whether `q` started threads; its rows are those it gives without any.
fn helped(s: &mut Session, q: &str) -> bool {
    let run = |s: &mut Session| format!("{:?}", s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}")).last().unwrap().rows);
    let before = started_here();
    let with = run(s);
    let helped = started_here() > before;
    s.query("SET max_parallel_workers_per_gather = 0").unwrap();
    assert_eq!(with, run(s), "{q}");
    s.query("RESET max_parallel_workers_per_gather").unwrap();
    helped
}

#[test]
fn a_statement_has_helpers_where_its_plan_has_workers() {
    // (Helpers use idle CPUs: three of them.)
    let idle = std::thread::available_parallelism().map_or(1, |n| n.get()) >= 3;
    let dir = tempfile::tempdir().unwrap();
    let eng = Engine::open(options(dir.path())).unwrap();
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE t (id int, k int, x int, v numeric(12,2), pad text)",
        "INSERT INTO t SELECT g, g % 20000, g % 1000, g / 100.0, repeat('x', 60) FROM generate_series(1, 120000) g",
        "ANALYZE t",
        "CREATE TABLE small (id int, x int)",
        "INSERT INTO small SELECT g, g FROM generate_series(1, 5000) g",
        "ANALYZE small",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    // A Gather in the plan.
    s.query("SET parallel_setup_cost = 10").unwrap();
    let plan = format!("{:?}", s.query("EXPLAIN SELECT sum(x) FROM t").unwrap().last().unwrap().rows);
    assert!(plan.contains("Gather"), "{plan}");
    assert_eq!(helped(&mut s, "SELECT sum(x) FROM t"), idle);
    assert_eq!(helped(&mut s, "SELECT x % 10, count(*) FROM t WHERE x < 500 AND id > 0 GROUP BY 1 ORDER BY 1"), idle);
    // None in the plan.
    s.query("SET parallel_setup_cost = 1e9").unwrap();
    assert!(!helped(&mut s, "SELECT sum(x) FROM t"));
    assert!(!helped(&mut s, "SELECT sum(x) FROM small"));
}
