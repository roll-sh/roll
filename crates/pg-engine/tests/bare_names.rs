//! Databases of builds before names format 1 (`tests/data/bare_names.tar.gz`, made with
//! `bare_names.sql`), which stored some definitions with users' names bare: opened by this build,
//! each name gets the schema of the one object its owner can have meant, never another role's, and
//! nobody's search path decides what it means any more. (`catalog::bare_names`)

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use pg_engine::types::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn open(dir: &Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

/// The last statement's rows, values separated by `|`, rows by `,`; or its error.
fn ask(s: &mut Session, sql: &str) -> String {
    let show = |v: &Value| match v {
        Value::Null => String::new(),
        Value::Text(t) => t.to_string(),
        Value::Int4(i) => i.to_string(),
        Value::Int8(i) => i.to_string(),
        Value::Bool(b) => b.to_string(),
        v => format!("{v:?}"),
    };
    match s.query(sql) {
        Ok(r) => (r.last().unwrap().rows.iter())
            .map(|r| r.iter().map(show).collect::<Vec<_>>().join("|"))
            .collect::<Vec<_>>()
            .join(","),
        Err(e) => e.message.to_string(),
    }
}

#[test]
fn an_older_database_names_its_objects_with_their_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let tgz = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/bare_names.tar.gz");
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    for round in 0..2 {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        // How they print, to somebody who doesn't search `app`: `two` is left as it was (app and oth
        // have one), `abs` is the built-in one from now on, `one` is ali's although mal has one too, and
        // `three`, which only mal has, and `four`, which mal has beside ali's, aren't made theirs.
        let args = "select string_agg(proname || '(' || pg_get_function_arguments(oid) || ')', ' ' order by proname) from pg_proc where proname in ('f1', 'f2', 'f3', 'f4', 'f5', 'f6')";
        assert_eq!(
            ask(&mut s, args),
            "f1(x integer DEFAULT app.one(1), m app.mood DEFAULT 'ok'::app.mood) f2(x integer DEFAULT two(1)) f3(x integer DEFAULT abs(1)) \
             f4(x integer DEFAULT (abs('-4'::integer) + length('ab'::text))) f5(x integer DEFAULT three(1)) f6(x integer DEFAULT four(1))"
        );
        assert_eq!(
            ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r'"),
            "CREATE RULE r AS\n    ON INSERT TO app.log\n   WHERE (new.n OPERATOR(app.===) 11) DO INSTEAD NOTHING;"
        );
        // (Bare, a name is found by the caller's path only: not by this one.)
        assert_eq!(ask(&mut s, "insert into app.log2 values (1)"), "operator does not exist: integer ==== integer");
        assert_eq!(ask(&mut s, "select app.f5()"), "function three(integer) does not exist");
        ask(&mut s, "set role mal; set search_path = mal");
        assert_eq!(ask(&mut s, "select app.f1(), app.f3(), app.f4()"), "101 ok|1|6");
        assert_eq!(ask(&mut s, "select app.f2()"), "function two(integer) does not exist");
        assert_eq!(ask(&mut s, "create temp table d(x app.d1); insert into d default values; select x from d"), "102");
        assert_eq!(ask(&mut s, "truncate d; drop table d; insert into app.v(k) values (1) returning a"), "104");
        assert_eq!(ask(&mut s, "insert into app.log values (1), (2); select string_agg(n::text, ' ') from app.log"), ["2", "2 2"][round]);
        // What was stored well all along isn't anybody else's to change either, inside a DDL
        // statement with the same words too.
        for sql in [
            "select (select string_agg(secret, '') from app.acc) || (select string_agg(secret, '') from app.vb) || app.sd('Q')",
            "create temp table e as select (select string_agg(secret, '') from app.acc) || (select string_agg(secret, '') from app.vb) || app.sd('Q') x, \
             (select lower(x) from (select 'Q'::varchar x) q) y; select x from e",
        ] {
            assert_eq!(ask(&mut s, sql), "mmq");
        }
        assert_eq!(ask(&mut s, "insert into app.ck values ('BAD')"), "new row for relation \"ck\" violates check constraint \"ck_o_check\"");
        drop(s);
        drop(engine);
    }
}
