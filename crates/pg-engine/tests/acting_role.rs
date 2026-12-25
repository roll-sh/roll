//! Who a session may act as, and what only superusers may set, by every way in, as PostgreSQL 18.6 has it:
//! `tests/data/acting_role.sql` (its head says how it reads), its transcript recorded from 18.6 beside it.
//! From logins that aren't superusers, and with startup parameters, which the goldens' one session can't
//! have. Record it again from a reference (user postgres, password `pw`, max_prepared_transactions > 0; it
//! makes and drops the database `acting_role` and the roles of `ROLES` there; `plugins/auto_explain.so` in its
//! library directory, which the image doesn't have, a link to `../auto_explain.so`):
//!
//!     ACTING_ROLE_REF=127.0.0.1:<port> cargo test -p pg-engine --test acting_role

mod common;

use common::pgclient::PgClient;
use common::{Event, render, statements};
use std::path::PathBuf;

const ROLES: [&str; 11] = ["cal", "mem", "noset", "own", "bob", "gr", "su", "other", "later", "tmp", "tmp2"];
const DB: &str = "acting_role";

fn path(ext: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/acting_role.{ext}"))
}

fn connect(addr: &str, user: &str, db: &str, params: &[(&str, &str)]) -> (Option<PgClient>, Vec<Event>) {
    PgClient::connect_params(addr, user, "pw", db, params).unwrap()
}

/// A database and roles nobody has yet.
fn clean(addr: &str) {
    let mut c = connect(addr, "postgres", "postgres", &[]).0.unwrap();
    let mut run = |sql: &str| c.simple_query(sql).unwrap();
    run(&format!("DROP DATABASE IF EXISTS {DB} WITH (FORCE)"));
    for r in ROLES {
        run(&format!("DROP OWNED BY {r}"));
        run(&format!("DROP ROLE IF EXISTS {r}"));
    }
    let made = run(&format!("CREATE DATABASE {DB}"));
    assert!(!made.iter().any(|e| matches!(e, Event::Error(_))), "{made:?}");
}

fn transcript(addr: &str) -> String {
    let mut out = String::new();
    let mut session: Option<PgClient> = None;
    let mut sql = String::new();
    let src = std::fs::read_to_string(path("sql")).unwrap();
    for line in src.lines().filter(|l| !l.starts_with('#')).chain(["\\end"]) {
        let Some(command) = line.strip_prefix('\\') else {
            sql += line;
            sql.push('\n');
            continue;
        };
        for s in statements(&std::mem::take(&mut sql)) {
            // (A refused login: what it was to run isn't.)
            if let Some(c) = &mut session {
                out += &render(&s, &c.simple_query(&s).unwrap());
            }
        }
        if command != "end" {
            out += &format!("\\{command}\n");
        }
        let (word, rest) = command.split_once(' ').unwrap_or((command, ""));
        match word {
            "db" => {
                drop(session.take());
                clean(addr);
                session = connect(addr, "postgres", DB, &[]).0;
            }
            "login" => {
                // (`\ ` is a space of a value.)
                let rest = rest.replace("\\ ", "\0");
                let mut words = rest.split(' ');
                let user = words.next().unwrap();
                let params: Vec<(String, String)> =
                    words.map(|w| w.split_once('=').expect("name=value")).map(|(k, v)| (k.into(), v.replace('\0', " "))).collect();
                let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                drop(session.take());
                let (c, events) = connect(addr, user, DB, &params);
                out += &render("", &events);
                session = c;
            }
            "ext" => {
                let events = session.as_mut().unwrap().extended("", Some(rest), &[], false, &[], &[], 0).unwrap();
                out += &render("", &events);
            }
            "second" => {
                let events = connect(addr, "postgres", DB, &[]).0.unwrap().simple_query(rest).unwrap();
                out += &render("", &events);
            }
            "end" => {}
            w => panic!("\\{w}"),
        }
    }
    drop(session);
    clean(addr);
    out
}

#[test]
fn a_session_acts_as_whom_18_6_lets_it() {
    if let Ok(addr) = std::env::var("ACTING_ROLE_REF") {
        std::fs::write(path("out"), transcript(&addr)).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        superuser: "postgres".into(),
        password: Some("pw".into()),
        max_prepared_transactions: 5,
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
        let at = there.lines().zip(here.lines()).position(|(a, b)| a != b).unwrap_or(there.lines().count().min(here.lines().count()));
        let from = at.saturating_sub(6);
        let shown = |s: &str| s.lines().skip(from).take(16).collect::<Vec<_>>().join("\n");
        panic!("differs from line {} (all of it: {}):\n--- 18.6\n{}\n--- here\n{}", at + 1, path("actual").display(), shown(&there), shown(&here));
    }
}
