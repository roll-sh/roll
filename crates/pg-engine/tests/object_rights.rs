//! Who may rename an object, move it to another schema, give it away, comment on it and drop it, for every
//! kind of object: `tests/data/object_rights.sql`, after its setup a command a line. Each runs in a
//! transaction of its own that is rolled back, from the logins of `LOGINS`, and what each was told is recorded
//! from PostgreSQL 18.6 beside it. Record it again from a reference (user postgres, password `pw`; it makes and
//! drops the databases `object_rights` and `reassign_rights` and the roles there):
//!
//!     OBJECT_RIGHTS_REF=127.0.0.1:<port> cargo test -p pg-engine --test object_rights -- --test-threads 1

//!
//! `reassign_rights.sql` is the same for REASSIGN OWNED, whose objects are asked for one by one: a role for each
//! kind of object, which owns nothing else. `ddl_rights.sql` is the commands that need more than the object named:
//! ALTER TABLE and CREATE TRIGGER, which go on to children (whose owners are asked, or not), another session's
//! temporary schema, what is the superuser's, and an object of another kind than the command says. (`!`: a command
//! that can't be in a transaction.)

mod common;

use common::pgclient::PgClient;
use common::{Event, statements};
use std::path::PathBuf;

struct Script {
    /// Its files in tests/data, and its database.
    name: &'static str,
    logins: &'static [&'static str],
    others: &'static [&'static str],
}

/// (`lo` has USAGE on the schemas, `cr` CREATE on them and the database besides; `ow` owns the objects; `mem`
/// is a member of `ow`, `noi` one WITH INHERIT FALSE; `so` owns the schema they are in.)
const OBJECTS: Script = Script { name: "object_rights", logins: &["lo", "cr", "ow", "mem", "noi", "so"], others: &["nw", "su", "xo"] };

/// (All but `r_out` are members of the owners. Of the new ones: `r_mem` of all, `r_lim` of `r_n1` and `r_n3`,
/// `r_nos` WITH SET FALSE, `r_noi` WITH INHERIT FALSE.)
const REASSIGN: Script = Script {
    name: "reassign_rights",
    logins: &["r_su", "r_mem", "r_lim", "r_nos", "r_noi", "r_out"],
    others: &[
        "r_n1", "r_n2", "r_n3", "r_n4", "r_so", "o_table", "o_serial", "o_type", "o_range", "o_function", "o_operator", "o_collation",
        "o_conversion", "o_dictionary", "o_configuration", "o_opfamily", "o_opclass", "o_statistics", "o_schema", "o_server", "o_fdw",
        "o_language", "o_publication", "o_puball", "o_trigger", "o_database", "o_lo", "o_nothing",
    ],
};

/// (See the file; `d_adm` is a member of pg_checkpoint, `d_x` of nothing.)
const DDL: Script = Script { name: "ddl_rights", logins: &["d_p", "d_all", "d_x", "d_adm", "d_su"], others: &["d_q"] };

fn path(s: &Script, ext: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/{}.{ext}", s.name))
}

fn connect(addr: &str, user: &str, db: &str) -> PgClient {
    PgClient::connect(addr, user, "pw", db).unwrap()
}

fn clean(addr: &str, script: &Script) {
    let mut c = connect(addr, "postgres", "postgres");
    c.simple_query(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", script.name)).unwrap();
    c.simple_query("DROP DATABASE IF EXISTS db1").unwrap();
    c.simple_query("DROP DATABASE IF EXISTS db2").unwrap();
    for r in script.logins.iter().chain(script.others) {
        c.simple_query(&format!("DROP ROLE IF EXISTS {r}")).unwrap();
    }
}

/// What a command's answer comes to: its last error, or its tag.
fn outcome(events: &[Event]) -> String {
    match events.last() {
        // (A temporary schema's number is the session's.)
        Some(Event::Error(f)) => {
            let (before, after) = f.message.split_once("pg_temp_").unwrap_or((&f.message, ""));
            let named = if after.is_empty() { "" } else { "pg_temp_N" };
            format!("{} {before}{named}{}", f.code, after.trim_start_matches(|c: char| c.is_ascii_digit()))
        }
        Some(Event::Result { tag, .. }) => tag.clone(),
        e => panic!("{e:?}"),
    }
}

fn transcript(addr: &str, script: &Script) -> String {
    clean(addr, script);
    let src = std::fs::read_to_string(path(script, "sql")).unwrap();
    let (setup, commands) = src.split_once("\n-- commands\n").unwrap();
    connect(addr, "postgres", "postgres").simple_query(&format!("CREATE DATABASE {}", script.name)).unwrap();
    let mut su = connect(addr, "postgres", script.name);
    for s in statements(setup) {
        let events = su.simple_query(&s).unwrap();
        assert!(!matches!(events.last(), Some(Event::Error(_))), "{s}: {events:?}");
    }
    let mut logins: Vec<PgClient> = script.logins.iter().map(|u| connect(addr, u, script.name)).collect();
    let mut out = String::new();
    for command in commands.lines().filter(|l| !l.is_empty() && !l.starts_with("--")) {
        out += command;
        out.push('\n');
        let mut said: Vec<(String, Vec<&str>)> = Vec::new();
        for (c, name) in logins.iter_mut().zip(script.logins) {
            let what = if let Some(alone) = command.strip_prefix("! ") {
                outcome(&c.simple_query(alone).unwrap())
            } else {
                c.simple_query("BEGIN").unwrap();
                let what = outcome(&c.simple_query(command).unwrap());
                c.simple_query("ROLLBACK").unwrap();
                what
            };
            match said.iter_mut().find(|s| s.0 == what) {
                Some(s) => s.1.push(name),
                None => said.push((what, vec![name])),
            }
        }
        for (what, who) in said {
            out += &format!("    {}: {what}\n", who.join(" "));
        }
    }
    drop((su, logins));
    clean(addr, script);
    out
}

#[test]
fn objects_are_changed_by_whom_18_6_lets() {
    compare(&OBJECTS);
}

#[test]
fn owned_objects_are_reassigned_by_whom_18_6_lets() {
    compare(&REASSIGN);
}

#[test]
fn ddl_asks_for_every_table_it_changes() {
    compare(&DDL);
}

fn compare(script: &Script) {
    if let Ok(addr) = std::env::var("OBJECT_RIGHTS_REF") {
        std::fs::write(path(script, "out"), transcript(&addr, script)).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        superuser: "postgres".into(),
        password: Some("pw".into()),
        ..Default::default()
    })
    .unwrap();
    let auth = pg_engine::server::AuthMethod::ScramSha256;
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap();
    let here = transcript(&addr.to_string(), script);
    engine.shutdown();
    let there = std::fs::read_to_string(path(script, "out")).unwrap();
    if here != there {
        std::fs::write(path(script, "actual"), &here).unwrap();
        let mut command = "";
        let mut shown = Vec::new();
        for (a, b) in there.lines().zip(here.lines()) {
            if !a.starts_with(' ') {
                command = a;
            }
            if a != b && shown.len() < 40 {
                shown.push(format!("{command}\n  18.6 {a}\n  here {b}"));
            }
        }
        panic!("differs (all of it: {}):\n{}", path(script, "actual").display(), shown.join("\n"));
    }
}

/// A policy that isn't true of a row, NULL as well as false, keeps it from everything else the statement asks: through a
/// cursor of any kind too, however it moves. (A row whose policy is true is asked: the same reads fail then.)
#[test]
fn a_policy_that_is_null_hides_its_row_from_a_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "cursors");
    let mut run = |q: &str| s.query(q).map(|_| ()).map_err(|e| format!("{e:?}"));
    for q in [
        "CREATE ROLE reader; CREATE TABLE b (id int PRIMARY KEY, tenant int, x text, z int)",
        "INSERT INTO b VALUES (1, 1, 'shown', 1), (2, 2, 'hidden', 0), (3, NULL, 'hidden', 0), (4, 1, 'shown', 1); ANALYZE b",
        "ALTER TABLE b ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON b USING (tenant = current_setting('app.tenant', true)::int)",
        "CREATE FUNCTION seen(text) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN IF $1 = 'hidden' THEN RAISE EXCEPTION 'a hidden row'; END IF; RETURN true; END $$",
        "CREATE FUNCTION seen_cheap(text) RETURNS bool LANGUAGE plpgsql IMMUTABLE COST 0.0000001 AS $$ BEGIN IF $1 = 'hidden' THEN RAISE EXCEPTION 'a hidden row'; END IF; RETURN true; END $$",
        "GRANT ALL ON b TO reader",
    ] {
        run(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    }
    let mut reads = Vec::new();
    for cond in ["seen(x)", "seen_cheap(x)", "1 / z > 0", "id > 0 AND seen(x)"] {
        let q = format!("SELECT * FROM b WHERE {cond}");
        for (kind, order) in [
            ("CURSOR", ""), ("NO SCROLL CURSOR", ""), ("SCROLL CURSOR", ""), ("BINARY CURSOR", ""), ("CURSOR WITH HOLD", ""),
            ("SCROLL CURSOR", " ORDER BY id"), ("SCROLL CURSOR", " LIMIT 5"), ("CURSOR", " FOR UPDATE"),
        ] {
            let moves = match kind.starts_with("SCROLL") {
                true => "MOVE LAST FROM c; FETCH BACKWARD ALL FROM c; FETCH FIRST FROM c; FETCH ABSOLUTE 2 FROM c; FETCH RELATIVE -1 FROM c; MOVE FORWARD ALL FROM c; FETCH PRIOR FROM c",
                false => "FETCH 1 FROM c; MOVE 1 FROM c; FETCH ALL FROM c",
            };
            reads.push(format!("BEGIN; DECLARE c {kind} FOR {q}{order}; {moves}; CLOSE c; COMMIT"));
        }
        reads.push(format!("BEGIN; DECLARE c CURSOR FOR {q}; FETCH 1 FROM c; UPDATE b SET z = z WHERE CURRENT OF c; MOVE ALL FROM c; ROLLBACK"));
        reads.push(q);
    }
    run("SET ROLE reader").unwrap();
    // The setting absent (every row's policy is NULL), then one tenant's (NULL for the row without one).
    for set in ["", "SET app.tenant = 1"] {
        run(set).unwrap();
        for r in &reads {
            // (No row to stand on.)
            if set.is_empty() && r.contains("CURRENT OF") {
                continue;
            }
            run(r).unwrap_or_else(|e| panic!("a hidden row was seen ({set}) by {r}: {e}"));
        }
    }
    run("SET app.tenant = 2").unwrap();
    for r in &reads {
        let e = run(r).expect_err(&format!("a shown row wasn't read by {r}: it says nothing of hidden ones"));
        assert!(e.contains("a hidden row") || e.contains("division by zero"), "{r}: {e}");
        run("ROLLBACK").unwrap();
    }
}

/// A row that another session changed while a statement waited for it is asked its policy again, as it is now: also what a
/// WITH in the policy reads of it. One that left the policy's reach meanwhile is neither given out nor changed.
#[test]
fn a_row_that_left_its_policy_during_a_wait_stays_hidden() {
    use pg_engine::session::{Session, state::SessionState};
    use pg_engine::types::Value;
    let dir = tempfile::tempdir().unwrap();
    let mut s = common::engine_session(common::open_store(dir.path()), "waits");
    for q in [
        "CREATE ROLE reader; CREATE TABLE open (k int); INSERT INTO open SELECT generate_series(1, 8); CREATE TABLE o (id int); INSERT INTO o SELECT generate_series(1, 5)",
        "CREATE TABLE d (id int PRIMARY KEY, k int, note text); INSERT INTO d SELECT i, i, 'was' FROM generate_series(1, 5) i; ANALYZE",
        "ALTER TABLE d ENABLE ROW LEVEL SECURITY; GRANT ALL ON d, o, open TO reader; SET ROLE reader",
    ] {
        s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let ids = |s: &mut Session, q: &str| -> Vec<Value> {
        let r = s.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
        r.last().unwrap().rows.iter().map(|r| r[0].clone()).collect()
    };
    for policy in [
        "(WITH q AS MATERIALIZED (SELECT d.k AS v) SELECT count(*) FROM q, open WHERE open.k = q.v) = 1",
        "(WITH q AS (SELECT open.k FROM open WHERE open.k = d.k) SELECT count(*) FROM q a JOIN q b USING (k)) = 1",
        "EXISTS (SELECT 1 FROM open WHERE open.k = d.k)",
    ] {
        s.query(&format!("RESET ROLE; DROP POLICY IF EXISTS p ON d; CREATE POLICY p ON d USING ({policy}) WITH CHECK (true); SET ROLE reader")).unwrap();
        for q in [
            "SELECT id FROM d FOR UPDATE",
            "SELECT d.id FROM d JOIN o ON o.id = d.id FOR UPDATE OF d",
            "UPDATE d SET note = 'mine' RETURNING id",
            "UPDATE d SET note = 'mine' FROM o WHERE o.id = d.id RETURNING d.id",
            "DELETE FROM d RETURNING id",
            "DELETE FROM d USING o WHERE o.id = d.id RETURNING d.id",
        ] {
            for set in ["RESET enable_hashjoin; RESET enable_mergejoin", "SET enable_hashjoin = off; SET enable_mergejoin = off"] {
                s.query(set).unwrap();
                s.query("BEGIN").unwrap();
                assert!(ids(&mut s, q).contains(&Value::Int4(3)), "the row isn't there before: {q}");
                s.query("ROLLBACK").unwrap();
                let (db, cluster) = (s.state.db.clone(), s.state.cluster.clone());
                let (changed, is_changed) = std::sync::mpsc::channel();
                let other = std::thread::spawn(move || {
                    let mut b = Session::new(SessionState::new(db, cluster, "postgres", 4250));
                    b.query("BEGIN; UPDATE d SET k = 9 WHERE id = 3").unwrap();
                    changed.send(()).unwrap();
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
                    while b.query("SELECT 1 FROM pg_locks WHERE NOT granted").unwrap().last().unwrap().rows.is_empty() {
                        assert!(std::time::Instant::now() < until, "the statement never waited for the row");
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    b.query("COMMIT").unwrap();
                });
                is_changed.recv().unwrap();
                s.query("BEGIN").unwrap();
                let got = ids(&mut s, q);
                s.query("ROLLBACK; RESET ROLE; UPDATE d SET k = 3 WHERE id = 3; SET ROLE reader").unwrap();
                other.join().unwrap();
                assert!(!got.contains(&Value::Int4(3)) && got.len() == 4, "{policy}: {q} ({set}): {got:?}");
            }
        }
    }
}

/// A security barrier view hides its rows from a write's conditions whatever kind of view with rules is below it: one
/// read as its table, or planned apart (a grouping, a set operation, a window, a WITH query, a LIMIT), and whichever way
/// the barrier's condition can go. The function fails on a hidden row, and, IMMUTABLE and cheap, is asked as early as may be.
/// (With that row shown each of the writes does fail.)
#[test]
fn a_barrier_over_any_view_with_rules_hides_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "levels");
    let mut writes = Vec::new();
    let mut run = |q: String| {
        s.query(&q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    };
    run("CREATE FUNCTION seen(text) RETURNS bool LANGUAGE plpgsql IMMUTABLE COST 0.0000001 AS \
         $$ BEGIN IF $1 LIKE '%hidden%' THEN RAISE EXCEPTION 'a hidden row'; END IF; RETURN true; END $$"
        .into());
    run("CREATE TABLE base (id int, w text, x text); INSERT INTO base VALUES (1, 'bo', 'hidden'), (2, 'bm', 'mine'); \
         CREATE TABLE lg (t text); CREATE TABLE oth (k int); INSERT INTO oth VALUES (1), (2)"
        .into());
    let below = [
        ("pla", "SELECT * FROM base"),
        ("bar", "SELECT * FROM base WHERE id > 0"),
        ("fun", "SELECT id, w, x || '' AS x FROM base"),
        ("dis", "SELECT DISTINCT id, w, x FROM base"),
        ("grp", "SELECT id, w, x FROM base GROUP BY id, w, x"),
        ("win", "SELECT id, w, x, row_number() OVER (PARTITION BY id, w, x) AS n FROM base"),
        ("uni", "SELECT * FROM base UNION ALL SELECT * FROM base WHERE id < 0"),
        ("uns", "SELECT * FROM base UNION SELECT * FROM base"),
        ("joi", "SELECT b.* FROM base b JOIN oth ON k = id"),
        ("cte", "WITH q AS MATERIALIZED (SELECT * FROM base) SELECT * FROM q"),
        ("srf", "SELECT id, w, x, generate_series(1, 1) AS g FROM base"),
        ("ord", "SELECT * FROM base ORDER BY id DESC"),
        ("lim", "SELECT * FROM base OFFSET 0"),
    ];
    let conditions = [
        "lower(w) = 'bm'",
        "w = 'bm'",
        "w = 'bm' AND lower(w) = 'bm'",
        "w = (SELECT max(b.w) FROM base b WHERE b.w < 'bn')",
        "(SELECT true) AND lower(w) = 'bm'",
    ];
    for (kind, query) in below {
        let with = if kind == "bar" { " WITH (security_barrier)" } else { "" };
        run(format!("CREATE VIEW {kind}0{with} AS {query}"));
        run(format!("CREATE RULE u AS ON UPDATE TO {kind}0 DO INSTEAD INSERT INTO lg VALUES (old.x || new.x)"));
        run(format!("CREATE RULE d AS ON DELETE TO {kind}0 DO INSTEAD INSERT INTO lg VALUES (old.x)"));
        for (i, condition) in conditions.iter().enumerate() {
            let v = format!("{kind}_{i}");
            run(format!("CREATE VIEW {v} WITH (security_barrier) AS SELECT id, w, x FROM {kind}0 WHERE {condition}"));
            run(format!("CREATE VIEW {v}_up WITH (security_barrier) AS SELECT id, w, x FROM {v} WHERE upper(x) <> 'Q'"));
            for t in [v.clone(), format!("{v}_up")] {
                for write in [
                    format!("UPDATE {t} SET x = 'n' WHERE seen(x)"),
                    format!("UPDATE {t} SET x = 'n' FROM oth WHERE k = id AND seen(x)"),
                    format!("DELETE FROM {t} WHERE seen(x)"),
                    format!("DELETE FROM {t} USING oth WHERE seen(x) AND k = id"),
                ] {
                    run(write.clone());
                    run(format!("EXPLAIN ANALYZE {write}"));
                    writes.push(write);
                }
            }
        }
    }
    let logged = s.query("SELECT count(*) > 0 AND count(*) FILTER (WHERE t LIKE '%hidden%') = 0 FROM lg").unwrap();
    assert_eq!(format!("{:?}", logged.last().unwrap().rows), "[[Bool(true)]]");
    s.query("UPDATE base SET w = 'bm'").unwrap();
    for w in &writes {
        let read = s.query(w).is_err_and(|e| format!("{e:?}").contains("a hidden row"));
        assert!(read, "the row wasn't read, now that it is shown, by {w}: it says nothing of a hidden one");
    }
}

/// A security barrier view's condition that reads no column of a row (who asks, a setting, another table) hides every row
/// or none: with it false no write's condition sees one, over a view with rules read as its tables, over a table with rules,
/// with other tables joined, planned for a run or for EXPLAIN ANALYZE. With it true each of them does (the same statements
/// fail then: they'd show a row seen).
#[test]
fn a_barrier_condition_without_columns_hides_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let store = common::open_store(dir.path());
    let mut s = common::engine_session(store.clone(), "gates");
    let mut run = |q: &str| s.query(q).map(|_| ()).map_err(|e| format!("{e:?}"));
    for q in [
        "CREATE TABLE perm (a bool); INSERT INTO perm VALUES (false); CREATE TABLE lg (t text); CREATE TABLE oth (k int); INSERT INTO oth VALUES (1), (2)",
        "CREATE FUNCTION may_s() RETURNS bool LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN (SELECT a FROM perm); END $$",
        "CREATE FUNCTION may_v() RETURNS bool LANGUAGE plpgsql VOLATILE AS $$ BEGIN RETURN (SELECT a FROM perm); END $$",
        "CREATE FUNCTION seen(text) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'a row seen'; END $$",
        "CREATE FUNCTION seen_cheap(text) RETURNS bool LANGUAGE plpgsql IMMUTABLE COST 0.0000001 AS $$ BEGIN RAISE EXCEPTION 'a row seen'; END $$",
        "CREATE TABLE base (id int, x text); INSERT INTO base VALUES (1, 'one'), (2, 'two')",
        "CREATE TABLE ruled (id int, x text); INSERT INTO ruled TABLE base",
        "CREATE VIEW pulled AS SELECT b.id, b.x FROM base b, (SELECT 1 AS one) q WHERE one = 1",
        "CREATE VIEW joined AS SELECT b.id, b.x FROM base b JOIN oth ON k = b.id",
        "CREATE VIEW lateral_ AS SELECT b.id, l.x FROM base b, LATERAL (SELECT b.x OFFSET 0) l",
        "CREATE VIEW united AS SELECT * FROM base UNION ALL SELECT * FROM base",
        "CREATE VIEW grouped AS SELECT id, max(x) AS x FROM base GROUP BY id",
    ] {
        run(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    }
    let gates = ["may_s()", "may_v()", "(SELECT a FROM perm)", "EXISTS (SELECT FROM perm WHERE a)", "(SELECT may_v())"];
    let mut writes = Vec::new();
    for below in ["pulled", "joined", "lateral_", "united", "grouped", "ruled"] {
        run(&format!("CREATE RULE u AS ON UPDATE TO {below} DO INSTEAD INSERT INTO lg VALUES (old.x)")).unwrap();
        run(&format!("CREATE RULE d AS ON DELETE TO {below} DO INSTEAD INSERT INTO lg VALUES (old.x)")).unwrap();
        for (i, gate) in gates.iter().enumerate() {
            let v = format!("{below}_{i}");
            run(&format!("CREATE VIEW {v} WITH (security_barrier) AS SELECT id, x FROM {below} WHERE {gate}")).unwrap();
            for f in ["seen", "seen_cheap"] {
                writes.push(format!("DELETE FROM {v} WHERE {f}(x)"));
                writes.push(format!("DELETE FROM {v} USING oth WHERE k = id AND {f}(x)"));
                writes.push(format!("UPDATE {v} SET x = 'n' FROM oth WHERE k = id AND {f}(x)"));
                writes.push(format!("WITH q AS (SELECT 'n' AS n) UPDATE {v} SET x = n FROM q WHERE {f}({v}.x)"));
            }
        }
    }
    let explained: Vec<String> = writes.iter().map(|w| format!("EXPLAIN ANALYZE {w}")).collect();
    writes.extend(explained);
    for w in &writes {
        run(w).unwrap_or_else(|e| panic!("a hidden row was seen by {w}: {e}"));
    }
    run("UPDATE perm SET a = true").unwrap();
    for w in &writes {
        assert!(run(w).is_err_and(|e| e.contains("a row seen")), "shown rows weren't read by {w}: it says nothing of hidden ones");
    }
}

/// DETACH of a partition that a row refers to is refused whoever asks, and the row's key is shown only to who may read it. (Not a golden:
/// 18.6 says 42501 without SELECT. A row that row security hides keeps the partition here.)
#[test]
fn the_key_of_a_row_that_keeps_a_partition_is_shown_to_who_may_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let e = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: std::time::Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 2,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap();
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(
        "CREATE EXTENSION btree_gist; CREATE ROLE o; CREATE TABLE p (a int, b int, PRIMARY KEY (a, b)) PARTITION BY LIST (a); CREATE TABLE p1 PARTITION OF p FOR VALUES IN (77); CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2);
         CREATE TABLE f (a int, b int, c int, FOREIGN KEY (a, b) REFERENCES p) PARTITION BY LIST (c); CREATE TABLE f1 PARTITION OF f DEFAULT; INSERT INTO p VALUES (77, 88), (2, 2); INSERT INTO f VALUES (77, 88, 1);
         CREATE FUNCTION yes(int) RETURNS bool LANGUAGE sql AS 'SELECT $1 = 77'; CREATE TABLE sub (a int); GRANT SELECT ON sub TO PUBLIC; INSERT INTO sub VALUES (77);
         CREATE TABLE q (a int, d daterange, PRIMARY KEY (a, d WITHOUT OVERLAPS)) PARTITION BY LIST (a); CREATE TABLE q1 PARTITION OF q FOR VALUES IN (77); CREATE TABLE g (a int, d daterange, FOREIGN KEY (a, PERIOD d) REFERENCES q (a, PERIOD d));
         INSERT INTO q VALUES (77, '[2026-01-01,2026-02-01)'); INSERT INTO g VALUES (77, '[2026-01-05,2026-01-08)');
         ALTER TABLE p OWNER TO o; ALTER TABLE p1 OWNER TO o; ALTER TABLE p2 OWNER TO o; ALTER TABLE q OWNER TO o; ALTER TABLE q1 OWNER TO o",
    )
    .unwrap();
    let rls = "GRANT SELECT ON f, g TO o; ALTER TABLE f ENABLE ROW LEVEL SECURITY; CREATE POLICY z ON f USING (false); ALTER TABLE g ENABLE ROW LEVEL SECURITY; CREATE POLICY z ON g USING (false)";
    for (rights, shown) in [
        ("SELECT 1", false),
        ("GRANT SELECT (a) ON f, g TO o; GRANT SELECT (c) ON f TO o; GRANT INSERT, UPDATE, DELETE, REFERENCES ON f, g TO o", false),
        ("GRANT SELECT (b) ON f TO o; GRANT SELECT (d) ON g TO o", true),
        (rls, false),
        ("DROP POLICY z ON f; DROP POLICY z ON g; CREATE POLICY z ON f USING (c = 1); CREATE POLICY z ON g USING (a = 77)", true),
        ("CREATE POLICY y ON f AS RESTRICTIVE USING (c = 2); CREATE POLICY y ON g AS RESTRICTIVE USING (a / 0 = 1)", false),
        // (A function they may not run ends their own SELECT; the same one that they may shows the row.)
        ("DROP POLICY y ON f; DROP POLICY y ON g; ALTER POLICY z ON f USING (yes(a)); ALTER POLICY z ON g USING (yes(a))", true),
        ("REVOKE EXECUTE ON FUNCTION yes(int) FROM PUBLIC", false),
        ("GRANT EXECUTE ON FUNCTION yes(int) TO o", true),
        // (A row of a partition has the partition's tableoid, not that of the table that the key is of.)
        ("ALTER POLICY z ON f USING (tableoid = 'f'::regclass); ALTER POLICY z ON g USING (tableoid <> 'g'::regclass)", false),
        ("ALTER TABLE f ADD w oid GENERATED ALWAYS AS (tableoid) VIRTUAL; ALTER POLICY z ON f USING (w = 'f'::regclass::oid); ALTER POLICY z ON g USING (ctid IS NULL)", false),
        ("ALTER POLICY z ON f USING (EXISTS (SELECT FROM sub WHERE sub.a = f.b)); ALTER TABLE f DROP w; ALTER POLICY z ON g USING (a IN (SELECT a + 1 FROM sub))", false),
        ("ALTER POLICY z ON f USING (true); ALTER POLICY z ON g USING (true)", true),
        ("SET row_security = off", false),
        ("RESET row_security", true),
        ("REVOKE SELECT ON f, g FROM o; REVOKE SELECT (b) ON f FROM o; REVOKE SELECT (d) ON g FROM o", false),
    ] {
        s.query(&format!("RESET ROLE; {rights}; SET ROLE o")).unwrap();
        for how in ["", " CONCURRENTLY"] {
            for (table, key, from) in [("p", "Key (a, b)=(77, 88)", "f"), ("q", "Key (a, d)=(77, [2026-01-05,2026-01-08))", "g")] {
                let err = s.query(&format!("ALTER TABLE {table} DETACH PARTITION {table}1{how}")).unwrap_err();
                let want = format!("{} is still referenced from table \"{from}\".", if shown { key } else { "Key" });
                assert_eq!((err.code, err.detail.as_deref()), ("23503", Some(want.as_str())), "{rights}{how}");
            }
        }
        // (No row stands against this one: it is let go, whatever may be read.)
        s.query("BEGIN; ALTER TABLE p DETACH PARTITION p2; ROLLBACK").unwrap();
    }
    drop(s);
    e.shutdown();
}

/// What the key's row may be shown by is what holds once DETACH has the lock on its table: whoever had it may have turned row security on,
/// taken the right away or changed the columns.
#[test]
fn the_key_is_shown_by_the_rights_of_when_detach_has_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let engine = pg_engine::engine::Engine::open(pg_engine::engine::EngineOptions {
        data_dir: dir.path().to_path_buf(),
        sync: false,
        superuser: "postgres".into(),
        password: Some("pw".into()),
        ..Default::default()
    })
    .unwrap();
    let auth = pg_engine::server::AuthMethod::ScramSha256;
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", pg_engine::server::ServerOptions { auth }).unwrap().to_string();
    let (mut a, mut b) = (connect(&addr, "postgres", "postgres"), connect(&addr, "postgres", "postgres"));
    a.simple_query("CREATE ROLE o").unwrap();
    for (meanwhile, shown) in [
        ("ALTER TABLE f ENABLE ROW LEVEL SECURITY", false),
        ("REVOKE SELECT ON f FROM o", false),
        ("ALTER TABLE f DROP note, ADD z int DEFAULT 7", true),
        ("SELECT 1", true),
    ] {
        for how in ["", " CONCURRENTLY"] {
            for sql in [
                "RESET ROLE; DROP TABLE IF EXISTS p, p1, f CASCADE; CREATE TABLE p (a int, b int, PRIMARY KEY (a, b)) PARTITION BY LIST (a); CREATE TABLE p1 PARTITION OF p FOR VALUES IN (77)",
                "CREATE TABLE f (note text, a int, b int, FOREIGN KEY (a, b) REFERENCES p); INSERT INTO p VALUES (77, 88); INSERT INTO f VALUES ('n', 77, 88); GRANT SELECT ON f TO o; ALTER TABLE p OWNER TO o; ALTER TABLE p1 OWNER TO o",
                "BEGIN; UPDATE f SET b = b",
            ] {
                a.simple_query(sql).unwrap();
            }
            a.simple_query(meanwhile).unwrap();
            b.simple_query("SET ROLE o").unwrap();
            b.send_query(&format!("ALTER TABLE p DETACH PARTITION p1{how}")).unwrap();
            assert!(!b.readable_within(std::time::Duration::from_millis(400)).unwrap(), "{meanwhile}{how}: it waits for the lock");
            a.simple_query("COMMIT").unwrap();
            let said = format!("{:?}", b.results().unwrap());
            assert!(said.contains("23503") && said.contains("is still referenced from table"), "{meanwhile}{how}: {said}");
            assert_eq!(said.contains("88"), shown, "{meanwhile}{how}: {said}");
        }
    }
    drop((a, b));
    engine.shutdown();
}

/// `vector` is trusted here, as upstream's isn't: who has CREATE on the database makes it, owns it and does all with it, as with pgcrypto.
#[test]
fn a_databases_owner_makes_vector() {
    use pg_engine::engine::{Engine, EngineOptions};
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), sync: false, ..EngineOptions::default() }).unwrap();
    let mut su = e.connect(1, "postgres", "postgres", "").unwrap();
    su.query("CREATE ROLE owner LOGIN; CREATE ROLE other LOGIN; GRANT CREATE ON SCHEMA public TO other").unwrap();
    su.query("CREATE DATABASE app OWNER owner").unwrap();
    let (mut own, mut other) = (e.connect(2, "app", "owner", "").unwrap(), e.connect(3, "app", "other", "").unwrap());
    let code = |r: Result<Vec<pg_engine::session::QueryResult>, pg_engine::error::Error>| r.err().map_or("ok", |e| e.code);
    assert_eq!(code(other.query("CREATE EXTENSION IF NOT EXISTS vector")), "42501");
    for q in [
        "CREATE EXTENSION IF NOT EXISTS vector", "CREATE EXTENSION IF NOT EXISTS vector", "COMMENT ON EXTENSION vector IS 'embeddings'",
        "CREATE TABLE items (id serial PRIMARY KEY, emb vector(3), half halfvec(3))",
        "INSERT INTO items (emb, half) SELECT ('[' || i || ',1,2]')::vector, ('[' || i || ',1,2]')::halfvec FROM generate_series(1, 300) i",
        "CREATE INDEX hn ON items USING hnsw (emb vector_l2_ops)", "CREATE INDEX iv ON items USING ivfflat (emb vector_cosine_ops) WITH (lists = 5)", "CREATE INDEX ha ON items USING hnsw (half halfvec_l2_ops)",
        "SET enable_seqscan = off", "SELECT id FROM items ORDER BY emb <-> '[7,1,2]' LIMIT 3", "SELECT avg(emb) FROM items", "GRANT SELECT ON items TO other",
    ] {
        own.query(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
    }
    let r = own.query("SELECT extowner::regrole::text FROM pg_extension WHERE extname = 'vector'").unwrap();
    assert!(format!("{:?}", r[0].rows).contains("owner"));
    let mut one = |q: &str| format!("{:?}", own.query(q).unwrap()[0].rows);
    let members = "SELECT string_agg(DISTINCT coalesce(p.proowner, t.typowner, o.oprowner, c.opcowner)::regrole::text, ',') || ' ' || (count(*) > 200)
        FROM pg_depend d LEFT JOIN pg_proc p ON (classid, objid) = ('pg_proc'::regclass, p.oid) LEFT JOIN pg_type t ON (classid, objid) = ('pg_type'::regclass, t.oid)
        LEFT JOIN pg_operator o ON (classid, objid) = ('pg_operator'::regclass, o.oid) LEFT JOIN pg_opclass c ON (classid, objid) = ('pg_opclass'::regclass, c.oid)
        WHERE d.refclassid = 'pg_extension'::regclass AND d.refobjid = (SELECT oid FROM pg_extension WHERE extname = 'vector') AND d.deptype = 'e'";
    assert!(one(members).contains("postgres true"), "{}", one(members));
    // (Those that contrib's own control files say, and this one.)
    let trusted = one("SELECT string_agg(DISTINCT name, ' ' ORDER BY name) FROM pg_available_extension_versions WHERE trusted");
    assert!(
        trusted.contains("\"btree_gin btree_gist citext cube dict_int fuzzystrmatch hstore intarray isn lo ltree pg_trgm pgcrypto plpgsql seg tablefunc tcn tsm_system_rows tsm_system_time unaccent uuid-ossp vector\""),
        "{trusted}"
    );
    // What the script made is the superuser's, not the owner's to change; and nobody else has a say in the extension.
    assert_eq!(code(own.query("ALTER FUNCTION l2_distance(vector, vector) SECURITY DEFINER")), "42501");
    assert_eq!(code(own.query("CREATE OR REPLACE FUNCTION l2_distance(vector, vector) RETURNS float8 LANGUAGE sql AS 'SELECT 0'")), "42501");
    assert_eq!(code(other.query("SELECT id FROM items ORDER BY emb <-> '[7,1,2]' LIMIT 3")), "ok");
    for q in ["COMMENT ON EXTENSION vector IS 'x'", "ALTER EXTENSION vector UPDATE", "DROP EXTENSION vector CASCADE"] {
        assert_eq!(code(other.query(q)), "42501", "{q}");
    }
    assert_eq!(code(own.query("DROP EXTENSION vector")), "2BP01");
    own.query("DROP TABLE items; DROP EXTENSION vector").unwrap();
}
