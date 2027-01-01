//! What a connection is that goes from one pool to another, when the process has all it may have (`code_sql::limit_connections`). Its own
//! binary: the cap is per process, so the tests take turns. Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::{Db, Isolation, PgOptions, params};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

static TURN: Mutex<()> = Mutex::new(());

/// Schemas of a test's own, with a table of the same name in each that says whose it is, and to whom Postgres sends what.
struct Its {
    url: String,
    schemas: Vec<String>,
    /// To the same schemas, connected before there was a cap: what they answer is always their own.
    apart: Vec<Db>,
    _turn: MutexGuard<'static, ()>,
}

impl Its {
    fn new(name: &str, n: usize) -> Option<Its> {
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let url = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty())?;
        // (A cap from the test before is in the way: this name of the same server hasn't one.)
        let schemas: Vec<String> = (0..n).map(|i| format!("t_{name}_{}_{i}", std::process::id())).collect();
        let apart: Vec<Db> = schemas.iter().map(|s| Db::connect(&other_name(&url), s, PgOptions::default()).unwrap()).collect();
        for (db, schema) in apart.iter().zip(&schemas) {
            db.ensure_schema("CREATE TABLE IF NOT EXISTS whose (k INTEGER PRIMARY KEY, name TEXT NOT NULL)").unwrap();
            db.execute("INSERT INTO whose (k, name) VALUES (1, ?)", params![schema.as_str()]).unwrap();
        }
        Some(Its { url, schemas, apart, _turn: turn })
    }

    fn pools(&self, cap: usize) -> Vec<Db> {
        code_sql::limit_connections(&self.url, cap).unwrap();
        self.schemas.iter().map(|s| Db::connect(&self.url, s, PgOptions::default()).unwrap()).collect()
    }
}

impl Drop for Its {
    fn drop(&mut self) {
        for (db, schema) in self.apart.iter().zip(&self.schemas) {
            let _ = db.write::<_, code_sql::Error>(|c| c.execute_batch(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")));
        }
    }
}

/// The same server under another name, which counts as another server.
fn other_name(url: &str) -> String {
    let other = if url.contains("127.0.0.1") { url.replacen("127.0.0.1", "localhost", 1) } else { url.replacen("localhost", "127.0.0.1", 1) };
    assert_ne!(other, url, "the test database is on this machine");
    other
}

fn pid(db: &Db) -> i64 {
    db.query_row("SELECT pg_backend_pid()", (), |r| r.get(0)).unwrap()
}

/// The one advisory lock that a claim of `k` takes.
fn claim(db: &Db) -> i64 {
    db.write_with::<_, code_sql::Error>(Isolation::ReadCommitted, |c| {
        c.claim("k")?;
        c.query_row("SELECT (CAST(classid AS BIGINT) << 32) | CAST(objid AS BIGINT) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid()", (), |r| r.get(0))
    })
    .unwrap()
}

fn setting(db: &Db, name: &str) -> String {
    db.query_row(&format!("SELECT current_setting('{name}')"), (), |r| r.get(0)).unwrap()
}

#[test]
fn a_connection_that_goes_to_another_pool_is_all_its_own() {
    let Some(its) = Its::new("hand", 2) else { return };
    let pools = its.pools(1);
    let one = pid(&pools[0]);
    // The same statements in turns: the same connection, and each sees its own table only, also in what it has prepared.
    for round in 0..20i64 {
        for (db, schema) in pools.iter().zip(&its.schemas) {
            assert_eq!(db.query_row("SELECT name FROM whose WHERE k = ?", params![1i64], |r| r.get::<_, String>(0)).unwrap(), *schema);
            db.write::<_, code_sql::Error>(|c| {
                let name: String = c.query_row("SELECT name FROM whose WHERE k = 1", (), |r| r.get(0))?;
                c.execute("INSERT INTO whose (k, name) VALUES (?, ?)", params![round + 2, name])
            })
            .unwrap();
            assert_eq!(pid(db), one, "no other connection was opened");
        }
    }
    for (db, schema) in its.apart.iter().zip(&its.schemas) {
        let counts = db.query_row("SELECT COUNT(*), COUNT(DISTINCT name), MIN(name) FROM whose", (), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).unwrap();
        assert_eq!(counts, (21, 1, schema.clone()));
    }

    // Claims are its own: those that another process makes of the same key in the same schema.
    let theirs: Vec<i64> = its.apart.iter().map(claim).collect();
    assert_ne!(theirs[0], theirs[1]);
    for _ in 0..2 {
        assert_eq!(pools.iter().map(claim).collect::<Vec<_>>(), theirs);
    }
    // And so are its wake-ups.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut heard: Vec<_> = its.apart.iter().map(|db| db.worker("q")).collect();
    let soon = |w: &mut code_sql::Worker, within| {
        let (began, within) = (std::time::Instant::now(), Duration::from_millis(within));
        rt.block_on(w.wait(within));
        began.elapsed() < within
    };
    // (Once each when it begins to listen.)
    heard.iter_mut().for_each(|w| assert!(soon(w, 5_000)));
    for (i, db) in pools.iter().enumerate() {
        db.write::<_, code_sql::Error>(|c| { c.wake("q"); Ok(()) }).unwrap();
        assert!(soon(&mut heard[i], 5_000), "pool {i}'s own");
        assert!(!soon(&mut heard[1 - i], 300), "not the other's");
    }

    // Nothing that was set for the one is there for the other.
    pools[0].write::<_, code_sql::Error>(|c| c.execute_batch("SET work_mem = '77MB'")).unwrap();
    assert_ne!(setting(&pools[1], "work_mem"), "77MB");
    assert_eq!(setting(&pools[1], "application_name"), format!("roll-code {}", its.schemas[1]));
    assert_eq!((pid(&pools[1]), setting(&pools[1], "statement_timeout").as_str()), (one, "1min"));

    // One that can't become the other's is closed, and nobody reads the wrong table: its schema is gone for a moment.
    let (schema, away) = (&its.schemas[1], format!("{}_away", its.schemas[1]));
    let rename = |a: &str, b: &str| its.apart[0].write::<_, code_sql::Error>(|c| c.execute_batch(&format!("ALTER SCHEMA {a} RENAME TO {b}"))).unwrap();
    assert_eq!(pid(&pools[0]), one);
    rename(schema, &away);
    let e = pools[1].query_row("SELECT name FROM whose WHERE k = 1", (), |r| r.get::<_, String>(0)).unwrap_err();
    assert!(e.to_string().contains("does not exist"), "{e}");
    rename(&away, schema);
    let name = |i: usize| pools[i].query_row("SELECT name FROM whose WHERE k = 1", (), |r| r.get::<_, String>(0)).unwrap();
    assert_eq!((name(1), name(0)), (its.schemas[1].clone(), its.schemas[0].clone()));
    let two = pid(&pools[0]);
    assert_ne!(one, two);
    // Or somebody ends it while it's idle.
    its.apart[0].query_row(&format!("SELECT pg_terminate_backend({two})"), (), |r| r.get::<_, bool>(0)).unwrap();
    assert_eq!((name(1), name(0), name(1)), (its.schemas[1].clone(), its.schemas[0].clone(), its.schemas[1].clone()));
    assert_ne!(pid(&pools[1]), two);
}

/// When one can't become another pool's, that one is closed and no other: the asker logs in, in its place.
#[test]
fn no_second_one_is_closed_for_a_pool_that_cant_have_it() {
    let Some(its) = Its::new("one", 3) else { return };
    let pools = its.pools(2);
    let had = [pid(&pools[0]), pid(&pools[1])];
    let (schema, away) = (&its.schemas[2], format!("{}_away", its.schemas[2]));
    let rename = |a: &str, b: &str| its.apart[0].write::<_, code_sql::Error>(|c| c.execute_batch(&format!("ALTER SCHEMA {a} RENAME TO {b}"))).unwrap();
    rename(schema, &away);
    let counted = || code_sql::opened_so_far()[schema.as_str()];
    let before = counted();
    pools[2].query_row("SELECT name FROM whose WHERE k = 1", (), |r| r.get::<_, String>(0)).unwrap_err();
    let now = counted();
    assert_eq!((now.connections - before.connections, now.in_place - before.in_place, now.handed - before.handed), (1, 1, 0));
    assert_eq!(pid(&pools[1]), had[1], "it was left alone");
    rename(&away, schema);
    assert_ne!(pid(&pools[0]), had[0]);
}

/// Nor does one get to another pool that somebody left in a transaction: what is set in it would be undone with it.
#[test]
fn one_left_in_a_transaction_is_closed() {
    let Some(its) = Its::new("tx", 2) else { return };
    let pools = its.pools(1);
    let one = pid(&pools[0]);
    let name = |i: usize| pools[i].query_row("SELECT name FROM whose WHERE k = 1", (), |r| r.get::<_, String>(0)).unwrap();
    // (Nobody does this. It isn't known to be in one, then.)
    pools[0].read::<_, code_sql::Error>(|c| c.execute_batch("BEGIN")).unwrap();
    assert_eq!(name(1), its.schemas[1]);
    assert_ne!(pid(&pools[1]), one);
    assert_eq!((name(0), name(1)), (its.schemas[0].clone(), its.schemas[1].clone()));
}

/// One that was opened too long ago isn't handed on any more.
#[test]
fn an_old_one_is_closed() {
    let Some(its) = Its::new("old", 2) else { return };
    code_sql::limit_connections(&its.url, 1).unwrap();
    let pools: Vec<Db> = its.schemas.iter().map(|s| Db::connect(&its.url, s, PgOptions { hands_on_for: Duration::from_secs(1), ..Default::default() }).unwrap()).collect();
    let one = pid(&pools[0]);
    assert_eq!(pid(&pools[1]), one);
    std::thread::sleep(Duration::from_millis(1_100));
    assert_eq!(pid(&pools[1]), one, "its own pool keeps it");
    assert_ne!(pid(&pools[0]), one);
}

/// A pool that can only read gets no connection of one that writes, and gives none.
#[test]
fn a_read_only_pool_keeps_to_itself() {
    let Some(its) = Its::new("ro", 2) else { return };
    let pools = its.pools(1);
    let reads = Db::connect_read_only(&its.url, &its.schemas[1], PgOptions::default()).unwrap();
    let mut had = Vec::new();
    for _ in 0..3 {
        had.push(pid(&pools[0]));
        assert_eq!(setting(&pools[0], "default_transaction_read_only"), "off");
        had.push(pid(&reads));
        assert_eq!(setting(&reads, "default_transaction_read_only"), "on");
    }
    assert_eq!(had.iter().collect::<std::collections::HashSet<_>>().len(), had.len(), "each had to be opened: {had:?}");
}

/// Twenty threads on five pools that share three connections: each answer is the asker's own.
#[test]
fn many_at_once_see_only_their_own() {
    let Some(its) = Its::new("many", 5) else { return };
    let pools = its.pools(3);
    let of = |all: &std::collections::BTreeMap<std::sync::Arc<str>, code_sql::Opened>| {
        let mine = all.iter().filter(|(name, _)| its.schemas.iter().any(|s| **s == ***name)).map(|(_, o)| *o);
        mine.fold((0, 0), |(opened, handed), o| (opened + o.connections, handed + o.handed))
    };
    let before = of(&code_sql::opened_so_far());
    std::thread::scope(|s| {
        for t in 0..20i64 {
            let (db, schema) = (&pools[t as usize % 5], &its.schemas[t as usize % 5]);
            s.spawn(move || {
                for i in 0..100i64 {
                    let (name, there): (String, String) =
                        db.query_row("SELECT name, CAST(current_schema() AS TEXT) FROM whose WHERE k = ?", params![1i64], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                    assert_eq!((&name, &there), (schema, schema));
                    if i % 4 == t % 4 {
                        db.write_with::<_, code_sql::Error>(Isolation::ReadCommitted, |c| c.execute("INSERT INTO whose (k, name) VALUES (?, CAST(current_schema() AS TEXT))", params![10 + t * 1000 + i])).unwrap();
                    }
                }
            });
        }
    });
    for (db, schema) in its.apart.iter().zip(&its.schemas) {
        let counts = db.query_row("SELECT COUNT(*), COUNT(DISTINCT name), MIN(name) FROM whose", (), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).unwrap();
        assert_eq!(counts, (1 + 4 * 25, 1, schema.clone()));
    }
    let after = of(&code_sql::opened_so_far());
    let (opened, handed) = (after.0 - before.0, after.1 - before.1);
    println!("{opened} opened, {handed} handed over");
    assert!(opened <= 6 && handed > 50, "{opened} opened, {handed} handed over");
}
