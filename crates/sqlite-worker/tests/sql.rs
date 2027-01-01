//! SQL in a worker answers as plain SQLite does, whichever of a database's connections runs it.

mod common;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rusqlite::types::ValueRef;
use sqlite_worker::*;
use std::sync::Arc;
use std::time::Duration;

test_worker!();

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 60_000, answer_bytes: 32 << 20, truncate: false };

async fn open(change: impl FnOnce(&mut Config)) -> Arc<Db> {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    change(&mut cfg);
    Db::open(&Pool::new(cfg), common::database().await, |_| {}).unwrap()
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, SqlError> {
    with(c, sql, vec![]).await
}

async fn with(c: &mut Conn, sql: &str, args: Vec<Value>) -> Result<Answer, SqlError> {
    match c.execute(Statement::new(sql, args), BOUNDS).await {
        Ok(a) => Ok(a),
        Err(Error::Sql(e)) => Err(e),
        Err(e) => panic!("{sql}: {e}"),
    }
}

async fn one(c: &mut Conn, sql: &str) -> Value {
    run(c, sql).await.unwrap_or_else(|e| panic!("{sql}: {e}")).rows.remove(0).remove(0)
}

fn int(n: i64) -> Value {
    Value::Integer(n)
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

/// The same statement in plain SQLite: its rows, or its error.
fn plain(db: &rusqlite::Connection, sql: &str) -> Result<Vec<Vec<Value>>, (i32, String)> {
    let failed = |e: rusqlite::Error| match e {
        rusqlite::Error::SqliteFailure(e, m) => (e.extended_code, m.unwrap_or_default()),
        rusqlite::Error::SqlInputError { error, msg, .. } => (error.extended_code, msg),
        e => panic!("{sql}: {e}"),
    };
    let mut s = db.prepare(sql).map_err(failed)?;
    let n = s.column_count();
    let mut rows = s.raw_query();
    let mut out = vec![];
    while let Some(row) = rows.next().map_err(failed)? {
        out.push(
            (0..n)
                .map(|i| match row.get_ref_unwrap(i) {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(v) => Value::Integer(v),
                    ValueRef::Real(v) => Value::Real(v),
                    ValueRef::Text(v) => text(std::str::from_utf8(v).unwrap()),
                    ValueRef::Blob(v) => Value::Blob(v.to_vec()),
                })
                .collect(),
        );
    }
    Ok(out)
}

fn random_statement(r: &mut StdRng) -> String {
    let t = ["a", "b"][r.gen_range(0..2)];
    let k = r.gen_range(0..400);
    let v = match r.gen_range(0..6) {
        0 => "NULL".to_string(),
        1 => r.r#gen::<i64>().to_string(),
        2 => format!("{:?}", r.gen_range(-1e6..1e6)),
        3 => format!("x'{:08x}'", r.r#gen::<u32>()),
        4 => format!("printf('%.*c', {}, 'é')", r.gen_range(1..9000)),
        _ => format!("'text {}'", r.gen_range(0..1000)),
    };
    let low = r.gen_range(0..400);
    let span = r.gen_range(1..80);
    match r.gen_range(0..22) {
        0..=5 => format!("INSERT INTO {t}(k, v, n) VALUES ({k}, {v}, {low})"),
        6 => format!("INSERT INTO {t}(k, v, n) VALUES ({k}, {v}, {low}) ON CONFLICT(k) DO UPDATE SET v = excluded.v, n = n + 1 RETURNING k, n"),
        7 => format!("INSERT OR IGNORE INTO {t}(k, v, n) SELECT value, 'series ' || value, value % 7 FROM json_each('[{low},{},{},{}]')", low + 1, low + 2, low + 3),
        8 => format!("UPDATE {t} SET v = {v} WHERE k BETWEEN {low} AND {}", low + span),
        9 => format!("UPDATE {t} SET n = n * 2 + 1 WHERE n < {low}"),
        10 => format!("DELETE FROM {t} WHERE k BETWEEN {low} AND {}", low + span / 4),
        11 => format!("DELETE FROM {t} WHERE n = {} RETURNING *", low % 50),
        12 => format!("SELECT * FROM {t} WHERE k = {k}"),
        13 => format!("SELECT k, typeof(v), length(v), n FROM {t} ORDER BY n, k LIMIT {span}"),
        14 => format!("SELECT count(*), sum(n), max(k), total(length(v)) FROM {t}"),
        15 => format!("SELECT a.k, b.v FROM a JOIN b ON a.n = b.n ORDER BY a.k, b.k LIMIT {span}"),
        16 => format!("SELECT n, count(*), group_concat(k) FROM (SELECT * FROM {t} ORDER BY k) GROUP BY n HAVING count(*) > 1 ORDER BY n"),
        17 => "BEGIN".into(),
        18 => "COMMIT".into(),
        19 => "ROLLBACK".into(),
        20 => ["SAVEPOINT s", "RELEASE s", "ROLLBACK TO s"][r.gen_range(0..3)].into(),
        _ => ["SELECT nothing FROM a", "INSERT INTO c VALUES (1, 99999)", "CREATE INDEX IF NOT EXISTS by_v ON b(v)", "DROP INDEX IF EXISTS by_v", "ANALYZE", "SELEC 1"][r.gen_range(0..6)].into(),
    }
}

/// Random statements, some in transactions, on a connection that changes whenever no transaction is open; small caches and
/// early staging, so that pages come from everywhere they can.
#[tokio::test]
async fn random_statements_answer_as_in_plain_sqlite() {
    let one_seed = async |seed: u64| {
        let mut r = StdRng::seed_from_u64(seed);
        let db = open(|c| {
            c.limits.cache_bytes = 64 * PAGE as u64;
            c.limits.connection_cache_bytes = 16 * PAGE as u64;
            c.limits.stage_bytes = 8 * PAGE as u64;
        }).await;
        let real = rusqlite::Connection::open_in_memory().unwrap();
        let mut c = db.connect().await.unwrap();
        for sql in [
            "CREATE TABLE a(id INTEGER PRIMARY KEY, k INTEGER UNIQUE, v, n INTEGER NOT NULL)",
            "CREATE TABLE b(k INTEGER PRIMARY KEY, v, n INTEGER CHECK (n < 100000)) WITHOUT ROWID",
            "CREATE TABLE c(id INTEGER PRIMARY KEY, a INTEGER REFERENCES a(k))",
            "CREATE INDEX by_n ON a(n)",
            "CREATE TRIGGER t AFTER DELETE ON a BEGIN UPDATE b SET n = n + 1 WHERE k = old.k; END",
        ] {
            assert!(run(&mut c, sql).await.is_ok() && plain(&real, sql).is_ok());
        }
        for i in 0..700 {
            let sql = random_statement(&mut r);
            let (ours, real_answer) = (run(&mut c, &sql).await, plain(&real, &sql));
            match (&ours, &real_answer) {
                (Ok(a), Ok(rows)) => assert_eq!(&a.rows, rows, "seed {seed}, statement {i}: {sql}"),
                (Err(e), Err((code, message))) => assert_eq!((e.code, &e.message), (*code, message), "seed {seed}, statement {i}: {sql}"),
                _ => panic!("seed {seed}, statement {i}: {sql}: {ours:?} but SQLite {real_answer:?}"),
            }
            assert_eq!(c.state().autocommit, real.is_autocommit(), "seed {seed}, statement {i}: {sql}");
            if let Ok(a) = &ours
                && a.ran.changes > 0
            {
                assert_eq!(a.ran.changes, real.changes(), "{sql}");
                assert_eq!(a.ran.last_insert_rowid, one(&mut c, "SELECT last_insert_rowid()").await.as_i64(), "{sql}");
            }
            if c.state().autocommit && r.gen_bool(0.3) {
                let other = db.connect().await.unwrap();
                c = other;
            }
        }
        if !c.state().autocommit {
            run(&mut c, "ROLLBACK").await.unwrap();
        }
        assert_eq!(one(&mut c, "PRAGMA integrity_check").await, text("ok"));
    };
    tokio::join!(one_seed(1), one_seed(2), one_seed(3), one_seed(4));
}

trait AsInt {
    fn as_i64(&self) -> i64;
}

impl AsInt for Value {
    fn as_i64(&self) -> i64 {
        match self {
            Value::Integer(n) => *n,
            v => panic!("{v:?} isn't an integer"),
        }
    }
}

#[tokio::test]
async fn values_come_back_exactly() {
    let db = open(|_| {}).await;
    let mut c = db.connect().await.unwrap();
    let blob: Vec<u8> = (0..100_000u32).map(|n| (n * 7) as u8).collect();
    let values = vec![Value::Null, int(i64::MIN), int(i64::MAX), Value::Real(0.1), Value::Real(f64::INFINITY), text(""), text("é\u{1f980}"), Value::Blob(vec![]), Value::Blob(blob)];
    let a = with(&mut c, "SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?", values.clone()).await.unwrap();
    assert_eq!(a.rows, [values]);
    // By name, with or without the sign, and both kinds together.
    let named = Statement { sql: "SELECT :a, @b, ?3".into(), args: vec![Value::Null, Value::Null, int(3)], named: vec![("a".into(), int(1)), ("@b".into(), int(2))], want_rows: true };
    assert_eq!(c.execute(named, BOUNDS).await.unwrap().rows, [[int(1), int(2), int(3)]]);
    for (sql, args, says) in [
        ("SELECT ?, ?", vec![int(1)], "no value for the parameter ?2"),
        ("SELECT 1", vec![int(1)], "1 values for 0 parameters"),
        ("SELECT 1; SELECT 2", vec![], "one statement at a time: send several as a batch"),
        (" -- nothing", vec![], "there is no SQL statement"),
        ("SELECT CAST(x'ff' AS TEXT) AS t", vec![], "the text in t isn't valid UTF-8: read it with CAST(… AS BLOB)"),
    ] {
        assert_eq!(with(&mut c, sql, args).await.unwrap_err().message, says, "{sql}");
    }
    let d = c.describe("SELECT 1 AS n, ?2, :x".into()).await.unwrap();
    assert_eq!((d.params, d.columns.len(), d.is_readonly, d.is_explain), (vec![None, Some("?2".into()), Some(":x".into())], 3, true, false));
}

#[tokio::test]
async fn extensions_are_there() {
    let db = open(|_| {}).await;
    let mut c = db.connect().await.unwrap();
    c.sequence(
        "CREATE VIRTUAL TABLE docs USING fts5(body); INSERT INTO docs VALUES ('the quick fox'), ('a lazy dog');
         CREATE VIRTUAL TABLE boxes USING rtree(id, x0, x1); INSERT INTO boxes VALUES (1, 0, 10), (2, 20, 30);
         CREATE VIRTUAL TABLE near USING vec0(e float[3]); INSERT INTO near(rowid, e) VALUES (1, '[1,0,0]'), (2, '[0,1,0]'), (3, '[0.9,0.1,0]');"
            .into(),
        BOUNDS,
    )
    .await
    .unwrap();
    // (Another connection finds them too.)
    drop(std::mem::replace(&mut c, db.connect().await.unwrap()));
    assert_eq!(one(&mut c, "SELECT highlight(docs, 0, '[', ']') FROM docs WHERE docs MATCH 'fox'").await, text("the quick [fox]"));
    assert_eq!(one(&mut c, "SELECT id FROM boxes WHERE x0 > 15").await, int(2));
    assert_eq!(run(&mut c, "SELECT rowid FROM near WHERE e MATCH '[1,0,0]' ORDER BY distance LIMIT 2").await.unwrap().rows, [[int(1)], [int(3)]]);
    assert_eq!(one(&mut c, "SELECT round(pow(2, 0.5) * cos(pi()), 3)").await, Value::Real(-1.414));
    assert_eq!(one(&mut c, "SELECT '{\"a\":[1,2]}' ->> '$.a[1]'").await, int(2));
    assert_eq!(one(&mut c, "SELECT datetime(0, 'unixepoch', 'localtime')").await, text("1970-01-01 00:00:00"));
}

#[tokio::test]
async fn readers_keep_their_snapshot_and_writers_take_turns() {
    let db = open(|c| c.limits.lock_wait_ms = 300).await;
    let (mut a, mut b) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    run(&mut a, "CREATE TABLE t(n)").await.unwrap();
    run(&mut a, "INSERT INTO t VALUES (1)").await.unwrap();
    // A reader doesn't see what's committed after it began, nor wait for it.
    run(&mut b, "BEGIN").await.unwrap();
    assert_eq!(one(&mut b, "SELECT sum(n) FROM t").await, int(1));
    for _ in 0..5 {
        run(&mut a, "UPDATE t SET n = n + 1").await.unwrap();
    }
    assert_eq!(one(&mut b, "SELECT sum(n) FROM t").await, int(1));
    // It can't write on top of what it hasn't seen, and doesn't keep others from writing.
    assert_eq!(code_name(run(&mut b, "UPDATE t SET n = 0").await.unwrap_err().code), "SQLITE_BUSY_SNAPSHOT");
    assert!(!b.state().writing);
    run(&mut a, "UPDATE t SET n = n + 1").await.unwrap();
    run(&mut b, "COMMIT").await.unwrap();
    assert_eq!(one(&mut b, "SELECT sum(n) FROM t").await, int(7));
    // One writes at a time; the next waits, but not forever.
    run(&mut b, "BEGIN IMMEDIATE").await.unwrap();
    assert!(b.state().writing);
    assert_eq!(run(&mut a, "INSERT INTO t VALUES (2)").await.unwrap_err().message, "database is locked");
    assert_eq!(one(&mut a, "SELECT count(*) FROM t").await, int(1));
    run(&mut b, "INSERT INTO t VALUES (3)").await.unwrap();
    // Dropping a connection rolls back, and lets the one that waits go on.
    let (waited, ()) = tokio::join!(run(&mut a, "INSERT INTO t VALUES (4)"), async { drop(b) });
    waited.unwrap();
    assert_eq!(one(&mut a, "SELECT group_concat(n) FROM t").await, text("7,4"));
    // Many at once: none is lost, none fails.
    let db = open(|_| {}).await;
    run(&mut db.connect().await.unwrap(), "CREATE TABLE t(n)").await.unwrap();
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let db = db.clone();
        all.spawn(async move {
            let mut c = db.connect().await.unwrap();
            for i in 0..25 {
                run(&mut c, &format!("INSERT INTO t VALUES ({i})")).await.unwrap();
            }
        });
    }
    all.join_all().await;
    assert_eq!(one(&mut db.connect().await.unwrap(), "SELECT count(*) FROM t").await, int(300));
}

/// A transaction larger than what the worker keeps, rolled back, committed and vacuumed away.
#[tokio::test]
async fn large_transactions() {
    let db = open(|c| {
        c.limits.stage_bytes = 1 << 20;
        c.limits.transaction_bytes = 40 << 20;
    }).await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(id INTEGER PRIMARY KEY, b BLOB)").await.unwrap();
    let fill = |n: u32| format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n}) INSERT INTO t(b) SELECT randomblob(1000) FROM s");
    run(&mut c, "BEGIN").await.unwrap();
    run(&mut c, &fill(8000)).await.unwrap();
    run(&mut c, "UPDATE t SET b = zeroblob(900) WHERE id % 3 = 0").await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM t WHERE length(b) = 900").await, int(2666));
    run(&mut c, "ROLLBACK").await.unwrap();
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, int(0));
    run(&mut c, &fill(12000)).await.unwrap();
    let mut other = db.connect().await.unwrap();
    assert_eq!(one(&mut other, "SELECT sum(length(b)) FROM t").await, int(12_000_000));
    assert_eq!(one(&mut other, "PRAGMA integrity_check").await, text("ok"));
    // Over the bound: an error that says so, and nothing of it is there.
    let e = run(&mut c, &fill(60_000)).await.unwrap_err();
    assert_eq!((code_name(e.code), e.message.as_str()), ("SQLITE_FULL", "the transaction changes more than 40 MB: do it in smaller ones"));
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, int(12000));
    c.settle().await.unwrap();
    let before = db.store().snapshot().unwrap().pages();
    run(&mut c, "DELETE FROM t WHERE id > 100").await.unwrap();
    run(&mut c, "VACUUM").await.unwrap();
    c.settle().await.unwrap();
    let after = db.store().snapshot().unwrap().pages();
    assert!(before > 3000 && after < 60, "{before} pages, then {after}");
    assert_eq!(one(&mut other, "SELECT count(*) FROM t").await, int(100));
    assert_eq!(one(&mut other, "PRAGMA integrity_check").await, text("ok"));
}

/// A commit that the database can't store in time is busy, as SQLite says it: nothing of it is there, and it can be made again.
#[tokio::test]
async fn a_commit_that_waits_too_long_is_busy() {
    let db = open(|c| c.wait = Duration::from_millis(300)).await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    let other = db.store().write(None, Duration::from_secs(1)).await.unwrap();
    let e = run(&mut c, "INSERT INTO t VALUES (1)").await.unwrap_err();
    assert_eq!((code_name(e.code), e.message.as_str()), ("SQLITE_BUSY", "the database has more writes than it can store at the moment: try again"));
    // To try COMMIT again wouldn't bring back what was in the transaction: that isn't "busy".
    run(&mut c, "BEGIN").await.unwrap();
    run(&mut c, "INSERT INTO t VALUES (2)").await.unwrap();
    let e = run(&mut c, "COMMIT").await.unwrap_err();
    assert_eq!((code_name(e.code), e.message.as_str()), ("SQLITE_ABORT_ROLLBACK", "the database has more writes than it can store at the moment: the transaction was rolled back, begin it again"));
    drop(other);
    run(&mut c, "INSERT INTO t VALUES (3)").await.unwrap();
    assert_eq!(one(&mut c, "SELECT group_concat(n) FROM t").await, text("3"));
}

#[tokio::test]
async fn a_connection_leaves_nothing_to_the_next() {
    let db = open(|c| c.limits.connections = 1).await;
    let mut c = db.connect().await.unwrap();
    c.sequence("CREATE TABLE t(n INTEGER PRIMARY KEY); INSERT INTO t VALUES (41); CREATE TEMP TABLE mine(n); PRAGMA foreign_keys = OFF; BEGIN; INSERT INTO t VALUES (42);".into(), BOUNDS).await.unwrap();
    drop(c);
    let mut c = db.connect().await.unwrap();
    assert_eq!(one(&mut c, "SELECT last_insert_rowid()").await, int(0));
    assert_eq!(one(&mut c, "PRAGMA foreign_keys").await, int(1));
    assert_eq!(one(&mut c, "SELECT group_concat(n) FROM t").await, text("41"));
    assert_eq!(run(&mut c, "SELECT * FROM mine").await.unwrap_err().message, "no such table: mine");
    // One that only read and wrote is used again, without what it counted.
    run(&mut c, "INSERT INTO t VALUES (50)").await.unwrap();
    let (counts, all) = (c.state().counts, "SELECT last_insert_rowid() || ' ' || changes() || ' ' || total_changes()");
    drop(c);
    let mut c = db.connect().await.unwrap();
    c.describe("SELECT 1".into()).await.unwrap();
    assert_eq!((one(&mut c, all).await, c.state().counts), (text("0 0 0"), Counts::default()));
    drop(c);
    // Unless its user goes on from there.
    let mut c = db.connect().await.unwrap();
    c.go_on_from(counts);
    assert_eq!(one(&mut c, all).await, text("50 1 1"));
    // Every setting stays with who made it.
    for setting in ["analysis_limit = 7", "recursive_triggers = 1", "busy_timeout = 1", "encoding = 'UTF-8'", "auto_vacuum = FULL"] {
        run(&mut c, &format!("PRAGMA {setting}")).await.unwrap();
        assert!(c.state().session, "{setting}");
        drop(c);
        c = db.connect().await.unwrap();
    }
    // (That one is for the next VACUUM. Of a reader it's refused, but not when somebody only asks what it is.)
    let reads = Bounds { read_only: true, ..BOUNDS };
    assert!(c.execute(Statement::new("PRAGMA auto_vacuum = FULL", vec![]), reads).await.is_err());
    drop(c);
    let mut c = db.connect().await.unwrap();
    c.describe("PRAGMA auto_vacuum = FULL".into()).await.unwrap();
    drop(c);
    let mut c = db.connect().await.unwrap();
    run(&mut c, "VACUUM").await.unwrap();
    assert_eq!(one(&mut c, "PRAGMA auto_vacuum").await, int(0));
    // And one is for a database without tables.
    let db = open(|c| c.limits.connections = 1).await;
    let mut c = db.connect().await.unwrap();
    let _ = run(&mut c, "PRAGMA encoding = 'UTF-16le'").await;
    drop(c);
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    assert_eq!(one(&mut c, "PRAGMA encoding").await, text("UTF-8"));
}

/// A database that may not grow any further is still there for all that doesn't make it larger.
#[tokio::test]
async fn a_database_that_may_not_grow() {
    let db = open(|_| {}).await;
    let (mut c, mut other) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    let fill = |n: u32| format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n}) INSERT INTO t(b) SELECT randomblob(1000) FROM s");
    c.sequence(format!("CREATE TABLE t(id INTEGER PRIMARY KEY, b); CREATE INDEX i ON t(b); CREATE TABLE u(n); {}", fill(2000)), BOUNDS).await.unwrap();
    // (`snapshot` is of what is stored.)
    c.settle().await.unwrap();
    let pages = db.store().snapshot().unwrap().pages();
    // (Said again and again it isn't more each time.)
    for _ in 0..3 {
        db.may_grow(Some(0));
        for c in [&mut c, &mut other] {
            let e = run(c, &fill(500)).await.unwrap_err();
            assert_eq!((code_name(e.code), e.message.starts_with("the database may not grow any further")), ("SQLITE_FULL", true), "{e}");
        }
        while run(&mut c, "INSERT INTO t(b) VALUES (randomblob(3000))").await.is_ok() {}
    }
    assert!(run(&mut c, "CREATE TABLE more AS SELECT * FROM t").await.is_err());
    other.settle().await.unwrap();
    let now = db.store().snapshot().unwrap().pages();
    let most = pages.next_multiple_of(16);
    assert!(now <= most, "{pages} pages, then {now}");
    assert_eq!(one(&mut other, "SELECT count(*) FROM t WHERE id <= 2000").await, int(2000));
    run(&mut other, "UPDATE t SET b = 1 WHERE id = 1").await.unwrap();
    for i in 0..10 {
        run(&mut c, &format!("DELETE FROM t WHERE id % 10 = {i} AND id > 100")).await.unwrap();
    }
    run(&mut c, "DROP TABLE u").await.unwrap();
    // What was freed can be used.
    run(&mut other, &fill(1000)).await.unwrap();
    other.settle().await.unwrap();
    let now = db.store().snapshot().unwrap().pages();
    assert!(now <= most, "{pages} pages, then {now}");
    run(&mut c, "VACUUM").await.unwrap();
    assert_eq!(one(&mut c, "PRAGMA integrity_check").await, text("ok"));
    db.may_grow(None);
    run(&mut c, &fill(3000)).await.unwrap();
    c.settle().await.unwrap();
    drop((c, other));
    // Nor does it grow by being opened again and again.
    let most = db.store().snapshot().unwrap().pages().next_multiple_of(16);
    let mut db = db;
    for _ in 0..4 {
        let store = db.store().clone();
        assert!(db.try_close());
        db = Db::open(&Pool::new(Config::new(Program::test())), store, |_| {}).unwrap();
        db.may_grow(Some(0));
        let mut c = db.connect().await.unwrap();
        while run(&mut c, "INSERT INTO t(b) VALUES (randomblob(3000))").await.is_ok() {}
        c.settle().await.unwrap();
        assert!(db.store().snapshot().unwrap().pages() <= most);
    }
}

/// What is left of an account's storage is an end that a statement comes to in the middle: nothing of it stays.
#[tokio::test]
async fn a_database_grows_by_what_is_left() {
    let db = open(|_| {}).await;
    let mut c = db.connect().await.unwrap();
    let fill = |n: u32| format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {n}) INSERT INTO t(b) SELECT randomblob(1000) FROM s");
    c.sequence(format!("CREATE TABLE t(id INTEGER PRIMARY KEY, b); {}", fill(200)), BOUNDS).await.unwrap();
    c.settle().await.unwrap();
    let before = db.store().snapshot().unwrap().pages();
    db.may_grow(Some(1 << 20));
    let e = run(&mut c, &fill(2000)).await.unwrap_err();
    assert_eq!(code_name(e.code), "SQLITE_FULL", "{e}");
    assert_eq!(one(&mut c, "SELECT count(*) FROM t").await, int(200));
    run(&mut c, &fill(500)).await.unwrap();
    while run(&mut c, &fill(10)).await.is_ok() {}
    c.settle().await.unwrap();
    let grown = (db.store().snapshot().unwrap().pages() - before) * 4;
    assert!((900..=1024 + 64).contains(&grown), "{grown} KB");
    run(&mut c, "DELETE FROM t").await.unwrap();
    db.may_grow(None);
    run(&mut c, &fill(3000)).await.unwrap();
}

/// While nothing may be written, what is there can be read, and a transaction that had begun to write goes on to its end.
#[tokio::test]
async fn a_database_that_may_not_be_written() {
    let db = open(|_| {}).await;
    let (mut c, mut reads, mut other) = (db.connect().await.unwrap(), db.connect().await.unwrap(), db.connect().await.unwrap());
    c.sequence("CREATE TABLE t(n INTEGER); CREATE TABLE u(n); INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    c.sequence("BEGIN; INSERT INTO t VALUES (2)".into(), BOUNDS).await.unwrap();
    run(&mut reads, "BEGIN").await.unwrap();
    assert_eq!(one(&mut reads, "SELECT count(*) FROM t").await, int(1));
    for _ in 0..2 {
        // (It answers before the other one, too.)
        db.may_grow(Some(0));
        db.may_write(false);
    }
    run(&mut c, "INSERT INTO t VALUES (3)").await.unwrap();
    run(&mut c, "COMMIT").await.unwrap();
    let refused = |e: SqlError| assert!(code_name(e.code) == "SQLITE_READONLY" && e.message.starts_with("this account's databases store too much"), "{e:?}");
    for c in [&mut c, &mut other, &mut db.connect().await.unwrap()] {
        for sql in [
            "INSERT INTO t VALUES (4)", "UPDATE t SET n = 5", "DELETE FROM t", "DROP TABLE u", "CREATE TABLE v(n)", "VACUUM", "BEGIN IMMEDIATE", "PRAGMA user_version = 3",
            "INSERT INTO t SELECT randomblob(1000000)",
        ] {
            refused(run(c, sql).await.expect_err(sql));
        }
        assert_eq!(one(c, "SELECT group_concat(n) FROM t").await, text("1,2,3"));
        run(c, "CREATE TEMP TABLE mine(n)").await.unwrap();
    }
    match db.rewrite().await.err() {
        Some(Error::Sql(e)) => refused(e),
        e => panic!("an import: {e:?}"),
    }
    // One that only read can't begin to write, and reads on.
    refused(run(&mut reads, "DELETE FROM u").await.unwrap_err());
    assert_eq!(one(&mut reads, "SELECT count(*) FROM t").await, int(1));
    run(&mut reads, "COMMIT").await.unwrap();
    db.may_write(true);
    run(&mut other, "DELETE FROM t WHERE n = 1").await.unwrap();
    assert_eq!(one(&mut c, "SELECT group_concat(n) FROM t").await, text("2,3"));
    run(&mut reads, "DROP TABLE u").await.unwrap();
}

/// Once a database is closed nothing is answered from it, also on a connection that was open: it may be another one's data now.
#[tokio::test]
async fn a_closed_database_answers_nobody() {
    for _ in 0..10 {
        let db = open(|_| {}).await;
        let mut c = db.connect().await.unwrap();
        run(&mut c, "BEGIN").await.unwrap();
        db.close();
        assert!(matches!(c.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await, Err(Error::Lost(_))));
        assert!(matches!(db.connect().await, Err(Error::Closed)));
    }
}

/// The same of a connection that was being made meanwhile, while its process began.
#[tokio::test(flavor = "multi_thread")]
async fn a_connection_made_during_a_close_answers_nothing() {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let pool = Pool::new(cfg);
    let (mut closed, mut lost) = (0, 0);
    for ms in 0..40 {
        let store = common::database().await;
        let db = Db::open(&pool, store.clone(), |_| {}).unwrap();
        let connects = tokio::spawn({
            let db = db.clone();
            async move { db.connect().await }
        });
        tokio::time::sleep(Duration::from_millis(ms)).await;
        db.close();
        store.close_soon().await.unwrap();
        match connects.await.unwrap() {
            Err(Error::Closed) => closed += 1,
            Err(e) => panic!("after {ms} ms: {e}"),
            Ok(mut c) => {
                let said = c.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await;
                assert!(matches!(said, Err(Error::Lost(_))), "after {ms} ms: {said:?}");
                lost += 1;
            }
        }
    }
    println!("close: {closed} weren't connected, {lost} were and heard nothing");
}

#[tokio::test]
async fn what_is_read_and_written_is_counted() {
    let db = open(|_| {}).await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(id INTEGER PRIMARY KEY, n)").await.unwrap();
    let ran = run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 500) INSERT INTO t(n) SELECT i FROM s").await.unwrap().ran;
    assert_eq!((ran.changes, ran.rows_written, ran.last_insert_rowid), (500, 500, 500));
    assert_eq!(run(&mut c, "SELECT * FROM t WHERE n = 7").await.unwrap().ran.rows_read, 500);
    assert_eq!(run(&mut c, "SELECT * FROM t WHERE id = 7").await.unwrap().ran.rows_read, 1);
    assert_eq!(run(&mut c, "SELECT * FROM t WHERE id BETWEEN 10 AND 19").await.unwrap().ran.rows_read, 10);
    // An index's entries are written too: one for each row, also when the row moves in it.
    assert_eq!(run(&mut c, "CREATE INDEX by_n ON t(n)").await.unwrap().ran.rows_written, 500);
    for (sql, written) in [
        ("INSERT INTO t(n) VALUES (1000), (1001)", 4),
        ("UPDATE t SET n = n + 5000 WHERE id <= 10", 20),
        ("DELETE FROM t WHERE id > 490", 24),
        ("CREATE TABLE w(k PRIMARY KEY, v) WITHOUT ROWID", 0),
        ("INSERT INTO w SELECT DISTINCT id % 10, 0 FROM t", 10),
        ("UPDATE w SET v = 1 WHERE k < 5", 5),
        ("CREATE TRIGGER tr AFTER INSERT ON w BEGIN INSERT INTO t(n) VALUES (new.k); END", 0),
        ("INSERT INTO w VALUES (77, 0)", 3),
    ] {
        assert_eq!(run(&mut c, sql).await.unwrap().ran.rows_written, written, "{sql}");
    }
    assert_eq!(one(&mut c, "SELECT sqlite_version()").await, text(sqlite_version()));
    let short = Bounds { answer_bytes: 200, truncate: true, ..BOUNDS };
    let a = c.execute(Statement::new("SELECT * FROM t", vec![]), short).await.unwrap();
    assert!(a.ran.truncated && a.rows.len() < 20, "{} rows", a.rows.len());
    let e = c.execute(Statement::new("UPDATE t SET n = 0 RETURNING *", vec![]), Bounds { truncate: false, ..short }).await.unwrap_err();
    assert!(e.to_string().starts_with("the answer is larger than"), "{e}");
    assert_eq!(one(&mut c, "SELECT count(*) FROM t WHERE n = 0").await, int(0));
}
