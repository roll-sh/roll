//! What a session leaves in its temporary schema: nothing, and no other session ever finds it there.

mod common;
use common::{engine_query, render, statements};
use pg_engine::{
    engine::{Engine, EngineOptions},
    session::Session,
};
use std::sync::Arc;
use std::time::Duration;

fn open(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        password: None,
        ..EngineOptions::default()
    })
    .unwrap()
}

/// Everything the statements answered.
fn ask(s: &mut Session, sql: &str) -> String {
    statements(sql).iter().map(|q| render(q, &engine_query(s, q))).collect()
}

fn run(s: &mut Session, sql: &str) {
    let out = ask(s, sql);
    assert!(!out.contains("ERROR"), "{out}");
}

/// The rows of one query of one column.
fn column(s: &mut Session, sql: &str) -> Vec<String> {
    let out = ask(s, sql);
    assert!(!out.contains("ERROR"), "{out}");
    let shown = |l: &&str| !l.is_empty() && !l.starts_with("> ") && !l.starts_with("-- ");
    out.lines().filter(shown).skip(1).map(str::to_owned).collect()
}

const LEFT: &str = "SELECT o.kind || ' ' || o.name FROM pg_namespace n JOIN (\
     SELECT relnamespace AS ns, 'rel' AS kind, relname::text AS name FROM pg_class \
     UNION ALL SELECT typnamespace, 'type', typname::text FROM pg_type \
     UNION ALL SELECT pronamespace, 'proc', proname::text FROM pg_proc \
     UNION ALL SELECT oprnamespace, 'operator', oprname::text FROM pg_operator \
     UNION ALL SELECT collnamespace, 'collation', collname::text FROM pg_collation \
     UNION ALL SELECT connamespace, 'conversion', conname::text FROM pg_conversion \
     UNION ALL SELECT dictnamespace, 'dictionary', dictname::text FROM pg_ts_dict \
     UNION ALL SELECT cfgnamespace, 'configuration', cfgname::text FROM pg_ts_config \
     UNION ALL SELECT stxnamespace, 'statistics', stxname::text FROM pg_statistic_ext \
     UNION ALL SELECT opfnamespace, 'family', opfname::text FROM pg_opfamily) o \
     ON o.ns = n.oid WHERE n.nspname LIKE 'pg_temp_%' OR n.nspname LIKE 'pg_toast_temp_%' ORDER BY 1";

/// One object of each kind alone goes as its session ends: a session with nothing but types, or an
/// operator, left them, and a later one in its slot found them under its own names.
#[test]
fn every_kind_of_temporary_object_goes_with_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut watch = e.connect(1, "postgres", "postgres", "t").unwrap();
    for sql in [
        "CREATE TEMP TABLE t (a serial PRIMARY KEY, b text); INSERT INTO t (b) VALUES ('x')",
        "CREATE TEMP TABLE p (a int) PARTITION BY LIST (a); CREATE TEMP TABLE p1 PARTITION OF p FOR VALUES IN (1); CREATE TEMP TABLE i (a int); CREATE TEMP TABLE c () INHERITS (i)",
        "CREATE TEMP VIEW v AS SELECT 1 AS a",
        "CREATE TEMP SEQUENCE s",
        "CREATE TYPE pg_temp.e AS ENUM ('a')",
        "CREATE TYPE pg_temp.c AS (a int)",
        "CREATE TYPE pg_temp.r AS RANGE (subtype = float8)",
        "CREATE TYPE pg_temp.shell",
        "CREATE DOMAIN pg_temp.d AS int CHECK (value > 0)",
        "CREATE FUNCTION pg_temp.f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "CREATE PROCEDURE pg_temp.pr() LANGUAGE sql AS 'SELECT 1'",
        "CREATE AGGREGATE pg_temp.agg (int) (sfunc = int4pl, stype = int)",
        "CREATE OPERATOR pg_temp.<+> (leftarg = int, rightarg = int, function = int4pl)",
        "CREATE OPERATOR FAMILY pg_temp.fam USING btree",
        "CREATE COLLATION pg_temp.co (provider = builtin, locale = 'C')",
        "CREATE TEXT SEARCH DICTIONARY pg_temp.dict (template = simple)",
        "CREATE TEXT SEARCH CONFIGURATION pg_temp.conf (copy = simple)",
        "CREATE TEMP TABLE st (a int, b int); CREATE STATISTICS pg_temp.stat ON a, b FROM st",
        "CREATE TYPE pg_temp.e AS ENUM ('a'); CREATE TABLE public.uses (a int); ALTER TABLE public.uses ADD b pg_temp.e; CREATE TEMP TABLE t2 (x pg_temp.e)",
    ] {
        let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut s, sql);
        assert!(!column(&mut watch, LEFT).is_empty(), "{sql}");
        drop(s);
        assert_eq!(column(&mut watch, LEFT), Vec::<String>::new(), "{sql}");
    }
    // (What depended on them outside went along: a column, not its table.)
    assert_eq!(column(&mut watch, "SELECT attname FROM pg_attribute WHERE attrelid = 'public.uses'::regclass AND attnum > 0 AND NOT attisdropped"), ["a"]);
}

/// Whatever would refuse a DROP statement doesn't keep a temporary table's rows: a later session of
/// the role read them, in its own temporary schema.
#[test]
fn nothing_of_a_sessions_settings_keeps_its_temporary_rows() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut admin = e.connect(1, "postgres", "postgres", "t").unwrap();
    run(
        &mut admin,
        "CREATE FUNCTION no() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN RAISE 'no drops'; END $$; CREATE EVENT TRIGGER no ON sql_drop EXECUTE FUNCTION no(); CREATE ROLE app LOGIN",
    );
    for (name, value) in [("default_transaction_read_only", "on"), ("default_transaction_isolation", "serializable"), ("statement_timeout", "1"), ("lock_timeout", "1"), ("transaction_timeout", "1")] {
        run(&mut admin, &format!("ALTER ROLE app SET {name} = '{value}'"));
        let mut s = e.connect(2, "postgres", "app", "t").unwrap();
        ask(&mut s, "SET transaction_timeout = 0; SET statement_timeout = 0");
        run(&mut s, "BEGIN READ WRITE; CREATE TEMP TABLE secret (a text); INSERT INTO secret VALUES ('row'); COMMIT");
        run(&mut s, "RESET transaction_timeout; RESET statement_timeout");
        drop(s);
        assert_eq!(column(&mut admin, LEFT), Vec::<String>::new(), "{name}");
        run(&mut admin, &format!("ALTER ROLE app RESET {name}"));
    }
}

/// The session's end waits for whoever reads its table, whatever its role's lock_timeout is and though it was
/// terminated. Nobody's login waits with it.
#[test]
fn a_lock_on_a_temporary_table_is_waited_for() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut admin = e.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut admin, "CREATE ROLE app LOGIN; ALTER ROLE app SET lock_timeout = 1");
    let ((made, is_made), (go, end)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel::<()>());
    let theirs = e.clone();
    let session = move || {
        let mut s = theirs.connect(2, "postgres", "app", "t").unwrap();
        run(&mut s, "CREATE TEMP TABLE secret (a text)");
        made.send(column(&mut s, "SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()").remove(0)).unwrap();
        end.recv().unwrap();
        // (What pg_terminate_backend sets.)
        s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    };
    let ended = std::thread::Builder::new().stack_size(64 << 20).spawn(session).unwrap();
    let schema = is_made.recv().unwrap();
    run(&mut admin, &format!("BEGIN; SELECT count(*) FROM {schema}.secret"));
    go.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let before = std::time::Instant::now();
    drop(e.connect(3, "postgres", "app", "t").unwrap());
    assert!(before.elapsed() < Duration::from_secs(2), "a login took {:?}", before.elapsed());
    assert!(!ended.is_finished());
    run(&mut admin, "COMMIT");
    ended.join().unwrap();
    assert_eq!(column(&mut admin, LEFT), Vec::<String>::new());
}

/// ON COMMIT DELETE ROWS and DROP are the server's doing, not statements of the transaction that ends:
/// a read-only one failed at its COMMIT, every one of the session's once it had such a table.
#[test]
fn a_read_only_transaction_ends_beside_on_commit_tables() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    run(
        &mut s,
        "CREATE FUNCTION no() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN RAISE 'no drops'; END $$; CREATE EVENT TRIGGER no ON sql_drop EXECUTE FUNCTION no()",
    );
    run(&mut s, "CREATE TEMP TABLE emptied (a int) ON COMMIT DELETE ROWS; BEGIN READ ONLY; SELECT 1; COMMIT; BEGIN READ ONLY; INSERT INTO emptied VALUES (1); COMMIT");
    run(&mut s, "BEGIN; CREATE TEMP TABLE dropped (a int) ON COMMIT DROP; CREATE TEMP VIEW on_it AS SELECT * FROM dropped; SET TRANSACTION READ ONLY; COMMIT");
    assert_eq!(column(&mut s, "SELECT count(*) || ' ' || (to_regclass('dropped') IS NULL AND to_regclass('on_it') IS NULL) FROM emptied"), ["0 true"]);
    // (The transaction's own statements are as read-only as before.)
    assert!(ask(&mut s, "BEGIN READ ONLY; CREATE TABLE t (a int)").contains("25006"));
}

/// A server that stopped at once leaves its sessions' temporary objects. The first session in such
/// a slot removes them; while they are locked, another slot is taken: no session has them as its own.
#[test]
fn a_crashed_servers_temporary_objects_are_nobodys() {
    let dir = tempfile::tempdir().unwrap();
    let crashed = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let slot = {
        // (Not the first slot: that is the reader's below.)
        let _first = e.connect(1, "postgres", "postgres", "t").unwrap();
        let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TEMP TABLE secret (a text); INSERT INTO secret VALUES ('row'); CREATE TYPE pg_temp.e AS ENUM ('a'); CHECKPOINT");
        let slot = column(&mut s, "SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()").remove(0);
        copy_dir(dir.path(), crashed.path());
        slot
    };
    drop(e);
    let e = open(crashed.path());
    // (Sessions come until each slot was had twice; the one that reads the table is of another slot.)
    let find = |e: &Arc<Engine>, pid: i32| {
        let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
        for name in ["secret", "pg_temp.secret"] {
            let seen = ask(&mut s, &format!("SELECT a FROM {name}"));
            if !seen.contains("42P01") {
                let slot = ask(&mut s, "SELECT virtualtransaction FROM pg_locks WHERE pid = pg_backend_pid() LIMIT 1; SHOW search_path; SELECT current_schemas(true); SELECT tableoid::regclass, c.relnamespace::regnamespace FROM secret, pg_class c WHERE c.oid = secret.tableoid");
                panic!("session {pid}: {seen}{slot}{}", ask(&mut s, LEFT));
            }
        }
        s
    };
    let mut reader = find(&e, 1);
    run(&mut reader, &format!("BEGIN; SELECT count(*) FROM {slot}.secret"));
    for pid in 2..230 {
        let mut s = find(&e, pid);
        if pid % 40 == 0 {
            run(&mut s, "CREATE TEMP TABLE secret (b int); SELECT b FROM secret; CREATE TYPE pg_temp.e AS ENUM ('b')");
        }
    }
    assert!(column(&mut reader, LEFT).contains(&"rel secret".to_string()));
    run(&mut reader, "COMMIT");
    for pid in 230..460 {
        drop(find(&e, pid));
    }
    assert_eq!(column(&mut reader, LEFT), Vec::<String>::new());
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for f in std::fs::read_dir(from).unwrap() {
        let f = f.unwrap();
        if f.file_type().unwrap().is_dir() {
            copy_dir(&f.path(), &to.join(f.file_name()));
        } else {
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }
}
