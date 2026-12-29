//! The catalog is stored as a header and a record per object (`catalog::persist`): a commit
//! of DDL writes only the objects it changed, the catalog read back after a restart is the
//! one committed (whatever rolled back, savepoints included), and a database stored in the
//! format from before (the whole catalog as one value) is rewritten in this one when it is
//! first opened, its catalog unchanged.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;

/// The tests holding a session at a point of the engine (`engine::hold_for_test`, one point
/// for the whole process) run one at a time.
static HOLDS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn options(dir: &std::path::Path) -> EngineOptions {
    EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    }
}

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    Engine::open(options(dir)).unwrap()
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last()
        .unwrap()
        .rows
        .iter()
        .map(|row| format!("{row:?}"))
        .collect()
}

fn run(s: &mut Session, sql: &str) {
    for stmt in sql.split(";\n").map(str::trim).filter(|q| !q.is_empty()) {
        s.query(stmt).unwrap_or_else(|e| panic!("{stmt}: {e:?}"));
    }
}

/// Objects of many kinds, in every map and set of the catalog that DDL fills.
const SETUP: &str = "
    CREATE SCHEMA s;
    CREATE ROLE r1;
    CREATE TYPE s.mood AS ENUM ('sad', 'ok', 'happy');
    CREATE TYPE s.pair AS (a int, b text);
    CREATE DOMAIN s.posint AS int CHECK (VALUE > 0);
    CREATE TYPE s.fr AS RANGE (subtype = float8);
    CREATE SEQUENCE s.seq START 5;
    CREATE TABLE s.t (id serial PRIMARY KEY, m s.mood, p s.pair, d s.posint DEFAULT 3, x text COLLATE \"C\" CHECK (x <> ''), r s.fr);
    CREATE INDEX t_x ON s.t (lower(x)) WHERE id > 2;
    CREATE TABLE s.c (id int REFERENCES s.t ON DELETE CASCADE, v int UNIQUE);
    CREATE TABLE s.parted (k int, v text) PARTITION BY RANGE (k);
    CREATE TABLE s.parted_1 PARTITION OF s.parted FOR VALUES FROM (0) TO (10);
    CREATE VIEW s.v AS SELECT id, x FROM s.t WHERE id > 1;
    CREATE MATERIALIZED VIEW s.mv AS SELECT count(*) AS n FROM s.t;
    CREATE FUNCTION s.f(a int) RETURNS int LANGUAGE sql IMMUTABLE RETURN a + 1;
    CREATE FUNCTION s.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
    CREATE TRIGGER t_trg BEFORE INSERT ON s.t FOR EACH ROW EXECUTE FUNCTION s.trg();
    ALTER TABLE s.t ENABLE ROW LEVEL SECURITY;
    CREATE POLICY pol ON s.t USING (id > 0);
    CREATE RULE r AS ON INSERT TO s.c WHERE NEW.v < 0 DO INSTEAD NOTHING;
    CREATE STATISTICS s.st ON id, d FROM s.t;
    CREATE OPERATOR s.=== (LEFTARG = int, RIGHTARG = int, FUNCTION = int4eq);
    COMMENT ON TABLE s.t IS 'a table';
    GRANT SELECT ON s.t TO r1;
    INSERT INTO s.t (m, x) VALUES ('ok', 'a'), ('sad', 'b'), ('happy', 'c');
    ANALYZE s.t;
    ALTER TABLE s.t ADD COLUMN later int;
    ALTER TABLE s.t DROP COLUMN later;
    CREATE TABLE s.gone (a int);
    DROP TABLE s.gone
";

/// The catalog as clients see it.
fn catalog(s: &mut Session) -> Vec<Vec<String>> {
    [
        "SELECT oid, relname, relnamespace, relkind, relnatts, relchecks, relhasindex, relhasrules, relhastriggers, relhassubclass, relrowsecurity, relacl, reltuples, relpages, relfilenode FROM pg_class WHERE oid >= 16384 ORDER BY oid",
        "SELECT attrelid, attnum, attname, atttypid, attnotnull, atthasdef, attisdropped, attcollation FROM pg_attribute WHERE attrelid >= 16384 ORDER BY 1, 2",
        "SELECT oid, typname, typtype, typrelid, typarray FROM pg_type WHERE oid >= 16384 ORDER BY oid",
        "SELECT oid, conname, contype, conrelid, pg_get_constraintdef(oid) FROM pg_constraint WHERE oid >= 16384 ORDER BY oid",
        "SELECT oid, proname, prosrc FROM pg_proc WHERE oid >= 16384 ORDER BY oid",
        "SELECT indexrelid, indrelid, indkey, pg_get_indexdef(indexrelid) FROM pg_index WHERE indexrelid >= 16384 ORDER BY 1",
        "SELECT classid, objid, objsubid, refclassid, refobjid, refobjsubid, deptype FROM pg_depend WHERE objid >= 16384 ORDER BY 1, 2, 3, 4, 5, 6",
        "SELECT oid, nspname FROM pg_namespace ORDER BY oid",
        "SELECT rolname FROM pg_roles ORDER BY oid",
        "SELECT tgname, tgrelid FROM pg_trigger ORDER BY oid",
        "SELECT polname FROM pg_policy",
        "SELECT rulename, ev_class FROM pg_rewrite WHERE ev_class >= 16384 ORDER BY 1",
        "SELECT stxname FROM pg_statistic_ext",
        "SELECT oprname FROM pg_operator WHERE oid >= 16384",
        "SELECT objoid, description FROM pg_description WHERE objoid >= 16384",
        "SELECT starelid, staattnum, stanullfrac FROM pg_statistic WHERE starelid >= 16384 ORDER BY 1, 2",
        "SELECT enumlabel FROM pg_enum ORDER BY oid",
        "SELECT rngtypid FROM pg_range WHERE rngtypid >= 16384",
        "SELECT last_value FROM s.seq",
        "SELECT * FROM s.t ORDER BY id",
        "SELECT * FROM s.v ORDER BY id",
    ]
    .iter()
    .map(|q| rows(s, q))
    .collect()
}

#[test]
fn catalog_survives_restarts_and_rollbacks() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, SETUP);
    // Rolled back DDL, whole or to a savepoint, leaves nothing stored.
    run(
        &mut s,
        "BEGIN;
         CREATE TABLE s.rolled (a int);
         ALTER TABLE s.t RENAME COLUMN x TO y;
         ROLLBACK;
         BEGIN;
         CREATE TABLE s.kept (a int);
         SAVEPOINT p;
         CREATE TABLE s.undone (a int);
         DROP TABLE s.c;
         ROLLBACK TO SAVEPOINT p;
         ALTER TABLE s.kept ADD COLUMN b text;
         SAVEPOINT q;
         CREATE INDEX kept_b ON s.kept (b);
         RELEASE SAVEPOINT q;
         COMMIT",
    );
    let before = catalog(&mut s);
    assert!(engine.catalog_records_for_test("postgres").unwrap() > 0);
    drop(s);
    engine.shutdown();
    drop(engine);

    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(catalog(&mut s), before);
    assert!(rows(&mut s, "SELECT relname FROM pg_class WHERE relname IN ('rolled', 'undone')").is_empty());
    // And it goes on from there: new objects get new oids, dropped ones stay gone, a
    // relation's statistics analyzed again are stored as changed (`colstats`, by pointer).
    run(&mut s, "CREATE TABLE s.after (a int);\nDROP TABLE s.kept;\nINSERT INTO s.t (m) VALUES ('ok');\nANALYZE s.t");
    let again = catalog(&mut s);
    assert_ne!(again[15], before[15], "the new row's NULL x changes its stanullfrac");
    drop(s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(catalog(&mut s), again);
    engine.shutdown();
}

#[test]
fn catalog_without_shutdown_is_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let before = {
        let engine = open(dir.path());
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, SETUP);
        catalog(&mut s)
        // (No shutdown: the store is reopened from its WAL.)
    };
    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert_eq!(catalog(&mut s), before);
    engine.shutdown();
}

#[test]
fn legacy_catalog_is_rewritten_as_records() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, SETUP);
    let before = catalog(&mut s);
    drop(s);
    // As a database written by a build from before the format.
    assert!(engine.downgrade_catalog_format_for_test("postgres").unwrap() > 0);
    assert_eq!(engine.catalog_records_for_test("postgres").unwrap(), 0);
    engine.shutdown();
    drop(engine);

    let engine = open(dir.path());
    let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
    assert!(engine.catalog_records_for_test("postgres").unwrap() > 0);
    assert_eq!(catalog(&mut s), before);
    run(&mut s, "CREATE TABLE s.after (a int)");
    let again = catalog(&mut s);
    drop(s);
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(catalog(&mut s), again);
    engine.shutdown();
}

/// DDL committed while another transaction's DDL was in progress (`txn::catmerge` carries
/// the later commit's changes onto the current catalog): the stored catalog is the merged
/// one, whole, after a restart.
#[test]
fn merged_concurrent_ddl_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
    run(&mut a, "CREATE TABLE base_t (id int PRIMARY KEY, v text);\nCREATE TABLE base_u (id int)");
    run(&mut a, "BEGIN;\nCREATE TABLE from_a (x int);\nCREATE INDEX base_t_v ON base_t (v)");
    // (A COMMENT ON TABLE base_t would wait for the CREATE INDEX's lock, as in PostgreSQL.)
    run(&mut b, "CREATE TABLE from_b (y text DEFAULT 'b');\nCOMMENT ON TABLE base_u IS 'by b'");
    run(&mut a, "COMMIT");
    let before = catalog_of(&mut a);
    for t in ["from_a", "from_b", "base_t_v"] {
        assert!(before.iter().flatten().any(|r| r.contains(t)), "{t} missing:\n{before:?}");
    }
    // A later statement's commit after the merge, then a restart.
    run(&mut b, "CREATE TABLE after_merge (z int)");
    let before = catalog_of(&mut b);
    drop((a, b));
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(catalog_of(&mut s), before);
    engine.shutdown();
}

/// Role DDL in two sessions of one database, each started before the other committed (as
/// pg_regress's parallel groups run privileges, rowsecurity and foreign_data): both commit,
/// their roles are created, altered and dropped as in the schedule's order, after a restart
/// too. (The second commit carried onto the first's catalog made the shared catalogs' stamp a
/// list and failed: "invalid length 4, expected fewer elements in array".)
#[test]
fn racing_role_ddl_commits() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
    let roles = "SELECT rolname, rolsuper FROM pg_roles WHERE rolname LIKE 'race%' ORDER BY 1";
    for (sa, sb) in [
        ("CREATE ROLE race_a", "CREATE USER race_b"),
        ("ALTER ROLE race_a SUPERUSER", "GRANT race_a TO race_b"),
        ("CREATE ROLE race_c", "ALTER ROLE race_b NOLOGIN"),
        ("DROP ROLE race_c", "DROP ROLE race_b"),
    ] {
        run(&mut a, &format!("BEGIN;\n{sa}"));
        run(&mut b, &format!("BEGIN;\n{sb}"));
        run(&mut a, "COMMIT");
        run(&mut b, "COMMIT");
    }
    let want = vec!["[Text(\"race_a\"), Bool(true)]".to_string()];
    assert_eq!(rows(&mut a, roles), want);
    assert_eq!(rows(&mut b, roles), want);
    run(&mut b, "CREATE TABLE after_roles (z int)");
    drop((a, b));
    engine.shutdown();
    drop(engine);
    let engine = open(dir.path());
    let mut s = engine.connect(3, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, roles), want);
    engine.shutdown();
}

/// A transaction's DDL on a relation it made or renamed itself while other sessions commit
/// DDL (pg_regress's join_hash beside its group: CREATE TABLE AS, then ALTER TABLE ... SET in
/// one transaction). A command looks a relation up again once its lock is held, for one another
/// transaction dropped or renamed meanwhile: against the committed catalog alone, the
/// transaction's own new table read as dropped and its renamed one as renamed whenever anything
/// committed between its lookup and its lock ("relation \"wide\" does not exist").
#[test]
fn own_relations_beside_other_commits() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let steps = [("wide", "ALTER TABLE wide SET (parallel_workers = 2)"), ("renamed", "ALTER TABLE renamed SET (parallel_workers = 2)")];
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    let (done_tx, done) = std::sync::mpsc::channel::<Result<(), String>>();
    let first = {
        let engine = engine.clone();
        std::thread::spawn(move || {
            let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut a, "CREATE TABLE existing (id int)");
            run(&mut a, "BEGIN;\nCREATE TABLE wide AS SELECT 1 AS id;\nALTER TABLE existing RENAME TO renamed");
            done_tx.send(Ok(())).unwrap();
            for (_, sql) in steps {
                go_rx.recv().unwrap();
                done_tx.send(a.query(sql).map(|_| ()).map_err(|e| format!("{sql}: {e:?}"))).unwrap();
            }
            run(&mut a, "COMMIT");
        })
    };
    let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
    done.recv().unwrap().unwrap();
    for (n, (table, _)) in steps.into_iter().enumerate() {
        // (The first session's command held before its lock while this one commits DDL.)
        let _one = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        pg_engine::engine::hold_for_test(Some(&format!("relation lock {table} ShareUpdateExclusiveLock")));
        go.send(()).unwrap();
        let waited = std::time::Instant::now();
        while pg_engine::engine::held_for_test() == 0 && waited.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pg_engine::engine::held_for_test(), 1, "{table}: the command held before its lock");
        run(&mut b, &format!("CREATE TABLE other_{n} (x int)"));
        pg_engine::engine::hold_for_test(None);
        done.recv().unwrap().unwrap();
    }
    first.join().unwrap();
    assert_eq!(rows(&mut b, "SELECT relname, reloptions::text FROM pg_class WHERE relname IN ('wide', 'renamed') ORDER BY 1"), [
        "[Text(\"renamed\"), Text(\"{parallel_workers=2}\")]",
        "[Text(\"wide\"), Text(\"{parallel_workers=2}\")]",
    ]);
    engine.shutdown();
}

/// VACUUM, ANALYZE and REINDEX SCHEMA over many relations while another session drops one of
/// them: the dropped one is skipped, as 18.6's vacuum_open_relation and REINDEXOPT_MISSING_OK
/// skip it (silently where the command named no relation, with a warning where it named it),
/// and the command goes through. The first session is held before its lock of the table while
/// the second drops it; that lock then found it gone and failed the command ("relation \"gone\"
/// does not exist").
#[test]
fn maintenance_beside_a_drop() {
    // (The lock each takes of the table: the second session's DROP takes another, so it
    // isn't held.)
    for (sql, mode, warned) in [
        ("VACUUM", "ShareUpdateExclusiveLock", false),
        ("ANALYZE", "ShareUpdateExclusiveLock", false),
        ("REINDEX SCHEMA public", "ShareLock", false),
        ("VACUUM gone, kept", "ShareUpdateExclusiveLock", true),
        ("ANALYZE gone, kept", "ShareUpdateExclusiveLock", true),
    ] {
        let _one = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let engine = open(dir.path());
        let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut b, "CREATE TABLE gone (id int);\nCREATE INDEX gone_id ON gone (id);\nCREATE TABLE kept (id int);\nCREATE INDEX kept_id ON kept (id)");
        pg_engine::engine::hold_for_test(Some(&format!("relation lock gone {mode}")));
        let first = {
            let engine = engine.clone();
            std::thread::spawn(move || {
                let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
                let r = a.query(sql).map(|_| ()).map_err(|e| format!("{e:?}"));
                let notices: Vec<String> = a.notices.drain(..).map(|n| n.message.clone()).collect();
                (r, notices)
            })
        };
        let waited = std::time::Instant::now();
        while pg_engine::engine::held_for_test() == 0 && waited.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pg_engine::engine::held_for_test(), 1, "{sql}: held before its lock of gone");
        run(&mut b, "DROP TABLE gone");
        pg_engine::engine::hold_for_test(None);
        let (r, notices) = first.join().unwrap();
        r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        let warning = notices.iter().any(|n| n.contains("--- relation no longer exists"));
        assert_eq!(warning, warned, "{sql}: {notices:?}");
        drop(b);
        engine.shutdown();
    }
}

/// REFRESH MATERIALIZED VIEW is held before it locks the view's index, and another session commits DDL: the lock takes that
/// catalog in, and the view's query, bound before, counted as bound before its relations were locked (an internal error where
/// assertions are on).
#[test]
fn a_refresh_beside_others_ddl() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut b = engine.connect(2, "postgres", "postgres", "t").unwrap();
    run(&mut b, "CREATE TABLE src (id int);\nCREATE MATERIALIZED VIEW mv AS SELECT id FROM src;\nCREATE UNIQUE INDEX mv_id ON mv (id)");
    for (n, (sql, mode)) in [("REFRESH MATERIALIZED VIEW mv", "AccessExclusiveLock"), ("REFRESH MATERIALIZED VIEW CONCURRENTLY mv", "RowExclusiveLock")].into_iter().enumerate() {
        let _one = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        run(&mut b, &format!("INSERT INTO src VALUES ({n})"));
        pg_engine::engine::hold_for_test(Some(&format!("relation lock mv_id {mode}")));
        let first = {
            let engine = engine.clone();
            std::thread::spawn(move || engine.connect(1, "postgres", "postgres", "t").unwrap().query(sql).map(|_| ()).map_err(|e| format!("{e:?}")))
        };
        let waited = std::time::Instant::now();
        while pg_engine::engine::held_for_test() == 0 && waited.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(pg_engine::engine::held_for_test(), 1, "{sql}: held before its lock of the index");
        run(&mut b, &format!("CREATE TABLE other_{n} (x int)"));
        pg_engine::engine::hold_for_test(None);
        first.join().unwrap().unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(rows(&mut b, "SELECT id FROM mv").len(), n + 1, "{sql}");
    }
    drop(b);
    engine.shutdown();
}

/// DDL commits racing with the WAL fsynced (`Store::commit_grouped`: each appends under the
/// commit lock, the next one merges onto its catalog before it is published, and one fsync
/// covers several): every session's tables, indexes and comments are in the catalog every
/// session reads afterwards and in the one stored, after a restart and after a crash.
#[test]
fn group_committed_ddl_keeps_every_change() {
    for crash in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = |dir: &std::path::Path| EngineOptions {
            sync: true,
            ..options(dir)
        };
        let engine = Engine::open(opts(dir.path())).unwrap();
        let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
        for w in 0..4 {
            run(&mut s, &format!("CREATE TABLE g{w}_base (id int PRIMARY KEY, v text)"));
        }
        let threads: Vec<_> = (0..4)
            .map(|w| {
                let engine = engine.clone();
                std::thread::spawn(move || {
                    let mut s = engine.connect(10 + w, "postgres", "postgres", "t").unwrap();
                    for i in 0..25 {
                        run(&mut s, &format!("CREATE TABLE g{w}_{i} (id int PRIMARY KEY, v text)"));
                        run(&mut s, &format!("CREATE INDEX g{w}_{i}_v ON g{w}_{i} (v)"));
                        run(&mut s, &format!("COMMENT ON TABLE g{w}_{i} IS 'w{w} i{i}'"));
                        run(&mut s, &format!("ALTER TABLE g{w}_base ADD COLUMN c{i} int"));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let q = "SELECT (SELECT count(*) FROM pg_class WHERE relname ~ '^g[0-3]_[0-9]+(_v)?$'), \
                 (SELECT count(*) FROM pg_description d JOIN pg_class c ON c.oid = d.objoid WHERE c.relname ~ '^g'), \
                 (SELECT count(*) FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid WHERE c.relname ~ '^g[0-3]_base$' AND a.attnum > 0)";
        let want = vec!["[Int8(200), Int8(100), Int8(108)]".to_string()];
        assert_eq!(rows(&mut s, q), want);
        let before = catalog_of(&mut s);
        drop(s);
        if !crash {
            engine.shutdown();
        }
        drop(engine);
        let engine = Engine::open(opts(dir.path())).unwrap();
        let mut s = engine.connect(2, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, q), want, "crash: {crash}");
        assert_eq!(catalog_of(&mut s), before, "crash: {crash}");
        engine.shutdown();
    }
}
fn catalog_of(s: &mut Session) -> Vec<Vec<String>> {
    [
        "SELECT oid, relname, relkind, relnatts, relhasindex FROM pg_class WHERE oid >= 16384 ORDER BY oid",
        "SELECT attrelid, attnum, attname, atthasdef FROM pg_attribute WHERE attrelid >= 16384 ORDER BY 1, 2",
        "SELECT indexrelid, indrelid FROM pg_index WHERE indexrelid >= 16384 ORDER BY 1",
        "SELECT objoid, description FROM pg_description WHERE objoid >= 16384",
        "SELECT adrelid, pg_get_expr(adbin, adrelid) FROM pg_attrdef ORDER BY 1",
    ]
    .iter()
    .map(|q| rows(s, q))
    .collect()
}

/// The bytes a statement's commit writes for the catalog don't grow with the catalog.
#[test]
fn ddl_writes_dont_grow_with_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    let stmts = [
        "CREATE TABLE w (id int PRIMARY KEY, q text, y numeric(8,2))",
        "ALTER TABLE w ADD COLUMN x int NOT NULL DEFAULT 4",
        "CREATE INDEX w_x ON w (x)",
        "COMMENT ON TABLE w IS 'w'",
        "DROP TABLE w",
    ];
    let written = |s: &mut Session| -> Vec<u64> {
        stmts
            .iter()
            .map(|q| {
                let before = pg_engine::catalog::persist::bytes_written();
                run(s, q);
                pg_engine::catalog::persist::bytes_written() - before
            })
            .collect()
    };
    let add = |s: &mut Session, from: usize, to: usize| {
        for i in from..to {
            run(s, &format!("CREATE TABLE other{i} (a int PRIMARY KEY, b text DEFAULT 'x', c int CHECK (c > 0));\nCREATE INDEX ON other{i} (b)"));
        }
    };
    add(&mut s, 0, 5);
    let small = written(&mut s);
    add(&mut s, 5, 200);
    let large = written(&mut s);
    for ((q, a), b) in stmts.iter().zip(&small).zip(&large) {
        assert!(*a > 0, "{q}: nothing written");
        // (The header's counters may take a digit more.)
        assert!(*b <= a + 64, "{q}: {a} catalog bytes written with 5 other tables, {b} with 200");
    }
    engine.shutdown();
}

/// Sessions of two databases that read a system catalog at once: in each one makes its rows and the others
/// wait for them. (The databases shared the signal waited for, though not its mutex: as soon as sessions of
/// both waited, their statements failed with an internal error. Two parallel pg_dumps did.)
#[test]
fn two_databases_make_a_catalogs_rows_at_once() {
    let _one = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let engine = open(dir.path());
    let mut a = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut a, "CREATE DATABASE one;\nCREATE DATABASE two");
    let dbs = ["one", "two"].map(|db| engine.connect(2, db, "postgres", "t").unwrap());
    pg_engine::engine::hold_for_test(Some("rows of pg_proc in one|rows of pg_proc in two"));
    let readers: Vec<_> = (0..8)
        .map(|n| {
            let engine = engine.clone();
            let read = move || {
                let mut s = engine.connect(10 + n, ["one", "two"][n as usize % 2], "postgres", "t").unwrap();
                s.query("SELECT count(DISTINCT proname) > 1000 FROM pg_proc").map(|r| format!("{:?}", r[0].rows)).map_err(|e| e.message.clone())
            };
            std::thread::Builder::new().stack_size(64 << 20).spawn(read).unwrap()
        })
        .collect();
    let limit = std::time::Instant::now() + Duration::from_secs(30);
    let state = || (pg_engine::engine::held_for_test(), dbs.each_ref().map(|s| s.state.db.sys_rows.waiting()));
    while state() != (2, [3, 3]) && !readers.iter().any(|r| r.is_finished()) && std::time::Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(2));
    }
    let then = state();
    pg_engine::engine::hold_for_test(None);
    let read: Vec<_> = readers.into_iter().map(|r| r.join().unwrap_or_else(|_| Err("panicked".into()))).collect();
    assert_eq!(read, vec![Ok::<_, String>("[[Bool(true)]]".to_string()); 8]);
    assert_eq!(then, (2, [3, 3]), "one session of each database makes the rows, the others wait");
    drop((a, dbs));
    engine.shutdown();
}
