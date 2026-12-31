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
        ..Default::default()
    })
    .unwrap()
}

fn connect(e: &Engine, pid: i32) -> Session {
    e.connect(pid, "postgres", "postgres", "t").unwrap()
}

/// A running server's directory as it is at one moment: copied again when a file came or went meanwhile (its background work
/// merges and removes files).
fn copy_dir(from: &Path, to: &Path) {
    fn names(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            out.push(e.path());
            if e.file_type()?.is_dir() {
                names(&e.path(), out)?;
            }
        }
        out.sort();
        Ok(())
    }
    let once = || -> std::io::Result<bool> {
        let (mut before, mut after) = (Vec::new(), Vec::new());
        names(from, &mut before)?;
        std::fs::create_dir_all(to)?;
        for f in &before {
            let to = to.join(f.strip_prefix(from).unwrap());
            match f.is_dir() {
                true => std::fs::create_dir_all(to)?,
                false => drop(std::fs::copy(f, to)?),
            }
        }
        names(from, &mut after)?;
        Ok(before == after)
    };
    for _ in 0..100 {
        if matches!(once(), Ok(true)) {
            return;
        }
        let _ = std::fs::remove_dir_all(to);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("files come and go all the time");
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
