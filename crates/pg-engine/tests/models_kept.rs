//! Heap and btree models kept across a clean restart (`sizing::kept`): a table's first
//! statement after one loads them instead of reading its rows, and everything the models
//! decide (ctids of new versions, page counts, plans, VACUUM) comes out as if the database
//! had never restarted, as PostgreSQL's files keep their pages (heap and index pages, line
//! pointers, free space and visibility maps).

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::path::Path;
use std::time::Duration;

fn open(dir: &Path) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        sync: false,
        idle_close: Duration::from_secs(600),
        superuser: "postgres".into(),
        max_prepared_transactions: 2,
        ..Default::default()
    })
    .unwrap()
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().unwrap().rows.iter().map(|row| format!("{row:?}")).collect()
}

#[test]
fn vacuum_freeze_keeps_page_state_across_restart() {
    for (frozen, clean) in [(false, true), (true, true), (false, false)] {
        let dir = tempfile::tempdir().unwrap();
        {
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            exec(&mut s, "CREATE TABLE vf (id int); INSERT INTO vf SELECT generate_series(1, 7458)");
            s.query(if frozen { "VACUUM (FREEZE, DISABLE_PAGE_SKIPPING) vf" } else { "VACUUM vf" }).unwrap();
            s.query("INSERT INTO vf VALUES (7459)").unwrap();
            s.query("VACUUM vf").unwrap();
            assert_eq!(rows(&mut s, "SELECT reltuples FROM pg_class WHERE relname = 'vf'"), ["[Float4(7458.0)]"]);
            drop(s);
            if clean {
                eng.shutdown();
            }
        }
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("VACUUM (FREEZE) vf").unwrap();
        let expected = if frozen { "[Float4(7458.0)]" } else { "[Float4(7459.0)]" };
        assert_eq!(rows(&mut s, "SELECT reltuples FROM pg_class WHERE relname = 'vf'"), [expected], "frozen before restart: {frozen}, clean: {clean}");
    }
}

#[test]
fn nulls_not_distinct_cleanup_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        exec(&mut s, "CREATE TABLE nd (n int, k int, v int); CREATE UNIQUE INDEX nd_i ON nd(n,k) INCLUDE(v) NULLS NOT DISTINCT; INSERT INTO nd SELECT NULL,g,0 FROM generate_series(1,1500)g");
        drop(s);
        eng.shutdown();
    }
    for _ in 0..2 {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        for _ in 0..10 {
            exec(&mut s, "DELETE FROM nd; INSERT INTO nd SELECT NULL,g,1 FROM generate_series(1,1500)g");
        }
        assert_eq!(rows(&mut s, "SELECT pg_relation_size('nd_i') = 65536, count(*) = 1500 FROM nd"), ["[Bool(true), Bool(true)]"]);
        drop(s);
        eng.shutdown();
    }
}

/// Each statement on its own (VACUUM can't run in the implicit block of several).
fn exec(s: &mut Session, sql: &str) {
    for q in sql.split(';') {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
}

const SETUP: &str = "CREATE TABLE km (id int PRIMARY KEY, a int, t text, big text);
    CREATE INDEX km_a ON km (a, id);
    CREATE INDEX km_part ON km (t) WHERE a % 3 = 0;
    CREATE TABLE km2 (x int, y text);
    CREATE INDEX km2_x ON km2 (x);
    INSERT INTO km SELECT g, g % 17, repeat('t', g % 50), CASE WHEN g % 97 = 0 THEN repeat(md5(g::text), 400) END
      FROM generate_series(1, 4000) g;
    INSERT INTO km2 SELECT g, 'y' || g FROM generate_series(1, 3000) g;
    DELETE FROM km WHERE id BETWEEN 1000 AND 1600 AND id % 4 <> 0;
    UPDATE km SET t = t || 'u' WHERE id % 13 = 0;
    UPDATE km SET a = a + 1 WHERE id % 29 = 0;
    UPDATE km2 SET y = y || '!' WHERE x % 7 = 0;
    VACUUM km2;
    UPDATE km SET big = repeat(md5(id::text), 300) WHERE id % 211 = 0";

/// What the models decide, read before and after more writes.
const CHECKS: &[&str] = &[
    "SELECT ctid, id FROM km ORDER BY id",
    "SELECT ctid, x FROM km2 ORDER BY x",
    "SELECT pg_relation_size('km'), pg_relation_size('km_pkey'), pg_relation_size('km_a'), pg_relation_size('km_part'), pg_relation_size('km2'), pg_relation_size('km2_x')",
    "SELECT pg_relation_size(reltoastrelid) FROM pg_class WHERE relname = 'km'",
    "EXPLAIN SELECT * FROM km WHERE a = 3",
    "EXPLAIN SELECT * FROM km2 WHERE x < 100",
];

const MORE: &str = "INSERT INTO km SELECT g, g % 5, 'new', NULL FROM generate_series(5001, 5400) g;
    UPDATE km SET a = a + 100 WHERE id % 31 = 0;
    UPDATE km SET t = 'hot' WHERE id % 37 = 0;
    DELETE FROM km WHERE id % 41 = 0;
    INSERT INTO km2 SELECT g, 'z' FROM generate_series(4000, 4300) g;
    UPDATE km2 SET y = 'w' WHERE x % 11 = 0";

/// Runs SETUP in `dir`, then closes it cleanly (`clean`) or as a crash would leave it.
fn prepare(dir: &Path, clean: bool) {
    let eng = open(dir);
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    exec(&mut s, SETUP);
    for q in CHECKS {
        rows(&mut s, q);
    }
    drop(s);
    if clean {
        eng.shutdown();
    }
}

fn after_restart(dir: &Path, clean: bool) -> Vec<Vec<String>> {
    let eng = open(dir);
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let out = steps(&mut s);
    drop(s);
    if clean {
        eng.shutdown();
    }
    out
}

/// The checks, then more writes, VACUUM, VACUUM FULL, with the checks after each.
fn steps(s: &mut Session) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = CHECKS.iter().map(|q| rows(s, q)).collect();
    exec(s, MORE);
    out.extend(CHECKS.iter().map(|q| rows(s, q)));
    exec(s, "VACUUM km; VACUUM km2");
    out.extend(CHECKS.iter().map(|q| rows(s, q)));
    s.query("INSERT INTO km SELECT g, 1, 'again', NULL FROM generate_series(6001, 6200) g").unwrap();
    out.extend(CHECKS.iter().map(|q| rows(s, q)));
    s.query("VACUUM FULL km").unwrap();
    out.extend(CHECKS.iter().map(|q| rows(s, q)));
    out
}

fn reopened(dir: &Path) -> Vec<Vec<String>> {
    let eng = open(dir);
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    CHECKS.iter().map(|q| rows(&mut s, q)).collect()
}

/// A clean restart changes nothing the models decide: the same steps on an engine that
/// never restarted give the same results, before the next restart and after it.
#[test]
fn kept_models_match_models_never_restarted() {
    let kept = tempfile::tempdir().unwrap();
    let never = tempfile::tempdir().unwrap();
    prepare(kept.path(), true);
    let a = after_restart(kept.path(), true);
    let (b, last) = {
        let eng = open(never.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        exec(&mut s, SETUP);
        for q in CHECKS {
            rows(&mut s, q);
        }
        let b = steps(&mut s);
        let last: Vec<Vec<String>> = CHECKS.iter().map(|q| rows(&mut s, q)).collect();
        (b, last)
    };
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        let d = x.iter().zip(y).find(|(p, q)| p != q);
        assert_eq!(x, y, "step {} {}: first difference {d:?}", i / CHECKS.len(), CHECKS[i % CHECKS.len()]);
    }
    // Once more: the records the first restart's close kept (after VACUUM FULL, from models
    // that were kept themselves).
    assert_eq!(reopened(kept.path()), last);
}

/// Past the model (its limit 5,000 versions here, 20,000 rows), the pages updates changed
/// (`estpages`) are kept across a clean restart and rebuilt after a crash from what each
/// commit wrote of them: an update after it stays on its own page where a prune made room,
/// and the rows inserted next go where PostgreSQL 18.6 puts them (the same statements in psql
/// sessions with a restart of 18.6 between them, `~/.cache/a351/probes/pastmodel.sh`).
#[test]
fn pages_past_the_model_kept_across_a_clean_restart() {
    pg_engine::exec::sizing::with_max_versions(5000, || {
        for clean in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            {
                let eng = open(dir.path());
                let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                exec(&mut s, "CREATE TABLE pm (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
                    INSERT INTO pm SELECT i, i, repeat('x', 80) FROM generate_series(1, 20000) i;
                    UPDATE pm SET v = v + 1 WHERE id % 50 = 0");
                drop(s);
                if clean {
                    eng.shutdown();
                }
            }
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            exec(&mut s, "UPDATE pm SET v = v + 1 WHERE id % 70 = 0;
                INSERT INTO pm SELECT i, i, repeat('y', 80) FROM generate_series(20001, 20100) i");
            let ctids = rows(&mut s, "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM pm WHERE id IN (50, 70, 140, 350, 20001, 20100)");
            let tail = rows(&mut s, "SELECT string_agg(id::text, ',') FROM (SELECT id FROM pm OFFSET 19990 LIMIT 10) s");
            let (want_ctids, want_tail) = ("(307,46)=50 (1,66)=70 (2,66)=140 (307,66)=350 (314,47)=20001 (316,16)=20100", "16800,17150,17500,17850,18200,18550,18900,19250,19600,19950");
            assert_eq!(ctids, [format!("[Text({want_ctids:?})]")], "clean: {clean}");
            assert_eq!(tail, [format!("[Text({want_tail:?})]")], "clean: {clean}");
        }
    });
}

/// The pages record after a crash where an estimate's fold (a whole estkeep record, so the
/// pages record's whole state too, `estkeep::drop_records`) came after the last whole pages
/// record and more commits followed it: rebuilt from the fold's whole record and the parts after
/// it, the next writes go where those of an engine that never crashed go.
#[test]
fn pages_rebuilt_after_a_fold_then_a_crash() {
    pg_engine::exec::sizing::with_max_versions(5000, || {
        let after = |crash: bool| {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            exec(&mut s, "CREATE TABLE pf (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
                INSERT INTO pf SELECT i, i, repeat('x', 80) FROM generate_series(1, 20000) i;
                UPDATE pf SET v = v + 1 WHERE id % 50 = 0");
            pg_engine::exec::sizing::estkeep::with_fold_after(1, || exec(&mut s, "UPDATE pf SET v = v + 1 WHERE id % 60 = 0"));
            exec(&mut s, "UPDATE pf SET v = v + 1 WHERE id % 70 = 0;
                DELETE FROM pf WHERE id % 97 = 0");
            let (eng, mut s) = if crash {
                drop(s);
                drop(eng);
                let eng = open(dir.path());
                let s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                (eng, s)
            } else {
                (eng, s)
            };
            exec(&mut s, "UPDATE pf SET v = v + 1 WHERE id % 90 = 0;
                INSERT INTO pf SELECT i, i, repeat('y', 80) FROM generate_series(20001, 20100) i");
            let out = (
                rows(&mut s, "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM pf WHERE id IN (90, 180, 360, 4500, 20001, 20100)"),
                rows(&mut s, "SELECT string_agg(id::text, ',') FROM (SELECT id FROM pf OFFSET 19700) s"),
            );
            drop(s);
            drop(eng);
            out
        };
        assert_eq!(after(true), after(false));
    });
}

/// The pages record after a crash where one of two tables past the model was dropped between
/// their updates: its pages forgotten, the other's rebuilt, the next writes going where those of
/// an engine that never crashed go.
#[test]
fn pages_rebuilt_after_a_drop_then_a_crash() {
    pg_engine::exec::sizing::with_max_versions(5000, || {
        let after = |crash: bool| {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            exec(&mut s, "CREATE TABLE pa (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
                CREATE TABLE pb (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
                INSERT INTO pa SELECT i, i, repeat('x', 80) FROM generate_series(1, 12000) i;
                INSERT INTO pb SELECT i, i, repeat('x', 80) FROM generate_series(1, 12000) i;
                UPDATE pa SET v = v + 1 WHERE id % 40 = 0;
                UPDATE pb SET v = v + 1 WHERE id % 40 = 0;
                DROP TABLE pa;
                UPDATE pb SET v = v + 1 WHERE id % 70 = 0");
            let (eng, mut s) = if crash {
                drop(s);
                drop(eng);
                let eng = open(dir.path());
                let s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                (eng, s)
            } else {
                (eng, s)
            };
            exec(&mut s, "UPDATE pb SET v = v + 1 WHERE id % 90 = 0;
                INSERT INTO pb SELECT i, i, repeat('y', 80) FROM generate_series(12001, 12100) i");
            let out = (
                rows(&mut s, "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM pb WHERE id IN (90, 180, 360, 2520, 12001, 12100)"),
                rows(&mut s, "SELECT string_agg(id::text, ',') FROM (SELECT id FROM pb OFFSET 11900) s"),
            );
            drop(s);
            drop(eng);
            out
        };
        assert_eq!(after(true), after(false));
    });
}

/// After a crash nothing kept is used: the models are laid out from the rows, every row at
/// its stored TID, and what they decide about the rows' places is the same.
#[test]
fn models_after_a_crash_keep_the_rows_in_place() {
    let crashed = tempfile::tempdir().unwrap();
    let kept = tempfile::tempdir().unwrap();
    prepare(crashed.path(), false);
    prepare(kept.path(), true);
    let a = after_restart(crashed.path(), false);
    let b = after_restart(kept.path(), true);
    // (The rows' ctids and the heaps' sizes; index pages are those of a fresh build.)
    for (i, (x, y)) in a.iter().zip(&b).enumerate().take(CHECKS.len()) {
        if i < 2 {
            assert_eq!(x, y, "{}", CHECKS[i]);
        }
    }
}

/// A kept record isn't trusted after a crash, nor once its table changed: DDL that changes
/// what the rows' layout depends on, TRUNCATE, a write after a crash.
#[test]
fn kept_models_not_used_when_stale() {
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), true);
    let expect = {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        // Written, then a crash (no clean close): the next open lays km out from its rows.
        s.query("INSERT INTO km VALUES (9001, 1, 'x', NULL); UPDATE km SET a = 0 WHERE id = 2").unwrap();
        let r = rows(&mut s, "SELECT ctid, id FROM km ORDER BY id");
        drop(s);
        r
    };
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT ctid, id FROM km ORDER BY id"), expect);
    s.query("INSERT INTO km VALUES (9002, 1, 'x', NULL)").unwrap();
    let ctids: Vec<String> = rows(&mut s, "SELECT ctid FROM km");
    let distinct: std::collections::HashSet<&String> = ctids.iter().collect();
    assert_eq!(ctids.len(), distinct.len());
    s.query("ALTER TABLE km2 ADD COLUMN z text DEFAULT repeat('z', 30)").unwrap();
    let size = rows(&mut s, "SELECT pg_relation_size('km2')");
    drop(s);
    eng.shutdown();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT pg_relation_size('km2')"), size);
    s.query("TRUNCATE km2; INSERT INTO km2 VALUES (1, 'a')").unwrap();
    assert_eq!(rows(&mut s, "SELECT ctid FROM km2"), ["[Tid(0, 1)]"]);
}

/// A kept table whose pages were all visible is planned from its record's sizes while its
/// models are still being laid out (`kept::sizes`): the plans, costs and sizes its first
/// statements see are those of its models once laid out, and of before the restart.
#[test]
fn kept_sizes_plan_as_the_models_do() {
    let dir = tempfile::tempdir().unwrap();
    let checks = [
        "EXPLAIN SELECT pad FROM ks WHERE id = 12345",
        "EXPLAIN SELECT * FROM ks WHERE a = 7",
        "SELECT pg_relation_size('ks'), pg_relation_size('ks_pkey'), pg_relation_size('ks_a')",
        "SELECT pad FROM ks WHERE id = 12345",
    ];
    let before: Vec<Vec<String>> = {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        exec(&mut s, "CREATE TABLE ks (id int PRIMARY KEY, a int, pad text); CREATE INDEX ks_a ON ks (a);
            INSERT INTO ks SELECT g, g % 101, repeat('p', 60) FROM generate_series(1, 150000) g;
            DELETE FROM ks WHERE id % 10 = 0; VACUUM ks");
        let out = checks.iter().map(|q| rows(&mut s, q)).collect();
        drop(s);
        eng.shutdown();
        out
    };
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let first: Vec<Vec<String>> = checks.iter().map(|q| rows(&mut s, q)).collect();
    // (A ctid lays the models out, if the background builder hasn't yet.)
    rows(&mut s, "SELECT ctid FROM ks WHERE id = 1");
    let laid: Vec<Vec<String>> = checks.iter().map(|q| rows(&mut s, q)).collect();
    assert_eq!(first, before);
    assert_eq!(laid, before);
}

/// A table's fillfactor as the size model reads it per row (`sizing::heap_fillfactor`, kept
/// per thread by the options' text): what the options say after each ALTER TABLE ... SET and
/// RESET, with another table's options read between them.
#[test]
fn fillfactor_follows_alter_table() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE ff (id int) WITH (fillfactor = 30)").unwrap();
    s.query("CREATE TABLE gg (id int) WITH (toast_tuple_target = 200, fillfactor = 70)").unwrap();
    let oid = |s: &mut Session, t: &str| {
        let r = rows(s, &format!("SELECT '{t}'::regclass::oid::int8"));
        // ("[Int8(16384)]")
        let digits = r[0].split(['(', ')']).nth(1).unwrap();
        digits.parse::<u32>().unwrap()
    };
    let (f, g) = (oid(&mut s, "ff"), oid(&mut s, "gg"));
    let ff = |s: &Session, t: u32| pg_engine::exec::sizing::heap_fillfactor(s.state.db.catalog().table(t).unwrap());
    let mut seen = Vec::new();
    for sql in ["", "ALTER TABLE ff SET (fillfactor = 60)", "ALTER TABLE ff RESET (fillfactor)", "ALTER TABLE ff SET (fillfactor = 30)"] {
        if !sql.is_empty() {
            s.query(sql).unwrap();
        }
        seen.push((ff(&s, f), ff(&s, g), ff(&s, f)));
    }
    assert_eq!(seen, [(30, 70, 30), (60, 70, 60), (100, 70, 100), (30, 70, 30)]);
}

/// Another session, on a thread of its own: a session's insertion target (smgr_targblock) is
/// its thread's, as each connection runs on one, so two sessions on one thread would share it.
struct Other {
    to: Option<std::sync::mpsc::Sender<String>>,
    from: std::sync::mpsc::Receiver<Vec<String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Other {
    fn new(eng: &std::sync::Arc<Engine>, pid: i32) -> Other {
        let (to, rx) = std::sync::mpsc::channel::<String>();
        let (tx, from) = std::sync::mpsc::channel::<Vec<String>>();
        let eng = eng.clone();
        let thread = std::thread::spawn(move || {
            let mut o = eng.connect(pid, "postgres", "postgres", "t").unwrap();
            for sql in rx {
                let out = if sql.starts_with("SELECT") { rows(&mut o, &sql) } else { exec(&mut o, &sql); Vec::new() };
                tx.send(out).unwrap();
            }
        });
        Other { to: Some(to), from, thread: Some(thread) }
    }

    /// Statements `sql` (`;`-separated), or one SELECT's rows.
    fn run(&self, sql: &str) -> Vec<String> {
        self.to.as_ref().unwrap().send(sql.to_string()).unwrap();
        self.from.recv().unwrap()
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        drop(self.to.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An ALTER TABLE ... SET (fillfactor) another session hasn't committed doesn't move this
/// session's rows: each insert's pages keep free what its own statement's fillfactor says. And
/// after that session's transaction rolls back, the next rows of both go where PostgreSQL 18.6
/// puts them: this one's on through the pages the aborted rows took, the other's from a page
/// the free space map gives (digests from the same statements in two psql sessions there).
#[test]
fn fillfactor_of_an_uncommitted_alter_is_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let a = Other::new(&eng, 1);
    let mut b = eng.connect(2, "postgres", "postgres", "t").unwrap();
    let q = "SELECT count(*), md5(string_agg(ctid::text, ',' ORDER BY id)), max((ctid::text::point)[0])::int FROM cc";
    a.run("CREATE TABLE cc (id int, t text) WITH (autovacuum_enabled = off)");
    a.run("BEGIN; ALTER TABLE cc SET (fillfactor = 10); INSERT INTO cc SELECT i, repeat('a', 100) FROM generate_series(1, 50) i");
    exec(&mut b, "INSERT INTO cc SELECT i, repeat('b', 100) FROM generate_series(1001, 1300) i");
    assert_eq!(rows(&mut b, q), [r#"[Int8(300), Text("930e5adc61ffb025347b4a95f6e18464"), Int4(9)]"#]);
    assert_eq!(a.run(q), [r#"[Int8(350), Text("6813d9df88b2d8a29ab677cad9e102a4"), Int4(9)]"#]);
    a.run("INSERT INTO cc SELECT i, repeat('c', 100) FROM generate_series(2001, 2050) i; ROLLBACK");
    exec(&mut b, "INSERT INTO cc SELECT i, repeat('d', 100) FROM generate_series(3001, 3300) i");
    assert_eq!(rows(&mut b, q), [r#"[Int8(600), Text("fd308bec837b53d2d025e7d4008f048a"), Int4(11)]"#]);
    a.run("INSERT INTO cc SELECT i, repeat('e', 100) FROM generate_series(4001, 4300) i");
    assert_eq!(rows(&mut b, q), [r#"[Int8(900), Text("3d293d673871af10b23d1a1629b3fd52"), Int4(19)]"#]);
}

/// Another session's DDL makes this session forget its insertion target (smgr_targblock) once
/// it commits, not before; as PostgreSQL 18.6 does (the same statements in two psql sessions:
/// the next wide row goes to page 8 instead of the target, page 3).
#[test]
fn insertion_target_forgotten_when_another_sessions_ddl_commits() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let o = Other::new(&eng, 2);
    let page = |s: &mut Session, t: &str, id: i32| rows(s, &format!("SELECT (ctid::text::point)[0]::int FROM {t} WHERE id = {id}"));
    for (t, ddl) in [("tc", "ALTER TABLE tc SET (fillfactor = 100)"), ("tu", "ALTER TABLE tu SET (fillfactor = 100)"), ("ti", "CREATE INDEX ON ti (id)")] {
        exec(&mut s, &format!("CREATE TABLE {t} (id int, pad text) WITH (autovacuum_enabled = off); INSERT INTO {t} SELECT i, repeat('a', 100) FROM generate_series(1, 1000) i; DELETE FROM {t} WHERE (ctid::text::point)[0] IN (3, 8, 12); VACUUM {t}"));
        exec(&mut s, &format!("INSERT INTO {t} VALUES (9000, repeat('z', 1000))"));
        assert_eq!(page(&mut s, t, 9000), ["[Int4(3)]"], "{t}");
        if t == "tu" {
            // (Uncommitted: this session keeps its target; the commit takes it.)
            o.run(&format!("BEGIN; {ddl}"));
            exec(&mut s, &format!("INSERT INTO {t} VALUES (9001, repeat('z', 1000))"));
            o.run("COMMIT");
            exec(&mut s, &format!("INSERT INTO {t} VALUES (9002, repeat('z', 1000))"));
            assert_eq!([page(&mut s, t, 9001), page(&mut s, t, 9002)], [["[Int4(3)]"], ["[Int4(8)]"]], "{t}");
        } else {
            o.run(ddl);
            exec(&mut s, &format!("INSERT INTO {t} VALUES (9001, repeat('z', 1000)); INSERT INTO {t} VALUES (9002, repeat('z', 1000))"));
            assert_eq!([page(&mut s, t, 9001), page(&mut s, t, 9002)], [["[Int4(8)]"], ["[Int4(8)]"]], "{t}");
        }
    }
}
