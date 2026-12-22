//! Two-phase commit across a restart: prepared transactions keep their writes, catalog
//! changes, locks and gids when the engine stops and opens again (their state records are in
//! their databases' stores), are recovered before any session connects, and finish there.
//! The SQL behaviour itself is golden `a71_twophase` (recorded from PostgreSQL).

mod common;

use common::{engine_query, render, statements};
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;

fn run(s: &mut Session, sql: &str) -> String {
    let mut out = String::new();
    for stmt in statements(sql) {
        out.push_str(&render(&stmt, &engine_query(s, &stmt)));
    }
    out
}

fn engine(dir: &std::path::Path, max_prepared: usize) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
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
        max_prepared_transactions: max_prepared,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

/// The rows of each statement of `sql` (rendered `a | b`; header lines carry `name:type`).
fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    run(s, sql)
        .lines()
        .filter(|l| !l.starts_with("> ") && !l.starts_with("-- ") && !l.is_empty() && !l.contains(':'))
        .map(str::to_string)
        .collect()
}

fn on_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap().join().unwrap();
}

/// Within the public namespace (2200), t and tbb hash to the same
/// persistent map bucket (99), so the shorter catalog key is a prefix.
/// The old directory was closed by 7a928238c8 after the same writes.
#[test]
fn prefix_catalog_keys_and_prepared_gids_survive_restart() {
    on_thread(|| {
        for legacy in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            if legacy {
                let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/prefix_keys.tar.gz");
                assert!(std::process::Command::new("tar").arg("xzf").arg(fixture).arg("-C").arg(dir.path()).status().unwrap().success());
            } else {
                let e = engine(dir.path(), 5);
                let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
                for sql in [
                    "CREATE TABLE t (i int)",
                    "CREATE TABLE tbb (i int)",
                    "INSERT INTO t VALUES (1)",
                    "INSERT INTO tbb VALUES (2)",
                    "BEGIN; INSERT INTO t VALUES (3); PREPARE TRANSACTION 'x'",
                    "BEGIN; INSERT INTO tbb VALUES (4); PREPARE TRANSACTION 'xx'",
                ] {
                    let out = run(&mut s, sql);
                    assert!(!out.contains("ERROR"), "{out}");
                }
                drop(s);
                e.shutdown();
            }
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            assert_eq!(rows(&mut s, "SELECT gid FROM pg_prepared_xacts ORDER BY gid"), ["x", "xx"]);
            assert_eq!(rows(&mut s, "SELECT * FROM t; SELECT * FROM tbb"), ["1", "2"]);
            let out = run(&mut s, "COMMIT PREPARED 'x'; COMMIT PREPARED 'xx'");
            assert!(!out.contains("ERROR"), "{out}");
            drop(s);
            e.shutdown();
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), ["0"]);
            assert_eq!(rows(&mut s, "SELECT * FROM t ORDER BY i; SELECT * FROM tbb ORDER BY i"), ["1", "3", "2", "4"]);
            drop(s);
            e.shutdown();
        }
    });
}

#[test]
fn prepared_transactions_survive_a_restart() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = engine(dir.path(), 5);
            let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut a, "CREATE DATABASE d2");
            let mut s = e.connect(2, "d2", "postgres", "t").unwrap();
            let out = run(
                &mut s,
                "CREATE TABLE t (id int PRIMARY KEY, v text);
                 INSERT INTO t VALUES (1, 'a'), (2, 'b');
                 BEGIN; UPDATE t SET v = 'x' WHERE id = 1; INSERT INTO t VALUES (3, 'c');
                 CREATE TABLE t2 (a int); INSERT INTO t2 VALUES (7); PREPARE TRANSACTION 'g1';
                 BEGIN; SELECT * FROM t WHERE id = 2 FOR SHARE; PREPARE TRANSACTION 'g2';",
            );
            assert!(!out.contains("ERROR"), "{out}");
            drop((a, s));
            e.shutdown();
        }
        let e = engine(dir.path(), 5);
        // Recovered at startup: listed from another database before d2 is connected to.
        let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(
            rows(&mut a, "SELECT gid, database FROM pg_prepared_xacts ORDER BY gid"),
            ["g1 | d2", "g2 | d2"]
        );
        let mut s = e.connect(2, "d2", "postgres", "t").unwrap();
        // Their writes are still not seen, and their locks still block.
        assert_eq!(rows(&mut s, "SELECT * FROM t ORDER BY id"), ["1 | a", "2 | b"]);
        let blocked = run(
            &mut s,
            "SELECT * FROM t WHERE id = 1 FOR UPDATE NOWAIT;
             SELECT * FROM t WHERE id = 2 FOR UPDATE NOWAIT;
             SET lock_timeout = '50ms'; INSERT INTO t VALUES (3, 'dup');
             BEGIN; LOCK TABLE t IN ACCESS EXCLUSIVE MODE NOWAIT; ROLLBACK;
             SELECT * FROM t WHERE id = 2 FOR KEY SHARE NOWAIT",
        );
        assert_eq!(blocked.matches("could not obtain lock on row").count(), 2, "{blocked}");
        assert!(blocked.contains("canceling statement due to lock timeout"), "{blocked}");
        assert!(blocked.contains("could not obtain lock on relation \"t\""), "{blocked}");
        assert!(blocked.contains("2 | b"), "{blocked}");
        // A gid stays taken.
        let dup = run(&mut s, "RESET lock_timeout; BEGIN; PREPARE TRANSACTION 'g1'");
        assert!(dup.contains("transaction identifier \"g1\" is already in use"), "{dup}");
        let out = run(&mut s, "COMMIT PREPARED 'g1'; ROLLBACK PREPARED 'g2'");
        assert!(!out.contains("ERROR"), "{out}");
        assert_eq!(rows(&mut s, "SELECT * FROM t ORDER BY id"), ["1 | x", "2 | b", "3 | c"]);
        assert_eq!(rows(&mut s, "SELECT * FROM t2"), ["7"]);
        assert_eq!(rows(&mut s, "SELECT * FROM t WHERE id = 2 FOR UPDATE NOWAIT"), ["2 | b"]);
        assert_eq!(rows(&mut a, "SELECT count(*) FROM pg_prepared_xacts"), ["0"]);
        // A database with a prepared transaction can't be dropped.
        run(&mut s, "BEGIN; INSERT INTO t VALUES (4, 'd'); PREPARE TRANSACTION 'g3'");
        drop(s);
        let busy = run(&mut a, "DROP DATABASE d2");
        assert!(busy.contains("There is 1 prepared transaction using the database."), "{busy}");
        drop(a);
        e.shutdown();
        // Gone for good once finished: nothing left after another restart.
        let e = engine(dir.path(), 5);
        let mut s = e.connect(3, "d2", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, "SELECT gid FROM pg_prepared_xacts"), ["g3"]);
        run(&mut s, "COMMIT PREPARED 'g3'");
        drop(s);
        e.shutdown();
        let e = engine(dir.path(), 5);
        let mut s = e.connect(4, "d2", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_prepared_xacts"), ["0"]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["4"]);
        drop(s);
        e.shutdown();
    });
}

/// An index a prepared transaction built, committed after a restart between PREPARE and COMMIT
/// PREPARED: a snapshot taken before the COMMIT PREPARED reads the table's rows (roll's index
/// entries are the commit's, so it plans without the index); 499 as PostgreSQL 18.6 reads
/// through its index. Before, the state record didn't name the index and the snapshot read
/// nothing through it. (Without a restart: isolation spec roll-prepared-ddl-snapshots.)
#[test]
fn prepared_index_and_older_snapshots_after_a_restart() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            let out = run(
                &mut s,
                "CREATE TABLE t (a int, b int); INSERT INTO t SELECT g, g FROM generate_series(1, 1000) g;
                 BEGIN; CREATE INDEX t_b ON t (b); PREPARE TRANSACTION 'g1'",
            );
            assert!(!out.contains("ERROR"), "{out}");
            drop(s);
            e.shutdown();
        }
        let e = engine(dir.path(), 5);
        let mut old = e.connect(1, "postgres", "postgres", "t").unwrap();
        let mut s = e.connect(2, "postgres", "postgres", "t").unwrap();
        let q = "SELECT count(*) FROM t WHERE b < 500";
        run(&mut old, "SET enable_seqscan = off; SET enable_bitmapscan = off; BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1");
        assert!(!run(&mut s, "COMMIT PREPARED 'g1'").contains("ERROR"));
        assert_eq!(rows(&mut old, q), ["499"]);
        run(&mut old, "COMMIT");
        assert_eq!(rows(&mut old, q), ["499"]);
        assert!(run(&mut old, &format!("EXPLAIN (COSTS OFF) {q}")).contains("using t_b"));
        drop((old, s));
        e.shutdown();
    });
}

/// A prepared transaction that changed the cluster-wide catalog (roles) finishes after a
/// restart, also when other transactions changed roles and databases meanwhile: committed,
/// its roles are there with what it gave them; rolled back, they aren't.
#[test]
fn prepared_role_changes_finish_after_a_restart() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = engine(dir.path(), 5);
            let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
            let out = run(
                &mut a,
                "CREATE ROLE regress_tp_w;
                 BEGIN; CREATE ROLE regress_tp_q LOGIN; ALTER ROLE regress_tp_w CONNECTION LIMIT 3;
                 CREATE TABLE tp (i int); PREPARE TRANSACTION 'r1';
                 BEGIN; CREATE ROLE regress_tp_gone; PREPARE TRANSACTION 'r2';
                 CREATE ROLE regress_tp_z; CREATE DATABASE regress_tp_db; DROP DATABASE regress_tp_db;",
            );
            assert!(!out.contains("ERROR"), "{out}");
            drop(a);
            e.shutdown();
        }
        let e = engine(dir.path(), 5);
        let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
        let out = run(&mut a, "COMMIT PREPARED 'r1'; ROLLBACK PREPARED 'r2'");
        assert!(!out.contains("ERROR"), "{out}");
        assert_eq!(
            rows(&mut a, "SELECT rolname, rolcanlogin, rolconnlimit FROM pg_roles WHERE rolname LIKE 'regress_tp%' ORDER BY 1"),
            ["regress_tp_q | t | -1", "regress_tp_w | f | 3", "regress_tp_z | f | -1"]
        );
        assert_eq!(rows(&mut a, "SELECT count(*) FROM tp"), ["0"]);
        run(&mut a, "DROP TABLE tp; DROP ROLE regress_tp_q; DROP ROLE regress_tp_w; DROP ROLE regress_tp_z");
        drop(a);
        e.shutdown();
    });
}

/// Finishing a detached prepared transaction must not clear the bookkeeping of a newer
/// transaction on the same backend. Both pg_locks and a strong waiter can transfer the
/// newer transaction's fast-path holds before COMMIT/ROLLBACK PREPARED runs elsewhere.
#[test]
fn prepared_finish_preserves_reused_backend_lock_owners() {
    on_thread(|| {
        for finish in ["COMMIT", "ROLLBACK"] {
            for strong_waiter in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let e = engine(dir.path(), 5);
                let mut a = e.connect(1, "postgres", "postgres", "holder").unwrap();
                let mut finisher = e.connect(2, "postgres", "postgres", "finisher").unwrap();
                let mut observer = e.connect(3, "postgres", "postgres", "observer").unwrap();
                let checked = |s: &mut Session, sql: &str| {
                    let out = run(s, sql);
                    assert!(!out.contains("ERROR"), "{finish}, strong={strong_waiter}: {out}");
                };
                checked(&mut a, "CREATE TABLE t (id int); CREATE TABLE t2 (id int); INSERT INTO t2 VALUES (1)");
                checked(&mut a, "BEGIN; SELECT * FROM t; PREPARE TRANSACTION 'reuse'; BEGIN; SELECT * FROM t2");
                let waiter = if strong_waiter {
                    let e = e.clone();
                    let waiter = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                        let mut w = e.connect(4, "postgres", "postgres", "waiter").unwrap();
                        let out = run(&mut w, "SET lock_timeout = '5s'; BEGIN; LOCK TABLE t2 IN ACCESS EXCLUSIVE MODE; COMMIT");
                        assert!(!out.contains("ERROR"), "{out}");
                    }).unwrap();
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    loop {
                        // Unlike pg_locks, pg_blocking_pids does not itself transfer every
                        // fast-path hold: the waiting strong request must do the transfer.
                        if rows(&mut observer, "SELECT pg_blocking_pids(4)::text") == ["{1}"] {
                            break;
                        }
                        assert!(std::time::Instant::now() < deadline, "strong waiter did not block on backend 1");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Some(waiter)
                } else {
                    assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_locks WHERE pid = 1 AND relation = 't2'::regclass AND granted"), ["1"]);
                    None
                };
                checked(&mut finisher, &format!("{finish} PREPARED 'reuse'"));
                if strong_waiter {
                    assert_eq!(rows(&mut observer, "SELECT pg_blocking_pids(4)::text"), ["{1}"]);
                }
                checked(&mut a, "COMMIT");
                if let Some(waiter) = waiter {
                    waiter.join().unwrap();
                    assert_eq!(rows(&mut observer, "SELECT pg_blocking_pids(4)::text"), ["{}"]);
                }
                assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_locks WHERE pid = 1 AND locktype IN ('relation', 'transactionid', 'virtualxid')"), ["0"], "{finish}, strong={strong_waiter}");
                checked(&mut observer, "SET statement_timeout = '2s'; CREATE INDEX CONCURRENTLY t2_i ON t2 (id)");
                checked(&mut observer, "BEGIN; LOCK TABLE t, t2 IN ACCESS EXCLUSIVE MODE NOWAIT; COMMIT");
                assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_prepared_xacts"), ["0"]);
                drop((a, finisher, observer));
                e.shutdown();
            }
        }
    });
}

/// Prepared locks outlive the preparing session and wake existing relation/transaction
/// waiters when another session finishes the prepared transaction, without a restart.
#[test]
fn prepared_waiters_wake_after_finish_and_disconnect() {
    on_thread(|| {
        for finish in ["COMMIT", "ROLLBACK"] {
            for disconnect in [false, true] {
                for row_waiter in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let e = engine(dir.path(), 5);
                    let mut a = e.connect(1, "postgres", "postgres", "preparer").unwrap();
                    let mut finisher = e.connect(2, "postgres", "postgres", "finisher").unwrap();
                    let mut observer = e.connect(3, "postgres", "postgres", "observer").unwrap();
                    let checked = |s: &mut Session, sql: &str| {
                        let out = run(s, sql);
                        assert!(!out.contains("ERROR"), "{finish}, disconnect={disconnect}, row={row_waiter}: {out}");
                    };
                    checked(&mut a, "CREATE TABLE t (id int PRIMARY KEY, v int); INSERT INTO t VALUES (1, 1)");
                    checked(&mut a, "BEGIN; UPDATE t SET v = 10 WHERE id = 1; PREPARE TRANSACTION 'wake'");
                    let preparer = if disconnect { drop(a); None } else { Some(a) };
                    assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_prepared_xacts WHERE gid = 'wake'"), ["1"]);
                    let e2 = e.clone();
                    let waiter = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                        let mut w = e2.connect(4, "postgres", "postgres", "waiter").unwrap();
                        let wait = if row_waiter {
                            "UPDATE t SET v = v + 100 WHERE id = 1"
                        } else {
                            "LOCK TABLE t IN ACCESS EXCLUSIVE MODE"
                        };
                        let out = run(&mut w, &format!("SET lock_timeout = '5s'; BEGIN; {wait}; COMMIT"));
                        assert!(!out.contains("ERROR"), "{out}");
                    }).unwrap();
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    loop {
                        if rows(&mut observer, "SELECT pg_blocking_pids(4)::text") == ["{0}"] {
                            break;
                        }
                        assert!(std::time::Instant::now() < deadline, "waiter did not block on prepared transaction");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    checked(&mut finisher, &format!("{finish} PREPARED 'wake'"));
                    waiter.join().unwrap();
                    assert_eq!(rows(&mut observer, "SELECT pg_blocking_pids(4)::text"), ["{}"]);
                    assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_prepared_xacts"), ["0"]);
                    assert_eq!(rows(&mut observer, "SELECT count(*) FROM pg_locks WHERE pid IS NULL AND locktype IN ('relation', 'transactionid', 'virtualxid')"), ["0"]);
                    let expected = if finish == "COMMIT" { 10 } else { 1 } + if row_waiter { 100 } else { 0 };
                    assert_eq!(rows(&mut observer, "SELECT v FROM t WHERE id = 1"), [expected.to_string()]);
                    checked(&mut observer, "SET statement_timeout = '2s'; CREATE INDEX CONCURRENTLY t_v ON t (v)");
                    checked(&mut observer, "BEGIN; LOCK TABLE t IN ACCESS EXCLUSIVE MODE NOWAIT; COMMIT");
                    drop((preparer, finisher, observer));
                    e.shutdown();
                }
            }
        }
    });
}
