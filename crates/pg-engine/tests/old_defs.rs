//! Databases of builds before names format 2, which stored definitions as text alone: opened by this
//! build, each is given what its names mean, once, and nobody's search path and nothing made since
//! decides it any more. (`catalog::old_defs`)
//!
//! `tests/data/bare_names.tar.gz`, made with `bare_names.sql`, is of a build that stored some users'
//! names bare: such a name is the one object of the name its owner can have meant, never another role's,
//! or the definition fails when it is used. `old_defs.tar.gz`, made with `old_defs.sql`, has definitions
//! of every kind and objects that would match them better: they answer as PostgreSQL 18.6's do
//! (`old_defs_use.out`, recorded there).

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
        max_prepared_transactions: 2,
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
        // have one) and so is `three`, which only mal has; `abs` is the built-in one from now on, `one` is
        // ali's although mal has one too, and so is `four`, which mal has beside it.
        let args = "select string_agg(proname || '(' || pg_get_function_arguments(oid) || ')', ' ' order by proname) from pg_proc where proname in ('f1', 'f2', 'f3', 'f4', 'f5', 'f6')";
        assert_eq!(
            ask(&mut s, args),
            "f1(x integer DEFAULT app.one(1), m app.mood DEFAULT 'ok'::app.mood) f2(x integer DEFAULT two(1) \
             /* can't be told what it means: function app.f2: \"two\" is stored without its schema, and more than one object has the name (schemas app, oth) */) f3(x integer DEFAULT abs(1)) \
             f4(x integer DEFAULT (abs('-4'::integer) + length('ab'::text))) f5(x integer DEFAULT three(1) \
             /* can't be told what it means: function app.f5: \"three\" is stored without its schema, and only another role's object has the name */) f6(x integer DEFAULT four(1))"
        );
        assert_eq!(
            ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r'"),
            "CREATE RULE r AS\n    ON INSERT TO app.log\n   WHERE (new.n OPERATOR(app.===) 11) DO INSTEAD NOTHING;"
        );
        // (pg_dump shows no warnings: what can't be told is in the dump with its object's name, and doesn't restore.)
        assert_eq!(
            ask(&mut s, "select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r2'"),
            "CREATE RULE r2 AS\n    ON INSERT TO app.log2\n   WHERE new.n ==== 11 \
             /* can't be told what it means: rule r2 on table app.log2: \"====\" is stored without its schema, and only another role's object has the name */ DO INSTEAD NOTHING;"
        );
        // What can't be told isn't guessed.
        let broken = "a definition stored by an older version can't be used, because what it means can't be told";
        assert_eq!(ask(&mut s, "insert into app.log2 values (1)"), broken);
        assert_eq!(ask(&mut s, "select app.f5()"), broken);
        ask(&mut s, "set role mal; set search_path = mal");
        assert_eq!(ask(&mut s, "select app.f1(), app.f3(), app.f4()"), "101 ok|1|6");
        assert_eq!(ask(&mut s, "select app.f2()"), broken);
        assert_eq!(ask(&mut s, "select app.f6()"), "401");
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

/// Unpack a database of `tests/data`.
fn unpack(name: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let tgz = format!("{}/tests/data/{name}.tar.gz", env!("CARGO_MANIFEST_DIR"));
    assert!(std::process::Command::new("tar").arg("xzf").arg(tgz).arg("-C").arg(dir.path()).status().unwrap().success());
    dir
}

#[test]
fn an_older_database_answers_as_when_its_definitions_were_made() {
    let dir = unpack("old_defs");
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    // A view a transaction prepared by the older build made: nothing says what its names mean, so it isn't read.
    assert_eq!(ask(&mut s, "commit prepared 'late'"), "");
    assert_eq!(ask(&mut s, "select * from app.late"), "a definition stored by an older version can't be used, because what it means can't be told");
    assert_eq!(ask(&mut s, "drop view app.late; select count(*) from pg_class where relname = 'late'"), "0");
    let recorded = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/old_defs_use.out")).unwrap();
    let mut wrong = String::new();
    for part in recorded.split("\n> ").map(|p| p.trim_start_matches("> ")) {
        let (sql, want) = part.split_once('\n').unwrap();
        let got = match s.query(sql) {
            Ok(r) => (r.last().unwrap().rows.iter())
                .map(|r| r.iter().map(|v| if let Value::Text(t) = v { t.to_string() } else { ask_one(v) }).collect::<Vec<_>>().join("|"))
                .collect::<Vec<_>>()
                .join("\n"),
            Err(e) => format!("ERROR: {}", e.message),
        };
        if got.trim_end() != want.trim_end() {
            wrong += &format!("> {sql}\n--- 18.6\n{want}\n--- roll\n{got}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // Nothing shows how definitions are kept: no catalog has a mark of the engine's own (a NUL) or a table.
    let all = "select oid::regclass::text from pg_class where relkind in ('r', 'v') and relnamespace in ('pg_catalog'::regnamespace, 'information_schema'::regnamespace) order by 1";
    let catalogs: Vec<String> = ask(&mut s, all).split(',').map(str::to_string).collect();
    assert!(catalogs.len() > 150, "{catalogs:?}");
    for c in catalogs {
        let rows = ask(&mut s, &format!("select x::text from {c} x"));
        for mark in ["\0", "\"uses\"", "\"answers\"", "Routine {"] {
            assert!(!rows.contains(mark), "{c} shows {mark:?}: {}", rows.split(',').find(|r| r.contains(mark)).unwrap());
        }
    }
}

fn ask_one(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Int8(i) => i.to_string(),
        v => format!("{v:?}"),
    }
}
