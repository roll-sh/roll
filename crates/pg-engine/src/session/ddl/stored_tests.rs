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

/// Leave each definition of the database as an older build's that nobody can tell the meaning of (`catalog::old_defs`).
fn break_definitions(s: &mut Session) {
    use crate::catalog::{ConstraintKind, Def, IndexKey};
    use crate::sql::binder::decisions::Decisions;
    use std::sync::Arc;
    fn lost(d: &mut Def, whose: &str) {
        d.uses = Arc::new(Decisions::broken(format!("{whose}: nobody can tell")));
    }
    s.apply_begin();
    s.apply_step(|ctx| {
        let from = ctx.catalog();
        let mut cat = (*from).clone();
        for p in from.policies.values() {
            let mut n = (**p).clone();
            n.qual.iter_mut().chain(&mut n.with_check).for_each(|d| lost(d, &p.name));
            cat.policies.insert(n.oid, Arc::new(n));
        }
        for t in from.tables.values() {
            let mut n = (**t).clone();
            n.columns.iter_mut().flat_map(|c| c.default.iter_mut().chain(&mut c.generated)).for_each(|d| lost(d, &t.name));
            for c in &mut n.constraints {
                if let ConstraintKind::Check { expr, .. } = &mut c.kind {
                    lost(expr, &c.name);
                }
            }
            cat.put_storage(n);
        }
        for x in from.indexes.values() {
            let mut n = (**x).clone();
            n.columns.iter_mut().filter_map(|c| if let IndexKey::Expr(d) = &mut c.key { Some(d) } else { None }).chain(&mut n.predicate).for_each(|d| lost(d, &x.name));
            cat.put_index(n);
        }
        for t in from.triggers.values() {
            let mut n = (**t).clone();
            n.when.iter_mut().for_each(|d| lost(d, &t.name));
            cat.triggers.insert(n.oid, Arc::new(n));
        }
        for r in from.rules.values() {
            let mut n = (**r).clone();
            n.qual.iter_mut().chain(&mut n.actions).for_each(|d| lost(d, &r.name));
            cat.rules.insert(n.oid, Arc::new(n));
        }
        for v in from.views.values() {
            let mut n = (**v).clone();
            lost(&mut n.query, &v.name);
            cat.put_view(n);
        }
        for d in from.domains.values() {
            let mut n = (**d).clone();
            n.default.iter_mut().chain(n.checks.iter_mut().map(|c| &mut c.1)).for_each(|x| lost(x, &d.name));
            cat.domains.insert(n.oid, Arc::new(n));
        }
        for f in from.functions.values().filter(|f| f.name.starts_with("fn_")) {
            let mut n = (**f).clone();
            n.defaults.iter_mut().flatten().for_each(|d| lost(d, &f.name));
            if n.sql_body.is_some() {
                n.uses = Arc::new(Decisions::broken(format!("{}: nobody can tell", f.name)));
            }
            cat.functions.insert(n.oid, Arc::new(n));
        }
        ctx.txn.borrow_mut().set_catalog_from(cat, &from)
    })
    .unwrap();
    s.apply_commit().unwrap();
}

/// What needs a definition nobody can read is refused, and says whose it is: never as if there were nothing to check.
/// Each can be made again, and dropped, without being usable first.
#[test]
fn a_definition_nobody_can_read_refuses_what_needs_it() {
    let dir = tempfile::tempdir().unwrap();
    let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
    let mut s = eng.connect(1, "postgres", "postgres", "broken-test").unwrap();
    s.query(
        "CREATE ROLE app; CREATE TABLE pol (a int); INSERT INTO pol VALUES (1), (2); CREATE POLICY p ON pol USING (a = 1) WITH CHECK (a < 9);
         ALTER TABLE pol ENABLE ROW LEVEL SECURITY; GRANT ALL ON pol TO app;
         CREATE TABLE chk (a int CONSTRAINT c CHECK (a > 0)); INSERT INTO chk VALUES (1);
         CREATE TABLE trg (a int); INSERT INTO trg VALUES (1);
         CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END';
         CREATE TRIGGER w BEFORE INSERT OR UPDATE ON trg FOR EACH ROW WHEN (NEW.a > 5) EXECUTE FUNCTION tf();
         CREATE TABLE def (a int DEFAULT 1 + 1, b int); CREATE TABLE gen (a int, g int GENERATED ALWAYS AS (a + 1) STORED);
         CREATE TABLE idx (a int); CREATE UNIQUE INDEX i ON idx ((a + 1)) WHERE a > 0; CREATE VIEW v AS SELECT b FROM def;
         CREATE TABLE rul (a int); CREATE RULE r AS ON INSERT TO rul WHERE NEW.a > 0 DO ALSO INSERT INTO def VALUES (NEW.a, 1);
         CREATE DOMAIN dom AS int DEFAULT 1 + 1 CHECK (value > 0); CREATE TABLE dt (d dom, b int);
         CREATE FUNCTION fn_arg(x int DEFAULT 1 + 1) RETURNS int LANGUAGE sql AS 'SELECT x';
         CREATE FUNCTION fn_body() RETURNS int BEGIN ATOMIC SELECT 1; END",
    )
    .unwrap();
    break_definitions(&mut s);
    let mut wrong = Vec::new();
    for (role, sql, whose) in [
        ("app", "SELECT * FROM pol", "p"),
        ("app", "INSERT INTO pol VALUES (1)", "p"),
        ("app", "UPDATE pol SET a = 1", "p"),
        ("app", "DELETE FROM pol", "p"),
        ("app", "COPY pol TO STDOUT", "p"),
        ("postgres", "INSERT INTO chk VALUES (1)", "c"),
        ("postgres", "UPDATE chk SET a = -1", "c"),
        ("postgres", "ALTER TABLE chk VALIDATE CONSTRAINT c, ALTER a TYPE bigint", "c"),
        ("postgres", "INSERT INTO trg VALUES (1)", "w"),
        ("postgres", "INSERT INTO trg VALUES (9)", "w"),
        ("postgres", "UPDATE trg SET a = 9", "w"),
        ("postgres", "INSERT INTO def (b) VALUES (1)", "def"),
        ("postgres", "INSERT INTO gen (a) VALUES (1)", "gen"),
        ("postgres", "UPDATE gen SET a = 2", "gen"),
        ("postgres", "INSERT INTO idx VALUES (1)", "i"),
        ("postgres", "REINDEX INDEX i", "i"),
        ("postgres", "SELECT * FROM v", "v"),
        ("postgres", "INSERT INTO v VALUES (1)", "v"),
        ("postgres", "INSERT INTO rul VALUES (1)", "r"),
        ("postgres", "SELECT 1::dom", "dom"),
        ("postgres", "INSERT INTO dt VALUES (1, 1)", "dom"),
        ("postgres", "SELECT fn_arg()", "fn_arg"),
        ("postgres", "SELECT fn_body()", "fn_body"),
        ("postgres", "SELECT * FROM fn_body()", "fn_body"),
    ] {
        s.query(&format!("SET ROLE {role}")).unwrap();
        match s.query(sql) {
            Ok(_) => wrong.push(format!("{sql}: went through")),
            Err(e) if e.code == "55000" && e.detail.as_deref().is_some_and(|d| d.starts_with(&format!("{whose}: "))) => {}
            Err(e) => wrong.push(format!("{sql}: {} {} {:?}", e.code, e.message, e.detail)),
        }
    }
    s.query("RESET ROLE").unwrap();
    let again = [
        "ALTER POLICY p ON pol USING (a = 1) WITH CHECK (a < 9)",
        "ALTER TABLE chk DROP CONSTRAINT c",
        "ALTER TABLE chk ADD CONSTRAINT c CHECK (a > 0)",
        "CREATE OR REPLACE TRIGGER w BEFORE INSERT OR UPDATE ON trg FOR EACH ROW WHEN (NEW.a > 5) EXECUTE FUNCTION tf()",
        "ALTER TABLE def ALTER a SET DEFAULT 3",
        "ALTER TABLE gen ALTER g SET EXPRESSION AS (a + 2)",
        "DROP INDEX i",
        "CREATE UNIQUE INDEX i ON idx ((a + 1)) WHERE a > 0",
        "CREATE OR REPLACE VIEW v AS SELECT b FROM def",
        "CREATE OR REPLACE RULE r AS ON INSERT TO rul WHERE NEW.a > 0 DO ALSO INSERT INTO def VALUES (NEW.a, 1)",
        "ALTER DOMAIN dom DROP CONSTRAINT dom_check",
        "ALTER DOMAIN dom SET DEFAULT 2",
        "ALTER DOMAIN dom ADD CONSTRAINT dom_check CHECK (value > 0)",
        "CREATE OR REPLACE FUNCTION fn_arg(x int DEFAULT 2) RETURNS int LANGUAGE sql AS 'SELECT x'",
        "CREATE OR REPLACE FUNCTION fn_body() RETURNS int BEGIN ATOMIC SELECT 1; END",
    ];
    let works = [
        "INSERT INTO chk VALUES (1)",
        "INSERT INTO trg VALUES (1)",
        "INSERT INTO def (b) VALUES (1)",
        "INSERT INTO gen (a) VALUES (1)",
        "INSERT INTO idx VALUES (1)",
        "SELECT * FROM v",
        "INSERT INTO rul VALUES (1)",
        "INSERT INTO dt (b) VALUES (1)",
        "SELECT fn_arg() + fn_body()",
        "SET ROLE app; INSERT INTO pol VALUES (1); SELECT * FROM pol; RESET ROLE",
    ];
    let drops = [
        "DROP POLICY p ON pol",
        "ALTER TABLE chk DROP CONSTRAINT c",
        "DROP TRIGGER w ON trg",
        "ALTER TABLE def ALTER a DROP DEFAULT",
        "ALTER TABLE gen DROP g",
        "DROP INDEX i",
        "DROP VIEW v",
        "DROP RULE r ON rul",
        "DROP TABLE dt",
        "DROP DOMAIN dom",
        "DROP FUNCTION fn_arg",
        "DROP FUNCTION fn_body",
        "DROP TABLE pol, chk, trg, def, gen, idx, rul",
    ];
    for sql in again.iter().chain(&works) {
        if let Err(e) = s.query(sql) {
            wrong.push(format!("made again: {sql}: {} {} {:?}", e.code, e.message, e.detail));
        }
    }
    s.query("RESET ROLE").unwrap();
    break_definitions(&mut s);
    for sql in drops {
        if let Err(e) = s.query(sql) {
            wrong.push(format!("dropped: {sql}: {} {} {:?}", e.code, e.message, e.detail));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
