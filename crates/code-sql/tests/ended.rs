//! Sessions that end while many pools share a few (`code_sql::limit_connections`): by the server's hand, and by this process' own as they
//! are old. Its own binary, as the cap is per process. Postgres only (`ROLL_CODE_TEST_DATABASE`).

use code_sql::{Db, PgOptions, params};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

static TURN: Mutex<()> = Mutex::new(());
const MS: Duration = Duration::from_millis(1);

/// `n` pools that may have `cap` connections together, each with a table of its own.
fn pools(cap: usize, n: usize, age: Option<Duration>) -> Option<(MutexGuard<'static, ()>, Db, Vec<Db>)> {
    let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let url = std::env::var(code_sql::TEST_DATABASE_ENV).ok().filter(|u| !u.is_empty())?;
    // Who ends the sessions has one beside theirs, which never gets old.
    code_sql::limit_connections(&url, 1).unwrap();
    let admin = Db::connect(&url, "public", PgOptions { max_connections: 1, ..Default::default() }).unwrap();
    admin.query_row("SELECT 1", (), |r| r.get::<_, i64>(0)).unwrap();
    code_sql::limit_connections(&url, cap).unwrap().close_after(age);
    let all: Vec<Db> = (0..n).map(|i| Db::connect(&url, &format!("t_ended_{}_{i}", std::process::id()), PgOptions { max_connections: 2, ..Default::default() }).unwrap()).collect();
    for db in &all {
        db.ensure_schema("CREATE TABLE IF NOT EXISTS done (id INTEGER PRIMARY KEY, n INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS sums (k INTEGER PRIMARY KEY, n INTEGER NOT NULL);").unwrap();
        db.execute("INSERT INTO sums (k, n) VALUES (0, 0)", ()).unwrap();
    }
    Some((turn, admin, all))
}

fn sessions(admin: &Db, what: &str) -> i64 {
    let like = format!("roll-code t_ended_{}_%", std::process::id());
    admin.query_row(&format!("SELECT COUNT({what}) FROM pg_stat_activity WHERE application_name LIKE ?"), [&like], |r| r.get::<_, i64>(0)).unwrap()
}

fn clean(all: Vec<Db>) {
    for db in all {
        let schema = db.pg_schema().unwrap().to_string();
        db.write(|c| c.execute_batch(&format!("DROP SCHEMA {schema} CASCADE"))).unwrap();
    }
}

/// Every session is ended again and again, whoever has it: idle, between two statements, in a COMMIT, or while it's handed from one pool to
/// another. Every write is there once, and none is said to have failed: nobody waits for a connection in vain, either.
#[test]
fn sessions_that_the_server_ends_lose_and_repeat_nothing() {
    let Some((_turn, admin, all)) = pools(4, 9, None) else { return };
    let (stop, ended, done, most) = (AtomicBool::new(false), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let rounds = AtomicUsize::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            // (After so many writes and not after a time: a slow machine would get nothing done in between.)
            let mut next = 0;
            while !stop.load(SeqCst) {
                if done.load(SeqCst) >= next {
                    ended.fetch_add(sessions(&admin, "pg_terminate_backend(pid)") as usize, SeqCst);
                    rounds.fetch_add(1, SeqCst);
                    next = done.load(SeqCst) + 12;
                }
                std::thread::sleep(MS);
            }
        });
        let writers: Vec<_> = all
            .iter()
            .enumerate()
            .flat_map(|(p, db)| (0..3).map(move |w| (p, w, db)))
            .map(|(p, w, db)| {
                let (done, most, rounds) = (&done, &most, &rounds);
                s.spawn(move || {
                    for i in 0..30 {
                        let before = rounds.load(SeqCst);
                        let id = w * 1000 + i;
                        // (The second statement finds what the first wrote, or both are done again.)
                        let wrote = db.write(|c| {
                            c.execute("INSERT INTO done (id, n) VALUES (?, 1)", params![id])?;
                            let n: i64 = c.query_row("SELECT n FROM sums WHERE k = 0", (), |r| r.get(0))?;
                            c.execute("UPDATE sums SET n = ? WHERE k = 0", params![n + 1])
                        });
                        assert!(wrote.is_ok(), "pool {p}, write {id}: {:?}", wrote.err());
                        done.fetch_add(1, SeqCst);
                        most.fetch_max(rounds.load(SeqCst) - before, SeqCst);
                        std::thread::sleep(((id % 7) as u32 * 5) * MS);
                    }
                })
            })
            .collect();
        let failed = writers.into_iter().filter_map(|w| w.join().err()).count();
        stop.store(true, SeqCst);
        assert_eq!(failed, 0);
    });
    for db in &all {
        let (rows, sum) = (db.query_row("SELECT COUNT(*) FROM done", (), |r| r.get::<_, i64>(0)).unwrap(), db.query_row("SELECT n FROM sums WHERE k = 0", (), |r| r.get::<_, i64>(0)).unwrap());
        assert_eq!((rows, sum), (90, 90));
    }
    let (ended, rounds, most) = (ended.into_inner(), rounds.into_inner(), most.into_inner());
    println!("{ended} sessions ended in {rounds} rounds; a write lived through {most} of them at most");
    assert!(ended > 20, "{ended}");
    clean(all);
}

/// An idle session that the server ends is counted, and the next call doesn't notice.
#[test]
fn an_idle_session_that_the_server_ends_is_only_counted() {
    let Some((_turn, admin, all)) = pools(4, 1, None) else { return };
    let before = code_sql::ended_so_far();
    all[0].query_row("SELECT 1", (), |r| r.get::<_, i64>(0)).unwrap();
    let n = sessions(&admin, "pg_terminate_backend(pid)") as u64;
    let began = Instant::now();
    while code_sql::ended_so_far().by_others < before.by_others + n {
        assert!(began.elapsed() < Duration::from_secs(10), "{:?} of {n}", code_sql::ended_so_far());
        std::thread::sleep(5 * MS);
    }
    assert!(n > 0);
    all[0].query_row("SELECT 1", (), |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(code_sql::ended_so_far().by_others, before.by_others + n);
    clean(all);
}

/// Old ones are closed by this process: while nobody uses them, and when they come back. No call fails for it.
#[test]
fn old_sessions_are_closed_once_nobody_uses_them() {
    let Some((_turn, admin, all)) = pools(4, 3, Some(400 * MS)) else { return };
    let before = code_sql::ended_so_far();
    let began = Instant::now();
    let pid = |db: &Db| db.query_row("SELECT pg_backend_pid()", (), |r| r.get::<_, i64>(0)).unwrap();
    let mut pids = std::collections::BTreeSet::new();
    while began.elapsed() < Duration::from_secs(3) {
        pids.extend(all.iter().map(pid));
        std::thread::sleep(20 * MS);
    }
    assert!(pids.len() > 4, "asked without a break, the same sessions went on: {pids:?}");
    let began = Instant::now();
    while sessions(&admin, "*") > 0 {
        assert!(began.elapsed() < Duration::from_secs(10), "{} are open yet", sessions(&admin, "*"));
        std::thread::sleep(50 * MS);
    }
    let now = code_sql::ended_so_far();
    assert!(now.old > before.old && now.by_others == before.by_others, "{before:?} {now:?}");
    all[0].execute("INSERT INTO done (id, n) VALUES (1, 1)", ()).unwrap();
    clean(all);
}
