//! What a table prescribes for its rows, kept bound for a session's next statements (`binder::kept_rules`): that it is, for the tables
//! applications have, and that another session's changes end it. (What follows each change of one's own: golden a373_kept_rules.)

mod common;

use common::{engine_session, open_store};
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use pg_engine::types::Value;

fn one(s: &mut Session, sql: &str) -> Value {
    s.query(sql).unwrap().last().unwrap().rows[0][0].clone()
}

/// Statements whose text has another structure each time take their table's rules as they were kept from the third one on.
#[test]
fn rules_of_common_tables_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "rules");
    s.query(
        "CREATE FUNCTION lim(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN 100000; END';
         CREATE FUNCTION ok(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1 < lim(0)';
         CREATE FUNCTION fine(text) RETURNS boolean LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN length($1) < 50; END';
         CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN NEW.b := NEW.b || ''!''; RETURN NEW; END';
         CREATE DOMAIN pos AS int CHECK (VALUE >= 0); CREATE TYPE kind AS ENUM ('a', 'b'); CREATE TABLE p (id int PRIMARY KEY); INSERT INTO p VALUES (1);
         CREATE TYPE pt AS (x int, y text); CREATE FUNCTION first_pl(anyelement, anyelement) RETURNS anyelement LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN coalesce($1, $2); END';
         CREATE FUNCTION first_sql(anyelement, anyelement) RETURNS anyelement LANGUAGE sql IMMUTABLE AS 'SELECT coalesce($1, $2)'; CREATE FUNCTION both_of(anyelement, anyelement) RETURNS anyarray LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN ARRAY[$1, $2]; END';
         CREATE OPERATOR ?! (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = first_pl); CREATE OPERATOR ?? (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = first_sql);
         CREATE OPERATOR ?+ (LEFTARG = anyelement, RIGHTARG = anyelement, FUNCTION = both_of)",
    )
    .unwrap();
    let tables = [
        ("plain", "a int, b text"),
        ("a serial key and defaults", "id bigserial PRIMARY KEY, a int, b text DEFAULT 'x', at timestamptz DEFAULT now(), n numeric(10,2) DEFAULT 0, j jsonb DEFAULT '{}', k kind DEFAULT 'a'"),
        ("an identity column", "id int GENERATED ALWAYS AS IDENTITY, a int NOT NULL, b varchar(20) DEFAULT 'none'"),
        ("a uuid key", "id uuid PRIMARY KEY DEFAULT gen_random_uuid(), a int, b text"),
        ("CHECKs", "a int CHECK (a >= 0), b text CHECK (length(b) < 50), CHECK (a < 1000000 OR b <> '')"),
        ("CHECKs over functions", "a int, b text, CHECK (ok(a)), CHECK (ok(a + 1))"),
        ("a CHECK in PL/pgSQL", "a int, b text, CHECK (fine(b)), c int GENERATED ALWAYS AS (lim(a)) STORED"),
        ("a domain", "a pos, b text"),
        ("a generated column", "a int, b text, c int GENERATED ALWAYS AS (a * 2) STORED"),
        ("a foreign key", "a int, b text, p int DEFAULT 1 REFERENCES p"),
        (
            "operators that give the type of their operands",
            "a int, b text, c int GENERATED ALWAYS AS (a ?! -1) STORED, d pt DEFAULT ROW(1, 'y')::pt, e int[] DEFAULT (random()::int ?+ 4), CHECK ((a ?? 1) >= 0), CHECK ((d ?! NULL::pt).x = 1), CHECK ((a ?+ 2)[2] = 2)",
        ),
        ("arrays", "a int, b text, c int[] DEFAULT '{1,2}', d text[] DEFAULT ARRAY['x']"),
    ];
    let mut not = Vec::new();
    for (n, (what, cols)) in tables.iter().enumerate() {
        s.query(&format!("CREATE TABLE t{n} ({cols}); CREATE INDEX ON t{n} (lower(b)); CREATE INDEX ON t{n} (a) WHERE a > 5")).unwrap();
        if n % 2 == 0 {
            s.query(&format!("CREATE TRIGGER tr BEFORE INSERT ON t{n} FOR EACH ROW WHEN (NEW.a > 0) EXECUTE FUNCTION touch()")).unwrap();
        }
        let before = s.kept_rule_uses();
        for i in 0..10 {
            s.query(&format!("INSERT INTO t{n} AS q{i} (a, b) VALUES ({i}, 'r{i}')")).unwrap();
            s.query(&format!("UPDATE t{n} AS u{i} SET b = 'u{i}' WHERE a = {i}")).unwrap();
        }
        let used = s.kept_rule_uses() - before;
        if used < 18 {
            not.push(format!("{what}: {used} of 20 statements ({})", s.rules_not_kept()));
        }
        assert_eq!(one(&mut s, &format!("SELECT count(*) FROM t{n} WHERE b = 'u' || a")), Value::Int8(10), "{what}");
    }
    assert!(not.is_empty(), "not kept:\n{}", not.join("\n"));
}

/// What another session changes between two statements counts for the next, also when it is made in another database.
#[test]
fn rules_follow_other_sessions() {
    let run = || {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), cache_bytes: 4 << 20, memtable_bytes: 1 << 20, sync: false, superuser: "postgres".into(), ..Default::default() }).unwrap();
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE DATABASE beside").unwrap();
        let mut o = e.connect(2, "postgres", "postgres", "t").unwrap();
        let mut far = e.connect(3, "postgres", "beside", "t").unwrap();
        s.query(
            "CREATE ROLE grp; CREATE ROLE usr;
             CREATE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END'; REVOKE ALL ON FUNCTION f FROM PUBLIC; GRANT EXECUTE ON FUNCTION f TO grp; GRANT grp TO usr;
             CREATE DOMAIN d AS int; CREATE TABLE t (a int, v d DEFAULT 1, g int GENERATED ALWAYS AS (f(a)) STORED); GRANT ALL ON t TO PUBLIC; SET ROLE usr",
        )
        .unwrap();
        let mut n = 0;
        let mut insert = |s: &mut Session| {
            n += 1;
            s.query(&format!("INSERT INTO t AS q{n} (a) VALUES ({n})")).map(|_| ()).map_err(|e| e.code.to_string())
        };
        let warm = |s: &mut Session, insert: &mut dyn FnMut(&mut Session) -> Result<(), String>| {
            let before = s.kept_rule_uses();
            (0..4).for_each(|_| insert(s).unwrap());
            assert!(s.kept_rule_uses() > before, "not kept: {}", s.rules_not_kept());
        };
        warm(&mut s, &mut insert);
        // (Each change, who makes it, and how the next INSERT ends; then it is taken back.)
        for (beside, change, ends, back) in [
            (true, "REVOKE grp FROM usr", Some("42501"), "GRANT grp TO usr"),
            (false, "REVOKE EXECUTE ON FUNCTION f FROM grp", Some("42501"), "GRANT EXECUTE ON FUNCTION f TO grp"),
            (true, "REVOKE grp FROM usr; ALTER ROLE usr SUPERUSER", None, "ALTER ROLE usr NOSUPERUSER; GRANT grp TO usr"),
            (false, "ALTER DOMAIN d ADD CONSTRAINT c CHECK (VALUE > 1) NOT VALID", Some("23514"), "ALTER DOMAIN d DROP CONSTRAINT c"),
            (false, "ALTER TABLE t ADD CONSTRAINT c CHECK (a < 0) NOT VALID", Some("23514"), "ALTER TABLE t DROP CONSTRAINT c"),
            (false, "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN 1 / 0; END'", Some("22012"), "CREATE OR REPLACE FUNCTION f(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN $1; END'"),
            (false, "CREATE UNIQUE INDEX CONCURRENTLY one ON t ((v))", Some("23505"), "DROP INDEX one"),
        ] {
            let by = if beside { &mut far } else { &mut o };
            if change.contains("UNIQUE") {
                by.query("DELETE FROM t WHERE a > 1").map(|_| ()).unwrap_or(());
                o.query("DELETE FROM t WHERE a > 1").unwrap();
                o.query(change).unwrap();
            } else {
                by.query(change).unwrap();
            }
            assert_eq!(insert(&mut s).err().as_deref(), ends, "after {change}");
            let by = if beside { &mut far } else { &mut o };
            by.query(back).unwrap();
            warm(&mut s, &mut insert);
        }
        drop((s, o, far));
        e.shutdown();
    };
    std::thread::Builder::new().stack_size(64 << 20).spawn(run).unwrap().join().unwrap();
}
