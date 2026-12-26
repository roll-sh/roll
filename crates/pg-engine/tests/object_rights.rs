//! Who may rename an object, move it to another schema, give it away, comment on it and drop it, for every
//! kind of object: `tests/data/object_rights.sql`, after its setup a command a line. Each runs in a
//! transaction of its own that is rolled back, from the logins of `LOGINS`, and what each was told is recorded
//! from PostgreSQL 18.6 beside it. Record it again from a reference (user postgres, password `pw`; it makes and
//! drops the databases `object_rights` and `reassign_rights` and the roles there):
//!
//!     OBJECT_RIGHTS_REF=127.0.0.1:<port> cargo test -p pg-engine --test object_rights -- --test-threads 1

//!
//! `reassign_rights.sql` is the same for REASSIGN OWNED, whose objects are asked for one by one: a role for each
//! kind of object, which owns nothing else. `ddl_rights.sql` is the commands that need more than the object named:
//! ALTER TABLE and CREATE TRIGGER, which go on to children (whose owners are asked, or not), another session's
//! temporary schema, what is the superuser's, and an object of another kind than the command says. (`!`: a command
//! that can't be in a transaction.)

mod common;

use common::pgclient::PgClient;
use common::{Event, statements};
use std::path::PathBuf;

struct Script {
    /// Its files in tests/data, and its database.
    name: &'static str,
    logins: &'static [&'static str],
    others: &'static [&'static str],
}

/// (`lo` has USAGE on the schemas, `cr` CREATE on them and the database besides; `ow` owns the objects; `mem`
/// is a member of `ow`, `noi` one WITH INHERIT FALSE; `so` owns the schema they are in.)
const OBJECTS: Script = Script { name: "object_rights", logins: &["lo", "cr", "ow", "mem", "noi", "so"], others: &["nw", "su"] };

/// (All but `r_out` are members of the owners. Of the new ones: `r_mem` of all, `r_lim` of `r_n1` and `r_n3`,
/// `r_nos` WITH SET FALSE, `r_noi` WITH INHERIT FALSE.)
const REASSIGN: Script = Script {
    name: "reassign_rights",
    logins: &["r_su", "r_mem", "r_lim", "r_nos", "r_noi", "r_out"],
    others: &[
        "r_n1", "r_n2", "r_n3", "r_n4", "r_so", "o_table", "o_serial", "o_type", "o_range", "o_function", "o_operator", "o_collation",
        "o_conversion", "o_dictionary", "o_configuration", "o_opfamily", "o_opclass", "o_statistics", "o_schema", "o_server", "o_fdw",
        "o_language", "o_publication", "o_puball", "o_trigger", "o_database", "o_lo", "o_nothing",
    ],
};

/// (See the file; `d_adm` is a member of pg_checkpoint, `d_x` of nothing.)
const DDL: Script = Script { name: "ddl_rights", logins: &["d_p", "d_all", "d_x", "d_adm", "d_su"], others: &["d_q"] };

fn path(s: &Script, ext: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{}.{ext}", s.name))
}

fn connect(addr: &str, user: &str, db: &str) -> PgClient {
    PgClient::connect(addr, user, "pw", db).unwrap()
}

fn clean(addr: &str, script: &Script) {
    let mut c = connect(addr, "postgres", "postgres");
    c.simple_query(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", script.name)).unwrap();
    c.simple_query("DROP DATABASE IF EXISTS db1").unwrap();
    c.simple_query("DROP DATABASE IF EXISTS db2").unwrap();
    for r in script.logins.iter().chain(script.others) {
        c.simple_query(&format!("DROP ROLE IF EXISTS {r}")).unwrap();
    }
}

/// What a command's answer comes to: its last error, or its tag.
fn outcome(events: &[Event]) -> String {
    match events.last() {
        // (A temporary schema's number is the session's.)
        Some(Event::Error(f)) => {
            let (before, after) = f.message.split_once("pg_temp_").unwrap_or((&f.message, ""));
            let named = if after.is_empty() { "" } else { "pg_temp_N" };
            format!("{} {before}{named}{}", f.code, after.trim_start_matches(|c: char| c.is_ascii_digit()))
        }
        Some(Event::Result { tag, .. }) => tag.clone(),
        e => panic!("{e:?}"),
    }
}

fn transcript(addr: &str, script: &Script) -> String {
    clean(addr, script);
    let src = std::fs::read_to_string(path(script, "sql")).unwrap();
    let (setup, commands) = src.split_once("\n-- commands\n").unwrap();
    connect(addr, "postgres", "postgres").simple_query(&format!("CREATE DATABASE {}", script.name)).unwrap();
    let mut su = connect(addr, "postgres", script.name);
    for s in statements(setup) {
        let events = su.simple_query(&s).unwrap();
        assert!(!matches!(events.last(), Some(Event::Error(_))), "{s}: {events:?}");
    }
    let mut logins: Vec<PgClient> = script.logins.iter().map(|u| connect(addr, u, script.name)).collect();
    let mut out = String::new();
    for command in commands.lines().filter(|l| !l.is_empty() && !l.starts_with("--")) {
        out += command;
        out.push('\n');
        let mut said: Vec<(String, Vec<&str>)> = Vec::new();
        for (c, name) in logins.iter_mut().zip(script.logins) {
            let what = if let Some(alone) = command.strip_prefix("! ") {
                outcome(&c.simple_query(alone).unwrap())
            } else {
                c.simple_query("BEGIN").unwrap();
                let what = outcome(&c.simple_query(command).unwrap());
                c.simple_query("ROLLBACK").unwrap();
                what
            };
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
    clean(addr, script);
    out
}

#[test]
fn objects_are_changed_by_whom_18_6_lets() {
    compare(&OBJECTS);
}

#[test]
fn owned_objects_are_reassigned_by_whom_18_6_lets() {
    compare(&REASSIGN);
}

#[test]
fn ddl_asks_for_every_table_it_changes() {
    compare(&DDL);
}

fn compare(script: &Script) {
    if let Ok(addr) = std::env::var("OBJECT_RIGHTS_REF") {
        std::fs::write(path(script, "out"), transcript(&addr, script)).unwrap();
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
    let here = transcript(&addr.to_string(), script);
    engine.shutdown();
    let there = std::fs::read_to_string(path(script, "out")).unwrap();
    if here != there {
        std::fs::write(path(script, "actual"), &here).unwrap();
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
        panic!("differs (all of it: {}):\n{}", path(script, "actual").display(), shown.join("\n"));
    }
}
