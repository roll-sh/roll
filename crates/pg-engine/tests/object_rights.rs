//! Who may rename an object, move it to another schema, give it away, comment on it and drop it, for every
//! kind of object: `tests/data/object_rights.sql`, after its setup a command a line. Each runs in a
//! transaction of its own that is rolled back, from the logins of `LOGINS`, and what each was told is recorded
//! from PostgreSQL 18.6 beside it. Record it again from a reference (user postgres, password `pw`; it makes and
//! drops the database `object_rights` and the roles there):
//!
//!     OBJECT_RIGHTS_REF=127.0.0.1:<port> cargo test -p pg-engine --test object_rights

mod common;

use common::pgclient::PgClient;
use common::{Event, statements};
use std::path::PathBuf;

/// (`lo` has USAGE on the schemas, `cr` CREATE on them and the database besides; `ow` owns the objects; `mem`
/// is a member of `ow`, `noi` one WITH INHERIT FALSE; `so` owns the schema they are in.)
const LOGINS: [&str; 6] = ["lo", "cr", "ow", "mem", "noi", "so"];
const DB: &str = "object_rights";

fn path(ext: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/object_rights.{ext}"))
}

fn connect(addr: &str, user: &str, db: &str) -> PgClient {
    PgClient::connect(addr, user, "pw", db).unwrap()
}

fn clean(addr: &str) {
    let mut c = connect(addr, "postgres", "postgres");
    c.simple_query(&format!("DROP DATABASE IF EXISTS {DB} WITH (FORCE)")).unwrap();
    c.simple_query("DROP DATABASE IF EXISTS db1").unwrap();
    for r in LOGINS.iter().chain(&["nw", "su"]) {
        c.simple_query(&format!("DROP ROLE IF EXISTS {r}")).unwrap();
    }
}

/// What a command's answer comes to: its last error, or its tag.
fn outcome(events: &[Event]) -> String {
    match events.last() {
        Some(Event::Error(f)) => format!("{} {}", f.code, f.message),
        Some(Event::Result { tag, .. }) => tag.clone(),
        e => panic!("{e:?}"),
    }
}

fn transcript(addr: &str) -> String {
    clean(addr);
    let src = std::fs::read_to_string(path("sql")).unwrap();
    let (setup, commands) = src.split_once("\n-- commands\n").unwrap();
    connect(addr, "postgres", "postgres").simple_query(&format!("CREATE DATABASE {DB}")).unwrap();
    let mut su = connect(addr, "postgres", DB);
    for s in statements(setup) {
        let events = su.simple_query(&s).unwrap();
        assert!(!matches!(events.last(), Some(Event::Error(_))), "{s}: {events:?}");
    }
    let mut logins: Vec<PgClient> = LOGINS.iter().map(|u| connect(addr, u, DB)).collect();
    let mut out = String::new();
    for command in commands.lines().filter(|l| !l.is_empty() && !l.starts_with("--")) {
        out += command;
        out.push('\n');
        let mut said: Vec<(String, Vec<&str>)> = Vec::new();
        for (c, name) in logins.iter_mut().zip(LOGINS) {
            c.simple_query("BEGIN").unwrap();
            let what = outcome(&c.simple_query(command).unwrap());
            c.simple_query("ROLLBACK").unwrap();
            match said.iter_mut().find(|s| s.0 == what) {
                Some(s) => s.1.push(name),
                None => said.push((what, vec![name])),
            }
        }
        for (what, who) in said {
            out += &format!("    {}: {what}\n", who.join(" "));
        }
    }
    drop((su, logins));
    clean(addr);
    out
}

#[test]
fn objects_are_changed_by_whom_18_6_lets() {
    if let Ok(addr) = std::env::var("OBJECT_RIGHTS_REF") {
        std::fs::write(path("out"), transcript(&addr)).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        superuser: "postgres".into(),
        password: Some("pw".into()),
        ..Default::default()
    })
    .unwrap();
    let auth = pg_engine::server::AuthMethod::ScramSha256;
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap();
    let here = transcript(&addr.to_string());
    engine.shutdown();
    let there = std::fs::read_to_string(path("out")).unwrap();
    if here != there {
        std::fs::write(path("actual"), &here).unwrap();
        let mut command = "";
        let mut shown = Vec::new();
        for (a, b) in there.lines().zip(here.lines()) {
            if !a.starts_with(' ') {
                command = a;
            }
            if a != b && shown.len() < 40 {
                shown.push(format!("{command}\n  18.6 {a}\n  here {b}"));
            }
        }
        panic!("differs (all of it: {}):\n{}", path("actual").display(), shown.join("\n"));
    }
}
