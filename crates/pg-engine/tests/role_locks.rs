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
const USES: [(&str, bool); 12] = [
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
    ("GRANT other TO gone", false),
    ("ALTER ROLE gone SET work_mem = '1MB'", false),
];

#[test]
fn a_role_in_use_and_its_drop_wait_for_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let e = open(dir.path());
    let admin = Client::new(&e, 1, "postgres");
    admin.q("CREATE DATABASE one; CREATE DATABASE two; CREATE ROLE other");
    let user = Client::new(&e, 2, "one");
    user.q("CREATE TABLE t(a int); CREATE COLLATION cl FROM \"C\"; CREATE FOREIGN DATA WRAPPER fw; CREATE SERVER sv FOREIGN DATA WRAPPER fw");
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
    waits.send("SET lock_timeout = '500ms'; CREATE SCHEMA its AUTHORIZATION dropped");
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
    drop((b, c));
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
