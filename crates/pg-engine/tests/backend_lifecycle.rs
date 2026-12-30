mod common;
use common::{engine_query, pgclient::PgClient, render, statements};
use pg_engine::{
    engine::{Engine, EngineOptions},
    session::Session,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let mut out = String::new();
    for stmt in statements(sql) {
        let part = render(&stmt, &engine_query(s, &stmt));
        assert!(!part.contains("ERROR"), "{part}");
        out.push_str(&part);
    }
    out.lines()
        .filter(|l| {
            !l.starts_with("> ") && !l.starts_with("-- ") && !l.is_empty() && !l.contains(':')
        })
        .map(str::to_owned)
        .collect()
}
fn open(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        password: None,
        max_prepared_transactions: 5,
        ..EngineOptions::default()
    })
    .unwrap()
}
fn on_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

/// A connection of `pid` to `db` on a thread of its own: what `sql` returns there, once it
/// is connected and has run it.
fn connect_and_ask(e: &Arc<Engine>, pid: i32, db: &'static str, sql: &'static str) -> std::sync::mpsc::Receiver<Vec<String>> {
    let e = e.clone();
    let (done, got) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut s = e.connect(pid, db, "postgres", "t").unwrap();
            let _ = done.send(rows(&mut s, sql));
        })
        .unwrap();
    got
}

/// Directory `from` copied as it is, a server writing to it: what a kill leaves.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        match e.file_type().unwrap().is_dir() {
            true => copy_dir(&e.path(), &to),
            false => drop(std::fs::copy(e.path(), &to).unwrap()),
        }
    }
}

fn wait_held(what: &str) {
    let started = Instant::now();
    while pg_engine::engine::held_for_test() == 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What a connection waits for when it starts: its own database's open, and nothing of
/// another session's or another database's (PostgreSQL's backends start in their own
/// database under their own snapshot).
/// - With database `held_open`'s open held where it starts (its files read and its WAL
///   replayed after that), a second connection to it waits for that one open (it doesn't
///   open the database again), and connections to `postgres` start, run and end meanwhile.
///   (One lock held through the open made them wait.)
/// - With a role change's commit held where it has taken the cluster-wide catalogs' lock,
///   connections start and see the role as it was; one made after the commit returned sees
///   the change. (Every connection took that lock.)
///
/// (Either way waiting, this stops at the 20 s it gives a connection.)
#[test]
fn a_connection_waits_for_its_own_database_only() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut admin = e.connect(1, "postgres", "postgres", "admin").unwrap();
        rows(&mut admin, "CREATE DATABASE held_open; CREATE ROLE held_role");
        // (Closed, if making it left it open: the next connection opens it.)
        e.close_idle(Duration::ZERO);
        let limit = "SELECT rolconnlimit FROM pg_roles WHERE rolname = 'held_role'";
        let started = |got: std::sync::mpsc::Receiver<Vec<String>>, want: &str, what: &str| {
            assert_eq!(got.recv_timeout(Duration::from_secs(20)).as_deref(), Ok(&[want.to_string()][..]), "{what}");
        };

        pg_engine::engine::hold_for_test(Some("open held_open"));
        let first = connect_and_ask(&e, 2, "held_open", "SELECT current_database()");
        wait_held("the connection never came to open the database");
        let second = connect_and_ask(&e, 3, "held_open", "SELECT current_database()");
        for pid in 4..8 {
            started(connect_and_ask(&e, pid, "postgres", "SELECT current_database()"), "postgres", "a connection to postgres while another database is being opened");
        }
        assert_eq!(rows(&mut admin, "SELECT 1"), ["1"]);
        // (Both wait: the first in the open, the second for it.)
        assert_eq!(pg_engine::engine::held_for_test(), 1);
        assert!(first.try_recv().is_err() && second.try_recv().is_err());
        pg_engine::engine::hold_for_test(None);
        started(first, "held_open", "the connection that opened the database");
        started(second, "held_open", "the connection that waited for the open");

        pg_engine::engine::hold_for_test(Some("shared catalog commit"));
        let change = {
            let e = e.clone();
            let (done, got) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn(move || {
                    let mut s = e.connect(8, "postgres", "postgres", "t").unwrap();
                    rows(&mut s, "ALTER ROLE held_role CONNECTION LIMIT 3");
                    let _ = done.send(());
                })
                .unwrap();
            got
        };
        wait_held("the role change never came to commit");
        for (pid, db) in [(9, "postgres"), (10, "held_open"), (11, "postgres"), (12, "held_open")] {
            started(connect_and_ask(&e, pid, db, limit), "-1", "a connection while a role change commits");
        }
        assert!(change.try_recv().is_err());
        pg_engine::engine::hold_for_test(None);
        change.recv_timeout(Duration::from_secs(20)).expect("the role change");
        for (pid, db) in [(13, "postgres"), (14, "held_open")] {
            started(connect_and_ask(&e, pid, db, limit), "3", "a connection after the role change");
        }
        // A database closed through a role change gets it when a connection opens it. (Closed
        // once the sessions above are gone: only `postgres`, the admin's, stays open.)
        let closing = Instant::now();
        while e.open_databases() > 1 {
            assert!(closing.elapsed() < Duration::from_secs(20), "held_open stays open");
            e.close_idle(Duration::ZERO);
            std::thread::sleep(Duration::from_millis(2));
        }
        rows(&mut admin, "ALTER ROLE held_role CONNECTION LIMIT 5");
        started(connect_and_ask(&e, 15, "held_open", limit), "5", "a connection opening a database closed through a role change");
        // A database's options are each set by themselves, and a rollback puts back its own only.
        // (Each wrote all of them as it had read them.)
        let options = "SELECT datconnlimit || ' ' || datallowconn || ' ' || datistemplate FROM pg_database WHERE datname = 'held_open'";
        let mut other = e.connect(19, "postgres", "postgres", "t").unwrap();
        rows(&mut admin, "BEGIN; ALTER DATABASE held_open CONNECTION LIMIT 9");
        rows(&mut other, "ALTER DATABASE held_open IS_TEMPLATE true");
        rows(&mut admin, "ROLLBACK");
        assert_eq!(rows(&mut other, options), ["-1 true true"]);
        rows(&mut admin, "BEGIN; ALTER DATABASE held_open CONNECTION LIMIT 9");
        rows(&mut other, "ALTER DATABASE held_open CONNECTION LIMIT 8");
        rows(&mut admin, "ROLLBACK");
        assert_eq!(rows(&mut other, options), ["8 true true"]);
        // Each in the transaction alone until it commits, and undone by ROLLBACK TO. (They were in the
        // cluster's list of databases at once, for good if the server was killed.)
        rows(&mut admin, "BEGIN; ALTER DATABASE held_open CONNECTION LIMIT 9; SAVEPOINT s; ALTER DATABASE held_open IS_TEMPLATE false CONNECTION LIMIT 10; ALTER DATABASE held_open OWNER TO held_role; ROLLBACK TO s");
        assert_eq!((rows(&mut admin, options), rows(&mut other, options)), (vec!["9 true true".to_string()], vec!["8 true true".to_string()]));
        rows(&mut admin, "COMMIT");
        assert_eq!(rows(&mut other, options), ["9 true true"]);
        drop(other);
        e.shutdown();
        drop(admin);
        drop(e);

        // A role change comes into the catalog of a database where a new table is just being
        // committed. (`held_for_test` counts who has come to a point held.)
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), password: None, ..EngineOptions::default() }).unwrap();
        let mut admin = e.connect(1, "postgres", "postgres", "admin").unwrap();
        rows(&mut admin, "CREATE DATABASE held");
        rows(&mut admin, "CREATE ROLE held_role; CREATE ROLE other_role");
        for db in ["doomed", "old_name"] {
            rows(&mut admin, &format!("CREATE DATABASE {db}"));
        }
        // (Opening it brings it up to date: before the holds.)
        let open = e.connect(8, "held", "postgres", "t").unwrap();
        let held = |n: usize, what: &str| {
            let at = Instant::now();
            while pg_engine::engine::held_for_test() < n {
                assert!(at.elapsed() < Duration::from_secs(20), "{what} never came");
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let ended = |got: std::sync::mpsc::Receiver<Vec<String>>, what: &str| drop(got.recv_timeout(Duration::from_secs(20)).expect(what));
        let tables = |pid: i32, want: &str, what: &str| {
            let sql = "SELECT string_agg(relname, ' ' ORDER BY relname) FROM pg_class WHERE relname ~ '^made'";
            started(connect_and_ask(&e, pid, "held", sql), want, what);
        };
        // Made from the catalog before the table's, and committed after it. (It took the catalog
        // of its commit for the one it was made from: the table was gone, for good.)
        pg_engine::engine::hold_for_test(Some("publish a catalog of held|shared catalogs of held"));
        let made = connect_and_ask(&e, 2, "held", "CREATE TABLE made_1(a int)");
        held(1, "the new table's commit");
        let change = connect_and_ask(&e, 3, "postgres", "ALTER ROLE held_role CONNECTION LIMIT 7");
        held(2, "the role change");
        pg_engine::engine::hold_for_test(Some("shared catalogs of held"));
        ended(made, "the new table");
        pg_engine::engine::hold_for_test(None);
        ended(change, "the role change");
        tables(4, "made_1", "a table committed while a role change came into its database");
        // Published first, with the table in it, and DDL from before both commits after it. (That
        // took the role change's for the only catalog since its own, and for its base.)
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (done, older) = std::sync::mpsc::channel();
        let e2 = e.clone();
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                let mut s = e2.connect(5, "held", "postgres", "t").unwrap();
                let _ = done.send(rows(&mut s, "BEGIN; CREATE TABLE made_2(a int)"));
                wait.recv().unwrap();
                let _ = done.send(rows(&mut s, "COMMIT"));
            })
            .unwrap();
        older.recv_timeout(Duration::from_secs(20)).expect("the older transaction's table");
        pg_engine::engine::hold_for_test(Some("publish a catalog of held"));
        let made = connect_and_ask(&e, 6, "held", "CREATE TABLE made_3(a int)");
        held(1, "the new table's commit");
        rows(&mut admin, "ALTER ROLE held_role CONNECTION LIMIT 8");
        go.send(()).unwrap();
        held(2, "the older transaction's commit");
        pg_engine::engine::hold_for_test(None);
        ended(older, "the older transaction's commit");
        ended(made, "the new table");
        tables(7, "made_1 made_2 made_3", "tables published after a role change that has one of them");
        // (A table so lost leaves its rows in the store: `roll-engine --find-lost-tables`.)
        assert_eq!(e.lost_tables().unwrap(), Vec::<String>::new());
        // A commit that is refused takes its role change with it, and the next one goes on.
        let f = |n: i32| format!("CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT {n}'");
        let mut refused = e.connect(20, "held", "postgres", "t").unwrap();
        rows(&mut refused, &format!("{}; BEGIN; {}; CREATE ROLE refused_role", f(1), f(2)));
        let mut other = e.connect(21, "held", "postgres", "t").unwrap();
        rows(&mut other, &f(3));
        assert!(refused.query("COMMIT").is_err_and(|e| e.code == "40001"));
        rows(&mut other, "ALTER ROLE held_role CONNECTION LIMIT 8");
        assert_eq!(rows(&mut other, "SELECT count(*) FROM pg_roles WHERE rolname = 'refused_role'"), ["0"]);
        drop((refused, other));
        // Killed while a role change is under way. Committed in its own database, it is in all of them
        // at the next start, as what the same transaction made there is (`noted`); not committed, in
        // none. A build that didn't note it lost it, and must not take the next change with it, which
        // had the same version (that one passed for up to date by the number, and its next role
        // change wrote the other's away in every database).
        let copies = tempfile::tempdir().unwrap();
        pg_engine::engine::hold_for_test(Some("role change its database hasn't committed"));
        let database = "SELECT pg_get_userbyid(datdba) || ' ' || datconnlimit FROM pg_database WHERE datname = 'old_name'";
        let change = connect_and_ask(&e, 9, "held", "BEGIN; CREATE ROLE new_role CONNECTION LIMIT 9; CREATE TABLE owned(a int); ALTER TABLE owned OWNER TO new_role; ALTER DATABASE old_name OWNER TO new_role; ALTER DATABASE old_name CONNECTION LIMIT 7; COMMIT");
        held(1, "the role change");
        copy_dir(dir.path(), &copies.path().join("before"));
        pg_engine::engine::hold_for_test(Some("role change before the registry has it"));
        let mut open = open;
        while rows(&mut open, "SELECT count(*) FROM pg_class WHERE relname = 'owned'") != ["1"] {
            std::thread::sleep(Duration::from_millis(2));
        }
        held(1, "the role change's commit");
        copy_dir(dir.path(), &copies.path().join("noted"));
        // (What else changes the cluster-wide catalogs waits for it: not one whose outcome is unknown.)
        let gone = connect_and_ask(&e, 12, "postgres", "DROP DATABASE doomed");
        let renamed = connect_and_ask(&e, 13, "postgres", "ALTER DATABASE old_name RENAME TO new_name");
        std::thread::sleep(Duration::from_millis(200));
        assert!(gone.try_recv().is_err() && renamed.try_recv().is_err(), "they waited");
        pg_engine::engine::hold_for_test(None);
        ended(change, "the role change");
        ended(gone, "DROP DATABASE");
        ended(renamed, "ALTER DATABASE");
        assert_eq!(rows(&mut admin, "SELECT string_agg(datname, ' ') FROM pg_database WHERE datname IN ('doomed', 'old_name', 'new_name')"), ["new_name"]);
        assert_eq!(rows(&mut admin, &database.replace("old_name", "new_name")), ["new_role 7"]);
        drop((open, admin));
        e.shutdown();
        // (Noted before anything of it is committed.)
        let noted = |copy: &str| -> serde_json::Value {
            let registry = std::fs::read(copies.path().join(copy).join("databases.json")).unwrap();
            serde_json::from_slice::<serde_json::Value>(&registry).unwrap()["changing"].clone()
        };
        assert!(noted("before").is_object() && noted("before") == noted("noted"), "{}", noted("before"));
        let unnoted = copies.path().join("unnoted");
        copy_dir(&copies.path().join("noted"), &unnoted);
        let registry = unnoted.join("databases.json");
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        assert!(json.as_object_mut().unwrap().remove("changing").is_some());
        std::fs::write(&registry, serde_json::to_vec(&json).unwrap()).unwrap();
        // Its database can't be opened any more: the others work, and roles stay as they are until it
        // is dropped, or opens: then the change is in the databases that are open already too.
        let oid = json["databases"].as_array().unwrap().iter().find(|d| d["name"] == "held").unwrap()["oid"].to_string();
        let roles = "SELECT string_agg(rolname, ' ' ORDER BY rolname) FROM pg_roles WHERE rolname ~ '_role$' AND rolname !~ '^pg_'";
        for (copy, repaired, have) in [("dropped", false, "held_role later_role other_role"), ("repaired", true, "held_role later_role new_role other_role")] {
            let dir = copies.path().join(copy);
            copy_dir(&copies.path().join("noted"), &dir);
            let manifest = dir.join("base").join(&oid).join("MANIFEST");
            let whole = std::fs::read(&manifest).unwrap();
            std::fs::write(&manifest, "not one").unwrap();
            let e = Engine::open(EngineOptions { data_dir: dir, password: None, ..EngineOptions::default() }).unwrap();
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            assert!(e.connect(2, "held", "postgres", "t").is_err());
            rows(&mut s, "CREATE TABLE still_works(a int)");
            rows(&mut s, "CREATE DATABASE another");
            rows(&mut s, "DROP DATABASE another");
            assert_eq!(rows(&mut s, "SELECT count(*) FROM pg_database WHERE datname = 'another'"), ["0"]);
            let Err(refused) = s.query("CREATE ROLE later_role") else { panic!("a role made while the last change isn't known") };
            assert!(refused.code == "55000" && refused.detail.as_deref().is_some_and(|d| d.contains("\"held\"")), "{refused:?}");
            if repaired {
                std::fs::write(&manifest, whole).unwrap();
                drop(e.connect(3, "held", "postgres", "t").unwrap());
                assert_eq!(rows(&mut s, roles), ["held_role new_role other_role"], "in a session of another database");
            } else {
                rows(&mut s, "DROP DATABASE held");
            }
            rows(&mut s, "CREATE ROLE later_role");
            assert_eq!(rows(&mut s, roles), [have], "{copy}");
            drop(s);
            e.shutdown();
        }
        // It opens, but isn't what was noted: it has lost its roles (what its files held; the WAL has
        // its version still), or its directory is an older copy, or one that made another change of
        // that version. The cluster's stay. (They were taken for the change by the number: with the
        // damaged one's no role was left to log in with.)
        let open = |copy: &str| Engine::open(EngineOptions { data_dir: copies.path().join(copy), password: None, ..EngineOptions::default() }).unwrap();
        copy_dir(&copies.path().join("before"), &copies.path().join("other"));
        let e = open("other");
        ended(connect_and_ask(&e, 1, "held", "ALTER ROLE other_role CONNECTION LIMIT 77"), "another change of that version");
        e.shutdown();
        for copy in ["damaged", "older", "diverged"] {
            copy_dir(&copies.path().join("noted"), &copies.path().join(copy));
            let base = copies.path().join(copy).join("base").join(&oid);
            if copy == "damaged" {
                std::fs::remove_file(base.join("MANIFEST")).unwrap();
            } else {
                std::fs::remove_dir_all(&base).unwrap();
                copy_dir(&copies.path().join(if copy == "older" { "before" } else { "other" }).join("base").join(&oid), &base);
            }
            let e = open(copy);
            let have = "SELECT string_agg(rolname || rolconnlimit, ' ' ORDER BY rolname) FROM pg_roles WHERE rolname ~ '_role$' AND rolname !~ '^pg_'";
            for (k, db) in ["postgres", "held"].into_iter().enumerate() {
                if copy != "damaged" || db == "postgres" {
                    started(connect_and_ask(&e, 1 + k as i32, db, have), "held_role8 other_role-1", &format!("{copy}: roles in {db}"));
                }
            }
            ended(connect_and_ask(&e, 4, "postgres", "ALTER ROLE other_role CONNECTION LIMIT 5"), "a role change");
            e.shutdown();
        }
        // Two starts have ended while opening it: the next doesn't, and a connection settles it.
        copy_dir(&copies.path().join("noted"), &copies.path().join("tried"));
        let registry = copies.path().join("tried").join("databases.json");
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        json["changing"]["tries"] = 2.into();
        std::fs::write(&registry, serde_json::to_vec(&json).unwrap()).unwrap();
        let e = open("tried");
        started(connect_and_ask(&e, 1, "postgres", roles), "held_role other_role", "roles before it is opened");
        started(connect_and_ask(&e, 2, "held", roles), "held_role new_role other_role", "roles once it is");
        started(connect_and_ask(&e, 3, "postgres", roles), "held_role new_role other_role", "roles of another database then");
        assert!(noted("tried").is_null());
        e.shutdown();
        for (copy, limit, table, owner) in [("before", "", "none", "postgres -1"), ("noted", "9 ", "new_role", "new_role 7"), ("unnoted", "", "unknown", "postgres -1")] {
            let e = Engine::open(EngineOptions { data_dir: copies.path().join(copy), password: None, ..EngineOptions::default() }).unwrap();
            let limits = "SELECT string_agg(rolconnlimit::text, ' ' ORDER BY rolname) FROM pg_roles WHERE rolname IN ('held_role', 'new_role', 'other_role')";
            for (n, db) in ["held", "postgres"].into_iter().enumerate() {
                started(connect_and_ask(&e, 2 + n as i32, db, database), owner, &format!("{copy}: the database's owner and limit in {db}"));
            }
            let owner = "SELECT coalesce((SELECT coalesce((SELECT rolname::text FROM pg_roles r WHERE r.oid = relowner), 'unknown') FROM pg_class WHERE relname = 'owned'), 'none')";
            started(connect_and_ask(&e, 1, "held", owner), table, &format!("{copy}: the table's owner"));
            let changes = [("postgres", "ALTER ROLE other_role CONNECTION LIMIT 5", format!("8 {limit}5")), ("held", "ALTER ROLE held_role CONNECTION LIMIT 6", format!("6 {limit}5"))];
            for (n, (db, change, want)) in changes.into_iter().enumerate() {
                let n = 10 * n as i32;
                ended(connect_and_ask(&e, n + 10, db, change), change);
                for (k, at) in ["held", "postgres"].into_iter().enumerate() {
                    started(connect_and_ask(&e, n + 11 + k as i32, at, limits), &want, &format!("{copy}: {at} after {change}"));
                }
            }
            e.shutdown();
        }
    });
}

#[test]
fn fast_own_transaction_waiters() {
    on_thread(|| {
        for snapshot in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let e = open(dir.path());
            let mut a = e.connect(1, "postgres", "postgres", "holder").unwrap();
            let mut observer = e.connect(3, "postgres", "postgres", "observer").unwrap();
            rows(
                &mut a,
                "CREATE TABLE cic1 (x int); CREATE TABLE cic2 (y int)",
            );
            rows(
                &mut a,
                if snapshot {
                    "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1"
                } else {
                    "BEGIN; LOCK TABLE cic1 IN ROW EXCLUSIVE MODE"
                },
            );
            assert_eq!(
                rows(&mut a, "SELECT txid_current_if_assigned() IS NULL"),
                ["t"]
            );
            let waiter_engine = e.clone();
            let waiter = std::thread::Builder::new().stack_size(64 << 20).spawn(move || {
                let mut b = waiter_engine.connect(2, "postgres", "postgres", "waiter").unwrap();
                rows(&mut b, "SET statement_timeout = '8s'; CREATE INDEX CONCURRENTLY cic1_x ON cic1 ((x + 1))");
            }).unwrap();
            let start = Instant::now();
            let blocked = loop {
                let pids = rows(&mut observer, "SELECT pg_blocking_pids(2)::text");
                if pids == ["{1}"] {
                    break true;
                }
                if waiter.is_finished() || start.elapsed() >= Duration::from_secs(5) {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let locks = rows(
                &mut observer,
                "SELECT locktype, mode, granted FROM pg_locks WHERE pid IN (1,2) ORDER BY pid,locktype,mode,granted",
            );
            println!("snapshot={snapshot} blocked={blocked} locks={locks:?}");
            let waiting = rows(
                &mut observer,
                "SELECT count(*) > 0 FROM pg_locks WHERE pid=2 AND NOT granted",
            ) == ["t"];
            rows(&mut a, "COMMIT");
            waiter.join().unwrap();
            assert!(
                blocked,
                "CIC must wait for xid0 holder; snapshot={snapshot}"
            );
            assert!(
                waiting,
                "pg_locks must expose the waiter; snapshot={snapshot}"
            );
            assert_eq!(
                rows(&mut observer, "SELECT pg_blocking_pids(2)::text"),
                ["{}"]
            );
            drop((a, observer));
            e.shutdown();
        }
    });
}

#[test]
fn same_pid_old_session_end_preserves_new_idle_statistics() {
    // Embedded callers supply pids: ending an older session must not remove its replacement's slot.
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut old = e.connect(1, "postgres", "postgres", "old").unwrap();
        rows(
            &mut old,
            "CREATE TABLE stslot (x int); SELECT pg_stat_force_next_flush()",
        );
        let mut new = e.connect(1, "postgres", "postgres", "new").unwrap();
        let mut observer = e.connect(3, "postgres", "postgres", "observer").unwrap();
        rows(&mut new, "SELECT pg_stat_force_next_flush()");
        rows(&mut new, "INSERT INTO stslot VALUES (1)");
        let q = "SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname='stslot'";
        assert_eq!(rows(&mut observer, q), ["0"]);
        drop(old);
        std::thread::sleep(Duration::from_millis(10_500));
        let seen = rows(&mut observer, q);
        println!("same_pid_idle_seen={seen:?}");
        drop(new);
        assert_eq!(
            rows(&mut observer, q),
            ["1"],
            "new session end flushes its own slot"
        );
        assert_eq!(
            seen,
            ["1"],
            "old session end must retain the new session's idle-stat registration"
        );
        drop(observer);
        e.shutdown();
    });
}

/// statement_timeout holds for the whole of a CREATE INDEX CONCURRENTLY, the waits of its later
/// transactions too (`end_txn_midway`): its wait for an older snapshot times out as 18.6's
/// does, the index left INVALID, where it waited for the snapshot to go.
#[test]
fn statement_timeout_covers_a_concurrent_index_builds_waits() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut a = e.connect(1, "postgres", "postgres", "t").unwrap();
        rows(&mut a, "CREATE TABLE cto (x int); INSERT INTO cto VALUES (1); BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM cto");
        let e2 = e.clone();
        let (done, got) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                let mut b = e2.connect(2, "postgres", "postgres", "t").unwrap();
                let mut out = String::new();
                for stmt in statements("SET statement_timeout = '300ms'; CREATE INDEX CONCURRENTLY cto_x ON cto (x)") {
                    out.push_str(&render(&stmt, &engine_query(&mut b, &stmt)));
                }
                let _ = done.send(out);
            })
            .unwrap();
        let out = got.recv_timeout(Duration::from_secs(20));
        rows(&mut a, "COMMIT");
        let out = out.expect("the index build outwaited its statement_timeout");
        assert!(out.contains("canceling statement due to statement timeout"), "{out}");
        assert_eq!(rows(&mut a, "SELECT indisvalid FROM pg_index WHERE indexrelid = 'cto_x'::regclass"), ["f"]);
        drop(a);
        e.shutdown();
    });
}

/// Until the one client's statement waits, and goes on doing so: for its client to read (its socket's buffers full, which the
/// kernel may still enlarge), for a lock or in pg_sleep. (A fixed time was too short on a busy machine: what was canceled then
/// was still being computed.)
fn wait_until_it_waits(ctl: &mut Session, sql: &str) {
    let (started, mut seen) = (Instant::now(), 0);
    while seen < 10 {
        assert!(started.elapsed() < Duration::from_secs(60), "it doesn't wait: {sql}");
        let waits = rows(ctl, "SELECT wait_event FROM pg_stat_activity WHERE backend_type = 'client backend' AND state = 'active' AND pid <> pg_backend_pid()");
        seen = match waits.first().map(String::as_str) {
            Some("ClientWrite") => seen + 1,
            Some("PgSleep" | "advisory") => return,
            _ => 0,
        };
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A session that sends to a client that doesn't read waits for it, and a cancel changes nothing about that. A termination
/// ends it at once, as in 18.6: pg_terminate_backend's, DROP DATABASE's and the server's stop. (It stayed for good, with its locks.)
/// A client that is slow gets all there is.
#[test]
fn a_client_that_does_not_read_holds_its_session_until_a_termination() {
    // (Each message is more than the socket's buffers ever hold: a cancel ends the statement between two of them, as in 18.6.)
    const SENDS: [&str; 3] = [
        "SELECT repeat('x', 30000000) FROM generate_series(1, 4)",
        "COPY (SELECT repeat('x', 30000000) FROM generate_series(1, 4)) TO STDOUT",
        "DO $$ BEGIN FOR i IN 1..4 LOOP RAISE NOTICE '%', repeat('x', 30000000); END LOOP; END $$",
    ];
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let auth = pg_engine::server::AuthMethod::Trust;
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap().to_string();
    let connect = |db: &str| PgClient::connect(&addr, "postgres", "pw", db).unwrap();
    let mut ctl = e.connect(1_000_000, "postgres", "postgres", "ctl").unwrap();
    rows(&mut ctl, "CREATE DATABASE unread");
    let there = |ctl: &mut Session| rows(ctl, "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend' AND state = 'active' AND pid <> pg_backend_pid()") == ["1"];
    let sending = |ctl: &mut Session, db: &str, sql: &str| {
        let mut c = connect(db);
        c.simple_query("CREATE TEMP TABLE left_here (a int); CREATE TYPE pg_temp.left_type AS ENUM ('a')").unwrap();
        c.send_query(sql).unwrap();
        wait_until_it_waits(ctl, sql);
        assert_eq!(rows(ctl, "SELECT wait_event_type, wait_event FROM pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid()"), ["Client | ClientWrite"], "{sql}");
        c
    };
    let gone = |ctl: &mut Session, what: &str| {
        let started = Instant::now();
        while there(ctl) {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let signal = |ctl: &mut Session, f: &str| drop(rows(ctl, &format!("SELECT {f}(pid) FROM pg_stat_activity WHERE state = 'active' AND backend_type = 'client backend' AND pid <> pg_backend_pid()")));
    for sql in SENDS {
        let c = sending(&mut ctl, "postgres", sql);
        signal(&mut ctl, "pg_cancel_backend");
        std::thread::sleep(Duration::from_millis(400));
        assert!(there(&mut ctl), "a cancel ended it: {sql}");
        signal(&mut ctl, "pg_terminate_backend");
        gone(&mut ctl, sql);
        // (Its temporary objects too: that commit isn't the client's.)
        let started = Instant::now();
        while rows(&mut ctl, "SELECT count(*) FROM pg_type WHERE typname LIKE 'left%'") != ["0"] {
            assert!(started.elapsed() < Duration::from_secs(10), "its temporary objects stay: {sql}");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(c);
    }
    let c = sending(&mut ctl, "unread", SENDS[0]);
    rows(&mut ctl, "DROP DATABASE unread WITH (FORCE)");
    drop(c);
    let mut slow = sending(&mut ctl, "postgres", SENDS[0]);
    let got = slow.results().unwrap();
    assert!(matches!(&got[..], [common::Event::Result { rows, .. }] if rows.len() == 4 && rows.iter().all(|r| r[0].as_ref().is_some_and(|v| v.len() == 30_000_000))), "a slow client gets less");
    let c = sending(&mut ctl, "postgres", SENDS[0]);
    drop((ctl, slow));
    e.terminate_client_backends();
    let started = Instant::now();
    while e.client_backends() > 0 {
        assert!(started.elapsed() < Duration::from_secs(10), "the server's stop waits for it");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(c);
    e.shutdown();
}

/// A statement's rows and notices go to the client before its transaction commits. A session terminated meanwhile commits
/// nothing, in no way: later statements of the string, a handler and a procedure's COMMIT included. If the client has gone, a
/// notice that can't be sent ends the session too; rows that can't only end it at the next statement. A cancel meanwhile is an
/// error, but for rows that were all made before. (Each is 18.6's: it committed most of them.)
#[test]
fn what_the_client_was_not_sent_is_not_committed() {
    const WIDE: &str = "repeat('x', 30000000)";
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let auth = pg_engine::server::AuthMethod::Trust;
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap().to_string();
    let mut ctl = e.connect(1_000_000, "postgres", "postgres", "ctl").unwrap();
    let raise = |then: &str| format!("DECLARE m text := {WIDE}; BEGIN {then} END");
    let said = "INSERT INTO t VALUES (1); RAISE NOTICE '%', m;";
    rows(&mut ctl, &format!("CREATE TABLE t (i int); CREATE TABLE d (i int);
        CREATE PROCEDURE p() LANGUAGE plpgsql AS $$ {} $$;
        CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ {} $$;
        CREATE CONSTRAINT TRIGGER c AFTER INSERT ON d DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION f()",
        raise(&format!("{said} COMMIT; INSERT INTO t VALUES (2);")), raise("RAISE NOTICE '%', m; RETURN new;")));
    let caught = "EXCEPTION WHEN others OR query_canceled OR admin_shutdown THEN NULL; END; INSERT INTO t VALUES (1);";
    rows(&mut ctl, "SELECT pg_advisory_lock(7)");
    // (Apart, for the network to say after the first send that nobody is there: an emulated one takes its time, and 18.6 commits there
    // too, twice in a hundred times.)
    let few = "INSERT INTO t SELECT g FROM generate_series(1, 30) g, pg_sleep(0.7) RETURNING repeat('x', 1000) || pg_sleep(0.05)";
    let cases = [
        ("INSERT INTO t SELECT g FROM generate_series(1, 30000) g RETURNING repeat('x', 1000)".to_string(), "0", "0", "30000"),
        (format!("INSERT INTO t VALUES (1) RETURNING {WIDE}; INSERT INTO t VALUES (2)"), "0", "0", "2"),
        (format!("WITH w AS (INSERT INTO t VALUES (1) RETURNING i) SELECT {WIDE} FROM w"), "0", "1", "1"),
        (format!("DO $$ {} $$", raise(said)), "0", "0", "0"),
        (format!("DO $$ {} $$", raise("BEGIN RAISE NOTICE '%', m; EXCEPTION WHEN others OR query_canceled THEN NULL; END; INSERT INTO t VALUES (1);")), "0", "0", "1"),
        (format!("BEGIN; DO $$ {} $$; COMMIT", raise(said)), "0", "0", "0"),
        (format!("INSERT INTO t VALUES (1), (2) RETURNING {WIDE}"), "0", "0", "2"),
        (format!("SELECT {WIDE}; INSERT INTO t VALUES (1); DROP TABLE IF EXISTS nope"), "0", "0", "0"),
        // (Its client has gone when the notice comes, and nothing looks after that.)
        ("SELECT repeat('x', 100000); INSERT INTO t VALUES (1); SELECT pg_sleep(0.7); DROP TABLE IF EXISTS nope".into(), "0", "0", "0"),
        // (A few times what is sent at once: the first goes to a client that has gone, the next fails. It's noticed by what
        // comes after.)
        (format!("{few}; SELECT 1"), "0", "0", "0"),
        (format!("BEGIN; {few}; COMMIT"), "0", "0", "0"),
        (few.into(), "0", "30", "0"),
        // (Nothing is being sent: the client's going isn't seen.)
        (format!("DO $$ BEGIN BEGIN PERFORM pg_sleep(0.7); {caught} END $$"), "0", "1", "1"),
        (format!("SET lock_timeout = 700; DO $$ BEGIN BEGIN PERFORM pg_advisory_lock(7); {caught} END $$"), "0", "1", "1"),
        ("CALL p()".into(), "0", "0", "0"),
        ("INSERT INTO d VALUES (1)".into(), "0", "0", "0"),
    ];
    for (sql, terminated, gone, canceled) in &cases {
        for (end, want) in [("pg_terminate_backend", terminated), ("", gone), ("pg_cancel_backend", canceled)] {
            let mut c = PgClient::connect(&addr, "postgres", "pw", "postgres").unwrap();
            c.send_query(sql).unwrap();
            wait_until_it_waits(&mut ctl, sql);
            if !end.is_empty() {
                rows(&mut ctl, &format!("SELECT {end}(pid) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()"));
                std::thread::sleep(Duration::from_millis(50));
            }
            if end == "pg_cancel_backend" {
                c.results().unwrap();
            }
            drop(c);
            let started = Instant::now();
            while e.client_backends() > 0 {
                assert!(started.elapsed() < Duration::from_secs(10), "{end:?}: {sql}");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(rows(&mut ctl, "SELECT (SELECT count(*) FROM t) + (SELECT count(*) FROM d)"), [*want], "{end:?}: {sql}");
            rows(&mut ctl, "TRUNCATE t, d");
        }
    }
    // PREPARE TRANSACTION asks as a commit does: the last thing its deferred trigger does raises a notice, which reaches nobody
    // (rv-a375-4c10b: the prepared transaction stayed, with its locks, and nobody knew of it).
    rows(&mut ctl, "CREATE TABLE l (i int); CREATE FUNCTION g() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(0.7); DROP TABLE IF EXISTS nope; RETURN NULL; END $$;
        CREATE CONSTRAINT TRIGGER c AFTER INSERT ON l DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION g()");
    for (goes, want) in [(true, "0"), (false, "1")] {
        let mut c = PgClient::connect(&addr, "postgres", "pw", "postgres").unwrap();
        c.simple_query("BEGIN; INSERT INTO l VALUES (1)").unwrap();
        // (What it leaves unread closes its connection at once.)
        c.send_query("SELECT repeat('x', 100000); PREPARE TRANSACTION 'unsaid'").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        if !goes {
            c.results().unwrap();
        }
        drop(c);
        let started = Instant::now();
        while e.client_backends() > 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "PREPARE");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rows(&mut ctl, "SELECT count(*) FROM pg_prepared_xacts"), [want], "PREPARE, its client goes: {goes}");
    }
    rows(&mut ctl, "ROLLBACK PREPARED 'unsaid'");
    // The client reads on as the session is terminated: whichever comes first, no later statement runs.
    for _ in 0..5 {
        let mut c = PgClient::connect(&addr, "postgres", "pw", "postgres").unwrap();
        let sql = format!("INSERT INTO t VALUES (1) RETURNING {WIDE}; INSERT INTO t VALUES (2)");
        c.send_query(&sql).unwrap();
        wait_until_it_waits(&mut ctl, &sql);
        rows(&mut ctl, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()");
        let _ = c.results();
        drop(c);
        let started = Instant::now();
        while e.client_backends() > 0 {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(rows(&mut ctl, "SELECT count(*) FROM t"), ["0"]);
    }
    // One wide row: the cancel comes when it has gone out.
    for sql in [format!("SELECT {WIDE}"), format!("COPY (SELECT {WIDE}) TO STDOUT")] {
        let mut c = PgClient::connect(&addr, "postgres", "pw", "postgres").unwrap();
        c.send_query(&sql).unwrap();
        wait_until_it_waits(&mut ctl, &sql);
        rows(&mut ctl, "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()");
        assert!(matches!(c.results().unwrap().last(), Some(common::Event::Error(f)) if f.code == "57014"), "{sql}");
    }
    drop(ctl);
    e.shutdown();
}

/// Who notifies doesn't wait for a listener whose client doesn't read. That gets every notification once it does, in order, and
/// before the answer to what it asks then.
#[test]
fn a_notifier_does_not_wait_for_a_listeners_client() {
    const N: usize = 4000;
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let auth = pg_engine::server::AuthMethod::Trust;
    let addr = pg_engine::server::spawn(e.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap().to_string();
    let connect = || PgClient::connect(&addr, "postgres", "pw", "postgres").unwrap();
    let mut from = connect();
    let listen = |sql: &str| {
        let mut c = connect();
        c.simple_query(sql).unwrap();
        c
    };
    let (mut reads, gone, terminated) = (listen("LISTEN a"), listen("LISTEN a"), listen("LISTEN a"));
    from.set_timeout(Some(Duration::from_secs(20))).unwrap();
    for part in 0..2 {
        // (Two transactions, and many: 32 MB in all, more than the sockets hold.)
        let sql = match part {
            0 => format!("SELECT pg_notify('a', rpad(g || '_', 7900, '0')) FROM generate_series(1, {}) g", N / 2),
            _ => (N / 2 + 1..=N).map(|g| format!("NOTIFY a, '{:0<7900}'; COMMIT;", format!("{g}_"))).collect(),
        };
        let got = from.simple_query(&sql).unwrap();
        assert!(!got.iter().any(|e| matches!(e, common::Event::Error(_))), "part {part}");
    }
    let mut ctl = e.connect(1_000_000, "postgres", "postgres", "ctl").unwrap();
    drop(gone);
    rows(&mut ctl, "SELECT pg_terminate_backend(max(pid)) FROM pg_stat_activity WHERE backend_type = 'client backend' AND query = 'LISTEN a'");
    let started = Instant::now();
    while e.client_backends() > 2 {
        assert!(started.elapsed() < Duration::from_secs(10), "a listener's end waits for its client");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(terminated);
    reads.send_query("SELECT 1").unwrap();
    let got = reads.notifications(N).unwrap();
    assert!(got.iter().enumerate().all(|(i, p)| p.len() == 7900 && p.starts_with(&format!("{}_0", i + 1))), "out of order, or not whole");
    assert!(matches!(&reads.results().unwrap()[..], [common::Event::Result { rows, .. }] if rows.len() == 1));
    drop((reads, from, ctl));
    e.shutdown();
}
