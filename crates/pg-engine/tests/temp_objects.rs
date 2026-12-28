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

/// The test fails because of what `s` said. (It isn't ended: that would wait for the locks the test has.)
fn give_up(s: Session, why: String) -> ! {
    std::mem::forget(s);
    panic!("{why}");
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

/// The session's end waits for whoever has a lock on its table, whatever its role's lock_timeout is.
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
    };
    let ended = std::thread::Builder::new().stack_size(64 << 20).spawn(session).unwrap();
    let schema = is_made.recv().unwrap();
    run(&mut admin, &format!("BEGIN; LOCK TABLE {schema}.secret IN ACCESS SHARE MODE"));
    go.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(400));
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
        run(&mut s, "CREATE TEMP TABLE secret (a text); INSERT INTO secret VALUES ('row'); CREATE TYPE pg_temp.e AS ENUM ('a')");
        run(&mut s, &format!("{MEMBERS}; ALTER EXTENSION hstore ADD TYPE pg_temp.secret; ALTER EXTENSION hstore ADD TYPE pg_temp.e; CHECKPOINT"));
        let slot = column(&mut s, "SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()").remove(0);
        copy_dir(dir.path(), crashed.path());
        slot
    };
    drop(e);
    let e = open(crashed.path());
    // (Sessions come until each slot was had twice; the one that locks the table is of another slot.)
    let find = |e: &Arc<Engine>, pid: i32| {
        let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
        for name in ["secret", "pg_temp.secret"] {
            let seen = ask(&mut s, &format!("SELECT a FROM {name}"));
            if !seen.contains("42P01") {
                let slot = ask(&mut s, "SELECT virtualtransaction FROM pg_locks WHERE pid = pg_backend_pid() LIMIT 1; SHOW search_path; SELECT current_schemas(true); SELECT tableoid::regclass, c.relnamespace::regnamespace FROM secret, pg_class c WHERE c.oid = secret.tableoid");
                let left = ask(&mut s, LEFT);
                give_up(s, format!("session {pid}: {seen}{slot}{left}"));
            }
        }
        s
    };
    let mut reader = find(&e, 1);
    run(&mut reader, &format!("BEGIN; LOCK TABLE {slot}.secret IN ACCESS SHARE MODE"));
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
    assert_eq!(column(&mut reader, KEPT), ["hstore a,h 1"]);
}

/// An extension with a type in everybody's table, and a table whose row type is its member.
const MEMBERS: &str = "CREATE EXTENSION hstore; CREATE TABLE keep (a int, h hstore); INSERT INTO keep VALUES (1, 'x=>1'); \
     CREATE TABLE other (a int); ALTER EXTENSION hstore ADD TYPE other";
const KEPT: &str = "SELECT (SELECT string_agg(extname, ',') FROM pg_extension WHERE extname = 'hstore') || ' ' || \
     (SELECT string_agg(attname, ',' ORDER BY attnum) FROM pg_attribute WHERE attrelid = 'keep'::regclass AND attnum > 0 AND NOT attisdropped) || ' ' || \
     (SELECT count(*) FROM keep k WHERE k::text LIKE '(1,%1%')";

/// No event trigger runs for the server's own cleanup: a superuser's that drops a table took its extension along, and the
/// columns of the extension's types, as some session ended.
#[test]
fn an_event_trigger_drops_nothing_as_a_session_ends() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, MEMBERS);
    run(&mut s, "CREATE FUNCTION tidy() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN IF to_regclass('public.other') IS NOT NULL THEN DROP TABLE public.other CASCADE; END IF; END $$; \
         CREATE EVENT TRIGGER tidy ON sql_drop EXECUTE FUNCTION tidy()");
    for (pid, end) in [(2, "SELECT 1"), (3, "DISCARD TEMP"), (4, "DISCARD ALL")] {
        let mut t = e.connect(pid, "postgres", "postgres", "t").unwrap();
        run(&mut t, "CREATE TEMP TABLE tt (a int); CREATE TYPE pg_temp.e AS ENUM ('a')");
        run(&mut t, end);
        drop(t);
        assert_eq!(column(&mut s, KEPT), ["hstore a,h 1"], "{end}");
        assert_eq!(column(&mut s, LEFT), Vec::<String>::new(), "{end}");
    }
}

/// Nothing of a terminated session whose client can't be sent to is committed (`exec::client_end`), but the server's removal of its
/// temporary objects is, also when the connection's thread is left with that still known.
#[test]
fn a_clients_end_does_not_keep_its_sessions_temporary_objects() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    let mut t = e.connect(2, "postgres", "postgres", "t").unwrap();
    run(&mut t, "CREATE TEMP TABLE tt (a int); CREATE TYPE pg_temp.e AS ENUM ('a')");
    let error = || pg_engine::error::Error::new("57P01", "terminating connection due to administrator command").fatal();
    pg_engine::exec::set_client_end(Some(Box::new(move || Some(pg_engine::exec::ClientEnd { error: error(), unsent: true }))));
    drop(t);
    assert!(pg_engine::exec::client_end().is_some());
    pg_engine::exec::set_client_end(None);
    assert_eq!(column(&mut s, LEFT), Vec::<String>::new());
}

/// What a killed server left, with a prepared transaction's lock on it: the database's last session tries to remove it, and
/// doesn't wait for the lock, which may stay for days.
#[test]
fn the_last_sessions_end_does_not_wait_for_what_others_left() {
    let dir = tempfile::tempdir().unwrap();
    let crashed = tempfile::tempdir().unwrap();
    let open = |dir: &std::path::Path| {
        Engine::open(EngineOptions { data_dir: dir.to_path_buf(), sync: false, max_prepared_transactions: 5, ..EngineOptions::default() }).unwrap()
    };
    let e = open(dir.path());
    {
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TYPE pg_temp.y AS ENUM ('a'); CREATE TABLE shop (a int, b pg_temp.y); CREATE TEMP TABLE free (a int)");
        let mut other = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut other, "BEGIN; SELECT a FROM shop; PREPARE TRANSACTION 'p'; CHECKPOINT");
        copy_dir(dir.path(), crashed.path());
        run(&mut other, "ROLLBACK PREPARED 'p'");
    }
    drop(e);
    let e = open(crashed.path());
    let (tell, told) = std::sync::mpsc::channel();
    let engine = e.clone();
    std::thread::spawn(move || {
        drop(engine.connect(1, "postgres", "postgres", "t").unwrap());
        tell.send(())
    });
    told.recv_timeout(Duration::from_secs(20)).expect("the session's end waits for the prepared transaction");
    let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
    assert!(column(&mut s, LEFT).contains(&"type y".to_string()));
    run(&mut s, "ROLLBACK PREPARED 'p'");
    drop(s);
    let mut s = e.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(column(&mut s, LEFT), Vec::<String>::new());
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

/// A schema counts as empty for the catalog it was seen in only: what a superuser makes by its name between two sessions of the
/// slot isn't the later one's. And a session that got another slot is in that one alone (pg_locks has its transactions).
#[test]
fn a_slot_is_looked_at_again_after_any_ddl_and_a_refused_one_is_let_go() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let mut admin = e.connect(1, "postgres", "postgres", "t").unwrap();
    let schema = {
        let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TEMP TABLE mine (a int)");
        column(&mut s, "SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()").remove(0)
    };
    run(&mut admin, &format!("CREATE FUNCTION {schema}.f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE TYPE {schema}.planted AS ENUM ('a')"));
    // (Somebody's lock on one of them: not removed, so that slot is nobody's.)
    run(&mut admin, &format!("BEGIN; DROP TYPE {schema}.planted"));
    let look = |mut s: Session, pid: i32| {
        // (`pg_temp` is there once the session has made something in it.)
        run(&mut s, "CREATE TEMP TABLE own (a int)");
        for (sql, code) in [("SELECT pg_temp.f()", "42883"), ("SELECT 'a'::pg_temp.planted", "42704")] {
            let said = ask(&mut s, sql);
            if !said.contains(code) {
                give_up(s, format!("session {pid}: {said}"));
            }
        }
    };
    let slots = "SELECT count(DISTINCT virtualtransaction) FROM pg_locks WHERE pid = pg_backend_pid()";
    for pid in 2..230 {
        let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
        let had = column(&mut s, slots);
        if had != ["1"] {
            give_up(s, format!("session {pid} is in {had:?} slots"));
        }
        look(s, pid);
    }
    run(&mut admin, "ROLLBACK");
    for pid in 230..460 {
        look(e.connect(pid, "postgres", "postgres", "t").unwrap(), pid);
    }
    assert_eq!(column(&mut admin, LEFT), Vec::<String>::new());
}

/// Sessions come and go, each often the database's last: none loses what it has just made to another one's end. (How that
/// goes when they meet: `session::temp::tests`.)
#[test]
fn the_last_sessions_end_takes_nothing_of_one_that_begins() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let until = std::time::Instant::now() + Duration::from_secs(4);
    let threads: Vec<_> = (0..3)
        .map(|t| {
            let e = e.clone();
            let work = move || {
                let mut n = 0;
                while std::time::Instant::now() < until {
                    n += 1;
                    let mut s = e.connect(1 + t * 100_000 + n, "postgres", "postgres", "t").unwrap();
                    assert!(ask(&mut s, "SELECT * FROM x").contains("42P01"));
                    run(&mut s, "CREATE TEMP TABLE x (a int); INSERT INTO x VALUES (1); CREATE TYPE pg_temp.ty AS ENUM ('a')");
                    std::thread::sleep(Duration::from_millis(n as u64 % 4));
                    assert_eq!(column(&mut s, "SELECT count(*) || ' ' || min('a'::pg_temp.ty) FROM x"), ["1 a"], "thread {t}, session {n}");
                }
                n
            };
            std::thread::Builder::new().stack_size(64 << 20).spawn(work).unwrap()
        })
        .collect();
    assert!(threads.into_iter().map(|t| t.join().unwrap()).sum::<i32>() > 30);
    let mut s = e.connect(9_999_999, "postgres", "postgres", "t").unwrap();
    assert_eq!(column(&mut s, LEFT), Vec::<String>::new());
}

/// What 18.6 lets a superuser do with another session's temporary relations: drop, lock and rename them and look at their
/// definitions, but not read or change them, nor make anything of its own depend on their rows.
#[test]
fn another_sessions_temporary_tables_are_not_read_or_changed() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let (mut s, mut other) = (e.connect(1, "postgres", "postgres", "t").unwrap(), e.connect(2, "postgres", "postgres", "t").unwrap());
    run(
        &mut s,
        "CREATE TABLE par (i int); INSERT INTO par VALUES (0); CREATE FUNCTION same(int) RETURNS int LANGUAGE sql STABLE AS 'SELECT $1'; CREATE TABLE plain (i int); \
         CREATE TEMP TABLE mine (i int); INSERT INTO mine VALUES (5); CREATE TEMP TABLE mypart (i int) PARTITION BY RANGE (i)",
    );
    run(
        &mut other,
        "CREATE TEMP TABLE rows (i int PRIMARY KEY); INSERT INTO rows VALUES (1), (2); CREATE INDEX rows_i ON rows (i); \
         CREATE TEMP TABLE none (i int); CREATE TEMP TABLE kid () INHERITS (par); INSERT INTO kid VALUES (1); \
         CREATE TEMP SEQUENCE sq; SELECT nextval('sq'); CREATE TEMP VIEW v AS SELECT i FROM rows; CREATE TEMP VIEW guarded WITH (security_barrier) AS SELECT i FROM rows; \
         CREATE TEMP TABLE parted (i int) PARTITION BY RANGE (i); CREATE TYPE pg_temp.co AS (i int); \
         CREATE TEMP TABLE pp (i int) PARTITION BY RANGE (i); CREATE TEMP TABLE pp1 PARTITION OF pp FOR VALUES FROM (0) TO (9); INSERT INTO pp VALUES (1)",
    );
    let schema = column(&mut other, "SELECT nspname FROM pg_namespace WHERE oid = pg_my_temp_schema()").remove(0);
    let refused: [(&str, &[&str]); 14] = [
        (
            "0A000: cannot access temporary tables of other sessions",
            &[
                "SELECT * FROM T.rows",
                "SELECT i FROM T.rows WHERE i = 1",
                "SELECT * FROM T.none",
                "SELECT * FROM T.v",
                "SELECT (SELECT count(*) FROM T.rows)",
                "SELECT * FROM par LEFT JOIN T.none USING (i)",
                "SELECT * FROM T.rows WHERE false",
                "SELECT * FROM T.v WHERE false",
                "SELECT * FROM T.guarded",
                "SELECT * FROM T.guarded LIMIT 0",
                "SELECT * FROM (SELECT * FROM T.none UNION ALL SELECT 1) u LIMIT 1",
                "SELECT i FROM par WHERE i = 9 OR EXISTS (SELECT FROM T.none)",
                "SELECT CASE i WHEN 9 THEN 0 ELSE (SELECT i FROM T.none) END FROM par",
                "SELECT count(*) FROM T.none",
                "SELECT * FROM T.none WHERE i = 1",
                "SELECT * FROM T.none WHERE i = 1 AND now() > '2000-01-01'",
                "SELECT max(i) FROM T.none",
                "SELECT par.i, n.i FROM par, LATERAL (SELECT i FROM T.none WHERE none.i = par.i) n",
                "WITH w AS MATERIALIZED (SELECT * FROM T.none) SELECT count(*) FROM w",
                "INSERT INTO T.none SELECT i FROM par",
                "INSERT INTO T.pp VALUES (2)",
                "MERGE INTO T.none n USING par ON false WHEN NOT MATCHED THEN INSERT VALUES (par.i)",
                "DO $$ DECLARE x int; BEGIN x := (SELECT i FROM T.none LIMIT 1); END $$",
                "DO $$ DECLARE x int; BEGIN IF EXISTS (SELECT FROM T.none) THEN NULL; END IF; END $$",
                "DO $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM T.none LOOP NULL; END LOOP; END $$",
                "DO $$ BEGIN EXECUTE 'SELECT (SELECT i FROM T.none)'; END $$",
                "SELECT * FROM T.rows FOR UPDATE",
                "SELECT * FROM T.sq",
                "SELECT nextval('T.sq')",
                "SELECT setval('T.sq', 9)",
                "INSERT INTO T.none VALUES (1)",
                "INSERT INTO T.rows VALUES (1) ON CONFLICT DO NOTHING",
                "INSERT INTO plain SELECT i FROM T.rows",
                "INSERT INTO plain VALUES (nextval('T.sq'))",
                "UPDATE T.rows SET i = 9",
                "UPDATE par SET i = 1 FROM T.rows r WHERE r.i = par.i",
                "DELETE FROM T.none",
                "MERGE INTO T.rows r USING (VALUES (1)) x(a) ON i = a WHEN MATCHED THEN DELETE",
                "INSERT INTO T.rows SELECT max(i) FROM T.rows",
                "INSERT INTO T.rows SELECT i FROM T.rows ORDER BY i LIMIT 1",
                "INSERT INTO T.none SELECT i FROM T.none",
                "UPDATE T.none SET i = 9",
                "EXPLAIN SELECT * FROM T.rows",
                "CREATE TEMP TABLE c AS SELECT * FROM T.rows",
                "DECLARE c CURSOR WITH HOLD FOR SELECT * FROM T.rows",
                "DO $$ BEGIN PERFORM * FROM T.rows; END $$",
                "ALTER SEQUENCE T.sq RESTART",
            ],
        ),
        ("XX000: temporary relation from another session found as partition", &[
                "SELECT * FROM T.pp",
                "SELECT count(*) FROM T.pp WHERE i = 1",
                "SELECT * FROM T.pp LIMIT 0",
                "SELECT par.i FROM par JOIN T.pp USING (i)",
                "INSERT INTO T.pp SELECT i FROM T.pp",
                "INSERT INTO plain SELECT i FROM T.pp",
                "UPDATE T.pp SET i = 2",
                "DELETE FROM T.pp",
                "MERGE INTO T.pp USING par ON pp.i = par.i WHEN MATCHED THEN DELETE",
            ]),
        ("23514: no partition of relation \"pp\" found for row", &["INSERT INTO T.pp VALUES (300)"]),
        ("0A000: cannot truncate temporary tables of other sessions", &["TRUNCATE T.rows"]),
        ("0A000: cannot cluster temporary tables of other sessions", &["CLUSTER T.rows USING rows_i"]),
        ("0A000: cannot reindex temporary tables of other sessions", &["REINDEX TABLE T.rows", "REINDEX INDEX T.rows_i"]),
        ("0A000: cannot create indexes on temporary tables of other sessions", &["CREATE INDEX ON T.none (i)"]),
        (
            "0A000: cannot alter temporary tables of other sessions",
            &[
                "ALTER TABLE T.rows ADD COLUMN z int DEFAULT 1",
                "ALTER TABLE T.none ALTER COLUMN i TYPE bigint",
                "ALTER TABLE T.rows DISABLE TRIGGER ALL",
                "ALTER TABLE T.none OWNER TO CURRENT_USER",
                "ALTER VIEW T.v ALTER COLUMN i SET DEFAULT 5",
                "ALTER INDEX T.rows_i SET (fillfactor = 50)",
                "ALTER SEQUENCE T.sq OWNER TO CURRENT_USER",
                "ALTER TYPE T.co ADD ATTRIBUTE j int",
                "ALTER TABLE par ADD COLUMN z int",
            ],
        ),
        (
            "42809: cannot inherit from temporary relation of another session",
            &["CREATE TEMP TABLE c () INHERITS (T.none)", "ALTER TABLE mine INHERIT T.none"],
        ),
        (
            "42809: cannot create as partition of temporary relation of another session",
            &["CREATE TEMP TABLE c PARTITION OF T.parted FOR VALUES FROM (1) TO (2)"],
        ),
        (
            "42809: cannot attach temporary relation of another session as partition",
            &["ALTER TABLE mypart ATTACH PARTITION T.none FOR VALUES FROM (1) TO (2)"],
        ),
        (
            "42P16: constraints on temporary tables must involve temporary tables of this session",
            &["CREATE TEMP TABLE c (i int REFERENCES T.rows)", "ALTER TABLE mine ADD FOREIGN KEY (i) REFERENCES T.rows"],
        ),
        ("55000: currval of sequence \"sq\" is not yet defined in this session", &["SELECT currval('T.sq')"]),
        ("42P16: cannot create relations in temporary schemas of other sessions", &["CREATE TABLE T.c (i int)"]),
    ];
    let here = |q: &str| q.replace("T.", &format!("{schema}."));
    let mut wrong = Vec::new();
    for (why, statements) in refused {
        for q in statements {
            let out = ask(&mut s, &here(q));
            if !out.contains(&format!("ERROR {why}")) {
                wrong.push(out);
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.concat());
    // A statement that doesn't come to a row of theirs isn't refused (where planning has no index to look into).
    for q in [
        "SELECT * FROM T.parted",
        "SELECT * FROM ONLY T.pp",
        "SELECT * FROM T.pp WHERE false",
        "SELECT * FROM T.pp WHERE i = 50",
        "SELECT * FROM T.pp WHERE i IS NULL",
        "WITH w AS (SELECT * FROM T.pp) SELECT 1",
        "UPDATE T.pp SET i = 1 WHERE i = 50",
        "DELETE FROM T.pp WHERE false",
        "DELETE FROM ONLY T.pp",
        "INSERT INTO T.pp SELECT i FROM par WHERE i > 50",
        "MERGE INTO T.none USING (SELECT 1 AS i WHERE false) x ON none.i = x.i WHEN MATCHED THEN DELETE",
        "MERGE INTO T.none USING par ON false WHEN NOT MATCHED THEN DO NOTHING",
        "SELECT * FROM T.none WHERE false",
        "SELECT * FROM T.none LIMIT 0",
        "WITH w AS (SELECT * FROM T.rows) SELECT 1",
        "SELECT 1 WHERE EXISTS (SELECT FROM T.none) AND false",
        "SELECT * FROM T.none WHERE now() < '2000-01-01'",
        "SELECT * FROM T.none WHERE EXISTS (SELECT FROM par WHERE i = 9) AND i = 1",
        "SELECT * FROM T.none WHERE 1 IN (SELECT 2 WHERE false)",
        "UPDATE T.none SET i = 1 WHERE current_user = 'nobody'",
        "SELECT * FROM T.pp WHERE i = 40 + same(10)",
        "SELECT i, (SELECT n.i FROM T.none n WHERE n.i = par.i AND par.i < 0 LIMIT 1) FROM par",
        "SELECT * FROM par, LATERAL (SELECT n.i FROM T.none n WHERE par.i > 50 OFFSET 0) x",
        "SELECT coalesce(1, (SELECT i FROM T.rows LIMIT 1))",
        "SELECT true OR EXISTS (SELECT FROM T.rows)",
        "SELECT coalesce(1, (SELECT i FROM T.v LIMIT 1))",
        "SELECT * FROM (SELECT * FROM T.rows OFFSET 0) x WHERE false",
        "SELECT * FROM (SELECT i, count(*) FROM T.rows GROUP BY i) x WHERE false",
        "SELECT * FROM T.guarded WHERE false",
        "SELECT * FROM (SELECT i FROM T.rows UNION SELECT 1) x WHERE false",
        "SELECT * FROM (SELECT i FROM T.rows EXCEPT SELECT 1 ORDER BY 1) x WHERE false",
        "SELECT * FROM (SELECT i FROM T.rows UNION ALL SELECT 1 LIMIT 3) x WHERE false",
        "SELECT CASE i WHEN 0 THEN 0 ELSE (SELECT i FROM T.none) END FROM par",
        "SELECT i FROM par WHERE i = 0 OR EXISTS (SELECT FROM T.none)",
        "SELECT * FROM (SELECT 1 UNION ALL SELECT * FROM T.none) u LIMIT 1",
        "EXPLAIN SELECT * FROM T.none",
        "EXPLAIN INSERT INTO T.rows VALUES (1)",
        "INSERT INTO T.rows SELECT i FROM par WHERE i > 50",
        "INSERT INTO plain SELECT i FROM T.none WHERE false",
        "UPDATE T.none SET i = 1 WHERE false",
        "DELETE FROM T.none WHERE false",
        "DO $$ DECLARE x int; BEGIN x := CASE WHEN true THEN 1 ELSE (SELECT i FROM T.none) END; END $$",
    ] {
        let out = ask(&mut s, &here(q));
        assert!(!out.contains("ERROR"), "{out}");
    }
    // Its statement triggers fire then, as for any write of no rows.
    run(&mut other, "CREATE TABLE fired (n serial, w text); CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO fired (w) VALUES (tg_op || ' ' || tg_when); RETURN NULL; END $$; \
         CREATE TRIGGER b BEFORE INSERT OR UPDATE OR DELETE ON none FOR EACH STATEMENT EXECUTE FUNCTION tf(); CREATE TRIGGER a AFTER INSERT OR UPDATE OR DELETE ON none FOR EACH STATEMENT EXECUTE FUNCTION tf()");
    for (q, op) in [("INSERT INTO T.none SELECT 1 WHERE false", "INSERT"), ("UPDATE T.none SET i = 1 WHERE false", "UPDATE"), ("DELETE FROM T.none WHERE false", "DELETE")] {
        run(&mut s, "TRUNCATE fired");
        run(&mut s, &here(q));
        assert_eq!(column(&mut s, "SELECT string_agg(w, ', ' ORDER BY n) FROM fired"), [format!("{op} BEFORE, {op} AFTER")]);
    }
    run(&mut s, &here("BEGIN; DECLARE c SCROLL CURSOR FOR SELECT i FROM T.none WHERE now() < '2000-01-01'; FETCH LAST FROM c; COMMIT"));
    // One that a row trigger drops isn't stored.
    run(&mut other, "DROP TRIGGER a ON none; DROP TRIGGER b ON none; CREATE TRIGGER r BEFORE INSERT ON none FOR EACH ROW EXECUTE FUNCTION tf()");
    run(&mut s, &here("INSERT INTO T.none VALUES (1)"));
    run(&mut other, "DROP TRIGGER r ON none; DROP TABLE fired");
    assert_eq!(
        column(&mut s, &here("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT * FROM T.none LIMIT 0")),
        ["Limit (actual rows=0.00 loops=1)", "  ->  Seq Scan on \"none\" (never executed)"]
    );
    run(&mut s, "CREATE TABLE keyed (i int PRIMARY KEY); INSERT INTO keyed SELECT generate_series(1, 1000); VACUUM ANALYZE keyed");
    let looked = column(&mut s, &here("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT i FROM keyed WHERE i = 7 AND (i > 0 OR EXISTS (SELECT FROM T.none))"));
    assert!(looked.iter().any(|l| l.trim() == "Index Searches: 1"), "{looked:?}");
    // Rights are asked first, except of a table that planning looks into an index of.
    run(&mut s, "CREATE ROLE looker");
    run(&mut other, &format!("GRANT USAGE ON SCHEMA {schema} TO looker"));
    run(&mut s, "SET ROLE looker");
    for q in ["SELECT * FROM T.v", "UPDATE T.v SET i = 1", "SELECT 1 FROM T.rows, T.v"] {
        let out = ask(&mut s, &here(q));
        assert!(out.contains("ERROR 42501: permission denied for view v"), "{out}");
    }
    for q in ["SELECT * FROM T.none", "SELECT * FROM ONLY T.pp", "WITH w AS (SELECT * FROM T.rows) INSERT INTO T.rows VALUES (1)", "INSERT INTO T.rows VALUES (1) ON CONFLICT (i) DO UPDATE SET i = 2 RETURNING i", "INSERT INTO T.none VALUES (1)", "INSERT INTO T.rows VALUES (1)", "UPDATE T.none SET i = 1", "DELETE FROM T.none", "INSERT INTO T.rows SELECT 1 WHERE false"] {
        let out = ask(&mut s, &here(q));
        assert!(out.contains("ERROR 42501: permission denied for table"), "{out}");
    }
    for q in ["SELECT * FROM T.rows", "DELETE FROM T.rows WHERE false", "MERGE INTO T.rows USING par ON rows.i = par.i WHEN NOT MATCHED THEN INSERT VALUES (1)"] {
        let out = ask(&mut s, &here(q));
        assert!(out.contains("ERROR 0A000: cannot access"), "{out}");
    }
    run(&mut s, "RESET ROLE");
    run(&mut s, &here("PREPARE p AS SELECT count(*) FROM T.rows"));
    assert!(ask(&mut s, "EXECUTE p").contains("ERROR 0A000: cannot access"));
    assert_eq!(column(&mut s, &here("SELECT coalesce(pg_sequence_last_value('T.sq'), -1)")), ["-1"]);
    // What they are is anybody's to see, and the superuser's to drop. A table's rows without the others' children's.
    run(
        &mut s,
        &here(
            "BEGIN; LOCK TABLE T.rows; COMMIT; ANALYZE T.none; COMMENT ON TABLE T.rows IS 'x'; CREATE TABLE lk (LIKE T.rows INCLUDING ALL); \
             ALTER TABLE T.none RENAME TO none2; DROP TABLE T.none2; SELECT pg_relation_size('T.rows'), pg_get_viewdef('T.v'::regclass)",
        ),
    );
    // (18.6 renames it, and its session goes on with it.)
    assert!(ask(&mut s, &here("ALTER SCHEMA T. RENAME TO zz").replace(". RENAME", " RENAME")).contains("ERROR 0A000: cannot rename temporary schema"));
    assert_eq!(column(&mut s, "SELECT * FROM par"), ["0"]);
    assert_eq!(column(&mut s, "SELECT i FROM mine"), ["5"], "its own are read");
    assert_eq!(column(&mut s, "SELECT count(*) FROM pg_sequences"), ["0"]);
    // Nothing was changed, and its own session does all of it.
    assert_eq!(column(&mut other, "SELECT i FROM rows ORDER BY i"), ["1", "2"]);
    assert_eq!(column(&mut other, "SELECT nextval('sq')"), ["2"]);
    run(
        &mut other,
        "ALTER TABLE rows ADD COLUMN z int DEFAULT 1; UPDATE rows SET i = i + 5; REINDEX TABLE rows; TRUNCATE rows; \
         ALTER SEQUENCE sq RESTART; CREATE TEMP TABLE c () INHERITS (rows); ALTER TYPE pg_temp.co ADD ATTRIBUTE j int",
    );
}
