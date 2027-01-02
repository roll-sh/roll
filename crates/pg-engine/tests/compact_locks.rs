//! Compact row and unique-key locks (`txn::bulklocks`): a transaction past a few thousand
//! locks keeps its next ones in compact sets, and other transactions see them exactly as
//! the lock manager's own entries: NOWAIT, SKIP LOCKED, lock_timeout, lock strengths, waits
//! for an in-progress unique key, savepoints, commit and rollback. (`pg_isolation` runs the
//! suite's specs that take row locks again with every lock compact, `ROLL_COMPACT_LOCKS_AFTER=0`,
//! and fails when one reads otherwise there.)

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::sync::Arc;
use std::time::Duration;

fn open(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 8 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 2,
        auth_files: Default::default(),
        settings: Vec::new(),
        server_programs: false,
    })
    .unwrap()
}

/// Run `sql`; Ok(the last statement's rows, rendered) or Err(its SQLSTATE).
fn q(s: &mut Session, sql: &str) -> Result<Vec<String>, String> {
    match s.query(sql) {
        Ok(r) => Ok(r
            .last()
            .map(|r| r.rows.iter().map(|row| format!("{row:?}")).collect())
            .unwrap_or_default()),
        Err(e) => Err(e.code.to_string()),
    }
}

fn ok(s: &mut Session, sql: &str) -> Vec<String> {
    q(s, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn on_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(64 << 20).spawn(f).unwrap().join().unwrap();
}

/// Locks taken compact so far, in this process.
fn compact_holds() -> u64 {
    pg_engine::txn::locks::COMPACT_HOLDS.load(std::sync::atomic::Ordering::Relaxed)
}

/// 6,000 rows; A locks or writes 5,000 of them, past the compact threshold.
fn setup(e: &Engine) -> (Session, Session) {
    let mut a = e.connect(1, "postgres", "postgres", "a").unwrap();
    let b = e.connect(2, "postgres", "postgres", "b").unwrap();
    ok(&mut a, "CREATE TABLE t (id int PRIMARY KEY, k int UNIQUE, v int)");
    ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(1, 6000) g");
    (a, b)
}

#[test]
fn compact_row_locks_conflict_as_any() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut a, mut b) = setup(&e);
        ok(&mut a, "BEGIN");
        let before = compact_holds();
        ok(&mut a, "UPDATE t SET v = v + 1 WHERE id <= 5000");
        assert!(compact_holds() >= before + 2900, "the late row locks are compact");
        // Early rows (the usual entries) and late ones (compact) alike.
        for id in [10, 4500, 4999] {
            assert_eq!(q(&mut b, &format!("SELECT id FROM t WHERE id = {id} FOR UPDATE NOWAIT")), Err("55P03".into()), "{id}");
            assert_eq!(q(&mut b, &format!("SELECT id FROM t WHERE id = {id} FOR KEY SHARE NOWAIT")), Ok(vec![format!("[Int4({id})]")]), "{id}");
        }
        assert_eq!(ok(&mut b, "SELECT count(*) FROM (SELECT id FROM t WHERE id BETWEEN 4990 AND 5010 FOR UPDATE SKIP LOCKED) s"), ["[Int8(10)]"]);
        ok(&mut b, "SELECT id FROM t WHERE id = 5500 FOR UPDATE NOWAIT");
        ok(&mut b, "SET lock_timeout = '150ms'");
        assert_eq!(q(&mut b, "UPDATE t SET v = 7 WHERE id = 4321"), Err("55P03".into()));
        // A unique check of a key whose row the UPDATE changed waits for it too.
        assert_eq!(q(&mut b, "DELETE FROM t WHERE id = 4600"), Err("55P03".into()));
        ok(&mut a, "ROLLBACK");
        ok(&mut b, "UPDATE t SET v = 7 WHERE id = 4321");
        assert_eq!(ok(&mut b, "SELECT v FROM t WHERE id = 4321"), ["[Int4(7)]"]);
    });
}

#[test]
fn compact_key_share_and_savepoints() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut a, mut b) = setup(&e);
        ok(&mut b, "SET lock_timeout = '150ms'");
        ok(&mut a, "BEGIN");
        ok(&mut a, "SELECT count(*) FROM (SELECT id FROM t WHERE id <= 5000 FOR KEY SHARE) s");
        // FOR KEY SHARE lets a non-key update through, not a delete.
        ok(&mut b, "UPDATE t SET v = 1 WHERE id = 4500");
        assert_eq!(q(&mut b, "DELETE FROM t WHERE id = 4501"), Err("55P03".into()));
        // A stronger lock of the same rows, in a savepoint rolled back: the key share stays.
        ok(&mut a, "SAVEPOINT s");
        ok(&mut a, "SELECT count(*) FROM (SELECT id FROM t WHERE id <= 5000 FOR UPDATE) s");
        assert_eq!(q(&mut b, "UPDATE t SET v = 2 WHERE id = 4502"), Err("55P03".into()));
        ok(&mut a, "ROLLBACK TO s");
        ok(&mut b, "UPDATE t SET v = 2 WHERE id = 4502");
        assert_eq!(q(&mut b, "DELETE FROM t WHERE id = 4503"), Err("55P03".into()));
        // Released savepoint: its locks stay with the transaction until it ends.
        ok(&mut a, "SAVEPOINT r");
        ok(&mut a, "UPDATE t SET v = 9 WHERE id BETWEEN 5001 AND 6000");
        ok(&mut a, "RELEASE r");
        assert_eq!(q(&mut b, "SELECT id FROM t WHERE id = 5999 FOR SHARE NOWAIT"), Err("55P03".into()));
        ok(&mut a, "COMMIT");
        ok(&mut b, "DELETE FROM t WHERE id = 4503");
        ok(&mut b, "SELECT id FROM t WHERE id = 5999 FOR UPDATE NOWAIT");
    });
}

#[test]
fn compact_unique_keys_wait_for_their_writer() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut a, mut b) = setup(&e);
        ok(&mut b, "SET lock_timeout = '150ms'");
        ok(&mut a, "BEGIN");
        let before = compact_holds();
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(10001, 15000) g");
        assert!(compact_holds() >= before + 2 * 2900, "the late keys are compact");
        // In-progress keys, early and compact: an insert of one waits for A.
        for id in [10002, 14000] {
            assert_eq!(q(&mut b, &format!("INSERT INTO t VALUES ({id}, -{id}, 1)")), Err("55P03".into()), "{id}");
            assert_eq!(q(&mut b, &format!("INSERT INTO t VALUES (-{id}, {id}, 1)")), Err("55P03".into()), "k {id}");
            assert_eq!(q(&mut b, &format!("INSERT INTO t VALUES ({id}, -{id}, 1) ON CONFLICT DO NOTHING")), Err("55P03".into()), "{id}");
        }
        ok(&mut b, "INSERT INTO t VALUES (20000, 20000, 1)");
        // An ON CONFLICT pre-check's wait names the other writer's row, compact or not
        // (XactLockTableWait's CONTEXT): where the heap puts it.
        let mut waits = Vec::new();
        for id in [10002, 14000] {
            let e = b.query(&format!("INSERT INTO t VALUES ({id}, -{id}, 1) ON CONFLICT (id) DO NOTHING")).unwrap_err();
            waits.push((id, e.context.clone().unwrap_or_default().to_string()));
        }
        // A waiting writer gets the unique violation once A commits.
        let e2 = e.clone();
        let waiter = std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                let mut c = e2.connect(3, "postgres", "postgres", "c").unwrap();
                q(&mut c, "INSERT INTO t VALUES (14500, -14500, 1)")
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        ok(&mut a, "COMMIT");
        assert_eq!(waiter.join().unwrap(), Err("23505".into()));
        // (Where PostgreSQL 18.6 puts the two rows: their ctids after the same inserts.)
        for ((id, context), tid) in waits.into_iter().zip(["(32,82)", "(54,10)"]) {
            assert_eq!(context, format!("while inserting index tuple {tid} in relation \"t\""), "{id}");
        }
        assert_eq!(q(&mut b, "INSERT INTO t VALUES (14000, -1, 1)"), Err("23505".into()));
        // Rolled back: the keys are free.
        ok(&mut a, "BEGIN");
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(30001, 35000) g");
        ok(&mut a, "ROLLBACK");
        ok(&mut b, "INSERT INTO t VALUES (34000, 34000, 1)");
        // The same transaction inserting a key again after deleting it.
        ok(&mut a, "BEGIN");
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(40001, 45000) g");
        ok(&mut a, "DELETE FROM t WHERE id = 44000");
        ok(&mut a, "INSERT INTO t VALUES (44000, 44000, 5)");
        assert_eq!(q(&mut a, "INSERT INTO t VALUES (44001, 1, 5)"), Err("23505".into()));
        ok(&mut a, "ROLLBACK");
        assert_eq!(ok(&mut b, "SELECT count(*) FROM t WHERE id > 40000"), ["[Int8(0)]"]);
    });
}

/// The keys an INSERT .. ON CONFLICT entered: compact once each row is in, and seen by others as any.
#[test]
fn compact_keys_of_on_conflict() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut a, mut b) = setup(&e);
        ok(&mut b, "SET lock_timeout = '150ms'");
        let before = compact_holds();
        ok(&mut a, "BEGIN");
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(5001, 15000) g ON CONFLICT DO NOTHING");
        assert!(compact_holds() >= before + 2 * 6900, "the late keys are compact");
        let waits = |b: &mut Session, id: i32| {
            for how in ["", " ON CONFLICT DO NOTHING", " ON CONFLICT (id) DO UPDATE SET v = 9"] {
                assert_eq!(q(b, &format!("INSERT INTO t VALUES ({id}, -{id}, 1){how}")), Err("55P03".into()), "{id}{how}");
            }
            assert_eq!(q(b, &format!("INSERT INTO t VALUES (-{id}, {id}, 1)")), Err("55P03".into()), "k {id}");
        };
        waits(&mut b, 6001);
        waits(&mut b, 14000);
        // Whoever waits meets a row once A commits.
        let waiter = |sql: &'static str, pid| {
            let e = e.clone();
            std::thread::Builder::new().stack_size(64 << 20).spawn(move || q(&mut e.connect(pid, "postgres", "postgres", "c").unwrap(), sql)).unwrap()
        };
        let plain = waiter("INSERT INTO t VALUES (14500, -14500, 1)", 3);
        let nothing = waiter("INSERT INTO t VALUES (14600, -14600, 1) ON CONFLICT DO NOTHING RETURNING id", 4);
        let update = waiter("INSERT INTO t VALUES (14700, -14700, 1) ON CONFLICT (id) DO UPDATE SET v = t.v + 5 RETURNING v", 5);
        std::thread::sleep(Duration::from_millis(300));
        ok(&mut a, "COMMIT");
        assert_eq!(plain.join().unwrap(), Err("23505".into()));
        assert_eq!(nothing.join().unwrap(), Ok(vec![]));
        assert_eq!(update.join().unwrap(), Ok(vec!["[Int4(5)]".into()]));
        // A savepoint's keys are free once it is rolled back, and stay if it is released.
        ok(&mut a, "BEGIN; INSERT INTO t SELECT g, g, 0 FROM generate_series(20001, 24000) g ON CONFLICT (k) DO NOTHING; SAVEPOINT s");
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(24001, 28000) g ON CONFLICT (id) DO UPDATE SET v = 1");
        waits(&mut b, 27000);
        ok(&mut a, "ROLLBACK TO s");
        ok(&mut b, "INSERT INTO t VALUES (27000, 27000, 1); DELETE FROM t WHERE id = 27000");
        waits(&mut b, 23000);
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(24001, 28000) g ON CONFLICT (id) DO UPDATE SET v = 1; RELEASE s");
        waits(&mut b, 27000);
        // Its own keys again: met as rows; one it deleted goes in anew.
        assert_eq!(ok(&mut a, "INSERT INTO t VALUES (27000, 1, 1) ON CONFLICT (id) DO UPDATE SET v = t.v + 3 RETURNING v"), ["[Int4(3)]"]);
        ok(&mut a, "DELETE FROM t WHERE id = 27001");
        assert_eq!(ok(&mut a, "INSERT INTO t VALUES (27001, 27001, 8) ON CONFLICT DO NOTHING RETURNING v"), ["[Int4(8)]"]);
        assert_eq!(q(&mut a, "INSERT INTO t VALUES (27002, 2, 1)"), Err("23505".into()));
        ok(&mut a, "ROLLBACK");
        assert_eq!(ok(&mut b, "SELECT count(*) FROM t WHERE id > 20000"), ["[Int8(0)]"]);
    });
}

/// Four sessions upsert the same keys at once, each a part of them in its own order and some of it rolled back: each key is there once,
/// and counts every row that was committed.
#[test]
fn upserts_of_the_same_keys_at_once() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        ok(&mut e.connect(1, "postgres", "postgres", "a").unwrap(), "CREATE TABLE c (id int PRIMARY KEY, n int)");
        let committed: i64 = std::thread::scope(|sc| {
            let work = |w: i32| {
                let e = e.clone();
                move || {
                    let mut s = e.connect(10 + w, "postgres", "postgres", "w").unwrap();
                    let mut rows = 0;
                    for round in 0..6 {
                        let from = (w * 1500 + round * 700) % 5000;
                        ok(&mut s, "BEGIN");
                        // (In the keys' order: no deadlock.)
                        ok(&mut s, &format!("INSERT INTO c SELECT g, 1 FROM generate_series({from}, {from} + 3999) g ON CONFLICT (id) DO UPDATE SET n = c.n + 1"));
                        if (w + round) % 3 == 0 {
                            ok(&mut s, "ROLLBACK");
                        } else {
                            ok(&mut s, "COMMIT");
                            rows += 4000;
                        }
                    }
                    rows
                }
            };
            let all: Vec<_> = (0..4).map(|w| std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(sc, work(w)).unwrap()).collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        let mut s = e.connect(1, "postgres", "postgres", "a").unwrap();
        assert_eq!(ok(&mut s, "SELECT sum(n) FROM c"), [format!("[Int8({committed})]")]);
        assert_eq!(ok(&mut s, "SELECT count(*) = count(DISTINCT id) FROM c"), ["[Bool(true)]"]);
        ok(&mut s, "SET enable_seqscan = off; SET enable_bitmapscan = off");
        assert_eq!(ok(&mut s, "SELECT sum(n) FROM c WHERE id >= 0"), [format!("[Int8({committed})]")]);
    });
}

#[test]
fn compact_locks_prepare_and_finish() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut a, mut b) = setup(&e);
        ok(&mut b, "SET lock_timeout = '150ms'");
        ok(&mut a, "BEGIN");
        ok(&mut a, "UPDATE t SET v = 3 WHERE id <= 5000");
        let before = compact_holds();
        ok(&mut a, "INSERT INTO t SELECT g, g, 0 FROM generate_series(10001, 15000) g");
        assert!(compact_holds() >= before + 2 * 2900, "the late keys are compact");
        ok(&mut a, "PREPARE TRANSACTION 'p1'");
        // The prepared transaction keeps them all.
        assert_eq!(q(&mut b, "SELECT id FROM t WHERE id = 4999 FOR UPDATE NOWAIT"), Err("55P03".into()));
        assert_eq!(q(&mut b, "INSERT INTO t VALUES (14999, -1, 1)"), Err("55P03".into()));
        ok(&mut a, "COMMIT PREPARED 'p1'");
        ok(&mut b, "SELECT id FROM t WHERE id = 4999 FOR UPDATE NOWAIT");
        assert_eq!(q(&mut b, "INSERT INTO t VALUES (14999, -1, 1)"), Err("23505".into()));
    });
}

#[test]
fn cancel_first_waiter_then_release_compact_holder() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let (mut owner, mut observer) = setup(&e);
        let before = compact_holds();
        ok(&mut owner, "BEGIN; UPDATE t SET v = 10 WHERE id <= 5000");
        assert!(compact_holds() >= before + 2900);
        let writer = |pid| {
            let engine = e.clone();
            let (send, receive) = std::sync::mpsc::channel();
            let thread = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                let mut s = engine.connect(pid, "postgres", "postgres", "writer").unwrap();
                ok(&mut s, "SET statement_timeout = '10s'");
                send.send(s.cancel.clone()).unwrap();
                q(&mut s, "UPDATE t SET v = v + 1 WHERE id = 4500 RETURNING v")
            }).unwrap();
            (receive.recv_timeout(Duration::from_secs(5)).unwrap(), thread)
        };
        let waits_on = |observer: &Session, pid, holder| {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while !observer.state.db.locks.blocking_pids(pid).contains(&holder) {
                assert!(std::time::Instant::now() < until, "{pid} did not block on {holder}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (cancel, first) = writer(3);
        waits_on(&observer, 3, 1); // Transaction lock of the compact holder.
        let (_, second) = writer(4);
        waits_on(&observer, 4, 3); // Heavyweight tuple lock of the first waiter.
        assert!(ok(&mut observer, "SELECT id FROM t WHERE id = 4500 FOR UPDATE SKIP LOCKED").is_empty());
        assert_eq!(q(&mut observer, "SELECT id FROM t WHERE id = 4500 FOR UPDATE NOWAIT"), Err("55P03".into()));
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        pg_engine::txn::locks::interrupt(&cancel);
        assert_eq!(first.join().unwrap(), Err("57014".into()));
        waits_on(&observer, 4, 1); // The next waiter took the tuple lock and rechecked.
        ok(&mut owner, "ROLLBACK");
        assert_eq!(second.join().unwrap().unwrap(), ["[Int4(1)]"]);
        assert_eq!(ok(&mut owner, "SELECT v FROM t WHERE id = 4500 FOR UPDATE NOWAIT"), ["[Int4(1)]"]);
    });
}
