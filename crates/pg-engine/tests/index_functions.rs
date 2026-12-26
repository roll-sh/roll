//! Indexes on functions that don't work for whoever needs a table's size model: one that finds
//! another function only by its writers' search_path (a maintenance command, and what lays a model out,
//! has pg_catalog and pg_temp), one that fails for a row that is there. A write computes its own row's
//! keys, with its session's path, and nothing else (18.6): it must go on, after a crash too, when no
//! model is kept and the first statement that needs one lays it out from every row.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open(dir: &Path) -> Arc<Engine> {
    open_with(dir, true)
}

fn open_with(dir: &Path, sync: bool) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        sync,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        settings: vec![("autovacuum".into(), "off".into())],
        max_prepared_transactions: 2,
        ..Default::default()
    })
    .unwrap()
}

fn connect(e: &Engine, pid: i32) -> Session {
    e.connect(pid, "postgres", "postgres", "t").unwrap()
}

/// `from`, the data directory of a server that is running, copied to `to` as a kill -9 would leave it: again until no file
/// came, went or changed meanwhile (a flush or a compaction behind the last statement).
fn copy_dir(from: &Path, to: &Path) {
    fn files(d: &Path, out: &mut Vec<(std::path::PathBuf, u64, std::time::SystemTime)>) -> std::io::Result<()> {
        for e in std::fs::read_dir(d)? {
            let e = e?;
            match e.file_type()?.is_dir() {
                true => files(&e.path(), out)?,
                false => out.push((e.path(), e.metadata()?.len(), e.metadata()?.modified()?)),
            }
        }
        out.sort();
        Ok(())
    }
    let once = || -> std::io::Result<bool> {
        let (mut before, mut after) = (Vec::new(), Vec::new());
        files(from, &mut before)?;
        std::fs::create_dir_all(to)?;
        for (f, ..) in &before {
            let to = to.join(f.strip_prefix(from).unwrap());
            std::fs::create_dir_all(to.parent().unwrap())?;
            std::fs::copy(f, to)?;
        }
        files(from, &mut after)?;
        Ok(before == after)
    };
    for _ in 0..200 {
        if once().is_ok_and(|same| same) {
            return;
        }
        let _ = std::fs::remove_dir_all(to);
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{} doesn't come to rest", from.display());
}

fn first(s: &mut Session, sql: &str) -> String {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().unwrap().rows.first().map_or(String::new(), |row| format!("{:?}", row[0]))
}

/// The data directory of a server that is running, as a kill -9 leaves it.
fn crashed(setup: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let e = open(&dir.path().join("live"));
    let mut s = connect(&e, 1);
    for q in setup {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let to = dir.path().join("crashed");
    copy_dir(&dir.path().join("live"), &to);
    drop(s);
    e.shutdown();
    (dir, to)
}

const PATH: &[&str] = &[
    "CREATE FUNCTION trim_mail(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN btrim(t); END $$",
    "CREATE FUNCTION norm(t text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN lower(trim_mail(t)); END $$",
    "CREATE FUNCTION live(t text) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN trim_mail(t) = 'live'; END $$",
    "CREATE FUNCTION words(t text) RETURNS text[] LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN string_to_array(trim_mail(t), ' '); END $$",
    "CREATE FUNCTION span(a int) RETURNS int4range LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN int4range(a, a + length(trim_mail('abc'))); END $$",
    "CREATE TABLE p (k int PRIMARY KEY)",
    "INSERT INTO p SELECT generate_series(1, 60)",
    "CREATE TABLE users (id int PRIMARY KEY, email text, st text, n int, k int REFERENCES p ON UPDATE CASCADE ON DELETE CASCADE)",
    "CREATE UNIQUE INDEX users_mail ON users (norm(email))",
    "CREATE UNIQUE INDEX users_live ON users (n) WHERE live(st)",
    "CREATE INDEX users_hash ON users USING hash (norm(st))",
    "CREATE INDEX users_gin ON users USING gin (words(st))",
    "CREATE INDEX users_gist ON users USING gist (span(n))",
    "INSERT INTO users SELECT g, ' M' || g, CASE WHEN g % 2 = 0 THEN 'live' ELSE 'gone' END, g, g FROM generate_series(1, 50) g",
];

/// What the indexes find is what the table holds.
fn agree(s: &mut Session, after: &str) {
    let q = "SELECT string_agg(id || norm(email), ' ' ORDER BY id) FROM users WHERE norm(email) >= '' UNION ALL SELECT string_agg(id::text, ' ' ORDER BY id) FROM users WHERE live(st) AND n > -1 \
             UNION ALL SELECT string_agg(id::text, ' ' ORDER BY id) FROM users WHERE norm(st) = 'live' UNION ALL SELECT string_agg(id::text, ' ' ORDER BY id) FROM users WHERE words(st) @> '{live}' \
             UNION ALL SELECT string_agg(id::text, ' ' ORDER BY id) FROM users WHERE span(n) && int4range(5, 9)";
    let mut all = |setup: &str| {
        s.query(setup).unwrap();
        s.query(q).unwrap_or_else(|e| panic!("{after}: {e:?}")).last().unwrap().rows.iter().map(|r| format!("{:?}", r[0])).collect::<Vec<_>>()
    };
    let by_rows = all("RESET ALL; SET enable_indexscan = off; SET enable_bitmapscan = off; SET enable_indexonlyscan = off");
    let by_index = all("RESET ALL; SET enable_seqscan = off");
    assert_eq!(by_index, by_rows, "{after}");
    s.query("RESET ALL").unwrap();
}

#[test]
fn writes_go_on_after_a_crash_whatever_an_index_calls() {
    let (dir, from) = crashed(PATH);
    // Each as the first thing after the crash.
    let ok = [
        "INSERT INTO users VALUES (101, 'new', 'live', 101, 1)",
        "INSERT INTO users SELECT g, 'x' || g, 'live', g, 1 FROM generate_series(200, 1500) g",
        "UPDATE users SET email = 'other' WHERE id = 3",
        "UPDATE users SET st = 'live', n = 77 WHERE id = 3",
        "UPDATE users SET k = 2 WHERE id = 3",
        "DELETE FROM users WHERE id = 5",
        "MERGE INTO users u USING (VALUES (7, 'seven'), (107, 'more')) v (i, m) ON u.id = v.i WHEN MATCHED THEN UPDATE SET email = m WHEN NOT MATCHED THEN INSERT VALUES (i, m, 'gone', i, 1)",
        "INSERT INTO users VALUES (102, 'M9 ', 'gone', 9, 1) ON CONFLICT (norm(email)) DO UPDATE SET n = -9",
        "INSERT INTO users VALUES (102, 'M9 ', 'gone', 9, 1) ON CONFLICT DO NOTHING",
        "UPDATE p SET k = 90 WHERE k = 9",
        "DELETE FROM p WHERE k = 9",
        "SELECT id FROM users WHERE norm(email) = 'm12'",
        "EXPLAIN (ANALYZE, BUFFERS) SELECT * FROM users WHERE live(st) AND n = 4",
        "BEGIN; INSERT INTO users VALUES (103, 'a', 'live', 103, 1); SAVEPOINT x; DELETE FROM users WHERE id < 20; ROLLBACK TO x; COMMIT",
        "SELECT pg_relation_size('users'), pg_relation_size('users_gin'), pg_relation_size('users_gist'), pg_relation_size('users_hash')",
        "VACUUM users",
        "TRUNCATE users",
    ];
    let refused = [
        ("INSERT INTO users VALUES (101, 'M7 ', 'gone', 101, 1)", "23505"),
        ("INSERT INTO users VALUES (101, 'new', 'live ', 8, 1)", "23505"),
        ("UPDATE users SET email = 'm8' WHERE id = 3", "23505"),
        // (18.6's too: they compute every row's keys, with the maintenance path.)
        ("ANALYZE users", "42883"),
        ("REINDEX TABLE users", "42883"),
    ];
    let cases: Vec<(&str, Result<(), &str>)> = ok.iter().map(|q| (*q, Ok(()))).chain(refused.iter().map(|(q, c)| (*q, Err(*c)))).collect();
    let case = |i: usize| {
        let (q, want) = cases[i];
        let to = dir.path().join(format!("c{i}"));
        copy_dir(&from, &to);
        let e = open_with(&to, false);
        let mut s = connect(&e, 2);
        assert_eq!(s.query(q).map(drop).map_err(|e| e.code), want, "{q}");
        agree(&mut s, q);
        // And once more, in a server started again, after either end.
        s.query("INSERT INTO users VALUES (3001, 'last', 'gone', 1, NULL); UPDATE users SET n = -1 WHERE id = 3001").unwrap_or_else(|e| panic!("after {q}: {e:?}"));
        drop(s);
        if i % 2 == 0 {
            e.shutdown();
        }
        let again = dir.path().join(format!("d{i}"));
        copy_dir(&to, &again);
        drop(e);
        let e = open_with(&again, false);
        let mut s = connect(&e, 3);
        s.query("UPDATE users SET email = 'very last' WHERE id = 3001; DELETE FROM users WHERE id = 3001").unwrap_or_else(|e| panic!("restarted after {q}: {e:?}"));
        agree(&mut s, q);
        drop(s);
        e.shutdown();
        std::fs::remove_dir_all(&to).unwrap();
        std::fs::remove_dir_all(&again).unwrap();
    };
    std::thread::scope(|sc| {
        for w in 0..4 {
            let (case, n) = (&case, cases.len());
            sc.spawn(move || (w..n).step_by(4).for_each(case));
        }
    });
}

#[test]
fn copy_and_four_writers_go_on_after_a_crash() {
    let (_dir, from) = crashed(PATH);
    let e = open_with(&from, false);
    // (Four sessions whose first write needs the model at once.)
    std::thread::scope(|sc| {
        for w in 0..4 {
            let e = &e;
            sc.spawn(move || {
                let mut s = connect(e, 10 + w);
                for i in 0..50 {
                    let id = 1000 + w * 100 + i;
                    s.query(&format!("INSERT INTO users VALUES ({id}, 'w{id}', 'live', {id}, 1); UPDATE users SET email = 'v{id}' WHERE id = {id}")).unwrap();
                }
            });
        }
    });
    let mut s = connect(&e, 2);
    s.query_copy("COPY users FROM STDIN", b"2001\tc1\tlive\t2001\t1\n2002\tc2\tgone\t2002\t1\n").unwrap();
    assert_eq!(s.query_copy("COPY users FROM STDIN", b"2003\tC1 \tgone\t2003\t1\n").map(drop).unwrap_err().code, "23505");
    agree(&mut s, "copy");
    assert_eq!(first(&mut s, "SELECT count(*) FROM users"), "Int8(252)");
    // Mended, the table has a model again after a VACUUM, and ANALYZE works.
    s.query("ALTER FUNCTION norm SET search_path = public; ALTER FUNCTION live SET search_path = public; ALTER FUNCTION words SET search_path = public; ALTER FUNCTION span SET search_path = public").unwrap();
    s.query("VACUUM users").unwrap();
    s.query("ANALYZE users").unwrap();
    s.query("REINDEX TABLE users").unwrap();
    s.query("UPDATE users SET n = n + 5000 WHERE id < 10").unwrap();
    agree(&mut s, "mended");
    drop(s);
    e.shutdown();
}

/// A function that fails for a row that is there (it was replaced since) stops the statements that touch
/// that row, no others; a cancel or a timeout while the model is laid out does end the statement.
#[test]
fn a_row_an_index_function_fails_for_stops_no_other_write() {
    let (_dir, from) = crashed(&[
        "CREATE FUNCTION inv(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN a; END $$",
        "CREATE TABLE r (id int PRIMARY KEY, a int, n int)",
        "CREATE UNIQUE INDEX r_a ON r (inv(a))",
        "INSERT INTO r SELECT g, g, g FROM generate_series(1, 300) g",
        "CREATE OR REPLACE FUNCTION inv(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN IF a = 13 THEN RAISE EXCEPTION 'unlucky'; END IF; RETURN a; END $$",
        "CREATE TABLE z (id int PRIMARY KEY, a int); CREATE INDEX z_a ON z ((100 / a)); INSERT INTO z SELECT g, g FROM generate_series(1, 50) g",
        "CREATE FUNCTION slow(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN a; END $$",
        "CREATE TABLE w (a int); CREATE INDEX w_a ON w (slow(a)); INSERT INTO w SELECT generate_series(1, 200)",
        "CREATE OR REPLACE FUNCTION slow(a int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN PERFORM pg_sleep(0.1); RETURN a; END $$",
    ]);
    let e = open(&from);
    let mut s = connect(&e, 2);
    // (Each its own transaction: the page of row 13 has room for its new version once row 5's old one is pruned. In one, that
    // version goes to another page, its key is computed, and 18.6 raises too.)
    for q in ["INSERT INTO r VALUES (301, 301, 1)", "UPDATE r SET a = -1 WHERE id = 5", "UPDATE r SET n = 0 WHERE id = 13", "DELETE FROM r WHERE id = 6"] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    s.query("VACUUM r").unwrap();
    assert_eq!(s.query("INSERT INTO r VALUES (302, 7, 1)").unwrap_err().code, "23505");
    assert_eq!(s.query("INSERT INTO r VALUES (302, 13, 1)").unwrap_err().code, "P0001");
    s.query("UPDATE z SET a = 7 WHERE id = 8").unwrap();
    s.query("SET statement_timeout = 400").unwrap();
    let start = Instant::now();
    let r = s.query("INSERT INTO w VALUES (1000)");
    // (20 s of rows: the timeout ends it, whether it was laying the model out or not.)
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(r.is_ok() || r.is_err_and(|e| e.code == "57014"));
    s.query("RESET statement_timeout; DROP INDEX w_a; INSERT INTO w VALUES (1001)").unwrap();
    drop(s);
    e.shutdown();
}

/// A btree on a function has the size its entries give, each its own, also when they are all there is to lay its model out from.
#[test]
fn an_index_on_a_function_has_its_size_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(&dir.path().join("live"));
    let mut s = connect(&e, 1);
    s.query(
        "CREATE FUNCTION pad(a int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN lpad(a::text, 6, '0') || repeat('x', a % 7 * 40); END $$; \
         CREATE TABLE t (a int); INSERT INTO t SELECT generate_series(1, 3000); CREATE INDEX t_pad ON t (pad(a)); CREATE INDEX t_part ON t (pad(a)) WHERE length(pad(a)) > 100",
    )
    .unwrap();
    let size = "SELECT pg_relation_size('t_pad') || ' ' || pg_relation_size('t_part')";
    let was = first(&mut s, size);
    copy_dir(&dir.path().join("live"), &dir.path().join("crashed"));
    let e2 = open_with(&dir.path().join("crashed"), false);
    let mut s2 = connect(&e2, 2);
    // (Nothing of the owner's is needed for it.)
    s2.query("CREATE OR REPLACE FUNCTION pad(a int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'pad'; END $$").unwrap();
    assert_eq!(first(&mut s2, size), was);
    drop((s, s2));
    e.shutdown();
    e2.shutdown();
}

/// A size model that can't be made is no statement's error: here for a row that only an older snapshot sees, which the index
/// never had.
#[test]
fn a_model_an_older_snapshots_row_stops_fails_no_statement() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let (mut s, mut old) = (connect(&e, 1), connect(&e, 2));
    s.query("CREATE TABLE t (a int); INSERT INTO t SELECT generate_series(0, 300)").unwrap();
    old.query("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM t").unwrap();
    s.query("DELETE FROM t WHERE a = 0; CREATE INDEX i ON t USING gin ((ARRAY[1000 / a])); CREATE INDEX h ON t USING gist (point(1000 / a, 0)); ANALYZE t").unwrap();
    old.query("SET enable_seqscan = off").unwrap();
    for q in ["SELECT pg_relation_size('i') + pg_relation_size('h')", "EXPLAIN SELECT * FROM t WHERE a > 0 AND ARRAY[1000 / a] @> ARRAY[3]", "EXPLAIN SELECT * FROM t WHERE a > 0 AND point(1000 / a, 0) <@ box '((0,0),(3,1))'"] {
        old.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    assert_eq!(first(&mut old, "SELECT count(*) FROM t"), "Int8(301)");
    drop((s, old));
    e.shutdown();
}

/// What a row's writer computed is there after a crash, whatever its function says since.
#[test]
fn a_replaced_functions_entries_go_after_a_crash() {
    let f = |body: &str| format!("CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN {body}; END $$");
    let (now, then) = (f("RETURN $1 * 10"), f("RAISE EXCEPTION 'f of %', $1"));
    let (_dir, from) = crashed(&[
        &now,
        "CREATE TABLE t (a int, b int); CREATE UNIQUE INDEX t_f ON t (f(b)); INSERT INTO t SELECT g, g FROM generate_series(1, 50) g; UPDATE t SET b = 60 WHERE a = 7",
        "BEGIN; UPDATE t SET b = 70 WHERE a = 8; ROLLBACK",
        &then,
    ]);
    let e = open_with(&from, false);
    let mut s = connect(&e, 2);
    s.query("DELETE FROM t WHERE a IN (1, 7, 8)").unwrap();
    s.query(&now).unwrap();
    s.query("INSERT INTO t VALUES (1, 1), (7, 7), (8, 8), (60, 60), (70, 70); SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
    assert_eq!(first(&mut s, "SELECT count(f(b)) FROM t WHERE f(b) > 0"), "Int8(52)");
    drop(s);
    e.shutdown();
}

/// An index on a function keeps one entry a row of what the writers computed, whatever wrote, moved, rewrote or took the
/// row, and none for a row that is gone; an index whose values are always the same keeps none.
#[test]
fn each_row_has_one_entry_of_what_its_writer_computed() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let mut s = connect(&e, 1);
    let made = "CREATE INDEX t_f ON t (f(b)); CREATE INDEX t_p ON t (a) WHERE p(b); CREATE INDEX t_h ON t USING hash (f(b)); CREATE INDEX t_l ON t (abs(b))";
    s.query("CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$; CREATE FUNCTION p(int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 % 3 = 0; END $$").unwrap();
    let mut left = Vec::new();
    for (with, first) in [("", true), ("", false), (" WITH (roll_pk_clustered = true)", true)] {
        let fill = "INSERT INTO t SELECT g, g, g FROM generate_series(1, 500) g";
        let (one, two) = if first { (made, fill) } else { (fill, made) };
        s.query(&format!("CREATE TABLE t (a int PRIMARY KEY, b int, c int){with}; {one}; {two}")).unwrap();
        for q in [
            "SELECT 1",
            "INSERT INTO t VALUES (1000, 1000, 0) ON CONFLICT DO NOTHING; INSERT INTO t VALUES (1000, 1000, 0) ON CONFLICT (a) DO UPDATE SET b = 1001",
            "UPDATE t SET b = b + 1 WHERE a % 5 = 0",
            "UPDATE t SET a = a + 5000 WHERE a % 7 = 0",
            "UPDATE t SET c = 0 WHERE a % 4 = 0",
            "DELETE FROM t WHERE a % 11 = 0",
            "DELETE FROM t WHERE b = 13 RETURNING a",
            "BEGIN; DELETE FROM t WHERE a < 100; SAVEPOINT x; UPDATE t SET b = 7; ROLLBACK TO x; INSERT INTO t VALUES (2000, 3, 3); COMMIT",
            "BEGIN; DELETE FROM t; INSERT INTO t VALUES (3000, 3, 3); ROLLBACK",
            "ALTER TABLE t ALTER COLUMN c TYPE bigint",
            "ALTER TABLE t ALTER COLUMN b TYPE int USING b + 1, ADD COLUMN d int DEFAULT random()",
            "ALTER TABLE t ADD COLUMN x int DEFAULT random(), ADD COLUMN y int DEFAULT random()",
            "CLUSTER t USING t_f",
            "VACUUM FULL t",
            "VACUUM t",
            "REINDEX TABLE t",
            "REINDEX TABLE CONCURRENTLY t",
            "ALTER TABLE t SET (roll_pk_clustered = true)",
            "ALTER TABLE t RESET (roll_pk_clustered)",
            "DELETE FROM t WHERE a % 2 = 0",
            "TRUNCATE t",
            "INSERT INTO t (a, b) SELECT g, g FROM generate_series(1, 50) g",
        ] {
            s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
            let n: usize = first_int(&mut s, "SELECT count(*) FROM t");
            for (ix, want) in [("t_f", n), ("t_p", n), ("t_h", n), ("t_l", 0)] {
                let (kept, missing, stray) = e.index_values_for_test("postgres", ix).unwrap();
                if (kept, stray) != (want, 0) || (want != 0 && missing != 0) {
                    left.push(format!("{with} {first} {ix} after {q}: {kept} kept of {n} rows, {missing} missing, {stray} stray"));
                }
            }
        }
        s.query("DROP TABLE t").unwrap();
    }
    assert!(left.is_empty(), "{left:#?}");
    // Indexes made without a build, of tables that are empty.
    s.query(
        "CREATE TABLE x1 (a int, b int, CONSTRAINT x1_f EXCLUDE USING btree (f(b) WITH =)); CREATE INDEX x1_p ON x1 (a) WHERE p(b); \
         CREATE TABLE x2 (LIKE x1 INCLUDING INDEXES); CREATE TABLE x3 (a int, b int) PARTITION BY RANGE (a); CREATE INDEX x3_f ON x3 (f(b)); CREATE TABLE x4 PARTITION OF x3 FOR VALUES FROM (0) TO (1000)",
    )
    .unwrap();
    for t in ["x1", "x2", "x4"] {
        s.query(&format!("INSERT INTO {t} SELECT g, g FROM generate_series(1, 20) g; DELETE FROM {t} WHERE a = 3")).unwrap();
        let ixs = s.query(&format!("SELECT indexrelid::regclass::text FROM pg_index WHERE indrelid = '{t}'::regclass")).unwrap();
        let ixs: Vec<String> = ixs.last().unwrap().rows.iter().map(|r| format!("{:?}", r[0]).replace("Text(\"", "").replace("\")", "")).collect();
        assert!(!ixs.is_empty());
        for ix in ixs {
            assert_eq!(e.index_values_for_test("postgres", &ix).unwrap(), (19, 0, 0), "{ix} of {t}");
        }
    }
    // One that is dropped leaves nothing.
    let ix = s.state.db.catalog().indexes.values().find(|i| i.name == "x1_p").cloned().unwrap();
    assert_eq!(e.kept_values_for_test("postgres", ix.table, ix.id).unwrap(), 19);
    s.query("DROP INDEX x1_p").unwrap();
    assert_eq!(e.kept_values_for_test("postgres", ix.table, ix.id).unwrap(), 0);
    // One built beside writers has what they left, and no more.
    s.query("CREATE TABLE c (a int PRIMARY KEY, b int); INSERT INTO c SELECT g, g FROM generate_series(1, 20000) g").unwrap();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|sc| {
        sc.spawn(|| {
            let mut w = connect(&e, 9);
            for i in 1..5000 {
                if done.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                w.query(&format!("UPDATE c SET b = -b WHERE a = {i}; DELETE FROM c WHERE a = {}; INSERT INTO c VALUES ({}, {i}); UPDATE c SET b = 7 WHERE a = {}", 10000 + i, 50000 + i, 50000 + i / 2)).unwrap();
            }
        });
        for q in ["CREATE INDEX CONCURRENTLY c_f ON c (f(b))", "REINDEX INDEX CONCURRENTLY c_f"] {
            s.query(q).unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let n = first_int(&mut s, "SELECT count(*) FROM c");
    assert_eq!(e.index_values_for_test("postgres", "c_f").unwrap(), (n, 0, 0), "built beside writers, of {n} rows");
    drop(s);
    e.shutdown();
}

fn first_int(s: &mut Session, sql: &str) -> usize {
    first(s, sql).trim_start_matches("Int8(").trim_end_matches(')').parse().unwrap()
}

/// What an index keeps of a transaction's new rows is written late (`txn::newkept`): whatever has to see it before finds it,
/// and it is there when the transaction is, once a row.
#[test]
fn the_values_of_new_rows_are_held_back_and_never_missed() {
    held_back(64 << 20);
}

/// The same where every transaction spills.
#[test]
fn the_values_of_new_rows_are_never_missed_by_a_transaction_that_spills() {
    held_back(64 << 10);
}

fn held_back(spill: usize) {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    let e = pg_engine::storage::with_txn_spill_bytes(spill, || open(&live));
    let mut s = connect(&e, 1);
    s.query(
        "CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$; \
         CREATE TABLE t (a int, b int); CREATE UNIQUE INDEX t_f ON t (f(b)); CREATE TABLE u (a int, b int); CREATE UNIQUE INDEX u_f ON u (f(b)); \
         CREATE FUNCTION less() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF TG_LEVEL = 'STATEMENT' THEN DELETE FROM t WHERE a % 100 = 7; ELSIF new.a % 100 = 9 THEN DELETE FROM t WHERE a = new.a - 1; UPDATE t SET b = -b WHERE a = new.a - 2; END IF; RETURN NULL; END $$; \
         CREATE FUNCTION tries(n int) RETURNS int LANGUAGE plpgsql AS $$ DECLARE k int := 0; BEGIN FOR i IN 1..n LOOP BEGIN INSERT INTO t VALUES (i, i); IF i % 3 = 0 THEN RAISE EXCEPTION 'no'; END IF; k := k + 1; EXCEPTION WHEN raise_exception THEN NULL; END; END LOOP; RETURN k; END $$",
    )
    .unwrap();
    // (Every value is another one's now, or none: only what was kept tells the entries.)
    let other = "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'f of %', $1; END $$";
    let same = "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$";
    let runs = || pg_engine::txn::newkept::NEW_KEPT_RUNS.load(std::sync::atomic::Ordering::Relaxed);
    let check = |s: &mut Session, e: &Engine, after: &str| {
        for (t, ix) in [("t", "t_f"), ("u", "u_f")] {
            let n = first_int(s, &format!("SELECT count(*) FROM {t}"));
            assert_eq!(e.index_values_for_test("postgres", ix).unwrap(), (n, 0, 0), "{ix} after {after}: kept, missing, stray of {n} rows");
        }
        // Each row's entry is found by what is kept: all go, and their values are free.
        s.query(&format!("BEGIN; CREATE TEMP TABLE was AS SELECT * FROM t; {other}; DELETE FROM t; {same}; INSERT INTO t SELECT * FROM was; ROLLBACK")).unwrap_or_else(|e| panic!("after {after}: {e:?}"));
        s.query(&format!("BEGIN; {other}; DELETE FROM t WHERE a = (SELECT min(a) FROM t); {same}; ROLLBACK")).unwrap_or_else(|e| panic!("one row after {after}: {e:?}"));
    };
    let fill = |from: usize, n: usize| format!("INSERT INTO t SELECT g, g FROM generate_series({from}, {}) g", from + n - 1);
    let big = 6000;
    let was = runs();
    for (what, sql) in [
        ("one row", "INSERT INTO t VALUES (1, 1)".to_string()),
        ("many", fill(1, big)),
        ("two tables", format!("BEGIN; {}; INSERT INTO u SELECT * FROM t; {}; COMMIT", fill(1, 50), fill(100, big))),
        ("a savepoint, rolled back", format!("BEGIN; {}; SAVEPOINT x; {}; ROLLBACK TO x; {}; COMMIT", fill(1, 40), fill(100, big), fill(200, 40))),
        ("savepoints in each other", format!("BEGIN; {}; SAVEPOINT x; {}; SAVEPOINT y; {}; RELEASE y; {}; ROLLBACK TO x; {}; SAVEPOINT z; {}; RELEASE z; COMMIT", fill(1, 9), fill(10, 9), fill(20, 9), fill(30, 9), fill(40, 9), fill(50, 9))),
        ("a savepoint before anything", format!("BEGIN; SAVEPOINT x; {}; ROLLBACK TO x; {}; RELEASE x; COMMIT", fill(1, 40), fill(20, 40))),
        ("blocks with exceptions", "SELECT tries(50)".to_string()),
        ("its own rows changed", format!("BEGIN; {}; UPDATE t SET b = b + 1000000 WHERE a % 3 = 0; DELETE FROM t WHERE a % 5 = 0; UPDATE t SET b = -b WHERE a = 7; {}; DELETE FROM t WHERE a = 7001; COMMIT", fill(1, big), fill(7000, 30))),
        ("a trigger for each row", format!("CREATE TRIGGER r AFTER INSERT ON t FOR EACH ROW EXECUTE FUNCTION less(); {}; DROP TRIGGER r ON t", fill(1, 1000))),
        ("a trigger for the statement", format!("CREATE TRIGGER r AFTER INSERT ON t EXECUTE FUNCTION less(); {}; DROP TRIGGER r ON t", fill(1, big))),
        ("a query with two writes", format!("WITH x AS (INSERT INTO t SELECT g, g FROM generate_series(1, 3000) g RETURNING a, b), y AS (INSERT INTO u SELECT a, b FROM x RETURNING a) SELECT count(*) FROM y")),
        ("a conflict", format!("{}; INSERT INTO t SELECT g, g FROM generate_series(1, 3500) g ON CONFLICT (f(b)) DO UPDATE SET a = -t.a, b = -t.b; INSERT INTO t VALUES (1, 77), (2, 77) ON CONFLICT DO NOTHING", fill(1, 3000))),
        ("a cursor", format!("BEGIN; {}; DECLARE c CURSOR FOR SELECT * FROM t; FETCH 5 FROM c; {}; UPDATE t SET b = -1 WHERE CURRENT OF c; FETCH 5 FROM c; DELETE FROM t WHERE CURRENT OF c; CLOSE c; COMMIT", fill(1, 20), fill(100, 20))),
        ("emptied and filled", format!("BEGIN; {}; TRUNCATE t; {}; SAVEPOINT x; TRUNCATE t; ROLLBACK TO x; COMMIT", fill(1, 50), fill(1, big))),
        ("rewritten", format!("BEGIN; {}; ALTER TABLE t ALTER COLUMN a TYPE bigint; ALTER TABLE t ALTER COLUMN a TYPE int; {}; REINDEX INDEX t_f; {}; COMMIT", fill(1, 50), fill(100, big), fill(9000, 50))),
        ("a big transaction", format!("BEGIN; {}; {}; UPDATE t SET b = b + 1000000 WHERE a % 2 = 0; COMMIT", fill(1, 10_000), fill(20_000, 10_000))),
    ] {
        s.query("TRUNCATE t, u").unwrap();
        s.query(&sql).unwrap_or_else(|e| panic!("{what}: {e:?}"));
        check(&mut s, &e, what);
    }
    assert!(spill > 1 << 20 || runs() > was, "many go in as a run where the transaction spills");
    // Prepared, and committed by a server started again; and what a crash leaves.
    s.query("TRUNCATE t, u").unwrap();
    s.query(&format!("BEGIN; {}; SAVEPOINT x; {}; PREPARE TRANSACTION 'p'", fill(1, 3000), fill(5000, 40))).unwrap();
    s.query("INSERT INTO u VALUES (1, 1)").unwrap();
    s.query("INSERT INTO u SELECT g, g FROM generate_series(10, 5000) g").unwrap();
    copy_dir(&live, &dir.path().join("crashed"));
    let e2 = open(&dir.path().join("crashed"));
    let mut s2 = connect(&e2, 2);
    s2.query("COMMIT PREPARED 'p'").unwrap();
    check(&mut s2, &e2, "a crash and a prepared transaction");
    assert_eq!(first_int(&mut s2, "SELECT count(*) FROM t"), 3040);
    drop((s, s2));
    e.shutdown();
    e2.shutdown();
}

/// A session in a thread of its own, one statement at a time.
struct Other {
    send: std::sync::mpsc::Sender<String>,
    done: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl Other {
    fn new<'s>(sc: &'s std::thread::Scope<'s, '_>, e: &'s Arc<Engine>, pid: i32) -> Other {
        let ((send, todo), (tell, done)) = (std::sync::mpsc::channel::<String>(), std::sync::mpsc::channel());
        sc.spawn(move || {
            let mut s = connect(e, pid);
            while let Ok(q) = todo.recv() {
                if tell.send(s.query(&q).map(|_| ()).map_err(|e| format!("{e:?}"))).is_err() {
                    break;
                }
            }
        });
        Other { send, done }
    }

    fn start(&self, q: &str) {
        self.send.send(q.into()).unwrap();
    }

    fn ended(&self) -> Result<(), String> {
        self.done.recv_timeout(std::time::Duration::from_secs(60)).expect("the statement ends")
    }
}

/// A function replaced while an index on it is built concurrently: `n`, that began before the index was ready, changes
/// a row, then `w` does, which maintains it and has read what the index keeps of the row before the validation makes
/// that anew, and commits after. Whatever they do, each row has one entry, of the values kept of it.
#[test]
fn a_function_replaced_during_a_concurrent_build_leaves_one_entry_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let mut s = connect(&e, 1);
    // (The build waits for lock 1 at the row with 1, the validation for lock 2 at a value of `n`'s.)
    let f = |by: i32| {
        format!(
            "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN \
             IF current_setting('x.block', true) = 'on' THEN \
             IF $1 = 1 THEN PERFORM pg_advisory_xact_lock_shared(1); ELSIF $1 >= 1000 THEN PERFORM pg_advisory_xact_lock_shared(2); END IF; END IF; \
             RETURN $1 * {by}; END $$"
        )
    };
    let update = "UPDATE t SET b = 1002 WHERE a = 2";
    // (Row 3 comes first, and takes the value row 4 had in the index: f is another one by then.)
    let swap = "UPDATE t SET b = 1004 WHERE a = 4; UPDATE t SET b = -8 WHERE a = 3";
    let gone = "DELETE FROM t WHERE a = 2; UPDATE t SET b = 1003 WHERE a = 3";
    let mut left = Vec::new();
    for with in ["", " WITH (roll_pk_clustered = true)"] {
        for (n, w) in [
            (update, "UPDATE t SET b = 2 WHERE a = 2"),
            (update, "UPDATE t SET b = 77 WHERE a = 2"),
            (update, "UPDATE t SET b = 1002 WHERE a = 2"),
            (update, "UPDATE t SET c = 5 WHERE a = 2"),
            (update, "UPDATE t SET a = 200 WHERE a = 2"),
            (update, "DELETE FROM t WHERE a = 2"),
            (update, "DELETE FROM t WHERE a = 2; INSERT INTO t VALUES (2, 2)"),
            (update, "DELETE FROM t WHERE a <= 40"),
            (update, "SELECT * FROM t WHERE a = 2 FOR UPDATE"),
            (swap, "SELECT 1"),
            (swap, "UPDATE t SET b = 79 WHERE a = 4"),
            (gone, "INSERT INTO t VALUES (2, 78)"),
            (gone, "INSERT INTO t VALUES (2, 2)"),
            (gone, "UPDATE t SET a = 2 WHERE a = 5"),
            ("UPDATE t SET c = 1; UPDATE t SET b = 1004 WHERE a = 4", "UPDATE t SET b = b + 1 WHERE a > 4"),
        ] {
            for build in ["CREATE UNIQUE INDEX CONCURRENTLY t_f ON t (f(b))", "CREATE INDEX CONCURRENTLY t_f ON t (f(b)) WHERE f(b) <> -385", "REINDEX INDEX CONCURRENTLY t_f"] {
                s.query(&f(10)).unwrap();
                s.query(&format!("CREATE TABLE t (a int PRIMARY KEY, b int, c int){with}; INSERT INTO t SELECT g, g FROM generate_series(1, 50) g")).unwrap();
                if build.starts_with("REINDEX") {
                    s.query("CREATE INDEX t_f ON t (f(b))").unwrap();
                }
                std::thread::scope(|sc| {
                    let [b, nn, ww] = [2, 3, 4].map(|pid| Other::new(sc, &e, pid));
                    s.query("SELECT pg_advisory_lock(1), pg_advisory_lock(2)").unwrap();
                    b.start("SET x.block = on");
                    b.ended().unwrap();
                    b.start(build);
                    let until = |s: &mut Session, q: &str| -> Result<(), String> {
                        for _ in 0..6000 {
                            if first_int(s, q) > 0 {
                                return Ok(());
                            }
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        Err(format!("never {q}"))
                    };
                    let mut go = || -> Result<(), String> {
                        until(&mut s, "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted")?;
                        nn.start(&format!("BEGIN; {n}"));
                        nn.ended()?;
                        s.query("SELECT pg_advisory_unlock(1)").unwrap();
                        until(&mut s, "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = indexrelid WHERE relname LIKE 't_f%' AND indisready AND NOT indisvalid")?;
                        s.query(&f(-5)).unwrap();
                        ww.start(&format!("BEGIN; {w}"));
                        nn.start("COMMIT");
                        nn.ended()?;
                        ww.ended()?;
                        // (Of the row's older version the index has an entry still: it is in nobody's way. Of a row nobody
                        // changed it is, though the function gives something else by now.)
                        if build.contains("UNIQUE") && w.contains("a = 200") {
                            s.query("INSERT INTO t VALUES (901, -4)").map_err(|e| format!("{e:?}"))?;
                            let dup = format!("{:?}", s.query("INSERT INTO t VALUES (902, -12)"));
                            if !dup.contains("23505") {
                                return Err(format!("a duplicate: {dup}"));
                            }
                        }
                        s.query("SELECT pg_advisory_unlock(2)").unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        ww.start("COMMIT");
                        ww.ended()?;
                        b.ended()
                    };
                    if let Err(e) = go() {
                        left.push(format!("{build}{with} beside {n} and {w}: {e}"));
                        s.query("SELECT pg_advisory_unlock_all()").unwrap();
                        for o in [&nn, &ww] {
                            o.start("ROLLBACK");
                        }
                    }
                });
                let rows = first_int(&mut s, "SELECT count(*) FROM t");
                let got = e.index_values_for_test("postgres", "t_f").unwrap();
                s.query("CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE 'no'; END $$; DELETE FROM t").unwrap();
                let after = e.index_values_for_test("postgres", "t_f").unwrap();
                if got.0 != rows || got.2 != 0 || (got.1 != 0 && !build.contains("WHERE")) || (after.0, after.2) != (0, 0) {
                    left.push(format!("{build}{with} beside {n} and {w}: {got:?} of {rows} rows, then {after:?}"));
                }
                s.query("DROP TABLE t").unwrap();
            }
        }
    }
    assert!(left.is_empty(), "{left:#?}");
    drop(s);
    e.shutdown();
}

/// A row goes in where one is whose deleter commits at that moment: it is no duplicate.
#[test]
fn a_row_whose_deleter_commits_at_that_moment_is_no_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let mut s = connect(&e, 1);
    s.query("CREATE TABLE t (a int PRIMARY KEY, b int UNIQUE); INSERT INTO t VALUES (1, 1)").unwrap();
    std::thread::scope(|sc| {
        let w = Other::new(sc, &e, 2);
        for i in 0..3000 {
            s.query("BEGIN; DELETE FROM t").unwrap();
            w.start("INSERT INTO t VALUES (1, 1)");
            for _ in 0..(i % 100) * 20 {
                std::hint::spin_loop();
            }
            s.query("COMMIT").unwrap();
            w.ended().unwrap_or_else(|e| panic!("{i}: {e}"));
        }
    });
}

/// What an index keeps by row is the index's, as its entries are: an older transaction writes rows after a REINDEX or
/// a VACUUM FULL, PREPARE takes them, and no table is taken for a lost one, dropped indexes and tables aside.
#[test]
fn what_is_kept_by_row_counts_as_the_indexs() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let mut s = connect(&e, 1);
    let mut old = connect(&e, 2);
    s.query("CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN $1 * 10; END $$").unwrap();
    let mut failed = Vec::new();
    for level in ["REPEATABLE READ", "SERIALIZABLE"] {
        for after in ["REINDEX INDEX t_f", "VACUUM FULL t"] {
            for write in ["UPDATE t SET b = b + 1000 WHERE a = 5", "DELETE FROM t WHERE a = 6"] {
                for end in ["COMMIT", "PREPARE TRANSACTION 'p'; COMMIT PREPARED 'p'"] {
                    s.query("CREATE TABLE t (a int, b int); INSERT INTO t SELECT g, g FROM generate_series(1, 100) g; CREATE INDEX t_f ON t (f(b))").unwrap();
                    old.query(&format!("BEGIN ISOLATION LEVEL {level}; SELECT count(*) FROM pg_am LIMIT 0")).unwrap();
                    s.query(after).unwrap();
                    for q in [write].into_iter().chain(end.split("; ")) {
                        if let Err(err) = old.query(q) {
                            failed.push(format!("{level}, {after}, {write}, {q}: {err:?}"));
                            old.query("ROLLBACK").unwrap();
                            break;
                        }
                    }
                    let n = first_int(&mut s, "SELECT count(*) FROM t");
                    assert_eq!(e.index_values_for_test("postgres", "t_f").unwrap(), (n, 0, 0), "{level}, {after}, {write}, {end}");
                    assert_eq!(e.lost_tables().unwrap(), Vec::<String>::new());
                    s.query("DROP INDEX t_f").unwrap();
                    assert_eq!(e.lost_tables().unwrap(), Vec::<String>::new());
                    s.query("DROP TABLE t").unwrap();
                }
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    assert_eq!(e.lost_tables().unwrap(), Vec::<String>::new());
}

/// A DELETE of many rows that has read what the index keeps of the first ones, and locks a later one only after the
/// validation of the index's concurrent build has made that row's values anew and looked for its writers.
#[test]
fn a_bulk_delete_beside_the_validation_leaves_no_entry() {
    let dir = tempfile::tempdir().unwrap();
    let e = open_with(dir.path(), false);
    let mut s = connect(&e, 1);
    s.query(
        "CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN IF current_setting('x.block', true) = 'on' THEN \
         IF $1 = 1 THEN PERFORM pg_advisory_xact_lock_shared(1); ELSIF $1 >= 100000 THEN PERFORM pg_advisory_xact_lock_shared(2); END IF; END IF; \
         RETURN $1 * 10; END $$; \
         CREATE TABLE t (a int PRIMARY KEY, b int); INSERT INTO t SELECT g, g FROM generate_series(1, 9000) g",
    )
    .unwrap();
    let until = |s: &mut Session, q: &str| -> Result<(), String> {
        for _ in 0..4000 {
            if first_int(s, q) > 0 {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err(format!("never {q}"))
    };
    std::thread::scope(|sc| {
        let [b, n, x, w] = [2, 3, 4, 5].map(|pid| Other::new(sc, &e, pid));
        s.query("SELECT pg_advisory_lock(1), pg_advisory_lock(2)").unwrap();
        b.start("SET x.block = on");
        b.ended().unwrap();
        b.start("CREATE INDEX CONCURRENTLY t_f ON t (f(b))");
        let mut go = || -> Result<(), String> {
            let advisory = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted";
            until(&mut s, advisory)?;
            n.start("BEGIN; UPDATE t SET b = 100002 WHERE a = 8999");
            n.ended()?;
            s.query("SELECT pg_advisory_unlock(1)").unwrap();
            until(&mut s, "SELECT count(*) FROM pg_index WHERE indexrelid = 't_f'::regclass AND indisready AND NOT indisvalid")?;
            x.start("BEGIN; SELECT * FROM t WHERE a = 8500 FOR UPDATE");
            x.ended()?;
            n.start("COMMIT");
            n.ended()?;
            until(&mut s, advisory)?;
            w.start("DELETE FROM t");
            until(&mut s, "SELECT count(*) FROM pg_locks WHERE locktype = 'transactionid' AND NOT granted")?;
            s.query("SELECT pg_advisory_unlock(2)").unwrap();
            // (Validated: the build waits for the DELETE's snapshot now, as the DELETE for the row's lock.)
            until(&mut s, "SELECT count(*) - 1 FROM pg_locks WHERE locktype = 'transactionid' AND NOT granted")?;
            x.start("COMMIT");
            x.ended()?;
            w.ended()?;
            b.ended()
        };
        if let Err(err) = go() {
            s.query("SELECT pg_advisory_unlock_all()").unwrap();
            x.start("ROLLBACK");
            n.start("ROLLBACK");
            panic!("{err}");
        }
    });
    assert_eq!(first_int(&mut s, "SELECT count(*) FROM t"), 0);
    assert_eq!(e.index_values_for_test("postgres", "t_f").unwrap(), (0, 0, 0));
    drop(s);
    e.shutdown();
}
