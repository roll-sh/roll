//! Locales and collations across databases: CREATE DATABASE's locale options and errors,
//! each provider's database default (case mapping, ordering, regular expression classes,
//! text search), pg_database's locale columns, collation versions and the connection-time
//! version check. Every `tests/locale/<name>.sql` runs over the wire statement by statement;
//! a `\c <db>` line connects to another database (reporting the connection's notices, or
//! the error refusing it). The output must match `<name>.out`, recorded from PostgreSQL 18.6
//! initialised as the reference is (`--locale=C --encoding=UTF8`):
//!
//!     LOCALE_RECORD=<reference host:port> cargo test -p pg-engine --test locale
//!
//! (user `postgres`, password from LOCALE_PASSWORD or `pw`; LOCALE_FILTER=<substring> runs a
//! subset). The engine side is a new cluster with initdb's defaults. A file's databases
//! are named `locale_*`; the harness drops them before and after each file, on both sides.
//! Mismatches are written to `<name>.actual`.

mod common;

use common::pgclient::PgClient;
use common::{Event, render, statements};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn files() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/locale");
    let filter = std::env::var("LOCALE_FILTER").ok();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .filter(|p| {
            filter
                .as_deref()
                .is_none_or(|f| p.file_stem().unwrap().to_string_lossy().contains(f))
        })
        .collect();
    files.sort();
    files
}

/// A file's text with each `\i <name>` line replaced by `tests/locale/<name>.inc`.
fn source(path: &Path) -> String {
    let src = std::fs::read_to_string(path).unwrap();
    let mut out = String::new();
    for line in src.lines() {
        match line.strip_prefix("\\i ") {
            Some(name) => out.push_str(
                &std::fs::read_to_string(path.with_file_name(format!("{}.inc", name.trim())))
                    .unwrap(),
            ),
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Drop the `locale_*` databases (what a file made).
fn cleanup(addr: &str, password: &str) {
    let mut c = PgClient::connect(addr, "postgres", password, "postgres").expect("connect");
    let ev = c
        .simple_query("SELECT datname FROM pg_database WHERE datname LIKE 'locale\\_%'")
        .unwrap();
    for e in ev {
        if let Event::Result { rows, .. } = e {
            for r in rows {
                let name = r[0].clone().unwrap_or_default();
                let _ = c.simple_query(&format!("DROP DATABASE \"{name}\" WITH (FORCE)"));
            }
        }
    }
}

/// Run `src` against the server at `addr`: its statements, and `\c` lines as connections.
fn run(addr: &str, password: &str, src: &str) -> String {
    cleanup(addr, password);
    let mut out = String::new();
    let mut client = Some(PgClient::connect(addr, "postgres", password, "postgres").unwrap());
    let mut chunk = String::new();
    let flush = |chunk: &mut String, client: &mut Option<PgClient>, out: &mut String| {
        for s in statements(chunk) {
            let ev = match client.as_mut() {
                Some(c) => c.simple_query(&s).unwrap(),
                None => Vec::new(),
            };
            out.push_str(&render(&s, &ev));
        }
        chunk.clear();
    };
    for line in src.lines() {
        if let Some(db) = line.strip_prefix("\\c ") {
            flush(&mut chunk, &mut client, &mut out);
            let (c, ev) =
                PgClient::connect_events(addr, "postgres", password, db.trim()).unwrap();
            let mut shown = render(line, &ev);
            if c.is_none() {
                let _ = writeln!(shown, "(not connected)");
            }
            out.push_str(&shown);
            client = c;
        } else {
            chunk.push_str(line);
            chunk.push('\n');
        }
    }
    flush(&mut chunk, &mut client, &mut out);
    drop(client);
    cleanup(addr, password);
    out
}

#[test]
fn locale() {
    let files = files();
    if let Ok(addr) = std::env::var("LOCALE_RECORD") {
        let pw = std::env::var("LOCALE_PASSWORD").unwrap_or_else(|_| "pw".into());
        for f in &files {
            let out = run(&addr, &pw, &source(f));
            std::fs::write(f.with_extension("out"), out).unwrap();
            eprintln!("recorded {}", f.display());
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let opts = pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        cache_bytes: 8 << 20,
        memtable_bytes: 2 << 20,
        sync: false,
        idle_close: std::time::Duration::from_millis(200),
        password: Some("pw".into()),
        ..Default::default()
    };
    let engine = pg_engine::engine::Engine::open(opts).unwrap();
    let server = pg_engine::server::ServerOptions {
        auth: pg_engine::server::AuthMethod::ScramSha256,
    };
    let listen = format!("{}:0", std::net::Ipv4Addr::LOCALHOST);
    let addr = pg_engine::server::spawn(engine.clone(), &listen, server)
        .unwrap()
        .to_string();
    let mut failures = Vec::new();
    for f in &files {
        let expected = std::fs::read_to_string(f.with_extension("out"))
            .unwrap_or_else(|_| panic!("{}: no expected output (record it)", f.display()));
        let actual = run(&addr, "pw", &source(f));
        let actual_path = f.with_extension("actual");
        if actual == expected {
            let _ = std::fs::remove_file(&actual_path);
        } else {
            std::fs::write(&actual_path, &actual).unwrap();
            let line = expected
                .lines()
                .zip(actual.lines())
                .position(|(a, b)| a != b)
                .unwrap_or(expected.lines().count().min(actual.lines().count()));
            failures.push(format!("{} (first difference at line {})", f.display(), line + 1));
        }
    }
    engine.shutdown();
    assert!(failures.is_empty(), "locale files differ:\n{}", failures.join("\n"));
}

/// Nobody can connect to a database whose default collation doesn't open (an ICU that no longer takes its
/// rules), but which roles its objects refer to can be read, as in pg_shdepend: DROP ROLE goes by it.
#[test]
fn a_role_and_a_database_that_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        let opts = pg_engine::engine::EngineOptions { data_dir: dir.path().to_path_buf(), sync: false, password: Some("pw".into()), ..Default::default() };
        let engine = pg_engine::engine::Engine::open(opts).unwrap();
        let server = pg_engine::server::ServerOptions { auth: pg_engine::server::AuthMethod::ScramSha256 };
        let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", server).unwrap().to_string();
        (engine, addr)
    };
    let ask = |addr: &str, db: &str, src: &str| {
        let mut c = PgClient::connect(addr, "postgres", "pw", db).unwrap();
        let mut out = String::new();
        for s in statements(src) {
            for e in c.simple_query(&s).unwrap() {
                match e {
                    Event::Result { rows, tag, .. } if rows.is_empty() => out += &format!("{tag}; "),
                    Event::Result { rows, .. } => out += &format!("{rows:?}; "),
                    Event::Error(e) => out += &format!("{} {}; ", e.code, e.detail.unwrap_or(e.message)),
                    _ => {}
                }
            }
        }
        out
    };
    let (engine, addr) = start();
    ask(
        &addr,
        "postgres",
        "CREATE ROLE owner_r; CREATE ROLE acl_r; CREATE ROLE lo_r; CREATE ROLE free_r;
         CREATE DATABASE locale_x LOCALE_PROVIDER icu ICU_LOCALE 'en' TEMPLATE template0;",
    );
    ask(
        &addr,
        "locale_x",
        "CREATE TABLE t(a text PRIMARY KEY); ALTER TABLE t OWNER TO owner_r; CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1';
         GRANT EXECUTE ON FUNCTION f() TO acl_r; SELECT lo_create(77); ALTER LARGE OBJECT 77 OWNER TO lo_r;",
    );
    engine.shutdown();
    let registry = dir.path().join("databases.json");
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    let db = json["databases"].as_array_mut().unwrap().iter_mut().find(|d| d["name"] == "locale_x").unwrap();
    db["locale"]["icu_rules"] = "garbage &&".into();
    std::fs::write(&registry, serde_json::to_vec(&json).unwrap()).unwrap();

    let (engine, addr) = start();
    assert!(PgClient::connect_events(&addr, "postgres", "pw", "locale_x").unwrap().0.is_none(), "it opens");
    let one = "2BP01 1 object in database locale_x; ";
    assert_eq!(ask(&addr, "postgres", "DROP ROLE owner_r; DROP ROLE acl_r; DROP ROLE lo_r; DROP ROLE free_r;"), [one, one, one, "DROP ROLE; "].concat());
    let seen = "SELECT refobjid::regrole, deptype FROM pg_shdepend WHERE dbid = (SELECT oid FROM pg_database WHERE datname = 'locale_x') ORDER BY refobjid::regrole::text;";
    assert_eq!(ask(&addr, "postgres", seen), "[[Some(\"acl_r\"), Some(\"a\")], [Some(\"lo_r\"), Some(\"o\")], [Some(\"owner_r\"), Some(\"o\")]]; ");
    let all = "DROP DATABASE locale_x; DROP ROLE owner_r; DROP ROLE acl_r; DROP ROLE lo_r;";
    assert_eq!(ask(&addr, "postgres", all), "DROP DATABASE; DROP ROLE; DROP ROLE; DROP ROLE; ");
    engine.shutdown();
}
