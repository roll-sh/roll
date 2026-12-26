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

/// A statement kept since before a transaction with DDL that was prepared: its COMMIT PREPARED gives the catalog a version that
/// the plan kept from within the transaction doesn't stand on, and it is made again, not looked at over and over.
#[test]
fn kept_statements_go_on_after_a_commit_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path(), 2);
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    s.query("CREATE TABLE t (a int PRIMARY KEY, b int); INSERT INTO t VALUES (1, 1), (2, 2); CREATE TABLE p (i int);
        PREPARE k AS SELECT count(*) FROM t; PREPARE u AS UPDATE t SET b = b + 1 WHERE a = 1").unwrap();
    let each = |s: &mut Session| {
        for sql in ["EXECUTE k", "EXECUTE u", "SELECT sum(b) FROM t WHERE a = 1"] {
            s.query(sql).unwrap_or_else(|e| panic!("{sql}: {} {}", e.code, e.message));
        }
    };
    (0..6).for_each(|_| each(&mut s));
    for (k, end) in ["COMMIT", "ROLLBACK", "COMMIT"].into_iter().enumerate() {
        s.query(&format!("BEGIN; CREATE TABLE q{k} (i int)")).unwrap();
        s.query("EXECUTE k; SELECT sum(b) FROM t WHERE a = 1").unwrap();
        s.query("PREPARE TRANSACTION 'p'").unwrap();
        s.query(&format!("{end} PREPARED 'p'")).unwrap();
        (0..2).for_each(|_| each(&mut s));
    }
    assert_eq!(rows(&mut s, "SELECT b FROM t WHERE a = 1"), ["13"]);
    drop(s);
    e.shutdown();
}

/// PREPARE TRANSACTION takes the portals bound in the transaction, as COMMIT does
/// (PreCommit_Portals).
#[test]
fn prepare_transaction_drops_portals() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path(), 1);
        let mut s = e.connect(1, "postgres", "postgres", "postgres").unwrap();
        let bind = |s: &mut Session| {
            s.parse_message("", "SELECT 1", &[]).unwrap();
            s.bind_message("p", "", Vec::new(), &[], Vec::new(), false).unwrap();
        };
        s.query("BEGIN").unwrap();
        bind(&mut s);
        s.query("PREPARE TRANSACTION 'g'").unwrap();
        s.query("BEGIN").unwrap();
        bind(&mut s);
        s.query("ROLLBACK").unwrap();
        s.query("ROLLBACK PREPARED 'g'").unwrap();
    });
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

/// The rows a prepared transaction has under an exclusion constraint are waited for after a restart
/// too: before, one with the same value went in beside them.
#[test]
fn prepared_rows_of_an_exclusion_constraint_hold_after_a_restart() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            let out = run(
                &mut s,
                "CREATE TABLE x (id int, a int, EXCLUDE USING btree (a WITH =)); INSERT INTO x VALUES (1, 1), (2, 2);
                 BEGIN; INSERT INTO x VALUES (3, 7); UPDATE x SET a = 8 WHERE id = 1; PREPARE TRANSACTION 'g1'",
            );
            assert!(!out.contains("ERROR"), "{out}");
            drop(s);
            e.shutdown();
        }
        let e = engine(dir.path(), 5);
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        for a in [7, 8, 1] {
            let out = run(&mut s, &format!("SET lock_timeout = '50ms'; INSERT INTO x VALUES (4, {a})"));
            assert!(out.contains("canceling statement due to lock timeout"), "{a}: {out}");
        }
        assert!(!run(&mut s, "COMMIT PREPARED 'g1'").contains("ERROR"));
        for (a, taken) in [(7, true), (8, true), (1, false)] {
            let out = run(&mut s, &format!("INSERT INTO x VALUES (4, {a})"));
            assert_eq!(out.contains("conflicting key value violates exclusion constraint"), taken, "{a}: {out}");
        }
        assert_eq!(rows(&mut s, "SELECT * FROM x ORDER BY id"), ["1 | 8", "2 | 2", "3 | 7", "4 | 1"]);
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
/// its roles are there with what it gave them; rolled back, they aren't. What it gave a database
/// is so too.
#[test]
fn prepared_role_changes_finish_after_a_restart() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = engine(dir.path(), 5);
            let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
            let out = run(
                &mut a,
                "CREATE ROLE regress_tp_w; CREATE DATABASE regress_tp_d; CREATE DATABASE regress_tp_e;
                 BEGIN; CREATE ROLE regress_tp_q LOGIN; ALTER ROLE regress_tp_w CONNECTION LIMIT 3;
                 ALTER DATABASE regress_tp_d CONNECTION LIMIT 4;
                 CREATE TABLE tp (i int); PREPARE TRANSACTION 'r1';
                 BEGIN; CREATE ROLE regress_tp_gone; ALTER DATABASE regress_tp_e OWNER TO regress_tp_gone; PREPARE TRANSACTION 'r2';
                 CREATE ROLE regress_tp_z; CREATE DATABASE regress_tp_db; DROP DATABASE regress_tp_db;",
            );
            assert!(!out.contains("ERROR"), "{out}");
            drop(a);
            e.shutdown();
        }
        let e = engine(dir.path(), 5);
        let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
        let database = "SELECT pg_get_userbyid(datdba), datconnlimit FROM pg_database WHERE datname = 'regress_tp_d'";
        assert_eq!(rows(&mut a, database), ["postgres | -1"]);
        let out = run(&mut a, "COMMIT PREPARED 'r1'; ROLLBACK PREPARED 'r2'");
        assert!(!out.contains("ERROR"), "{out}");
        assert_eq!(rows(&mut a, database), ["postgres | 4"]);
        assert_eq!(rows(&mut a, &database.replace("tp_d", "tp_e")), ["postgres | -1"]);
        assert_eq!(
            rows(&mut a, "SELECT rolname, rolcanlogin, rolconnlimit FROM pg_roles WHERE rolname LIKE 'regress_tp%' ORDER BY 1"),
            ["regress_tp_q | t | -1", "regress_tp_w | f | 3", "regress_tp_z | f | -1"]
        );
        assert_eq!(rows(&mut a, "SELECT count(*) FROM tp"), ["0"]);
        run(&mut a, "DROP TABLE tp; DROP DATABASE regress_tp_d; DROP DATABASE regress_tp_e; DROP ROLE regress_tp_q; DROP ROLE regress_tp_w; DROP ROLE regress_tp_z");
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

/// Replay just the GID entry, simulating a lost deletion. An independent
/// record must still authorize finishing it, including after compaction.
#[test]
fn a_finished_gid_alone_cannot_be_replayed() {
    on_thread(|| {
        for finish in ["ROLLBACK", "COMMIT"] {
            let dir = tempfile::tempdir().unwrap();
            let xid;
            let key = pg_engine::txn::twophase::record_key("once");
            {
                let e = engine(dir.path(), 5);
                let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
                s.query("CREATE TABLE t(i int)").unwrap();
                s.query("BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION 'once'").unwrap();
                xid = s.state.db.twophase().list()[0].xid;
                let store = s.state.db.store.clone();
                let state = store.get(&key, store.visible_ts()).unwrap().unwrap();
                s.query(&format!("{finish} PREPARED 'once'")).unwrap();
                store.commit(vec![(key, Some(state))], |_| Ok(())).unwrap();
                store.flush_memtables().unwrap();
                store.compact().unwrap();
                drop(s);
                e.shutdown();
            }
            let e = engine(dir.path(), 5);
            let mut s = e.connect(2, "postgres", "postgres", "finish").unwrap();
            assert!(rows(&mut s, "SELECT gid FROM pg_prepared_xacts").is_empty(), "{finish}");
            for again in ["COMMIT", "ROLLBACK"] {
                let err = s.query(&format!("{again} PREPARED 'once'")).err().unwrap();
                assert_eq!(err.code, "42704");
            }
            s.query("BEGIN; INSERT INTO t VALUES (2); PREPARE TRANSACTION 'once'").unwrap();
            assert_ne!(s.state.db.twophase().list()[0].xid, xid);
            s.query("COMMIT PREPARED 'once'").unwrap();
            let expected = if finish == "COMMIT" { vec!["1", "2"] } else { vec!["2"] };
            assert_eq!(rows(&mut s, "SELECT i FROM t ORDER BY i"), expected);
            drop(s);
            e.shutdown();
        }
    });
}

fn witness(xid: u64) -> Vec<u8> {
    [0x2cu64.to_be_bytes(), xid.to_be_bytes()].concat()
}

#[test]
fn prepared_wal_pairs_the_state_and_witness() {
    use pg_engine::storage::wal;
    on_thread(|| {
        for (finish, len) in [("COMMIT", 4), ("ROLLBACK", 199)] {
            let dir = tempfile::tempdir().unwrap();
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "wal").unwrap();
            let gid = "g".repeat(len);
            s.query(&format!("BEGIN READ ONLY; SELECT 1; PREPARE TRANSACTION '{gid}'")).unwrap();
            let info = s.state.db.twophase().list().pop().unwrap();
            s.query(&format!("{finish} PREPARED '{gid}'")).unwrap();

            let store = &s.state.db.store;
            let name = pg_engine::txn::twophase::record_key(&gid);
            let pending = witness(info.xid);
            let mut records = vec![];
            for seq in wal::list(store.dir()).unwrap() {
                wal::replay(&wal::wal_path(store.dir(), seq), |ts, entries| {
                    if entries.iter().any(|(k, _)| k == &name || k == &pending) {
                        records.push((ts, entries));
                    }
                }).unwrap();
            }
            assert_eq!(records.len(), 2);
            let scratch = tempfile::tempdir().unwrap();
            let mut writer = wal::WalWriter::create(scratch.path(), 1, false).unwrap();
            for (i, (ts, mut entries)) in records.into_iter().enumerate() {
                let value = |key: &[u8]| entries.iter().find(|(k, _)| k == key).unwrap().1.as_deref();
                if i == 0 {
                    assert!(value(&name).unwrap().starts_with(b"R2PC\x02"));
                    let identity = [&info.db.to_le_bytes()[..], &info.prepared_at.to_le_bytes(), gid.as_bytes()].concat();
                    assert_eq!(value(&pending).unwrap(), identity);
                } else {
                    assert!(value(&name).is_none() && value(&pending).is_none());
                }
                // Compare encoded lengths before any sector padding.
                let start = writer.bytes;
                writer.append(ts, &entries);
                let full = writer.bytes - start;
                entries.retain(|(k, _)| k != &pending);
                let start = writer.bytes;
                writer.append(ts, &entries);
                let bare = writer.bytes - start;
                eprintln!("{finish} gid={len} record={i}: {bare} -> {full}");
                assert_eq!(full - bare, if i == 0 { 30 + len as u64 + u64::from(len >= 115) } else { 18 });
            }
            drop(s);
            e.shutdown();
        }
    });
}

#[test]
fn prepared_transaction_blocks_template_copy() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path(), 5);
        let mut admin = e.connect(1, "postgres", "postgres", "admin").unwrap();
        admin.query("CREATE DATABASE tpl").unwrap();
        for (db, sql) in [("tpl", "CREATE DATABASE d2 TEMPLATE tpl"), ("template1", "CREATE DATABASE d3")] {
            let mut s = e.connect(2, db, "postgres", "prepare").unwrap();
            s.query("BEGIN; CREATE TABLE t(i int); PREPARE TRANSACTION 'p'").unwrap();
            drop(s);
            let err = admin.query(sql).err().unwrap_or_else(|| panic!("copied {db} with a pending transaction"));
            assert_eq!(err.code, "55006");
            assert_eq!(err.message, format!("source database \"{db}\" is being accessed by other users"));
            assert_eq!(err.detail.as_deref(), Some("There is 1 prepared transaction using the database."));
            let mut s = e.connect(3, db, "postgres", "finish").unwrap();
            s.query("ROLLBACK PREPARED 'p'").unwrap();
            drop(s);
            admin.query(sql).unwrap();
        }
        drop(admin);
        e.shutdown();
    });
}

#[test]
fn failed_prepared_recovery_retries_the_unlogged_reset() {
    use pg_engine::storage::{Store, StoreOptions};
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let (key, identity) = {
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
            s.query("CREATE UNLOGGED TABLE u(i int); CREATE TABLE t(i int)").unwrap();
            s.query("BEGIN; INSERT INTO u VALUES (1); INSERT INTO t VALUES (2); PREPARE TRANSACTION 'p'").unwrap();
            let key = witness(s.state.db.twophase().list()[0].xid);
            let store = &s.state.db.store;
            let identity = store.get(&key, store.visible_ts()).unwrap().unwrap();
            store.commit(vec![(key.clone(), Some(bytes::Bytes::new()))], |_| Ok(())).unwrap();
            drop(s);
            e.shutdown();
            (key, identity)
        };
        // Simulate crash recovery on demand. Leave the database out of
        // the eager-open list so the retry runs on the same engine.
        let path = dir.path().join("databases.json");
        let mut registry: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        registry["running"] = true.into();
        registry["prepared_dbs"] = serde_json::json!([]);
        std::fs::write(path, serde_json::to_vec(&registry).unwrap()).unwrap();
        let e = engine(dir.path(), 5);
        let err = e.connect(2, "postgres", "postgres", "first").err().unwrap();
        assert_eq!(err.code, "XX001");
        let opts = StoreOptions { background: false, sync: false, ..Default::default() };
        let store = Store::open(&dir.path().join("base/5"), opts).unwrap();
        store.commit(vec![(key, Some(identity))], |_| Ok(())).unwrap();
        store.close().unwrap();
        drop(store);
        let mut s = e.connect(3, "postgres", "postgres", "retry").unwrap();
        s.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(rows(&mut s, "SELECT count(*) FROM u; SELECT i FROM t"), ["0", "2"]);
        drop(s);
        e.shutdown();
    });
}

#[test]
fn orphan_or_mismatched_prepared_identity_blocks_recovery() {
    on_thread(|| {
        for damage in ["orphan", "gid", "database", "time", "key"] {
            let dir = tempfile::tempdir().unwrap();
            let xid;
            {
                let e = engine(dir.path(), 5);
                let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
                s.query("BEGIN; CREATE TABLE t(i int); PREPARE TRANSACTION 'p'").unwrap();
                let info = s.state.db.twophase().list().pop().unwrap();
                xid = info.xid;
                let key = witness(info.xid);
                let name = pg_engine::txn::twophase::record_key("p");
                let store = &s.state.db.store;
                let entry = match damage {
                    "orphan" => (name, None),
                    "key" => (pg_engine::txn::twophase::record_key("q"), store.get(&name, store.visible_ts()).unwrap()),
                    _ => {
                        let mut v = store.get(&key, store.visible_ts()).unwrap().unwrap().to_vec();
                        v[match damage { "database" => 0, "time" => 4, _ => 12 }] ^= 1;
                        (key, Some(v.into()))
                    }
                };
                store.commit(vec![entry], |_| Ok(())).unwrap();
                drop(s);
                e.shutdown();
            }
            let err = Engine::open(EngineOptions {
                data_dir: dir.path().to_owned(), max_prepared_transactions: 5, ..Default::default()
            }).err().unwrap();
            assert_eq!(err.code, "XX001", "{damage}: {err:?}");
            assert!(err.message.ends_with(&format!("in database \"postgres\", xid {xid}, GID \"p\"")), "{err:?}");
        }
    });
}

#[test]
fn a_live_prepared_transaction_cannot_lose_its_witness() {
    on_thread(|| {
        for finish in ["ROLLBACK", "COMMIT"] {
            let dir = tempfile::tempdir().unwrap();
            let e = engine(dir.path(), 5);
            let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
            s.query("BEGIN; CREATE TABLE t(i int); PREPARE TRANSACTION 'p'").unwrap();
            let tp = s.state.db.twophase();
            let info = tp.list().pop().unwrap();
            let store = s.state.db.store.clone();
            store.commit(vec![(witness(info.xid), None)], |_| Ok(())).unwrap();
            // The owner check still runs before the live witness read.
            assert_eq!(tp.lock("p", info.owner + 1, false, info.db).err().unwrap().code, "42501");
            let err = s.query(&format!("{finish} PREPARED 'p'")).err().unwrap();
            assert_eq!(err.code, "XX001");
            assert_eq!(tp.vxids().len(), 1);
            assert_eq!(tp.lock("p", info.owner, false, info.db).err().unwrap().code, "55000");
            assert_eq!(store.commit(vec![(witness(info.xid), None)], |_| Ok(())).unwrap_err().code, "57P02");
            drop(s);
            e.shutdown();
        }
    });
}

#[test]
fn only_one_session_can_finish_a_spilled_prepare() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let e = pg_engine::storage::with_txn_spill_bytes(4096, || engine(dir.path(), 5));
            let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
            s.query("CREATE TABLE t(i int, v text)").unwrap();
            s.query("BEGIN; INSERT INTO t SELECT i, repeat('x', 160) FROM generate_series(1,3000) i; PREPARE TRANSACTION 'p'").unwrap();
            drop(s);
            e.shutdown();
        }
        let e = pg_engine::storage::with_txn_spill_bytes(4096, || engine(dir.path(), 5));
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let finishers = [(1, "COMMIT"), (2, "ROLLBACK")].map(|(id, finish)| {
            let e = e.clone();
            let gate = gate.clone();
            std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                let mut s = e.connect(id, "postgres", "postgres", finish).unwrap();
                gate.wait();
                s.query(&format!("{finish} PREPARED 'p'")).err().map(|e| e.code)
            }).unwrap()
        });
        let [commit, rollback] = finishers.map(|f| f.join().unwrap());
        assert_ne!(commit.is_none(), rollback.is_none());
        assert!(matches!(commit.or(rollback), Some("55000" | "42704")));
        let mut s = e.connect(3, "postgres", "postgres", "check").unwrap();
        assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), [if commit.is_none() { "3000" } else { "0" }]);
        assert!(rows(&mut s, "SELECT gid FROM pg_prepared_xacts").is_empty());
        drop(s);
        e.shutdown();
    });
}

#[test]
fn witness_read_error_preserves_the_claimed_transaction_for_retry() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path(), 5);
        let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
        s.query("CREATE TABLE t(i int)").unwrap();
        s.query("BEGIN; INSERT INTO t VALUES (1); PREPARE TRANSACTION 'p'").unwrap();
        let store = &s.state.db.store;
        let tp = s.state.db.twophase();
        let info = tp.list().pop().unwrap();
        let key = witness(info.xid);
        let value = store.get(&key, store.visible_ts()).unwrap().unwrap();
        // Put the witness in a fresh, uncached block by itself.
        store.flush_memtables().unwrap();
        store.commit(vec![(key, Some(value))], |_| Ok(())).unwrap();
        store.flush_memtables().unwrap();
        let path = std::fs::read_dir(store.dir()).unwrap().map(|p| p.unwrap().path())
            .filter(|p| p.extension().is_some_and(|s| s == "sst")).max().unwrap();
        let good = std::fs::read(&path).unwrap();
        let mut bad = good.clone();
        bad[0] ^= 1;
        std::fs::write(&path, bad).unwrap();
        let err = tp.lock("p", info.owner, false, info.db).err().unwrap();
        assert_eq!(err.code, "XX001");
        assert!(err.message.contains("checksum"), "{err:?}");
        assert_eq!(tp.vxids().len(), 1);
        std::fs::write(path, good).unwrap();
        s.query("COMMIT PREPARED 'p'").unwrap();
        assert_eq!(rows(&mut s, "SELECT i FROM t"), ["1"]);
        drop(s);
        e.shutdown();
    });
}

#[test]
fn decoding_reports_only_the_committed_prepared_writes() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let open = || Engine::open(EngineOptions {
            data_dir: dir.path().to_owned(), max_prepared_transactions: 5,
            settings: vec![("wal_level".into(), "logical".into()), ("max_replication_slots".into(), "4".into())],
            ..Default::default()
        }).unwrap();
        {
            let e = open();
            let mut s = e.connect(1, "postgres", "postgres", "prepare").unwrap();
            s.query("CREATE TABLE t(v text)").unwrap();
            s.query("SELECT pg_create_logical_replication_slot('s', 'test_decoding')").unwrap();
            for gid in ["keep", "discard"] {
                s.query(&format!("BEGIN; INSERT INTO t VALUES ('{gid}'); PREPARE TRANSACTION '{gid}'")).unwrap();
            }
            drop(s);
            e.shutdown();
        }
        let e = open();
        let mut s = e.connect(1, "postgres", "postgres", "finish").unwrap();
        s.query("COMMIT PREPARED 'keep'").unwrap();
        s.query("ROLLBACK PREPARED 'discard'").unwrap();
        let get = "SELECT data FROM pg_logical_slot_get_changes('s', NULL, NULL, 'skip-empty-xacts', '1')";
        let changes = s.query(get).unwrap().pop().unwrap().rows;
        assert_eq!(changes.len(), 3, "{changes:?}");
        assert!(format!("{:?}", changes[1]).contains("'keep'"), "{changes:?}");
        assert!(s.query(get).unwrap().pop().unwrap().rows.is_empty());
        drop(s);
        e.shutdown();
    });
}

/// The objects and catalog rows a prepared transaction changed stay locked, after a restart too: who
/// changes one of them waits (and here gives up), and has it once the transaction is finished.
#[test]
fn a_prepared_transaction_keeps_what_its_ddl_locked() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut e = engine(dir.path(), 5);
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        let out = run(
            &mut s,
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE FUNCTION g() RETURNS int LANGUAGE sql AS 'SELECT 1';
             CREATE TYPE en AS ENUM ('a'); CREATE ROLE regress_tp_r;
             BEGIN; CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 3'; ALTER FUNCTION g() RENAME TO h;
             ALTER TYPE en ADD VALUE 'b'; ALTER ROLE regress_tp_r CREATEDB; PREPARE TRANSACTION 'x'",
        );
        assert!(!out.contains("ERROR"), "{out}");
        let others = [
            "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 2'",
            "COMMENT ON FUNCTION g() IS 'c'",
            "ALTER TYPE en ADD VALUE 'c'",
            "ALTER ROLE regress_tp_r CREATEROLE",
        ];
        for restart in [false, true] {
            if restart {
                drop(s);
                e.shutdown();
                e = engine(dir.path(), 5);
                s = e.connect(1, "postgres", "postgres", "t").unwrap();
            }
            for sql in others {
                let out = run(&mut s, &format!("SET lock_timeout = 50; {sql}; RESET lock_timeout"));
                assert!(out.contains("55P03"), "{sql}, {restart}: {out}");
            }
        }
        let out = run(&mut s, "COMMIT PREPARED 'x'");
        assert!(!out.contains("ERROR"), "{out}");
        for sql in others {
            let out = run(&mut s, sql);
            assert_eq!(out.contains("ERROR"), sql.contains("g()"), "{sql}: {out}");
        }
        assert_eq!(rows(&mut s, "SELECT f(); SELECT enum_range(NULL::en); DROP ROLE regress_tp_r"), ["2", "{a,b,c}"]);
        drop(s);
        e.shutdown();
    });
}

/// A prepared transaction's new sequence file (ALTER SEQUENCE, with the values it drew) is
/// current from COMMIT PREPARED on, in the same process and after a restart, and gone with
/// ROLLBACK PREPARED.
#[test]
fn prepared_sequence_restarts_finish_with_their_transaction() {
    on_thread(|| {
        for restart in [false, true] {
            for (finish, next) in [("COMMIT", "901"), ("ROLLBACK", "3")] {
                let dir = tempfile::tempdir().unwrap();
                let mut e = engine(dir.path(), 5);
                let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
                let out = run(&mut s, "CREATE SEQUENCE q; SELECT nextval('q'), nextval('q');
                    BEGIN; ALTER SEQUENCE q RESTART 900; SELECT nextval('q'); PREPARE TRANSACTION 'x'");
                assert!(!out.contains("ERROR"), "{out}");
                if restart {
                    drop(s);
                    e.shutdown();
                    e = engine(dir.path(), 5);
                    s = e.connect(1, "postgres", "postgres", "t").unwrap();
                }
                assert_eq!(rows(&mut s, "SELECT last_value FROM q"), ["2"], "{finish} {restart}");
                let out = run(&mut s, "SET lock_timeout = 50; SELECT nextval('q'); RESET lock_timeout");
                assert!(out.contains("lock timeout"), "{finish} {restart}: {out}");
                run(&mut s, &format!("{finish} PREPARED 'x'"));
                assert_eq!(rows(&mut s, "SELECT nextval('q')"), [next], "{finish} {restart}");
                drop(s);
                e.shutdown();
            }
        }
    });
}

/// A prepared serializable transaction is a concurrent writer to a READ ONLY one, with no other
/// open: a report on the batch it still puts a receipt in fails, as on PostgreSQL 18.6 (also
/// isolation spec `roll-prepared-reports`, which runs beside it).
#[test]
fn a_prepared_writer_is_concurrent_with_a_read_only_report() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path(), 5);
        let connect = |pid| e.connect(pid, "postgres", "postgres", "t").unwrap();
        let (mut writer, mut closer, mut report) = (connect(1), connect(2), connect(3));
        writer.query("CREATE TABLE batch (b int); INSERT INTO batch VALUES (1); CREATE TABLE receipt (b int); INSERT INTO receipt VALUES (1), (1)").unwrap();
        writer.query("BEGIN ISOLATION LEVEL SERIALIZABLE; SELECT b FROM batch; INSERT INTO receipt VALUES (1)").unwrap();
        closer.query("BEGIN ISOLATION LEVEL SERIALIZABLE; UPDATE batch SET b = 2; COMMIT").unwrap();
        writer.query("PREPARE TRANSACTION 'g'").unwrap();
        report.query("BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY; SELECT b FROM batch").unwrap();
        assert_eq!(report.query("SELECT count(*) FROM receipt WHERE b = 1").unwrap_err().code, "40001");
        report.query("ROLLBACK").unwrap();
        writer.query("COMMIT PREPARED 'g'").unwrap();
        assert_eq!(rows(&mut report, "SELECT count(*) FROM receipt WHERE b = 1"), ["3"]);
    });
}

/// A prepared serializable transaction found at a start: its conflicts aren't in its record, so it
/// is taken to have some in and out, and what it read and wrote counts as before, whichever index
/// that was through. The answers are PostgreSQL 18.6's, restarted at the same place.
#[test]
fn a_prepared_transaction_conflicts_after_a_restart() {
    const BEGIN: &str = "BEGIN ISOLATION LEVEL SERIALIZABLE";
    // (A name, the index, a condition no row meets yet.)
    const PLACES: [(&str, &str, &str); 5] = [
        ("seq", "btree (k)", "k + 0 = 55"),
        ("bt", "btree (k)", "k BETWEEN 51 AND 59"),
        ("ha", "hash (k)", "k = 55"),
        ("gi", "gist (r)", "r && int4range(51, 59)"),
        ("br", "brin (k)", "k BETWEEN 51 AND 59"),
    ];
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path(), 20);
        let connect = |e: &std::sync::Arc<Engine>, pid| {
            let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
            s.query("SET enable_seqscan = off").unwrap();
            s
        };
        let (mut a, mut b) = (connect(&e, 1), connect(&e, 2));
        for (n, index, place) in PLACES {
            for t in [format!("{n}_w"), format!("{n}_r")] {
                a.query(&format!(
                    "CREATE TABLE {t} (id int, k int, r int4range); INSERT INTO {t} SELECT i, i * 10, int4range(i * 10, i * 10 + 1) FROM generate_series(1, 300) i;
                     CREATE INDEX ON {t} USING {index}; CREATE TABLE {t}_batch (b int); INSERT INTO {t}_batch VALUES (1)"
                ))
                .unwrap();
            }
            // One read the batch open and put a row in the place; the batch was closed since.
            a.query(&format!("{BEGIN}; SELECT b FROM {n}_w_batch; INSERT INTO {n}_w VALUES (1000, 55, int4range(55, 56))")).unwrap();
            b.query(&format!("{BEGIN}; UPDATE {n}_w_batch SET b = 2; COMMIT")).unwrap();
            a.query(&format!("PREPARE TRANSACTION '{n}_w'")).unwrap();
            // Another found the place empty, and wrote the batch.
            a.query(&format!("{BEGIN}; SELECT count(*) FROM {n}_r WHERE {place}; UPDATE {n}_r_batch SET b = 2; PREPARE TRANSACTION '{n}_r'")).unwrap();
        }
        drop((a, b));
        e.shutdown();
        drop(e);
        let e = engine(dir.path(), 20);
        let mut s = connect(&e, 1);
        for (n, _, place) in PLACES {
            for mode in ["", " READ ONLY"] {
                s.query(&format!("{BEGIN}{mode}; SELECT b FROM {n}_w_batch")).unwrap();
                let r = s.query(&format!("SELECT count(*) FROM {n}_w WHERE {place}"));
                assert_eq!(r.err().map(|e| e.code), Some("40001"), "{n}: a report{mode} beside the prepared writer");
                s.query("ROLLBACK").unwrap();
            }
            let insert = format!("INSERT INTO {n}_r VALUES (1001, 55, int4range(55, 56))");
            let skew = s.query(&format!("{BEGIN}; SELECT b FROM {n}_r_batch; {insert}; COMMIT"));
            assert_eq!(skew.err().map(|e| e.code), Some("40001"), "{n}: a writer of what it read, that read what it wrote");
            s.query("ROLLBACK").unwrap();
            s.query(&format!("{BEGIN}; {insert}; COMMIT")).unwrap();
            s.query(&format!("COMMIT PREPARED '{n}_w'")).unwrap();
            s.query(&format!("COMMIT PREPARED '{n}_r'")).unwrap();
        }
    });
}
