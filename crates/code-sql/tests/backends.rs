//! The same behaviour on both backends. Postgres runs when `ROLL_CODE_TEST_DATABASE` names a
//! server (`scripts/test-code.sh` starts one in Docker); SQLite always runs.

use code_sql::{Backend, Db, Error, Isolation, OptionalExtension, Target, Value, ValueRef, params};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    db: Db,
    _dir: tempfile::TempDir,
}

fn pg_url() -> Option<String> {
    std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty())
}

/// SQLite, plus Postgres when it's configured.
fn each(name: &str) -> Vec<Fixture> {
    let mut out = Vec::new();
    let dir = tempfile::tempdir().unwrap();
    out.push(Fixture { db: Db::open(&Target::Sqlite(dir.path().join("t.db"))).unwrap(), _dir: dir });
    if pg_url().is_some() {
        let dir = tempfile::tempdir().unwrap();
        out.push(Fixture { db: Db::open_or_test(&Target::Sqlite(dir.path().join("t.db")), name).unwrap(), _dir: dir });
    } else {
        eprintln!("{}: Postgres not configured; SQLite only", code_sql::TEST_DATABASE_ENV);
    }
    out
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v INTEGER NOT NULL, flag INTEGER NOT NULL DEFAULT 0, data BLOB, usd REAL);
    CREATE TABLE IF NOT EXISTS byte (repo TEXT NOT NULL, id BLOB NOT NULL, n INTEGER NOT NULL, PRIMARY KEY (repo, id)) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS log (seq INTEGER PRIMARY KEY AUTOINCREMENT, what TEXT NOT NULL);
    CREATE INDEX IF NOT EXISTS kv_v ON kv (v);
";

#[test]
fn values_round_trip_with_sqlite_types() {
    for f in each("values") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        db.execute("INSERT INTO kv (k, v, flag, data, usd) VALUES (?, ?, ?, ?, ?)", params!["a", 1i64, true, &[0u8, 1, 255][..], 0.25f64]).unwrap();
        db.execute("INSERT INTO kv (k, v, flag, data, usd) VALUES (?, ?, ?, ?, ?)", params!["b", u32::MAX, false, None::<Vec<u8>>, None::<f64>]).unwrap();
        let (v, flag, data, usd): (i64, bool, Vec<u8>, f64) =
            db.query_row("SELECT v, flag, data, usd FROM kv WHERE k = ?", ["a"], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((v, flag, data, usd), (1, true, vec![0, 1, 255], 0.25));
        let (v, data, usd): (u32, Option<Vec<u8>>, Option<f64>) =
            db.query_row("SELECT v, data, usd FROM kv WHERE k = ?", ["b"], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((v, data, usd), (u32::MAX, None, None));
        // SUM is NUMERIC on Postgres; COUNT is BIGINT; comparisons are booleans.
        let (sum, count, cmp): (i64, i64, bool) =
            db.query_row("SELECT SUM(v), COUNT(*), MAX(v) > 2 FROM kv", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((sum, count, cmp), (1 + u32::MAX as i64, 2, true));
        let avg: f64 = db.query_row("SELECT AVG(usd) FROM kv", (), |r| r.get(0)).unwrap();
        assert_eq!(avg, 0.25);
        // A bool binds into an integer column and compares as one.
        let n: i64 = db.query_row("SELECT COUNT(*) FROM kv WHERE flag = ?", [true], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // ?N placeholders, reused.
        let k: String = db.query_row("SELECT k FROM kv WHERE v >= ?1 AND v <= ?1 + 0", [1i64], |r| r.get(0)).unwrap();
        assert_eq!(k, "a");
        // Wrong types are errors, not silent conversions.
        let e = db.query_row("SELECT k FROM kv WHERE k = ?", ["a"], |r| r.get::<_, i64>(0)).unwrap_err();
        assert!(matches!(e, Error::Conversion(_)), "{e}");
        // No row is NoRows, which `optional` turns into None.
        assert!(db.query_row("SELECT v FROM kv WHERE k = ?", ["zzz"], |r| r.get::<_, i64>(0)).optional().unwrap().is_none());
    }
}

/// Columns named like types (`text`) or after a Postgres reserved word (`"full"`, quoted) work
/// on both, with their declared types.
#[test]
fn columns_named_like_types() {
    for f in each("names") {
        let db = &f.db;
        db.ensure_schema("CREATE TABLE IF NOT EXISTS notes (id TEXT PRIMARY KEY, text TEXT NOT NULL, \"full\" INTEGER NOT NULL DEFAULT 0)").unwrap();
        db.execute("INSERT INTO notes (id, text, \"full\") VALUES (?, ?, ?)", params!["a", "hello", 1i64 << 40]).unwrap();
        let (text, full): (String, i64) = db.query_row("SELECT text, \"full\" FROM notes WHERE id = 'a'", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((text.as_str(), full), ("hello", 1 << 40));
    }
}

#[test]
fn text_sorts_bytewise_like_sqlite() {
    for f in each("collation") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        for k in ["b", "B", "a", "_x", "a/b", "a.b", "Z", "é"] {
            db.execute("INSERT INTO kv (k, v) VALUES (?, 0)", [k]).unwrap();
        }
        let ks: Vec<String> = db.query("SELECT k FROM kv ORDER BY k", (), |r| r.get(0)).unwrap();
        assert_eq!(ks, ["B", "Z", "_x", "a", "a.b", "a/b", "b", "é"], "{:?}", db.backend());
    }
}

#[test]
fn insert_or_ignore_rowid_order_and_returning() {
    for f in each("inserts") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        db.write(|c| {
            assert_eq!(c.execute("INSERT OR IGNORE INTO byte (repo, id, n) VALUES (?, ?, ?)", params!["r", &b"x"[..], 1])?, 1);
            assert_eq!(c.execute("INSERT OR IGNORE INTO byte (repo, id, n) VALUES (?, ?, ?)", params!["r", &b"x"[..], 2])?, 0);
            Ok::<_, Error>(())
        })
        .unwrap();
        let n: i64 = db.query_row("SELECT n FROM byte WHERE repo = ? AND id = ?", params!["r", &b"x"[..]], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        for k in ["z", "y", "x"] {
            db.execute("INSERT INTO kv (k, v) VALUES (?, 0)", [k]).unwrap();
        }
        let ks: Vec<String> = db.query("SELECT k FROM kv ORDER BY rowid", (), |r| r.get(0)).unwrap();
        assert_eq!(ks, ["z", "y", "x"]);
        let seqs: Vec<i64> = db
            .write(|c| (0..3).map(|i| c.query_row("INSERT INTO log (what) VALUES (?) RETURNING seq", [format!("w{i}")], |r| r.get(0))).collect())
            .unwrap();
        assert_eq!(seqs, [1, 2, 3]);
        // Upserts are portable as ON CONFLICT … DO UPDATE with a qualified column.
        db.execute("INSERT INTO kv (k, v) VALUES ('z', 5) ON CONFLICT (k) DO UPDATE SET v = kv.v + excluded.v", ()).unwrap();
        assert_eq!(db.query_row("SELECT v FROM kv WHERE k = 'z'", (), |r| r.get::<_, i64>(0)).unwrap(), 5);
    }
}

#[test]
fn execute_many_pipelines_and_counts() {
    for f in each("many") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        let rows: Vec<(String, i64)> = (0..2500).map(|i| (format!("k{i:05}"), i)).collect();
        let n = db
            .write(|c| c.execute_many("INSERT INTO kv (k, v) VALUES (?, ?)", rows.iter().map(|(k, v)| [Value::Text(k.clone()), Value::Int(*v)])))
            .unwrap();
        assert_eq!(n, 2500);
        assert_eq!(db.query_row("SELECT SUM(v) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), (0..2500).sum::<i64>());
    }
}

/// Read-then-write inside `write` is atomic: 16 threads incrementing one counter through a
/// SELECT and an UPDATE lose no increment (Postgres re-runs the ones that conflict).
#[test]
fn writes_are_serializable_and_retried() {
    for f in each("serial") {
        let db = Arc::new(f.db.clone());
        db.ensure_schema(SCHEMA).unwrap();
        db.execute("INSERT INTO kv (k, v) VALUES ('n', 0)", ()).unwrap();
        let runs = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..16 {
                let (db, runs) = (db.clone(), runs.clone());
                s.spawn(move || {
                    for _ in 0..25 {
                        db.write(|c| {
                            runs.fetch_add(1, Ordering::Relaxed);
                            let v: i64 = c.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get(0))?;
                            c.execute("UPDATE kv SET v = ? WHERE k = 'n'", [v + 1])?;
                            Ok::<_, Error>(())
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(db.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get::<_, i64>(0)).unwrap(), 400);
        let runs = runs.load(Ordering::Relaxed);
        eprintln!("{:?}: 400 increments took {runs} runs", db.backend());
        if db.backend() == Backend::Sqlite {
            assert_eq!(runs, 400);
        }
    }
}

/// An error from the closure rolls everything back; so does a statement that failed even if the
/// closure carried on (Postgres would otherwise silently roll back at COMMIT).
#[test]
fn failures_roll_back_and_are_never_reported_as_success() {
    for f in each("rollback") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        let r: Result<(), Error> = db.write(|c| {
            c.execute("INSERT INTO kv (k, v) VALUES ('x', 1)", ())?;
            Err(Error::Other("no".into()))
        });
        assert!(r.is_err());
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), 0);
        db.execute("INSERT INTO kv (k, v) VALUES ('dup', 1)", ()).unwrap();
        let r: Result<(), Error> = db.write(|c| {
            c.execute("INSERT INTO kv (k, v) VALUES ('y', 1)", ())?;
            let dup = c.execute("INSERT INTO kv (k, v) VALUES ('dup', 2)", ());
            assert!(dup.as_ref().unwrap_err().is_unique_violation(), "{dup:?}");
            Ok(())
        });
        match db.backend() {
            // SQLite keeps the transaction going after a failed statement.
            Backend::Sqlite => {
                r.unwrap();
                assert_eq!(db.query_row("SELECT COUNT(*) FROM kv WHERE k = 'y'", (), |r| r.get::<_, i64>(0)).unwrap(), 1);
            }
            // Postgres can't: the write fails loudly and nothing is written.
            Backend::Postgres => {
                let e = r.unwrap_err();
                assert!(e.to_string().contains("nothing was written"), "{e}");
                assert_eq!(db.query_row("SELECT COUNT(*) FROM kv WHERE k = 'y'", (), |r| r.get::<_, i64>(0)).unwrap(), 0);
            }
        }
        // A panic inside a write leaves the database usable.
        let db2 = db.clone();
        let _ = std::thread::spawn(move || db2.write(|c| -> Result<(), Error> {
            c.execute("INSERT INTO kv (k, v) VALUES ('p', 1)", ())?;
            panic!("boom")
        }))
        .join();
        db.execute("INSERT INTO kv (k, v) VALUES ('after', 1)", ()).unwrap();
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv WHERE k = 'p'", (), |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn schema_migrations_and_columns() {
    for f in each("schema") {
        let db = &f.db;
        // Many nodes ensuring the schema at once.
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| db.ensure_schema(SCHEMA).unwrap());
            }
        });
        assert!(db.has_column("kv", "usd").unwrap());
        assert!(!db.has_column("kv", "extra").unwrap());
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| db.add_column("kv", "extra", "TEXT NOT NULL DEFAULT ''").unwrap());
            }
        });
        assert!(db.has_column("kv", "extra").unwrap());
        let runs = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    db.migrate("fill-extra", |c| {
                        runs.fetch_add(1, Ordering::SeqCst);
                        c.execute("UPDATE kv SET extra = 'x'", ())?;
                        Ok(())
                    })
                    .unwrap()
                });
            }
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1, "a migration runs once");
        let now = db.now_ms().unwrap();
        assert!((now - code_sql::now_ms()).abs() < 60_000);
    }
}

/// A schema that is there already is found, not made: that waits for nobody who writes. What's missing in it is made.
#[test]
fn a_schema_that_is_there_waits_for_no_writer() {
    let Some(url) = pg_url() else { return };
    let schema = format!("t_there_{}", std::process::id());
    let connect = || Db::connect(&url, &schema, Default::default()).unwrap();
    let (db, beside) = (connect(), connect());
    db.ensure_schema(SCHEMA).unwrap();
    let ms = std::time::Duration::from_millis;
    std::thread::scope(|s| {
        let (began, writes) = std::sync::mpsc::channel();
        s.spawn(move || {
            beside
                .write(|c| {
                    c.execute("INSERT INTO kv (k, v) VALUES ('open', 1)", ())?;
                    let _ = began.send(());
                    std::thread::sleep(ms(3000));
                    Ok::<_, Error>(())
                })
                .unwrap()
        });
        writes.recv().unwrap();
        let at = std::time::Instant::now();
        db.ensure_schema(SCHEMA).unwrap();
        db.ensure_schema(&format!("{SCHEMA} CREATE TABLE IF NOT EXISTS more (id INTEGER PRIMARY KEY); CREATE INDEX IF NOT EXISTS log_what ON log (what);")).unwrap();
        assert!(at.elapsed() < ms(2000), "waited {:?} for a write", at.elapsed());
    });
    db.execute("INSERT INTO more (id) VALUES (1)", ()).unwrap();
    let made: i64 = db.query_row("SELECT COUNT(*) FROM pg_indexes WHERE schemaname = ? AND indexname = 'log_what'", [schema.as_str()], |r| r.get(0)).unwrap();
    assert_eq!(made, 1);
    db.write(|c| c.execute_batch(&format!("DROP SCHEMA {schema} CASCADE"))).unwrap();
}

/// The API is synchronous but works from inside async tasks of either runtime flavour.
#[test]
fn works_from_async_tasks() {
    for f in each("async") {
        let db = f.db.clone();
        db.ensure_schema(SCHEMA).unwrap();
        let single = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let d = db.clone();
        single.block_on(async move {
            let tasks: Vec<_> = (0..8)
                .map(|i| {
                    let d = d.clone();
                    tokio::spawn(async move { d.execute("INSERT INTO kv (k, v) VALUES (?, ?)", params![format!("s{i}"), i]).unwrap() })
                })
                .collect();
            for t in tasks {
                t.await.unwrap();
            }
        });
        let multi = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let d = db.clone();
        multi.block_on(async move {
            let tasks: Vec<_> = (0..32)
                .map(|i| {
                    let d = d.clone();
                    tokio::spawn(async move { d.execute("INSERT INTO kv (k, v) VALUES (?, ?)", params![format!("m{i}"), i]).unwrap() })
                })
                .collect();
            for t in tasks {
                t.await.unwrap();
            }
        });
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), 40);
    }
}

/// Killed connections are replaced; reads and not-yet-committed writes are re-run.
#[test]
fn survives_connections_being_killed() {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_or_test(&Target::Sqlite(dir.path().join("t.db")), "kill").unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("INSERT INTO kv (k, v) VALUES ('n', 0)", ()).unwrap();
    let admin = Db::connect(&url, "public", Default::default()).unwrap();
    let schema = db.pg_schema().unwrap().to_string();
    let kill = || {
        admin
            .query_row(
                "SELECT COUNT(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = ?",
                [format!("roll-code {schema}")],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
    };
    for round in 0..5 {
        let killed = kill();
        // The pool finds out on next use and re-runs.
        let v: i64 = db.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get(0)).unwrap();
        assert_eq!(v, round);
        db.write(|c| c.execute("UPDATE kv SET v = v + 1 WHERE k = 'n'", ())).unwrap();
        eprintln!("round {round}: killed {killed} connections");
    }
    assert_eq!(db.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get::<_, i64>(0)).unwrap(), 5);
}

#[test]
fn listen_wakes_on_notify_after_commit_in_one_process() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&Target::Sqlite(dir.path().join("t.db"))).unwrap();
    let other = Db::open(&Target::Sqlite(dir.path().join("t.db"))).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        // Independent handles to the same file share the listeners; other channels don't wake it.
        let mut rx = db.listen("code_test").unwrap();
        let before = *rx.borrow_and_update();
        other.notify_after_commit("elsewhere");
        assert!(tokio::time::timeout(std::time::Duration::from_millis(100), rx.changed()).await.is_err());
        other.notify_after_commit("code_test");
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed()).await.unwrap().unwrap();
        assert!(*rx.borrow() > before);
    });
}

#[test]
fn listen_wakes_on_notify() {
    let Some(_) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_or_test(&Target::Sqlite(dir.path().join("t.db")), "listen").unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        let mut rx = db.listen("code_test").unwrap();
        // The first wake-up comes once it's listening.
        tokio::time::timeout(std::time::Duration::from_secs(10), rx.changed()).await.unwrap().unwrap();
        let before = *rx.borrow_and_update();
        let d = db.clone();
        tokio::task::spawn_blocking(move || d.write(|c| c.query_row("SELECT pg_notify('code_test', 'x')", (), |_| Ok(()))).unwrap()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), rx.changed()).await.unwrap().unwrap();
        assert!(*rx.borrow() > before);
    });
}

#[test]
fn read_committed_writes_still_compare_and_swap() {
    for f in each("cas") {
        let db = Arc::new(f.db.clone());
        db.ensure_schema(SCHEMA).unwrap();
        db.execute("INSERT INTO kv (k, v) VALUES ('ref', 0)", ()).unwrap();
        let wins = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let n = db
                        .write_with(Isolation::ReadCommitted, |c| c.execute("UPDATE kv SET v = 1 WHERE k = 'ref' AND v = 0", ()))
                        .unwrap();
                    wins.fetch_add(n, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(wins.load(Ordering::SeqCst), 1, "exactly one compare-and-swap wins");
    }
}

/// A hot row that read-committed writers claim and update without a pause, and a serializable
/// write that reads it, takes a while, then updates it: it loses at first, then runs holding the
/// claim, so it commits on its second attempt rather than running out of retries.
#[test]
fn a_serializable_write_that_loses_to_claimers_runs_next_holding_the_claim() {
    let Some(_) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_or_test(&Target::Sqlite(dir.path().join("t.db")), "claim").unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("INSERT INTO kv (k, v) VALUES ('head', 0)", ()).unwrap();
    let (stop, attempts) = (std::sync::atomic::AtomicBool::new(false), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    db.write_with(Isolation::ReadCommitted, |c| {
                        c.claim("head")?;
                        c.execute("UPDATE kv SET v = v + 1 WHERE k = 'head'", ())
                    })
                    .unwrap();
                }
            });
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        db.write(|c| {
            attempts.fetch_add(1, Ordering::SeqCst);
            let v: i64 = c.query_row("SELECT v FROM kv WHERE k = 'head'", (), |r| r.get(0))?;
            std::thread::sleep(std::time::Duration::from_millis(20));
            c.claim("head")?;
            c.execute("UPDATE kv SET flag = ? WHERE k = 'head'", [v])
        })
        .unwrap();
        stop.store(true, Ordering::Relaxed);
    });
    assert!(attempts.load(Ordering::SeqCst) <= 2, "{} attempts", attempts.load(Ordering::SeqCst));
}

/// Connections killed over and over under concurrent writes: every write that returned Ok
/// happened exactly once, and with the server up none fails or ends up unknown.
#[test]
fn killed_connections_never_lose_or_repeat_acknowledged_writes() {
    let Some(url) = pg_url() else { return };
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_or_test(&Target::Sqlite(dir.path().join("t.db")), "chaos").unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("INSERT INTO kv (k, v) VALUES ('n', 0)", ()).unwrap();
    let admin = Db::connect(&url, "public", Default::default()).unwrap();
    let app = format!("roll-code {}", db.pg_schema().unwrap());
    let kill = || admin.query_row("SELECT COUNT(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name = ?", [&app], |r| r.get::<_, i64>(0)).unwrap();
    let one_more = || {
        db.write(|c| {
            let v: i64 = c.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get(0))?;
            c.execute("UPDATE kv SET v = ? WHERE k = 'n'", [v + 1])
        })
    };
    // Far enough apart that a write that has to log in first gets through between two of them: on a slow machine that takes about
    // as long as 100 ms, and then one in a hundred had none of its tries spared.
    let mut takes: Vec<_> = (0..5)
        .map(|_| {
            kill();
            std::thread::sleep(std::time::Duration::from_millis(50));
            let t = std::time::Instant::now();
            one_more().unwrap();
            t.elapsed()
        })
        .collect();
    takes.sort();
    let apart = (takes[2] * 5).max(std::time::Duration::from_millis(100));
    let stop = std::sync::atomic::AtomicBool::new(false);
    let (ok, unknown, failed, killed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                killed.fetch_add(kill() as usize, Ordering::Relaxed);
                std::thread::sleep(apart);
            }
        });
        let writers: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    for _ in 0..40 {
                        match one_more() {
                            Ok(_) => ok.fetch_add(1, Ordering::Relaxed),
                            Err(Error::CommitUnknown(_)) => unknown.fetch_add(1, Ordering::Relaxed),
                            Err(e) => {
                                if failed.fetch_add(1, Ordering::Relaxed) < 3 {
                                    eprintln!("failed: {e}");
                                }
                                1
                            }
                        };
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        stop.store(true, Ordering::Relaxed);
    });
    let v = db.query_row("SELECT v FROM kv WHERE k = 'n'", (), |r| r.get::<_, i64>(0)).unwrap() as usize - takes.len();
    let (ok, unknown, failed, killed) = (ok.into_inner(), unknown.into_inner(), failed.into_inner(), killed.into_inner());
    eprintln!("killed {killed} connections, {apart:?} apart: {ok} ok, {unknown} unknown, {failed} failed; counter {v}");
    assert!(killed > 0);
    assert!(v >= ok && v <= ok + unknown, "counter {v} with {ok} acknowledged and {unknown} unknown");
    assert!(ok + unknown + failed == 320);
    // The server stayed up, so every write rides out its connection dying: re-run before the
    // commit, and looked up (pg_xact_status) when the commit got no answer.
    assert_eq!((ok, unknown, failed, v), (320, 0, 0, 320));
}

/// Several statements in one round trip (Postgres), in order: each sees the ones before it, a
/// long pipeline is sent in chunks, and a failing statement fails the whole write.
#[test]
fn execute_pipeline_runs_statements_in_order() {
    use code_sql::ValueRef::{Blob, Int, Text};
    for f in each("pipeline") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        let keys: Vec<String> = (0..1500).map(|i| format!("p{i:05}")).collect();
        let counts = db
            .write(|c| {
                c.execute_pipeline(&[
                    ("INSERT INTO kv (k, v) VALUES (?, ?)", keys.iter().enumerate().map(|(i, k)| vec![Text(k), Int(i as i64)]).collect()),
                    ("UPDATE kv SET v = v + 100 WHERE k = ?", vec![vec![Text("p00000")], vec![Text("p01499")]]),
                    ("INSERT OR IGNORE INTO byte (repo, id, n) VALUES (?, ?, ?)", vec![vec![Text("r"), Blob(b"x"), Int(1)], vec![Text("r"), Blob(b"x"), Int(2)]]),
                    ("DELETE FROM kv WHERE k = ?", vec![]),
                ])
            })
            .unwrap();
        assert_eq!(counts, [1500, 2, 1, 0]);
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), 1500);
        assert_eq!(db.query_row("SELECT v FROM kv WHERE k = 'p01499'", (), |r| r.get::<_, i64>(0)).unwrap(), 1599);
        assert_eq!(db.query_row("SELECT n FROM byte WHERE repo = 'r'", (), |r| r.get::<_, i64>(0)).unwrap(), 1);

        let r = db.write(|c| {
            c.execute_pipeline(&[
                ("INSERT INTO kv (k, v) VALUES (?, ?)", vec![vec![Text("new"), Int(1)]]),
                ("INSERT INTO kv (k, v) VALUES (?, ?)", vec![vec![Text("p00001"), Int(1)]]),
                ("INSERT INTO kv (k, v) VALUES (?, ?)", vec![vec![Text("after"), Int(1)]]),
            ])
        });
        assert!(r.unwrap_err().is_unique_violation());
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), 1500, "nothing was written");
    }
}

#[tokio::test]
async fn workers_see_only_committed_work_even_during_a_pass() {
    use std::time::Duration;
    for f in each("worker") {
        let db = f.db;
        db.ensure_schema(SCHEMA).unwrap();
        let mut work = db.worker("test_work_committed");
        if db.backend() == Backend::Postgres {
            tokio::time::timeout(Duration::from_secs(5), work.wait(code_sql::Worker::SAFETY)).await.unwrap();
        }
        let failed: code_sql::Result<()> = db.write(|c| {
            c.wake("test_work_committed");
            Err(Error::Other("rollback".into()))
        });
        assert!(failed.is_err());
        db.execute_waking("test_other_queue", "INSERT INTO kv (k, v) VALUES ('one', 1)", ()).unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), work.wait(code_sql::Worker::SAFETY)).await.is_err());
        db.write(|c| {
            c.wake("test_work_committed");
            c.execute("UPDATE kv SET v = 2 WHERE k = 'one'", ())
        }).unwrap();
        tokio::time::timeout(Duration::from_secs(1), work.wait(code_sql::Worker::SAFETY)).await.unwrap();
        assert_eq!(db.query_row("SELECT v FROM kv WHERE k = 'one'", (), |r| r.get::<_, i64>(0)).unwrap(), 2);
    }
}

/// What roll CI's records rely on: many callers' writes share few transactions, each hears its own
/// answer, and one the database refuses fails alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_that_arrive_together_share_a_transaction() {
    use code_sql::group::Group;
    for f in each("group") {
        let db = f.db;
        db.ensure_schema(SCHEMA).unwrap();
        db.execute("INSERT INTO kv (k, v) VALUES ('total', 0), ('taken', 0), ('writes', 0)", ()).unwrap();
        // Each write counts itself, adds what it holds to one row, and says which number each got.
        let g: Arc<Group<(String, i64), i64>> = Arc::new(Group::new(64, |c, items| {
            c.execute("UPDATE kv SET v = v + 1 WHERE k = 'writes'", ())?;
            c.execute_many("INSERT INTO kv (k, v) VALUES (?, ?)", items.iter().map(|(k, n)| [Value::Text(k.clone()), Value::Int(*n)]).collect::<Vec<_>>().iter())?;
            let sum: i64 = items.iter().map(|(_, n)| n).sum();
            let end: i64 = c.query_row("UPDATE kv SET v = v + ? WHERE k = 'total' RETURNING v", [sum], |r| r.get(0))?;
            let mut at = end - sum;
            Ok(items.iter().map(|(_, n)| { at += n; at }).collect())
        }));
        let tasks: Vec<_> = (0..400i64)
            .map(|i| {
                let (g, db) = (g.clone(), db.clone());
                tokio::spawn(async move { g.write(&db, (if i == 200 { "taken".into() } else { format!("k{i}") }, 1)) })
            })
            .collect();
        let (mut got, mut refused) = (Vec::new(), 0);
        for t in tasks {
            match t.await.unwrap() {
                Ok(n) => got.push(n),
                Err(e) => {
                    assert!(e.is_unique_violation(), "{e}");
                    refused += 1;
                }
            }
        }
        got.sort_unstable();
        assert_eq!((refused, got), (1, (1..=399).collect::<Vec<i64>>()), "one refused, and every other has a number of its own");
        let writes: i64 = db.query_row("SELECT v FROM kv WHERE k = 'writes'", (), |r| r.get(0)).unwrap();
        assert!(writes < 399, "{writes} transactions for 399 writes");
    }
}

/// Those who take turns have one connection together, however many they are, and others find one beside them.
#[test]
fn those_who_take_turns_leave_a_connection_for_others() {
    let Some(url) = pg_url() else { return };
    let schema = format!("t_turns_{}", std::process::id());
    let db = Db::connect(&url, &schema, code_sql::PgOptions { max_connections: 2, ..Default::default() }).unwrap();
    let turns = code_sql::Turns::default();
    let one = |db: &Db, secs: f64| db.query_row(&format!("SELECT 1 FROM pg_sleep({secs})"), (), |r| r.get::<_, i64>(0)).unwrap();
    // (Both connections are open before: opening one takes a while on a slow machine.)
    std::thread::scope(|s| (0..2).for_each(|_| { s.spawn(|| one(&db, 0.5)); }));
    let began = std::time::Instant::now();
    std::thread::scope(|s| {
        let asking: Vec<_> = (0..6).map(|_| s.spawn(|| tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(code_sql::in_turn(&turns, async { one(&db, 0.6) })))).collect();
        std::thread::sleep(std::time::Duration::from_millis(100));
        while !asking.iter().all(|a| a.is_finished()) {
            let began = std::time::Instant::now();
            one(&db, 0.0);
            assert!(began.elapsed() < std::time::Duration::from_millis(500), "{:?}", began.elapsed());
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    assert!(began.elapsed() >= std::time::Duration::from_millis(3600), "{:?}", began.elapsed());
    db.write(|c| c.execute_batch(&format!("DROP SCHEMA {schema} CASCADE"))).unwrap();
}

/// Postgres refuses text with a NUL in it, and SQLite's holds one. It's told apart from what fails by itself, ends its write, and
/// isn't tried again; for a lookup it's an id that isn't there.
#[test]
fn text_with_a_nul_is_the_callers_mistake() {
    for f in each("nul") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        let find = |k: &str| db.query_row("SELECT v FROM kv WHERE k = ?", [k], |r| r.get::<_, i64>(0));
        assert_eq!(find("a\0b").known().unwrap(), None);
        if db.backend() == Backend::Sqlite {
            db.execute("INSERT INTO kv (k, v) VALUES (?, 1)", ["a\0b"]).unwrap();
            assert_eq!(find("a\0b").unwrap(), 1);
            continue;
        }
        let refused = |e: &Error| e.callers_mistake().is_some_and(|why| why.contains("NUL")) && !e.is_unavailable();
        assert!(refused(&find("a\0b").unwrap_err()));
        // Whatever the write did before is undone, also where it goes on as if nothing had been.
        let runs = AtomicUsize::new(0);
        for goes_on in [false, true] {
            let e = db
                .write(|c| {
                    runs.fetch_add(1, Ordering::SeqCst);
                    c.execute("INSERT INTO kv (k, v) VALUES ('before', 1)", ())?;
                    let r = c.execute("INSERT INTO kv (k, v) VALUES (?, 1)", ["a\0b"]);
                    if goes_on { Ok(()) } else { r.map(drop) }
                })
                .unwrap_err();
            assert!(refused(&e), "{e}");
        }
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        let e = db.write(|c| c.execute_many("INSERT INTO kv (k, v) VALUES (?, 1)", [["fine"], ["a\0b"]])).unwrap_err();
        assert!(refused(&e), "{e}");
        let e = db.write(|c| c.execute_pipeline(&[("INSERT INTO log (what) VALUES (?)", vec![vec![ValueRef::Text("a\0b")]])])).unwrap_err();
        assert!(refused(&e), "{e}");
        assert_eq!(db.query_row("SELECT COUNT(*) FROM kv", (), |r| r.get::<_, i64>(0)).unwrap(), 0);
        // Wrapped on its way, as most products have it.
        let wrapped = anyhow::Error::from(find("a\0b").unwrap_err()).context("looking it up");
        assert!(code_sql::callers_mistake(&wrapped).is_some() && !code_sql::unavailable(&wrapped));
        // One of several writes that go together: the others are written.
        let group = code_sql::group::Group::new(8, |c, items: &[String]| items.iter().map(|k| c.execute("INSERT INTO kv (k, v) VALUES (?, 1)", [k])).collect());
        std::thread::scope(|s| {
            for k in ["one", "a\0b", "two", "three"] {
                let group = &group;
                s.spawn(move || assert_eq!(group.write(db, k.to_string()).is_ok(), k != "a\0b", "{k}"));
            }
        });
    }
}

/// Postgres refuses a text that is too long for an index it's in, which SQLite takes: the caller's mistake too, for a write. Nobody has
/// such an id, so looking for one finds nothing. What a calculation can't hold is no caller's as far as anybody can tell.
#[test]
fn a_name_too_long_for_an_index_is_the_callers_mistake() {
    // (It doesn't pack, or a longer one would fit.)
    let mut x = 1u64;
    let long: String = std::iter::repeat_with(|| {
        x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        char::from(b'!' + (x >> 57) as u8 % 90)
    })
    .take(6000)
    .collect();
    for f in each("long") {
        let db = &f.db;
        db.ensure_schema(SCHEMA).unwrap();
        assert_eq!(db.query_row("SELECT v FROM kv WHERE k = ?", [&long], |r| r.get::<_, i64>(0)).optional().unwrap(), None);
        let insert = |k: &str| db.write(|c| c.execute("INSERT INTO kv (k, v) VALUES (?, 1)", [k]));
        insert(&long[..2000]).unwrap();
        // One that isn't in an index has any length.
        db.execute("INSERT INTO log (what) VALUES (?)", [&long]).unwrap();
        if db.backend() == Backend::Sqlite {
            insert(&long).unwrap();
            continue;
        }
        let e = insert(&long).unwrap_err();
        assert!(e.callers_mistake().is_some_and(|why| why.contains("too long")) && !e.is_unavailable(), "{e}");
        // One that the database made isn't what anybody sent, whatever that was.
        let made = "INSERT INTO kv (k, v) SELECT string_agg(md5(CAST(i AS TEXT)), ''), ? FROM generate_series(1, 200) AS i";
        for e in [db.execute(made, [1i64]).unwrap_err(), db.write(|c| c.execute_many(made, [[1i64]])).unwrap_err()] {
            assert!(e.callers_mistake().is_none() && e.code() == Some("54000"), "{e}");
        }
        // Several statements at once.
        let e = db.write(|c| c.execute_pipeline(&[("INSERT INTO log (what) VALUES (?)", vec![vec![ValueRef::Text("fine")]]), ("INSERT INTO kv (k, v) VALUES (?, 1)", vec![vec![ValueRef::Text(&long)]])])).unwrap_err();
        assert!(e.callers_mistake().is_some(), "{e}");
        let e = db.query_row("SELECT 9223372036854775807 + ?", [1i64], |r| r.get::<_, i64>(0)).unwrap_err();
        assert!(e.callers_mistake().is_none(), "{e}");
    }
}
