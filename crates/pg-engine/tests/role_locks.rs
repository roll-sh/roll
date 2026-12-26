//! What refers to a role and DROP ROLE keep out of each other's way, in one database and in two
//! (`txn::sharedlocks`): the later one waits, then fails as PostgreSQL 18.6's does. (Both went through:
//! a table, an ACL or a large object was left to a role that isn't one.)
mod common;

use common::{engine_query, render, statements};
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

fn open(dir: &std::path::Path) -> Arc<Engine> {
    Engine::open(EngineOptions { data_dir: dir.to_path_buf(), password: None, max_prepared_transactions: 5, ..EngineOptions::default() }).unwrap()
}

/// The rows of `sql`'s statements, or the code of the first error.
fn run(s: &mut Session, sql: &str) -> String {
    let mut rows = Vec::new();
    for stmt in statements(sql) {
        let out = render(&stmt, &engine_query(s, &stmt));
        if let Some(e) = out.split("ERROR ").nth(1) {
            return e[..5].to_string();
        }
        rows.extend(out.lines().filter(|l| !l.starts_with("> ") && !l.starts_with("-- ") && !l.is_empty() && !l.contains(':')).map(str::to_string));
    }
    rows.join(", ")
}

/// A session of its own thread: what is sent it is run, and answered with the rows or the error's code.
struct Client {
    ask: Sender<&'static str>,
    got: Receiver<String>,
}

impl Client {
    fn new(e: &Arc<Engine>, pid: i32, db: &'static str) -> Client {
        let (ask, asked) = channel::<&'static str>();
        let (answer, got) = channel();
        let e = e.clone();
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || {
                let mut s: Session = e.connect(pid, db, "postgres", "t").unwrap();
                for sql in asked {
                    let _ = answer.send(run(&mut s, sql));
                }
            })
            .unwrap();
        Client { ask, got }
    }
    fn send(&self, sql: &'static str) {
        self.ask.send(sql).unwrap();
    }
    fn get(&self) -> String {
        self.got.recv_timeout(Duration::from_secs(20)).expect("an answer")
    }
    fn q(&self, sql: &'static str) -> String {
        self.send(sql);
        self.get()
    }
    /// What was sent waits.
    fn waits(&self, what: &str) {
        let r = self.got.recv_timeout(Duration::from_millis(150));
        assert!(r.is_err(), "{what} didn't wait: {r:?}");
    }
}

/// Whether everything in the session's database that has an owner or an ACL names roles that are there.
const LEFT: &str = "SELECT (SELECT count(*) FROM pg_shdepend WHERE refobjid NOT IN (SELECT oid FROM pg_authid)) + (SELECT count(*) FROM pg_auth_members WHERE roleid NOT IN (SELECT oid FROM pg_authid) OR member NOT IN (SELECT oid FROM pg_authid)) + (SELECT count(*) FROM pg_db_role_setting WHERE setrole <> 0 AND setrole NOT IN (SELECT oid FROM pg_authid))";

/// (Those DROP ROLE takes along, a membership and a setting, let it go on.)
const USES: [(&str, bool); 15] = [
    ("ALTER TABLE t OWNER TO gone", true),
    ("ALTER COLLATION cl OWNER TO gone", true),
    ("GRANT SELECT (a) ON t TO gone", true),
    ("GRANT CREATE ON DATABASE one TO gone", true),
    ("ALTER DATABASE one OWNER TO gone", true),
    ("CREATE POLICY p ON t TO gone USING (true)", true),
    ("ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO gone", true),
    ("SELECT lo_create(77); ALTER LARGE OBJECT 77 OWNER TO gone", true),
    ("GRANT ALL ON SCHEMA public TO gone; SET ROLE gone; CREATE TABLE its(a int); RESET ROLE; REVOKE ALL ON SCHEMA public FROM gone", true),
    ("CREATE USER MAPPING FOR gone SERVER sv", true),
    // (Its owner alone refers to it.)
    ("SET ROLE gone; CREATE EXTENSION hstore; RESET ROLE", true),
    ("SET ROLE gone; SELECT lo_create(77); RESET ROLE", true),
    ("GRANT other TO gone", false),
    ("GRANT gone TO other", false),
    ("ALTER ROLE gone SET work_mem = '1MB'", false),
];

#[test]
fn a_role_in_use_and_its_drop_wait_for_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let admin = Client::new(&e, 1, "postgres");
    admin.q("CREATE DATABASE one; CREATE DATABASE two; CREATE ROLE other");
    let user = Client::new(&e, 2, "one");
    user.q("GRANT CREATE ON DATABASE one TO PUBLIC; GRANT CREATE ON SCHEMA public TO PUBLIC; CREATE TABLE t(a int); CREATE COLLATION cl FROM \"C\"; CREATE FOREIGN DATA WRAPPER fw; CREATE SERVER sv FOREIGN DATA WRAPPER fw");
    for (pid, at) in [(3, "one"), (4, "two")] {
        let dropper = Client::new(&e, pid, at);
        for (what, depends) in USES {
            // Used first: the DROP waits, and finds the object.
            assert_eq!(user.q("CREATE ROLE gone; BEGIN"), "");
            let r = user.q(what);
            assert!(r.is_empty() || r == "77", "{what}: {r}");
            dropper.send("DROP ROLE gone");
            dropper.waits(what);
            // (pg_locks has it once, as waited for; and the user's session is seen to block it.)
            assert_eq!(admin.q("SELECT count(*) || ' ' || bool_or(granted) FROM pg_locks WHERE classid = 1260 AND mode = 'AccessExclusiveLock'"), "1 false", "{what}, dropped in {at}");
            assert_eq!(user.q(if pid == 3 { "SELECT pg_isolation_test_session_is_blocked(3, '{2}')" } else { "SELECT pg_isolation_test_session_is_blocked(4, '{2}')" }), "t");
            user.q("COMMIT");
            assert_eq!(dropper.get(), if depends { "2BP01" } else { "" }, "{what}, dropped in {at}");
            user.q("DROP OWNED BY gone CASCADE");
            user.q("ALTER DATABASE one OWNER TO postgres; ALTER COLLATION cl OWNER TO postgres; ALTER TABLE t OWNER TO postgres");
            user.q("DROP USER MAPPING IF EXISTS FOR gone SERVER sv");
            user.q("DROP ROLE IF EXISTS gone");
            user.q("CREATE TABLE IF NOT EXISTS t(a int)");
            user.q("CREATE COLLATION IF NOT EXISTS cl FROM \"C\"");
            // Dropped first: the other waits, and finds the role gone. Not if the DROP is undone.
            for end in ["COMMIT", "ROLLBACK"] {
                user.q("CREATE ROLE gone");
                user.q("BEGIN");
                dropper.q("BEGIN; DROP ROLE gone");
                user.send(what);
                user.waits(what);
                dropper.q(end);
                let r = user.get();
                if end == "COMMIT" {
                    assert_eq!(r, "42704", "{what}, dropped in {at}");
                } else {
                    assert!(r.is_empty() || r == "77", "{what}: {r}");
                }
                user.q("ROLLBACK");
                user.q("DROP ROLE IF EXISTS gone");
            }
            for c in [&user, &dropper] {
                assert_eq!(c.q(LEFT), "0", "{what}, dropped in {at}");
            }
        }
    }
    // Who granted a membership.
    admin.q("CREATE ROLE third; CREATE ROLE gone; GRANT other TO gone WITH ADMIN OPTION");
    let dropper = Client::new(&e, 6, "two");
    user.q("BEGIN; GRANT other TO third GRANTED BY gone");
    dropper.send("DROP ROLE gone");
    dropper.waits("a role that granted a membership");
    user.q("COMMIT");
    assert_eq!(dropper.get(), "2BP01");
    admin.q("DROP ROLE third; DROP ROLE gone");
    // Rights a new table has by default privileges.
    user.q("CREATE ROLE gone; ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO gone; BEGIN; CREATE TABLE by_default(a int)");
    let same = Client::new(&e, 7, "one");
    assert_eq!(same.q("DROP OWNED BY gone"), "");
    same.send("DROP ROLE gone");
    same.waits("a role with rights by default privileges");
    user.q("COMMIT");
    assert_eq!(same.get(), "2BP01");
    assert_eq!(same.q("DROP OWNED BY gone; DROP ROLE gone"), "");
    drop(same);
    // A database made for a role.
    admin.q("CREATE ROLE gone");
    let dropper = Client::new(&e, 5, "two");
    dropper.q("BEGIN; DROP ROLE gone");
    admin.send("CREATE DATABASE its OWNER gone");
    admin.waits("CREATE DATABASE");
    dropper.q("COMMIT");
    assert_eq!(admin.get(), "42704");
    assert_eq!(admin.q("SELECT count(*) FROM pg_database WHERE datname = 'its'"), "0");
    drop((admin, user, dropper));
    e.shutdown();
}

/// The locks of a prepared transaction, on either side, hold in every database, after a restart
/// too; those of a subtransaction go with it; and a database that wasn't open has them when it is.
#[test]
fn role_locks_of_prepared_transactions_and_savepoints() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE DATABASE two; CREATE ROLE used; CREATE ROLE dropped; CREATE ROLE free");
    let b = Client::new(&e, 2, "one");
    b.q("BEGIN; CREATE TABLE t(a int); ALTER TABLE t OWNER TO used; SAVEPOINT s; ALTER TABLE t OWNER TO free; ROLLBACK TO s; PREPARE TRANSACTION 'uses'");
    b.q("BEGIN; SAVEPOINT s; DROP ROLE free; ROLLBACK TO s; DROP ROLE dropped; PREPARE TRANSACTION 'drops'");
    // (They are no session's any more.)
    let (waits, sees) = (Client::new(&e, 5, "two"), Client::new(&e, 6, "two"));
    waits.send("SET lock_timeout = '3s'; CREATE SCHEMA its AUTHORIZATION dropped");
    waits.waits("a schema for a role being dropped");
    assert_eq!(sees.q("SELECT pg_blocking_pids(5)::text"), "{0}");
    assert_eq!(sees.q("SELECT count(*) || ' ' || bool_and(granted) FROM pg_locks WHERE classid = 1260 AND mode = 'AccessExclusiveLock'"), "1 true");
    assert_eq!(waits.get(), "55P03");
    drop((waits, sees));
    drop((a, b));
    let check = |e: &Arc<Engine>, pid: i32| {
        // (`two` was closed: it is opened by this connection.)
        let c = Client::new(e, pid, "two");
        c.send("SET lock_timeout = '150ms'; DROP ROLE used");
        assert_eq!(c.get(), "55P03", "a role a prepared transaction uses");
        assert_eq!(c.q("CREATE TABLE its(a int)"), "");
        assert_eq!(c.q("ALTER TABLE its OWNER TO dropped"), "55P03", "a role a prepared transaction drops");
        assert_eq!(c.q("ALTER TABLE its OWNER TO free"), "");
        assert_eq!(c.q("DROP TABLE its"), "");
    };
    e.close_idle(Duration::ZERO);
    check(&e, 3);
    e.shutdown();
    drop(e);
    let e = open(dir.path());
    check(&e, 1);
    let b = Client::new(&e, 2, "one");
    let c = Client::new(&e, 3, "two");
    c.send("CREATE SCHEMA its AUTHORIZATION dropped");
    c.waits("a schema for a role being dropped");
    assert_eq!(b.q("COMMIT PREPARED 'drops'"), "");
    assert_eq!(c.get(), "42704");
    c.send("DROP ROLE used");
    c.waits("dropping a role in use");
    assert_eq!(b.q("COMMIT PREPARED 'uses'"), "");
    assert_eq!(c.get(), "2BP01");
    assert_eq!((b.q(LEFT), c.q(LEFT)), ("0".into(), "0".into()));
    assert_eq!(c.q("DROP ROLE free"), "");
    // A drop in a savepoint that was released goes on with the one around it, whatever is rolled back beside.
    b.q("CREATE ROLE late; BEGIN; SAVEPOINT a; DROP ROLE late; RELEASE a; SAVEPOINT b; SELECT 1; ROLLBACK TO b");
    c.send("CREATE SCHEMA lates AUTHORIZATION late");
    c.waits("a schema for a role dropped in a released savepoint");
    b.q("COMMIT");
    assert_eq!(c.get(), "42704");
    drop((b, c));
    e.shutdown();
}

/// A command names a role that is being dropped, or that others use: who may not give it that command is
/// refused at once, as in 18.6, and stands in nobody's way. (DROP ROLE of an application's role, by a user with
/// CREATEROLE and no more, waited for its open transactions, and each new one waited for the DROP ROLE.)
#[test]
fn who_may_not_name_a_role_waits_for_nobody() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let admin = Client::new(&e, 1, "postgres");
    admin.q("CREATE DATABASE one; CREATE ROLE app; CREATE ROLE other; CREATE ROLE low CREATEROLE CREATEDB; GRANT ALL ON SCHEMA public TO PUBLIC; CREATE TABLE pub(a int)");
    let (app, low) = (Client::new(&e, 2, "postgres"), Client::new(&e, 3, "postgres"));
    low.q("SET SESSION AUTHORIZATION low; CREATE TABLE mine(a int); CREATE FUNCTION lf() RETURNS int LANGUAGE sql AS 'SELECT 1'");
    const REFUSED: [&str; 17] = [
        "DROP ROLE app",
        "DROP ROLE other, app",
        "GRANT app TO low",
        "REVOKE app FROM low",
        "GRANT other TO app",
        "ALTER ROLE app CREATEDB",
        "ALTER ROLE app RENAME TO v2",
        "ALTER TABLE mine OWNER TO app",
        "ALTER TABLE pub OWNER TO app",
        "ALTER FUNCTION lf() OWNER TO app",
        "ALTER DATABASE postgres OWNER TO app",
        "REASSIGN OWNED BY low TO app",
        "ALTER DEFAULT PRIVILEGES FOR ROLE app GRANT SELECT ON TABLES TO low",
        "CREATE DATABASE its OWNER app",
        "GRANT SELECT ON pub TO app",
        "CREATE POLICY p ON pub TO app USING (true)",
        "CREATE ROLE nr IN ROLE app",
    ];
    // In use by its own transaction, and being dropped.
    for held in ["BEGIN; SET LOCAL ROLE app; CREATE TABLE work(a int)", "BEGIN; DROP ROLE app"] {
        assert_eq!(app.q(held), "");
        // (As 18.6: a role to be the owner of the database is one they can SET ROLE to.)
        for sql in REFUSED {
            assert_eq!(low.q(sql), "42501", "{sql}");
        }
        app.q("ROLLBACK");
    }
    // Nor for the relation of a composite type that isn't theirs.
    assert_eq!(admin.q("CREATE TYPE co AS (x int); BEGIN; ALTER TYPE co ADD ATTRIBUTE y int"), "");
    for sql in ["DROP TYPE co", "ALTER TYPE co RENAME TO c2", "ALTER TYPE co OWNER TO low"] {
        assert_eq!(low.q(sql), "42501", "{sql}");
    }
    admin.q("ROLLBACK");
    app.q("BEGIN; SET LOCAL ROLE app; CREATE TABLE work(a int)");
    assert_eq!(low.q("DROP ROLE app"), "42501");
    assert_eq!(admin.q("SET ROLE app; CREATE TABLE more(a int); RESET ROLE"), "");
    app.q("ROLLBACK");
    admin.q("DROP TABLE more; GRANT app TO low WITH ADMIN OPTION");
    // Who might as they began to wait, and may no more: refused. (18.6 asks once, before the lock.)
    for (holds, sql) in [
        ("BEGIN; ALTER TABLE pub OWNER TO app; ALTER TABLE pub OWNER TO postgres; ALTER ROLE low NOCREATEROLE", "DROP ROLE app"),
        ("BEGIN; REVOKE app FROM low", "DROP ROLE app"),
        ("BEGIN; REVOKE app FROM low", "GRANT app TO other"),
    ] {
        app.q(holds);
        low.send(sql);
        low.waits(sql);
        app.q("COMMIT");
        assert_eq!(low.get(), "42501", "{sql} after {holds}");
        admin.q("ALTER ROLE low CREATEROLE; GRANT app TO low WITH ADMIN OPTION");
    }
    assert_eq!(low.q("GRANT app TO other; DROP ROLE app"), "");
    drop((admin, app, low));
    e.shutdown();
}

/// Who refers to a role may still drop it, ahead of another's DROP ROLE that waits for the reference to go:
/// that one holds the role's lock nowhere while it waits. (It held it in the databases it had come to
/// first, and the two were a deadlock.)
#[test]
fn a_waiting_drop_role_is_in_nobodys_way() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE DATABASE two");
    // (The user of the role in the database looked at last, and in the first.)
    for (user, dropper) in [("two", "one"), ("one", "two"), ("two", "two"), ("postgres", "two")] {
        a.q("CREATE ROLE gone");
        let (u, d, o) = (Client::new(&e, 2, user), Client::new(&e, 3, dropper), Client::new(&e, 4, "one"));
        assert_eq!(u.q("DROP TABLE IF EXISTS t; CREATE TABLE t(a int); BEGIN; GRANT SELECT ON t TO gone"), "");
        d.send("DROP ROLE gone");
        d.waits("dropping a role in use");
        // (Elsewhere the waiting one isn't in the way either: a new reference goes through.)
        if user != "one" {
            assert_eq!(o.q("DROP SCHEMA IF EXISTS s; BEGIN; CREATE SCHEMA s AUTHORIZATION gone; ROLLBACK"), "", "{user} {dropper}");
        }
        assert_eq!(u.q("REVOKE SELECT ON t FROM gone; DROP ROLE gone; COMMIT"), "", "{user} {dropper}");
        assert_eq!(d.get(), "42704", "{user} {dropper}");
    }
    drop(a);
    e.shutdown();
}

/// References that come and go in two databases, never none in either, don't keep DROP ROLE waiting for the
/// moment both are free: it keeps the lock of the one while it waits for the other.
#[test]
fn a_drop_role_gets_its_turn() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE DATABASE two; CREATE ROLE r1");
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let users: Vec<_> = (0..4)
        .map(|i: i32| {
            let (c, done) = (Client::new(&e, 2 + i, if i % 2 == 0 { "one" } else { "two" }), done.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30 * (i as u64 / 2)));
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    c.q("BEGIN; GRANT CREATE ON SCHEMA public TO r1");
                    std::thread::sleep(Duration::from_millis(60));
                    c.q("ROLLBACK");
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    let r = a.q("DROP ROLE r1");
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    users.into_iter().for_each(|u| u.join().unwrap());
    assert_eq!(r, "");
    drop(a);
    e.shutdown();
}

/// Waits in a circle through two databases end by themselves: neither database's locks show one.
#[test]
fn a_deadlock_across_databases_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE ROLE r1; CREATE ROLE r2; CREATE TABLE ta(a int); CREATE TABLE xa(a int)");
    let b = Client::new(&e, 2, "one");
    b.q("CREATE TABLE tb(a int); CREATE TABLE xb(a int)");
    let (a2, b2) = (Client::new(&e, 3, "postgres"), Client::new(&e, 4, "one"));
    a.q("BEGIN; LOCK TABLE ta");
    b.q("BEGIN; LOCK TABLE tb");
    a2.q("BEGIN; ALTER TABLE xa OWNER TO r2");
    b2.q("BEGIN; ALTER TABLE xb OWNER TO r1");
    // a -> b2 (r1, in `one`) -> b (tb) -> a2 (r2, in `postgres`) -> a (ta)
    a.send("DROP ROLE r1");
    b.send("DROP ROLE r2");
    a2.send("LOCK TABLE ta");
    b2.send("LOCK TABLE tb");
    // One of them is told; the others go on as it ends.
    let all = [&a, &b, &a2, &b2];
    let mut ended = [None, None, None, None];
    let at = std::time::Instant::now();
    while ended.iter().any(Option::is_none) {
        assert!(at.elapsed() < Duration::from_secs(20), "{ended:?}");
        for (c, r) in all.iter().zip(&mut ended).filter(|(_, r)| r.is_none()) {
            if let Ok(x) = c.got.recv_timeout(Duration::from_millis(20)) {
                *r = Some(x);
                c.q("ROLLBACK");
            }
        }
    }
    assert_eq!(ended.iter().filter(|r| r.as_deref() == Some("40P01")).count(), 1, "{ended:?}");
    assert_eq!(ended.iter().filter(|r| r.as_deref() == Some("")).count(), 3, "{ended:?}");
    drop((a, b, a2, b2));
    e.shutdown();
}

/// A database that doesn't open may have objects of the role: it isn't dropped.
#[test]
fn a_role_is_not_dropped_beside_a_database_that_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE ROLE r1");
    e.close_idle(Duration::ZERO);
    let oid = a.q("SELECT oid FROM pg_database WHERE datname = 'one'");
    let manifest = dir.path().join("base").join(&oid).join("MANIFEST");
    let whole = std::fs::read(&manifest).unwrap();
    std::fs::write(&manifest, "not one").unwrap();
    assert_eq!(a.q("DROP ROLE r1"), "55000");
    std::fs::write(&manifest, whole).unwrap();
    assert_eq!(a.q("DROP ROLE r1"), "");
    drop(a);
    e.shutdown();
}

/// A database dropped or renamed while DROP ROLE goes through them all is no reason to refuse it.
/// (Several come and go: opening one, it finds the next of its list gone.)
#[test]
fn a_role_is_dropped_beside_databases_that_come_and_go() {
    const COME: [&str; 5] = [
        "CREATE DATABASE d1; DROP DATABASE d1",
        "CREATE DATABASE d2; DROP DATABASE d2",
        "CREATE DATABASE d3; DROP DATABASE d3",
        "CREATE DATABASE d4; ALTER DATABASE d4 RENAME TO e4; DROP DATABASE e4",
        "CREATE DATABASE d5; ALTER DATABASE d5 RENAME TO e5; DROP DATABASE e5",
    ];
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    let others: Vec<Client> = (2..7).map(|pid| Client::new(&e, pid, "postgres")).collect();
    others.iter().zip(COME).for_each(|(b, sql)| b.send(sql));
    for round in 0..150 {
        assert_eq!(a.q("CREATE ROLE r1; DROP ROLE r1"), "", "round {round}");
        for (b, sql) in others.iter().zip(COME) {
            if let Ok(r) = b.got.try_recv() {
                assert_eq!(r, "", "round {round}: {sql}");
                b.send(sql);
            }
        }
    }
    others.iter().for_each(|b| assert_eq!(b.get(), ""));
    drop((a, others));
    e.shutdown();
}

/// A lock on a role goes to every open database's manager, and one of those may be closing for want of sessions when another
/// session comes to wait for it there: pg_locks and pg_blocking_pids show it. (They read the open ones only: a session slept and
/// nothing said on what.)
#[test]
fn a_wait_in_a_closing_database_is_shown() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let (a, b, sees) = (Client::new(&e, 1, "postgres"), Client::new(&e, 2, "postgres"), Client::new(&e, 3, "postgres"));
    a.q("CREATE ROLE gone");
    sees.q("SELECT 1");
    // (Before `postgres` in the order the lock is taken in.)
    let other = Client::new(&e, 4, "template1");
    other.q("SELECT 1");
    drop(other);
    a.q("BEGIN; DROP ROLE gone");
    pg_engine::engine::hold_for_test(Some("closing template1"));
    std::thread::scope(|s| {
        s.spawn(|| {
            while pg_engine::engine::held_for_test() == 0 && e.open_databases() > 1 {
                e.close_idle(Duration::ZERO);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while pg_engine::engine::held_for_test() == 0 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(e.open_databases(), 1, "template1 is closing");
        assert_eq!(b.q("SET lock_timeout = '200ms'; DROP ROLE gone"), "55P03");
        b.q("RESET lock_timeout");
        b.send("DROP ROLE gone");
        b.waits("a role being dropped");
        for at in ["while it closes", "closed"] {
            assert_eq!(sees.q("SELECT count(*) || ' ' || bool_or(granted) || pg_blocking_pids(2)::text FROM pg_locks WHERE pid = 2 AND locktype = 'object'"), "1 false{1}", "{at}");
            pg_engine::engine::hold_for_test(None);
            std::thread::sleep(Duration::from_millis(100));
        }
        a.q("COMMIT");
        assert_eq!(b.get(), "42704");
    });
    drop((a, b, sees));
    e.shutdown();
}

/// A command locks the object it names before it asks for rights (get_object_address): who may not change it waits for who does,
/// and is refused then. (A schema's or a type's RENAME locks only its row.)
#[test]
fn who_may_not_change_an_object_waits_for_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let (a, b) = (Client::new(&e, 1, "postgres"), Client::new(&e, 2, "postgres"));
    a.q("CREATE ROLE nobody; CREATE COLLATION cl FROM \"C\"; CREATE FOREIGN DATA WRAPPER fw; CREATE SERVER sv FOREIGN DATA WRAPPER fw;
        CREATE FUNCTION fe() RETURNS event_trigger LANGUAGE plpgsql AS 'BEGIN END'; CREATE EVENT TRIGGER et ON sql_drop EXECUTE FUNCTION fe();
        CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'; CREATE PUBLICATION pb; CREATE TABLE t (a int, b int);
        CREATE STATISTICS st ON a, b FROM t; CREATE SCHEMA sc; CREATE TYPE e AS ENUM ('a')");
    assert_eq!(b.q("SET ROLE nobody"), "");
    for object in ["COLLATION cl", "FOREIGN DATA WRAPPER fw", "SERVER sv", "EVENT TRIGGER et", "FUNCTION f()", "PUBLICATION pb", "STATISTICS st", "SCHEMA sc", "TYPE e"] {
        for second in [format!("ALTER {object} RENAME TO other"), format!("DROP {object}"), format!("COMMENT ON {object} IS 'x'")] {
            a.q("BEGIN");
            assert_eq!(a.q(format!("ALTER {object} RENAME TO mine").leak()), "", "{object}");
            b.send(second.clone().leak());
            if !matches!(object, "SCHEMA sc" | "TYPE e") {
                b.waits(second.clone().leak());
            }
            a.q("ROLLBACK");
            assert_eq!(b.get(), "42501", "{second}");
        }
    }
    // A text search configuration's mappings meet its new owner in pg_shdepend, where the built-in superuser has no row.
    a.q("CREATE ROLE other; CREATE TEXT SEARCH CONFIGURATION tc (COPY = simple)");
    b.q("RESET ROLE");
    const MAP: &str = "ALTER TEXT SEARCH CONFIGURATION tc ALTER MAPPING FOR word WITH english_stem";
    const OWNER: &str = "ALTER TEXT SEARCH CONFIGURATION tc OWNER TO other";
    for (owner, code) in [("postgres", ""), ("nobody", "XX000")] {
        a.q(format!("ALTER TEXT SEARCH CONFIGURATION tc OWNER TO {owner}").leak());
        for (first, second) in [(MAP, OWNER), (OWNER, MAP)] {
            a.q("BEGIN");
            assert_eq!(a.q(first), "", "{first}");
            b.send("BEGIN");
            assert_eq!(b.get(), "");
            b.send(second);
            if code.is_empty() {
                assert_eq!(b.get(), "", "{owner}'s: {second}");
                a.q("ROLLBACK");
            } else {
                b.waits(second);
                a.q("COMMIT");
                assert_eq!(b.get(), code, "{owner}'s: {second}");
                a.q("ALTER TEXT SEARCH CONFIGURATION tc OWNER TO nobody; ALTER TEXT SEARCH CONFIGURATION tc ALTER MAPPING FOR word WITH simple");
            }
            b.q("ROLLBACK");
        }
    }
    drop((a, b));
    e.shutdown();
}

/// Two changes of one row of a cluster-wide catalog, from two databases: the second waits, then fails if the
/// first committed. (One was lost, or failed only at COMMIT.) And a role's comment goes with it.
#[test]
fn two_changes_of_one_role_or_database() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let a = Client::new(&e, 1, "postgres");
    a.q("CREATE DATABASE one; CREATE ROLE r1; CREATE ROLE r2");
    let b = Client::new(&e, 2, "one");
    for (first, second, code) in [
        ("ALTER ROLE r1 CREATEDB", "ALTER ROLE r1 CONNECTION LIMIT 5", "XX000"),
        ("ALTER ROLE r1 SET work_mem = '1MB'", "ALTER ROLE r1 SET search_path = 'x'", "23505"),
        ("CREATE ROLE r3", "CREATE ROLE r3", "23505"),
        ("ALTER DATABASE one CONNECTION LIMIT 9", "ALTER DATABASE one OWNER TO r2", "XX000"),
        ("GRANT r1 TO r2", "ALTER ROLE r2 CREATEDB", ""),
    ] {
        for (end, then) in [("ROLLBACK", ""), ("COMMIT", code)] {
            a.q("BEGIN");
            assert_eq!(a.q(first), "");
            b.send("BEGIN");
            assert_eq!(b.get(), "");
            b.send(second);
            if code.is_empty() {
                assert_eq!(b.get(), "", "{second}");
                a.q(end);
            } else {
                b.waits(second);
                a.q(end);
                assert_eq!(b.get(), then, "{second} after {first}, {end}");
            }
            b.q("ROLLBACK");
        }
    }
    assert_eq!(a.q("COMMENT ON ROLE r3 IS 'c'; DROP ROLE r3; SELECT count(*) FROM pg_description WHERE objoid >= 16384"), "0");
    drop((a, b));
    e.shutdown();
}
