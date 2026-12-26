//! Which DDL waits for which: two sessions, the first with one statement run in an open
//! transaction, the second with another, then the first commits. What the second did (went on,
//! waited, failed) is PostgreSQL 18.6's, recorded in `ddl_pairs/pairs.txt`:
//!
//!     <first> | <second> | ok, waits, ok, ERR <code> <message> or waits, ERR ...
//!
//! They are pairs that differed before DDL locked what it names and changes as 18.6 does, and every
//! statement of `tools/ddl-pairs.py` at least once first and once second; that script runs all
//! 10,655 pairs of its groups against any server. Record them again from a reference:
//!
//!     DDL_PAIRS_REF=127.0.0.1:55499 cargo test -p pg-engine --test ddl_pairs
//!
//! (user postgres, password from DDL_PAIRS_PASSWORD or `pw`; it makes and drops the databases
//! `ddl_pairs*` and the roles `ro1` to `ro3` there).

mod common;

use common::Event;
use common::pgclient::PgClient;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Pair {
    first: String,
    second: String,
    outcome: String,
}

fn pairs() -> Vec<Pair> {
    let text = include_str!("ddl_pairs/pairs.txt");
    let line = |l: &str| {
        let mut p = l.splitn(3, " | ").map(str::to_string);
        Pair { first: p.next().unwrap(), second: p.next().unwrap(), outcome: p.next().expect("three parts") }
    };
    text.lines().filter(|l| !l.is_empty()).map(line).collect()
}

fn connect(addr: &str, password: &str, db: &str) -> PgClient {
    PgClient::connect(addr, "postgres", password, db).unwrap_or_else(|e| panic!("connect to {db}: {e:?}"))
}

/// The error of a statement's events.
fn error(events: &[Event]) -> Option<String> {
    events.iter().find_map(|e| match e {
        Event::Error(f) => Some(format!("ERR {} {}", f.code, f.message)),
        _ => None,
    })
}

fn run(c: &mut PgClient, sql: &str) {
    if let Some(e) = error(&c.simple_query(sql).unwrap()) {
        panic!("{sql}: {e}");
    }
}

fn text(c: &mut PgClient, sql: &str) -> String {
    for e in c.simple_query(sql).unwrap() {
        if let Event::Result { rows, .. } = e {
            return rows[0][0].clone().unwrap_or_default();
        }
    }
    panic!("no row from {sql}");
}

/// What the second session's statement did beside the first's.
fn outcome(addr: &str, password: &str, ctl: &mut PgClient, db: &str, p: &Pair) -> String {
    run(ctl, &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"));
    // (The connection that filled the template may still be closing: 55006.)
    let create = format!("CREATE DATABASE {db} TEMPLATE ddl_pairs_template");
    while let Some(e) = error(&ctl.simple_query(&create).unwrap()) {
        assert!(e.starts_with("ERR 55006"), "{create}: {e}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mut a, mut b) = (connect(addr, password, db), connect(addr, password, db));
    let pid = text(&mut b, "SELECT pg_backend_pid()");
    // (A notice comes before the wait: what is readable is to be the end.)
    run(&mut b, "SET client_min_messages = error");
    run(&mut a, "BEGIN");
    if let Some(e) = error(&a.simple_query(&p.first).unwrap()) {
        return format!("first: {e}");
    }
    b.send_query(&p.second).unwrap();
    let blocked = format!("SELECT cardinality(pg_blocking_pids({pid})) > 0");
    let limit = Instant::now() + Duration::from_secs(20);
    let waits = loop {
        if b.readable_within(Duration::from_millis(5)).unwrap() {
            break false;
        }
        if text(ctl, &blocked) == "t" {
            break true;
        }
        assert!(Instant::now() < limit, "{} | {}: neither done nor waiting", p.first, p.second);
    };
    let committed = error(&a.simple_query("COMMIT").unwrap());
    let done = error(&b.results().unwrap()).unwrap_or_else(|| "ok".into());
    let first = committed.map_or(String::new(), |e| format!("; first at commit: {e}"));
    format!("{}{done}{first}", if waits { "waits, " } else { "" })
}

/// The database every pair starts from.
fn template(ctl: &mut PgClient, addr: &str, password: &str) {
    for r in ["ro1", "ro2", "ro3"] {
        run(ctl, &format!("CREATE ROLE {r}"));
    }
    run(ctl, "GRANT ro3 TO ro2");
    run(ctl, "CREATE DATABASE ddl_pairs_template");
    let mut c = connect(addr, password, "ddl_pairs_template");
    for sql in include_str!("ddl_pairs/setup.sql").lines().filter(|l| !l.is_empty() && !l.starts_with("--")) {
        run(&mut c, sql);
    }
}

fn record(addr: &str) {
    let password = std::env::var("DDL_PAIRS_PASSWORD").unwrap_or_else(|_| "pw".into());
    let mut ctl = connect(addr, &password, "postgres");
    let clean = |ctl: &mut PgClient| {
        for sql in ["DROP DATABASE IF EXISTS ddl_pairs_db WITH (FORCE)", "DROP DATABASE IF EXISTS ddl_pairs_template WITH (FORCE)", "DROP ROLE IF EXISTS ro1, ro2, ro3"] {
            run(ctl, sql);
        }
    };
    clean(&mut ctl);
    template(&mut ctl, addr, &password);
    let mut out = String::new();
    for p in pairs() {
        let did = outcome(addr, &password, &mut ctl, "ddl_pairs_db", &p);
        out += &format!("{} | {} | {did}\n", p.first, p.second);
    }
    clean(&mut ctl);
    std::fs::write(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ddl_pairs/pairs.txt"), out).unwrap();
}

#[test]
fn ddl_waits_for_ddl_as_postgres_does() {
    if let Ok(addr) = std::env::var("DDL_PAIRS_REF") {
        return record(&addr);
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        cache_bytes: 16 << 20,
        memtable_bytes: 2 << 20,
        sync: false,
        idle_close: Duration::from_millis(200),
        superuser: "postgres".into(),
        password: Some("pw".into()),
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        // (Its ANALYZEs would take locks the pairs wait for.)
        settings: vec![("autovacuum".into(), "off".into())],
    })
    .unwrap();
    let server = pg_engine::server::ServerOptions { auth: pg_engine::server::AuthMethod::ScramSha256 };
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", server).unwrap().to_string();
    template(&mut connect(&addr, "pw", "postgres"), &addr, "pw");
    let pairs = pairs();
    let next = AtomicUsize::new(0);
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for k in 0..8 {
            let (addr, pairs, next, wrong) = (&addr, &pairs, &next, &wrong);
            s.spawn(move || {
                let mut ctl = connect(addr, "pw", "postgres");
                while let Some(p) = pairs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let did = outcome(addr, "pw", &mut ctl, &format!("ddl_pairs_{k}"), p);
                    if did != p.outcome {
                        wrong.lock().unwrap().push(format!("{} | {}\n  PostgreSQL: {}\n  here:       {did}", p.first, p.second, p.outcome));
                    }
                }
            });
        }
    });
    engine.shutdown();
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} of {} pairs:\n{}", wrong.len(), pairs.len(), wrong.join("\n"));
}
