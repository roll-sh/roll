//! A definition's names beside another session's commit.

use crate::engine::{Engine, EngineOptions};
use crate::session::Session;
use crate::types::Value;
use std::cell::RefCell;

thread_local! {
    static BESIDE: RefCell<Option<Session>> = const { RefCell::new(None) };
    static COMMITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The other session commits, and the command's transaction takes that in with a lock (as it does with those on what a
/// definition refers to), between the catalog the command has for its new definitions and what it looks up in it.
pub(super) fn before_binding(ddl: &super::Ddl) {
    // (Taken out meanwhile: its own command comes here as well.)
    let Some(mut other) = BESIDE.take() else { return };
    let n = COMMITS.get() + 1;
    other.query(&format!("CREATE TABLE public.beside_{n} (i int)")).unwrap();
    COMMITS.set(n);
    BESIDE.set(Some(other));
    let was = ddl.ctx.txn.borrow().catalog_version();
    ddl.lock_object(super::TYPE_CLASS, n as u32, crate::txn::locks::LockMode::AccessShare).unwrap();
    assert_ne!(ddl.ctx.txn.borrow().catalog_version(), was, "the lock let nothing in");
}

/// Lets the other session go, also when the test fails (a session can't be dropped with the thread).
struct Beside;

impl Drop for Beside {
    fn drop(&mut self) {
        BESIDE.take();
    }
}

fn text(s: &mut Session, sql: &str) -> String {
    match s.query(sql) {
        Ok(r) => r.last().unwrap().rows.iter().map(|r| r.iter().map(|v| if let Value::Text(t) = v { t.to_string() } else { format!("{v:?}") }).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("\n"),
        Err(e) => format!("{} {}", e.code, e.message),
    }
}

/// Each definition names an object of the command's own (the table being made, as a regclass) and a function on the
/// search path: both are stored with their schema, whatever is committed at that moment.
#[test]
fn a_definition_keeps_its_names_beside_another_sessions_commit() {
    let dir = tempfile::tempdir().unwrap();
    let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
    let mut s = eng.connect(1, "postgres", "postgres", "stored-test").unwrap();
    s.query("CREATE SCHEMA a; SET search_path = a; CREATE FUNCTION f(regclass) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT 7'").unwrap();
    BESIDE.set(Some(eng.connect(2, "postgres", "postgres", "beside").unwrap()));
    let beside = Beside;
    for sql in [
        "CREATE TABLE t (id serial, i int DEFAULT f('t'), g int GENERATED ALWAYS AS (f('t')) STORED)",
        "ALTER TABLE t ADD CONSTRAINT c CHECK (f('t') > 0)",
        "CREATE INDEX ix ON t ((i + f('t'))) WHERE f('t') = 7",
        "CREATE POLICY p ON t USING (f('t') = i)",
        "CREATE VIEW v AS SELECT i FROM t WHERE f('t') = i",
        "CREATE RULE r AS ON DELETE TO t WHERE f('t') = 8 DO INSTEAD SELECT f('t')",
        "CREATE FUNCTION b() RETURNS int BEGIN ATOMIC SELECT f('t') + count(*)::int FROM t; END",
        "CREATE FUNCTION rs() RETURNS SETOF t LANGUAGE sql STABLE AS 'select * from a.t'",
        "CREATE VIEW vs AS select * from rs()",
        "CREATE DOMAIN d AS int CHECK (value < f('t') * 100)",
    ] {
        let before = COMMITS.get();
        s.query(sql).unwrap_or_else(|e| panic!("{sql}: {} {}", e.code, e.message));
        // (A string body is only parsed.)
        assert!(COMMITS.get() > before || sql.contains("AS 'select"), "nothing was committed beside {sql}");
    }
    drop(beside);
    // Somebody else's path, with a function that would fit.
    s.query("CREATE SCHEMA mine; CREATE FUNCTION mine.f(regclass) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT -1'; SET search_path = mine").unwrap();
    for (sql, want) in [
        ("SELECT string_agg(pg_get_expr(adbin, adrelid), ' ' ORDER BY adnum) FROM pg_attrdef", "nextval('a.t_id_seq'::regclass) a.f('a.t'::regclass) a.f('a.t'::regclass)"),
        ("SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conname = 'c'", "CHECK ((a.f('a.t'::regclass) > 0))"),
        ("SELECT pg_get_indexdef('a.ix'::regclass)", "CREATE INDEX ix ON a.t USING btree (((i + a.f('a.t'::regclass)))) WHERE (a.f('a.t'::regclass) = 7)"),
        ("SELECT pg_get_expr(polqual, polrelid) FROM pg_policy", "(a.f('a.t'::regclass) = i)"),
        ("INSERT INTO a.t DEFAULT VALUES RETURNING (i, g)::text", "(7,7)"),
        ("SELECT i::text FROM a.v", "7"),
        ("SELECT a.b()::text", "8"),
        ("SELECT pg_get_viewdef('a.vs')", " SELECT id,\n    i,\n    g\n   FROM a.rs() rs(id, i, g);"),
        ("SELECT i::text FROM a.vs", "7"),
        ("SELECT 699::a.d::text", "699"),
        ("SELECT pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename = 'r'",
         "CREATE RULE r AS\n    ON DELETE TO a.t\n   WHERE (a.f('a.t'::regclass) = 8) DO INSTEAD  SELECT a.f('a.t'::regclass) AS f;"),
    ] {
        assert_eq!(text(&mut s, sql), want, "{sql}");
    }
}
