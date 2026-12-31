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
/// (`estpages`) are kept across a clean restart: an update after it stays on its own page
/// where a prune made room, and the rows inserted next go where PostgreSQL 18.6 puts them
/// (the same statements in psql sessions with a clean restart of 18.6 between them,
/// `~/.cache/a351/probes/pastmodel.sh`). After a crash the record starts empty, as before
/// it was kept: those updates go to the table's end.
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
            let (want_ctids, want_tail) = if clean {
                ("(307,46)=50 (1,66)=70 (2,66)=140 (307,66)=350 (314,47)=20001 (316,16)=20100", "16800,17150,17500,17850,18200,18550,18900,19250,19600,19950")
            } else {
                // (Roll's own places after a crash, the record empty: a heap-order UPDATE
                // reaches row 350's late version after the early pages, so its new version is
                // (317,24), and the rows it reaches last, its new versions at the end, are the
                // multiples of 350 the first UPDATE moved there.)
                ("(307,46)=50 (313,56)=70 (313,57)=140 (317,24)=350 (318,16)=20001 (319,50)=20100", "16800,17150,17500,17850,18200,18550,18900,19250,19600,19950")
            };
            assert_eq!(ctids, [format!("[Text({want_ctids:?})]")], "clean: {clean}");
            assert_eq!(tail, [format!("[Text({want_tail:?})]")], "clean: {clean}");
        }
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

/// A table's heap model dropped (a rolled-back TRUNCATE's or rewrite's) while another session
/// reads the rows for the models of its indexes: that session lays both out again. It failed with
/// "internal engine error: no entry found for key".
#[test]
fn a_heap_model_dropped_while_index_models_are_built() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    exec(&mut s, "CREATE TABLE hm (id int PRIMARY KEY, a int); INSERT INTO hm SELECT g, g FROM generate_series(1, 500) g");
    let pg_engine::types::Value::Oid(oid) = s.query("SELECT 'hm'::regclass::oid").unwrap().last().unwrap().rows[0][0] else { panic!("an oid") };
    let db = s.state.db.clone();
    // (Its rows are modelled, its new index isn't yet.)
    exec(&mut s, "ANALYZE hm");
    pg_engine::exec::sizing::forget_index_models(oid, &db);
    pg_engine::engine::hold_for_test(Some("index models hm"));
    let other = {
        let eng = eng.clone();
        std::thread::spawn(move || {
            let mut b = eng.connect(2, "postgres", "postgres", "t").unwrap();
            let r = rows(&mut b, "DELETE FROM hm WHERE id = 35 RETURNING a");
            (r, rows(&mut b, "SELECT count(*), pg_relation_size('hm_pkey') FROM hm"))
        })
    };
    let waited = std::time::Instant::now();
    while pg_engine::engine::held_for_test() == 0 && waited.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(pg_engine::engine::held_for_test(), 1, "the DELETE reads the rows for the index's model");
    pg_engine::exec::sizing::storage_rolled_back(oid, &db);
    pg_engine::engine::hold_for_test(None);
    let (deleted, after) = other.join().expect("no panic");
    assert_eq!(deleted, ["[Int4(35)]"]);
    assert_eq!(after, ["[Int8(499), Int8(32768)]"]);
    drop(s);
    eng.shutdown();
}

/// A kept GiST model gives each written row the entry with the row's key, whatever the keys and the
/// writes are: never another one, which would only show as a model made again after every write
/// (`amkeep::same_key`). And its scans find what a sequential scan finds.
#[test]
fn gist_model_entries_have_their_rows_keys() {
    use pg_engine::exec::sizing::GIST_KEYS;
    use std::sync::atomic::Ordering::Relaxed;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let [mut s, mut other] = [1, 2].map(|pid| eng.connect(pid, "postgres", "postgres", "t").unwrap());
    let points = "(ARRAY[point(i % 30, i / 30), point('-0', i % 7), point(0, '-0'), point(3, 4), point('Infinity', i), point(i, '-Infinity'), NULL])[1 + abs(i) % 7]";
    let nans = points.replace("point(3, 4)", "point('NaN', 1), point(i, 'NaN')").replace("% 7]", "% 8]");
    let ranges = "(ARRAY[int4range(i, i + 9), int4range(i, i), int4range(NULL, i), int4range(i, NULL), int4range(NULL, NULL), int4range(i, i + 2, '[]'), NULL])[1 + abs(i) % 7]";
    let times = {
        let t = "('2026-01-01Z'::timestamptz + i * interval '7 min')";
        format!("(ARRAY[tstzrange({t}, {t} + interval '1 h'), 'empty', tstzrange(NULL, {t}), tstzrange({t}, 'infinity'), tstzrange('-infinity', {t}, '[]'), tstzrange({t}, {t}, '[]'), NULL])[1 + abs(i) % 7]")
    };
    let cases = [
        ("point", points, "USING gist (v)", "v <@ box '((-1,-1),(9,9))'"),
        ("point", &nans, "USING gist (v)", "NaN"),
        ("int4range", ranges, "USING gist (v)", "v && int4range(20, 60)"),
        ("tstzrange", &times, "USING gist (v)", "v && tstzrange('2026-01-01 03:00Z', '2026-01-01 09:00Z')"),
        ("int4range", ranges, "USING gist (v) WHERE n < 5", "v && int4range(20, 60) AND n < 5"),
        ("int4range", ranges, "USING gist (int4range(lower(v), upper(v)))", "int4range(lower(v), upper(v)) && int4range(20, 60)"),
    ];
    for (k, (ty, value, index, cond)) in cases.into_iter().enumerate() {
        let t = format!("g{k}");
        let run = |s: &mut Session, sql: &str| {
            s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        };
        run(&mut s, &format!("CREATE TABLE {t} (id int PRIMARY KEY, v {ty}, n int DEFAULT 0) WITH (fillfactor = 60, autovacuum_enabled = off)"));
        run(&mut s, &format!("INSERT INTO {t} SELECT i, {value}, i % 9 FROM generate_series(1, 700) i; CREATE INDEX {t}_v ON {t} {index}; ANALYZE {t}"));
        // (NaN: only the keys. A NaN point inserted costs PostgreSQL's searches a page of rows as well: its
        // parent's box has a NaN bound, which no comparison but float8's own takes for the greatest.)
        let nan = cond == "NaN";
        let cond = if nan { "v <@ box '((-1,-1),(9,9))'" } else { cond };
        let look = |s: &mut Session, after: &str| {
            let mut found = [("off", "on"), ("on", "off")].map(|(seq, ix)| {
                run(s, &format!("SET enable_seqscan = {seq}; SET enable_indexscan = {ix}; SET enable_bitmapscan = off"));
                rows(s, &format!("SELECT id FROM (SELECT id FROM {t} WHERE {cond} OFFSET 0) x ORDER BY id"))
            });
            assert!(nan || std::mem::take(&mut found[0]) == found[1], "{t} {index}: {after}");
            assert_eq!(GIST_KEYS[1].load(Relaxed), 0, "{t} {index}: an entry of another key after {after}");
        };
        look(&mut s, "the build");
        let same = GIST_KEYS[0].load(Relaxed);
        let set = |shift: i32, w: &str| format!("UPDATE {t} SET v = (SELECT {value} FROM (SELECT {t}.id + {shift}) x(i)) WHERE {w}");
        let writes = [
            format!("INSERT INTO {t} SELECT i, {value}, i % 9 FROM generate_series(701, 760) i"),
            set(3, "id % 11 = 1"),
            format!("UPDATE {t} SET n = n + 1 WHERE id % 5 = 2"),
            format!("UPDATE {t} SET n = 9 - n WHERE id % 13 = 0"),
            set(700, "id = 40"),
            format!("DELETE FROM {t} WHERE id % 17 = 3"),
            format!("BEGIN; {}; UPDATE {t} SET n = n + 1 WHERE id < 90; ROLLBACK", set(1, "id < 60")),
            set(2, "id < 60"),
            format!("UPDATE {t} SET v = v WHERE id < 100"),
            format!("VACUUM {t}"),
            format!("INSERT INTO {t} SELECT i, {value}, i % 9 FROM generate_series(801, 840) i"),
            set(5, "id % 6 = 1"),
            set(5, "id % 6 = 1"),
        ];
        for w in &writes {
            // (By this session, whose next search takes the commit in, and by another one.)
            run(if w.len() % 2 == 0 { &mut s } else { &mut other }, w);
            look(&mut s, w);
        }
        // A transaction's own writes over the kept model.
        run(&mut s, "BEGIN");
        for w in [set(4, "id % 7 = 2"), format!("UPDATE {t} SET n = n + 1 WHERE id % 4 = 0"), format!("INSERT INTO {t} SELECT i, {value}, 1 FROM generate_series(901, 930) i"), format!("DELETE FROM {t} WHERE id % 19 = 4")] {
            run(&mut s, &w);
            look(&mut s, &format!("own {w}"));
        }
        run(&mut s, "SAVEPOINT a");
        run(&mut s, &set(9, "id % 3 = 0"));
        look(&mut s, "in a savepoint");
        run(&mut s, "ROLLBACK TO a");
        look(&mut s, "ROLLBACK TO");
        run(&mut s, "COMMIT");
        look(&mut s, "the commit");
        assert!(GIST_KEYS[0].load(Relaxed) > same + 300, "{t} {index}: keys compared");
    }
}

/// A GIN index's pages are as they were after a clean restart, its pending list too, with the writes no plan had asked about
/// yet and those made since; nothing reads the table's rows for them. (Made of the rows, every row would count as built and
/// the list as empty.) After a VACUUM, which empties the list, the file is no smaller, though what the build read isn't known any more.
#[test]
fn a_gin_indexs_pages_outlive_a_clean_restart() {
    let make = "CREATE TABLE g (id int PRIMARY KEY, a int[]) WITH (autovacuum_enabled = off); INSERT INTO g SELECT i, ARRAY[i % 50, i, i + 1] FROM generate_series(1, 2000) i; CREATE INDEX g_a ON g USING gin (a); \
                INSERT INTO g SELECT i, ARRAY[i % 50, i, i + 1] FROM generate_series(2001, 3500) i";
    let size = "SELECT pg_relation_size('g_a')";
    let more = |a: i32| format!("INSERT INTO g SELECT i, ARRAY[i % 50, i, i + 1] FROM generate_series({a}, {a} + 799) i");
    let sizes = |restarts: bool| {
        let dir = tempfile::tempdir().unwrap();
        let mut eng = open(dir.path());
        let mut out = Vec::new();
        for (i, writes) in [make.to_string(), more(4000), format!("{}; DELETE FROM g WHERE id < 100", more(5000)), more(6000)].iter().enumerate() {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            exec(&mut s, writes);
            // (The third's writes are asked about by nobody before the restart.)
            if i != 2 {
                out.push(rows(&mut s, size));
            }
            drop(s);
            if restarts {
                eng.shutdown();
                drop(eng);
                eng = open(dir.path());
            }
        }
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        out.push(rows(&mut s, size));
        s.query("VACUUM g").unwrap();
        (out, rows(&mut s, size))
    };
    let (kept, vacuumed) = sizes(true);
    let (never, _) = sizes(false);
    assert_eq!(kept, never);
    assert!(kept.windows(2).any(|w| w[0] != w[1]), "{kept:?}");
    let bytes = |d: &[String]| d[0].trim_start_matches("[Int8(").trim_end_matches(")]").parse::<i64>().unwrap();
    assert!(bytes(&vacuumed) >= bytes(kept.last().unwrap()), "{vacuumed:?} {kept:?}");
}

/// Whatever uses a table first after a clean restart finds its pages as they were, a command that changes its definition and a
/// function that looks at its pages too: nothing is laid out ahead here, so each of them is the one that has the models read.
#[test]
fn any_first_use_after_a_restart_finds_the_pages_kept() {
    // (The first use, and the columns' name and extra ones after it.)
    const FIRST: &[(&str, &str)] = &[
        ("add_column", "ALTER TABLE {t} ADD COLUMN z int"),
        ("rename_column", "ALTER TABLE {t} RENAME COLUMN pad TO filler; ALTER TABLE {t} RENAME COLUMN filler TO pad"),
        ("create_index", "CREATE INDEX {t}_p ON {t}(pad)"),
        ("drop_index", "DROP INDEX {t}_k"),
        ("fillfactor", "ALTER TABLE {t} SET (fillfactor = 90)"),
        ("index_option", "ALTER INDEX {t}_k SET (fillfactor = 70)"),
        ("undone", "BEGIN; ALTER TABLE {t} ADD COLUMN z int; CREATE INDEX {t}_p ON {t}(pad); ROLLBACK"),
        ("same_transaction", "BEGIN; ALTER TABLE {t} ADD COLUMN z int; UPDATE {t} SET z = 1 WHERE id = 3; COMMIT"),
        ("vm", "SELECT pg_truncate_visibility_map('{t}')"),
        ("tuples", "SELECT tuple_count, dead_tuple_count, free_space FROM pgstattuple('{t}')"),
        ("vm_summary", "SELECT * FROM pg_visibility_map_summary('{t}')"),
        ("free_space", "SELECT sum(avail) FROM pg_freespace('{t}')"),
        ("index_pages", "SELECT leaf_pages, empty_pages, deleted_pages, avg_leaf_density FROM pgstatindex('{t}_k')"),
        ("clustered", "ALTER TABLE {t} SET (roll_pk_clustered = true)"),
        ("clustered_undone", "BEGIN; ALTER TABLE {t} SET (roll_pk_clustered = true); ROLLBACK"),
        ("comment", "COMMENT ON TABLE {t} IS 'x'"),
        ("lock", "SELECT count(*) FROM (SELECT FROM {t} WHERE id < 40 FOR UPDATE) x"),
        ("insert", "INSERT INTO {t} (id, k, pad) VALUES (50000, 1, 'one')"),
    ];
    let make = |s: &mut Session| {
        exec(s, "CREATE EXTENSION pg_visibility; CREATE EXTENSION pgstattuple; CREATE EXTENSION pg_freespacemap");
        for (t, _) in FIRST {
            exec(s, &format!("CREATE TABLE {t} (id int PRIMARY KEY, k int, pad text); CREATE INDEX {t}_k ON {t}(k)"));
            exec(s, &format!("INSERT INTO {t} SELECT g, g % 50, repeat('y', 60) FROM generate_series(1, 4000) g; DELETE FROM {t} WHERE id % 3 <> 0"));
            s.query(&format!("VACUUM {t}")).unwrap();
        }
    };
    let look = |s: &mut Session| -> Vec<(String, Vec<String>)> {
        FIRST
            .iter()
            .map(|(t, first)| {
                let mut out = Vec::new();
                for q in first.replace("{t}", t).split("; ") {
                    out.extend(rows(s, q));
                }
                let of = |c: &str| format!("SELECT {c} FROM pg_index i WHERE i.indrelid = '{t}'::regclass ORDER BY i.indexrelid::regclass::text");
                out.extend(rows(s, &of("pg_relation_size(i.indexrelid), i.indexrelid::regclass::text")));
                out.extend(rows(s, &format!("SELECT pg_relation_size('{t}'), pg_relation_size('{t}', 'fsm'), pg_relation_size('{t}', 'vm')")));
                exec(s, &format!("INSERT INTO {t} (id, k, pad) SELECT 100000 + g, g % 50, repeat('y', 60) FROM generate_series(1, 150) g"));
                out.extend(rows(s, &format!("SELECT md5(string_agg(ctid::text, ',' ORDER BY id)), min(ctid), max(ctid), pg_relation_size('{t}') FROM {t}")));
                out.extend(rows(s, &format!("SELECT * FROM pg_visibility_map_summary('{t}')")));
                (t.to_string(), out)
            })
            .collect()
    };
    pg_engine::lru::set_models_ahead_bytes(0);
    let (stayed, restarted) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let eng = open(stayed.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    make(&mut s);
    drop(s);
    // (A session of its own looks here too: whoever connects has no insertion target.)
    let mut s = eng.connect(2, "postgres", "postgres", "t").unwrap();
    let want = look(&mut s);
    {
        let eng = open(restarted.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        make(&mut s);
        drop(s);
        eng.shutdown();
    }
    let eng = open(restarted.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for (w, g) in want.iter().zip(look(&mut s)) {
        assert_eq!(*w, g);
    }
}

/// A materialized view's pages (the empty ones a bulk write leaves at the end, its visibility map, its indexes') are kept over a
/// clean restart as a table's are, also after a REFRESH and a concurrent one.
#[test]
fn a_materialized_views_pages_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let look = |s: &mut Session| -> Vec<Vec<String>> {
        ["mv", "mvr", "mvc", "mvv"]
            .iter()
            .flat_map(|m| {
                [
                    format!("SELECT pg_relation_size('{m}'), pg_relation_size('{m}', 'fsm'), pg_relation_size('{m}', 'vm'), pg_indexes_size('{m}')"),
                    format!("SELECT count(*), max(ctid), sum(id) FROM {m}"),
                    format!("SELECT blkno, all_visible FROM pg_visibility_map('{m}') WHERE NOT all_visible"),
                ]
            })
            .map(|q| rows(s, &q))
            .collect()
    };
    let before = {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        exec(&mut s, "CREATE EXTENSION pg_visibility; CREATE TABLE src (id int PRIMARY KEY, k int, p text); INSERT INTO src SELECT g, g % 50, repeat('p', g % 90) FROM generate_series(1, 9000) g; DELETE FROM src WHERE id % 4 = 1");
        for m in ["mv", "mvr", "mvc", "mvv"] {
            exec(&mut s, &format!("CREATE MATERIALIZED VIEW {m} AS SELECT * FROM src; CREATE UNIQUE INDEX {m}_id ON {m} (id); CREATE INDEX {m}_k ON {m} (k)"));
        }
        exec(&mut s, "UPDATE src SET k = k + 1 WHERE id % 3 = 0; REFRESH MATERIALIZED VIEW mvr; REFRESH MATERIALIZED VIEW CONCURRENTLY mvc");
        s.query("VACUUM mvv").unwrap();
        let before = look(&mut s);
        drop(s);
        eng.shutdown();
        before
    };
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!(look(&mut s), before);
    // (128 pages, as in PostgreSQL 18.6, 57 of them empty.)
    assert!(before[0][0].starts_with("[Int8(1048576), "), "{:?}", before[0]);
}
